//! GeLi Gas NB-side (GNB-role) Gas Sperrung / Entsperrung workflow.
//!
//! When `makod` operates as the **Gasnetzbetreiber (GNB)**, the GNB receives
//! Sperrauftrag / Anfrage Sperrung / Entsperrauftrag from the Lieferant (LF):
//!
//! | PID   | Process name (AWH)                                 | Direction     |
//! |-------|----------------------------------------------------|---------------|
//! | 17115 | Sperrauftrag                                       | LF → GNB      |
//! | 17116 | Anfrage Sperrung (GNB asks gMSB)                   | GNB → gMSB    |
//! | 17117 | Entsperrauftrag                                    | LF → GNB      |
//! | 39000 | Stornierung Sperr-/Entsperrauftrag                 | LF → GNB      |
//!
//! The GNB dispatches ORDRSP 19116 (Bestätigung) or 19117 (Ablehnung) back
//! to the LF via the outbox. When the GNB forwards an Anfrage Sperrung (17116)
//! to the gMSB, the gMSB responds with ORDRSP 19118 (Bestätigung) or 19119
//! (Ablehnung).
//!
//! For the **LF-side** workflow (LF initiates Gas-Sperrung and awaits GNB's
//! ORDRSP), see [`crate::sperrung_lf`].
//!
//! # Regulatory basis
//!
//! - **BDEW AWH „Unterbrechung der Anschlussnutzung" / „Wiederherstellung der
//!   Anschlussnutzung"** — the Gas Sperrprozesse live in an Anwendungshilfe,
//!   which the Anwendungsübersicht Prüfidentifikatoren 4.0 names as the
//!   Festlegungs­spalte for 17115 / 17117 / 19116, with the Gas
//!   Entscheidungsbäume `E_1000` (Sperrauftrag) and `E_1004` (Entsperrauftrag)
//!   against Strom's `E_0470` / `E_0497`.
//!
//!   **GeLi Gas 3.0 (BK7-24-01-009) contains no Sperrprozess at all** — its
//!   chapters are Kündigung, Lieferende, Lieferbeginn, Ersatz-/Grundversorgung
//!   and the Annexprozesse.
//!
//! - **Frist**: 17115 / 17117 / 39000 and 17116 are Sparte-neutral ORDERS
//!   Prüfidentifikatoren, so [`mako_fristen::antwort`] resolves them from one
//!   row each — 1 Werktag for the Auftrag, 3 for the Anfrage Sperrung — sourced
//!   from BK6-24-174 GPKE Teil 2 Kap. 3.5, the only text on hand that quantifies
//!   them. Should the Gas AWH publish different numbers, the row is split by
//!   Sparte rather than this module inventing one.
//!
//! - **APERAK**: Gas knows only the Verarbeitbarkeitsfehlermeldung — nächster
//!   Werktag 12:00 Uhr for a Folgeprozess, 3 Werktage for an Initialprozess
//!   (APERAK AHB 1.1 Kap. 2.3.1). A separate clock from the business answer.
//! - Saturdays, Sundays and gesetzliche Feiertage are not Werktage
//!   (GeLi Gas 3.0 Kap. 2.6); arithmetic runs in gesetzlicher deutscher Zeit.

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

/// Stable workflow name for the GNB-role Gas Sperrung workflow.
pub const WORKFLOW_NAME: &str = "geli-gas-sperrung-nb";

/// Gas Sperrung/Entsperrung ORDERS Prüfidentifikatoren received or relayed by GNB.
///
/// | PID   | Direction    | Description                               |
/// |-------|--------------|-------------------------------------------|
/// | 17115 | LF → GNB     | Gas-Sperrauftrag                          |
/// | 17116 | GNB → gMSB   | Anfrage Sperrung (GNB queries gMSB)       |
/// | 17117 | LF → GNB     | Gas-Entsperrauftrag                       |
///
/// 17116 is included so that a dual-role (GNB+gMSB) instance can correlate
/// the forwarded Anfrage Sperrung with this workflow.
pub const SPERRUNG_PIDS: &[u32] = &[17115, 17116, 17117];

/// LF → NB cancellation (ORDCHG AHB 1.1 ch. 3.1, pp. 6–7).
pub const ORDCHG_STORNIERUNG_PIDS: &[u32] = &[39000];

