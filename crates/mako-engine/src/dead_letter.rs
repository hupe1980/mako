//! Dead-letter sink for unroutable or unprocessable inbound messages.
//!
//! BDEW AS4 requires that every received message is either processed or
//! explicitly refused (CONTRL negative acknowledgement). Messages that
//! cannot be routed to a workflow — because the PID is unknown, the
//! conversation is not in-flight, or the format version has no adapter —
//! must not be silently dropped.
//!
//! # Design
//!
//! [`DeadLetterSink`] receives a structured [`DeadLetterReason`] for every
//! rejected message, and its [`reject`](DeadLetterSink::reject) is awaited:
//! it returns once the record is as durable as the sink makes it, or an error
//! when it could not be written. A caller that settles something on the
//! strength of the record — an AS4 dedup claim, an outbox entry it is about to
//! delete — settles only on `Ok`, because a record still in flight when that
//! settlement lands is lost with nothing left to retry it.
//!
//! # Implementations
//!
//! | Type | Behaviour |
//! |------|-----------|
//! | [`LogDeadLetterSink`] | Emits structured `tracing::warn!`; suitable for all deployments |
//! | [`NoopDeadLetterSink`] | Silently discards; **only for testing** |
//!
//! # Wiring
//!
//! Pass an implementation to [`EngineBuilder::with_dead_letter_sink`].
//! The default is [`LogDeadLetterSink`] so unroutable messages are always
//! visible in the log output without any configuration.
//!
//! ```rust
//! use mako_engine::dead_letter::{AuditContext, DeadLetterReason, DeadLetterSink, LogDeadLetterSink};
//! use mako_engine::ids::Pid;
//!
//! # async fn example() -> Result<(), mako_engine::error::EngineError> {
//! let sink = LogDeadLetterSink;
//! sink.reject(&DeadLetterReason::UnknownPid { pid: Pid::new(99999), context: AuditContext::now() })
//!     .await?;
//! # Ok(())
//! # }
//! ```
//!
//! [`EngineBuilder::with_dead_letter_sink`]: crate::builder::EngineBuilder::with_dead_letter_sink

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use crate::error::EngineError;

/// The future [`DeadLetterSink::reject`] returns.
///
/// Boxed so the trait stays object-safe: the engine and `makod` hold the sink
/// as `Arc<dyn DeadLetterSink>`.
pub type RejectFuture<'a> = Pin<Box<dyn Future<Output = Result<(), EngineError>> + Send + 'a>>;

// ── AuditContext ──────────────────────────────────────────────────────────────

/// Structured audit context attached to every dead-letter event.
///
/// All fields are `Option` because they are only partially known at rejection
/// time (e.g. `pid` is not available for a parse failure before the PID is
/// decoded). Callers fill in as many fields as they have.
///
/// These fields map to § 147 AO / GoBD audit-log requirements for AS4 message
/// rejection events:
///
/// | Field | § 147 AO / GoBD requirement |
/// |---|---|
/// | `message_type` | Nachrichtentyp (UTILMD, MSCONS, APERAK, …) |
/// | `release_code` | Releasekennung (S2.1, G1.1, 2.4c, …) |
/// | `pid` | Prüfidentifikator |
/// | `sender_eic` | GLN des Absenders |
/// | `receiver_eic` | GLN des Empfängers |
/// | `message_ref` | UNH-Referenz |
/// | `process_id` | Geschäftsvorfallkennung |
/// | `tenant_id` | Mandant |
/// | `correlation_id` | AS4 `ConversationId` or similar |
/// | `timestamp` | Zeitstempel des Eingangs (German local time) |
#[derive(Debug, Clone)]
pub struct AuditContext {
    /// EDIFACT message type (e.g. `"UTILMD"`, `"MSCONS"`, `"APERAK"`).
    pub message_type: Option<String>,
    /// BDEW release code (e.g. `"S2.1"`, `"G1.1"`, `"2.4c"`).
    pub release_code: Option<String>,
    /// BDEW Prüfidentifikator numeric code.
    pub pid: Option<crate::ids::Pid>,
    /// GLN of the AS4 sender.
    pub sender_eic: Option<String>,
    /// GLN of the AS4 receiver.
    pub receiver_eic: Option<String>,
    /// UNH message reference (interchange + message ref).
    pub message_ref: Option<String>,
    /// Internal process / workflow stream ID.
    pub process_id: Option<String>,
    /// Tenant identifier (Mandant).
    pub tenant_id: Option<String>,
    /// AS4 ConversationId or engine correlation key.
    pub correlation_id: Option<String>,
    /// Timestamp of message receipt, in German local time (CET/CEST).
    pub timestamp: time::OffsetDateTime,
}

