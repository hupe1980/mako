//! The AS4 evidence makod keeps: one `asx::AuditRecord` per exchange leg.
//!
//! The local MP-ID scopes inbound legs. An outbound entry indexes every
//! verified partner receipt and identifies the first one. A linked Lieferbeginn
//! records local recipient commits and signed partner receipts independently.

use mako_engine::error::EngineError;
use mako_engine::event_store::EventStore as _;
use mako_engine::ids::{EventId, OutboxMessageId, ProcessId};
use mako_engine::outbox::OutboxMessage;
use mako_engine::registry::ProcessRegistry as _;
use mako_engine::store_slatedb::{KvNamespace, SlateDbStore};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

/// The key space of AS4 evidence records.
const AS4_EVIDENCE: KvNamespace = KvNamespace::new("as4ev/");

/// How a Lieferbeginn message reached its recipient.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryKind {
    /// A verified positive partner AS4 signal.
    SignedAs4,
    /// The local recipient committed the delivered EDIFACT message.
    Local,
}

/// First evidenced delivery of one message belonging to the originating Anmeldung.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct LieferbeginnLeg {
    /// Source of the delivery evidence.
    pub kind: DeliveryKind,
    /// Prüfidentifikator carried by the delivered message.
    pub pid: u32,
    /// Receiving market participant.
    pub recipient: String,
    /// Sender’s durable outbox entry.
    #[schema(value_type = String, format = Uuid)]
    pub outbox_id: OutboxMessageId,
    /// Sender event committed in the same transaction as the outbox entry.
    #[schema(value_type = String, format = Uuid)]
    pub cause_event_id: EventId,
    /// AS4 UserMessage ID or the local UNH message reference.
    pub message_id: String,
    /// Signed AS4 SignalMessage ID.
    pub receipt_id: Option<String>,
    /// Signed signal timestamp or the local recipient event’s commit timestamp.
    #[serde(with = "time::serde::rfc3339")]
    #[schema(value_type = String, format = DateTime)]
    pub received_at: OffsetDateTime,
}

/// Identifies the outgoing message and the event that queued it.
#[derive(Serialize, Deserialize)]
struct DeliveryBinding {
    outbox_id: OutboxMessageId,
    cause_event_id: EventId,
    sender: String,
    recipient: String,
    message_id: String,
}

impl DeliveryBinding {
    fn new(msg: &OutboxMessage, sender: &str, message_id: &str) -> Self {
        Self {
            outbox_id: msg.message_id,
            cause_event_id: msg.causation_event_id,
            sender: sender.to_owned(),
            recipient: msg.recipient.to_string(),
            message_id: message_id.to_owned(),
        }
    }
}

#[derive(Serialize, Deserialize)]
struct SignedDelivery {
    delivery: DeliveryBinding,
    record_id: String,
}

impl SignedDelivery {
    #[must_use = "only the matching signed partner receipt can establish delivery"]
    fn leg(&self, pid: u32, record: &asx::AuditRecord) -> Result<LieferbeginnLeg, EngineError> {
        let foreign = || {
            EngineError::Serialization(
                "AS4 receipt does not identify the delivered Lieferbeginn leg".into(),
            )
        };
        // asx publishes the signal's signature, NRR and envelope identities on its audit export.
        let exported =
            serde_json::to_value(record).map_err(|e| EngineError::Serialization(e.to_string()))?;
        let (source_id, _) = self
            .delivery
            .message_id
            .split_once('@')
            .ok_or_else(foreign)?;
        if exported["protocol"] != "as4"
            || exported["direction"] != "outbound"
            || exported["local_party"] != self.delivery.sender
            || exported["signal"]["signed"] != true
            || exported["signal"]["ref_to_message_id"] != self.delivery.message_id
            || exported["signer"]["certificate_der"]
                .as_str()
                .is_none_or(str::is_empty)
            || exported["signal"]["nrr"]
                .as_array()
                .is_none_or(Vec::is_empty)
            || source_id != self.delivery.outbox_id.to_string()
            || record.record_id() != self.record_id
            || record.message_id() != self.delivery.message_id
            || record.partner() != self.delivery.recipient
            || record.outcome() != asx::AuditOutcome::Delivered
            || record.signal().is_none_or(<[u8]>::is_empty)
        {
            return Err(foreign());
        }
        let receipt = record.receipt().ok_or_else(foreign)?;
        Ok(LieferbeginnLeg {
            kind: DeliveryKind::SignedAs4,
            pid,
            recipient: self.delivery.recipient.clone(),
            outbox_id: self.delivery.outbox_id,
            cause_event_id: self.delivery.cause_event_id,
            message_id: self.delivery.message_id.clone(),
            receipt_id: Some(
                receipt
                    .message_id()
                    .filter(|id| !id.is_empty())
                    .ok_or_else(foreign)?
                    .to_owned(),
            ),
            received_at: receipt.timestamp().ok_or_else(foreign)?.into(),
        })
    }
}

