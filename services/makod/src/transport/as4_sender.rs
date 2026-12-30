//! BDEW AS4 outbound delivery for the Mako outbox.
//!
//! [`BdewAs4Sender`] is wired to the `OutboxWorker` whenever AS4 is
//! configured (every `[[party]]` carries `[party.as4]`). Without it, outbound
//! EDIFACT goes to the development webhook or, under `allow_no_signing`, is not
//! delivered.
//!
//! ## Design
//!
//! ```text
//! OutboxWorker::run()            stamps first_attempt_at durably, once
//!   → BdewAs4Sender::send(OutboxMessage)
//!       ├── MaloIdentCallback / NetzzugangAntrag → their own senders
//!       ├── linked Lieferbeginn confirmation   → signed AS4 delivery
//!       ├── other messages to an own MP-ID     → in-process loopback
//!       └── EDIFACT to a partner
//!             1. look up the [[as4.partner]] (endpoint + encryption cert)
//!             2. render the Übertragungsdatei, run the AHB gate
//!             3. pick the As4 client of the interchange's sender (UNB DE0004)
//!             4. Message::to(partner).service(MP)
//!                  .message_id("{outbox id}@{domain}")
//!                  .timestamp(first_attempt_at)  — identical on every retry
//!             5. As4::send → Verified<Receipt>   (sign, encrypt, POST, verify)
//!             6. keep receipt.evidence(), then acknowledge
//!             Err → retry inside the 72 h window, or dead-letter
//! ```
//!
//! ## Partners
//!
//! Every trading partner is a `[[as4.partner]]` with an endpoint and an
//! encryption certificate. A message for an unknown or receive-only recipient
//! is dead-lettered immediately (permanent `PartnerUnknown` error).
//!
//! ## Payload encoding
//!
//! `OutboxMessage.payload` is a domain-intent JSON value produced by workflow
//! `handle` implementations. This layer calls [`edifact_renderer::render_to_wire_bytes`]
//! to convert the JSON to BDEW-conformant EDIFACT wire bytes before handing them
//! to the AS4 transport.
//!
//! When no wire-format renderer exists for a message type the renderer returns
//! [`RenderError::InsufficientPayload`], and [`BdewAs4Sender`] **dead-letters
//! the entry permanently**. It does not fall back to putting the domain JSON on
//! the wire: a non-EDIFACT payload would breach BDEW MaKo interoperability, and
//! retrying could never succeed. [`WebhookEdifactSender`] — the development
//! transport, which delivers to an operator's own endpoint rather than to the
//! regulated network — does send the JSON, with a `warn!`.
//!
//! Every rendered message additionally passes a pre-send conformance gate: it is
//! parsed back and validated against its own release profile — an error or a
//! Formatbedingung finding refuses it — and a failure is permanent for the same
//! reason.
//!
//! [`RenderError::InsufficientPayload`]: crate::edifact_renderer::RenderError::InsufficientPayload

use std::sync::Arc;

use mako_as4::bdew_action_from_str;
use mako_engine::builder::As4Sender;
use mako_engine::dead_letter::DeadLetterReason;
use mako_engine::error::EngineError;
use mako_engine::metrics::EngineMetrics;
use mako_engine::outbox::OutboxMessage;

use crate::as4_clients::As4Clients;
use crate::as4_evidence::As4Evidence;

use crate::edifact_renderer;
use crate::malo_ident_sender::MaloIdentSender;
use crate::party_registry::MpIdRegistry;

// ── WebhookEdifactSender ──────────────────────────────────────────────────────

#[derive(serde::Serialize, schemars::JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct EdifactOutbound<'a> {
    message_type: &'a str,
    recipient: &'a str,
    edifact: &'a str,
}

impl mako_service::EventPayload for EdifactOutbound<'_> {
    const TYPE: &'static str = mako_events::mako::EDIFACT_OUTBOUND;
}

/// An [`As4Sender`] that POSTs outbound EDIFACT messages to an HTTP webhook
/// instead of using the BDEW AS4 transport.
///
/// Each message is rendered to EDIFACT wire bytes and delivered as a
/// **[CloudEvents 1.0](https://cloudevents.io) structured-mode JSON** POST:
///
/// ```text
/// POST <webhook_url>
/// Content-Type: application/cloudevents+json
///
/// {
///   "specversion": "1.0",
///   "type": "de.mako.engine.edifact.outbound",
///   "source": "urn:mako:makod:tenant:<tenant_id>",
///   "id": "<message_id>",
///   "subject": "<process_id>",
///   "makomessagetype": "UTILMD",
///   "makorecipient": "<recipient_gln>",
///   "data": {
///     "message_type": "UTILMD",
///     "recipient": "<gln>",
///     "edifact": "UNB+…'UNZ+…'"
///   }
/// }
/// ```
///
/// `MaloIdentCallback` messages are routed to the embedded
/// [`MaloIdentSender`], as on the AS4 path.
///
/// Intended for development / ERP integration without an AS4 infrastructure.
/// In production, use [`BdewAs4Sender`].
#[derive(Clone)]
pub struct WebhookEdifactSender {
    webhook_url: Arc<str>,
    evidence: As4Evidence,
    mp_id_registry: Arc<MpIdRegistry>,
    http_client: reqwest::Client,
    malo_sender: MaloIdentSender,
    netzzugang_sender: Option<Arc<crate::netzzugang::NetzzugangSender>>,
    keys: mako_service::webhook::SigningKeys,
}

impl WebhookEdifactSender {
    /// Relay rendered EDIFACT with the outbound ERP signing keys.
    #[must_use]
    pub fn new(
        webhook_url: impl Into<Arc<str>>,
        mp_id_registry: Arc<MpIdRegistry>,
        http_client: reqwest::Client,
        malo_sender: MaloIdentSender,
        keys: mako_service::webhook::SigningKeys,
        evidence: As4Evidence,
    ) -> Self {
        Self {
            webhook_url: webhook_url.into(),
            evidence,
            mp_id_registry,
            http_client,
            malo_sender,
            netzzugang_sender: None,
            keys,
        }
    }

