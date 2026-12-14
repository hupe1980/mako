//! GPKE Anfrage Daten der individuellen Bestellung — UTILMD Strom PID 55555
//! (GPKE Teil 4, BK6-22-024 Anlage 1d).
//!
//! PID 55555 is the message a **Berechtigter** — NB, LF or a weiterer MSB —
//! sends to the **verantwortlicher MSB**, and it opens two different
//! Use-Cases of GPKE Teil 4 that share the Prüfidentifikator:
//!
//! | Use-Case | Prozessschritt | 55555 is the … | Answered by | Frist |
//! |---|---|---|---|---|
//! | Bestellung zur Stammdatenänderung (Kap. 1.5.4) | 1 / 3 / 5 | Bestellung einer Änderung | IFTSTA 21047 Bearbeitungsstand | **10 WT** nach dem ÜT |
//! | Stammdatenänderung vom MSB (Kap. 1.4.4) | 2 / 5 / 8 | Rückmeldung auf die Änderung 55553 | IFTSTA 21047 Bearbeitungsstand | **2 WT** nach dem ÜT |
//!
//! In UTILMD Strom AHB 2.2 chapter 9.3.8, pp. 571, 578, BGM+E03 replies to the
//! original 55553 IDE in SG6 RFF+TN. BGM+Z88 opens an independent clearing request.

use mako_engine::envelope::{Richtung, Verlauf};
use mako_engine::{
    deadline::Deadline,
    error::WorkflowError,
    ids::DeadlineId,
    types::{MaLo, MarktpartnerCode, MessageRef, Pruefidentifikator},
    workflow::{CommandPayload, EventPayload, Workflow, WorkflowOutput},
};

// ── PID set ───────────────────────────────────────────────────────────────────

/// The single UTILMD PID handled by [`GpkeAnfrageBestellungWorkflow`].
///
/// 55555 = "Anfrage Daten der individuellen Bestellung" (LFN → NB, GPKE Teil 4).
pub const ANFRAGE_PID: Pruefidentifikator = Pruefidentifikator::const_new(55555);

/// Stable workflow name used as `WorkflowId.name` in the process registry.
pub const WORKFLOW_NAME: &str = "gpke-anfrage-bestellung";

/// Deadline label for the MSB's Bearbeitungsstand window on an inbound 55555.
///
/// **2 Werktage** — the tighter of the two windows the Prüfidentifikator
/// carries (GPKE Teil 4 Kap. 1.4.4 Prozessschritte 3 / 6 / 9; the Bestellung
/// variant in Kap. 1.5.4 has 10). See the module header for why the tighter one
/// is the one a PID-keyed table may publish.
///
/// Register a `Deadline` with this label immediately after `ValidationPassed`:
///
/// ```text
/// let due = mako_fristen::antwort::antwort_deadline(pid, received_at)
///     .expect("a PID with a published Antwortfrist");
/// let dl = Deadline::new(stream_id, …, ANFRAGE_WINDOW_LABEL, due);
/// deadline_store.register(&dl).await?;
/// ```
pub const ANFRAGE_WINDOW_LABEL: &str = "gpke-anfrage-bestellung-antwort";

// ── Domain events ─────────────────────────────────────────────────────────────

/// Events emitted by the GPKE Anfrage-Daten-der-individuellen-Bestellung workflow.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "type", content = "data")]
pub enum AnfrageBestellungEvent {
    /// The reviewed individual-order data sent to the addressed counterparty.
    Issued(crate::abrechnungsdaten::IssuedTransaction),
    /// UTILMD PID 55555 received and accepted for processing.
    AnfrageErhalten {
        /// Must be 55555.
        pruefidentifikator: Pruefidentifikator,
        /// GLN of the querying Lieferant (LFN).
        sender: MarktpartnerCode,
        /// GLN of the Netzbetreiber receiving the query.
        receiver: MarktpartnerCode,
        /// Vorgangsnummer from `SG4 IDE+24` DE 7402 — which order is being queried.
        vorgang_id: MaLo,
        /// `STS` DE 9015 qualifier from the message (`"E07"` or `"E08"`).
        bearbeitungsstatus: String,
        /// EDIFACT document date from `DTM+137` (`YYYYMMDD`).
        document_date: String,
        /// EDIFACT message reference (UNH 0062).
        message_ref: MessageRef,
    },
    /// AHB profile validation passed — no rule violations.
    ValidationPassed {
        /// Reference of the validated message.
        message_ref: MessageRef,
    },
    /// AHB profile validation failed — the Anfrage is rejected.
    ValidationFailed {
        /// Human-readable list of validation error strings.
        errors: Vec<String>,
    },
    /// NB dispatched a response to the Anfrage (data provided or rejection).
    ResponseDispatched {
        /// `true` = data was provided; `false` = request rejected.
        data_provided: bool,
        /// Reason for rejection (only set when `data_provided = false`).
        reason: Option<String>,
    },
    /// The Bearbeitungsstand window lapsed without a response.
    DeadlineExpired {
        /// Unique ID of the expired deadline.
        deadline_id: DeadlineId,
        /// Label of the expired deadline.
        label: Box<str>,
    },
}

