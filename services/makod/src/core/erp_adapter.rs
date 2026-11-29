//! ERP outbox adapter for `makod`.
//!
//! ## Provided implementations
//!
//! | Type | Use case |
//! |------|---------|
//! | `LogErpAdapter` | Re-export from `mako-engine`; log-only, no delivery |
//! | [`WebhookErpAdapter`] | HTTP POST CloudEvents 1.0 JSON to a configurable ERP endpoint |
//!
//! ## Wire format
//!
//! `WebhookErpAdapter` delivers every [`ErpEvent`] as a
//! **[CloudEvents 1.0](https://cloudevents.io) structured-mode JSON** message:
//!
//! ```text
//! POST <erp_url>
//! Content-Type: application/cloudevents+json
//! X-Idempotency-Key: <event.idempotency_key>
//! webhook-id / webhook-timestamp / webhook-signature   ← Standard Webhooks,
//!                                                       only when a secret is set
//!
//! {
//!   "specversion": "1.0",
//!   "id": "<idempotency_key>",
//!   "source": "urn:mako:makod:tenant:<tenant_id>",
//!   "type": "de.mako.engine.aperak.accepted",
//!   "time": "2026-10-01T10:15:00+02:00",
//!   "subject": "<process_id>",
//!   "dataschema": "https://.../Marktlokation.json",
//!   "datacontenttype": "application/json",
//!   "makoconvid": "<conversation_id>",
//!   "makocausationid": "<causation_id>",
//!   "makopid": 55001,
//!   "data": { "_typ": "MARKTLOKATION", ... }
//! }
//! ```
//!
//! ## Wiring
//!
//! Register an adapter in the `OutboxErpWorker` (see `main.rs`):
//!
//! ```rust,ignore
//! let erp = WebhookErpAdapter::new(
//!     "https://erp.example.com/mako/events",
//!     Some("my-shared-secret".into()),
//! );
//! tokio::spawn(async move { outbox_erp_worker(store, erp).await });
//! ```

use mako_engine::erp::{ErpAdapter, ErpAdapterError, ErpEvent, ErpEventType};
use mako_engine::metrics::{EngineMetrics, ProcessOutcome};
use secrecy::{ExposeSecret as _, SecretString};
use serde::Serialize;
use tracing::{info, warn};

// ── CloudEventEnvelope ────────────────────────────────────────────────────────

/// CloudEvents 1.0 structured-mode JSON envelope.
///
/// Produced by `WebhookErpAdapter` from an [`ErpEvent`].  All mako-specific
/// metadata is carried as extension attributes (`makoconvid`, `makocausationid`,
/// `makopid`, `makofailreason`, `makoerc`, `makoakteur`).  Extension attribute names must be
/// lowercase alphanumeric only (CloudEvents spec §3.3).
#[derive(Serialize)]
struct CloudEventEnvelope<'a> {
    specversion: &'static str,
    id: &'a str,
    source: String,
    #[serde(rename = "type")]
    ce_type: &'static str,
    #[serde(with = "time::serde::rfc3339")]
    time: time::OffsetDateTime,
    subject: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    dataschema: Option<&'a str>,
    datacontenttype: &'static str,
    // mako extension attributes
    makoconvid: String,
    makocausationid: String,
    makopid: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    makofailreason: Option<&'a str>,
    /// Workflow family that produced this event — used by `marktd` to derive
    /// `marktrole` for role-scoped ERP subscriber fan-out.
    /// Empty string is serialized as an absent field.
    #[serde(skip_serializing_if = "str::is_empty")]
    makoworkflow: &'a str,
    /// BDEW ERC error code when `type == "de.mako.engine.aperak.rejected"`.
    ///
    /// Carries the structured BDEW ERC code (e.g. `"Z29"`, `"E02"`) so ERP
    /// subscribers can automate the response without parsing `data.error_code`.
    /// Absent when no ERC code is available (e.g. timeout-initiated rejections).
    #[serde(skip_serializing_if = "Option::is_none")]
    makoerc: Option<&'a str>,
    /// The class of the actor whose event caused this notification
    /// (`system`, `person`, `freigabe`, `freigabe-geaendert`) — never the
    /// principal.
    makoakteur: &'static str,
    /// CloudEvents distributed-tracing extension: W3C `traceparent`.
    #[serde(skip_serializing_if = "Option::is_none")]
    traceparent: Option<&'a str>,
    data: &'a serde_json::Value,
}

impl<'a> CloudEventEnvelope<'a> {
    fn from_erp_event(event: &'a ErpEvent) -> Self {
        let fail_reason = match &event.event_type {
            ErpEventType::ProcessFailed { reason } => Some(reason.as_ref()),
            _ => None,
        };
        let erc_code = match &event.event_type {
            ErpEventType::AperakRejected { erc_code } => erc_code.as_ref().map(|c| c.as_str()),
            _ => None,
        };
        Self {
            specversion: "1.0",
            id: &event.idempotency_key,
            source: format!("urn:mako:makod:tenant:{}", event.tenant_id),
            ce_type: event.event_type.cloud_event_type(),
            time: event.occurred_at,
            subject: event.process_id.to_string(),
            dataschema: event.payload_schema.as_deref(),
            datacontenttype: "application/json",
            makoconvid: event.conversation_id.to_string(),
            makocausationid: event.causation_id.to_string(),
            makopid: event.pid,
            makofailreason: fail_reason,
            makoworkflow: event.workflow_name.as_ref(),
            makoerc: erc_code,
            makoakteur: event.akteur.as_str(),
            traceparent: event.trace_context.as_deref(),
            data: &event.payload,
        }
    }
}

// ── WebhookErpAdapter ─────────────────────────────────────────────────────────