/// Durable AS4 evidence, in the deployment's SlateDB.
#[derive(Clone)]
pub struct As4Evidence {
    store: SlateDbStore,
    tenant: mako_engine::ids::TenantId,
}

const AS4_HANDOFF: KvNamespace = KvNamespace::new("as4handoff/");

impl As4Evidence {
    /// Evidence kept in `store`.
    #[must_use]
    pub fn new(store: SlateDbStore, tenant: mako_engine::ids::TenantId) -> Self {
        Self { store, tenant }
    }

    fn key(&self, suffix: &str) -> String {
        format!("{}/{suffix}", self.tenant)
    }

    /// The exact Anmeldung and wire PID belonging to this confirmation or linked notice.
    #[must_use = "inconsistent application bindings prevent delivery"]
    pub(crate) fn lieferbeginn_owner(
        &self,
        msg: &OutboxMessage,
    ) -> Result<Option<(ProcessId, u32)>, EngineError> {
        if msg.message_type.as_ref() != "UTILMD" {
            return Ok(None);
        }
        let binding = match (msg.workflow_name.as_ref(), msg.payload["pid"].as_u64()) {
            (mako_gpke::wechselprozesse::WORKFLOW_NAME, Some(55_002)) => (msg.process_id, 55_002),
            (mako_gpke::wechselprozesse::WORKFLOW_NAME, Some(55_078)) => (msg.process_id, 55_078),
            (workflow, Some(55_037)) if msg.payload["transaktionsgrund"] == "ZC8" => {
                if workflow != mako_gpke::beendigung_zuordnung::WORKFLOW_NAME {
                    return Err(EngineError::Serialization(
                        "a Lieferbeginn 55037 must originate in its linked inquiry".into(),
                    ));
                }
                let parent = serde_json::from_value(msg.payload["anmeldung_process_id"].clone())
                    .map_err(|_| {
                        EngineError::Serialization(
                            "linked 55037 lacks its originating Anmeldung".into(),
                        )
                    })?;
                (parent, 55_037)
            }
            (mako_gpke::beendigung_zuordnung::WORKFLOW_NAME, Some(55_037)) => {
                return Err(EngineError::Serialization(
                    "a linked 55037 requires its Lieferbeginn transaction reason".into(),
                ));
            }
            _ => return Ok(None),
        };
        if msg.tenant_id != self.tenant {
            return Err(EngineError::Serialization(
                "Lieferbeginn evidence tenant mismatch".into(),
            ));
        }
        Ok(Some(binding))
    }

    #[must_use = "a linked confirmation requires signed partner delivery"]
    pub(crate) async fn needs_partner_receipt(
        &self,
        parent: ProcessId,
    ) -> Result<bool, EngineError> {
        let key = crate::commands_api::lieferbeginn_inquiry_key(parent);
        let matches = self
            .store
            .as_process_registry()
            .lookup_correlated(self.tenant, &key)
            .await?;
        Ok(matches
            .iter()
            .any(|p| p.workflow_id.name.as_ref() == mako_gpke::beendigung_zuordnung::WORKFLOW_NAME))
    }

    /// Check the originating application's partner receipt immediately before external delivery.
    #[must_use = "the linked notice must wait for its matching signed confirmation"]
    pub(crate) async fn require_signed_confirmation(
        &self,
        parent: ProcessId,
    ) -> Result<(), EngineError> {
        if crate::commands_api::has_signed_confirmation(&self.store, self.tenant, parent).await? {
            Ok(())
        } else {
            // The command waits before enqueueing, so an existing premature entry is inconsistent.
            Err(EngineError::Serialization(
                "linked Lieferbeginn notice awaits its signed confirmation receipt".into(),
            ))
        }
    }

