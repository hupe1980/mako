//! Delivers engine outcomes to ERP subscribers from the durable engine outbox.

use mako_engine::erp::{ErpAdapter, ErpAdapterError, ErpEvent, ErpEventType};
use mako_engine::metrics::{EngineMetrics, ProcessOutcome};
use mako_service::webhook::SigningKeys;
use serde::Serialize;
use tracing::{info, warn};

mod lifecycle;
pub use lifecycle::DisplacedSupplier;
mod records;

fn cloud_event_type(kind: &ErpEventType) -> &'static str {
    match kind {
        ErpEventType::MessageSent => mako_events::mako::MESSAGE_SENT,
        ErpEventType::MessageReceived => mako_events::mako::MESSAGE_RECEIVED,
        ErpEventType::ProcessInitiated => mako_events::mako::PROCESS_INITIATED,
        ErpEventType::AperakAccepted => mako_events::mako::APERAK_ACCEPTED,
        ErpEventType::AperakRejected { .. } => mako_events::mako::APERAK_REJECTED,
        ErpEventType::AntwortfristAbgelaufen => mako_events::mako::ANTWORTFRIST_ABGELAUFEN,
        ErpEventType::ContrlReceived => mako_events::mako::CONTRL_RECEIVED,
        ErpEventType::ProcessDelivered => mako_events::mako::PROCESS_DELIVERED,
        ErpEventType::ProcessAnswered => mako_events::mako::PROCESS_ANSWERED,
        ErpEventType::ProcessCompleted => mako_events::mako::PROCESS_COMPLETED,
        ErpEventType::MaloIdentified => mako_events::mako::MALO_IDENTIFIED,
        ErpEventType::ProcessFailed { .. } => mako_events::mako::PROCESS_FAILED,
        ErpEventType::VppDispatchConfirmed => mako_events::vpp::DISPATCH_CONFIRMED,
        ErpEventType::GabiFinalAllocationOverdue => mako_events::gabi::ALOCAT_MISSING,
        ErpEventType::GabiNominationCurtailed => mako_events::gabi::NOMINATION_CURTAILED,
        ErpEventType::GabiNominationRejected => mako_events::gabi::NOMINATION_REJECTED,
        ErpEventType::GabiNomresMissing => mako_events::gabi::NOMRES_MISSING,
        ErpEventType::AbmeldeanfrageBeantwortet => mako_events::mako::ABMELDEANFRAGE_BEANTWORTET,
        ErpEventType::DeadLetterRecorded => mako_events::mako::DEAD_LETTER_RECORDED,
    }
}

fn cloud_event(event: ErpEvent) -> mako_service::CloudEvent {
    if matches!(
        event.event_type,
        ErpEventType::MessageSent | ErpEventType::MessageReceived
    ) {
        let subject = format!(
            "message/{}",
            event.payload["reference"].as_str().unwrap_or_default()
        );
        let process = event.payload["process"].as_str().map(str::to_owned);
        let mut envelope = mako_service::CloudEvent::new(
            mako_service::source("makod", &event.tenant_id.to_string()),
            cloud_event_type(&event.event_type),
            subject,
            event.payload,
        )
        .with_id(event.idempotency_key)
        .extension_opt("correlationid", process)
        .extension_opt("traceparent", event.trace_context.as_deref());
        envelope.time = event.occurred_at;
        envelope.dataschema = event.payload_schema;
        return envelope;
    }
    let mut envelope = mako_service::CloudEvent::new(
        mako_service::source("makod", &event.tenant_id.to_string()),
        cloud_event_type(&event.event_type),
        event.process_id.to_string(),
        event.payload,
    )
    .with_id(event.idempotency_key)
    .extension("correlationid", event.conversation_id.to_string())
    .extension("causationid", event.causation_id.to_string())
    .extension("makoconvid", event.conversation_id.to_string())
    .extension("makocausationid", event.causation_id.to_string())
    .extension("makopid", event.pid)
    .extension("makoakteur", event.akteur.as_str())
    .extension_opt(
        "makoworkflow",
        (!event.workflow_name.is_empty()).then_some(event.workflow_name.as_ref()),
    )
    .extension_opt("traceparent", event.trace_context.as_deref());
    envelope.time = event.occurred_at;
    envelope.dataschema = event.payload_schema;
    match &event.event_type {
        ErpEventType::ProcessFailed { reason } => {
            envelope.extension("makofailreason", reason.as_ref())
        }
        ErpEventType::AperakRejected { erc_code } => {
            envelope.extension_opt("makoerc", erc_code.as_ref().map(|c| c.as_str()))
        }
        _ => envelope,
    }
}

// ── WebhookErpAdapter ─────────────────────────────────────────────────────────

/// Posts CloudEvents with the outbox ID as the delivery key. Signed deliveries
/// authenticate the serialized body. HTTP 429 and server errors are retryable.
#[derive(Clone)]
pub struct WebhookErpAdapter {
    client: reqwest::Client,
    erp_url: String,
    keys: SigningKeys,
}