/// An [`ErpAdapter`] that delivers every [`ErpEvent`] as an HTTP POST to a
/// configurable ERP endpoint using the
/// **[CloudEvents 1.0](https://cloudevents.io) structured-mode JSON** format.
///
/// ## Request format
///
/// ```text
/// POST <erp_url>
/// Content-Type: application/cloudevents+json
/// X-Idempotency-Key: <event.idempotency_key>
/// webhook-signature: v1,<base64 over {id}.{timestamp}.{body}>   ← if a secret is set
///
/// {
///   "specversion": "1.0",
///   "id": "<idempotency_key>",
///   "source": "urn:mako:makod:tenant:<tenant_id>",
///   "type": "de.mako.engine.aperak.accepted",
///   "time": "2026-10-01T10:15:00+02:00",
///   "subject": "<process_id>",
///   "dataschema": "https://.../Marktlokation.json",
///   "datacontenttype": "application/json",
///   "makoconvid": "<conversation_id>",
///   "makocausationid": "<causation_id>",
///   "makopid": 55001,
///   "makoakteur": "system",
///   "data": { "_typ": "MARKTLOKATION", ... }
/// }
/// ```
///
/// ## Idempotency
///
/// `id` (CloudEvents) and `X-Idempotency-Key` (header) carry the same stable
/// dedup key.  The ERP endpoint **must** persist it and return `HTTP 200` for
/// duplicate deliveries without re-processing.
///
/// ## Authentication
///
/// If `shared_secret` is set, the adapter signs the raw request body with
/// Standard Webhooks and sends `webhook-id`, `webhook-timestamp` and
/// `webhook-signature`.  The ERP
/// verifies the signature before processing.
///
/// ## Error handling
///
/// - HTTP 2xx → ack (success)
/// - HTTP 4xx (except 429) → permanent error; message is dead-lettered
/// - HTTP 429, 5xx, timeout → transient error; message is rescheduled with
///   exponential backoff
#[derive(Clone)]
pub struct WebhookErpAdapter {
    client: reqwest::Client,
    erp_url: String,
    shared_secret: Option<SecretString>,
}

impl WebhookErpAdapter {
    /// Create a new adapter that POSTs to `erp_url`.
    ///
    /// `shared_secret` — when `Some`, the body is signed with HMAC-SHA256 and
    /// the signature is sent as `webhook-signature: v1,<base64>`.
    ///
    /// The default HTTP timeout is 30 seconds.  Use [`WebhookErpAdapter::with_timeout`]
    /// to override.
    ///
    /// # Panics
    ///
    /// Panics if the `reqwest::Client` cannot be built (e.g. TLS stack
    /// unavailable).
    #[must_use]
    pub fn new(erp_url: impl Into<String>, shared_secret: Option<SecretString>) -> Self {
        Self::with_timeout(erp_url, shared_secret, std::time::Duration::from_secs(30))
    }

    /// Create a new adapter with a custom per-request HTTP timeout.
    ///
    /// Set a shorter timeout (e.g. 5 s) when the ERP is co-located; use
    /// a longer value (e.g. 60 s) for cross-WAN endpoints.
    ///
    /// # Panics
    ///
    /// Panics if the `reqwest::Client` cannot be built.
    #[must_use]
    pub fn with_timeout(
        erp_url: impl Into<String>,
        shared_secret: Option<SecretString>,
        timeout: std::time::Duration,
    ) -> Self {
        let client = reqwest::Client::builder()
            .timeout(timeout)
            .build()
            .expect("WebhookErpAdapter: reqwest::Client build failed");
        Self {
            client,
            erp_url: erp_url.into(),
            shared_secret,
        }
    }
}

impl ErpAdapter for WebhookErpAdapter {
    async fn notify(&self, event: ErpEvent) -> Result<(), ErpAdapterError> {
        let envelope = CloudEventEnvelope::from_erp_event(&event);
        let body = serde_json::to_vec(&envelope)
            .map_err(|e| ErpAdapterError::payload(format!("serialise CloudEvent: {e}")))?;

        let mut builder = self
            .client
            .post(&self.erp_url)
            // durable: the ERP worker drains the engine outbox and retries the message
            // until this returns Ok.
            .header("Content-Type", "application/cloudevents+json")
            .header("X-Idempotency-Key", &event.idempotency_key);

        // W3C trace-context propagation: the ERP continues the trace the
        // inbound transport started.
        if let Some(tp) = &event.trace_context {
            builder = builder.header("traceparent", tp.as_ref());
        }

        if let Some(secret) = &self.shared_secret {
            // The one canonical signer — Standard Webhooks. The ERP and marktd's
            // ingest authenticate every mako CloudEvent the same way, regardless
            // of emitter, and `webhook-id` is the idempotency key they were
            // already deduplicating on.
            for (name, value) in mako_service::webhook::configured_headers(
                secret.expose_secret(),
                &event.idempotency_key,
                time::OffsetDateTime::now_utc().unix_timestamp(),
                &body,
            )
            .map_err(ErpAdapterError::payload)?
            {
                builder = builder.header(name, value);
            }
        }

        let resp = builder
            .body(body)
            .send()
            .await
            .map_err(|e| ErpAdapterError::transport(format!("HTTP send: {e}")))?;

        let status = resp.status();
        if status.is_success() {
            info!(
                idempotency_key = %event.idempotency_key,
                event_type      = event.event_type.label(),
                status          = status.as_u16(),
                url             = %self.erp_url,
                "WebhookErpAdapter: delivered",
            );
            return Ok(());
        }

        // 429 and 5xx are transient; everything else is permanent.
        if status.as_u16() == 429 || status.is_server_error() {
            warn!(
                idempotency_key = %event.idempotency_key,
                event_type      = event.event_type.label(),
                status          = status.as_u16(),
                url             = %self.erp_url,
                "WebhookErpAdapter: transient HTTP error; will retry",
            );
            return Err(ErpAdapterError::transport(format!(
                "HTTP {status} from ERP endpoint {}",
                self.erp_url
            )));
        }

        warn!(
            idempotency_key = %event.idempotency_key,
            event_type      = event.event_type.label(),
            status          = status.as_u16(),
            url             = %self.erp_url,
            "WebhookErpAdapter: permanent HTTP error; dead-lettering",
        );
        Err(ErpAdapterError::permanent(format!(
            "HTTP {status} from ERP endpoint {} — non-retryable",
            self.erp_url
        )))
    }
}

