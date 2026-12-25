//! The NB receives addressed 17115/17117 orders and their 39000 cancellations.
//! Field-service commands record the physical outcome on the original process.
//! The MSB receives 17116 in [`crate::sperrung_msb`]. See GPKE Teil 2 ch. 3.5, pp. 103–113.

use mako_engine::envelope::{Richtung, Verlauf};
use mako_engine::types::Pruefidentifikator;
use mako_engine::{
    error::WorkflowError,
    ids::DeadlineId,
    outbox::PendingOutbox,
    types::{MaLo, MarktpartnerCode, MessageRef},
    workflow::{CommandPayload, EventPayload, Workflow, WorkflowOutput},
};

// ── PID set ───────────────────────────────────────────────────────────────────

/// Stable workflow name for the NB-role GPKE Sperrung workflow.
pub const WORKFLOW_NAME: &str = "gpke-sperrung";

/// GPKE Sperrung/Entsperrung ORDERS Prüfidentifikatoren received by NB from LF.
///
/// | PID   | Direction  | Description                              |
/// |-------|------------|------------------------------------------|
/// | 17115 | LF → NB    | Sperrauftrag                             |
/// | 17117 | LF → NB    | Entsperrauftrag                          |
///
/// 17116 „Anfrage Sperrung" runs NB → MSB (ORDERS AHB 1.1b Kap. 4.3, S. 25):
/// the MSB receives it, in [`crate::sperrung_msb`].
pub const SPERRUNG_PIDS: &[u32] = &[17115, 17117];

/// LF → NB cancellation (ORDCHG AHB 1.1 ch. 3.1, pp. 6–7).
pub const ORDCHG_STORNIERUNG_PIDS: &[u32] = &[39000];

/// ORDRSP Prüfidentifikatoren received by NB from MSB after an Anfrage Sperrung (17116).
///
/// - 19118: Bestätigung Anfrage Sperrung (MSB → NB) — MSB confirms meter is accessible.
/// - 19119: Ablehnung Anfrage Sperrung (MSB → NB) — MSB cannot confirm meter access.
pub const MSB_ANTWORT_PIDS: &[u32] = &[19118, 19119];

/// Deadline label for the NB's ORDRSP answer window on an inbound Sperr- or
/// Entsperrauftrag.
///
/// „Unverzüglich, jedoch spätester ÜT ist der 1. WT nach dem ÜT" for 17115 /
/// 17117 / 39000 (BK6-24-174 GPKE Teil 2 Kap. 3.5.1.2 / 3.5.2.2 / 3.5.3.2).
/// Werktage, not wall-clock hours. The MSB's 3-WT window on the Anfrage
/// Sperrung 17116 is the MSB's, in [`crate::sperrung_msb`].
///
/// Register a `Deadline` with this label immediately after `ValidationPassed`:
///
/// ```rust,ignore
/// let due = mako_fristen::antwort::antwort_deadline(pid, received_at)
///     .expect("a PID with a published Antwortfrist");
/// let deadline = Deadline::new(process.stream_id().clone(), ..., SPERRUNG_WINDOW_LABEL, due);
/// deadline_store.register(&deadline).await?;
/// ```
pub const SPERRUNG_WINDOW_LABEL: &str = "gpke-sperrung-window";

// ── Domain events ─────────────────────────────────────────────────────────────

/// Field evidence from the NB for the original supplier order.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum FieldOutcome {
    /// The field team completed the physical operation.
    Executed {
        /// Actual completion time from the field team.
        #[serde(with = "time::serde::rfc3339")]
        completed_at: time::OffsetDateTime,
        /// EBD Prüfschritt for this operation.
        code: String,
        /// Field team note.
        note: Option<String>,
    },
    /// The field team reports a definitive failure.
    Failed {
        /// EBD Prüfschritt for this operation.
        code: String,
        /// Reason reported by the field team.
        reason: String,
    },
}