impl EventPayload for AnfrageBestellungEvent {
    fn event_type(&self) -> &'static str {
        match self {
            Self::Issued(_) => "AnfrageBestellungIssued",
            Self::AnfrageErhalten { .. } => "AnfrageBestellungErhalten",
            Self::ValidationPassed { .. } => "AnfrageBestellungValidationPassed",
            Self::ValidationFailed { .. } => "AnfrageBestellungValidationFailed",
            Self::ResponseDispatched { .. } => "AnfrageBestellungResponseDispatched",
            Self::DeadlineExpired { .. } => "AnfrageBestellungDeadlineExpired",
        }
    }

    fn verlauf(&self) -> Option<Verlauf> {
        match self {
            Self::Issued(original) => Some(Verlauf {
                richtung: Richtung::Ausgang,
                pid: Some(original.pid),
                message_ref: Some(original.vorgangsnummer.clone()),
            }),
            Self::AnfrageErhalten {
                pruefidentifikator,
                message_ref,
                ..
            } => Some(Verlauf {
                richtung: Richtung::Eingang,
                pid: Some(pruefidentifikator.as_u32()),
                message_ref: Some(message_ref.as_str().to_owned()),
            }),
            Self::ResponseDispatched { .. } => Some(Verlauf {
                richtung: Richtung::Ausgang,
                pid: None,
                message_ref: None,
            }),
            Self::ValidationPassed { .. }
            | Self::ValidationFailed { .. }
            | Self::DeadlineExpired { .. } => None,
        }
    }
}

// ── Domain data ───────────────────────────────────────────────────────────────

/// Business data recorded at `AnfrageErhalten` time and carried forward.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct AnfrageData {
    /// Prüfidentifikator — always 55555 at construction time.
    pub pruefidentifikator: Pruefidentifikator,
    /// GLN of the sender (LFN).
    pub sender: MarktpartnerCode,
    /// GLN of the receiver (NB).
    pub receiver: MarktpartnerCode,
    /// Vorgangsnummer from `SG4 IDE+24` DE 7402 identifying the queried order.
    pub vorgang_id: MaLo,
    /// STS DE 9015 Bearbeitungsstatus qualifier (`"E07"` or `"E08"`).
    pub bearbeitungsstatus: String,
    /// EDIFACT document date from `DTM+137`.
    pub document_date: String,
    /// EDIFACT message reference from UNH 0062.
    pub message_ref: MessageRef,
}

// ── Domain state ──────────────────────────────────────────────────────────────

/// Current state of a GPKE "Anfrage Daten der individuellen Bestellung" stream.
///
/// # Lifecycle
///
/// ```text
/// New → Initiated → ValidationPassed → ResponseDispatched (Completed)
///     ↘ ValidationFailed → Rejected
///                        ↘ DeadlineExpired → Rejected
/// ```
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "status", content = "data")]
#[derive(Default)]
pub enum AnfrageBestellungState {
    /// The reviewed individual-order data sent to the addressed counterparty.
    Issued(crate::abrechnungsdaten::IssuedTransaction),
    /// No events yet. Stream exists but process has not started.
    #[default]
    New,
    /// PID 55555 received; AHB validation result not yet recorded.
    Initiated(AnfrageData),
    /// Validation passed; the NB's answer window is running — the 2 or 10
    /// Werktage of GPKE Teil 4 Kap. 1.4.4 / 1.5.4, which
    /// [`mako_fristen::antwort`] resolves from the Prüfidentifikator.
    ValidationPassed(AnfrageData),
    /// NB dispatched a data response. Process complete (accepted or rejected by NB).
    ResponseDispatched(AnfrageData),
    /// Process rejected — validation failure.
    Rejected {
        /// Human-readable reason for diagnostics and audit.
        reason: String,
    },
    /// A window lapsed while the process still waited in `offen`, and no
    /// Festlegung gives that lapse an outcome.
    ///
    /// GPKE Teil 4 Kap. 1.4.4 / 1.5.4 give the NB its answer window and no consequence of missing it. The lapse is a Frist breach for the operator to act on,
    /// not a rejection: every command `offen` accepts is still accepted — a
    /// late answer is still an answer — and the next event moves the process
    /// on from `offen`.
    FristAbgelaufen {
        /// Label of the lapsed window.
        label: String,
        /// The state the process was waiting in.
        offen: Box<AnfrageBestellungState>,
    },
}