    /// Route `NetzzugangAntrag` outbox messages (§20b EnWG) to the given sender.
    #[must_use]
    pub fn with_netzzugang(mut self, sender: Arc<crate::netzzugang::NetzzugangSender>) -> Self {
        self.netzzugang_sender = Some(sender);
        self
    }
}

impl As4Sender for WebhookEdifactSender {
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
        let webhook_url = Arc::clone(&self.webhook_url);
        let evidence = self.evidence.clone();
        let mp_id_registry: Arc<MpIdRegistry> = Arc::clone(&self.mp_id_registry);
        let http_client = self.http_client.clone();
        let malo_sender = self.malo_sender.clone();
        let netzzugang_sender = self.netzzugang_sender.clone();
        let keys = self.keys.clone();
        let msg_owned = msg.clone();

        async move {
            evidence.require_tenant(&msg_owned)?;
            // MaloIdentCallback: delegate to the MaLo-ID sender unchanged.
            if msg_owned.message_type.as_ref() == "MaloIdentCallback" {
                return malo_sender.send(&msg_owned).await;
            }
            // §20b Netzzugangsplattform requests: delegate to the netzzugang
            // sender when wired; else fall through to the raw-JSON webhook path.
            if msg_owned.message_type.as_ref() == crate::netzzugang::NETZZUGANG_MESSAGE_TYPE
                && let Some(nz) = &netzzugang_sender
            {
                return nz.send(&msg_owned).await;
            }

            // Render domain-intent JSON to EDIFACT wire bytes.
            let tracked = evidence.delivery_owner(&msg_owned)?;
            if let Some((parent, 55_037)) = tracked
                && msg_owned.workflow_name.as_ref()
                    != mako_gpke::generation_assignment::WORKFLOW_NAME
            {
                evidence.require_signed_confirmation(parent).await?;
            }
            let edifact_str =
                match edifact_renderer::render_to_wire_bytes(&msg_owned, &mp_id_registry) {
                    Ok(rendered)
                        if tracked.is_some() && rendered.receiver_mp_id != msg_owned.recipient =>
                    {
                        return Err(EngineError::Serialization(
                            "tracked wire and outbox recipients differ".into(),
                        ));
                    }
                    Ok(rendered) => String::from_utf8_lossy(&rendered.bytes).into_owned(),
                    Err(e) if tracked.is_some() => {
                        return Err(EngineError::Serialization(format!(
                            "tracked EDIFACT render failed: {e}"
                        )));
                    }
                    Err(ref e) if edifact_renderer::is_suppressed(e) => {
                        // Gas positive APERAK: silence = acceptance per APERAK AHB 1.1 Kap. 2.3.
                        // No wire EDIFACT sent; deliver domain JSON to ERP webhook so the
                        // operator sees the positive outcome.
                        tracing::debug!(
                            message_id   = %msg_owned.message_id,
                            message_type = %msg_owned.message_type,
                            "WebhookEdifactSender: Gas positive APERAK suppressed — \
                             sending domain JSON (silence = acceptance, APERAK AHB 1.1 Kap. 2.3)",
                        );
                        msg_owned.payload.to_string()
                    }
                    Err(ref e) if edifact_renderer::is_insufficient_payload(e) => {
                        // No renderer registered for this message type — include
                        // the raw domain-intent JSON payload so the ERP still sees
                        // something useful, and log a warning.
                        tracing::warn!(
                            message_id   = %msg_owned.message_id,
                            message_type = %msg_owned.message_type,
                            "WebhookEdifactSender: no EDIFACT renderer — \
                             sending raw payload JSON",
                        );
                        msg_owned.payload.to_string()
                    }
                    Err(e) => {
                        return Err(EngineError::Serialization(format!(
                            "EDIFACT render failed for {}: {e}",
                            msg_owned.message_id
                        )));
                    }
                };

            let ce = mako_service::CloudEvent::typed(
                mako_service::source("makod", &msg_owned.tenant_id.to_string()),
                msg_owned.process_id.to_string(),
                &EdifactOutbound {
                    message_type: &msg_owned.message_type,
                    recipient: &msg_owned.recipient,
                    edifact: &edifact_str,
                },
            )
            .map_err(|e| EngineError::Serialization(e.to_string()))?
            .with_id(msg_owned.message_id.to_string())
            .extension_opt("traceparent", msg_owned.trace_context.as_deref())
            .extension("makoconvid", msg_owned.conversation_id.to_string())
            .extension("makomessagetype", msg_owned.message_type.as_ref())
            .extension("makorecipient", msg_owned.recipient.as_ref());
            let body = ce.to_bytes().map_err(|e| {
                EngineError::Serialization(format!("EDIFACT_OUTBOUND CloudEvent: {e}"))
            })?;

            let mut builder = http_client
                .post(webhook_url.as_ref())
                // durable: runs inside the engine outbox worker, which retries the message
                // until this returns Ok.
                .header("Content-Type", "application/cloudevents+json")
                .header("X-Idempotency-Key", msg_owned.message_id.to_string());

            builder =
                mako_service::webhook::with_traceparent(builder, ce.extensions.get("traceparent"));
            for (name, value) in keys
                .headers(
                    &ce.id,
                    time::OffsetDateTime::now_utc().unix_timestamp(),
                    &body,
                )
                .map_err(|e| EngineError::Serialization(format!("webhook signing: {e}")))?
            {
                builder = builder.header(name, value);
            }

            let resp = builder
                .body(body)
                .send()
                .await
                .map_err(|e| EngineError::Transport {
                    endpoint: webhook_url.as_ref().into(),
                    message: e.to_string(),
                })?;

            if resp.status().is_success() {
                tracing::info!(
                    message_id   = %msg_owned.message_id,
                    message_type = %msg_owned.message_type,
                    recipient    = %msg_owned.recipient,
                    url          = %webhook_url,
                    "WebhookEdifactSender: outbound EDIFACT delivered",
                );
                Ok(())
            } else {
                let status = resp.status().as_u16();
                let body_text = resp.text().await.unwrap_or_default();
                Err(EngineError::Transport {
                    endpoint: webhook_url.as_ref().into(),
                    message: format!("HTTP {status}: {body_text}"),
                })
            }
        }
    }
}