impl FieldOutcome {
    /// Whether this report belongs to the EBD cluster for the named order PID.
    #[must_use]
    pub fn applies_to(&self, pid: u32) -> bool {
        let (operation, table) = match pid {
            17115 => ("Z37", "E_0472"),
            17117 => ("Z38", "E_0499"),
            _ => return false,
        };
        let (status, code) = match self {
            Self::Executed { code, .. } => ("Z14", code),
            Self::Failed { code, reason } if !reason.trim().is_empty() => ("Z13", code),
            Self::Failed { .. } => return false,
        };
        crate::sperrung_lf::ExecutionStatus::from_sts(
            mako_engine::types::Sparte::Strom,
            operation,
            status,
            code,
            table,
        )
        .is_some()
    }
}

/// Events emitted by the GPKE Sperrung workflow.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "type", content = "data")]
pub enum SperrungEvent {
    /// ORDERS Sperrung/Entsperrauftrag (17115/17117) received from the LF.
    AnweisungErhalten {
        /// BGM DE 1004 of the original ORDERS.
        document_number: String,
        /// Digest of the original ORDERS business segments.
        content_digest: String,
        /// NB named by NAD+MR.
        receiver: MarktpartnerCode,
        /// MaLo-ID from LOC+172.
        location_id: MaLo,
        /// Sending LF from NAD+MS.
        sender: MarktpartnerCode,
        /// Original DTM+137 value.
        document_date: String,
        /// EDIFACT message reference.
        message_ref: MessageRef,
        /// BDEW Prüfidentifikator (17115 or 17117).
        pruefidentifikator: Pruefidentifikator,
    },
    /// An identical original arrived with another transport reference.
    Redelivered {
        /// PID and UNH of the delivery.
        pruefidentifikator: Pruefidentifikator,
        /// UNH DE 0062.
        message_ref: MessageRef,
    },
    /// EDIFACT message passed profile validation.
    ValidationPassed {
        /// Reference of the validated message.
        message_ref: MessageRef,
    },
    /// Sperrung/Entsperrung was executed and the outcome confirmed.
    AusfuehrungBestaetigt {
        /// Operator-supplied physical evidence.
        outcome: FieldOutcome,
    },
    /// ORDCHG 39000 (Stornierung Sperr-/Entsperrauftrag) received from LF.
    ///
    /// Emitted when the LF cancels a pending Sperrauftrag before execution.
    /// The NB must respond with ORDRSP 19128 (Bestätigung) or 19129 (Ablehnung).
    StornierungErhalten {
        /// BDEW Prüfidentifikator of the ORDCHG (always 39000).
        pruefidentifikator: Pruefidentifikator,
        /// MP-ID of the LF sending the Stornierung.
        sender: MarktpartnerCode,
        /// EDIFACT message reference of the ORDCHG.
        message_ref: MessageRef,
    },
    /// ORDRSP 19118/19119 received from MSB after NB forwarded Anfrage Sperrung (17116).
    ///
    /// - `is_confirmed = true` (19118): MSB confirms meter access → NB can proceed.
    /// - `is_confirmed = false` (19119): MSB denies meter access → NB must reject.
    MsbAntwortErhalten {
        /// 19118 = Bestätigung, 19119 = Ablehnung.
        pruefidentifikator: Pruefidentifikator,
        /// `true` = 19118 Bestätigung; `false` = 19119 Ablehnung.
        is_confirmed: bool,
        /// EDIFACT message reference of the ORDRSP.
        message_ref: MessageRef,
    },
    /// Process was rejected (validation failure or deadline expiry).
    Rejected {
        /// Human-readable rejection reason.
        reason: String,
    },
    /// A registered deadline expired before the process completed.
    DeadlineExpired {
        /// Unique ID of the expired deadline.
        deadline_id: DeadlineId,
        /// Label identifying the deadline type.
        label: Box<str>,
    },
}