    /// Keep a verified partner receipt and bind the first delivery to the originating Anmeldung.
    ///
    /// # Errors
    /// An inconsistent receipt or a failed durable write keeps the outbox entry pending.
    #[must_use = "acknowledge the outbox only after retaining the receipt"]
    pub async fn record_delivery(
        &self,
        msg: &OutboxMessage,
        user_message_id: &str,
        (wire_sender, wire_receiver): (&str, &str),
        receipt: &asx::Verified<asx::Receipt>,
    ) -> Result<(), EngineError> {
        let record = receipt.evidence();
        let outbox_id = msg.message_id.to_string();
        let bytes =
            serde_json::to_vec(record).map_err(|e| EngineError::Serialization(e.to_string()))?;
        let mut index = None;
        if let Some((parent, pid)) = self.lieferbeginn_owner(msg)? {
            if wire_sender.is_empty() || wire_receiver != msg.recipient.as_ref() {
                return Err(EngineError::Serialization(
                    "Lieferbeginn wire envelope disagrees with its outbox".into(),
                ));
            }
            let binding = SignedDelivery {
                delivery: DeliveryBinding::new(msg, wire_sender, user_message_id),
                record_id: record.record_id().to_owned(),
            };
            binding.leg(pid, record)?;
            index = Some((
                self.key(&format!("lieferbeginn/{parent}/{pid}/signed")),
                serde_json::to_vec(&binding)
                    .map_err(|e| EngineError::Serialization(e.to_string()))?,
            ));
        }
        let mut entries = vec![
            (
                self.key(&format!("out/{outbox_id}/{}", record.record_id())),
                bytes,
            ),
            (
                self.key(&format!("first-out/{outbox_id}")),
                record.record_id().as_bytes().to_owned(),
            ),
        ];
        entries.extend(index);
        let refs: Vec<_> = entries
            .iter()
            .map(|(key, bytes)| (key.as_str(), bytes.as_slice()))
            .collect();
        self.store.kv_put_missing(AS4_EVIDENCE, &refs).await
    }

    /// Prefer the signed partner receipt when a local handoff also exists.
    ///
    /// # Errors
    /// Returns a storage error or a malformed retained record.
    #[must_use = "a missing receipt keeps the leg outstanding"]
    pub async fn lieferbeginn_leg(
        &self,
        parent: ProcessId,
        pid: u32,
    ) -> Result<Option<LieferbeginnLeg>, EngineError> {
        if let Some(bytes) = self
            .store
            .kv_get(
                AS4_EVIDENCE,
                &self.key(&format!("lieferbeginn/{parent}/{pid}/signed")),
            )
            .await?
        {
            let binding: SignedDelivery = serde_json::from_slice(&bytes)
                .map_err(|e| EngineError::Deserialization(e.to_string()))?;
            let record = self
                .get(&format!(
                    "out/{}/{}",
                    binding.delivery.outbox_id, binding.record_id
                ))
                .await?
                .ok_or_else(|| {
                    EngineError::store("indexed Lieferbeginn partner receipt is missing")
                })?;
            return binding.leg(pid, &record).map(Some);
        }
        let Some(bytes) = self
            .store
            .kv_get(
                AS4_EVIDENCE,
                &self.key(&format!("lieferbeginn/{parent}/{pid}/local")),
            )
            .await?
        else {
            return Ok(None);
        };
        let binding: DeliveryBinding = serde_json::from_slice(&bytes)
            .map_err(|e| EngineError::Deserialization(e.to_string()))?;
        self.local_leg(pid, &binding).await.map(Some)
    }

    pub(crate) fn local_receipt_key(outbox: OutboxMessageId) -> String {
        format!("local-delivery:{outbox}")
    }

    /// Recover the local commit even if the sender stopped immediately after receiver dispatch.
    #[must_use = "local delivery must reference the durable recipient commit"]
    pub(crate) async fn record_local_delivery(
        &self,
        msg: &OutboxMessage,
        parent: ProcessId,
        pid: u32,
        reference: &str,
        wire_sender: &str,
    ) -> Result<(), EngineError> {
        let binding = DeliveryBinding::new(msg, wire_sender, reference);
        self.local_leg(pid, &binding).await?;
        let bytes =
            serde_json::to_vec(&binding).map_err(|e| EngineError::Serialization(e.to_string()))?;
        self.store
            .kv_put_if_absent(
                AS4_EVIDENCE,
                &self.key(&format!("lieferbeginn/{parent}/{pid}/local")),
                &bytes,
            )
            .await
    }