/// Whether an Anfrage Daten der individuellen Bestellung still holds its
/// Vorgang: live while the answer is owed, settled once it is dispatched or
/// the Anfrage refused.
impl mako_engine::workflow::OccupiesBusinessKey for AnfrageBestellungState {
    fn occupies_business_key(&self) -> bool {
        match self {
            // A lapsed window leaves the Vorgang open.
            Self::FristAbgelaufen { offen, .. } => offen.occupies_business_key(),
            Self::Issued(_) | Self::Initiated(_) | Self::ValidationPassed(_) => true,
            Self::New | Self::ResponseDispatched(_) | Self::Rejected { .. } => false,
        }
    }
}

impl AnfrageBestellungState {
    /// Stable status string for metrics and projections.
    #[must_use]
    pub fn status_str(&self) -> &'static str {
        match self {
            Self::Issued(_) => "Issued",
            Self::New => "New",
            Self::Initiated(_) => "Initiated",
            Self::ValidationPassed(_) => "ValidationPassed",
            Self::ResponseDispatched(_) => "ResponseDispatched",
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
}

// ── Domain commands ───────────────────────────────────────────────────────────

/// Commands for the GPKE Anfrage-Daten workflow.
///
/// All domain values must be pre-extracted and validated at the transport
/// boundary (AS4 adapter). `Workflow::handle()` is pure — no I/O.
#[derive(Clone)]
#[cfg_attr(feature = "testing", derive(serde::Serialize, serde::Deserialize))]
pub enum AnfrageBestellungCommand {
    /// The reviewed individual-order data sent to the addressed counterparty.
    Issue(Box<mako_engine::payload::CompleteUtilmdPayload>),
    /// Inbound UTILMD PID 55555 received from the AS4 layer.
    ///
    /// The adapter constructs this command after extracting domain fields
    /// from the raw EDIFACT message and invoking AHB profile validation.
    ReceiveAnfrage {
        /// Original SG4 IDE echoed by an E03 reply. A Z88 request stands alone.
        original_transaction: Option<String>,
        /// Must be 55555.
        pid: Pruefidentifikator,
        /// GLN of the sender (LFN initiating the query).
        sender: MarktpartnerCode,
        /// GLN of the receiver (NB).
        receiver: MarktpartnerCode,
        /// Vorgangsnummer from `SG4 IDE+24` DE 7402 — the queried order.
        vorgang_id: MaLo,
        /// STS DE 9015 Bearbeitungsstatus qualifier from the message.
        bearbeitungsstatus: String,
        /// EDIFACT document date from `DTM+137` (`YYYYMMDD`).
        document_date: String,
        /// EDIFACT message reference from UNH 0062.
        message_ref: MessageRef,
        /// `true` if AHB profile validation passed with no errors.
        validation_passed: bool,
        /// Human-readable validation error strings (empty when `validation_passed = true`).
        validation_errors: Vec<String>,
    },
    /// NB dispatches a response — provides the requested data or rejects the query.
    ///
    /// Must be called before the Bearbeitungsstand window lapses — 2 Werktage
    /// nach dem ÜT (GPKE Teil 4 Kap. 1.4.4). The ERP determines whether data is
    /// provided or the request is rejected.
    DispatchResponse {
        /// `true` = NB provides the requested data; `false` = NB rejects.
        data_provided: bool,
        /// Rejection reason — required when `data_provided = false`.
        reason: Option<String>,
    },
    /// The Bearbeitungsstand window fired before a response was dispatched.
    ///
    /// The scheduler constructs this command from `Deadline::label()` matching
    /// [`ANFRAGE_WINDOW_LABEL`]. The workflow records `DeadlineExpired` and
    /// transitions to `Rejected`.
    TimeoutExpired {
        /// Unique ID of the expired deadline.
        deadline_id: DeadlineId,
        /// Label of the expired deadline (must match [`ANFRAGE_WINDOW_LABEL`]).
        label: Box<str>,
    },
}

impl CommandPayload for AnfrageBestellungCommand {}

// ── Workflow ──────────────────────────────────────────────────────────────────

/// GPKE Anfrage Daten der individuellen Bestellung workflow (PID 55555).
///
/// The **verantwortlicher MSB** is the process owner: 55555 arrives from a
/// Berechtigter (NB, LF or a weiterer MSB) and is answered with an IFTSTA
/// 21047 Bearbeitungsstand within 2 Werktage.
///
/// Governed by **BK6-22-024 Anlage 1d**, GPKE Teil 4 Kap. 1.4.4 / 1.5.4.
pub struct GpkeAnfrageBestellungWorkflow;

/// The one guard a fired deadline passes: the answer window is open while the
/// NB still owes its answer (`Initiated`, `ValidationPassed`).
fn window_open(label: &str, state: &AnfrageBestellungState) -> bool {
    label == ANFRAGE_WINDOW_LABEL
        && matches!(
            state,
            AnfrageBestellungState::Initiated(_) | AnfrageBestellungState::ValidationPassed(_)
        )
}

impl Workflow for GpkeAnfrageBestellungWorkflow {
    type State = AnfrageBestellungState;
    type Event = AnfrageBestellungEvent;
    type Command = AnfrageBestellungCommand;