impl AuditContext {
    /// Create an `AuditContext` with only a timestamp, all other fields `None`.
    ///
    /// The timestamp is set to the current wall-clock time in **German local time**
    /// (CET = UTC+1 in winter, CEST = UTC+2 in summer), satisfying the § 147 AO / GoBD
    /// requirement for German-timezone audit records.
    ///
    /// Use builder-style setters to fill in known fields:
    /// ```rust
    /// use mako_engine::dead_letter::AuditContext;
    /// use mako_engine::ids::Pid;
    ///
    /// let ctx = AuditContext::now()
    ///     .with_message_type("UTILMD")
    ///     .with_pid(Pid::new(55001))
    ///     .with_sender_eic("4012345000023");
    /// ```
    #[must_use]
    pub fn now() -> Self {
        Self {
            message_type: None,
            release_code: None,
            pid: None,
            sender_eic: None,
            receiver_eic: None,
            message_ref: None,
            process_id: None,
            tenant_id: None,
            correlation_id: None,
            // Use Berlin local time so audit records align with the German
            // regulatory clock — an off-by-one-hour error at DST transitions
            // is a reportable BNetzA regulatory violation.
            timestamp: mako_fristen::berlin_now(),
        }
    }

    /// Populate an `AuditContext` from an interchange header and known optional fields.
    ///
    /// Fills in `sender_eic`, `receiver_eic`, and `message_ref` (interchange control
    /// reference) from the parsed UNB header.  All remaining fields (pid, process_id,
    /// tenant_id, correlation_id) are `None` and should be set via builder setters
    /// when available.
    ///
    /// Satisfies the § 147 AO / GoBD requirement that every dead-letter record carries at
    /// minimum the sender GLN, receiver GLN, and interchange reference.
    #[must_use]
    pub fn from_interchange(sender_id: &str, receiver_id: &str, control_ref: &str) -> Self {
        Self::now()
            .with_sender_eic(sender_id)
            .with_receiver_eic(receiver_id)
            .with_message_ref(control_ref)
    }

    /// Set the message type.
    #[must_use]
    pub fn with_message_type(mut self, mt: impl Into<String>) -> Self {
        self.message_type = Some(mt.into());
        self
    }

    /// Set the BDEW release code.
    #[must_use]
    pub fn with_release_code(mut self, rc: impl Into<String>) -> Self {
        self.release_code = Some(rc.into());
        self
    }

    /// Set the Prüfidentifikator.
    #[must_use]
    pub fn with_pid(mut self, pid: crate::ids::Pid) -> Self {
        self.pid = Some(pid);
        self
    }

    /// Set the sender GLN.
    #[must_use]
    pub fn with_sender_eic(mut self, eic: impl Into<String>) -> Self {
        self.sender_eic = Some(eic.into());
        self
    }

    /// Set the receiver GLN.
    #[must_use]
    pub fn with_receiver_eic(mut self, eic: impl Into<String>) -> Self {
        self.receiver_eic = Some(eic.into());
        self
    }

    /// Set the UNH message reference.
    #[must_use]
    pub fn with_message_ref(mut self, r: impl Into<String>) -> Self {
        self.message_ref = Some(r.into());
        self
    }

    /// Set the internal process / stream ID.
    #[must_use]
    pub fn with_process_id(mut self, id: impl Into<String>) -> Self {
        self.process_id = Some(id.into());
        self
    }

    /// Set the tenant identifier.
    #[must_use]
    pub fn with_tenant_id(mut self, id: impl Into<String>) -> Self {
        self.tenant_id = Some(id.into());
        self
    }

    /// Set the AS4 correlation / conversation ID.
    #[must_use]
    pub fn with_correlation_id(mut self, id: impl Into<String>) -> Self {
        self.correlation_id = Some(id.into());
        self
    }
}

impl Default for AuditContext {
    fn default() -> Self {
        Self::now()
    }
}

// ── DeadLetterReason ──────────────────────────────────────────────────────────