// ── BdewAs4Sender ─────────────────────────────────────────────────────────────

/// AS4 outbound sender that delivers EDIFACT messages via the BDEW MaKo
/// transport profile.
///
/// Implements [`As4Sender`] — pass to
/// [`EngineContext::run_outbox_worker`](mako_engine::builder::EngineContext::run_outbox_worker)
/// at startup.
///
/// `MaloIdentCallback` messages are routed to the embedded
/// [`MaloIdentSender`]; all other message types are rendered to EDIFACT wire
/// bytes via [`edifact_renderer::render_to_wire_bytes`] before AS4 dispatch.
/// Message types with no implemented renderer return
/// [`EngineError::RendererNotImplemented`] (a permanent error) so the outbox
/// worker dead-letters them immediately rather than transmitting non-EDIFACT
/// blobs over AS4.
#[derive(Clone)]
pub struct BdewAs4Sender {
    /// One `As4` client per local MP-ID and the partner directory.
    ///
    /// The client is chosen by the interchange's sender (UNB DE0004): the
    /// partner checks the signing certificate's OU against `eb:From`, so the
    /// MP-ID that wrote the interchange is the one that signs it.
    clients: As4Clients,
    /// Where each verified receipt's evidence is kept.
    evidence: As4Evidence,
    malo_sender: MaloIdentSender,
    /// The operator's own MP-ID registry.
    ///
    /// Used by the EDIFACT renderer to resolve the correct sender MP-ID per role
    /// and by the loopback path to detect own-MP-ID recipients (combined-role
    /// deployments where NB and MSB, or GNB and gMSB, have different MP-IDs on
    /// the same instance).
    mp_id_registry: Arc<MpIdRegistry>,
    /// Optional in-process loopback handle for combined-role deployments.
    ///
    /// A hosted recipient receives its message via [`crate::edifact_api::EdifactApiState`].
    /// A linked Lieferbeginn confirmation takes the signed AS4 route even for a hosted LF.
    loopback: Option<Arc<crate::edifact_api::EdifactApiState>>,
    /// Parse/validation platform for the pre-send AHB conformance gate.
    platform: Arc<edi_energy::Platform>,
    /// §20b Netzzugangsplattform requests must never travel over AS4 — they
    /// route here when wired (see [`crate::netzzugang`]).
    netzzugang_sender: Option<Arc<crate::netzzugang::NetzzugangSender>>,
    /// How many in-process deliveries in a row led to each message, for the
    /// runaway guard.
    ///
    /// A combined-role deployment delivers self-addressed messages in-process,
    /// and the receiving workflow may queue another one. Nothing else bounds a
    /// cycle of these: a successful delivery acknowledges, so each message is a
    /// fresh outbox entry whose retry window never applies.
    ///
    /// Counted along the chain of causes ([`As4Evidence::local_cause`]), not per
    /// conversation or attempt: a retried message keeps its number. In memory —
    /// a restart begins the count again, which bounds a cycle all the same.
    loopback_hops: Arc<std::sync::Mutex<LoopbackHops>>,
}

/// The refusal text of a pre-send or loopback gate.
fn gate_refusal(
    gate: &str,
    message_id: &str,
    message_type: &str,
    sperre: &crate::transport::sendepruefung::Sperre,
) -> String {
    use crate::transport::sendepruefung::Sperre;
    match sperre {
        Sperre::Parse(e) => format!(
            "{gate}: rendered EDIFACT does not parse for {message_id} ({message_type}): {e}"
        ),
        Sperre::Validierung(e) => {
            format!("{gate}: AHB validation failed to run for {message_id} ({message_type}): {e}")
        }
        Sperre::Profil(refusals) => format!(
            "{gate}: rendered EDIFACT violates its AHB profile for {message_id} \
             ({message_type}): {refusals:?}"
        ),
    }
}

type LoopbackHops = std::collections::HashMap<mako_engine::ids::OutboxMessageId, u32>;

/// Count the in-process deliveries that lead up to `message`, itself included.
///
/// `Err(n)` when the chain exceeds [`MAX_LOOPBACK_HOPS`] and the message must be
/// dead-lettered to break the cycle.
fn record_loopback_hop(
    hops: &std::sync::Mutex<LoopbackHops>,
    message: mako_engine::ids::OutboxMessageId,
    cause: Option<mako_engine::ids::OutboxMessageId>,
) -> Result<u32, u32> {
    let mut guard = hops
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let hop = cause.and_then(|c| guard.get(&c).copied()).unwrap_or(0) + 1;
    // Nothing signals that a chain has ended, so the map only grows. Dropping it
    // is the trade a restart makes: a real cycle re-trips the budget.
    if guard.len() >= MAX_TRACKED_MESSAGES && !guard.contains_key(&message) {
        guard.clear();
    }
    guard.insert(message, hop);
    if hop > MAX_LOOPBACK_HOPS {
        Err(hop)
    } else {
        Ok(hop)
    }
}

/// Maximum in-process deliveries in one chain of causes.
///
/// Real combined-role exchanges are short: an NB→MSB Anfrage and its answer is
/// two hops, and the longest modelled chain (Geräteübernahme with a
/// Stornierung) stays in single digits. 32 leaves generous headroom while still
/// catching a cycle long before it costs anything.
const MAX_LOOPBACK_HOPS: u32 = 32;

/// Messages the runaway guard tracks at once.
const MAX_TRACKED_MESSAGES: usize = 10_000;

impl BdewAs4Sender {
    /// A sender over `clients`, keeping receipt evidence in `evidence`.
    #[must_use]
    pub fn new(
        clients: As4Clients,
        evidence: As4Evidence,
        malo_sender: MaloIdentSender,
        mp_id_registry: Arc<MpIdRegistry>,
        loopback: Option<Arc<crate::edifact_api::EdifactApiState>>,
        platform: Arc<edi_energy::Platform>,
    ) -> Self {
        Self {
            clients,
            evidence,
            malo_sender,
            mp_id_registry,
            loopback,
            platform,
            netzzugang_sender: None,
            loopback_hops: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
        }
    }