impl EventPayload for SperrungEvent {
    fn event_type(&self) -> &'static str {
        match self {
            Self::Redelivered { .. } => "SperrungRedelivered",
            Self::AnweisungErhalten { .. } => "SperrungAnweisungErhalten",
            Self::ValidationPassed { .. } => "SperrungValidationPassed",
            Self::AusfuehrungBestaetigt { .. } => "SperrungAusfuehrungBestaetigt",
            Self::StornierungErhalten { .. } => "SperrungStornierungErhalten",
            Self::MsbAntwortErhalten { .. } => "SperrungMsbAntwortErhalten",
            Self::Rejected { .. } => "SperrungRejected",
            Self::DeadlineExpired { .. } => "SperrungDeadlineExpired",
        }
    }

    /// The ORDERS, ORDCHG and ORDRSP received are messages. `ValidationPassed`
    /// is built only beside the APERAK 312 it queues and `Rejected` only
    /// beside the APERAK 313; `AusfuehrungBestaetigt` queues nothing.
    fn verlauf(&self) -> Option<Verlauf> {
        match self {
            Self::AnweisungErhalten {
                pruefidentifikator,
                message_ref,
                ..
            }
            | Self::Redelivered {
                pruefidentifikator,
                message_ref,
            }
            | Self::StornierungErhalten {
                pruefidentifikator,
                message_ref,
                ..
            }
            | Self::MsbAntwortErhalten {
                pruefidentifikator,
                message_ref,
                ..
            } => Some(Verlauf {
                richtung: Richtung::Eingang,
                pid: Some(pruefidentifikator.as_u32()),
                message_ref: Some(message_ref.as_str().to_owned()),
            }),
            Self::ValidationPassed { .. } | Self::Rejected { .. } => Some(Verlauf {
                richtung: Richtung::Ausgang,
                pid: None,
                message_ref: None,
            }),
            Self::AusfuehrungBestaetigt { .. } | Self::DeadlineExpired { .. } => None,
        }
    }
}

// ── Domain state ──────────────────────────────────────────────────────────────

/// Business data set when the Anweisung Sperrung is received.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SperrungData {
    /// BGM DE 1004 of the original ORDERS.
    pub document_number: String,
    /// Digest of the original ORDERS business segments.
    pub content_digest: String,
    /// NB named by NAD+MR.
    pub receiver: MarktpartnerCode,
    /// EIC/MaLo supply location code.
    pub location_id: MaLo,
    /// Sending LF from NAD+MS.
    pub sender: MarktpartnerCode,
    /// EDIFACT document date from the UTILMD.
    pub document_date: String,
    /// BDEW Prüfidentifikator (17115 or 17117).
    pub pruefidentifikator: Pruefidentifikator,
}

/// Current state of a GPKE Sperrung process stream.
///
/// # Lifecycle
///
/// ```text
/// New → AnweisungErhalten → ValidationPassed → Ausgefuehrt
///                                           ↘ Rejected (deadline or execution failed)
///     ↘ Rejected (failed validation)
/// ```
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "status", content = "data")]
#[derive(Default)]
pub enum SperrungState {
    /// No events yet.
    #[default]
    New,
    /// ORDERS Sperrauftrag/Entsperrauftrag (17115/17117) received; awaiting validation.
    AnweisungErhalten(SperrungData),
    /// Validation passed; awaiting execution confirmation.
    ValidationPassed(SperrungData),
    /// Sperrung/Entsperrung executed (terminal success).
    Ausgefuehrt(SperrungData),
    /// LF cancelled the Sperrauftrag before execution (terminal — LF storno accepted).
    Storniert(SperrungData),
    /// Process rejected (terminal failure).
    Rejected {
        /// The declined or unsuccessful original remains addressable.
        order: SperrungData,
        /// Human-readable rejection reason.
        reason: String,
    },
    /// A window lapsed while the process still waited in `offen`, and no
    /// Festlegung gives that lapse an outcome.
    ///
    /// GPKE Teil 2 Kap. 3.5 gives the NB its answer window on the Sperrauftrag and no consequence of missing it. The lapse is a Frist breach for the operator to act on,
    /// not a rejection: every command `offen` accepts is still accepted — a
    /// late answer is still an answer — and the next event moves the process
    /// on from `offen`.
    FristAbgelaufen {
        /// Label of the lapsed window.
        label: String,
        /// The state the process was waiting in.
        offen: Box<SperrungState>,
    },
}