// ── OutboxErpWorker ───────────────────────────────────────────────────────────

/// A background worker that drains the outbox and delivers ERP-relevant
/// messages via an [`ErpAdapter`].
///
/// Unlike the AS4 `OutboxWorker` (which delivers EDIFACT to trading partners),
/// this worker filters messages that should be notified to the ERP backend and
/// routes them through the [`ErpAdapter`].
///
/// The two workers can run concurrently on the same outbox store — each
/// acknowledges only the messages it successfully delivered, so there is no
/// double-ack risk.
///
/// ## Retry policy
///
/// Transient failures are retried with **exponential back-off**:
/// `initial_backoff * 2^attempt_count`, capped at 1 hour.  After
/// `max_attempts` consecutive transient failures the message is dead-lettered
/// (acknowledged to prevent infinite retry) and a `warn!` log is emitted.
///
/// Default values: `max_attempts = 10`, `initial_backoff = 5 min`.  With
/// these defaults the last retry window before dead-lettering is ~60 minutes,
/// giving approximately 3 hours of total retry budget per message.
pub struct OutboxErpWorker<OS, A> {
    store: OS,
    adapter: A,
    batch_size: usize,
    poll_interval: std::time::Duration,
    /// Dead-letter the message after this many failed delivery attempts.
    max_attempts: u32,
    /// Base for the exponential back-off delay (seconds).
    initial_backoff_secs: u64,
    /// Durable dead-letter sink — a permanently failed ERP notification
    /// leaves a queryable record, not just a log line.
    dl_sink: Option<std::sync::Arc<dyn mako_engine::dead_letter::DeadLetterSink>>,
    /// Liveness heartbeat, surfaced via `GET /health`.
    heartbeat: Option<std::sync::Arc<std::sync::atomic::AtomicI64>>,
    /// Graceful-shutdown signal — see [`OutboxErpWorker::with_shutdown`].
    shutdown: Option<tokio_util::sync::CancellationToken>,
}