/// ORDRSP Prüfidentifikatoren received by GNB from gMSB after Anfrage Sperrung (17116).
///
/// - 19118: Bestätigung Anfrage Sperrung (gMSB → GNB) — gMSB confirms meter accessible.
/// - 19119: Ablehnung Anfrage Sperrung (gMSB → GNB) — gMSB cannot confirm access.
pub const MSB_ANTWORT_PIDS: &[u32] = &[19118, 19119];

/// Deadline label for the GNB's ORDRSP answer window on an inbound Auftrag.
///
/// Sized from the Prüfidentifikator, not from a flat number: 1 Werktag for the
/// Sperr-/Entsperrauftrag and its Stornierung, 3 for the Anfrage Sperrung the
/// GNB puts to the gMSB. See the module header for why these come out of the
/// Sparte-neutral rows in [`mako_fristen::antwort`].
///
/// ```rust,ignore
/// let due = mako_fristen::antwort::antwort_deadline(pid, received_at)
///     .expect("a PID with a published Antwortfrist");
/// let deadline = Deadline::new(process.stream_id().clone(), ..., ANTWORT_WINDOW_LABEL, due);
/// deadline_store.register(&deadline).await?;
/// ```
pub const ANTWORT_WINDOW_LABEL: &str = "geli-gas-sperrung-nb-antwort";

// ── Domain events ─────────────────────────────────────────────────────────────

/// Events emitted by the GeLi Gas GNB-side Gas Sperrung workflow.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "type", content = "data")]
pub enum GasSperrungNbEvent {
    /// ORDERS Gas-Sperrauftrag/Entsperrauftrag (17115/17116/17117) received from LF.
    AnweisungErhalten {
        /// BGM DE 1004 of the original ORDERS.
        document_number: String,
        /// Digest of the original ORDERS business segments.
        content_digest: String,
        /// NB named by NAD+MR.
        receiver: MarktpartnerCode,
        /// Marktlokation EIC code (gas supply point).
        location_id: MaLo,
        /// GLN of the sending LF.
        sender: MarktpartnerCode,
        /// EDIFACT document date (YYYYMMDD).
        document_date: String,
        /// EDIFACT message reference.
        message_ref: MessageRef,
        /// BDEW Prüfidentifikator (17115, 17116, or 17117).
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
    /// Gas-Sperrung/Entsperrung was executed and the outcome confirmed.
    AusfuehrungBestaetigt {
        /// `true` = executed successfully; `false` = could not be carried out.
        durchgefuehrt: bool,
        /// Optional reason for non-execution.
        reason: Option<String>,
    },
    /// ORDCHG 39000 (Stornierung) received from LF — LF cancels a pending Sperrauftrag.
    StornierungErhalten {
        /// Prüfidentifikator (always 39000).
        pruefidentifikator: Pruefidentifikator,
        /// GLN of the LF sending the Stornierung.
        sender: MarktpartnerCode,
        /// EDIFACT message reference of the ORDCHG.
        message_ref: MessageRef,
    },
    /// ORDRSP 19118/19119 received from gMSB after GNB forwarded Anfrage Sperrung (17116).
    ///
    /// - `is_confirmed = true` (19118): gMSB confirms meter access.
    /// - `is_confirmed = false` (19119): gMSB denies access.
    MsbAntwortErhalten {
        /// 19118 = Bestätigung, 19119 = Ablehnung.
        pruefidentifikator: Pruefidentifikator,
        /// `true` = 19118 (confirmed); `false` = 19119 (rejected).
        is_confirmed: bool,
        /// EDIFACT message reference of the ORDRSP.
        message_ref: MessageRef,
    },
    /// Process rejected (validation failure or deadline expiry).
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

impl EventPayload for GasSperrungNbEvent {
    fn event_type(&self) -> &'static str {
        match self {
            Self::Redelivered { .. } => "GasSperrungNbRedelivered",
            Self::AnweisungErhalten { .. } => "GasSperrungNbAnweisungErhalten",
            Self::ValidationPassed { .. } => "GasSperrungNbValidationPassed",
            Self::AusfuehrungBestaetigt { .. } => "GasSperrungNbAusfuehrungBestaetigt",
            Self::StornierungErhalten { .. } => "GasSperrungNbStornierungErhalten",
            Self::MsbAntwortErhalten { .. } => "GasSperrungNbMsbAntwortErhalten",
            Self::Rejected { .. } => "GasSperrungNbRejected",
            Self::DeadlineExpired { .. } => "GasSperrungNbDeadlineExpired",
        }
    }

    /// The ORDERS, ORDCHG and ORDRSP received are messages; `Rejected` is
    /// built only beside the APERAK 313 it queues. Gas sends no
    /// Anerkennungsmeldung, so `ValidationPassed` queues nothing, and
    /// `AusfuehrungBestaetigt` queues nothing either.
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
            Self::Rejected { .. } => Some(Verlauf {
                richtung: Richtung::Ausgang,
                pid: None,
                message_ref: None,
            }),
            Self::ValidationPassed { .. }
            | Self::AusfuehrungBestaetigt { .. }
            | Self::DeadlineExpired { .. } => None,
        }
    }
}

