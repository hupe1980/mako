//! Evidence for each EDIFACT interchange member at its local AS4 endpoint.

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
