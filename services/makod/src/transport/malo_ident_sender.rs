//! MaLo-ID callbacks reference the authenticated request. A positive
//! delivery publishes its ERP notice and continuation in the same commit.

use std::collections::HashMap;
use std::sync::Arc;

use energy_api::client::malo_ident::MaloIdentClient;
use energy_api::models::electricity::{IdentificationParameter, MaloIdentResultNegative};
use energy_api::server::malo_ident::MaloRegistry as _;
use mako_engine::builder::As4Sender;
use mako_engine::error::EngineError;
use mako_engine::ids::OutboxMessageId;
use mako_engine::outbox::OutboxMessage;
use mako_engine::payload::{MaloIdentifiedPayload, OutboundPayload};
use mako_engine::store_slatedb::SlateDbStore;
use reqwest::{Client, Url};
use serde::Deserialize;
use time::OffsetDateTime;
use tracing::{info, warn};
use uuid::Uuid;

use crate::malo_cache::{MaloIdentResolved, MaloIdentResultCache, SlateDbMaloCache};
use crate::verzeichnisdienst_worker::VerzeichnisdienstLookup;

// ── Payload shape ─────────────────────────────────────────────────────────────

/// Serialised payload of a `MaloIdentCallback` outbox message.
#[derive(Debug, Deserialize)]
struct MaloIdentCallbackPayload {
    tx_id: Uuid,
    tenant_id: String,
    sender_market_partner_id: rubo4e::identifiers::MarktpartnerId,
    params: IdentificationParameter,
}

/// The identities of the `MaloIdentCallback` entry a notification follows.
struct OriginOfCallback {
    stream_id: mako_engine::ids::StreamId,
    process_id: mako_engine::ids::ProcessId,
    tenant_id: mako_engine::ids::TenantId,
    correlation_id: mako_engine::ids::CorrelationId,
    conversation_id: mako_engine::ids::ConversationId,
    causation_event_id: mako_engine::ids::EventId,
}

/// The ERP adapter binds this lookup result to its native event schema.
fn malo_identified_entry(
    payload: MaloIdentifiedPayload,
    origin: OriginOfCallback,
) -> OutboxMessage {
    OutboxMessage {
        message_id: OutboxMessageId::new(),
        stream_id: origin.stream_id,
        process_id: origin.process_id,
        tenant_id: origin.tenant_id,
        correlation_id: origin.correlation_id,
        conversation_id: origin.conversation_id,
        causation_event_id: origin.causation_event_id,
        message_type: <MaloIdentifiedPayload as OutboundPayload>::MESSAGE_TYPE.into(),
        recipient: payload.sender_market_partner_id.as_str().into(),
        payload: serde_json::to_value(&payload).expect("a MaloIdentified payload serialises"),
        payload_schema: None,
        created_at: OffsetDateTime::now_utc(),
        occurred_at: None,
        deliver_after: None,
        attempt_count: 0,
        first_attempt_at: None,
        workflow_name: "".into(),
        format_version: None,
        trace_context: mako_engine::trace_ctx::current().map(Into::into),
        // A counterparty's callback: the system acts.
        akteur: mako_engine::envelope::Eingriffsklasse::System,
        antwort: None,
    }
}

// ── MaloIdentSender ───────────────────────────────────────────────────────────