/// Structured reason why an inbound message was rejected.
///
/// The variant gives the dispatch path enough information to emit an
/// actionable CONTRL or log entry. Each variant carries an [`AuditContext`]
/// with the § 147 AO / GoBD fields required for regulatory audit logging.
///
/// Adding new variants is a non-breaking change thanks to `#[non_exhaustive]`.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum DeadLetterReason {
    /// No workflow is registered for this PID in the [`PidRouter`].
    ///
    /// The PID is either from a future BDEW release not yet deployed or a
    /// malformed message. Respond with a CONTRL negative acknowledgement.
    ///
    /// [`PidRouter`]: crate::pid_router::PidRouter
    UnknownPid {
        /// The numeric Prüfidentifikator that had no registered workflow.
        pid: crate::ids::Pid,
        /// § 147 AO / GoBD structured audit context.
        context: AuditContext,
    },

    /// No in-flight process matched the inbound `conversation_id`.
    ///
    /// This typically means the process completed, was never started, or
    /// the [`ProcessRegistry`] was lost on restart (see.
    ///
    /// [`ProcessRegistry`]: crate::registry::ProcessRegistry
    UnknownConversation {
        /// The `conversation_id` from the inbound EDIFACT interchange.
        conversation_id: String,
        /// § 147 AO / GoBD structured audit context.
        context: AuditContext,
    },

    /// The message's format version has no registered [`MessageAdapter`].
    ///
    /// Either the adapter registry is incomplete (see or the sender
    /// is using a deprecated / future format version.
    ///
    /// [`MessageAdapter`]: crate::message_adapter::MessageAdapter
    VersionMismatch {
        /// The format version string the adapter registry expected.
        expected: String,
        /// The format version string carried in the inbound message.
        received: String,
        /// § 147 AO / GoBD structured audit context.
        context: AuditContext,
    },

    /// A message with this inbox key was already accepted (AS4 duplicate).
    ///
    /// The AS4 sender retries for up to 72 hours. The [`InboxStore`]
    /// detected the duplicate and the message must not be processed again.
    ///
    /// [`InboxStore`]: crate::inbox::InboxStore
    DuplicateMessage {
        /// The inbox deduplication key (typically the AS4 `MessageId`).
        inbox_key: String,
        /// § 147 AO / GoBD structured audit context.
        context: AuditContext,
    },

    /// A workflow or adapter returned a processing error.
    ///
    /// The message was routed correctly but could not be processed. Use
    /// this variant when the failure is definitive (not retriable).
    ProcessingError {
        /// Short, human-readable description of the failure.
        message: String,
        /// § 147 AO / GoBD structured audit context.
        context: AuditContext,
    },

    /// An interchange flagged with UNB DE0035 = 1 (test indicator) was received
    /// on a production endpoint.
    ///
    /// Per Allgemeine Festlegungen V6.1d Kap. 3, test interchanges **must not** be
    /// processed as production. The interchange is rejected at the ingest boundary
    /// without being forwarded to any workflow.
    TestMessage {
        /// § 147 AO / GoBD structured audit context (contains sender, receiver, control_ref).
        context: AuditContext,
    },

    /// A business message arrived without the `NAD` party the answer is
    /// addressed with, or the one the Sparte is resolved from.
    ///
    /// BDEW Allgemeine Festlegungen V6.1d Kap. 2.13 identifies the *fachliche*
    /// sender and receiver on message level in `NAD+MS` / `NAD+MR` DE 3035 and
    /// states the approach applies "für alle EDI@Energy EDIFACT Nachrichten und
    /// -dateien einheitlich". Both are load-bearing here: the sender is who the
    /// answer and the APERAK go back to, and the receiver is which of the
    /// operator's own MP-IDs — and therefore which Sparte and which Marktrolle —
    /// the message is addressed to.
    ///
    /// Substituting an empty MP-ID produces a process whose answer is addressed
    /// to nobody and whose Sparte silently defaults, so the message is refused
    /// at the boundary instead. CONTRL carries no `NAD` at all — it is a
    /// UN/EDIFACT syntax acknowledgement rather than an EDI@Energy business
    /// message — and is exempt.
    MissingInterchangeParty {
        /// `"MS"` or `"MR"` — which of the two was absent or empty.
        qualifier: &'static str,
        /// § 147 AO / GoBD structured audit context.
        context: AuditContext,
    },

    /// The PID resolved to a workflow, but the ingest dispatcher has no arm
    /// for it — so `makod` claimed to route the message and then dropped it.
    ///
    /// Always a coverage bug on this side, never a defect in the sender's
    /// message: [`PidRouter`] answered, the transport acknowledged, and the
    /// business payload went nowhere. It is recorded rather than logged because
    /// an acknowledged inbound message that produced no process is exactly what
    /// § 147 AO / GoBD require a trace of.
    ///
    /// [`PidRouter`]: crate::pid_router::PidRouter
    NotDispatchable {
        /// The workflow name [`PidRouter`] resolved the PID to.
        ///
        /// [`PidRouter`]: crate::pid_router::PidRouter
        workflow_name: String,
        /// Machine-readable skip reason from the dispatcher.
        reason: String,
        /// § 147 AO / GoBD structured audit context.
        context: AuditContext,
    },

    /// The outbox delivery worker gave up after exhausting all retry attempts.
    ///
    /// The message was re-queued `max_attempts` times and never successfully
    /// delivered to the AS4 endpoint (or ERP webhook). The message is removed
    /// from the outbox and recorded here for regulatory audit.
    OutboxExhausted {
        /// The outbox message ID of the undeliverable message.
        message_id: crate::ids::OutboxMessageId,
        /// The message type (e.g. `"APERAK"`, `"CONTRL"`).
        message_type: String,
        /// The intended recipient GLN.
        recipient: String,
        /// The last error returned by the AS4 sender.
        last_error: String,
        /// How many delivery attempts were made.
        attempts: u32,
    },
}