// ── Domain state ──────────────────────────────────────────────────────────────

/// Business data captured when the GNB receives an Anweisung Sperrung.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct GasSperrungNbData {
    /// BGM DE 1004 of the original ORDERS.
    pub document_number: String,
    /// Digest of the original ORDERS business segments.
    pub content_digest: String,
    /// NB named by NAD+MR.
    pub receiver: MarktpartnerCode,
    /// EIC/MaLo of the gas supply location.
    pub location_id: MaLo,
    /// GLN of the issuing LF.
    pub sender: MarktpartnerCode,
    /// EDIFACT document date from the ORDERS.
    pub document_date: String,
    /// BDEW Prüfidentifikator (17115, 17116, or 17117).
    pub pruefidentifikator: Pruefidentifikator,
}

/// Current state of a GeLi Gas GNB-side Sperrung process stream.
///
/// # Lifecycle
///
/// ```text
/// New → AnweisungErhalten → ValidationPassed → Ausgefuehrt      [terminal]
///                                            ↘ Rejected          [terminal]
///     ↘ Rejected (validation failed)                             [terminal]
///     ↘ (either state) → Storniert (LF cancels before exec)     [terminal]
///     ↘ (active state) → DeadlineExpired (10-WT window elapsed)  [terminal]
/// ```
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "status", content = "data")]
#[derive(Default)]
pub enum GasSperrungNbState {
    /// No events yet.
    #[default]
    New,
    /// ORDERS Sperrauftrag/Entsperrauftrag received; awaiting validation result.
    AnweisungErhalten(GasSperrungNbData),
    /// Validation passed; awaiting execution confirmation.
    ValidationPassed(GasSperrungNbData),
    /// Gas-Sperrung/Entsperrung executed (terminal success).
    Ausgefuehrt(GasSperrungNbData),
    /// LF cancelled the Sperrauftrag before execution (terminal).
    Storniert(GasSperrungNbData),
    /// Process rejected (terminal failure).
    Rejected {
        /// The declined or unsuccessful original remains addressable.
        order: GasSperrungNbData,
        /// Human-readable rejection reason.
        reason: String,
    },
    /// A window lapsed while the process still waited in `offen`, and no
    /// Festlegung gives that lapse an outcome.
    ///
    /// No Festlegung states a consequence of the GNB leaving the Gas-Sperrauftrag unanswered. The lapse is a Frist breach for the operator to act on,
    /// not a rejection: every command `offen` accepts is still accepted — a
    /// late answer is still an answer — and the next event moves the process
    /// on from `offen`.
    FristAbgelaufen {
        /// Label of the lapsed window.
        label: String,
        /// The state the process was waiting in.
        offen: Box<GasSperrungNbState>,
    },
}

impl GasSperrungNbState {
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

