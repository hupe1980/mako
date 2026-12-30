//! The AS4 evidence makod keeps: one `asx::AuditRecord` per exchange leg.
//!
//! The local MP-ID scopes inbound legs. An outbound entry indexes every
//! verified partner receipt and identifies the first one. An originating process can read evidence
//! of a local recipient commit or a signed partner receipt.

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

/// How a market message reached its recipient.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    utoipa::ToSchema,
    schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryKind {
    /// A verified positive partner AS4 signal.
    SignedAs4,
    /// The local recipient committed the delivered EDIFACT message.
    Local,
}

/// First evidenced delivery of a message from the originating process.
#[derive(
    Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema, schemars::JsonSchema,
)]
pub struct DeliveryLeg {
    /// Source of the delivery evidence.
    pub kind: DeliveryKind,
    /// Prüfidentifikator carried by the delivered message.
    pub pid: u32,
    /// Receiving market participant.
    pub recipient: String,
    /// Sender’s durable outbox entry.
    #[schema(value_type = String, format = Uuid)]
    #[schemars(with = "String", extend("format" = "uuid"))]
    pub outbox_id: OutboxMessageId,
    /// Sender event committed in the same transaction as the outbox entry.
    #[schema(value_type = String, format = Uuid)]
    #[schemars(with = "String", extend("format" = "uuid"))]
    pub cause_event_id: EventId,
    /// AS4 UserMessage ID or the local UNH message reference.
    pub message_id: String,
    /// Signed AS4 SignalMessage ID.
    pub receipt_id: Option<String>,
    /// Signed signal timestamp or the local recipient’s physical receipt instant.
    #[serde(with = "time::serde::rfc3339")]
    #[schema(value_type = String, format = DateTime)]
    #[schemars(with = "String", extend("format" = "date-time"))]
    pub received_at: OffsetDateTime,
}