impl WebhookErpAdapter {
    /// Create a new adapter that POSTs to `erp_url`.
    ///
    /// The default HTTP timeout is 30 seconds.  Use [`WebhookErpAdapter::with_timeout`]
    /// to override.
    ///
    /// # Panics
    ///
    /// Panics if the `reqwest::Client` cannot be built (e.g. TLS stack
    /// unavailable).
    #[must_use]
    pub fn new(erp_url: impl Into<String>, keys: SigningKeys) -> Self {
        Self::with_timeout(erp_url, keys, std::time::Duration::from_secs(30))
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
        keys: SigningKeys,
        timeout: std::time::Duration,
    ) -> Self {
        let client = reqwest::Client::builder()
            .timeout(timeout)
            .build()
            .expect("WebhookErpAdapter: reqwest::Client build failed");
        Self {
            client,
            erp_url: erp_url.into(),
            keys,
        }
    }
}

impl ErpAdapter for WebhookErpAdapter {
    async fn notify(&self, event: ErpEvent) -> Result<(), ErpAdapterError> {
        let label = event.event_type.label();
        let envelope = cloud_event(event);
        let body = serde_json::to_vec(&envelope)
            .map_err(|e| ErpAdapterError::payload(format!("serialise CloudEvent: {e}")))?;

        let mut builder = self
            .client
            .post(&self.erp_url)
            // durable: the ERP worker drains the engine outbox and retries the message
            // until this returns Ok.
            .header("Content-Type", "application/cloudevents+json")
            .header("X-Idempotency-Key", &envelope.id);

        builder = mako_service::webhook::with_traceparent(
            builder,
            envelope.extensions.get("traceparent"),
        );
        for (name, value) in self
            .keys
            .headers(
                &envelope.id,
                time::OffsetDateTime::now_utc().unix_timestamp(),
                &body,
            )
            .map_err(ErpAdapterError::payload)?
        {
            builder = builder.header(name, value);
        }

        let resp = builder
            .body(body)
            .send()
            .await
            .map_err(|e| ErpAdapterError::transport(format!("HTTP send: {e}")))?;

        let status = resp.status();
        if status.is_success() {
            info!(
                idempotency_key = %envelope.id,
                event_type      = label,
                status          = status.as_u16(),
                url             = %self.erp_url,
                "WebhookErpAdapter: delivered",
            );
            return Ok(());
        }

        // 429 and 5xx are transient; everything else is permanent.
        if status.as_u16() == 429 || status.is_server_error() {
            warn!(
                idempotency_key = %envelope.id,
                event_type      = label,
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
            idempotency_key = %envelope.id,
            event_type      = label,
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
            // Ownership, read from the one place that defines it: the transport
            // worker declines exactly what this claims, so no message has two
            // owners and none has none. A `payload_schema` is not an ERP marker
            // — a UTILMD carrying BO4E has one.
            let due = self
                .store
                .pending_where(self.batch_size, time::OffsetDateTime::now_utc(), &|m| {
                    is_erp_notification(&m.message_type)
                })
                .await;
            let batch = match due {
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

            let mut store_refused = false;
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
                // `ERP_…` is this worker's by prefix; one it cannot map is
                // nobody else's either, so it is dead-lettered by name.
                let event = erp_event(&msg).unwrap_or_else(|| {
                    Err(ErpAdapterError::permanent(format!(
                        "no ERP event for outbox message type {}",
                        msg.message_type
                    )))
                });

                let delivery = match event {
                    Ok(event) => {
                        let outcome = terminal_outcome(&event.event_type, &event.payload);
                        self.adapter.notify(event).await.map(|()| outcome)
                    }
                    Err(err) => Err(err),
                };
                match delivery {
                    Ok(outcome) => {
                        if let Err(e) = self.store.acknowledge(msg.message_id).await {
                            store_refused = true;
                            warn!(
                                message_id = %msg.message_id,
                                error = %e,
                                "OutboxErpWorker: acknowledge failed",
                            );
                        } else if let Some(outcome) = outcome {
                            // A retry is another delivery attempt, not another completed case.
                            let family = crate::orchestrator::process_family::from_workflow(
                                &msg.workflow_name,
                            );
                            EngineMetrics::global().process_completed(family, outcome);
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
                                store_refused = true;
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
                                store_refused = true;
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
                                store_refused = true;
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
                            store_refused = true;
                            continue;
                        }
                        // Same reasoning as the exhausted-budget branch above:
                        // without the acknowledge the message is redelivered
                        // indefinitely, re-POSTing to an ERP that has already
                        // refused it permanently and appending a dead-letter
                        // record each time.
                        if let Err(ack) = self.store.acknowledge(msg.message_id).await {
                            store_refused = true;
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

            // What the store refused is still due; do not spin on it.
            if store_refused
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

/// Delivery of the gMSB’s announcement to the addressed wMSB. The event time is the original receipt.
#[derive(serde::Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct ProcessDeliveredData {
    pid: u32,
    melo_id: String,
    own_role: String,
    own_mp_id: String,
    partner_mp_id: String,
    empfaengerrolle: String,
    answer_context: String,
    sparte: String,
    document_number: String,
}

impl mako_service::cloudevent::EventPayload for ProcessDeliveredData {
    const TYPE: &'static str = mako_events::mako::PROCESS_DELIVERED;
}

/// Validate and map an ERP outbox notice. Other delivery channels return `None`.
///
/// # Errors
/// A notice whose data or transport context fails its producer contract.
#[must_use]
pub fn erp_event(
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
    let modell_2 = matches!(
        (pid, msg.workflow_name.as_ref()),
        (55238, "emob-anmeldung") | (55240, "emob-zuordnungsende") | (55242, "emob-abmeldung")
    );
    let sperrung_nb = matches!(
        msg.workflow_name.as_ref(),
        mako_gpke::SPERRUNG_WORKFLOW_NAME | mako_geli_gas::GELI_GAS_SPERRUNG_NB_WORKFLOW_NAME
    );
    let occurred_at = match msg.occurred_at {
        Some(received) => received,
        None if event_type == ErpEventType::ProcessDelivered => {
            return Some(Err(ErpAdapterError::payload(
                "delivery lacks its original receipt instant",
            )));
        }
        None if event_type == ErpEventType::ProcessInitiated
            && (mako_wim::preisanfrage::REQOTE_PIDS.contains(&pid) || pid == 35_003) =>
        {
            return Some(Err(ErpAdapterError::payload(
                "price request lacks its original receipt time",
            )));
        }
        None if event_type == ErpEventType::ProcessInitiated
            && matches!(
                (msg.workflow_name.as_ref(), pid),
                ("gpke-supplier-change", 55_001 | 55_077) | ("geli-gas-supplier-change", 44_001)
            ) =>
        {
            return Some(Err(ErpAdapterError::payload(
                "supplier application has no original transport receipt time",
            )));
        }
        None if event_type == ErpEventType::ProcessInitiated
            && mako_markt::domain::invoice_receipt_pid(pid) =>
        {
            return Some(Err(ErpAdapterError::payload(
                "invoice has no original transport receipt time",
            )));
        }
        None if event_type == ErpEventType::ProcessInitiated
            && (modell_2
                || mako_wim::DEVICE_CHANGE_PIDS.contains(&pid)
                || matches!(
                    pid,
                    mako_wim::ersteinbau::VORABINFORMATION_PID
                        | mako_gpke::sperrung_msb::ANFRAGE_PID
                )
                || sperrung_nb)
            && msg.payload["answer_context"] == "owed" =>
        {
            return Some(Err(ErpAdapterError::payload(
                "answer window has no original transport receipt time",
            )));
        }
        None if modell_2
            && event_type == ErpEventType::ProcessCompleted
            && msg.payload["answer_context"] == "expected" =>
        {
            return Some(Err(ErpAdapterError::payload(
                "Modell 2 answer has no transport receipt time",
            )));
        }
        None => msg.created_at,
    };
    let mut payload = payload_with_antwort(msg, &event_type);
    if mako_wim::DEVICE_CHANGE_PIDS.contains(&pid) && event_type == ErpEventType::ProcessInitiated {
        let Some(reference) = crate::orchestrator::market_reference::device_change(
            pid,
            payload["partner_mp_id"].as_str().unwrap_or_default(),
            payload["own_mp_id"].as_str().unwrap_or_default(),
            payload["document_number"].as_str().unwrap_or_default(),
            payload["vorgangsnummer"].as_str().unwrap_or_default(),
        ) else {
            return Some(Err(ErpAdapterError::payload(
                "incomplete MSB-Wechsel order reference",
            )));
        };
        let data = payload.as_object_mut().expect("addressed inquiry");
        data.remove("document_number");
        data.insert("market_reference".into(), serde_json::json!(reference));
    }
    if modell_2
        && matches!(
            event_type,
            ErpEventType::ProcessInitiated | ErpEventType::ProcessCompleted
        )
    {
        use mako_service::market_reference::Direction;
        let own = payload["own_mp_id"].as_str().unwrap_or_default();
        let partner = payload["partner_mp_id"].as_str().unwrap_or_default();
        let (direction, sender, receiver) = match payload["answer_context"].as_str() {
            Some("owed") => (Direction::Inbound, partner, own),
            Some("expected") => (Direction::Outbound, own, partner),
            _ => {
                return Some(Err(ErpAdapterError::payload(
                    "missing Modell 2 answer context",
                )));
            }
        };
        let reference = crate::orchestrator::market_reference::modell_2_address(
            direction,
            pid,
            sender,
            receiver,
            payload["document_number"].as_str().unwrap_or_default(),
            payload["vorgangsnummer"].as_str().unwrap_or_default(),
        );
        if !reference.is_valid() {
            return Some(Err(ErpAdapterError::payload(
                "incomplete Modell 2 reference",
            )));
        }
        let role = match reference.direction {
            Direction::Inbound => &reference.receiver.role,
            Direction::Outbound => &reference.sender.role,
        };
        let data = payload
            .as_object_mut()
            .expect("the addressed request carries named fields");
        data.remove("document_number");
        data.remove("vorgangsnummer");
        data.insert("own_role".into(), serde_json::json!(role));
        data.insert("market_reference".into(), serde_json::json!(reference));
    }
    if pid == mako_wim::ersteinbau::VORABINFORMATION_PID
        && payload.get("vorabinformation_ref").is_some()
    {
        let Some(reference) = announcement_reference(&payload) else {
            return Some(Err(ErpAdapterError::payload(
                "incomplete announcement reference",
            )));
        };
        let data = payload
            .as_object_mut()
            .expect("the announcement carries named fields");
        data.remove("vorabinformation_ref");
        data.remove("vorgangsnummer");
        data.insert("market_reference".into(), serde_json::json!(reference));
    }
    if pid == mako_gpke::sperrung_msb::ANFRAGE_PID
        && matches!(
            msg.workflow_name.as_ref(),
            "gpke-sperrung-msb" | "geli-gas-sperrung-msb"
        )
    {
        let reference = crate::orchestrator::market_reference::blocking_order(
            payload["partner_mp_id"].as_str().unwrap_or_default(),
            payload["own_mp_id"].as_str().unwrap_or_default(),
            payload["order_reference"].as_str().unwrap_or_default(),
        );
        if !reference.is_valid() {
            return Some(Err(ErpAdapterError::payload("incomplete 17116 reference")));
        }
        let data = payload
            .as_object_mut()
            .expect("the order carries named fields");
        data.remove("order_reference");
        data.insert("market_reference".into(), serde_json::json!(reference));
    }
    if sperrung_nb
        && matches!(
            event_type,
            ErpEventType::ProcessInitiated
                | ErpEventType::ProcessAnswered
                | ErpEventType::ProcessCompleted
        )
        && let Err(error) = address_received_order(&mut payload, pid)
    {
        return Some(Err(error));
    }
    if mako_wim::technik_aenderung::RECEIVE_ORDERS_PIDS.contains(&pid)
        && matches!(
            event_type,
            ErpEventType::ProcessAnswered | ErpEventType::ProcessCompleted
        )
        && let Err(error) = address_field_order(&mut payload, pid)
    {
        return Some(Err(error));
    }
    if event_type == ErpEventType::ProcessCompleted
        && pid == 55_691
        && let Some(origin) = payload["paket"]["origin"].as_object_mut()
    {
        origin.insert("process_id".into(), serde_json::json!(msg.process_id));
    }
    let mut payload_schema = match records::bind_native(&event_type, &mut payload) {
        Ok(native) => native.or_else(|| msg.payload_schema.as_deref().map(str::to_owned)),
        Err(error) => return Some(Err(ErpAdapterError::payload(error))),
    };
    if event_type == ErpEventType::ProcessDelivered {
        if let Err(error) = serde_json::from_value::<ProcessDeliveredData>(payload.clone()) {
            return Some(Err(ErpAdapterError::payload(error.to_string())));
        }
        payload_schema = Some(mako_service::cloudevent::schema_url(
            mako_events::mako::PROCESS_DELIVERED,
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

/// The LF's Sperr- or Entsperrauftrag, addressed the way every notice about it
/// addresses it — the Stornierung 39000 included, whose own number the notice
/// does not carry.
fn address_received_order(
    payload: &mut serde_json::Value,
    pid: u32,
) -> Result<(), ErpAdapterError> {
    let order_pid = payload["order_pid"]
        .as_u64()
        .and_then(|v| u32::try_from(v).ok())
        .unwrap_or(pid);
    let reference = crate::orchestrator::market_reference::order(
        mako_service::market_reference::Direction::Inbound,
        (payload["partner_mp_id"].as_str().unwrap_or_default(), "LF"),
        (payload["own_mp_id"].as_str().unwrap_or_default(), "NB"),
        payload["order_reference"].as_str().unwrap_or_default(),
        order_pid,
    );
    let (true, Some(data)) = (reference.is_valid(), payload.as_object_mut()) else {
        return Err(ErpAdapterError::payload(
            "incomplete Sperrauftrag reference",
        ));
    };
    data.remove("order_reference");
    data.remove("order_pid");
    data.insert("market_reference".into(), serde_json::json!(reference));
    Ok(())
}

/// The Auftrag Änderung der Technik, addressed once the MSB has stated the
/// Marktrolle its sender ordered in.
fn address_field_order(payload: &mut serde_json::Value, pid: u32) -> Result<(), ErpAdapterError> {
    let reference = crate::orchestrator::market_reference::order(
        mako_service::market_reference::Direction::Inbound,
        (
            payload["partner_mp_id"].as_str().unwrap_or_default(),
            payload["besteller"].as_str().unwrap_or_default(),
        ),
        (payload["own_mp_id"].as_str().unwrap_or_default(), "MSB"),
        payload["document_number"].as_str().unwrap_or_default(),
        pid,
    );
    let (true, Some(data)) = (reference.is_valid(), payload.as_object_mut()) else {
        return Err(ErpAdapterError::payload("incomplete 17011 reference"));
    };
    data.remove("besteller");
    data.insert("market_reference".into(), serde_json::json!(reference));
    Ok(())
}

fn announcement_reference(
    data: &serde_json::Value,
) -> Option<mako_service::market_reference::MarketReference> {
    use mako_service::market_reference::Direction;
    let own = data["own_mp_id"].as_str()?;
    let partner = data["partner_mp_id"].as_str()?;
    let (direction, gmsb, receiver, role) = match data["answer_context"].as_str()? {
        "expected" => (Direction::Outbound, own, partner, "MSB"),
        "owed" | "informational" => (Direction::Inbound, partner, own, data["own_role"].as_str()?),
        _ => return None,
    };
    let reference = crate::orchestrator::market_reference::announcement(
        direction,
        gmsb,
        receiver,
        role,
        &mako_wim::geraetewechsel::IftstaReferenz {
            dokumentennummer: data["vorabinformation_ref"].as_str()?.into(),
            vorgangsnummer: data["vorgangsnummer"].as_str()?.into(),
        },
    );
    reference.is_valid().then_some(reference)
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
pub fn cloud_event_json(event: ErpEvent) -> Result<serde_json::Value, ErpAdapterError> {
    serde_json::to_value(cloud_event(event))
        .map_err(|err| ErpAdapterError::payload(err.to_string()))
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
fn terminal_outcome(event: &ErpEventType, data: &serde_json::Value) -> Option<ProcessOutcome> {
    match event {
        ErpEventType::ProcessCompleted if data["outcome"] == "cancelled" => {
            Some(ProcessOutcome::Cancelled)
        }
        ErpEventType::ProcessCompleted
            if data["outcome"] == "rejected" || data["accepted"] == false =>
        {
            Some(ProcessOutcome::Rejected)
        }
        ErpEventType::ProcessCompleted => Some(ProcessOutcome::Accepted),
        ErpEventType::AperakRejected { .. } => Some(ProcessOutcome::Rejected),
        ErpEventType::ProcessFailed { .. } => Some(ProcessOutcome::Failed),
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
        "MessageSent" => ErpEventType::MessageSent,
        "MessageReceived" => ErpEventType::MessageReceived,
        "ProcessDelivered" => ErpEventType::ProcessDelivered,
        "ProcessAnswered" => ErpEventType::ProcessAnswered,
        "ProcessCompleted" => ErpEventType::ProcessCompleted,
        "ProcessInitiated" => ErpEventType::ProcessInitiated,
        "MaloIdentified" => ErpEventType::MaloIdentified,
        // Confirmed load reduction triggers VPP billing.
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
    fn webhook_receivers_derive_the_engine_tenant_from_the_deployment_key() {
        for tenant in [
            "north",
            "north:tenant:south",
            "c4e90a84-c519-4b9c-9e73-8a5543043423",
        ] {
            let id = mako_engine::ids::TenantId::from_tenant(tenant);
            assert_eq!(
                mako_service::cloudevent::engine_source(tenant),
                mako_service::source("makod", &id.to_string())
            );
        }
    }

    #[test]
    fn process_schemas_match_the_emitted_data() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("events");
        let delivery = mako_service::cloudevent::event_schema::<super::ProcessDeliveredData>();
        let mut contracts = super::records::schemas();
        contracts.push(mako_service::cloudevent::event_schema::<
            crate::orchestrator::netzzugang::GridAccessSubmission,
        >());
        contracts.extend([
            delivery,
            mako_service::cloudevent::event_schema::<crate::transport::as4_sender::EdifactOutbound>(
            ),
        ]);
        mako_service::cloudevent::compare_event_schemas(&dir, &contracts).unwrap();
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
            serde_json::json!({"pid":44001, "malo_id":"51238696012"}),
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
        msg.payload = serde_json::json!({"pid":21029,"melo_id":"meter","sparte":"STROM","own_role":"MSB","partner_mp_id":"9900357000004","empfaengerrolle":"MSB","answer_context":"expected"});
        assert_eq!(
            super::erp_event(&msg).unwrap().unwrap().occurred_at,
            msg.created_at
        );
        msg.payload["answer_context"] = "owed".into();
        assert!(super::erp_event(&msg).unwrap().is_err());
        for (workflow, pid) in [
            ("gpke-supplier-change", 55_001),
            ("gpke-supplier-change", 55_077),
            ("geli-gas-supplier-change", 44_001),
        ] {
            let mut assignment = msg.clone();
            assignment.workflow_name = workflow.into();
            assignment.payload = serde_json::json!({"pid":pid});
            assert!(super::erp_event(&assignment).unwrap().is_err());
        }
        let mut reply = msg.clone();
        reply.workflow_name = "emob-anmeldung".into();
        reply.message_type = "ProcessCompleted".into();
        reply.payload = serde_json::json!({"pid":55238, "answer_context":"expected"});
        assert!(
            super::erp_event(&reply)
                .unwrap()
                .unwrap_err()
                .to_string()
                .contains("transport receipt time")
        );
        let received = time::macros::datetime!(2026-07-07 12:00 +02:00);
        msg.occurred_at = Some(received);
        let event = super::erp_event(&msg).unwrap().unwrap();
        assert_eq!(event.occurred_at, received);
        assert_eq!(
            super::cloud_event_json(event.clone()).unwrap()["time"],
            "2026-07-07T12:00:00+02:00"
        );
        let mut unsupported = event;
        unsupported.occurred_at = time::Date::MIN.midnight().assume_utc();
        assert!(super::cloud_event_json(unsupported).is_err());
    }

    #[test]
    fn the_erp_notification_preserves_the_actor_class() {
        use mako_engine::envelope::Eingriffsklasse;
        use mako_engine::ids::{
            ConversationId, CorrelationId, EventId, ProcessId, StreamId, TenantId,
        };

        let mut notice = mako_engine::outbox::OutboxMessage::new(
            StreamId::new("process/t/p"),
            ProcessId::new(),
            TenantId::new(),
            CorrelationId::new(),
            ConversationId::new(),
            EventId::new(),
            "ProcessInitiated",
            "9900357000004",
            serde_json::json!({"pid": 44001, "malo_id": "51238696012"}),
        );
        for actor in Eingriffsklasse::ALL {
            notice.akteur = actor;
            let event = super::erp_event(&notice).unwrap().unwrap();
            assert_eq!(
                super::cloud_event_json(event).unwrap()["makoakteur"],
                actor.as_str()
            );
        }
    }

    /// The outbox `message_type` is a bare string shared across crate
    /// boundaries: a workflow in `mako-gabi-gas` writes it and
    /// [`map_message_type_to_erp_event`] here reads it, with no type linking
    /// the two. A rename on either side compiles cleanly and silently turns the
    /// notification into an unrecognised type the worker skips.
    #[test]
    fn every_enqueued_message_type_maps_to_a_cloud_event() {
        use super::map_message_type_to_erp_event;

        use mako_events::{gabi, mako, vpp};
        for (notice, expected) in [
            ("AperakAccepted", mako::APERAK_ACCEPTED),
            ("AperakRejected", mako::APERAK_REJECTED),
            ("AntwortfristAbgelaufen", mako::ANTWORTFRIST_ABGELAUFEN),
            ("ContrlReceived", mako::CONTRL_RECEIVED),
            ("ProcessCompleted", mako::PROCESS_COMPLETED),
            ("ProcessInitiated", mako::PROCESS_INITIATED),
            ("ProcessAnswered", mako::PROCESS_ANSWERED),
            ("ProcessDelivered", mako::PROCESS_DELIVERED),
            ("MaloIdentified", mako::MALO_IDENTIFIED),
            ("DispatchConfirmed", vpp::DISPATCH_CONFIRMED),
            ("GabiFinalAllocationOverdue", gabi::ALOCAT_MISSING),
            ("GabiNominationCurtailed", gabi::NOMINATION_CURTAILED),
            ("GabiNominationRejected", gabi::NOMINATION_REJECTED),
            ("GabiNomresMissing", gabi::NOMRES_MISSING),
            (
                "LfaAntwortAufAbmeldeanfrage",
                mako::ABMELDEANFRAGE_BEANTWORTET,
            ),
            ("ProcessFailed", mako::PROCESS_FAILED),
            (
                mako_engine::dead_letter::DEAD_LETTER_RECORDED,
                mako::DEAD_LETTER_RECORDED,
            ),
        ] {
            let event = map_message_type_to_erp_event(notice).expect(notice);
            assert_eq!(super::cloud_event_type(&event), expected, "{notice}");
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
        let mut data = serde_json::json!({"pid": 31003, "invoice_ref": "RE1", "workflow": "wim-invoic", "outcome": "accepted"});
        data.as_object_mut()
            .unwrap()
            .extend(msg.payload.as_object().unwrap().clone());
        msg.payload = data;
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
            serde_json::json!({ "pid": 55_002, "malo_id":"51238696012", "process_date":"20261201", "new_supplier":"9900357000004", "accepted":true, "outcome":"accepted" }),
        );
        let event = super::erp_event(&msg)
            .expect("an ERP event")
            .expect("valid occurrence");
        let mut event = event;
        let trace = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";
        event.trace_context = Some(trace.into());
        for kind in [
            super::ErpEventType::MessageSent,
            super::ErpEventType::MessageReceived,
        ] {
            let mut message = event.clone();
            message.event_type = kind;
            message.payload = serde_json::json!({"reference":"doc","process":event.process_id});
            let envelope = super::cloud_event(message);
            assert_eq!(envelope.extensions["traceparent"], trace);
            assert_eq!(
                envelope.extensions["correlationid"],
                event.process_id.to_string()
            );
        }
        event.workflow_name = "gpke-lf-anmeldung".into();
        event.payload_schema = Some("urn:example:process".into());
        let occurred = event.occurred_at;
        let subject = event.process_id.to_string();
        let source = mako_service::source("makod", &event.tenant_id.to_string());
        let conversation = event.conversation_id.to_string();
        let key = event.idempotency_key.clone();
        let secret = "whsec_bWFya3RkLWluYm91bmQtc2VjcmV0";
        super::WebhookErpAdapter::new(
            format!("http://{addr}/inbound"),
            super::SigningKeys::new(secret, Some(("old-key", i64::MAX))).unwrap(),
        )
        .notify(event)
        .await
        .expect("delivered");

        let (headers, body) = rx.recv().await.expect("one delivery");
        assert_eq!(headers["traceparent"], trace);
        mako_service::webhook::verify_request(Some(b"old-key"), &headers, &body).unwrap();
        let id =
            mako_service::webhook::verify_request(Some(b"marktd-inbound-secret"), &headers, &body)
                .expect("marktd's verifier admits the signature");
        assert_eq!(id.as_str(), key.as_str());
        let inbound: marktd::events::InboundMakoEvent =
            serde_json::from_slice(&body).expect("marktd's ingest reads the body");
        assert_eq!(inbound.extensions.traceparent.as_deref(), Some(trace));
        assert_eq!(inbound.id, key);
        assert_eq!(
            inbound.extensions.correlationid.as_deref(),
            Some(conversation.as_str())
        );
        assert_eq!(inbound.partitionkey.as_deref(), Some(subject.as_str()));
        assert_eq!(inbound.datacategory.as_deref(), Some("standard"));
        assert_eq!(headers["X-Idempotency-Key"], key);
        assert_eq!(inbound.source, source);
        assert_eq!(inbound.extensions.makopid, Some(55_002));
        let forwarded = marktd::events::forward(inbound, "local-tenant");
        assert_ne!(forwarded.id, key);
        assert_eq!(
            forwarded.extensions.correlationid.as_deref(),
            Some(conversation.as_str())
        );
        assert_eq!(
            forwarded.extensions.causationid.as_deref(),
            Some(key.as_str())
        );
        assert_eq!(forwarded.source, "urn:mako:marktd:tenant:local-tenant");
        assert_eq!(forwarded.ce_type, mako_events::mako::PROCESS_COMPLETED);
        assert_eq!(forwarded.subject.as_deref(), Some(subject.as_str()));
        assert_eq!(forwarded.time, occurred);
        assert_eq!(forwarded.dataschema.as_deref(), Some("urn:example:process"));
        assert_eq!(
            forwarded.extensions.makoconvid.as_deref(),
            Some(conversation.as_str())
        );
        assert_eq!(forwarded.extensions.marktrole.as_deref(), Some("LF"));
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
    use serde_json::Value::Null;

    /// An accepted APERAK acknowledges *receipt*; the process continues.
    /// Counting it as a completion would make every GPKE process look finished
    /// the moment the counterparty confirmed the interchange parsed.
    #[test]
    fn an_accepted_aperak_is_not_a_completion() {
        assert!(terminal_outcome(&ErpEventType::AperakAccepted, &Null).is_none());
        assert!(terminal_outcome(&ErpEventType::ProcessInitiated, &Null).is_none());
        assert!(terminal_outcome(&ErpEventType::ContrlReceived, &Null).is_none());
    }

    #[test]
    fn an_accepted_gas_cancellation_finishes_the_original_process_as_cancelled() {
        use mako_engine::ids::{
            ConversationId, CorrelationId, EventId, ProcessId, StreamId, TenantId,
        };
        let mut message = mako_engine::outbox::OutboxMessage::new(
            StreamId::new("process/test/gas-cancellation"),
            ProcessId::new(),
            TenantId::new(),
            CorrelationId::new(),
            ConversationId::new(),
            EventId::new(),
            "ProcessCompleted",
            "",
            serde_json::json!({"pid":44023,"malo_id":"51238696012","process_date":"2026-12-01",
                "accepted":true,"outcome":"cancelled","antwortcode":"E15","codeliste":"G_0004"}),
        );
        for supplier in [None, Some("9900357000004")] {
            if let Some(mp_id) = supplier {
                message.payload["new_supplier"] = mp_id.into();
            }
            let event = super::erp_event(&message).unwrap().unwrap();
            assert_eq!(
                terminal_outcome(&event.event_type, &event.payload),
                Some(ProcessOutcome::Cancelled)
            );
            let envelope = super::cloud_event_json(event).unwrap();
            assert_eq!(envelope["data"], message.payload);
            assert_eq!(
                envelope["dataschema"],
                mako_service::cloudevent::schema_url(mako_events::mako::PROCESS_COMPLETED)
            );
        }
    }

    #[test]
    fn the_three_endings_map_to_their_outcomes() {
        assert_eq!(
            terminal_outcome(&ErpEventType::ProcessCompleted, &Null),
            Some(ProcessOutcome::Accepted)
        );
        assert_eq!(
            terminal_outcome(&ErpEventType::AperakRejected { erc_code: None }, &Null),
            Some(ProcessOutcome::Rejected)
        );
        assert_eq!(
            terminal_outcome(
                &ErpEventType::ProcessFailed {
                    reason: "unrecoverable dispatch error".into()
                },
                &Null
            ),
            Some(ProcessOutcome::Failed)
        );
    }

    #[tokio::test]
    async fn a_retried_erp_delivery_counts_the_business_refusal_once() {
        use mako_engine::{
            erp::{ErpAdapter, ErpAdapterError, ErpEvent},
            ids::{ConversationId, CorrelationId, EventId, ProcessId, StreamId, TenantId},
            metrics::EngineMetrics,
            outbox::{InMemoryOutboxStore, OutboxMessage, OutboxStore},
        };
        use std::{
            sync::atomic::{AtomicUsize, Ordering},
            time::Duration,
        };
        use tokio_util::sync::CancellationToken;

        struct RetryOnce(AtomicUsize, CancellationToken);
        impl ErpAdapter for RetryOnce {
            async fn notify(&self, _event: ErpEvent) -> Result<(), ErpAdapterError> {
                if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
                    return Err(ErpAdapterError::transport("temporarily unavailable"));
                }
                self.1.cancel();
                Ok(())
            }
        }

        let counts = || {
            let snapshot = EngineMetrics::global().snapshot();
            ["emob,accepted", "emob,rejected"].map(|key| {
                snapshot
                    .process_completed
                    .iter()
                    .find(|(k, _)| k.as_ref() == key)
                    .map_or(0, |(_, count)| *count)
            })
        };
        let [accepted, rejected] = counts();
        let store = InMemoryOutboxStore::new();
        let mut message = OutboxMessage::new(
            StreamId::new("test/metrics"),
            ProcessId::new(),
            TenantId::new(),
            CorrelationId::new(),
            ConversationId::new(),
            EventId::new(),
            "ProcessCompleted",
            "",
            serde_json::json!({"pid":31003,"invoice_ref":"RE1","workflow":"wim-invoic","outcome":"rejected"}),
        );
        message.workflow_name = "emob-metrics".into();
        store.enqueue(&[message]).await.unwrap();
        let shutdown = CancellationToken::new();
        let adapter = RetryOnce(AtomicUsize::new(0), shutdown.clone());
        let mut worker =
            super::OutboxErpWorker::new(store.clone(), adapter, 1, Duration::from_millis(1))
                .with_shutdown(shutdown);
        worker.initial_backoff_secs = 0;
        tokio::time::timeout(Duration::from_secs(5), worker.run())
            .await
            .unwrap();
        assert!(store.pending_now(1).await.unwrap().is_empty());
        assert_eq!(counts(), [accepted, rejected + 1]);
    }

    /// The ERP worker reads its own messages behind any backlog of market
    /// messages, and an `ERP_…` type it cannot map is dead-lettered: no other
    /// worker claims it, so it would stay pending for good.
    #[tokio::test]
    async fn the_erp_worker_reaches_its_messages_behind_a_market_backlog() {
        use mako_engine::{
            erp::{ErpAdapter, ErpAdapterError, ErpEvent},
            ids::{ConversationId, CorrelationId, EventId, ProcessId, StreamId, TenantId},
            outbox::{OutboxMessage, OutboxStore as _},
            store_slatedb::SlateDbStore,
        };
        use std::time::Duration;
        use tokio_util::sync::CancellationToken;

        struct StopOnDelivery(CancellationToken);
        impl ErpAdapter for StopOnDelivery {
            async fn notify(&self, _event: ErpEvent) -> Result<(), ErpAdapterError> {
                self.0.cancel();
                Ok(())
            }
        }

        let store = SlateDbStore::open_in_memory().await.unwrap();
        let tenant = TenantId::new();
        let message = |message_type: &str, payload| {
            OutboxMessage::new(
                StreamId::new("test/erp"),
                ProcessId::new(),
                tenant,
                CorrelationId::new(),
                ConversationId::new(),
                EventId::new(),
                message_type,
                "",
                payload,
            )
        };
        for _ in 0..5 {
            store
                .enqueue(&[message("UTILMD", serde_json::json!({}))])
                .await
                .unwrap();
        }
        store
            .enqueue(&[message("ERP_NoSuchEvent", serde_json::json!({}))])
            .await
            .unwrap();
        store
            .enqueue(&[message(
                "ProcessCompleted",
                serde_json::json!({"pid":31003,"invoice_ref":"RE1","workflow":"wim-invoic","outcome":"accepted"}),
            )])
            .await
            .unwrap();
        let shutdown = CancellationToken::new();
        // A batch of one: five foreign messages would fill it five times over.
        let worker = super::OutboxErpWorker::new(
            store.clone(),
            StopOnDelivery(shutdown.clone()),
            1,
            Duration::from_millis(1),
        )
        .with_dead_letter_sink(std::sync::Arc::new(store.as_dead_letter_sink(tenant)))
        .with_shutdown(shutdown);
        tokio::time::timeout(Duration::from_secs(5), worker.run())
            .await
            .expect("the delivery is reached");
        let left = store.pending_now(100).await.unwrap();
        assert_eq!(
            left.iter()
                .filter(|m| m.message_type.as_ref() == "UTILMD")
                .count(),
            5,
            "market messages are the transport worker's"
        );
        assert!(!left.iter().any(|m| m.message_type.starts_with("ERP_")));
        assert_eq!(store.list_dead_letters(10).await.unwrap().len(), 1);
    }

    /// A lapse on a process that keeps running is no completion: the
    /// process stays open for a late answer and is counted when it ends.
    #[test]
    fn a_lapse_that_continues_counts_no_completion() {
        assert_eq!(
            terminal_outcome(&ErpEventType::ProcessAnswered, &Null),
            None
        );
        assert_eq!(
            terminal_outcome(&ErpEventType::AntwortfristAbgelaufen, &Null),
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