    const DEADLINE_LABELS: &'static [&'static str] = &[ANFRAGE_WINDOW_LABEL];

    /// Deadline compensation: fire `TimeoutExpired` when the Bearbeitungsstand
    /// window lapses without a response having been dispatched.
    ///
    /// Only the waiting states (`Initiated`, `ValidationPassed`) trigger a
    /// `TimeoutExpired` command; every other state absorbs the late-firing
    /// deadline as a no-op.
    fn on_deadline(deadline: &Deadline, state: &Self::State) -> Option<Self::Command> {
        window_open(deadline.label(), state).then(|| AnfrageBestellungCommand::TimeoutExpired {
            deadline_id: deadline.deadline_id(),
            label: deadline.label().into(),
        })
    }

    fn apply(state: Self::State, event: &Self::Event) -> Self::State {
        // A lapsed window leaves the process waiting where it was; the next
        // event moves it on from there.
        let state = match state {
            AnfrageBestellungState::FristAbgelaufen { offen, .. } => *offen,
            other => other,
        };
        match event {
            AnfrageBestellungEvent::Issued(original) => {
                AnfrageBestellungState::Issued(original.clone())
            }
            AnfrageBestellungEvent::AnfrageErhalten {
                pruefidentifikator,
                sender,
                receiver,
                vorgang_id,
                bearbeitungsstatus,
                document_date,
                message_ref,
            } => AnfrageBestellungState::Initiated(AnfrageData {
                pruefidentifikator: *pruefidentifikator,
                sender: sender.clone(),
                receiver: receiver.clone(),
                vorgang_id: vorgang_id.clone(),
                bearbeitungsstatus: bearbeitungsstatus.clone(),
                document_date: document_date.clone(),
                message_ref: message_ref.clone(),
            }),

            AnfrageBestellungEvent::ValidationPassed { .. } => match state {
                AnfrageBestellungState::Initiated(data) => {
                    AnfrageBestellungState::ValidationPassed(data)
                }
                other => other,
            },

            AnfrageBestellungEvent::ValidationFailed { errors } => {
                AnfrageBestellungState::Rejected {
                    reason: errors.join("; "),
                }
            }

            AnfrageBestellungEvent::ResponseDispatched {
                data_provided,
                reason,
            } => match state {
                AnfrageBestellungState::ValidationPassed(data) => {
                    if *data_provided {
                        AnfrageBestellungState::ResponseDispatched(data)
                    } else {
                        AnfrageBestellungState::Rejected {
                            reason: reason
                                .clone()
                                .unwrap_or_else(|| "Anfrage abgelehnt".to_owned()),
                        }
                    }
                }
                other => other,
            },

            AnfrageBestellungEvent::DeadlineExpired { label, .. } => match state {
                AnfrageBestellungState::Initiated(_)
                | AnfrageBestellungState::ValidationPassed(_) => {
                    AnfrageBestellungState::FristAbgelaufen {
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
            AnfrageBestellungCommand::Issue(original) => {
                if !matches!(state, AnfrageBestellungState::New) || original.pid != 55553 {
                    return Err(WorkflowError::rejected(
                        "unexpected original for this process",
                    ));
                }
                let queued = mako_engine::outbox::PendingOutbox::typed(
                    &original.receiver,
                    original.as_ref(),
                );
                Ok(WorkflowOutput::with_outbox(
                    vec![AnfrageBestellungEvent::Issued((*original).into())],
                    vec![queued],
                ))
            }

            AnfrageBestellungCommand::ReceiveAnfrage {
                original_transaction,
                pid,
                sender,
                receiver,
                vorgang_id,
                bearbeitungsstatus,
                document_date,
                message_ref,
                validation_passed,
                validation_errors,
            } => {
                let matches_original = match state {
                    AnfrageBestellungState::New => original_transaction.is_none(),
                    AnfrageBestellungState::Issued(original) => original.matches(
                        pid.as_u32(),
                        sender.as_str(),
                        receiver.as_str(),
                        original_transaction.as_deref(),
                    ),
                    _ => {
                        return Err(WorkflowError::invalid_state(
                            "New or Issued",
                            state.status_str(),
                        ));
                    }
                };
                if !matches_original {
                    return Err(WorkflowError::rejected(
                        "quality document does not match the issued transaction",
                    ));
                }
                if pid != ANFRAGE_PID {
                    return Err(WorkflowError::rejected(format!(
                        "unsupported PID {pid} for GpkeAnfrageBestellungWorkflow \
                         (expected {ANFRAGE_PID})",
                    )));
                }
                let mut events = vec![AnfrageBestellungEvent::AnfrageErhalten {
                    pruefidentifikator: pid,
                    sender,
                    receiver,
                    vorgang_id,
                    bearbeitungsstatus,
                    document_date,
                    message_ref: message_ref.clone(),
                }];
                if validation_passed {
                    events.push(AnfrageBestellungEvent::ValidationPassed { message_ref });
                } else {
                    events.push(AnfrageBestellungEvent::ValidationFailed {
                        errors: validation_errors,
                    });
                }
                Ok(WorkflowOutput::events(events))
            }

            AnfrageBestellungCommand::DispatchResponse {
                data_provided,
                reason,
            } => {
                if !matches!(state, AnfrageBestellungState::ValidationPassed(_)) {
                    return Err(WorkflowError::invalid_state(
                        "ValidationPassed",
                        state.status_str(),
                    ));
                }
                Ok(WorkflowOutput::events(vec![
                    AnfrageBestellungEvent::ResponseDispatched {
                        data_provided,
                        reason,
                    },
                ]))
            }

            AnfrageBestellungCommand::TimeoutExpired { deadline_id, label } => {
                if !window_open(&label, lapsed) {
                    return Ok(WorkflowOutput::events(vec![]));
                }
                Ok(WorkflowOutput::events(vec![
                    AnfrageBestellungEvent::DeadlineExpired { deadline_id, label },
                ]))
            }
        }
    }
}

// ── Unit tests ────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use mako_engine::{
        ids::DeadlineId,
        types::{MaLo, MarktpartnerCode, MessageRef, Pruefidentifikator},
        workflow::{Workflow, WorkflowOutput},
    };

    use super::*;

    fn pid() -> Pruefidentifikator {
        Pruefidentifikator::new(55555).unwrap()
    }
    fn sender() -> MarktpartnerCode {
        MarktpartnerCode::new("4012345000023")
    }
    fn receiver() -> MarktpartnerCode {
        MarktpartnerCode::new("9900357000004")
    }
    fn vorgang_id() -> MaLo {
        MaLo::new("DE0000000000000000000000000012345")
    }
    fn msg_ref() -> MessageRef {
        MessageRef::new("MSG-ANFR-001")
    }

    fn receive_valid() -> AnfrageBestellungCommand {
        AnfrageBestellungCommand::ReceiveAnfrage {
            original_transaction: None,
            pid: pid(),
            sender: sender(),
            receiver: receiver(),
            vorgang_id: vorgang_id(),
            bearbeitungsstatus: "E07".to_owned(),
            document_date: "20250115".to_owned(),
            message_ref: msg_ref(),
            validation_passed: true,
            validation_errors: vec![],
        }
    }

    fn receive_invalid() -> AnfrageBestellungCommand {
        AnfrageBestellungCommand::ReceiveAnfrage {
            original_transaction: None,
            pid: pid(),
            sender: sender(),
            receiver: receiver(),
            vorgang_id: vorgang_id(),
            bearbeitungsstatus: "E08".to_owned(),
            document_date: "20250115".to_owned(),
            message_ref: msg_ref(),
            validation_passed: false,
            validation_errors: vec!["segment BGM missing qualifier E03".to_owned()],
        }
    }

    #[test]
    fn verlauf_states_the_inbound_55555_and_the_dispatched_response() {
        let out =
            GpkeAnfrageBestellungWorkflow::handle(&AnfrageBestellungState::New, receive_valid())
                .unwrap();
        assert_eq!(
            out.events[0].verlauf(),
            Some(Verlauf {
                richtung: Richtung::Eingang,
                pid: Some(55_555),
                message_ref: Some("MSG-ANFR-001".to_owned()),
            })
        );
        assert_eq!(
            out.events[1].verlauf(),
            None,
            "ValidationPassed is no message"
        );
        let response = AnfrageBestellungEvent::ResponseDispatched {
            data_provided: true,
            reason: None,
        };
        assert_eq!(
            response.verlauf(),
            Some(Verlauf {
                richtung: Richtung::Ausgang,
                pid: None,
                message_ref: None,
            })
        );
    }

    // ── ReceiveAnfrage ────────────────────────────────────────────────────

    #[test]
    fn receive_valid_transitions_to_validation_passed() {
        let state = AnfrageBestellungState::New;
        let result = GpkeAnfrageBestellungWorkflow::handle(&state, receive_valid()).unwrap();
        let WorkflowOutput { events, .. } = result;
        assert_eq!(events.len(), 2);
        assert!(matches!(
            events[0],
            AnfrageBestellungEvent::AnfrageErhalten { .. }
        ));
        assert!(matches!(
            events[1],
            AnfrageBestellungEvent::ValidationPassed { .. }
        ));
        // Apply and verify final state.
        let final_state = events
            .iter()
            .fold(state, GpkeAnfrageBestellungWorkflow::apply);
        assert!(matches!(
            final_state,
            AnfrageBestellungState::ValidationPassed(_)
        ));
    }

    #[test]
    fn receive_invalid_transitions_to_rejected() {
        let state = AnfrageBestellungState::New;
        let result = GpkeAnfrageBestellungWorkflow::handle(&state, receive_invalid()).unwrap();
        let WorkflowOutput { events, .. } = result;
        assert_eq!(events.len(), 2);
        assert!(matches!(
            events[0],
            AnfrageBestellungEvent::AnfrageErhalten { .. }
        ));
        assert!(matches!(
            events[1],
            AnfrageBestellungEvent::ValidationFailed { .. }
        ));
        let final_state = events
            .iter()
            .fold(state, GpkeAnfrageBestellungWorkflow::apply);
        assert!(matches!(
            final_state,
            AnfrageBestellungState::Rejected { .. }
        ));
    }

    #[test]
    fn receive_wrong_pid_is_rejected() {
        let bad_pid = Pruefidentifikator::new(55001).unwrap();
        let cmd = AnfrageBestellungCommand::ReceiveAnfrage {
            original_transaction: None,
            pid: bad_pid,
            sender: sender(),
            receiver: receiver(),
            vorgang_id: vorgang_id(),
            bearbeitungsstatus: "E07".to_owned(),
            document_date: "20250115".to_owned(),
            message_ref: msg_ref(),
            validation_passed: true,
            validation_errors: vec![],
        };
        let err =
            GpkeAnfrageBestellungWorkflow::handle(&AnfrageBestellungState::New, cmd).unwrap_err();
        assert!(err.to_string().contains("55001"));
    }

    #[test]
    fn receive_in_non_new_state_is_invalid_state_error() {
        // Put state into Initiated first.
        let init_state = AnfrageBestellungState::New;
        let WorkflowOutput { events, .. } =
            GpkeAnfrageBestellungWorkflow::handle(&init_state, receive_valid()).unwrap();
        let initiated = events
            .iter()
            .fold(init_state, GpkeAnfrageBestellungWorkflow::apply);
        // Trying to receive again must fail with invalid_state.
        let err = GpkeAnfrageBestellungWorkflow::handle(&initiated, receive_valid()).unwrap_err();
        assert!(err.to_string().contains("New"));
    }

    // ── DispatchResponse ──────────────────────────────────────────────────

    fn make_validation_passed_state() -> AnfrageBestellungState {
        let WorkflowOutput { events, .. } =
            GpkeAnfrageBestellungWorkflow::handle(&AnfrageBestellungState::New, receive_valid())
                .unwrap();
        events.iter().fold(
            AnfrageBestellungState::New,
            GpkeAnfrageBestellungWorkflow::apply,
        )
    }

    #[test]
    fn dispatch_data_provided_transitions_to_response_dispatched() {
        let state = make_validation_passed_state();
        let cmd = AnfrageBestellungCommand::DispatchResponse {
            data_provided: true,
            reason: None,
        };
        let WorkflowOutput { events, .. } =
            GpkeAnfrageBestellungWorkflow::handle(&state, cmd).unwrap();
        assert_eq!(events.len(), 1);
        assert!(matches!(
            events[0],
            AnfrageBestellungEvent::ResponseDispatched {
                data_provided: true,
                ..
            }
        ));
        let final_state = events
            .iter()
            .fold(state, GpkeAnfrageBestellungWorkflow::apply);
        assert!(matches!(
            final_state,
            AnfrageBestellungState::ResponseDispatched(_)
        ));
    }

    #[test]
    fn dispatch_rejection_transitions_to_rejected() {
        let state = make_validation_passed_state();
        let cmd = AnfrageBestellungCommand::DispatchResponse {
            data_provided: false,
            reason: Some("Vorgang nicht gefunden".to_owned()),
        };
        let WorkflowOutput { events, .. } =
            GpkeAnfrageBestellungWorkflow::handle(&state, cmd).unwrap();
        assert_eq!(events.len(), 1);
        assert!(matches!(
            events[0],
            AnfrageBestellungEvent::ResponseDispatched {
                data_provided: false,
                ..
            }
        ));
        let final_state = events
            .iter()
            .fold(state, GpkeAnfrageBestellungWorkflow::apply);
        assert!(matches!(
            final_state,
            AnfrageBestellungState::Rejected { .. }
        ));
    }

    #[test]
    fn dispatch_response_from_wrong_state_returns_error() {
        // Must be in ValidationPassed — Initiated is not enough.
        let initiated = {
            let WorkflowOutput { events, .. } = GpkeAnfrageBestellungWorkflow::handle(
                &AnfrageBestellungState::New,
                receive_invalid(),
            )
            .unwrap();
            events.iter().fold(
                AnfrageBestellungState::New,
                GpkeAnfrageBestellungWorkflow::apply,
            )
        };
        // State is Rejected (validation failed) — DispatchResponse must fail.
        let err = GpkeAnfrageBestellungWorkflow::handle(
            &initiated,
            AnfrageBestellungCommand::DispatchResponse {
                data_provided: true,
                reason: None,
            },
        )
        .unwrap_err();
        assert!(err.to_string().contains("ValidationPassed"));
    }

    // ── TimeoutExpired ────────────────────────────────────────────────────

    /// The NB's own window lapsing is a Frist breach, not a rejection: GPKE
    /// Teil 4 gives the lapse no outcome, and the answer is still owed.
    #[test]
    fn timeout_in_validation_passed_leaves_the_answer_owed() {
        let state = make_validation_passed_state();
        let cmd = AnfrageBestellungCommand::TimeoutExpired {
            deadline_id: DeadlineId::new(),
            label: ANFRAGE_WINDOW_LABEL.into(),
        };
        let WorkflowOutput { events, .. } =
            GpkeAnfrageBestellungWorkflow::handle(&state, cmd).unwrap();
        assert_eq!(events.len(), 1);
        assert!(matches!(
            events[0],
            AnfrageBestellungEvent::DeadlineExpired { .. }
        ));
        let final_state = events
            .iter()
            .fold(state, GpkeAnfrageBestellungWorkflow::apply);
        assert!(matches!(
            final_state,
            AnfrageBestellungState::FristAbgelaufen { ref label, .. } if label == ANFRAGE_WINDOW_LABEL
        ));
        let late = GpkeAnfrageBestellungWorkflow::handle(
            &final_state,
            AnfrageBestellungCommand::DispatchResponse {
                data_provided: true,
                reason: None,
            },
        )
        .expect("a late answer still goes out");
        let answered = late
            .events
            .iter()
            .fold(final_state, GpkeAnfrageBestellungWorkflow::apply);
        assert!(matches!(
            answered,
            AnfrageBestellungState::ResponseDispatched(_)
        ));
    }

    #[test]
    fn timeout_in_terminal_state_is_noop() {
        // ResponseDispatched is terminal — TimeoutExpired must produce no events.
        let dispatched = {
            let state = make_validation_passed_state();
            let WorkflowOutput { events, .. } = GpkeAnfrageBestellungWorkflow::handle(
                &state,
                AnfrageBestellungCommand::DispatchResponse {
                    data_provided: true,
                    reason: None,
                },
            )
            .unwrap();
            events
                .iter()
                .fold(state, GpkeAnfrageBestellungWorkflow::apply)
        };
        let cmd = AnfrageBestellungCommand::TimeoutExpired {
            deadline_id: DeadlineId::new(),
            label: ANFRAGE_WINDOW_LABEL.into(),
        };
        let WorkflowOutput { events, .. } =
            GpkeAnfrageBestellungWorkflow::handle(&dispatched, cmd).unwrap();
        assert!(events.is_empty(), "no events emitted in terminal state");
    }

    // ── on_deadline ───────────────────────────────────────────────────────

    #[test]
    fn on_deadline_fires_for_initiated_and_validation_passed() {
        use mako_engine::deadline::Deadline;
        use mako_engine::ids::{ProcessId, StreamId, TenantId};
        use mako_engine::version::WorkflowId;
        use time::OffsetDateTime;

        let stream_id = StreamId::new("test-stream-anfrage-001");
        let due = OffsetDateTime::now_utc();
        let dl = Deadline::new(
            stream_id,
            ProcessId::new(),
            TenantId::from_tenant("9900357000004"),
            WorkflowId::new(WORKFLOW_NAME, "FV2025-10-01"),
            ANFRAGE_WINDOW_LABEL,
            due,
        );

        // Initiated state → should produce TimeoutExpired command.
        let initiated = {
            // receive_invalid() would go to Rejected — instead build Initiated
            // directly by applying only the AnfrageErhalten event (no ValidationPassed/Failed).
            let e0 = AnfrageBestellungEvent::AnfrageErhalten {
                pruefidentifikator: pid(),
                sender: sender(),
                receiver: receiver(),
                vorgang_id: vorgang_id(),
                bearbeitungsstatus: "E07".to_owned(),
                document_date: "20250115".to_owned(),
                message_ref: msg_ref(),
            };
            GpkeAnfrageBestellungWorkflow::apply(AnfrageBestellungState::New, &e0)
        };
        assert!(
            GpkeAnfrageBestellungWorkflow::on_deadline(&dl, &initiated).is_some(),
            "Initiated state must trigger TimeoutExpired"
        );

        // ValidationPassed → should also fire.
        let vp = make_validation_passed_state();
        assert!(
            GpkeAnfrageBestellungWorkflow::on_deadline(&dl, &vp).is_some(),
            "ValidationPassed state must trigger TimeoutExpired"
        );

        // ResponseDispatched (terminal) → must not fire.
        let WorkflowOutput { events, .. } = GpkeAnfrageBestellungWorkflow::handle(
            &vp,
            AnfrageBestellungCommand::DispatchResponse {
                data_provided: true,
                reason: None,
            },
        )
        .unwrap();
        let dispatched = events.iter().fold(
            make_validation_passed_state(),
            GpkeAnfrageBestellungWorkflow::apply,
        );
        assert!(
            GpkeAnfrageBestellungWorkflow::on_deadline(&dl, &dispatched).is_none(),
            "terminal state must not fire deadline"
        );
    }
}