    /// Route `NetzzugangAntrag` outbox messages (§20b EnWG) to the given sender.
    #[must_use]
    pub fn with_netzzugang(mut self, sender: Arc<crate::netzzugang::NetzzugangSender>) -> Self {
        self.netzzugang_sender = Some(sender);
        self
    }
}

impl As4Sender for BdewAs4Sender {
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
        let clients = self.clients.clone();
        let evidence = self.evidence.clone();
        let malo_sender = self.malo_sender.clone();
        let loopback = self.loopback.clone();

        // Clone all needed fields out of the reference so the returned future
        // is `'static` (required by the `As4Sender` bound).
        let msg_owned = msg.clone();
        let message_type = msg.message_type.clone();
        let recipient = msg.recipient.clone();
        let message_id_str = msg.message_id.to_string();
        let mp_id_registry: Arc<MpIdRegistry> = Arc::clone(&self.mp_id_registry);
        let platform = Arc::clone(&self.platform);
        let netzzugang_sender = self.netzzugang_sender.clone();
        let loopback_hops = Arc::clone(&self.loopback_hops);
        async move {
            evidence.require_tenant(&msg_owned)?;
            // Route MaloIdentCallback to the existing cache-lookup path.
            if message_type.as_ref() == "MaloIdentCallback" {
                return malo_sender.send(&msg_owned).await;
            }
            // §20b Netzzugangsplattform requests never travel over AS4.
            if message_type.as_ref() == crate::netzzugang::NETZZUGANG_MESSAGE_TYPE {
                if let Some(nz) = &netzzugang_sender {
                    return nz.send(&msg_owned).await;
                }
                return Err(EngineError::store(
                    "NetzzugangAntrag outbox message but no NetzzugangSender wired \
                     — configure the netzzugang adapter"
                        .to_owned(),
                ));
            }

            // Detect self-addressed messages (combined-role deployments).
            //
            // In integrated deployments (e.g. Stadtwerke operating as both NB and
            // MSB, or GNB and gMSB under the same MP-ID), the NB-side workflow emits
            // outbox messages addressed to the same MP-ID as the operator itself,
            // such as ORDERS 17134/17135 (Konfiguration, NB → MSB).
            //
            // When a loopback handle is wired (combined-role deployment with
            // EdifactApiState carrying a dispatcher), the message is rendered to
            // EDIFACT wire bytes, re-parsed, and dispatched in-process — zero AS4
            // round-trip, zero network latency.
            //
            // The registry is_own_mp_id check covers ALL own MP-IDs, so loopback works
            // even when NB and MSB have DIFFERENT MP-IDs on the same makod instance.
            let tracked = evidence.delivery_owner(&msg_owned)?;
            let own_recipient = mp_id_registry.is_own_mp_id(recipient.as_ref());
            if let Some((parent, 55_037)) = tracked
                && msg_owned.workflow_name.as_ref()
                    != mako_gpke::generation_assignment::WORKFLOW_NAME
                && !own_recipient
            {
                evidence.require_signed_confirmation(parent).await?;
            }
            // GPKE Teil 2 ch. 2.1.2, step 10, pp. 23–24 requires the step-5 ÜZ even for a hosted LF.
            let signed_confirmation = match tracked {
                Some((parent, 55_002 | 55_078)) if own_recipient => {
                    evidence.needs_partner_receipt(parent).await?
                }
                _ => false,
            };
            if let Some((parent, pid)) = tracked
                && let Some(committed) = evidence
                    .outbox_delivery_leg(&msg_owned, parent, pid)
                    .await?
            {
                if committed.outbox_id != msg_owned.message_id
                    || committed.cause_event_id != msg_owned.causation_event_id
                    || committed.recipient != recipient.as_ref()
                {
                    return Err(EngineError::Serialization(
                        "market receipt belongs to a different delivery".into(),
                    ));
                }
                if msg_owned.workflow_name.as_ref()
                    == mako_gpke::generation_assignment::WORKFLOW_NAME
                    || matches!(pid, 21_029 | 17_009 | 35_001 | 55_007)
                {
                    return evidence.apply_sender_receipt(&msg_owned, &committed).await;
                }
                if own_recipient && !signed_confirmation {
                    return Ok(());
                }
            }
            if own_recipient && !signed_confirmation {
                if let Some(ref loopback_state) = loopback {
                    // Runaway guard — see `loopback_hops`. `Serialization` is
                    // the permanent class: the outbox worker dead-letters it
                    // instead of retrying what the guard exists to stop.
                    let cause = evidence.local_cause(&msg_owned).await?;
                    if let Err(hops) =
                        record_loopback_hop(&loopback_hops, msg_owned.message_id, cause)
                    {
                        return Err(EngineError::Serialization(format!(
                            "loopback cycle: {message_id_str} ({message_type}) is in-process \
                             delivery {hops} of one chain, more than {MAX_LOOPBACK_HOPS} — a \
                             workflow is answering its own self-addressed message"
                        )));
                    }
                    // ── In-process loopback delivery ──────────────────────────
                    let rendered = match edifact_renderer::render_to_wire_bytes(
                        &msg_owned,
                        &mp_id_registry,
                    ) {
                        Ok(rendered) => rendered,
                        Err(ref e) if edifact_renderer::is_insufficient_payload(e) => {
                            tracing::error!(
                                message_id   = %message_id_str,
                                message_type = %message_type,
                                own_mp_ids     = ?mp_id_registry.own_mp_ids().collect::<Vec<_>>(),
                                "BdewAs4Sender loopback: no renderer registered — dead-lettering",
                            );
                            return Err(EngineError::RendererNotImplemented {
                                message_type: message_type.as_ref().into(),
                                message_id: message_id_str.as_str().into(),
                            });
                        }
                        Err(e) => {
                            return Err(EngineError::Serialization(format!(
                                "loopback render failed for {message_id_str}: {e}"
                            )));
                        }
                    };

                    let payload_bytes = rendered.bytes;
                    // ── Pre-send AHB conformance gate ─────────────────────
                    //
                    // The same gate the network path runs, for the same reason.
                    // A self-addressed message is not a lesser message: in a
                    // combined-role VIU deployment it is a large share of the
                    // traffic, it produces the same § 147 AO records, and an
                    // invalid rendering that only ever loops back is a defect
                    // that would ship undetected until the day the counterparty
                    // moves to a separate MP-ID. Skipping the gate here made the
                    // loopback path the one place a non-conformant message could
                    // be accepted.
                    if let Err(sperre) = crate::transport::sendepruefung::pruefe(
                        &loopback_state.platform,
                        &payload_bytes,
                        &mp_id_registry,
                        Some((loopback_state, time::OffsetDateTime::now_utc())),
                        crate::edifact_renderer::outbound_profile_date(
                            &msg_owned,
                            mako_fristen::heute(),
                        ),
                    )
                    .await
                    {
                        return Err(EngineError::Serialization(gate_refusal(
                            "loopback gate",
                            &message_id_str,
                            &message_type,
                            &sperre,
                        )));
                    }

                    let received_at = time::OffsetDateTime::now_utc();
                    let receipt = As4Evidence::local_receipt_key(msg_owned.message_id);
                    // A self-addressed DVGW interchange loops back through the
                    // DVGW parser, for the same reason the inbound paths sniff
                    // first: these bytes ride `ORDERS`/`ORDRSP`, so the BDEW
                    // parser would accept them and read a Prüfidentifikator from
                    // the wrong catalogue.
                    if let Some(report) = crate::dvgw_ingest::try_ingest(
                        loopback_state.as_ref(),
                        &payload_bytes,
                        received_at,
                        Some(&receipt),
                    )
                    .await
                    {
                        // A refusal without its dead letter keeps the outbox
                        // entry, so the delivery is retried.
                        if let Some(e) = report.unrecorded {
                            return Err(EngineError::dead_letter(e));
                        }
                        if let (Some(service), Some(header)) =
                            (&loopback_state.contrl_ack, &report.header)
                        {
                            service
                                .emit_for_dvgw_interchange(header, &report, received_at, &receipt)
                                .await?;
                        }
                        tracing::info!(
                            message_id = %message_id_str,
                            accepted   = report.accepted(),
                            rejected   = report.rejected(),
                            "loopback: DVGW interchange dispatched in-process",
                        );
                        return Ok(());
                    }

                    let mut interchange = loopback_state
                        .platform
                        .parse_interchange_full(&payload_bytes)
                        .map_err(|e| EngineError::Serialization(e.to_string()))?;
                    for member in &mut interchange.messages {
                        loopback_state
                            .bind_partner_facts(&mut member.message, received_at)
                            .await;
                    }
                    let loopback_recipient = interchange.header.receiver_id.as_ref();
                    if loopback_recipient != recipient.as_ref() {
                        return Err(EngineError::Serialization(
                            "local delivery recipient mismatch".into(),
                        ));
                    }
                    if let Some(service) = &loopback_state.contrl_ack {
                        let members: Vec<_> =
                            interchange.messages.iter().map(|m| &m.message).collect();
                        service
                            .emit_for_interchange(
                                &members,
                                Some(&interchange.header),
                                received_at,
                                &receipt,
                            )
                            .await?;
                    }
                    if let Some((parent, pid)) = tracked {
                        use edi_energy::EdiEnergyMessage as _;
                        // A local proof binds exactly one committed recipient message to the sender's entry.
                        let [member] = interchange.messages.as_slice() else {
                            return Err(EngineError::Serialization(
                                "local delivery proof requires a single wire message".into(),
                            ));
                        };
                        let parsed = &member.message;
                        if crate::edifact_api::routing_pid(parsed)
                            .is_none_or(|wire_pid| wire_pid.as_u32() != pid)
                        {
                            return Err(EngineError::Serialization(
                                "local delivery receipt PID mismatch".into(),
                            ));
                        }
                        let workflow = loopback_state
                            .resolve_workflow(pid, loopback_recipient)
                            .ok_or_else(|| {
                                EngineError::store(
                                    "no recipient workflow for the local market message",
                                )
                            })?;
                        let dispatcher = loopback_state
                            .dispatcher
                            .as_ref()
                            .ok_or_else(|| EngineError::store("no local market dispatcher"))?;
                        let reference = parsed.message_ref().to_owned();
                        dispatcher
                            .dispatch_with_receipt(
                                parsed,
                                workflow,
                                pid,
                                received_at,
                                Some(crate::ingest_dispatcher::IngestReceipt::Local(&receipt)),
                            )
                            .await?;
                        return evidence
                            .record_local_delivery(
                                &msg_owned,
                                parent,
                                pid,
                                &reference,
                                &rendered.sender_mp_id,
                            )
                            .await;
                    }

                    // Every message ends in a workflow or in a dead letter:
                    // acknowledging one that did neither would erase it.
                    let mut settled = 0usize;
                    for (index, member) in interchange.messages.into_iter().enumerate() {
                        let parsed_msg = member.message;
                        if loopback_state.contrl_ack.is_some()
                            && crate::edifact_api::is_quittung(&parsed_msg)
                        {
                            settled += 1;
                            continue;
                        }
                        let pid_opt = crate::edifact_api::routing_pid(&parsed_msg);
                        let workflow_opt = pid_opt.and_then(|p| {
                            loopback_state.resolve_workflow(p.as_u32(), loopback_recipient)
                        });
                        let context = || {
                            let mut context =
                                mako_engine::dead_letter::AuditContext::from_interchange(
                                    &rendered.sender_mp_id,
                                    loopback_recipient,
                                    &interchange.header.control_ref,
                                )
                                .with_message_type(message_type.as_ref())
                                .with_message_ref(&message_id_str)
                                .with_tenant_id(loopback_state.tenant_id.to_string());
                            if let Some(pid) = pid_opt {
                                context = context.with_pid(pid);
                            }
                            context
                        };

                        match (pid_opt, workflow_opt, loopback_state.dispatcher.as_deref()) {
                            (Some(pid_val), Some(wf_name), Some(dispatcher)) => {
                                match dispatcher
                                    .dispatch_with_receipt(
                                        &parsed_msg,
                                        wf_name,
                                        pid_val.as_u32(),
                                        received_at,
                                        Some(crate::ingest_dispatcher::IngestReceipt::Local(
                                            &format!("{receipt}:{index}"),
                                        )),
                                    )
                                    .await
                                {
                                    Ok(outcome) => {
                                        if let Some((workflow, reason)) = outcome.coverage_gap() {
                                            loopback_state
                                                .dl_sink
                                                .reject(&DeadLetterReason::NotDispatchable {
                                                    workflow_name: workflow.to_owned(),
                                                    reason: reason.to_owned(),
                                                    context: context(),
                                                })
                                                .await?;
                                        }
                                        tracing::info!(
                                            message_id   = %message_id_str,
                                            message_type = %message_type,
                                            pid          = %pid_val,
                                            workflow     = %wf_name,
                                            outcome      = ?outcome,
                                            "BdewAs4Sender loopback: in-process delivery settled",
                                        );
                                        settled += 1;
                                    }
                                    Err(e) if e.is_transient() || e.is_version_conflict() => {
                                        tracing::warn!(
                                            message_id = %message_id_str,
                                            workflow   = %wf_name,
                                            error      = %e,
                                            "BdewAs4Sender loopback: dispatch failed; will retry",
                                        );
                                        return Err(e);
                                    }
                                    // The receiving workflow refused it, as it
                                    // would refuse the same message off the wire.
                                    Err(e) => {
                                        crate::edifact_api::dead_letter_dispatch_failure(
                                            loopback_state.dl_sink.as_ref(),
                                            context(),
                                            wf_name,
                                            &e,
                                        )
                                        .await?;
                                        settled += 1;
                                    }
                                }
                            }
                            // Addressed to a role this deployment does not host.
                            // No retry changes that, so it goes to the
                            // operator, who continues the exchange through the
                            // command API.
                            (Some(pid), None, _) => {
                                loopback_state
                                    .dl_sink
                                    .reject(&DeadLetterReason::UnknownPid {
                                        pid,
                                        context: context(),
                                    })
                                    .await?;
                                settled += 1;
                            }
                            (Some(_), Some(_), None) | (None, _, _) => {
                                return Err(EngineError::Serialization(format!(
                                    "loopback: no dispatcher wired, or no Prüfidentifikator \
                                     in a self-rendered message for {message_id_str} \
                                     ({message_type}) — this is a wiring defect, not \
                                     counterparty input"
                                )));
                            }
                        }
                    }

                    if settled == 0 {
                        // The interchange yielded no messages at all:
                        // acknowledging would retire an entry that was
                        // delivered nowhere.
                        return Err(EngineError::Serialization(format!(
                            "loopback: self-rendered interchange for {message_id_str} \
                             ({message_type}) produced no messages"
                        )));
                    }
                    return Ok(());
                }

                // ── No loopback configured — dead-letter ──────────────────────
                tracing::error!(
                    message_id   = %message_id_str,
                    message_type = %message_type,
                    own_mp_ids     = ?mp_id_registry.own_mp_ids().collect::<Vec<_>>(),
                    "BdewAs4Sender: outbox message addressed to own MP-ID \
                     (combined-role deployment — NB+MSB or GNB+gMSB sharing one MP-ID). \
                     No loopback handle configured. \
                     See site/content/docs/services/makod.md §Integrated operators for details.",
                );
                return Err(EngineError::PartnerUnknown { recipient });
            }

            // The recipient must be a configured partner with an inbox. Unknown
            // or receive-only partners are permanent (`PartnerUnknown`): the
            // outbox worker dead-letters immediately rather than retrying a
            // delivery no configuration change during the window can heal
            // without a restart.
            let Some(partner) = clients.partners().deliverable(&recipient).cloned() else {
                tracing::warn!(
                    message_id   = %message_id_str,
                    message_type = %message_type,
                    recipient    = %recipient,
                    "BdewAs4Sender: the recipient is not an [[as4.partner]] with an endpoint",
                );
                return Err(EngineError::PartnerUnknown { recipient });
            };
            let bdew_action = bdew_action_from_str(&message_type);

            // Render domain-intent JSON to BDEW-conformant EDIFACT wire bytes.
            //
            // `InsufficientPayload` means no wire-format renderer exists for this
            // message type. Return a permanent `RendererNotImplemented` error so
            // the outbox worker dead-letters the entry immediately instead of
            // retrying (retries would never succeed) or transmitting a non-EDIFACT
            // JSON blob over AS4 (which violates BDEW MaKo interoperability).
            let rendered = match edifact_renderer::render_to_wire_bytes(&msg_owned, &mp_id_registry)
            {
                Ok(rendered) => {
                    tracing::debug!(
                        message_id   = %message_id_str,
                        message_type = %message_type,
                        bytes        = rendered.bytes.len(),
                        "BdewAs4Sender: rendered EDIFACT Übertragungsdatei",
                    );
                    rendered
                }
                Err(ref e) if edifact_renderer::is_suppressed(e) => {
                    // Gas positive APERAK: silence = acceptance per APERAK AHB 1.1 Kap. 2.3.
                    // No AS4 message is sent; the outbox entry is acknowledged immediately.
                    tracing::debug!(
                        message_id   = %message_id_str,
                        message_type = %message_type,
                        recipient    = %recipient,
                        "BdewAs4Sender: Gas positive APERAK suppressed — \
                         no wire EDIFACT sent (silence = acceptance, APERAK AHB 1.1 Kap. 2.3)",
                    );
                    return Ok(());
                }
                Err(ref e) if edifact_renderer::is_insufficient_payload(e) => {
                    tracing::error!(
                        message_id   = %message_id_str,
                        message_type = %message_type,
                        recipient    = %recipient,
                        detail       = %e,
                        "BdewAs4Sender: no EDIFACT renderer for this message type — \
                         dead-lettering outbox entry. Implement a wire-format renderer \
                         for '{}' before enabling this workflow path in production.",
                        message_type,
                    );
                    return Err(EngineError::RendererNotImplemented {
                        message_type: message_type.as_ref().into(),
                        message_id: message_id_str.as_str().into(),
                    });
                }
                Err(e) => {
                    return Err(EngineError::Serialization(format!(
                        "EDIFACT render failed for {message_id_str} ({message_type}): {e}"
                    )));
                }
            };

            if rendered.bytes.is_empty() {
                return Err(EngineError::Serialization(format!(
                    "rendered payload is empty for message_id={message_id_str}"
                )));
            }

            // ── Pre-send AHB conformance gate ─────────────────────────────
            // A message that fails to parse or validate against its own
            // release profile must not reach the regulated network: parse the
            // rendered Übertragungsdatei back and run the edi-energy profile
            // validation. Failures are permanent (Serialization → dead-letter)
            // — retrying an invalid rendering can never succeed.
            if let Err(sperre) = crate::transport::sendepruefung::pruefe(
                &platform,
                &rendered.bytes,
                &mp_id_registry,
                loopback
                    .as_deref()
                    .map(|state| (state, time::OffsetDateTime::now_utc())),
                crate::edifact_renderer::outbound_profile_date(&msg_owned, mako_fristen::heute()),
            )
            .await
            {
                return Err(EngineError::Serialization(gate_refusal(
                    "pre-send gate",
                    &message_id_str,
                    &message_type,
                    &sperre,
                )));
            }

            // The interchange's sender (UNB DE0004) selects the client: the
            // partner checks that the signing certificate's OU carries the
            // `eb:From` MP-ID, and it is this MP-ID's certificate that does.
            if tracked.is_some() && rendered.receiver_mp_id.as_ref() != recipient.as_ref() {
                return Err(EngineError::Serialization(
                    "tracked wire and outbox recipients differ".into(),
                ));
            }
            let Some(client) = clients.client(&rendered.sender_mp_id) else {
                return Err(EngineError::Serialization(format!(
                    "the interchange {message_id_str} is sent by {}, which has no AS4 identity \
                     ([party.as4]) in this deployment",
                    rendered.sender_mp_id
                )));
            };
            // The first attempt's instant, persisted by the outbox worker
            // before the first send. Every retry signs the same `eb:Timestamp`
            // under the same `eb:MessageId`, so the digests — and the partner's
            // NRR — are the first attempt's, and a receiver already holding the
            // message answers the retry as a duplicate.
            let Some(first_attempt_at) = msg_owned.first_attempt_at else {
                return Err(EngineError::Transport {
                    endpoint: recipient.to_string().into(),
                    message: format!(
                        "outbox entry {message_id_str} carries no first-attempt stamp; the \
                         outbox worker records it before the first send"
                    ),
                });
            };
            let as4_message_id = clients.message_id(&message_id_str);

            // Regelungen zum Übertragungsweg für AS4 2.6, Kap. 6 (S. 7): the
            // part properties, read from the interchange's own envelope. The
            // rendering is deterministic, so one that yields none is permanent.
            let properties =
                mako_as4::PartProperties::from_interchange(&rendered.bytes).map_err(|e| {
                    EngineError::Serialization(format!(
                        "the Übertragungsdatei {message_id_str} ({message_type}) yields no AS4 \
                         part properties: {e}"
                    ))
                })?;

            // Allgemeine Festlegungen V6.1d Kap. 2.12:
            // Nachrichtentyp_Anwendungsreferenz_von_an_yyyymmdd_DAR.txt, the
            // creation date in UTC, von/an and the Anwendungsreferenz
            // (DE0026) from the interchange's UNB.
            let payload_filename = {
                let created = msg_owned.created_at.to_offset(time::UtcOffset::UTC);
                mako_as4::uebertragungsdatei_name(
                    &message_type,
                    properties.application_reference.as_deref().unwrap_or(""),
                    &rendered.sender_mp_id,
                    &rendered.receiver_mp_id,
                    (created.year(), created.month() as u8, created.day()),
                    &rendered.dar,
                )
            };

            // Kap. 7.2 (S. 8): „Es wird genau eine Übertragungsdatei
            // übermittelt." — one payload part per AS4 message.
            let archived = rendered.bytes.clone();
            let message = asx::as4::Message::to(&partner)
                // BDEW AS4-Profil 1.2 Kap. 2.3.1.2.1: an EDIFACT Übertragungsdatei
                // of the Marktkommunikation is a Marktprozess.
                .service(bdew_action.service().uri())
                .message_id(as4_message_id.clone())
                .timestamp(std::time::SystemTime::from(first_attempt_at))
                .payload(
                    properties.apply(
                        asx::Payload::new(rendered.bytes, mako_as4::constants::PAYLOAD_MIME_TYPE)
                            .named(payload_filename),
                    ),
                );

            // Join the trace of the request that caused this message: the
            // `asx.send` span nests under this one.
            let span = tracing::info_span!(
                "makod.as4.send",
                outbox_id = %message_id_str,
                as4_message_id = %as4_message_id,
                recipient = %recipient,
                message_type = %message_type,
            );
            if let Some(tp) = msg_owned.trace_context.as_deref() {
                mako_service::telemetry::set_remote_parent(&span, tp);
            }
            let sent = tracing::Instrument::instrument(client.send(message), span).await;

            let receipt = match sent {
                Ok(receipt) => receipt,
                Err(e) => return Err(delivery_error(&e, &recipient, &message_id_str)),
            };

            // The verified receipt is the non-repudiation of receipt; it is
            // kept before the entry is acknowledged. A failed write keeps the
            // entry, and the resend is answered as a duplicate with a fresh
            // receipt.
            if let Err(e) = evidence
                .record_delivery(
                    &msg_owned,
                    &as4_message_id,
                    (&rendered.sender_mp_id, &rendered.receiver_mp_id),
                    &receipt,
                )
                .await
            {
                EngineMetrics::global().outbox_delivery_attempted("evidence_unrecorded");
                return Err(EngineError::Transport {
                    endpoint: recipient.to_string().into(),
                    message: format!(
                        "{message_id_str} was delivered, but its receipt evidence could not be \
                         kept: {e}"
                    ),
                });
            }

            use crate::transport::message_evidence::MarketExchange;
            let parsed = platform
                .parse_interchange_full(&archived)
                .map_err(|e| EngineError::Serialization(e.to_string()))?;
            let fact = MarketExchange {
                from: &rendered.sender_mp_id,
                to: &rendered.receiver_mp_id,
                leg: &as4_message_id,
                archive: MarketExchange::archive(&evidence.store, msg_owned.tenant_id, &archived)
                    .await?,
                time: first_attempt_at,
                sent: true,
            };
            use mako_engine::event_store::EventStore as _;
            let owner = evidence
                .store
                .load(&msg_owned.stream_id)
                .await?
                .iter()
                .find(|event| {
                    event.event_id == msg_owned.causation_event_id
                        && event.tenant_id == msg_owned.tenant_id
                })
                .map(|event| event.process_id);
            for (index, member) in parsed.messages.iter().enumerate() {
                fact.record(
                    &evidence.store,
                    msg_owned.tenant_id,
                    index,
                    &member.message,
                    owner,
                )
                .await?;
            }

            tracing::info!(
                message_id     = %message_id_str,
                as4_message_id = %as4_message_id,
                message_type   = %message_type,
                recipient      = %recipient,
                "BdewAs4Sender: AS4 message delivered, receipt verified",
            );

            EngineMetrics::global().outbox_delivery_attempted("ok");
            Ok(())
        }
    }
}