impl<OS, A> OutboxErpWorker<OS, A>
where
    OS: mako_engine::outbox::OutboxStore + Clone,
    A: ErpAdapter,
{
    /// Create a new worker with default retry policy (`max_attempts = 10`,
    /// `initial_backoff = 5 min`).
    ///
    /// `batch_size` — messages fetched per poll cycle.
    /// `poll_interval` — sleep when the batch is empty.
    #[must_use]
    pub fn new(
        store: OS,
        adapter: A,
        batch_size: usize,
        poll_interval: std::time::Duration,
    ) -> Self {
        Self {
            store,
            adapter,
            batch_size,
            poll_interval,
            max_attempts: 10,
            initial_backoff_secs: 300, // 5 minutes
            dl_sink: None,
            heartbeat: None,
            shutdown: None,
        }
    }

    /// Record permanently failed deliveries in a durable dead-letter sink.
    #[must_use]
    pub fn with_dead_letter_sink(
        mut self,
        sink: std::sync::Arc<dyn mako_engine::dead_letter::DeadLetterSink>,
    ) -> Self {
        self.dl_sink = Some(sink);
        self
    }

    /// Report liveness through the shared worker-health heartbeat.
    #[must_use]
    pub fn with_heartbeat(
        mut self,
        last_tick: std::sync::Arc<std::sync::atomic::AtomicI64>,
    ) -> Self {
        self.heartbeat = Some(last_tick);
        self
    }

    /// Record a permanently failed ERP delivery in the dead-letter sink.
    ///
    /// Returns `false` when the record could not be written. The caller then
    /// keeps the message in the outbox: acknowledging it would delete the only
    /// trace of a delivery the ERP never received.
    async fn dead_letter(
        &self,
        msg: &mako_engine::outbox::OutboxMessage,
        last_error: &str,
    ) -> bool {
        let Some(sink) = &self.dl_sink else {
            return true;
        };
        use mako_engine::dead_letter::DeadLetterReason;
        match sink
            .reject(&DeadLetterReason::OutboxExhausted {
                message_id: msg.message_id,
                message_type: msg.message_type.to_string(),
                recipient: msg.recipient.to_string(),
                last_error: last_error.to_owned(),
                attempts: msg.attempt_count,
            })
            .await
        {
            Ok(()) => true,
            Err(e) => {
                tracing::error!(
                    message_id = %msg.message_id,
                    error = %e,
                    "OutboxErpWorker: dead letter not written; the message stays in the outbox \
                     and is dead-lettered on the next poll",
                );
                false
            }
        }
    }

    /// Attach a graceful-shutdown token.
    ///
    /// Cancelling it makes [`OutboxErpWorker::run`] return at the next message
    /// boundary or immediately out of its idle sleep, so the caller can close
    /// the store once the worker has stopped writing to it.
    #[must_use]
    pub fn with_shutdown(mut self, shutdown: tokio_util::sync::CancellationToken) -> Self {
        self.shutdown = Some(shutdown);
        self
    }

    /// Run the ERP delivery loop until the shutdown token is cancelled.
    ///
    /// A delivery already in flight runs to its acknowledge: dropping it would
    /// leave the ERP having received a CloudEvent that the outbox still shows as
    /// pending, and the next start would deliver it a second time.
    pub async fn run(self) {
        loop {
            if self
                .shutdown
                .as_ref()
                .is_some_and(tokio_util::sync::CancellationToken::is_cancelled)
            {
                tracing::info!("OutboxErpWorker: shutdown signalled; stopping");
                return;
            }
            if let Some(hb) = &self.heartbeat {
                hb.store(
                    time::OffsetDateTime::now_utc().unix_timestamp(),
                    std::sync::atomic::Ordering::Relaxed,
                );
            }
            let batch = match self.store.pending_now(self.batch_size).await {
                Ok(b) => b,
                Err(e) => {
                    warn!(error = %e, "OutboxErpWorker: store error (will retry)");
                    if !mako_engine::builder::sleep_or_cancel(
                        self.poll_interval,
                        self.shutdown.as_ref(),
                    )
                    .await
                    {
                        return;
                    }
                    continue;
                }
            };

            if batch.is_empty() {
                if !mako_engine::builder::sleep_or_cancel(
                    self.poll_interval,
                    self.shutdown.as_ref(),
                )
                .await
                {
                    return;
                }
                continue;
            }

            // Whether this poll found work of its own. A batch made entirely of
            // the transport's messages must still sleep before the next poll,
            // or one un-owned EDIFACT message turns this into a tight loop that
            // pins a core and starves the runtime.
            let mut handled_any = false;
            for msg in batch {
                if self
                    .shutdown
                    .as_ref()
                    .is_some_and(tokio_util::sync::CancellationToken::is_cancelled)
                {
                    tracing::info!(
                        "OutboxErpWorker: shutdown signalled mid-batch; \
                         remaining messages stay queued for the next start"
                    );
                    return;
                }
                // Ownership, read from the one place that defines it: the AS4
                // worker declines exactly what this claims, so no message has
                // two owners and none has none. A `payload_schema` is not an
                // ERP marker — a UTILMD carrying BO4E has one.
                if !is_erp_notification(&msg.message_type) {
                    continue;
                }
                handled_any = true;

                let Some(event) = erp_event(&msg) else {
                    tracing::debug!(
                        message_id  = %msg.message_id,
                        message_type = %msg.message_type,
                        "OutboxErpWorker: unrecognised message type; skipping",
                    );
                    continue;
                };

                let delivery = match event {
                    Ok(event) => {
                        // Terminal-outcome counter. The ERP outbox is the one place
                        // that sees every process ending, whatever family it belongs
                        // to, so `makod_process_completed_total{family,result}` is
                        // emitted here — this is its only emitter, and the
                        // "initiated vs completed" dashboard reads zero without it.
                        if let Some(outcome) = terminal_outcome(&event.event_type) {
                            // One derivation, shared with the initiation counter: cut
                            // the workflow name differently and the two series never
                            // join.
                            let family = crate::orchestrator::process_family::from_workflow(
                                &event.workflow_name,
                            );
                            EngineMetrics::global().process_completed(family, outcome);
                        }

                        self.adapter.notify(event).await
                    }
                    Err(err) => Err(err),
                };
                match delivery {
                    Ok(()) => {
                        if let Err(e) = self.store.acknowledge(msg.message_id).await {
                            warn!(
                                message_id = %msg.message_id,
                                error = %e,
                                "OutboxErpWorker: acknowledge failed",
                            );
                        }
                    }
                    Err(e) if e.is_retryable() => {
                        // Dead-letter if the message has exhausted its retry budget.
                        if msg.attempt_count >= self.max_attempts {
                            warn!(
                                message_id    = %msg.message_id,
                                attempt_count = msg.attempt_count,
                                max_attempts  = self.max_attempts,
                                error         = %e,
                                "OutboxErpWorker: max delivery attempts reached; dead-lettering",
                            );
                            if !self.dead_letter(&msg, &e.to_string()).await {
                                continue;
                            }
                            // The acknowledge is what actually removes the
                            // message; `pending_now` neither leases nor counts,
                            // so a lost one means this exact message comes back
                            // on the next poll and takes this branch again —
                            // `attempt_count` is already past the cap and only
                            // `reschedule` ever raises it. The ERP itself is
                            // safe (the event carries `idempotency_key =
                            // message_id`), but every cycle appends another
                            // record to the dead-letter sink, which does not
                            // deduplicate. Nothing above can act on this, so it
                            // is logged loudly enough to be found.
                            if let Err(ack) = self.store.acknowledge(msg.message_id).await {
                                tracing::error!(
                                    message_id   = %msg.message_id,
                                    message_type = %msg.message_type,
                                    recipient    = %msg.recipient,
                                    error        = %ack,
                                    "OutboxErpWorker: dead-lettered message not acknowledged — \
                                     it stays in the outbox and will be dead-lettered again on \
                                     every poll until this write succeeds",
                                );
                            }
                        } else {
                            // Exponential back-off: initial_backoff * 2^attempt_count,
                            // capped at 1 hour.
                            let shift = msg.attempt_count.min(10);
                            let backoff_secs = self
                                .initial_backoff_secs
                                .saturating_mul(1u64 << shift)
                                .min(3600);
                            let retry_at = time::OffsetDateTime::now_utc()
                                + time::Duration::seconds(backoff_secs as i64);
                            warn!(
                                message_id    = %msg.message_id,
                                attempt_count = msg.attempt_count,
                                backoff_secs,
                                error         = %e,
                                "OutboxErpWorker: transient ERP error; rescheduling",
                            );
                            if let Err(re) = self.store.reschedule(msg.message_id, retry_at).await {
                                warn!(
                                    message_id = %msg.message_id,
                                    error = %re,
                                    "OutboxErpWorker: reschedule failed",
                                );
                            }
                        }
                    }
                    Err(e) => {
                        warn!(
                            message_id = %msg.message_id,
                            error = %e,
                            "OutboxErpWorker: permanent ERP error; dead-lettering",
                        );
                        // Record durably, then acknowledge to prevent infinite
                        // redelivery — the dead-letter sink is the audit trail.
                        // The order matters and stays: acknowledging first and
                        // crashing would lose the audit record entirely, whereas
                        // this way the worst case is a duplicate one.
                        if !self.dead_letter(&msg, &e.to_string()).await {
                            continue;
                        }
                        // Same reasoning as the exhausted-budget branch above:
                        // without the acknowledge the message is redelivered
                        // indefinitely, re-POSTing to an ERP that has already
                        // refused it permanently and appending a dead-letter
                        // record each time.
                        if let Err(ack) = self.store.acknowledge(msg.message_id).await {
                            tracing::error!(
                                message_id   = %msg.message_id,
                                message_type = %msg.message_type,
                                recipient    = %msg.recipient,
                                error        = %ack,
                                "OutboxErpWorker: dead-lettered message not acknowledged — \
                                 it stays in the outbox and will be retried and dead-lettered \
                                 again on every poll until this write succeeds",
                            );
                        }
                    }
                }
            }

            // Nothing in this batch was ours — sleep before polling again.
            if !handled_any
                && !mako_engine::builder::sleep_or_cancel(
                    self.poll_interval,
                    self.shutdown.as_ref(),
                )
                .await
            {
                return;
            }
        }
    }
}