/// Outbox sender that delivers `MaloIdentCallback` messages to the LF.
///
/// ## URL resolution
///
/// The LF's API-Webdienste Strom base URL is resolved in priority order:
///
/// 1. **Static override** (`partner_urls`) — populated from `--maloid-partner
///    MP-ID=URL` CLI flags. Takes precedence over all other sources.  Useful
///    for testing and as a fallback when the Verzeichnisdienst is unreachable.
/// 2. **Verzeichnisdienst** (`verzeichnisdienst`) — when configured, performs
///    a live BDEW Verzeichnisdienst lookup and caches the result in the partner
///    store for future deliveries.
///
/// After a positive callback is delivered:
/// - A `MaloIdentified` outbox message is written to the `OutboxStore` so
///   the [`OutboxErpWorker`] can forward the event to the ERP system.
/// - The resolved `(tx_id, malo_id, nb_mp_id)` is persisted to the
///   [`MaloIdentResultCache`] so the ERP can trigger
///   `maloid.lieferbeginn.fortsetzen` using only the `tx_id`.
///
/// Instantiate once and pass to the `OutboxWorker`.
///
/// [`OutboxErpWorker`]: crate::erp_adapter::OutboxErpWorker
#[derive(Clone)]
pub struct MaloIdentSender {
    cache: SlateDbMaloCache,
    http_client: Client,
    /// EMT.API key and certificate for content-layer signing, when configured.
    ///
    /// `None` sends the callback unsigned, which a counterparty is entitled to
    /// refuse. That is a deployment choice the startup records, not one this
    /// sender makes per call.
    signing: Option<crate::transport::webdienste::ContentSigning>,
    /// Static overrides: MP-ID → callback base URL.
    ///
    /// Takes priority over Verzeichnisdienst lookups.  Configure via
    /// `--maloid-partner <MP-ID>=<URL>`.
    partner_urls: Arc<HashMap<String, Url>>,
    /// Optional Verzeichnisdienst lookup for dynamic URL discovery.
    ///
    /// When `None`, only the static `partner_urls` map is used.
    verzeichnisdienst: Option<VerzeichnisdienstLookup>,
    /// Store used to write the `MaloIdentified` ERP outbox event after a
    /// successful positive callback delivery.
    outbox_store: SlateDbStore,
    /// Store for `tx_id → MaloIdentResolved` mappings — enables the ERP to
    /// use `maloid.lieferbeginn.fortsetzen` without pre-supplying the malo_id.
    result_cache: MaloIdentResultCache,
}

impl MaloIdentSender {
    /// Create a new sender.
    ///
    /// - `partner_urls`: static MP-ID → URL overrides (`--maloid-partner`).
    /// - `verzeichnisdienst`: optional live Verzeichnisdienst lookup.
    /// - `outbox_store`: store for `MaloIdentified` ERP events.
    #[must_use]
    pub fn new(
        cache: SlateDbMaloCache,
        http_client: Client,
        partner_urls: HashMap<String, Url>,
        verzeichnisdienst: Option<VerzeichnisdienstLookup>,
        outbox_store: SlateDbStore,
        signing: Option<crate::transport::webdienste::ContentSigning>,
    ) -> Self {
        let result_cache = MaloIdentResultCache::new(outbox_store.clone());
        Self {
            cache,
            http_client,
            signing,
            partner_urls: Arc::new(partner_urls),
            verzeichnisdienst,
            outbox_store,
            result_cache,
        }
    }
}

impl As4Sender for MaloIdentSender {
    /// Wire transport: everything except the ERP notifier's own messages.
    ///
    /// See [`crate::core::erp_adapter::is_erp_notification`] — both consumers of
    /// the shared outbox read the rule from there.
    fn handles(&self, msg: &OutboxMessage) -> bool {
        !crate::core::erp_adapter::is_erp_notification(&msg.message_type)
    }