impl DeadLetterReason {
    /// Short label identifying the rejection category.
    ///
    /// Suitable for structured log fields and metric labels.
    #[must_use]
    pub fn label(&self) -> &'static str {
        match self {
            Self::UnknownPid { .. } => "unknown_pid",
            Self::UnknownConversation { .. } => "unknown_conversation",
            Self::VersionMismatch { .. } => "version_mismatch",
            Self::DuplicateMessage { .. } => "duplicate_message",
            Self::ProcessingError { .. } => "processing_error",
            Self::TestMessage { .. } => "test_message",
            Self::MissingInterchangeParty { .. } => "missing_interchange_party",
            Self::NotDispatchable { .. } => "not_dispatchable",
            Self::OutboxExhausted { .. } => "outbox_exhausted",
        }
    }

    /// What an operator does about a dead letter of this reason — the cause
    /// table a Klärfall reads ([`action_for_label`]).
    ///
    /// # Panics
    ///
    /// Never: every label [`Self::label`] spells has a row, which
    /// `every_dead_letter_reason_has_an_action` pins.
    #[must_use]
    pub fn recommended_action(&self) -> crate::erc::ErcAction {
        action_for_label(self.label()).expect("every label has a row")
    }

    /// Return the [`AuditContext`] embedded in this reason, if present.
    ///
    /// `OutboxExhausted` does not carry an `AuditContext` because it refers
    /// to an outbound message (not an inbound AS4 message).
    #[must_use]
    pub fn audit_context(&self) -> Option<&AuditContext> {
        match self {
            Self::UnknownPid { context, .. }
            | Self::UnknownConversation { context, .. }
            | Self::VersionMismatch { context, .. }
            | Self::DuplicateMessage { context, .. }
            | Self::ProcessingError { context, .. }
            | Self::TestMessage { context, .. }
            | Self::MissingInterchangeParty { context, .. }
            | Self::NotDispatchable { context, .. } => Some(context),
            Self::OutboxExhausted { .. } => None,
        }
    }
}