/// E_0233 decision received by the gMSB while the LF/NB notices remain due.
#[derive(serde::Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct ProcessAnsweredData {
    pid: u32,
    melo_id: String,
    empfaengerrolle: String,
    own_role: String,
    partner_mp_id: String,
    answer_context: String,
    sparte: String,
    antwortcode: String,
    codeliste: String,
}

impl mako_service::cloudevent::EventPayload for ProcessAnsweredData {
    const TYPE: &'static str = mako_events::mako::PROCESS_ANSWERED;
}

/// The ERP notification an outbox message announces; `None` for a message
/// type that is no ERP notification.
pub(crate) fn erp_event(
    msg: &mako_engine::outbox::OutboxMessage,
) -> Option<Result<ErpEvent, ErpAdapterError>> {
    // Map message type to semantic ERP event type.  Skip messages
    // with unrecognised types rather than misclassifying them as
    // process failures — they may belong to a different delivery
    // channel.
    let raw_event_type = map_message_type_to_erp_event(&msg.message_type)?;

    // For APERAK rejections, promote the structured ERC code from
    // `payload["error_code"]` into the typed `AperakRejected.erc_code`
    // field so the CloudEvents `makoerc` extension is populated; for a
    // failed process, `payload["reason"]` into `ProcessFailed.reason`.
    let event_type = match raw_event_type {
        mako_engine::erp::ErpEventType::AperakRejected { .. } => {
            let erc_code = msg
                .payload
                .get("error_code")
                .and_then(|v| v.as_str())
                .map(mako_engine::erc::ErcCode::new);
            mako_engine::erp::ErpEventType::AperakRejected { erc_code }
        }
        mako_engine::erp::ErpEventType::ProcessFailed { .. } => {
            mako_engine::erp::ErpEventType::ProcessFailed {
                reason: msg
                    .payload
                    .get("reason")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .into(),
            }
        }
        other => other,
    };

    let pid = extract_pid(&msg.payload);
    let occurred_at = match msg.occurred_at {
        Some(received) => received,
        None if event_type == ErpEventType::ProcessInitiated
            && mako_markt::cloudevents::invoice_receipt_pid(pid) =>
        {
            return Some(Err(ErpAdapterError::payload(
                "invoice has no original transport receipt time",
            )));
        }
        None if event_type == ErpEventType::ProcessInitiated
            && pid == mako_wim::ersteinbau::VORABINFORMATION_PID
            && msg.payload["answer_context"] == "owed" =>
        {
            return Some(Err(ErpAdapterError::payload(
                "wMSB answer window has no original transport receipt time",
            )));
        }
        None => msg.created_at,
    };
    let mut payload = payload_with_antwort(msg, &event_type);
    let mut payload_schema = msg.payload_schema.as_deref().map(str::to_owned);
    if event_type == ErpEventType::ProcessAnswered {
        let data = match serde_json::from_value::<ProcessAnsweredData>(payload) {
            Ok(data) => data,
            Err(error) => return Some(Err(ErpAdapterError::payload(error.to_string()))),
        };
        payload = serde_json::to_value(data).expect("ProcessAnsweredData contains JSON scalars");
        payload_schema = Some(mako_service::cloudevent::schema_url(
            mako_events::mako::PROCESS_ANSWERED,
        ));
    }
    Some(Ok(ErpEvent {
        payload,
        idempotency_key: msg.message_id.to_string(),
        event_type,
        process_id: msg.process_id,
        tenant_id: msg.tenant_id,
        conversation_id: msg.conversation_id,
        causation_id: msg.causation_event_id,
        pid,
        payload_schema,
        occurred_at,
        workflow_name: msg.workflow_name.clone(),
        trace_context: msg.trace_context.clone(),
        akteur: msg.akteur,
    }))
}

/// The notification's `data`: the outbox payload, and on a completion the
/// Antwortcode the process ended on — `antwortcode` and `codeliste`, read once
/// here from the event envelope ([`OutboxMessage::antwort`]) so no workflow
/// has to restate it. A payload that already names a code keeps its own.
///
/// processd opens a refusal Klärfall from exactly these two keys.
///
/// [`OutboxMessage::antwort`]: mako_engine::outbox::OutboxMessage::antwort
fn payload_with_antwort(
    msg: &mako_engine::outbox::OutboxMessage,
    event_type: &ErpEventType,
) -> serde_json::Value {
    let mut payload = msg.payload.clone();
    if let (
        ErpEventType::ProcessCompleted | ErpEventType::ProcessAnswered,
        Some(antwort),
        Some(data),
    ) = (event_type, msg.antwort.as_ref(), payload.as_object_mut())
        && !data.contains_key("antwortcode")
    {
        data.insert("antwortcode".into(), antwort.code.clone().into());
        if let Some(liste) = &antwort.codeliste {
            data.entry("codeliste")
                .or_insert_with(|| liste.clone().into());
        }
    }
    payload
}