    #[must_use = "the recipient event must match the delivered market message"]
    async fn local_leg(
        &self,
        pid: u32,
        binding: &DeliveryBinding,
    ) -> Result<LieferbeginnLeg, EngineError> {
        let receipt_key = Self::local_receipt_key(binding.outbox_id);
        let matches = self
            .store
            .as_process_registry()
            .lookup_correlated(self.tenant, &receipt_key)
            .await?;
        let [identity] = matches.as_slice() else {
            return Err(EngineError::store(
                "local Lieferbeginn delivery lacks its unique recipient commit",
            ));
        };
        let history = self.store.load(identity.stream_id()).await?;
        // A confirmation is appended to the application started by its receiving LF.
        let application_parties_match = history.first().is_some_and(|event| {
            let data = &event.payload["data"];
            event.event_type.as_ref() == "LfAnmeldungInitiated"
                && data["sender"] == binding.recipient
                && data["receiver"] == binding.sender
        });
        let event = history
            .iter()
            .find(|event| {
                let data = &event.payload["data"];
                match (pid, event.event_type.as_ref()) {
                    (55_002 | 55_078, "LfAnmeldungAntwortReceived") => {
                        application_parties_match
                            && data["accepted"] == true
                            && data["response_pid"] == pid
                            && data["response_ref"] == binding.message_id
                    }
                    (55_037, "ZuordnungsmeldungEmpfangen") => {
                        data["pruefidentifikator"] == pid
                            && data["sender"] == binding.sender
                            && data["receiver"] == binding.recipient
                            && data["message_ref"] == binding.message_id
                    }
                    _ => false,
                }
            })
            .ok_or_else(|| {
                EngineError::store(
                    "local Lieferbeginn receipt lacks its matching committed market message",
                )
            })?;
        Ok(LieferbeginnLeg {
            kind: DeliveryKind::Local,
            pid,
            recipient: binding.recipient.clone(),
            outbox_id: binding.outbox_id,
            cause_event_id: binding.cause_event_id,
            message_id: binding.message_id.clone(),
            receipt_id: None,
            received_at: event.timestamp,
        })
    }

    pub(crate) async fn record_inbound(
        &self,
        local: &str,
        record: &asx::AuditRecord,
    ) -> Result<(), EngineError> {
        self.put(&format!("in/{local}/{}", record.record_id()), record)
            .await
    }

    /// A verified payload is needed only until the receipt is signed. An interrupted attempt expires.
    pub(crate) async fn stage(&self, leg: &str, payload: &[u8]) -> Result<(), EngineError> {
        self.store
            .kv_put_expiring(
                AS4_HANDOFF,
                &self.key(leg),
                payload,
                std::time::Duration::from_secs(24 * 3600),
            )
            .await
    }

    pub(crate) async fn staged(&self, leg: &str) -> Result<Vec<u8>, EngineError> {
        self.store
            .kv_get(AS4_HANDOFF, &self.key(leg))
            .await?
            .ok_or_else(|| EngineError::store("AS4 handoff missing for accepted receipt"))
    }

    pub(crate) async fn finish_handoff(&self, leg: &str) -> Result<(), EngineError> {
        // An acknowledged audit write can be repeated without a second dispatch.
        self.store.kv_put(AS4_HANDOFF, &self.key(leg), &[]).await
    }