impl SperrungState {
    /// Stable string label for the current variant.
    #[must_use]
    pub fn label(&self) -> &'static str {
        match self {
            Self::New => "New",
            Self::AnweisungErhalten(_) => "AnweisungErhalten",
            Self::ValidationPassed(_) => "ValidationPassed",
            Self::Ausgefuehrt(_) => "Ausgefuehrt",
            Self::Storniert(_) => "Storniert",
            Self::Rejected { .. } => "Rejected",
            Self::FristAbgelaufen { .. } => "FristAbgelaufen",
        }
    }

    /// The state the process is waiting in — itself, unless a window lapsed.
    #[must_use]
    pub fn offen(&self) -> &Self {
        match self {
            Self::FristAbgelaufen { offen, .. } => offen.offen(),
            other => other,
        }
    }

    /// Returns `true` for terminal states (no further transitions possible).
    #[must_use]
    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            Self::Ausgefuehrt(_) | Self::Storniert(_) | Self::Rejected { .. }
        )
    }

    /// Return `Some(&SperrungData)` if the process has been initiated.
    #[must_use]
    pub fn sperrung_data(&self) -> Option<&SperrungData> {
        match self {
            Self::FristAbgelaufen { offen, .. } => offen.sperrung_data(),
            Self::AnweisungErhalten(d)
            | Self::ValidationPassed(d)
            | Self::Ausgefuehrt(d)
            | Self::Storniert(d) => Some(d),
            Self::Rejected { order, .. } => Some(order),
            Self::New => None,
        }
    }
}

// ── Domain commands ───────────────────────────────────────────────────────────

/// Commands for the GPKE Sperrung workflow (NB-role perspective).
#[derive(Clone)]
#[cfg_attr(feature = "testing", derive(serde::Serialize, serde::Deserialize))]
pub enum SperrungCommand {
    /// Inbound ORDERS 17115/17117 received from LF. Domain fields extracted and
    /// validation performed by the caller before constructing this command.
    ReceiveSperrung {
        /// BGM DE 1004 of the original ORDERS.
        document_number: String,
        /// Digest of the original ORDERS business segments.
        content_digest: String,
        /// Prüfidentifikator of the inbound ORDERS (17115 or 17117).
        pid: Pruefidentifikator,
        /// MP-ID of the ordering LF.
        sender: MarktpartnerCode,
        /// MP-ID of the receiving NB.
        receiver: MarktpartnerCode,
        /// MaLo of the supply point.
        location_id: MaLo,
        /// Document date from the ORDERS.
        document_date: String,
        /// Message reference of the inbound ORDERS.
        message_ref: MessageRef,
        /// `true` if `msg.validate()` returned a report with no errors.
        validation_passed: bool,
        /// Human-readable validation issue strings for the `Rejected` event.
        validation_errors: Vec<String>,
    },
    /// Record the physical outcome on the original supplier order.
    RecordFieldOutcome {
        /// Operator-supplied physical evidence.
        outcome: FieldOutcome,
    },
    /// Inbound ORDCHG 39000 (Stornierung Sperr-/Entsperrauftrag) received from LF.
    ///
    /// The LF is cancelling the pending Sperrauftrag. The NB must respond
    /// with ORDRSP 19128 (Bestätigung) or 19129 (Ablehnung) via outbox.
    ReceiveStornierung {
        /// Prüfidentifikator (always 39000).
        pid: Pruefidentifikator,
        /// MP-ID of the LF sending the Stornierung.
        sender: MarktpartnerCode,
        /// Message reference of the inbound ORDCHG.
        message_ref: MessageRef,
    },
    /// Inbound ORDRSP 19118/19119 received from MSB (after NB forwarded Anfrage Sperrung 17116).
    ReceiveMsbAntwort {
        /// 19118 = Bestätigung, 19119 = Ablehnung.
        pid: Pruefidentifikator,
        /// `true` for 19118 (Bestätigung), `false` for 19119 (Ablehnung).
        is_confirmed: bool,
        /// Message reference of the inbound ORDRSP.
        message_ref: MessageRef,
    },
    /// A registered deadline fired and was dispatched by the scheduler.
    TimeoutExpired {
        /// Unique ID of the expired deadline.
        deadline_id: DeadlineId,
        /// Label identifying the deadline type.
        label: Box<str>,
    },
}