/// The CloudEvent JSON `WebhookErpAdapter` posts for `event`.
pub fn cloud_event_json(event: &ErpEvent) -> serde_json::Value {
    serde_json::to_value(CloudEventEnvelope::from_erp_event(event)).expect("serialisable")
}

/// Map an ERP event to the terminal [`ProcessOutcome`] it represents.
///
/// `None` for events that are progress notifications rather than endings
/// (`ProcessInitiated`, `ContrlReceived`, `AperakAccepted` — an accepted APERAK
/// acknowledges receipt, it does not end the process).
///
/// A lapsed Antwortfrist is no ending either: the process stays open for a
/// late answer (`FristAbgelaufen` keeps what was outstanding), so counting the
/// notice would count a running process as completed and count it again when
/// it does end. A workflow that ends on the lapse reports that end with its
/// own `ProcessCompleted` or `ProcessFailed`.
fn terminal_outcome(event: &ErpEventType) -> Option<ProcessOutcome> {
    match event {
        ErpEventType::ProcessCompleted => Some(ProcessOutcome::Accepted),
        ErpEventType::AperakRejected { .. } => Some(ProcessOutcome::Rejected),
        ErpEventType::ProcessFailed { .. } => Some(ProcessOutcome::Cancelled),
        _ => None,
    }
}

/// Whether this outbox message belongs to the ERP notifier rather than to a
/// wire transport.
///
/// makod runs two consumers over one outbox — the AS4/webhook transport and
/// this ERP worker — and the store has no per-message ownership of its own.
/// This is that ownership rule, and both sides read it from here so they cannot
/// drift apart: the ERP worker takes what it maps, the transports decline it.
///
/// It is not cosmetic. Without it the transport picked up internal lifecycle
/// notifications, found no EDIFACT renderer for them, and posted the raw JSON
/// to the market partner's endpoint — a `ProcessInitiated` delivered to a
/// counterparty as though it were a market message.
#[must_use]
pub fn is_erp_notification(msg_type: &str) -> bool {
    msg_type.starts_with("ERP_") || map_message_type_to_erp_event(msg_type).is_some()
}

/// Map an outbox `message_type` string to a semantic [`ErpEventType`].
///
/// Returns `None` for unrecognised message types so the worker can skip them
/// instead of misclassifying them as process failures.
fn map_message_type_to_erp_event(msg_type: &str) -> Option<mako_engine::erp::ErpEventType> {
    use mako_engine::erp::ErpEventType;
    Some(match msg_type {
        "AperakAccepted" => ErpEventType::AperakAccepted,
        "AperakRejected" => ErpEventType::AperakRejected { erc_code: None },
        "AntwortfristAbgelaufen" => ErpEventType::AntwortfristAbgelaufen,
        "ContrlReceived" => ErpEventType::ContrlReceived,
        "ProcessAnswered" => ErpEventType::ProcessAnswered,
        "ProcessCompleted" => ErpEventType::ProcessCompleted,
        "ProcessInitiated" => ErpEventType::ProcessInitiated,
        "MaloIdentified" => ErpEventType::MaloIdentified,
        // WiM Steuerungsauftrag positive Endantwort (PID 55168) — triggers VPP billing.
        "DispatchConfirmed" => ErpEventType::VppDispatchConfirmed,
        // GaBi Gas § 47 Ziffer 1 KoV XV final-allocation window closed unsettled.
        "GabiFinalAllocationOverdue" => ErpEventType::GabiFinalAllocationOverdue,
        // The three nomination outcomes a BKV has to act on.
        "GabiNominationCurtailed" => ErpEventType::GabiNominationCurtailed,
        "GabiNominationRejected" => ErpEventType::GabiNominationRejected,
        "GabiNomresMissing" => ErpEventType::GabiNomresMissing,
        // GPKE Teil 2 Kap. 2.1.2 Nr. 4 — the LFA released the Marktlokation, or
        // its window lapsed and the Festlegung released it for them.
        "LfaAntwortAufAbmeldeanfrage" => ErpEventType::AbmeldeanfrageBeantwortet,
        // A process whose Marktnachricht could not be delivered; the worker
        // promotes `payload["reason"]` into the typed field.
        "ProcessFailed" => ErpEventType::ProcessFailed { reason: "".into() },
        // Written beside every dead-letter record, in its transaction.
        mako_engine::dead_letter::DEAD_LETTER_RECORDED => ErpEventType::DeadLetterRecorded,
        _ => return None,
    })
}