    fn send(
        &self,
        msg: &OutboxMessage,
    ) -> impl std::future::Future<Output = Result<(), EngineError>> + Send {
        let cache = self.cache.clone();
        let http_client = self.http_client.clone();
        let signing = self.signing.clone();
        let partner_urls: Arc<HashMap<String, Url>> = Arc::clone(&self.partner_urls);
        let verzeichnisdienst = self.verzeichnisdienst.clone();
        let outbox_store = self.outbox_store.clone();
        let result_cache = self.result_cache.clone();
        let message_type = msg.message_type.to_string();
        let payload = msg.payload.clone();
        let message_id = msg.message_id.to_string();
        let initial = msg.message_id.as_uuid();
        let retry = (msg.attempt_count > 0).then_some(initial);
        let transaction = if retry.is_some() {
            Uuid::new_v4()
        } else {
            initial
        };
        let resolved_at = msg.first_attempt_at.unwrap_or(msg.created_at);
        // Capture correlation metadata for the downstream ERP outbox entry.
        let orig_stream_id = msg.stream_id.clone();
        let orig_process_id = msg.process_id;
        let orig_tenant_id = msg.tenant_id;
        let orig_correlation_id = msg.correlation_id;
        let orig_conversation_id = msg.conversation_id;
        let orig_causation_id = msg.causation_event_id;

        async move {
            if message_type != "MaloIdentCallback" {
                // Log and acknowledge — no AS4 gateway wired for other types yet.
                warn!(
                    message_id,
                    message_type,
                    "MaloIdentSender: non-MaloIdentCallback message — \
                     AS4 gateway not wired"
                );
                return Ok(());
            }

            let cb: MaloIdentCallbackPayload = serde_json::from_value(payload)
                .map_err(|e| EngineError::outbox(format!("invalid MaLo-ID callback: {e}")))?;
            if cb.tenant_id != orig_tenant_id.to_string() {
                return Err(EngineError::outbox("MaLo-ID callback tenant mismatch"));
            }

            // Resolve the LF's callback base URL.
            //
            // Priority:
            //   1. Static CLI override (`--maloid-partner MP-ID=URL`)
            //   2. Verzeichnisdienst lookup (caches result in partner store)
            let lf_base_url: Url =
                if let Some(url) = partner_urls.get(cb.sender_market_partner_id.as_ref()) {
                    url.clone()
                } else if let Some(ref vz) = verzeichnisdienst {
                    match vz
                        .lookup_malo_ident_url(cb.sender_market_partner_id.as_ref())
                        .await
                    {
                        Ok(Some(url)) => url,
                        Ok(None) => {
                            return Err(EngineError::transient_outbox(
                                "no MaLo-ID callback route in directory",
                            ));
                        }
                        Err(e) => {
                            warn!(
                                tx_id         = %cb.tx_id,
                                lf_partner_id = %cb.sender_market_partner_id,
                                error         = %e,
                                "MaloIdentCallback: Verzeichnisdienst lookup error — \
                                 rescheduling for retry"
                            );
                            return Err(EngineError::Transport {
                                endpoint: "verzeichnisdienst".into(),
                                message: e.to_string(),
                            });
                        }
                    }
                } else {
                    warn!(
                        tx_id         = %cb.tx_id,
                        lf_partner_id = %cb.sender_market_partner_id,
                        "MaloIdentCallback: no callback URL for this LF and Verzeichnisdienst \
                         not configured. Add --maloid-partner {}=<URL> or \
                         --verzeichnisdienst-url <URL>.",
                        cb.sender_market_partner_id
                    );
                    return Err(EngineError::transient_outbox(
                        "missing MaLo-ID callback route",
                    ));
                };

            // The Inhaltsdatensicherung of Regelungen zum Übertragungsweg für
            // API-Webdienste 1.2, Kap. 3.3 applies to the MaLo Identification
            // API. Without the key the callback goes out unsigned, which the
            // counterparty is entitled to refuse — so the key's absence is a
            // deployment choice recorded at startup, not a per-call fallback
            // decided here.
            let client = MaloIdentClient::new(lf_base_url, http_client);
            let client = match signing.as_ref() {
                Some(s) => client.with_signing(s.key.clone(), &s.cert_der),
                None => client,
            };

            let now_dt = OffsetDateTime::now_utc()
                .format(&time::format_description::well_known::Rfc3339)
                .map_err(|e| EngineError::outbox(e.to_string()))?;

            // A retry can outlive a cache update. Never send two different
            // answers under the same callback identity.
            let answer = cache
                .lookup(&cb.tenant_id, &cb.params)
                .await
                .map_err(|e| EngineError::transient_store(e.to_string()))?;
            use sha2::{Digest as _, Sha256};
            const ANSWERS: mako_engine::store_slatedb::KvNamespace =
                mako_engine::store_slatedb::KvNamespace::new("malo-ident-answer/");
            let key = format!("{orig_tenant_id}/{initial}");
            let digest = Sha256::digest(
                serde_json::to_vec(&answer).map_err(|e| EngineError::outbox(e.to_string()))?,
            );
            outbox_store
                .kv_put_if_absent(ANSWERS, &key, &digest)
                .await?;
            if outbox_store.kv_get(ANSWERS, &key).await?.as_deref() != Some(&digest[..]) {
                return Err(EngineError::outbox("MaLo-ID answer changed during retry"));
            }
            match answer {
                Some(result) => {
                    let malo_id_str = result.data_market_location.malo_id.as_ref().to_owned();

                    let at = OffsetDateTime::parse(
                        &cb.params.identification_date_time,
                        &time::format_description::well_known::Rfc3339,
                    )
                    .map_err(|_| EngineError::outbox("invalid identificationDateTime"))?;
                    let nb_mp_id_str = crate::malo_cache::operator_at(&result, at)
                        .map_err(EngineError::outbox)?
                        .to_string();

                    info!(
                        tx_id     = %cb.tx_id,
                        tenant_id = %cb.tenant_id,
                        malo_id   = %malo_id_str,
                        lf        = %cb.sender_market_partner_id,
                        "MaloIdentCallback: MaLo found — delivering positive callback to LF"
                    );
                    client
                        .send_positive_response(transaction, &now_dt, cb.tx_id, &result, retry)
                        .await
                        .map_err(|e| EngineError::Transport {
                            endpoint: "maloid-callback".into(),
                            message: e.to_string(),
                        })?;
                    info!(tx_id = %cb.tx_id, "MaloIdentCallback: positive callback delivered");

                    // Write MaloIdentified ERP outbox entry so OutboxErpWorker
                    // delivers the resolved MaLo data to the ERP system.
                    let erp_msg = malo_identified_entry(
                        MaloIdentifiedPayload {
                            tx_id: cb.tx_id.to_string(),
                            malo_id: malo_id_str.clone(),
                            nb_mp_id: nb_mp_id_str.clone(),
                            sender_market_partner_id: cb.sender_market_partner_id.to_string(),
                            tenant_id: cb.tenant_id.clone(),
                        },
                        OriginOfCallback {
                            stream_id: orig_stream_id,
                            process_id: orig_process_id,
                            tenant_id: orig_tenant_id,
                            correlation_id: orig_correlation_id,
                            conversation_id: orig_conversation_id,
                            causation_event_id: orig_causation_id,
                        },
                    );
                    let resolved = MaloIdentResolved {
                        tx_id: cb.tx_id.to_string(),
                        malo_id: malo_id_str,
                        nb_mp_id: nb_mp_id_str,
                        resolved_at,
                    };
                    result_cache.publish_result(&resolved, &erp_msg).await?;
                }
                None => {
                    info!(
                        tx_id     = %cb.tx_id,
                        tenant_id = %cb.tenant_id,
                        lf        = %cb.sender_market_partner_id,
                        "MaloIdentCallback: MaLo not found — delivering negative callback to LF"
                    );
                    // E_0594 / A10: "Marktlokation konnte nicht eindeutig identifiziert werden"
                    let negative = MaloIdentResultNegative {
                        decision_tree: "E_0594".to_owned(),
                        response_code: "A10".to_owned(),
                        reason: Some(
                            "No market location found for the supplied identification parameters."
                                .to_owned(),
                        ),
                        network_operator: None,
                    };
                    client
                        .send_negative_response(transaction, &now_dt, cb.tx_id, &negative, retry)
                        .await
                        .map_err(|e| EngineError::Transport {
                            endpoint: "maloid-callback".into(),
                            message: e.to_string(),
                        })?;
                    info!(tx_id = %cb.tx_id, "MaloIdentCallback: negative callback delivered");
                }
            }

            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The notification names the transaction and the MaLo, which is not a
    /// BO4E `Marktlokation` — so it claims no schema, and it reads back as the
    /// struct it was written from.
    #[test]
    fn the_malo_identified_notification_claims_no_bo4e_schema() {
        let entry = malo_identified_entry(
            MaloIdentifiedPayload {
                tx_id: "tx-1".to_owned(),
                malo_id: "51238696012".to_owned(),
                nb_mp_id: "9900000000001".to_owned(),
                sender_market_partner_id: "9900000000003".to_owned(),
                tenant_id: "tenant".to_owned(),
            },
            OriginOfCallback {
                stream_id: mako_engine::ids::StreamId::new("process/t/p"),
                process_id: mako_engine::ids::ProcessId::new(),
                tenant_id: mako_engine::ids::TenantId::new(),
                correlation_id: mako_engine::ids::CorrelationId::new(),
                conversation_id: mako_engine::ids::ConversationId::new(),
                causation_event_id: mako_engine::ids::EventId::new(),
            },
        );
        assert_eq!(entry.payload_schema, None);
        let payload = MaloIdentifiedPayload::from_payload(&entry.payload).expect("typed");
        assert_eq!(payload.malo_id, "51238696012");
        assert_eq!(&*entry.message_type, "MaloIdentified");
    }
    #[tokio::test]
    async fn callback_retries_keep_the_original_request_and_one_erp_continuation() {
        use axum::http::{HeaderMap, StatusCode, Uri};
        use mako_engine::ids::{
            ConversationId, CorrelationId, EventId, ProcessId, StreamId, TenantId,
        };
        use mako_engine::outbox::OutboxStore as _;
        use serde_json::json;
        let db = SlateDbStore::open_in_memory().await.unwrap();
        let tenant = TenantId::new();
        let cache = SlateDbMaloCache::new(db.clone(), tenant);
        let lf = "9900357000004";
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap())
            .parse()
            .unwrap();
        let (sent, mut seen) = tokio::sync::mpsc::unbounded_channel();
        let app = axum::Router::new().fallback(move |uri: Uri, headers: HeaderMap| {
            sent.send((uri, headers)).unwrap();
            async { StatusCode::ACCEPTED }
        });
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let sender = MaloIdentSender::new(
            cache.clone(),
            Client::new(),
            HashMap::from([(lf.into(), url)]),
            None,
            db.clone(),
            None,
        );
        let record = serde_json::from_value(serde_json::json!({
            "dataMarketLocation":{
                "maloId":"51238696012", "energyDirection":"consumption",
                "measurementTechnologyClassification":"conventionalMeasuringSystem",
                "optionalChangeForecastBasis":"notPossible", "dataMarketLocationProperties":[],
                "dataMarketLocationNetworkOperators":[
                    {"marketPartnerId":"9900357000003","executionTimeFrom":"2026-01-01T00:00:00Z","executionTimeUntil":"2027-01-01T00:00:00Z"},
                    {"marketPartnerId":"9900357000004","executionTimeFrom":"2027-01-01T00:00:00Z"}
                ], "dataMarketLocationTransmissionSystemOperators":[]
            }
        })).unwrap();
        cache.upsert(&record).await.unwrap();
        let request = Uuid::new_v4();
        let mut msg = OutboxMessage::new(
            StreamId::new("api-webdienste/maloid"),
            ProcessId::new(),
            tenant,
            CorrelationId::new(),
            ConversationId::new(),
            EventId::new(),
            "MaloIdentCallback",
            "internal://malo-ident-callback",
            json!({"tenant_id":tenant.to_string(),"sender_market_partner_id":lf,"tx_id":request,
                "params":{"identificationDateTime":"2026-10-01T00:00:00Z","energyDirection":"consumption",
                "identificationParameterId":{"maloId":"51238696012"},"identificationParameterAddress":{}}}),
        );
        let initial = msg.message_id.to_string();
        for attempt in 0..2 {
            msg.attempt_count = attempt;
            sender.send(&msg).await.unwrap();
            let (uri, headers) = seen.recv().await.unwrap();
            assert_eq!(uri.path(), "/maloId/dataForMarketLocationPositive/v1");
            assert_eq!(uri.query().unwrap(), format!("referenceId={request}"));
            if attempt == 0 {
                assert_eq!(headers["transactionId"], initial);
                assert!(!headers.contains_key("initialTransactionId"));
            } else {
                assert_ne!(headers["transactionId"], initial);
                assert_eq!(headers["initialTransactionId"], initial);
            }
        }
        let resolved = sender
            .result_cache
            .get_result(&tenant.to_string(), &request.to_string())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(resolved.nb_mp_id, "9900357000003");
        assert_eq!(db.pending_now(10).await.unwrap().len(), 1);
        cache.remove("51238696012").await.unwrap();
        assert!(sender.send(&msg).await.is_err());
        assert!(seen.try_recv().is_err());
        server.abort();
    }
}