    /// Returns `Some(&GasSperrungNbData)` if the process has been initiated.
    #[must_use]
    pub fn sperrung_data(&self) -> Option<&GasSperrungNbData> {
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

/// Commands for the GeLi Gas GNB-side Gas Sperrung workflow.
#[derive(Clone)]
#[cfg_attr(feature = "testing", derive(serde::Serialize, serde::Deserialize))]
pub enum GasSperrungNbCommand {
    /// Inbound ORDERS 17115/17116/17117 received from LF.
    ReceiveSperrung {
        /// BGM DE 1004 of the original ORDERS.
        document_number: String,
        /// Digest of the original ORDERS business segments.
        content_digest: String,
        /// Prüfidentifikator of the inbound ORDERS (17115, 17116, or 17117).
        pid: Pruefidentifikator,
        /// GLN of the LF sending the Sperrungsanweisung.
        sender: MarktpartnerCode,
        /// GLN of the receiving GNB (our own party code).
        receiver: MarktpartnerCode,
        /// EIC/MaLo of the gas supply location to be locked/unlocked.
        location_id: MaLo,
        /// Document date from the ORDERS.
        document_date: String,
        /// Message reference of the inbound ORDERS.
        message_ref: MessageRef,
        /// `true` if `msg.validate()` returned no errors.
        validation_passed: bool,
        /// Human-readable validation issue strings for the `Rejected` event.
        validation_errors: Vec<String>,
    },
    /// Confirm that the Gas-Sperrung/Entsperrung was (or could not be) executed.
    BestaetigueSperrung {
        /// `true` if the Gas-Sperrung/Entsperrung was executed successfully.
        durchgefuehrt: bool,
        /// Optional reason when `durchgefuehrt = false`.
        reason: Option<String>,
    },
    /// Inbound ORDCHG 39000 (Stornierung) received from LF.
    ReceiveStornierung {
        /// Prüfidentifikator (always 39000).
        pid: Pruefidentifikator,
        /// GLN of the LF sending the Stornierung.
        sender: MarktpartnerCode,
        /// Message reference of the inbound ORDCHG.
        message_ref: MessageRef,
    },
    /// Inbound ORDRSP 19118/19119 received from gMSB after GNB forwarded Anfrage Sperrung.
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

impl CommandPayload for GasSperrungNbCommand {}

// ── Workflow ──────────────────────────────────────────────────────────────────

/// GeLi Gas GNB-side Gas Sperrung / Entsperrung workflow (ORDERS PIDs 17115–17117).
///
/// Regulatory basis: the BDEW AWH „Unterbrechung / Wiederherstellung der
/// Anschlussnutzung". The answer window
/// are the GNB execution window, not the APERAK sending deadline.
pub struct GeliGasSperrungNbWorkflow;

/// The one guard a fired deadline passes: is the window `label` names still
/// open in `state`?
///
/// The answer window is open while the GNB still owes its answer to the
/// Sperrauftrag (`AnweisungErhalten`, `ValidationPassed`).
fn window_open(label: &str, state: &GasSperrungNbState) -> bool {
    label == ANTWORT_WINDOW_LABEL
        && matches!(
            state,
            GasSperrungNbState::AnweisungErhalten(_) | GasSperrungNbState::ValidationPassed(_)
        )
}

impl Workflow for GeliGasSperrungNbWorkflow {
    type State = GasSperrungNbState;
    type Event = GasSperrungNbEvent;
    type Command = GasSperrungNbCommand;

    const DEADLINE_LABELS: &'static [&'static str] = &[ANTWORT_WINDOW_LABEL];

    /// Deadline compensation for the Gas Sperrung answer window.
    ///
    /// | Label | State guard | Command emitted | BNetzA rule |
    /// |---|---|---|---|
    /// | [`ANTWORT_WINDOW_LABEL`] | `AnweisungErhalten` or `ValidationPassed` | `TimeoutExpired` | 1 WT (17115/17117/39000) / 3 WT (17116) |
    fn on_deadline(
        deadline: &mako_engine::deadline::Deadline,
        state: &Self::State,
    ) -> Option<Self::Command> {
        window_open(deadline.label(), state).then(|| GasSperrungNbCommand::TimeoutExpired {
            deadline_id: deadline.deadline_id(),
            label: deadline.label().into(),
        })
    }

    fn apply(state: Self::State, event: &Self::Event) -> Self::State {
        // A lapsed window leaves the process waiting where it was; the next
        // event moves it on from there.
        let state = match state {
            GasSperrungNbState::FristAbgelaufen { offen, .. }
                if !matches!(event, GasSperrungNbEvent::Redelivered { .. }) =>
            {
                *offen
            }
            other => other,
        };
        match event {
            GasSperrungNbEvent::Redelivered { .. } => state,
            GasSperrungNbEvent::AnweisungErhalten {
                document_number,
                content_digest,
                receiver,
                location_id,
                sender,
                document_date,
                pruefidentifikator,
                ..
            } => GasSperrungNbState::AnweisungErhalten(GasSperrungNbData {
                document_number: document_number.clone(),
                content_digest: content_digest.clone(),
                receiver: receiver.clone(),
                location_id: location_id.clone(),
                sender: sender.clone(),
                document_date: document_date.clone(),
                pruefidentifikator: *pruefidentifikator,
            }),
            GasSperrungNbEvent::ValidationPassed { .. } => match state {
                GasSperrungNbState::AnweisungErhalten(data) => {
                    GasSperrungNbState::ValidationPassed(data)
                }
                other => other,
            },
            GasSperrungNbEvent::AusfuehrungBestaetigt {
                durchgefuehrt,
                reason,
            } => match state {
                GasSperrungNbState::ValidationPassed(order) if *durchgefuehrt => {
                    GasSperrungNbState::Ausgefuehrt(order)
                }
                GasSperrungNbState::ValidationPassed(order) => GasSperrungNbState::Rejected {
                    order,
                    reason: reason
                        .clone()
                        .unwrap_or_else(|| "field execution failed".to_owned()),
                },
                other => other,
            },
            GasSperrungNbEvent::Rejected { reason } => match state {
                GasSperrungNbState::AnweisungErhalten(order) => GasSperrungNbState::Rejected {
                    order,
                    reason: reason.clone(),
                },
                other => other,
            },
            GasSperrungNbEvent::StornierungErhalten { .. } => match state {
                GasSperrungNbState::AnweisungErhalten(data)
                | GasSperrungNbState::ValidationPassed(data) => GasSperrungNbState::Storniert(data),
                // Already terminal: ignore (idempotent).
                other => other,
            },
            GasSperrungNbEvent::MsbAntwortErhalten { .. } => {
                // Informational: the adapter reads this event to decide whether to
                // proceed with execution. No state transition required here.
                state
            }
            GasSperrungNbEvent::DeadlineExpired { label, .. } => match state {
                GasSperrungNbState::AnweisungErhalten(_)
                | GasSperrungNbState::ValidationPassed(_) => GasSperrungNbState::FristAbgelaufen {
                    label: label.to_string(),
                    offen: Box::new(state),
                },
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
            GasSperrungNbCommand::ReceiveSperrung {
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
                    return Ok(vec![GasSperrungNbEvent::Redelivered {
                        pruefidentifikator: pid,
                        message_ref,
                    }]
                    .into());
                }
                if !matches!(state, GasSperrungNbState::New) {
                    return Err(WorkflowError::invalid_state("New", state.label()));
                }
                if !SPERRUNG_PIDS.contains(&pid.as_u32()) {
                    return Err(WorkflowError::rejected(format!(
                        "expected a Gas-Sperrung PID (17115, 17116, or 17117), got {pid}",
                    )));
                }
                // Clone before move for APERAK emission in the validation-failed path.
                let sender_mp_id = sender.clone();
                let receiver_gln = receiver.clone();

                let mut events = vec![GasSperrungNbEvent::AnweisungErhalten {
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
                    events.push(GasSperrungNbEvent::ValidationPassed {
                        message_ref: message_ref.clone(),
                    });
                    Ok(events.into())
                } else {
                    let reason = validation_errors.join("; ");
                    events.push(GasSperrungNbEvent::Rejected {
                        reason: reason.clone(),
                    });
                    // APERAK BGM+313 — mandatory per APERAK AHB 1.1 Kap. 2.1.1.
                    // APERAK Frist (Gas Folgeprozess): nächster Werktag 12 Uhr (APERAK AHB 1.1 Kap. 2.3.1).
                    // Note: the business answer window is per-PID, NOT the APERAK sending deadline.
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

            GasSperrungNbCommand::BestaetigueSperrung {
                durchgefuehrt,
                reason,
            } => {
                if !matches!(state, GasSperrungNbState::ValidationPassed(_)) {
                    return Err(WorkflowError::invalid_state(
                        "ValidationPassed",
                        state.label(),
                    ));
                }
                Ok(vec![GasSperrungNbEvent::AusfuehrungBestaetigt {
                    durchgefuehrt,
                    reason,
                }]
                .into())
            }

            GasSperrungNbCommand::TimeoutExpired { deadline_id, label } => {
                if !window_open(&label, lapsed) {
                    return Ok(WorkflowOutput::events(vec![]));
                }
                Ok(vec![GasSperrungNbEvent::DeadlineExpired { deadline_id, label }].into())
            }

            GasSperrungNbCommand::ReceiveStornierung {
                pid,
                sender,
                message_ref,
            } => {
                if !ORDCHG_STORNIERUNG_PIDS.contains(&pid.as_u32()) {
                    return Err(WorkflowError::rejected(format!(
                        "expected a Gas-Stornierung PID (39000), got {pid}",
                    )));
                }
                if state.is_terminal() {
                    return Err(WorkflowError::rejected(format!(
                        "Gas-Stornierung rejected: process is already terminal ({})",
                        state.label()
                    )));
                }
                Ok(vec![GasSperrungNbEvent::StornierungErhalten {
                    pruefidentifikator: pid,
                    sender,
                    message_ref,
                }]
                .into())
            }

            GasSperrungNbCommand::ReceiveMsbAntwort {
                pid,
                is_confirmed,
                message_ref,
            } => {
                if !MSB_ANTWORT_PIDS.contains(&pid.as_u32()) {
                    return Err(WorkflowError::rejected(format!(
                        "expected an gMSB-Antwort PID (19118 or 19119), got {pid}",
                    )));
                }
                Ok(vec![GasSperrungNbEvent::MsbAntwortErhalten {
                    pruefidentifikator: pid,
                    is_confirmed,
                    message_ref,
                }]
                .into())
            }
        }
    }
}

// ── Unit tests ────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use mako_engine::workflow::Workflow;

    fn pid(n: u32) -> Pruefidentifikator {
        Pruefidentifikator::new(n).unwrap()
    }

    fn make_ref(s: &str) -> MessageRef {
        MessageRef::new(s)
    }

    fn malo(s: &str) -> MaLo {
        MaLo::new(s)
    }

    fn mp_id(s: &str) -> MarktpartnerCode {
        MarktpartnerCode::new(s)
    }

    #[test]
    fn receive_sperrauftrag_validation_passed() {
        let state = GasSperrungNbState::New;
        let cmd = GasSperrungNbCommand::ReceiveSperrung {
            document_number: "ORD-1".into(),
            content_digest: "digest".into(),
            pid: pid(17115),
            sender: mp_id("9900000000001"),
            receiver: mp_id("9900357000004"),
            location_id: malo("DE0000000000000000000000000000001"),
            document_date: "20260101".into(),
            message_ref: make_ref("REF001"),
            validation_passed: true,
            validation_errors: vec![],
        };
        let out = GeliGasSperrungNbWorkflow::handle(&state, cmd).unwrap();
        let events = out.events;
        assert_eq!(events.len(), 2);
        assert!(matches!(
            events[0],
            GasSperrungNbEvent::AnweisungErhalten { .. }
        ));
        assert!(matches!(
            events[1],
            GasSperrungNbEvent::ValidationPassed { .. }
        ));
    }

    #[test]
    fn receive_entsperrauftrag_validation_failed() {
        let state = GasSperrungNbState::New;
        let cmd = GasSperrungNbCommand::ReceiveSperrung {
            document_number: "ORD-1".into(),
            content_digest: "digest".into(),
            pid: pid(17117),
            sender: mp_id("9900000000001"),
            receiver: mp_id("9900357000004"),
            location_id: malo("DE0000000000000000000000000000001"),
            document_date: "20260101".into(),
            message_ref: make_ref("REF002"),
            validation_passed: false,
            validation_errors: vec!["AHB rule 5 violated".into()],
        };
        let out = GeliGasSperrungNbWorkflow::handle(&state, cmd).unwrap();
        let events = out.events;
        assert_eq!(events.len(), 2);
        assert!(matches!(
            events[0],
            GasSperrungNbEvent::AnweisungErhalten { .. }
        ));
        assert!(matches!(events[1], GasSperrungNbEvent::Rejected { .. }));
    }

    #[test]
    fn stornierung_accepted_when_pending() {
        let data = GasSperrungNbData {
            document_number: "ORD-1".into(),
            content_digest: "digest".into(),
            receiver: MarktpartnerCode::new("9900357000004"),
            location_id: malo("DE0000000000000000000000000000001"),
            sender: mp_id("9900000000001"),
            document_date: "20260101".into(),
            pruefidentifikator: pid(17115),
        };
        let state = GasSperrungNbState::ValidationPassed(data);
        let cmd = GasSperrungNbCommand::ReceiveStornierung {
            pid: pid(39000),
            sender: mp_id("9900000000001"),
            message_ref: make_ref("STORNO001"),
        };
        let out = GeliGasSperrungNbWorkflow::handle(&state, cmd).unwrap();
        assert!(matches!(
            out.events[0],
            GasSperrungNbEvent::StornierungErhalten { .. }
        ));
    }

    #[test]
    fn timeout_on_active_state_emits_deadline_expired() {
        let data = GasSperrungNbData {
            document_number: "ORD-1".into(),
            content_digest: "digest".into(),
            receiver: MarktpartnerCode::new("9900357000004"),
            location_id: malo("DE0000000000000000000000000000001"),
            sender: mp_id("9900000000001"),
            document_date: "20260101".into(),
            pruefidentifikator: pid(17115),
        };
        let state = GasSperrungNbState::ValidationPassed(data);
        let cmd = GasSperrungNbCommand::TimeoutExpired {
            deadline_id: DeadlineId::new(),
            label: ANTWORT_WINDOW_LABEL.into(),
        };
        let out = GeliGasSperrungNbWorkflow::handle(&state, cmd).unwrap();
        assert!(matches!(
            out.events[0],
            GasSperrungNbEvent::DeadlineExpired { .. }
        ));
    }

    #[test]
    fn apply_state_machine_transitions() {
        let data = GasSperrungNbData {
            document_number: "ORD-1".into(),
            content_digest: "digest".into(),
            receiver: MarktpartnerCode::new("9900357000004"),
            location_id: malo("DE0000000000000000000000000000001"),
            sender: mp_id("9900000000001"),
            document_date: "20260101".into(),
            pruefidentifikator: pid(17115),
        };
        // AnweisungErhalten → ValidationPassed
        let s1 = GasSperrungNbState::AnweisungErhalten(data.clone());
        let s2 = GeliGasSperrungNbWorkflow::apply(
            s1,
            &GasSperrungNbEvent::ValidationPassed {
                message_ref: make_ref("REF001"),
            },
        );
        assert!(matches!(s2, GasSperrungNbState::ValidationPassed(_)));

        // ValidationPassed → Ausgefuehrt
        let s3 = GeliGasSperrungNbWorkflow::apply(
            s2,
            &GasSperrungNbEvent::AusfuehrungBestaetigt {
                durchgefuehrt: true,
                reason: None,
            },
        );
        assert!(matches!(s3, GasSperrungNbState::Ausgefuehrt(_)));
    }

    #[test]
    fn verlauf_states_the_inbound_orders_and_the_aperak_313() {
        let out = GeliGasSperrungNbWorkflow::handle(
            &GasSperrungNbState::New,
            GasSperrungNbCommand::ReceiveSperrung {
                document_number: "ORD-1".into(),
                content_digest: "digest".into(),
                pid: pid(17115),
                sender: mp_id("9900000000001"),
                receiver: mp_id("9900357000004"),
                location_id: malo("51238696012"),
                document_date: "20260101".into(),
                message_ref: make_ref("REF001"),
                validation_passed: false,
                validation_errors: vec!["bad".to_owned()],
            },
        )
        .unwrap();
        assert_eq!(
            out.events[0].verlauf(),
            Some(Verlauf {
                richtung: Richtung::Eingang,
                pid: Some(17_115),
                message_ref: Some("REF001".to_owned()),
            })
        );
        assert_eq!(out.outbox.len(), 1, "the APERAK 313");
        assert_eq!(
            out.events[1].verlauf(),
            Some(Verlauf {
                richtung: Richtung::Ausgang,
                pid: None,
                message_ref: None,
            }),
            "the APERAK 313 queued beside the rejection"
        );
        assert_eq!(
            GasSperrungNbEvent::ValidationPassed {
                message_ref: make_ref("REF001"),
            }
            .verlauf(),
            None,
            "Gas sends no Anerkennungsmeldung"
        );
    }
}
