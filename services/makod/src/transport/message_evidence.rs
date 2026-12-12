//! Evidence for each EDIFACT interchange member at its local AS4 endpoint.

use base64::Engine as _;
use edi_energy::{AnyMessage, EdiEnergyMessage as _};
use mako_engine::{
    error::EngineError,
    ids::{ConversationId, CorrelationId, EventId, ProcessId, StreamId, TenantId},
    outbox::OutboxMessage,
    store_slatedb::{KvNamespace, SlateDbStore},
};
use sha2::{Digest as _, Sha256};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

const RAW: KvNamespace = KvNamespace::new("marketwire/");
const PUBLISHED: KvNamespace = KvNamespace::new("marketwire-notice/");
const PAKET_ORIGIN: KvNamespace = KvNamespace::new("paket-origin/");

/// Bind a Paket change only at the authenticated AS4 handoff, before dispatch.
#[must_use = "an unbound source must not enter the workflow"]
pub(crate) async fn bind_paket_origin(
    store: &SlateDbStore,
    tenant: TenantId,
    receipt: &str,
    archive: &str,
    record: &asx::AuditRecord,
    msg: &AnyMessage,
) -> Result<(), EngineError> {
    if msg.detect_pruefidentifikator().ok().map(|p| p.as_u32()) != Some(55_691) {
        return Ok(());
    }
    let audit =
        serde_json::to_value(record).map_err(|e| EngineError::Serialization(e.to_string()))?;
    let AnyMessage::Utilmd(u) = msg else {
        unreachable!()
    };
    let sender = u
        .sender()
        .and_then(|n| n.party_id.as_deref())
        .unwrap_or_default();
    let receiver = u
        .receiver()
        .and_then(|n| n.party_id.as_deref())
        .unwrap_or_default();
    if audit["protocol"] != "as4"
        || audit["direction"] != "inbound"
        || audit["outcome"] != "accepted"
        || audit["partner"] != sender
        || audit["local_party"] != receiver
        || audit["signal"]["signed"] != true
        || audit["signer"]["certificate_der"]
            .as_str()
            .is_none_or(str::is_empty)
    {
        return Err(EngineError::Deserialization(
            "Paket change lacks authenticated NBA evidence".into(),
        ));
    }
    let wire = raw(store, tenant, archive)
        .await?
        .ok_or_else(|| EngineError::store("missing Paket archive"))?;
    let origin = mako_markt::repository::PaketOrigin {
        process_id: None,
        tenant: tenant.to_string(),
        malo_id: u
            .transactions()
            .first()
            .and_then(|t| t.marktlokation())
            .unwrap_or_default()
            .parse()
            .map_err(|e| EngineError::Deserialization(format!("invalid Paket MaLo: {e}")))?,
        nba: sender
            .parse()
            .map_err(|e| EngineError::Deserialization(format!("invalid Paket NBA: {e}")))?,
        receiver: receiver
            .parse()
            .map_err(|e| EngineError::Deserialization(format!("invalid Paket receiver: {e}")))?,
        pid: 55_691,
        fv: crate::ingest_dispatcher::detect_format_version(msg).to_string(),
        receipt_ref: receipt.to_owned(),
        receipt_digest: archive.to_owned(),
        wire_base64: base64::engine::general_purpose::STANDARD.encode(&wire),
        audit,
    };
    let bytes =
        serde_json::to_vec(&origin).map_err(|e| EngineError::Serialization(e.to_string()))?;
    let key = format!("{tenant}/{receipt}");
    store.kv_put_if_absent(PAKET_ORIGIN, &key, &bytes).await?;
    if store.kv_get(PAKET_ORIGIN, &key).await?.as_deref() != Some(bytes.as_slice()) {
        return Err(EngineError::store("Paket receipt binding conflicts"));
    }
    Ok(())
}

#[must_use = "a missing authenticated source must refuse dispatch"]
pub(crate) async fn paket_origin(
    store: &SlateDbStore,
    tenant: TenantId,
    receipt: &str,
) -> Result<mako_markt::repository::PaketOrigin, EngineError> {
    let bytes = store
        .kv_get(PAKET_ORIGIN, &format!("{tenant}/{receipt}"))
        .await?
        .ok_or_else(|| {
            EngineError::Deserialization("55691 requires authenticated AS4 origin".into())
        })?;
    serde_json::from_slice(&bytes).map_err(|e| EngineError::Deserialization(e.to_string()))
}

pub(crate) struct MarketExchange<'a> {
    pub(crate) from: &'a str,
    pub(crate) to: &'a str,
    pub(crate) leg: &'a str,
    pub(crate) archive: String,
    pub(crate) time: OffsetDateTime,
    pub(crate) sent: bool,
}

impl MarketExchange<'_> {
    /// Store the exact interchange before exposing its digest as a read reference.
    pub(crate) async fn archive(
        store: &SlateDbStore,
        tenant: TenantId,
        wire: &[u8],
    ) -> Result<String, EngineError> {
        let digest = hex::encode(Sha256::digest(wire));
        store
            .kv_put_if_absent(RAW, &format!("{tenant}/{digest}"), wire)
            .await?;
        Ok(digest)
    }

    pub(crate) async fn record(
        &self,
        store: &SlateDbStore,
        tenant: TenantId,
        index: usize,
        msg: &AnyMessage,
        process: Option<ProcessId>,
    ) -> Result<(), EngineError> {
        let Some(kind) = msg.try_message_type() else {
            return Ok(());
        };
        let direction = if self.sent { "sent" } else { "received" };
        let tx = match msg {
            AnyMessage::Utilmd(utilmd) => match utilmd.transactions() {
                [tx] => Some(tx),
                _ => None,
            },
            _ => None,
        };
        let instant = |qualifier: &str| {
            let dtm = tx?.dtm.iter().find(|d| {
                d.qualifier == qualifier && matches!(d.format.as_deref(), Some("303" | "304"))
            })?;
            crate::adapters::parse_dtm_datetime(dtm.value.as_deref()?, dtm.format.as_deref())?
                .format(&Rfc3339)
                .ok()
        };
        let malo = tx
            .and_then(|tx| tx.marktlokation())
            .and_then(|id| id.parse::<rubo4e::identifiers::MaloId>().ok());
        let data = serde_json::json!({
            "message": kind.as_str(), "check_id": msg.detect_pruefidentifikator().ok().map(|p| p.as_u32()),
            "direction": direction, "from": self.from, "to": self.to,
            "reference": msg.message_ref(), "archive_id": self.archive, "process": process,
            "market_location": malo, "delivery_start": instant("92"), "delivery_end": instant("93"),
        });
        // Unrouted members still need an outbox owner. Only a proven local workflow appears on the wire.
        let owner = process.unwrap_or_default();
        let mut notice = OutboxMessage::new(
            StreamId::for_process(tenant, &owner),
            owner,
            tenant,
            CorrelationId::new(),
            ConversationId::new(),
            EventId::new(),
            if self.sent {
                "MessageSent"
            } else {
                "MessageReceived"
            },
            "erp",
            data,
        );
        notice.occurred_at = Some(self.time);
        let key = format!("{tenant}/{direction}/{}/{index}", self.leg);
        store.enqueue_evidence_once(PUBLISHED, &key, &notice).await
    }
}

pub(crate) async fn raw(
    store: &SlateDbStore,
    tenant: TenantId,
    digest: &str,
) -> Result<Option<Vec<u8>>, EngineError> {
    if digest.len() != 64
        || !digest
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
    {
        return Ok(None);
    }
    store.kv_get(RAW, &format!("{tenant}/{digest}")).await
}