/// The outbox error of a failed send.
///
/// Every failure is retryable inside the outbox window except a configuration
/// refusal (nothing was sent, and a resend sends nothing either): the message
/// id and timestamp are the first attempt's, so a resend is protocol-safe, and
/// a partner refusal (`eb:Error`) can heal when the operator fixes what the
/// partner refused. The metrics label separates the cases.
fn delivery_error(e: &asx::Error, recipient: &str, message_id: &str) -> EngineError {
    let label = match e.kind() {
        asx::ErrorKind::PartnerError => "counterparty_error",
        asx::ErrorKind::Indeterminate => "receipt_unverified",
        asx::ErrorKind::Config => "config_error",
        _ => "transport_error",
    };
    EngineMetrics::global().outbox_delivery_attempted(label);
    let detail = match e.ebms_code() {
        Some(code) => format!(
            "AS4 send of {message_id} failed ({code}, retryable: {}): {e}",
            e.is_retryable()
        ),
        None => format!(
            "AS4 send of {message_id} failed (retryable: {}): {e}",
            e.is_retryable()
        ),
    };
    if e.kind() == asx::ErrorKind::Config {
        return EngineError::Serialization(detail);
    }
    EngineError::Transport {
        endpoint: recipient.into(),
        message: detail,
    }
}