impl std::fmt::Display for DeadLetterReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownPid { pid, .. } => write!(f, "unknown PID {pid}"),
            Self::UnknownConversation {
                conversation_id, ..
            } => {
                write!(f, "unknown conversation {conversation_id}")
            }
            Self::VersionMismatch {
                expected, received, ..
            } => write!(
                f,
                "version mismatch: expected {expected}, received {received}"
            ),
            Self::DuplicateMessage { inbox_key, .. } => write!(f, "duplicate message {inbox_key}"),
            Self::ProcessingError { message, .. } => write!(f, "processing error: {message}"),
            Self::TestMessage { context } => write!(
                f,
                "test interchange rejected (DE0035=1): sender={}, receiver={}, ref={}",
                context.sender_eic.as_deref().unwrap_or(""),
                context.receiver_eic.as_deref().unwrap_or(""),
                context.message_ref.as_deref().unwrap_or(""),
            ),
            Self::MissingInterchangeParty { qualifier, .. } => write!(
                f,
                "message carries no NAD+{qualifier} party (Allgemeine Festlegungen Kap. 2.13)"
            ),
            Self::NotDispatchable {
                workflow_name,
                context,
                reason,
            } => {
                if let Some(pid) = context.pid {
                    write!(f, "PID {pid} ")?;
                }
                write!(
                    f,
                    "routed to workflow {workflow_name} but could not be dispatched ({reason})"
                )
            }
            Self::OutboxExhausted {
                message_id,
                message_type,
                recipient,
                attempts,
                ..
            } => write!(
                f,
                "outbox exhausted after {attempts} attempts: {message_type} → {recipient} (id={message_id})"
            ),
        }
    }
}

// ── Dead-letter notice ───────────────────────────────────────────────────────

/// The outbox `message_type` announcing a dead letter; the ERP worker
/// delivers it as `de.mako.engine.dead-letter.recorded`.
pub const DEAD_LETTER_RECORDED: &str = "DeadLetterRecorded";

/// The [`DEAD_LETTER_RECORDED`] notice for the dead letter `dead_letter_id`,
/// recorded at `rejected_at` for `reason` — to be written in the same
/// transaction as the record, so a record never exists without its notice.
///
/// `None` for an [`DeadLetterReason::OutboxExhausted`] whose undelivered
/// message is itself a notice: announcing that would enqueue a further notice
/// for the same consumer that just refused one, without end. The record is
/// still written.
///
/// The notice stands under a process id of its own, derived from
/// `dead_letter_id`, so the CloudEvent subject names the record.
#[must_use]
pub fn dead_letter_notice(
    tenant_id: crate::ids::TenantId,
    dead_letter_id: uuid::Uuid,
    rejected_at: &str,
    reason: &DeadLetterReason,
) -> Option<crate::outbox::OutboxMessage> {
    use crate::ids::{ConversationId, CorrelationId, EventId, ProcessId, StreamId};
    let mut payload = serde_json::json!({
        "dead_letter_id": dead_letter_id.to_string(),
        "reason": reason.label(),
        "detail": reason.to_string(),
        "rejected_at": rejected_at,
    });
    let mut recipient = String::new();
    if let DeadLetterReason::OutboxExhausted {
        message_id,
        message_type,
        recipient: an,
        ..
    } = reason
    {
        if &**message_type == DEAD_LETTER_RECORDED {
            return None;
        }
        payload["message_type"] = serde_json::json!(message_type);
        payload["undelivered_message_id"] = serde_json::json!(message_id.to_string());
        payload["receiver"] = serde_json::json!(an);
        recipient.clone_from(an);
    }
    if let Some(ctx) = reason.audit_context() {
        let fields = [
            ("pid", ctx.pid.map(|p| serde_json::json!(p.as_u32()))),
            (
                "message_ref",
                ctx.message_ref.as_ref().map(|v| serde_json::json!(v)),
            ),
            (
                "message_type",
                ctx.message_type.as_ref().map(|v| serde_json::json!(v)),
            ),
            (
                "sender",
                ctx.sender_eic.as_ref().map(|v| serde_json::json!(v)),
            ),
            (
                "receiver",
                ctx.receiver_eic.as_ref().map(|v| serde_json::json!(v)),
            ),
        ];
        for (key, value) in fields {
            if let Some(value) = value {
                payload[key] = value;
            }
        }
    }
    if let DeadLetterReason::NotDispatchable { workflow_name, .. } = reason {
        payload["workflow_name"] = serde_json::json!(workflow_name);
    }
    let process_id = ProcessId::from_uuid(dead_letter_id);
    Some(crate::outbox::OutboxMessage::new(
        StreamId::for_process(tenant_id, &process_id),
        process_id,
        tenant_id,
        CorrelationId::from_uuid(dead_letter_id),
        ConversationId::from_uuid(dead_letter_id),
        EventId::from_uuid(dead_letter_id),
        DEAD_LETTER_RECORDED,
        recipient,
        payload,
    ))
}

// ── DeadLetterSink trait ──────────────────────────────────────────────────────