/// Extract the `pid` field from a BO4E outbox payload, if present.
fn extract_pid(payload: &serde_json::Value) -> u32 {
    payload
        .get("pid")
        .and_then(serde_json::Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    #[test]
    fn process_answered_schema_matches_the_emitted_data() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("events");
        let schema = mako_service::cloudevent::event_schema::<super::ProcessAnsweredData>();
        mako_service::cloudevent::compare_event_schemas(&dir, &[schema]).unwrap();
    }

    /// The CloudEvent `time` is when the occurrence happened: for a message
    /// caused by an inbound Marktnachricht the receipt instant, which processd
    /// counts the Antwortfrist from — not the instant the entry was enqueued.
    #[test]
    fn the_cloud_event_time_is_the_occurrence() {
        use mako_engine::ids::{
            ConversationId, CorrelationId, EventId, ProcessId, StreamId, TenantId,
        };
        let mut msg = mako_engine::outbox::OutboxMessage::new(
            StreamId::new("process/t/p"),
            ProcessId::new(),
            TenantId::new(),
            CorrelationId::new(),
            ConversationId::new(),
            EventId::new(),
            "ProcessInitiated",
            "9900357000004",
            serde_json::json!({}),
        );
        assert_eq!(
            super::erp_event(&msg).unwrap().unwrap().occurred_at,
            msg.created_at
        );
        msg.payload = serde_json::json!({"pid": 31002});
        assert!(
            super::erp_event(&msg).unwrap().is_err(),
            "an invoice needs its original transport receipt"
        );
        msg.payload = serde_json::json!({"pid": 21029, "answer_context": "expected"});
        assert_eq!(
            super::erp_event(&msg).unwrap().unwrap().occurred_at,
            msg.created_at
        );
        msg.payload["answer_context"] = "owed".into();
        assert!(super::erp_event(&msg).unwrap().is_err());
        let received = time::macros::datetime!(2026-07-07 10:00 UTC);
        msg.occurred_at = Some(received);
        let event = super::erp_event(&msg).unwrap().unwrap();
        assert_eq!(event.occurred_at, received);
        assert_eq!(
            super::cloud_event_json(&event)["time"],
            "2026-07-07T10:00:00Z"
        );
    }

    /// The outbox `message_type` is a bare string shared across crate
    /// boundaries: a workflow in `mako-gabi-gas` writes it and
    /// [`map_message_type_to_erp_event`] here reads it, with no type linking
    /// the two. A rename on either side compiles cleanly and silently turns the
    /// notification into an unrecognised type the worker skips.
    #[test]
    fn every_enqueued_message_type_maps_to_a_cloud_event() {
        use super::map_message_type_to_erp_event;

        // Written by domain workflows via `PendingOutbox::new`.
        for msg_type in [
            "AperakAccepted",
            "AperakRejected",
            "AntwortfristAbgelaufen",
            "ContrlReceived",
            "ProcessCompleted",
            "ProcessInitiated",
            "ProcessAnswered",
            "MaloIdentified",
            "DispatchConfirmed",
            "GabiFinalAllocationOverdue",
            "LfaAntwortAufAbmeldeanfrage",
            "ProcessFailed",
            // Written by the dead-letter sink beside each record.
            mako_engine::dead_letter::DEAD_LETTER_RECORDED,
        ] {
            let event = map_message_type_to_erp_event(msg_type).unwrap_or_else(|| {
                panic!(
                    "`{msg_type}` maps to no ErpEventType — it would be \
                                           skipped by OutboxErpWorker and never delivered"
                )
            });
            assert!(
                event.cloud_event_type().starts_with("de."),
                "`{msg_type}` must map to a reverse-DNS CloudEvent type",
            );
        }
    }

    fn completion(
        antwort: Option<mako_engine::envelope::Antwortcode>,
        payload: serde_json::Value,
    ) -> serde_json::Value {
        use mako_engine::ids::{
            ConversationId, CorrelationId, EventId, ProcessId, StreamId, TenantId,
        };
        let mut msg = mako_engine::outbox::OutboxMessage::new(
            StreamId::new("process/t/p"),
            ProcessId::new(),
            TenantId::new(),
            CorrelationId::new(),
            ConversationId::new(),
            EventId::new(),
            "ProcessCompleted",
            "9900357000004",
            payload,
        );
        msg.antwort = antwort;
        super::erp_event(&msg)
            .expect("an ERP event")
            .expect("valid occurrence")
            .payload
    }

    /// The Antwortcode a process ended on rides its completion, read from
    /// the envelope — whatever the workflow put in its payload; a payload that
    /// names its own code keeps it.
    #[test]
    fn a_completion_carries_the_envelopes_antwortcode() {
        let a02 = mako_engine::envelope::Antwortcode::new("A02", Some("E_0622"));
        let data = completion(Some(a02.clone()), serde_json::json!({ "pid": 55_003 }));
        assert_eq!(data["antwortcode"], "A02");
        assert_eq!(data["codeliste"], "E_0622");
        let own = completion(
            Some(a02),
            serde_json::json!({ "antwortcode": "Z12", "codeliste": "E_0607" }),
        );
        assert_eq!(
            (own["antwortcode"].as_str(), own["codeliste"].as_str()),
            (Some("Z12"), Some("E_0607"))
        );
        let none = completion(None, serde_json::json!({}));
        assert!(none.get("antwortcode").is_none());
    }

    /// makod's ERP notifications reach webhook subscribers through marktd:
    /// makod keeps no PostgreSQL, so its `[erp] webhook_url` names marktd's
    /// `[webhook] inbound_path`, and marktd's ingest enqueues each event on its
    /// `event_outbox`, which the shared subscription module fans out. What
    /// makod sends must therefore be what that ingest accepts: a Standard
    /// Webhooks signature `webhook::verify_request` admits under the shared
    /// secret, a body that reads as an `InboundMakoEvent`, and `webhook-id`
    /// equal to the CloudEvent `id`, the key a subscriber deduplicates on.
    #[tokio::test]
    async fn makods_erp_notification_is_what_marktds_ingest_accepts() {
        use mako_engine::erp::ErpAdapter as _;
        use mako_engine::ids::{
            ConversationId, CorrelationId, EventId, ProcessId, StreamId, TenantId,
        };

        type Seen = (axum::http::HeaderMap, axum::body::Bytes);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Seen>();
        let app = axum::Router::new().route(
            "/inbound",
            axum::routing::post(
                move |headers: axum::http::HeaderMap, body: axum::body::Bytes| {
                    let tx = tx.clone();
                    async move {
                        tx.send((headers, body))
                            .expect("the test holds the receiver");
                        axum::http::StatusCode::ACCEPTED
                    }
                },
            ),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("addr");
        tokio::spawn(async move { axum::serve(listener, app).await });

        let msg = mako_engine::outbox::OutboxMessage::new(
            StreamId::new("process/t/p"),
            ProcessId::new(),
            TenantId::new(),
            CorrelationId::new(),
            ConversationId::new(),
            EventId::new(),
            "ProcessCompleted",
            "9900357000004",
            serde_json::json!({ "pid": 55_002 }),
        );
        let event = super::erp_event(&msg)
            .expect("an ERP event")
            .expect("valid occurrence");
        let key = event.idempotency_key.clone();
        let secret = "whsec_bWFya3RkLWluYm91bmQtc2VjcmV0";
        super::WebhookErpAdapter::new(
            format!("http://{addr}/inbound"),
            Some(secrecy::SecretString::from(secret.to_owned())),
        )
        .notify(event)
        .await
        .expect("delivered");

        let (headers, body) = rx.recv().await.expect("one delivery");
        let id =
            mako_service::webhook::verify_request(Some(b"marktd-inbound-secret"), &headers, &body)
                .expect("marktd's verifier admits the signature");
        assert_eq!(
            id.as_ref().map(mako_service::webhook::WebhookId::as_str),
            Some(key.as_str())
        );
        let inbound: mako_markt::cloudevents::InboundMakoEvent =
            serde_json::from_slice(&body).expect("marktd's ingest reads the body");
        assert_eq!(inbound.id, key);
        assert_eq!(inbound.specversion, "1.0");
        assert_eq!(inbound.makopid, Some(55_002));
    }

    /// The GaBi Gas notification must land on the type `gabi-gas-agent`
    /// subscribes to, not merely on *some* type.
    #[test]
    fn the_gabi_overdue_notification_carries_the_alocat_missing_type() {
        use super::map_message_type_to_erp_event;

        let event = map_message_type_to_erp_event("GabiFinalAllocationOverdue").expect("mapped");
        assert_eq!(event.cloud_event_type(), mako_events::gabi::ALOCAT_MISSING);
    }

    #[test]
    fn sha256_known_vector() {
        // SHA-256("abc") — NIST FIPS 180-4 Example 1.
        use sha2::{Digest, Sha256};
        let digest = Sha256::digest(b"abc");
        let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(
            hex,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        );
    }
}

#[cfg(test)]
mod terminal_outcome_tests {
    use super::terminal_outcome;
    use mako_engine::erp::ErpEventType;
    use mako_engine::metrics::ProcessOutcome;

    /// An accepted APERAK acknowledges *receipt*; the process continues.
    /// Counting it as a completion would make every GPKE process look finished
    /// the moment the counterparty confirmed the interchange parsed.
    #[test]
    fn an_accepted_aperak_is_not_a_completion() {
        assert!(terminal_outcome(&ErpEventType::AperakAccepted).is_none());
        assert!(terminal_outcome(&ErpEventType::ProcessInitiated).is_none());
        assert!(terminal_outcome(&ErpEventType::ContrlReceived).is_none());
    }

    #[test]
    fn the_three_endings_map_to_their_outcomes() {
        assert_eq!(
            terminal_outcome(&ErpEventType::ProcessCompleted),
            Some(ProcessOutcome::Accepted)
        );
        assert_eq!(
            terminal_outcome(&ErpEventType::AperakRejected { erc_code: None }),
            Some(ProcessOutcome::Rejected)
        );
        assert_eq!(
            terminal_outcome(&ErpEventType::ProcessFailed {
                reason: "regulatory timeout".into()
            }),
            Some(ProcessOutcome::Cancelled)
        );
    }

    /// A lapse on a process that keeps running is no completion: the
    /// process stays open for a late answer and is counted when it ends.
    #[test]
    fn a_lapse_that_continues_counts_no_completion() {
        assert_eq!(terminal_outcome(&ErpEventType::ProcessAnswered), None);
        assert_eq!(
            terminal_outcome(&ErpEventType::AntwortfristAbgelaufen),
            None
        );
    }

    /// The outbox has two consumers and no ownership column. This is the rule
    /// that splits them, and it is asserted from both sides: what the ERP
    /// worker maps, the transport must decline, and vice versa.
    ///
    /// The regression it pins: a `ProcessInitiated` reaching the AS4/webhook
    /// transport, which has no renderer for it and posted the raw payload JSON
    /// to the market partner.
    #[test]
    fn the_transport_and_the_erp_worker_claim_disjoint_message_types() {
        use super::is_erp_notification;

        // Every type the ERP worker handles belongs to the ERP worker.
        for erp_type in [
            "ProcessInitiated",
            "ProcessAnswered",
            "ProcessCompleted",
            "AperakAccepted",
            "AperakRejected",
            "AntwortfristAbgelaufen",
            "ContrlReceived",
            "MaloIdentified",
            "DispatchConfirmed",
            "LfaAntwortAufAbmeldeanfrage",
            "ProcessFailed",
            mako_engine::dead_letter::DEAD_LETTER_RECORDED,
        ] {
            assert!(
                is_erp_notification(erp_type),
                "{erp_type} maps to an ERP event, so the transport must not send it",
            );
        }

        // And every wire message type belongs to the transport. `APERAK` is the
        // one to watch: the ERP worker has `AperakAccepted`/`AperakRejected`
        // event names, and confusing either for the EDIFACT message type would
        // stop real APERAKs from ever being transmitted.
        for wire_type in [
            "UTILMD",
            "APERAK",
            "MSCONS",
            "CONTRL",
            "ORDERS",
            "ORDRSP",
            "IFTSTA",
            "INVOIC",
            "REMADV",
            "MaloIdentCallback",
        ] {
            assert!(
                !is_erp_notification(wire_type),
                "{wire_type} is a wire message — the transport must own it",
            );
        }
    }
}