#[cfg(test)]
mod loopback_guard_tests {
    use super::{LoopbackHops, MAX_LOOPBACK_HOPS, MAX_TRACKED_MESSAGES, record_loopback_hop};
    use mako_engine::ids::OutboxMessageId;
    use std::sync::Mutex;

    /// A workflow answering its own self-addressed message: each delivery causes
    /// the next, and the chain is cut once the budget is spent.
    #[test]
    fn a_chain_of_causes_is_cut_at_the_budget() {
        let hops = Mutex::new(LoopbackHops::new());
        let mut cause = None;
        for expected in 1..=MAX_LOOPBACK_HOPS {
            let message = OutboxMessageId::new();
            assert_eq!(record_loopback_hop(&hops, message, cause), Ok(expected));
            cause = Some(message);
        }
        let over = OutboxMessageId::new();
        assert_eq!(
            record_loopback_hop(&hops, over, cause),
            Err(MAX_LOOPBACK_HOPS + 1)
        );
        assert!(record_loopback_hop(&hops, over, cause).is_err());
    }

    /// A message the store keeps refusing is retried, not cycling.
    #[test]
    fn retries_and_unrelated_messages_do_not_spend_the_budget() {
        let hops = Mutex::new(LoopbackHops::new());
        let message = OutboxMessageId::new();
        for _ in 0..=MAX_LOOPBACK_HOPS {
            assert_eq!(record_loopback_hop(&hops, message, None), Ok(1));
            assert_eq!(
                record_loopback_hop(&hops, OutboxMessageId::new(), None),
                Ok(1)
            );
        }
    }