/// Receives messages that cannot be routed or processed.
///
/// Implement this trait to:
/// - Persist rejections to a durable dead-letter queue for manual review
/// - Trigger alerts when duplicate-message counts exceed a threshold
///
/// # Contract
///
/// [`reject`](Self::reject) resolves once the record is written, or with an
/// error when it is not. A dead letter is the § 147 AO / GoBD business record
/// of a refused message, and the callers that matter settle something on it:
/// the AS4 door accepts the dedup claim, after which a retransmission is
/// answered as a duplicate, and the outbox worker deletes the exhausted entry.
/// Both act only on `Ok` — on an error the AS4 claim is abandoned so the
/// counterparty retransmits, and the outbox entry is kept.
///
/// # Default
///
/// The default dead-letter sink is [`LogDeadLetterSink`], which emits
/// `tracing::warn!` events. Override with
/// [`EngineBuilder::with_dead_letter_sink`] for persistent DLQ storage.
///
/// [`EngineBuilder::with_dead_letter_sink`]: crate::builder::EngineBuilder::with_dead_letter_sink
pub trait DeadLetterSink: Send + Sync + 'static {
    /// Record a rejected message, returning once the record is written.
    ///
    /// # Errors
    ///
    /// Returns [`EngineError::DeadLetter`] when the record could not be
    /// written. The caller must then not settle anything on it.
    fn reject<'a>(&'a self, reason: &'a DeadLetterReason) -> RejectFuture<'a>;

    /// Persist the refusal, its answers and their deadlines once per receipt.
    ///
    /// The default records the dead letter alone when there is nothing to
    /// answer, and refuses otherwise: a sink without an outbox cannot carry
    /// the answer, and writing the record without it would lose the answer
    /// silently.
    ///
    /// # Errors
    ///
    /// As [`reject`](Self::reject); and [`EngineError::DeadLetter`] when the
    /// sink cannot carry `answers`.
    fn reject_answered<'a>(
        &'a self,
        reason: &'a DeadLetterReason,
        answers: &'a [crate::outbox::OutboxMessage],
        deadlines: &'a [crate::deadline::Deadline],
        receipt: Option<&'a crate::event_store::CorrelationEntry>,
    ) -> RejectFuture<'a> {
        if answers.is_empty() && deadlines.is_empty() && receipt.is_none() {
            return self.reject(reason);
        }
        Box::pin(std::future::ready(Err(EngineError::dead_letter(
            "this dead-letter sink cannot enqueue the answer to a refused message",
        ))))
    }
}

// ── LogDeadLetterSink ─────────────────────────────────────────────────────────

/// A [`DeadLetterSink`] that emits a structured `tracing::warn!` event for
/// every rejected message.
///
/// Suitable for all deployment tiers. In production, combine with a
/// `tracing` subscriber that forwards `warn`-level events to your alert
/// pipeline (Loki, CloudWatch, etc.).
///
/// This is the **default** dead-letter sink in [`EngineBuilder`].
///
/// [`EngineBuilder`]: crate::builder::EngineBuilder
#[derive(Debug, Clone, Default)]
pub struct LogDeadLetterSink;

impl DeadLetterSink for LogDeadLetterSink {
    fn reject<'a>(&'a self, reason: &'a DeadLetterReason) -> RejectFuture<'a> {
        Self::log(reason);
        Box::pin(std::future::ready(Ok(())))
    }
}

impl LogDeadLetterSink {
    /// The log line is the record this sink keeps.
    fn log(reason: &DeadLetterReason) {
        // Increment Prometheus counter for every rejection, regardless of
        // which sink is wired — mirrors SlateDbDeadLetterSink behaviour so
        // alerting works in non-SlateDB and smoke environments too.
        crate::metrics::EngineMetrics::global().dead_letter_recorded(reason.label());
        // Emit all § 147 AO / GoBD structured audit fields when available.
        if let Some(ctx) = reason.audit_context() {
            tracing::warn!(
                reason = reason.label(),
                message_type = ctx.message_type.as_deref().unwrap_or(""),
                release_code = ctx.release_code.as_deref().unwrap_or(""),
                pid = ctx.pid.map_or(0, crate::ids::Pid::as_u32),
                sender_eic = ctx.sender_eic.as_deref().unwrap_or(""),
                receiver_eic = ctx.receiver_eic.as_deref().unwrap_or(""),
                message_ref = ctx.message_ref.as_deref().unwrap_or(""),
                process_id = ctx.process_id.as_deref().unwrap_or(""),
                tenant_id = ctx.tenant_id.as_deref().unwrap_or(""),
                correlation_id = ctx.correlation_id.as_deref().unwrap_or(""),
                %ctx.timestamp,
                "dead letter: {reason}",
            );
        } else {
            // OutboxExhausted has no inbound audit context; log its own fields.
            match reason {
                DeadLetterReason::OutboxExhausted {
                    message_id,
                    message_type,
                    recipient,
                    last_error,
                    attempts,
                } => {
                    tracing::error!(
                        %message_id,
                        message_type,
                        recipient,
                        last_error,
                        attempts,
                        reason = reason.label(),
                        "dead letter: outbox exhausted — message removed after max delivery \
                         attempts; manual intervention required to deliver this message",
                    );
                }
                _ => {
                    tracing::warn!(reason = reason.label(), "dead letter: {reason}");
                }
            }
        }
    }
}