    /// Pin the accepted leg so a retry after a failed claim settlement uses the same business instant.
    pub(crate) async fn first_inbound(
        &self,
        local: &str,
        record: &asx::AuditRecord,
        payload: &[u8],
    ) -> Result<asx::AuditRecord, EngineError> {
        use sha2::{Digest as _, Sha256};
        let message = Sha256::digest(record.message_id().as_bytes());
        let key = format!(
            "first-in/{local}/{}/{}",
            record.partner(),
            hex::encode(message)
        );
        let digest = Sha256::digest(payload);
        let mut entry = digest.to_vec();
        entry.extend_from_slice(record.record_id().as_bytes());
        self.store
            .kv_put_if_absent(AS4_EVIDENCE, &self.key(&key), &entry)
            .await?;
        let first = self
            .store
            .kv_get(AS4_EVIDENCE, &self.key(&key))
            .await?
            .ok_or_else(|| EngineError::store("AS4 accepted leg missing"))?;
        let id = first
            .strip_prefix(&digest[..])
            .ok_or_else(|| EngineError::store("AS4 message ID reused with a different payload"))?;
        let id = std::str::from_utf8(id).map_err(|e| EngineError::Serialization(e.to_string()))?;
        self.get(&format!("in/{local}/{id}"))
            .await?
            .ok_or_else(|| EngineError::store("AS4 accepted leg missing"))
    }

    pub(crate) async fn dispatched(&self, leg: &str, index: usize) -> Result<bool, EngineError> {
        Ok(self
            .store
            .kv_get(AS4_EVIDENCE, &self.key(&format!("done/{leg}/{index}")))
            .await?
            .is_some())
    }

    pub(crate) async fn mark_dispatched(&self, leg: &str, index: usize) -> Result<(), EngineError> {
        self.store
            .kv_put(
                AS4_EVIDENCE,
                &self.key(&format!("done/{leg}/{index}")),
                b"1",
            )
            .await
    }

    async fn indexed_record(
        &self,
        key: &str,
        prefix: &str,
    ) -> Result<Option<asx::AuditRecord>, EngineError> {
        let Some(id) = self.store.kv_get(AS4_EVIDENCE, &self.key(key)).await? else {
            return Ok(None);
        };
        let id = std::str::from_utf8(&id).map_err(|e| EngineError::Serialization(e.to_string()))?;
        self.get(&format!("{prefix}/{id}")).await
    }

    async fn put(&self, suffix: &str, record: &asx::AuditRecord) -> Result<(), EngineError> {
        let bytes = serde_json::to_vec(record)
            .map_err(|e| EngineError::Serialization(format!("AS4 evidence: {e}")))?;
        self.store
            .kv_put_if_absent(AS4_EVIDENCE, &self.key(suffix), &bytes)
            .await
    }
}

/// Reading the evidence back — the integration tests and an operator's export
/// do, through the library target; the daemon only writes it.
#[allow(
    dead_code,
    reason = "read through the library target; the binary target only writes evidence"
)]
impl As4Evidence {
    /// The stored outbound evidence of `outbox_id`.
    ///
    /// # Errors
    ///
    /// A storage failure, or a record that no longer decodes.
    pub async fn outbound(&self, outbox_id: &str) -> Result<Option<asx::AuditRecord>, EngineError> {
        self.indexed_record(
            &format!("first-out/{outbox_id}"),
            &format!("out/{outbox_id}"),
        )
        .await
    }

    /// Every stored inbound record of `local_mp_id`.
    ///
    /// # Errors
    ///
    /// A storage failure, or a record that no longer decodes.
    pub async fn inbound(&self, local_mp_id: &str) -> Result<Vec<asx::AuditRecord>, EngineError> {
        self.records(&format!("in/{local_mp_id}/")).await
    }

    /// All verified partner receipts for an outbox entry.
    ///
    /// # Errors
    ///
    /// A storage failure or an undecodable record.
    pub async fn outbound_legs(
        &self,
        outbox_id: &str,
    ) -> Result<Vec<asx::AuditRecord>, EngineError> {
        self.records(&format!("out/{outbox_id}/")).await
    }

    async fn records(&self, prefix: &str) -> Result<Vec<asx::AuditRecord>, EngineError> {
        self.store
            .kv_scan_prefix_at(AS4_EVIDENCE, &self.key(prefix))
            .await?
            .into_iter()
            .map(|(_, v)| {
                serde_json::from_slice(&v)
                    .map_err(|e| EngineError::Serialization(format!("AS4 evidence: {e}")))
            })
            .collect()
    }

    async fn get(&self, suffix: &str) -> Result<Option<asx::AuditRecord>, EngineError> {
        self.store
            .kv_get(AS4_EVIDENCE, &self.key(suffix))
            .await?
            .map(|v| {
                serde_json::from_slice(&v)
                    .map_err(|e| EngineError::Serialization(format!("AS4 evidence: {e}")))
            })
            .transpose()
    }
}