    /// The map has no expiry, so it must not grow with every message the node
    /// ever delivers to itself.
    #[test]
    fn the_counter_map_stays_bounded() {
        let hops = Mutex::new(LoopbackHops::new());
        for _ in 0..=MAX_TRACKED_MESSAGES {
            let _ = record_loopback_hop(&hops, OutboxMessageId::new(), None);
        }
        assert!(hops.lock().expect("not poisoned").len() <= MAX_TRACKED_MESSAGES);
    }
}

#[cfg(test)]
mod bdew_envelope_tests {
    use mako_as4::constants;

    /// BDEW AS4-Profil Kap. 2.3.1.1 requires the `<eb:PartyId>/@type` attribute and
    /// derives it from the agency that issued the MP-ID. The AS4 party type and
    /// the EDIFACT NAD DE3055 agency describe the same fact, so they are derived
    /// from one source rather than configured twice.
    #[test]
    fn party_type_is_derived_from_the_registry_agency() {
        // The registry's own derivation: 99… → BDEW, 98… → DVGW, other 13 → GS1.
        let cases = [
            ("293", constants::PARTY_TYPE_BDEW),
            ("332", constants::PARTY_TYPE_DVGW),
            ("9", constants::PARTY_TYPE_GLN),
        ];
        for (agency, expected) in cases {
            assert_eq!(
                constants::party_id_type_for_agency(agency),
                expected,
                "agency {agency} must map to its ebCore party type"
            );
        }
    }
}