// ── NoopDeadLetterSink ────────────────────────────────────────────────────────

/// A [`DeadLetterSink`] that silently discards all rejected messages.
///
/// **Use only in unit tests** where dead-letter events are not the subject
/// under test. Using this in production means unroutable messages are lost
/// without any diagnostic output, violating BDEW AS4 requirements.
#[derive(Debug, Clone, Default)]
#[must_use = "NoopDeadLetterSink discards all rejections; use LogDeadLetterSink in production"]
#[cfg_attr(
    not(any(test, feature = "testing")),
    deprecated = "NoopDeadLetterSink must not be used in production builds; use LogDeadLetterSink instead"
)]
pub struct NoopDeadLetterSink;

#[cfg(any(test, feature = "testing"))]
impl DeadLetterSink for NoopDeadLetterSink {
    fn reject<'a>(&'a self, _reason: &'a DeadLetterReason) -> RejectFuture<'a> {
        Box::pin(std::future::ready(Ok(())))
    }
}

// ── ArcDeadLetterSink ─────────────────────────────────────────────────────────

/// Blanket implementation so `Arc<T>` is a `DeadLetterSink` whenever `T` is.
///
/// This allows passing `Arc<LogDeadLetterSink>` or `Arc<dyn DeadLetterSink>`
/// wherever a `DeadLetterSink` is expected without an extra wrapper.
impl<T: DeadLetterSink> DeadLetterSink for Arc<T> {
    fn reject<'a>(&'a self, reason: &'a DeadLetterReason) -> RejectFuture<'a> {
        self.as_ref().reject(reason)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dead_letter_reason_labels() {
        assert_eq!(
            DeadLetterReason::UnknownPid {
                pid: crate::ids::Pid::new(55001),
                context: AuditContext::now()
            }
            .label(),
            "unknown_pid"
        );
        assert_eq!(
            DeadLetterReason::UnknownConversation {
                conversation_id: "abc".into(),
                context: AuditContext::now(),
            }
            .label(),
            "unknown_conversation"
        );
        assert_eq!(
            DeadLetterReason::VersionMismatch {
                expected: "FV2025-10-01".into(),
                received: "FV2026-10-01".into(),
                context: AuditContext::now(),
            }
            .label(),
            "version_mismatch"
        );
        assert_eq!(
            DeadLetterReason::DuplicateMessage {
                inbox_key: "msg-1".into(),
                context: AuditContext::now(),
            }
            .label(),
            "duplicate_message"
        );
        assert_eq!(
            DeadLetterReason::ProcessingError {
                message: "invalid state".into(),
                context: AuditContext::now(),
            }
            .label(),
            "processing_error"
        );
    }

    #[tokio::test]
    async fn log_sink_does_not_panic() {
        let sink = LogDeadLetterSink;
        sink.reject(&DeadLetterReason::UnknownPid {
            pid: crate::ids::Pid::new(99999),
            context: AuditContext::now(),
        })
        .await
        .unwrap();
        sink.reject(&DeadLetterReason::UnknownConversation {
            conversation_id: "conv-123".into(),
            context: AuditContext::now(),
        })
        .await
        .unwrap();
        sink.reject(&DeadLetterReason::VersionMismatch {
            expected: "FV2025-10-01".into(),
            received: "FV2026-10-01".into(),
            context: AuditContext::now(),
        })
        .await
        .unwrap();
        sink.reject(&DeadLetterReason::DuplicateMessage {
            inbox_key: "msg-42".into(),
            context: AuditContext::now(),
        })
        .await
        .unwrap();
        sink.reject(&DeadLetterReason::ProcessingError {
            message: "workflow rejected command".into(),
            context: AuditContext::now(),
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn noop_sink_does_not_panic() {
        let sink = NoopDeadLetterSink;
        sink.reject(&DeadLetterReason::UnknownPid {
            pid: crate::ids::Pid::new(55001),
            context: AuditContext::now(),
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn arc_blanket_impl_works() {
        let sink: Arc<LogDeadLetterSink> = Arc::new(LogDeadLetterSink);
        sink.reject(&DeadLetterReason::UnknownPid {
            pid: crate::ids::Pid::new(1),
            context: AuditContext::now(),
        })
        .await
        .unwrap();
    }

    #[test]
    fn dead_letter_reason_display() {
        assert_eq!(
            DeadLetterReason::UnknownPid {
                pid: crate::ids::Pid::new(55001),
                context: AuditContext::now()
            }
            .to_string(),
            "unknown PID 55001"
        );
        assert!(
            DeadLetterReason::VersionMismatch {
                expected: "FV2025-10-01".into(),
                received: "FV2026-10-01".into(),
                context: AuditContext::now(),
            }
            .to_string()
            .contains("version mismatch")
        );
    }

    #[test]
    fn audit_context_builder() {
        let ctx = AuditContext::now()
            .with_message_type("UTILMD")
            .with_pid(crate::ids::Pid::new(55001))
            .with_sender_eic("4012345000023")
            .with_receiver_eic("9900357000004")
            .with_message_ref("00001")
            .with_tenant_id("tenant-a")
            .with_correlation_id("conv-xyz");

        assert_eq!(ctx.message_type.as_deref(), Some("UTILMD"));
        assert_eq!(ctx.pid, Some(crate::ids::Pid::new(55001)));
        assert_eq!(ctx.sender_eic.as_deref(), Some("4012345000023"));
        assert_eq!(ctx.correlation_id.as_deref(), Some("conv-xyz"));
    }

    #[test]
    fn audit_context_returned_for_inbound_reasons() {
        let r = DeadLetterReason::UnknownPid {
            pid: crate::ids::Pid::new(99),
            context: AuditContext::now().with_pid(crate::ids::Pid::new(99)),
        };
        assert!(r.audit_context().is_some());
    }
}

/// The action a dead letter of `label` ([`DeadLetterReason::label`]) calls
/// for; `None` for a label no reason spells.
///
/// Every row escalates: a dead letter is a message mako could not place, and
/// no row of this table can say which correction would place it. The reason
/// names what to check.
#[must_use]
pub fn action_for_label(label: &str) -> Option<crate::erc::ErcAction> {
    use crate::erc::ErcAction::EscalateToOperator;
    let reason = match label {
        "unknown_pid" => {
            "no workflow of this deployment receives the PID — check the Marktrollen and the routing"
        }
        "unknown_conversation" => {
            "no running process matches the message's reference — check whether the request was sent"
        }
        "version_mismatch" => "the message's format version is not one this deployment parses",
        "duplicate_message" => "the message arrived before — confirm the first one was processed",
        "processing_error" => "the workflow refused the message — read the detail",
        "test_message" => "a test message (UNB DE0035 = 1) reached a production deployment",
        "missing_interchange_party" => "the interchange names no sender or receiver",
        "not_dispatchable" => "the message could not be handed to a workflow — read the detail",
        "outbox_exhausted" => {
            "delivery to the counterparty failed every attempt — check its AS4 endpoint"
        }
        _ => return None,
    };
    Some(EscalateToOperator { reason })
}

#[cfg(test)]
mod action_table_tests {
    /// Every label [`super::DeadLetterReason::label`] spells has a row; the
    /// list is the `label` match, which a new variant extends at compile time.
    #[test]
    fn every_dead_letter_reason_has_an_action() {
        for label in [
            "unknown_pid",
            "unknown_conversation",
            "version_mismatch",
            "duplicate_message",
            "processing_error",
            "test_message",
            "missing_interchange_party",
            "not_dispatchable",
            "outbox_exhausted",
        ] {
            assert!(super::action_for_label(label).is_some(), "{label}");
        }
        assert!(super::action_for_label("no_such_reason").is_none());
    }
}