impl CommandPayload for SperrungCommand {}

// ── Workflow ──────────────────────────────────────────────────────────────────

/// GPKE Sperrung / Entsperrung workflow (ORDERS PIDs 17115–17117).
///
/// Spawn via [`mako_engine::process::Process`]:
/// ```rust,ignore
/// let process = ctx.spawn::<GpkeSperrungWorkflow>(
///     tenant_id,
///     WorkflowId::new("gpke-sperrung", "FV2025-10-01"),
/// );
/// ```
pub struct GpkeSperrungWorkflow;

/// The one guard a fired deadline passes: is the window `label` names still
/// open in `state`?
///
/// The answer window is open while the NB still owes its answer to the
/// Sperrauftrag (`AnweisungErhalten`, `ValidationPassed`).
fn window_open(label: &str, state: &SperrungState) -> bool {
    label == SPERRUNG_WINDOW_LABEL
        && matches!(
            state,
            SperrungState::AnweisungErhalten(_) | SperrungState::ValidationPassed(_)
        )
}

impl Workflow for GpkeSperrungWorkflow {
    type State = SperrungState;
    type Event = SperrungEvent;
    type Command = SperrungCommand;

    const DEADLINE_LABELS: &'static [&'static str] = &[SPERRUNG_WINDOW_LABEL];

    /// Deadline compensation for the GPKE Sperrung answer window.
    ///
    /// | Label | State guard | Command emitted | Fundstelle |
    /// |---|---|---|---|
    /// | [`SPERRUNG_WINDOW_LABEL`] | `AnweisungErhalten` or `ValidationPassed` | `TimeoutExpired` | BK6-24-174 GPKE Teil 2 Kap. 3.5 — 1 WT (17115/17117/39000) |
    fn on_deadline(
        deadline: &mako_engine::deadline::Deadline,
        state: &Self::State,
    ) -> Option<Self::Command> {
        window_open(deadline.label(), state).then(|| SperrungCommand::TimeoutExpired {
            deadline_id: deadline.deadline_id(),
            label: deadline.label().into(),
        })
    }

    fn apply(state: Self::State, event: &Self::Event) -> Self::State {
        // A lapsed window leaves the process waiting where it was; the next
        // event moves it on from there.
        let state = match state {
            SperrungState::FristAbgelaufen { offen, .. }
                if !matches!(event, SperrungEvent::Redelivered { .. }) =>
            {
                *offen
            }
            other => other,
        };
        match event {
            SperrungEvent::Redelivered { .. } => state,
            SperrungEvent::AnweisungErhalten {
                document_number,
                content_digest,
                receiver,
                location_id,
                sender,
                document_date,
                pruefidentifikator,
                ..
            } => SperrungState::AnweisungErhalten(SperrungData {
                document_number: document_number.clone(),
                content_digest: content_digest.clone(),
                receiver: receiver.clone(),
                location_id: location_id.clone(),
                sender: sender.clone(),
                document_date: document_date.clone(),
                pruefidentifikator: *pruefidentifikator,
            }),
            SperrungEvent::ValidationPassed { .. } => match state {
                SperrungState::AnweisungErhalten(data) => SperrungState::ValidationPassed(data),
                other => other,
            },
            SperrungEvent::AusfuehrungBestaetigt { outcome } => match (state, outcome) {
                (SperrungState::ValidationPassed(order), FieldOutcome::Executed { .. }) => {
                    SperrungState::Ausgefuehrt(order)
                }
                (SperrungState::ValidationPassed(order), FieldOutcome::Failed { reason, .. }) => {
                    SperrungState::Rejected {
                        order,
                        reason: reason.clone(),
                    }
                }
                (other, _) => other,
            },
            SperrungEvent::Rejected { reason } => match state {
                SperrungState::AnweisungErhalten(order) => SperrungState::Rejected {
                    order,
                    reason: reason.clone(),
                },
                other => other,
            },
            SperrungEvent::StornierungErhalten { .. } => match state {
                SperrungState::AnweisungErhalten(data) | SperrungState::ValidationPassed(data) => {
                    SperrungState::Storniert(data)
                }
                // Already terminal: ignore (idempotent).
                other => other,
            },
            SperrungEvent::MsbAntwortErhalten { .. } => {
                // Informational: no state transition required; the adapter
                // reads the event to decide whether to proceed with execution.
                state
            }
            SperrungEvent::DeadlineExpired { label, .. } => match state {
                SperrungState::AnweisungErhalten(_) | SperrungState::ValidationPassed(_) => {
                    SperrungState::FristAbgelaufen {
                        label: label.to_string(),
                        offen: Box::new(state),
                    }
                }
                other => other,
            },
        }
    }

    fn handle(
        state: &Self::State,
        command: Self::Command,
    ) -> Result<WorkflowOutput<Self::Event>, WorkflowError> {
        // A lapsed window changes nothing about what the process accepts; only
        // the timeout itself asks about the lapse.
        let lapsed = state;
        let state = state.offen();
        match command {
            SperrungCommand::ReceiveSperrung {
                document_number,
                content_digest,
                pid,
                sender,
                receiver,
                location_id,
                document_date,
                message_ref,
                validation_passed,
                validation_errors,
            } => {
                if validation_passed
                    && state.sperrung_data().is_some_and(|o| {
                        o.content_digest == content_digest
                            && o.document_number == document_number
                            && o.sender == sender
                            && o.receiver == receiver
                            && o.pruefidentifikator == pid
                            && o.location_id == location_id
                    })
                {
                    return Ok(vec![SperrungEvent::Redelivered {
                        pruefidentifikator: pid,
                        message_ref,
                    }]
                    .into());
                }
                if !matches!(state, SperrungState::New) {
                    return Err(WorkflowError::invalid_state("New", state.label()));
                }
                if !SPERRUNG_PIDS.contains(&pid.as_u32()) {
                    return Err(WorkflowError::rejected(format!(
                        "expected a Sperrauftrag or Entsperrauftrag (17115 or 17117), got {pid}",
                    )));
                }
                // Clone before move for APERAK emission in the validation-failed path.
                let sender_mp_id = sender.clone();
                let receiver_gln = receiver.clone();

                let mut events = vec![SperrungEvent::AnweisungErhalten {
                    document_number,
                    content_digest,
                    receiver,
                    location_id,
                    sender,
                    document_date,
                    message_ref: message_ref.clone(),
                    pruefidentifikator: pid,
                }];
                if validation_passed {
                    events.push(SperrungEvent::ValidationPassed {
                        message_ref: message_ref.clone(),
                    });
                    // APERAK BGM+312 (Anerkennungsmeldung) — mandatory per APERAK AHB 1.1 Kap. 2.4.
                    // Strom ORDERS: 45 Min; Saturday: Sonntag 12 Uhr (APERAK AHB 1.1 Kap. 2.4.1).
                    let outbox = vec![
                        PendingOutbox::aperak_anerkennung(
                            receiver_gln.as_str(),
                            sender_mp_id.as_str(),
                            message_ref.as_str(),
                        )
                        .caused_by(1),
                    ];
                    Ok(WorkflowOutput::with_outbox(events, outbox))
                } else {
                    let reason = validation_errors.join("; ");
                    events.push(SperrungEvent::Rejected {
                        reason: reason.clone(),
                    });
                    // APERAK BGM+313 — mandatory per APERAK AHB 1.1 Kap. 2.1.1.
                    // Strom ORDERS: 45 Min; Saturday: Sonntag 12 Uhr (APERAK AHB 1.1 Kap. 2.4.1).
                    let outbox = vec![
                        PendingOutbox::aperak_fehler(
                            receiver_gln.as_str(),
                            sender_mp_id.as_str(),
                            message_ref.as_str(),
                            mako_engine::erc::codes::Z29,
                            reason,
                        )
                        .caused_by(0),
                    ];
                    Ok(WorkflowOutput::with_outbox(events, outbox))
                }
            }

            SperrungCommand::RecordFieldOutcome { outcome } => {
                let SperrungState::ValidationPassed(order) = state else {
                    return Err(WorkflowError::invalid_state(
                        "ValidationPassed",
                        state.label(),
                    ));
                };
                if !outcome.applies_to(order.pruefidentifikator.as_u32()) {
                    return Err(WorkflowError::rejected(
                        "field outcome does not match the order and EBD",
                    ));
                }
                Ok(vec![SperrungEvent::AusfuehrungBestaetigt { outcome }].into())
            }

            SperrungCommand::TimeoutExpired { deadline_id, label } => {
                if !window_open(&label, lapsed) {
                    return Ok(WorkflowOutput::events(vec![]));
                }
                Ok(vec![SperrungEvent::DeadlineExpired { deadline_id, label }].into())
            }

            SperrungCommand::ReceiveStornierung {
                pid,
                sender,
                message_ref,
            } => {
                if !ORDCHG_STORNIERUNG_PIDS.contains(&pid.as_u32()) {
                    return Err(WorkflowError::rejected(format!(
                        "expected a Stornierung PID (39000), got {pid}",
                    )));
                }
                // Stornierung is only valid when a Sperrauftrag is pending.
                // If already executed or rejected, the NB must send ORDRSP 19129 (Ablehnung).
                if matches!(
                    state,
                    SperrungState::Ausgefuehrt(_)
                        | SperrungState::Storniert(_)
                        | SperrungState::Rejected { .. }
                ) {
                    return Err(WorkflowError::rejected(format!(
                        "Stornierung rejected: process is already terminal ({})",
                        state.label()
                    )));
                }
                Ok(vec![SperrungEvent::StornierungErhalten {
                    pruefidentifikator: pid,
                    sender,
                    message_ref,
                }]
                .into())
            }

            SperrungCommand::ReceiveMsbAntwort {
                pid,
                is_confirmed,
                message_ref,
            } => {
                if !MSB_ANTWORT_PIDS.contains(&pid.as_u32()) {
                    return Err(WorkflowError::rejected(format!(
                        "expected an MSB-Antwort PID (19118 or 19119), got {pid}",
                    )));
                }
                Ok(vec![SperrungEvent::MsbAntwortErhalten {
                    pruefidentifikator: pid,
                    is_confirmed,
                    message_ref,
                }]
                .into())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn receive(validation_passed: bool) -> WorkflowOutput<SperrungEvent> {
        GpkeSperrungWorkflow::handle(
            &SperrungState::New,
            SperrungCommand::ReceiveSperrung {
                document_number: "ORD-1".into(),
                content_digest: "digest".into(),
                pid: Pruefidentifikator::new(17_115).unwrap(),
                sender: MarktpartnerCode::new("9900357000004"),
                receiver: MarktpartnerCode::new("9900000000001"),
                location_id: MaLo::new("51238696012"),
                document_date: "20260101".to_owned(),
                message_ref: MessageRef::new("ORD-1"),
                validation_passed,
                validation_errors: if validation_passed {
                    vec![]
                } else {
                    vec!["bad".to_owned()]
                },
            },
        )
        .unwrap()
    }

    #[test]
    fn verlauf_states_the_inbound_orders_and_both_aperaks() {
        let aperak = Some(Verlauf {
            richtung: Richtung::Ausgang,
            pid: None,
            message_ref: None,
        });
        let out = receive(true);
        assert_eq!(
            out.events[0].verlauf(),
            Some(Verlauf {
                richtung: Richtung::Eingang,
                pid: Some(17_115),
                message_ref: Some("ORD-1".to_owned()),
            })
        );
        assert_eq!(out.outbox.len(), 1, "the APERAK 312");
        assert_eq!(
            out.events[1].verlauf(),
            aperak,
            "the APERAK 312 queued beside ValidationPassed"
        );
        let out = receive(false);
        assert_eq!(out.outbox.len(), 1, "the APERAK 313");
        assert_eq!(
            out.events[1].verlauf(),
            aperak,
            "the APERAK 313 queued beside the rejection"
        );
        assert_eq!(
            SperrungEvent::AusfuehrungBestaetigt {
                outcome: FieldOutcome::Executed {
                    completed_at: time::OffsetDateTime::UNIX_EPOCH,
                    code: "A07".into(),
                    note: None
                },
            }
            .verlauf(),
            None
        );
    }
}