impl DeliveryLeg {
    fn receipt_key(&self) -> String {
        match self.kind {
            DeliveryKind::SignedAs4 => format!("as4-delivery:{}", self.outbox_id),
            DeliveryKind::Local => As4Evidence::local_receipt_key(self.outbox_id),
        }
    }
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

/// A stored test receipt never establishes market delivery.
#[must_use]
pub(crate) fn market_receipt(
    record: &asx::AuditRecord,
    direction: asx::Direction,
    local: &str,
    partner: &str,
) -> Option<asx::Receipt> {
    let outcome = match direction {
        asx::Direction::Inbound => asx::AuditOutcome::Accepted,
        asx::Direction::Outbound => asx::AuditOutcome::Delivered,
        _ => return None,
    };
    let receipt = record.receipt()?;
    if record.protocol() != asx::Protocol::As4
        || record.direction() != direction
        || record.outcome() != outcome
        || record.local_party() != local
        || record.partner() != partner
        || record.is_test()
        || record.signer().is_none()
        || record.signal()?.is_empty()
        || receipt.ref_to_message_id() != Some(record.message_id())
        || receipt.message_id()?.is_empty()
        || receipt.timestamp().is_none()
        || !receipt.is_nrr()
    {
        return None;
    }
    // ASX accepts extra echoes. A stored market receipt must match one-to-one.
    let mut uris = std::collections::BTreeSet::new();
    (record.references().len() == receipt.references().len()
        && record
            .references()
            .iter()
            .all(|r| !r.uri().is_empty() && !r.digest().is_empty() && uris.insert(r.uri())))
    .then_some(receipt)
}

impl SignedDelivery {
    #[must_use = "only the matching signed partner receipt can establish delivery"]
    fn leg(&self, pid: u32, record: &asx::AuditRecord) -> Result<DeliveryLeg, EngineError> {
        let foreign = || {
            EngineError::Serialization(
                "AS4 receipt does not identify the delivered market message".into(),
            )
        };
        let (source_id, _) = self
            .delivery
            .message_id
            .split_once('@')
            .ok_or_else(foreign)?;
        if source_id != self.delivery.outbox_id.to_string()
            || record.record_id() != self.record_id
            || record.message_id() != self.delivery.message_id
        {
            return Err(foreign());
        }
        let receipt = market_receipt(
            record,
            asx::Direction::Outbound,
            &self.delivery.sender,
            &self.delivery.recipient,
        )
        .ok_or_else(foreign)?;
        Ok(DeliveryLeg {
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
    pub(crate) store: SlateDbStore,
    tenant: mako_engine::ids::TenantId,
}

const AS4_HANDOFF: KvNamespace = KvNamespace::new("as4handoff/");

fn displacement_index(parent: ProcessId, pid: u32, cause: EventId) -> String {
    format!("delivery/{parent}/{pid}/{cause}")
}

// A generation case sends two 55607s and can owe several 55037s to the same LF.
fn delivery_index(msg: &OutboxMessage, parent: ProcessId, pid: u32) -> String {
    if msg.workflow_name.as_ref() == mako_gpke::generation_assignment::WORKFLOW_NAME {
        format!("generation-delivery/{parent}/{}", msg.message_id)
    } else if matches!(pid, 44_038 | 55_038) {
        displacement_index(parent, pid, msg.causation_event_id)
    } else {
        format!("delivery/{parent}/{pid}")
    }
}

impl As4Evidence {
    /// Evidence kept in `store`.
    #[must_use]
    pub fn new(store: SlateDbStore, tenant: mako_engine::ids::TenantId) -> Self {
        Self { store, tenant }
    }

    #[must_use = "a delivery must belong to this deployment"]
    pub(crate) fn require_tenant(&self, msg: &OutboxMessage) -> Result<(), EngineError> {
        if msg.tenant_id != self.tenant {
            return Err(EngineError::Serialization("outbox tenant mismatch".into()));
        }
        Ok(())
    }

    fn key(&self, suffix: &str) -> String {
        format!("{}/{suffix}", self.tenant)
    }

    /// Owner and PID of a message whose delivery controls a later decision.
    #[must_use = "inconsistent application bindings prevent delivery"]
    pub(crate) fn delivery_owner(
        &self,
        msg: &OutboxMessage,
    ) -> Result<Option<(ProcessId, u32)>, EngineError> {
        let pid = msg.payload["pid"].as_u64();
        if msg.workflow_name.as_ref() == mako_gpke::generation_assignment::WORKFLOW_NAME {
            if msg.tenant_id != self.tenant || msg.message_type.as_ref() != "UTILMD" {
                return Err(EngineError::store(
                    "generation delivery must match its tenant and UTILMD sender",
                ));
            }
            return match pid {
                Some(55_607) => Ok(Some((msg.process_id, 55_607))),
                Some(55_037) => Ok(Some((msg.process_id, 55_037))),
                _ => Err(EngineError::store("unexpected generation assignment PID")),
            };
        }
        let original_21029 = msg.workflow_name.as_ref() == mako_wim::ersteinbau::WORKFLOW_NAME
            && msg.message_type.as_ref() == "IFTSTA"
            && pid == Some(21_029)
            && msg.payload["document_id"]
                .as_str()
                .is_some_and(|document| !document.is_empty());
        let commissioning = msg
            .payload
            .get("commissioning_process_id")
            .is_some_and(|v| !v.is_null());
        if commissioning {
            let valid = matches!(
                (msg.workflow_name.as_ref(), msg.message_type.as_ref(), pid),
                (
                    mako_wim::geraeteubernahme_msbn::WORKFLOW_NAME,
                    "ORDERS",
                    Some(17_009)
                ) | (
                    mako_wim::preisanfrage::WORKFLOW_NAME,
                    "REQOTE",
                    Some(35_001)
                )
            );
            if !valid || msg.tenant_id != self.tenant {
                return Err(EngineError::store(
                    "only the addressed 17009 or 35001 can start a gMSB commitment",
                ));
            }
            return Ok(Some((
                msg.process_id,
                if pid == Some(17_009) { 17_009 } else { 35_001 },
            )));
        }
        if msg.message_type.as_ref() != "UTILMD" && !original_21029 {
            return Ok(None);
        }
        let binding = match (msg.workflow_name.as_ref(), pid) {
            (mako_geli_gas::WORKFLOW_NAME, Some(pid @ (44_007 | 44_037 | 44_038))) => {
                (msg.process_id, pid as u32)
            }
            (mako_geli_gas::LF_ANMELDUNG_WORKFLOW_NAME, Some(pid @ (44_001 | 44_004 | 44_016))) => {
                (msg.process_id, pid as u32)
            }
            (mako_gpke::nb_lieferende::WORKFLOW_NAME, Some(55_007))
                if msg.payload["document_code"] == mako_gpke::nb_lieferende::BGM_ANKUENDIGUNG =>
            {
                (msg.process_id, 55_007)
            }
            (_, Some(21_029)) if original_21029 => (msg.process_id, 21_029),
            (mako_emob::EmobZuordnungsendeWorkflow::WORKFLOW_NAME, Some(55_240)) => {
                (msg.process_id, 55_240)
            }
            (mako_gpke::wechselprozesse::WORKFLOW_NAME, Some(pid @ (55_002 | 55_078 | 55_038))) => {
                (msg.process_id, pid as u32)
            }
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
                "delivery evidence tenant mismatch".into(),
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
        if matches
            .iter()
            .any(|p| p.workflow_id.name.as_ref() == mako_gpke::beendigung_zuordnung::WORKFLOW_NAME)
        {
            return Ok(true);
        }
        let history = self
            .store
            .load(&mako_engine::ids::StreamId::for_process(
                self.tenant,
                &parent,
            ))
            .await?;
        let Some(answer) = history.iter().find(|e| {
            e.workflow_id.name.as_ref() == mako_gpke::wechselprozesse::WORKFLOW_NAME
                && e.event_type.as_ref() == "SupplierChangeAntwortGesendet"
        }) else {
            return Ok(false);
        };
        let event = <mako_gpke::wechselprozesse::GpkeSupplierChangeWorkflow as mako_engine::workflow::Workflow>::decode_event(&answer.event_type, answer.schema_version, answer.payload.clone())?;
        Ok(matches!(event,
            mako_gpke::SupplierChangeEvent::AntwortGesendet { accepted: true, displacements: Some(ref roster), .. } if !roster.assignments.is_empty()))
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

    /// Keep a verified partner receipt and bind the first delivery to the originating process.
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
        if let Some((parent, pid)) = self.delivery_owner(msg)? {
            if wire_sender.is_empty() || wire_receiver != msg.recipient.as_ref() {
                return Err(EngineError::Serialization(
                    "delivery envelope disagrees with its outbox".into(),
                ));
            }
            let binding = SignedDelivery {
                delivery: DeliveryBinding::new(msg, wire_sender, user_message_id),
                record_id: record.record_id().to_owned(),
            };
            binding.leg(pid, record)?;
            index = Some((
                self.key(&format!("{}/signed", delivery_index(msg, parent, pid))),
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
        self.store.kv_put_missing(AS4_EVIDENCE, &refs).await?;
        self.apply_first_sender_receipt(msg).await
    }

    /// Reconcile a verified first market receipt with the workflow before acknowledging its outbox entry.
    #[must_use = "retry until the evidenced delivery and answer window are durable"]
    pub(crate) async fn apply_wmsb_receipt(
        &self,
        msg: &OutboxMessage,
        leg: &DeliveryLeg,
    ) -> Result<(), EngineError> {
        use mako_engine::process::{Process, RunOptions};
        use mako_wim::ersteinbau::{ErsteinbauCommand, ErsteinbauEvent, WimErsteinbauWorkflow};
        let history = self.store.load(&msg.stream_id).await?;
        let source = history
            .iter()
            .find(|event| {
                event.event_id == leg.cause_event_id
                    && event.process_id == msg.process_id
                    && event.tenant_id == self.tenant
                    && event.workflow_id.name.as_ref() == mako_wim::ersteinbau::WORKFLOW_NAME
            })
            .ok_or_else(|| EngineError::store("missing originating wMSB announcement"))?;
        let ErsteinbauEvent::VorabinformationGesendet {
            message_ref,
            gmsb,
            wmsb,
            ..
        } = serde_json::from_value(source.payload.clone())
            .map_err(|e| EngineError::Deserialization(e.to_string()))?
        else {
            return Err(EngineError::store(
                "delivery does not originate in the outstanding wMSB request",
            ));
        };
        if msg.payload["document_id"] != message_ref.as_str()
            || msg.payload["sender"] != gmsb.as_str()
            || leg.recipient != wmsb.as_str()
            || leg.outbox_id != msg.message_id
            || leg.pid != mako_wim::ersteinbau::VORABINFORMATION_PID
        {
            return Err(EngineError::store(
                "wMSB receipt disagrees with its addressed announcement",
            ));
        }
        let process = Process::<WimErsteinbauWorkflow, _>::from_stream(
            self.store.clone(),
            msg.stream_id.clone(),
            msg.process_id,
            self.tenant,
            source.workflow_id.clone(),
        )
        .with_rolle(Some("MSB".into()));
        let receipt_key = leg.receipt_key();
        process
            .run(
                ErsteinbauCommand::ConfirmWmsbDelivery {
                    document: message_ref,
                    recipient: wmsb,
                    received_at: leg.received_at,
                },
                RunOptions::system()
                    .received_at(leg.received_at)
                    .receipt_key(Some(&receipt_key)),
            )
            .await
            .map(|_| ())
    }

    #[must_use = "retry until the evidenced delivery is applied"]
    pub(crate) async fn apply_sender_receipt(
        &self,
        msg: &OutboxMessage,
        leg: &DeliveryLeg,
    ) -> Result<(), EngineError> {
        use mako_engine::{
            ids::StreamId,
            process::{Process, RunOptions},
            types::{MarktpartnerCode, MeLo, MessageRef},
        };
        use mako_wim::commissioning::{
            CommissioningCommand, EquipmentRequest, WORKFLOW_NAME, WimCommissioningWorkflow,
        };
        let receipt_key = leg.receipt_key();
        let options = RunOptions::system()
            .received_at(leg.received_at)
            .receipt_key(Some(&receipt_key));
        if leg.pid == 44_007 {
            let history = self.store.load(&msg.stream_id).await?;
            let cause = history
                .iter()
                .find(|e| {
                    e.event_id == leg.cause_event_id
                        && e.process_id == msg.process_id
                        && e.tenant_id == self.tenant
                        && e.workflow_id.name.as_ref() == mako_geli_gas::WORKFLOW_NAME
                        && e.event_type.as_ref() == "GasSupplierChangeGnbProcessInitiated"
                })
                .ok_or_else(|| {
                    EngineError::store("missing originating Gas decommissioning order")
                })?;
            let data = &cause.payload["data"];
            let tx = msg.payload["vorgangsnummer"]
                .as_str()
                .ok_or_else(|| EngineError::store("missing 44007 IDE"))?;
            if data["pruefidentifikator"] != 44007
                || data["receiver"] != leg.recipient
                || data["message_ref"] != tx
                || data["sender"] != msg.payload["sender"]
                || leg.recipient != msg.recipient.as_ref()
                || leg.outbox_id != msg.message_id
            {
                return Err(EngineError::store(
                    "the receipt disagrees with its addressed 44007",
                ));
            }
            Process::<mako_geli_gas::GeliGasSupplierChangeWorkflow, _>::from_stream(
                self.store.clone(),
                msg.stream_id.clone(),
                msg.process_id,
                self.tenant,
                cause.workflow_id.clone(),
            )
            .with_rolle(Some("GNB".into()))
            .run(
                mako_geli_gas::GasSupplierChangeCommand::RecordDecommissionDelivery {
                    transaction: MessageRef::new(tx),
                    recipient: MarktpartnerCode::new(leg.recipient.as_str()),
                    at: leg.received_at,
                },
                options,
            )
            .await?;
            return Ok(());
        }
        if matches!(
            msg.workflow_name.as_ref(),
            mako_gpke::generation_assignment::WORKFLOW_NAME
                | mako_gpke::nb_lieferende::WORKFLOW_NAME
        ) {
            use mako_gpke::generation_assignment::{Command, WorkflowNb};
            if leg.outbox_id != msg.message_id || leg.recipient != msg.recipient.as_ref() {
                return Err(EngineError::store(
                    "the receipt belongs to a different outbox entry or supplier",
                ));
            }
            let history = self.store.load(&msg.stream_id).await?;
            let cause = history
                .iter()
                .find(|e| {
                    e.event_id == leg.cause_event_id
                        && e.process_id == msg.process_id
                        && e.tenant_id == self.tenant
                        && e.workflow_id.name.as_ref() == msg.workflow_name.as_ref()
                })
                .ok_or_else(|| EngineError::store("unrelated supplier assignment receipt"))?;
            if leg.pid == 55_007 {
                if cause.event_type.as_ref() != "NbLieferendeAngekuendigt"
                    || msg.payload["document_code"] != mako_gpke::nb_lieferende::BGM_ANKUENDIGUNG
                {
                    return Err(EngineError::store(
                        "a 55007 receipt must identify the original E02",
                    ));
                }
                let reference = msg.payload["vorgangsnummer"]
                    .as_str()
                    .ok_or_else(|| EngineError::store("missing E02 reference"))?;
                let process = Process::<mako_gpke::GpkeNbLieferendeWorkflow, _>::from_stream(
                    self.store.clone(),
                    msg.stream_id.clone(),
                    msg.process_id,
                    self.tenant,
                    cause.workflow_id.clone(),
                )
                .with_rolle(Some("NB".into()));
                process
                    .run(
                        mako_gpke::NbLieferendeCommand::RecordDelivery {
                            recipient: MarktpartnerCode::new(leg.recipient.clone()),
                            reference: MessageRef::new(reference),
                            at: leg.received_at,
                        },
                        options,
                    )
                    .await?;
                return Ok(());
            }
            let field = match (leg.pid, cause.event_type.as_ref()) {
                (55_607, "GenerationAssignmentAnnounced" | "GenerationAssignmentSent") => {
                    "vorgangsnummer"
                }
                (55_037, "GenerationTrancheNoticeSent") => "malo",
                _ => {
                    return Err(EngineError::store(
                        "generation receipt does not identify its original step",
                    ));
                }
            };
            let reference = msg.payload[field]
                .as_str()
                .ok_or_else(|| EngineError::store("missing generation transaction or Tranche"))?;
            let process = Process::<WorkflowNb, _>::from_stream(
                self.store.clone(),
                msg.stream_id.clone(),
                msg.process_id,
                self.tenant,
                cause.workflow_id.clone(),
            )
            .with_rolle(Some("NB".into()));
            process
                .run(
                    Command::Delivered {
                        pid: leg.pid,
                        reference: MessageRef::new(reference),
                        recipient: MarktpartnerCode::new(leg.recipient.clone()),
                        at: leg.received_at,
                    },
                    options,
                )
                .await?;
            return Ok(());
        }
        if leg.pid == mako_wim::ersteinbau::VORABINFORMATION_PID {
            return self.apply_wmsb_receipt(msg, leg).await;
        }
        if !matches!(leg.pid, 17009 | 35001) {
            return Ok(());
        }
        let parent: ProcessId =
            serde_json::from_value(msg.payload["commissioning_process_id"].clone())
                .map_err(|e| EngineError::Deserialization(e.to_string()))?;
        let source = self.store.load(&msg.stream_id).await?;
        let expected = if leg.pid == 17009 {
            "GeraeteubernahmeMsbnAuftragGesendet"
        } else {
            "PreisanfrageAnfrageGesendet"
        };
        let get = |key: &str| {
            msg.payload[key]
                .as_str()
                .filter(|v| !v.is_empty())
                .ok_or_else(|| {
                    EngineError::store(format!("missing {key} in commissioning request"))
                })
        };
        if leg.outbox_id != msg.message_id
            || leg.recipient != msg.recipient.as_ref()
            || !source.iter().any(|e| {
                e.event_id == leg.cause_event_id
                    && e.process_id == msg.process_id
                    && e.tenant_id == self.tenant
                    && e.event_type.as_ref() == expected
            })
        {
            return Err(EngineError::store(
                "commissioning receipt does not identify its original equipment process",
            ));
        }
        let date = get(if leg.pid == 17009 {
            "ausfuehrungsdatum"
        } else {
            "wunschtermin"
        })?;
        let format = match date.len() {
            8 => time::macros::format_description!("[year][month][day]"),
            10 => time::macros::format_description!("[year]-[month]-[day]"),
            _ => {
                return Err(EngineError::Deserialization(
                    "invalid equipment transfer date".into(),
                ));
            }
        };
        let transfer_date = time::Date::parse(date, format)
            .map_err(|e| EngineError::Deserialization(e.to_string()))?;
        let request = EquipmentRequest {
            pid: leg.pid,
            document: MessageRef::new(get("document_id")?),
            gmsb: MarktpartnerCode::new(get("sender")?),
            incumbent: MarktpartnerCode::new(leg.recipient.as_str()),
            melo: MeLo::new(get("location")?),
            transfer_date,
        };
        let stream = StreamId::for_process(self.tenant, &parent);
        let source = self.store.load(&stream).await?;
        let opening = source
            .first()
            .filter(|e| e.tenant_id == self.tenant && e.process_id == parent)
            .ok_or_else(|| EngineError::store("missing original gMSB obligation"))?;
        match opening.workflow_id.name.as_ref() {
            WORKFLOW_NAME => {
                let process = Process::<WimCommissioningWorkflow, _>::from_stream(
                    self.store.clone(),
                    stream,
                    parent,
                    self.tenant,
                    opening.workflow_id.clone(),
                )
                .with_rolle(Some("MSB".into()));
                process
                    .run(
                        CommissioningCommand::RecordStart {
                            request,
                            child: msg.process_id,
                            received_at: leg.received_at,
                        },
                        options,
                    )
                    .await?;
            }
            mako_wim::WORKFLOW_NAME => {
                let process = Process::<mako_wim::WimDeviceChangeWorkflow, _>::from_stream(
                    self.store.clone(),
                    stream,
                    parent,
                    self.tenant,
                    opening.workflow_id.clone(),
                )
                .with_rolle(Some("MSB".into()));
                process
                    .run(
                        mako_wim::DeviceChangeCommand::RecordEquipmentStart {
                            request,
                            child: msg.process_id,
                            received_at: leg.received_at,
                        },
                        options,
                    )
                    .await?;
            }
            _ => return Err(EngineError::store("unrelated gMSB commissioning stream")),
        }
        Ok(())
    }

    async fn apply_first_sender_receipt(&self, msg: &OutboxMessage) -> Result<(), EngineError> {
        if let Some((parent, pid)) = self.delivery_owner(msg)?
            && (msg.workflow_name.as_ref() == mako_gpke::generation_assignment::WORKFLOW_NAME
                || matches!(pid, 21_029 | 17_009 | 35_001 | 44_007 | 55_007))
        {
            let leg = self
                .outbox_delivery_leg(msg, parent, pid)
                .await?
                .ok_or_else(|| EngineError::store("missing evidenced market receipt"))?;
            self.apply_sender_receipt(msg, &leg).await?;
        }
        Ok(())
    }

    /// The original receipt for this outbox entry, including repeated PIDs on one process.
    pub(crate) async fn outbox_delivery_leg(
        &self,
        msg: &OutboxMessage,
        parent: ProcessId,
        pid: u32,
    ) -> Result<Option<DeliveryLeg>, EngineError> {
        self.load_delivery_leg(&delivery_index(msg, parent, pid), pid)
            .await
    }

    /// Prefer the signed partner receipt when a local handoff also exists.
    ///
    /// # Errors
    /// Returns a storage error or a malformed retained record.
    #[must_use = "a missing receipt keeps the leg outstanding"]
    pub async fn delivery_leg(
        &self,
        parent: ProcessId,
        pid: u32,
    ) -> Result<Option<DeliveryLeg>, EngineError> {
        self.load_delivery_leg(&format!("delivery/{parent}/{pid}"), pid)
            .await
    }

    /// Look up the receipt for one issued 44038 or 55038 on the tenant's application.
    #[must_use = "a missing receipt leaves the notice without delivery evidence"]
    pub async fn displacement_delivery(
        &self,
        parent: ProcessId,
        pid: u32,
        cause: EventId,
        recipient: &str,
    ) -> Result<Option<DeliveryLeg>, EngineError> {
        if !matches!(pid, 44_038 | 55_038) {
            return Err(EngineError::store("expected a displacement notice PID"));
        }
        let leg = self
            .load_delivery_leg(&displacement_index(parent, pid, cause), pid)
            .await?;
        if leg
            .as_ref()
            .is_some_and(|leg| leg.cause_event_id != cause || leg.recipient != recipient)
        {
            return Err(EngineError::store(
                "receipt does not match the displacement notice",
            ));
        }
        Ok(leg)
    }

    async fn load_delivery_leg(
        &self,
        prefix: &str,
        pid: u32,
    ) -> Result<Option<DeliveryLeg>, EngineError> {
        if let Some(bytes) = self
            .store
            .kv_get(AS4_EVIDENCE, &self.key(&format!("{prefix}/signed")))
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
                .ok_or_else(|| EngineError::store("indexed partner receipt is missing"))?;
            return binding.leg(pid, &record).map(Some);
        }
        let Some(bytes) = self
            .store
            .kv_get(AS4_EVIDENCE, &self.key(&format!("{prefix}/local")))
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

    /// The self-addressed message whose in-process delivery caused `msg`: the
    /// receipt on the event that queued it names that message.
    #[must_use = "a cycle is only visible through its cause"]
    pub(crate) async fn local_cause(
        &self,
        msg: &OutboxMessage,
    ) -> Result<Option<OutboxMessageId>, EngineError> {
        Ok(self
            .store
            .load(&msg.stream_id)
            .await?
            .iter()
            .find(|e| e.event_id == msg.causation_event_id)
            .and_then(|e| e.receipt_key.as_deref())
            .and_then(|receipt| receipt.strip_prefix("local-delivery:"))
            .and_then(|rest| rest.split(':').next())
            .and_then(|id| id.parse::<uuid::Uuid>().ok())
            .map(OutboxMessageId::from_uuid))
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
                &self.key(&format!("{}/local", delivery_index(msg, parent, pid))),
                &bytes,
            )
            .await?;
        self.apply_first_sender_receipt(msg).await
    }

    #[must_use = "the recipient event must match the delivered market message"]
    async fn local_leg(
        &self,
        pid: u32,
        binding: &DeliveryBinding,
    ) -> Result<DeliveryLeg, EngineError> {
        let receipt_key = Self::local_receipt_key(binding.outbox_id);
        let matches = self
            .store
            .as_process_registry()
            .lookup_correlated(self.tenant, &receipt_key)
            .await?;
        let [identity] = matches.as_slice() else {
            return Err(EngineError::store(
                "local delivery lacks its unique recipient commit",
            ));
        };
        let history = self.store.load(identity.stream_id()).await?;
        let equipment_validation = match pid {
            17_009 => Some("WimGeraeteubernahmeValidationPassed"),
            35_001 => Some("PreisanfrageValidationPassed"),
            _ => None,
        };
        if let Some(expected) = equipment_validation
            && !history.iter().any(|e| {
                e.event_type.as_ref() == expected
                    && e.payload["data"]["message_ref"] == binding.message_id
            })
        {
            return Err(EngineError::store(
                "equipment request did not pass the incumbent’s validation",
            ));
        }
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
                    (44_001 | 44_004 | 44_007 | 44_016, "GasSupplierChangeInitiated") => {
                        data["pruefidentifikator"] == pid
                            && data["sender"] == binding.sender
                            && data["receiver"] == binding.recipient
                            && data["message_ref"] == binding.message_id
                    }
                    (55_607, "GenerationSupplierAssignmentReceived") => {
                        data["sender"] == binding.sender
                            && data["receiver"] == binding.recipient
                            && data["message_ref"] == binding.message_id
                    }
                    (55_607, "AnkuendigungZuordnungLfAnkuendigungErhalten")
                    | (55_007, "LfAbmeldungAnkuendigungErhalten") => {
                        data["pruefidentifikator"] == pid
                            && data["sender"] == binding.sender
                            && data["receiver"] == binding.recipient
                            && data["message_ref"] == binding.message_id
                    }
                    (17_009, "WimGeraeteubernahmeOrdersEmpfangen") => {
                        data["pid"] == pid
                            && data["msbn"] == binding.sender
                            && data["msba"] == binding.recipient
                            && data["message_ref"] == binding.message_id
                    }
                    (35_001, "PreisanfrageAnfrageErhalten") => {
                        data["pruefidentifikator"] == pid
                            && data["sender"] == binding.sender
                            && data["receiver"] == binding.recipient
                            && data["message_ref"] == binding.message_id
                    }
                    (21_029, "WimErsteinbauVorabinformationEmpfangen") => {
                        data["gmsb"] == binding.sender
                            && data["wmsb"] == binding.recipient
                            && data["message_ref"] == binding.message_id
                    }
                    (55_002 | 55_078, "LfAnmeldungAntwortReceived") => {
                        application_parties_match
                            && data["accepted"] == true
                            && data["response_pid"] == pid
                            && data["response_ref"] == binding.message_id
                    }
                    (55_240, "EmobAnfrageErhalten") => {
                        data["pruefidentifikator"] == pid
                            && data["sender"] == binding.sender
                            && data["receiver"] == binding.recipient
                            && event.payload["message_ref"] == binding.message_id
                    }
                    (55_037 | 55_038, "ZuordnungsmeldungEmpfangen")
                    | (44_037 | 44_038, "GasZuordnungsmeldungEmpfangen")
                        if event.receipt_key.as_deref() == Some(receipt_key.as_str()) =>
                    {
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
                    "local delivery receipt lacks its matching committed market message",
                )
            })?;
        Ok(DeliveryLeg {
            kind: DeliveryKind::Local,
            pid,
            recipient: binding.recipient.clone(),
            outbox_id: binding.outbox_id,
            cause_event_id: binding.cause_event_id,
            message_id: binding.message_id.clone(),
            receipt_id: None,
            received_at: event.received_at.ok_or_else(|| {
                EngineError::store("local recipient event lacks its receipt time")
            })?,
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
        let pinned = self
            .get(&format!("in/{local}/{id}"))
            .await?
            .ok_or_else(|| EngineError::store("AS4 accepted leg missing"))?;
        if pinned.record_id() != id
            || pinned.message_id() != record.message_id()
            || pinned.handed_off_at().is_none()
            || market_receipt(&pinned, asx::Direction::Inbound, local, record.partner()).is_none()
        {
            return Err(EngineError::store(
                "AS4 receipt does not identify this accepted inbound message",
            ));
        }
        Ok(pinned)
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
