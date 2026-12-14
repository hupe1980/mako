//! GPKE **Ankündigung Zuordnung LF** — the NB assigns a supplier to an
//! *erzeugende* Marktlokation or Tranche.
//!
//! Not a post-switch notification. Every erzeugende Marktlokation and every
//! Tranche must be assigned to exactly one Bilanzkreis at every instant; when
//! it is not, the NB restores the 100 % assignment by assigning a supplier and
//! announcing it with a UTILMD **55607**. The LFN answers **55608**
//! (Bestätigung) or **55609** (Ablehnung), and the Zustimmung names the
//! Bilanzkreis the generation will be balanced in.
//!
//! This module implements the **receiving-party perspective** (LFN). In Fälle 1
//! and 2 the LFN is the „LF des Unternehmens Netzbetreiber"; in Fälle 3 and 4
//! it is a supplier the NB identified in bilateral clarification.
//!
//! # Prüfidentifikatoren
//!
//! ## Inbound (NB → LFN)
//!
//! | PID   | Process name (AHB)                                       | Direction |
//! |-------|----------------------------------------------------------|-----------|
//! | 55607 | Ankündigung Zuordnung / Zuordnung des LF zur MaLo/Tranche | NB → LFN  |
//!
//! ## Outbound (LFN → NB)
//!
//! | PID   | Process name (AHB)                                | Derived from   |
//! |-------|---------------------------------------------------|----------------|
//! | 55608 | Bestätigung Zuordnung des LF zur MaLo/Tranche      | 55607 accepted |
//! | 55609 | Ablehnung Zuordnung des LF zur MaLo/Tranche        | 55607 rejected |
//!
//! # Four Anwendungsfälle, four EBDs
//!
//! | Fall | Anwendungsfall | EBD |
//! |---|---|---|
//! | 1 | EEG-MaLo **ohne** DV-Pflicht bzw. KWKG-MaLo ohne DV-Pflicht | `E_0603` |
//! | 2 | EEG-MaLo **mit** DV-Pflicht | `E_0604` |
//! | 3 | KWKG-MaLo mit DV-Pflicht bzw. Nicht-EEG-/Nicht-KWKG-MaLo, nicht-tranchiert | `E_0605` |
//! | 4 | dieselben Fälle, tranchiert abgebildet (einmal je Tranche) | `E_0606` |
//!
//! All four are single-Prüfschritt trees — `A01` Zustimmung, `A99` Ablehnung
//! („Sonstiges", Erläuterung mandatory). [`mako_pruefung::lf::zuordnung`] walks
//! them; the substance of the answer is the Bilanzkreis, not the code.
//!
//! # Silence is consent
//!
//! Prozessschritt 3 of all four Sequenzdiagramme is „Zuordnung des LFN zur
//! Marktlokation bzw. Tranche **aufgrund fehlender Antwort**": past the window
//! the NB assigns the supplier anyway, using whichever Bilanzkreis the supplier
//! last communicated over the SD „Übermittlung von Informationen" (GPKE Teil 4).
//! An unanswered 55607 therefore does not lapse — it lands generation in the
//! supplier's own balancing circle unexamined.
//!
//! The window is **15:00 Uhr am Übertragungstag** when the Zuordnungsbeginn is
//! in the future, and 15:00 Uhr des 1. WT nach dem ÜT when it is not;
//! the original 55607 receipt and its DTM+92 select the branch.
//!
//! [`mako_pruefung::lf::zuordnung`]: https://docs.rs/mako-pruefung
//!
//! # Regulatory basis
//!
//! - **BNetzA BK6-24-174** — GPKE Teil 2 Kap. 2.4 „Herstellung einer 100 %
//!   LF-Zuordnung zu einer erzeugenden Marktlokation", SD Fälle 1–4
//! - **EDI@Energy EBD 4.3** Kap. 6.50–6.53 — `E_0603`–`E_0606`
//! - **UTILMD AHB Strom 2.1/2.2** — message layout
//! - **APERAK AHB 1.1 Kap. 2.4.1** — the separate technical acknowledgement,
//!   45 minutes on every day but Samstag (Sonntag 12:00 for a Saturday arrival)

use mako_engine::envelope::{Antwortcode, Richtung, Verlauf};
use mako_engine::types::Pruefidentifikator;
use mako_engine::{
    deadline::Deadline,
    error::WorkflowError,
    ids::DeadlineId,
    outbox::PendingOutbox,
    types::{MaLo, MarktpartnerCode, MessageRef},
    workflow::{CommandPayload, EventPayload, Workflow, WorkflowOutput},
};

// ── PID set ───────────────────────────────────────────────────────────────────

/// The LF receives 55607 and answers it with 55608 or 55609.
pub const ANKUENDIGUNG_ZUORDNUNG_PIDS: &[u32] = &[55607];

/// Stable workflow name for process routing.
pub const WORKFLOW_NAME: &str = "gpke-ankuendigung-zuordnung-lf";

/// The 15:00 answer window selected by the original receipt and DTM+92,
/// GPKE Teil 2 chapters 2.4.2.2–5, step 2, pp. 42–52.
pub const ANKUENDIGUNG_ZUORDNUNG_ANTWORT_WINDOW_LABEL: &str =
    "gpke-ankuendigung-zuordnung-lf-antwortfrist";

// ── Domain events ─────────────────────────────────────────────────────────────

/// Events emitted by the GPKE Ankündigung Zuordnung LF workflow.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "type", content = "data")]
pub enum AnkuendigungZuordnungLfEvent {
    /// PID 55607 Ankündigung Zuordnung LF received from the NB.
    AnkuendigungErhalten {
        /// Marktlokation EIC code.
        location_id: MaLo,
        /// GLN of the sending NB.
        sender: MarktpartnerCode,
        /// GLN of the receiving LF.
        receiver: MarktpartnerCode,
        /// EDIFACT document date (`YYYYMMDD`).
        document_date: String,
        /// Announced assignment date (`YYYYMMDD`).
        process_date: String,
        /// DTM+93 and its STS+7 end reason for a bounded assignment.
        fixed_term: Option<mako_engine::lf_vorgang::FixedSupplyTerm>,
        /// 15:00 cutoff selected from the actual receipt and the announced start.
        #[serde(default, with = "time::serde::rfc3339::option")]
        answer_due: Option<time::OffsetDateTime>,
        /// EDIFACT message reference.
        message_ref: MessageRef,
        /// BDEW Prüfidentifikator (55607).
        pruefidentifikator: Pruefidentifikator,
        /// `SG4 IDE+24` DE 7402 — carried into the answer's `SG4 RFF+TN`.
        vorgangsnummer: Option<String>,
        /// `SG4 STS+7` Transaktionsgrund and Ergänzung — restated on the answer.
        #[serde(default)]
        transaktionsgrund: Option<String>,
        /// `SG4 STS+7` DE 9013 element 3.
        #[serde(default)]
        transaktionsgrund_ergaenzung: Option<String>,
    },
    /// EDIFACT message passed profile validation.
    ValidationPassed {
        /// Reference of the validated message.
        message_ref: MessageRef,
    },
    /// Outbound response (55608 or 55609) dispatched to the NB.
    AntwortGesendet {
        /// Response PID actually dispatched.
        response_pid: Pruefidentifikator,
        /// `true` = Bestätigung, `false` = Ablehnung — read from the
        /// Antwortcode's published Cluster, never supplied separately.
        accepted: bool,
        /// The answer as sent, kept for the audit trail.
        antwort: crate::lf_antwort::LfAntwort,
    },
    /// The NB's step-3 assignment reached the LFN.
    AssignmentReceived {
        /// Reference of the BGM+Z89 message.
        message_ref: MessageRef,
        /// Announcing NB.
        sender: MarktpartnerCode,
        /// Addressed LFN.
        receiver: MarktpartnerCode,
    },
    /// Supply location assignment acknowledged — process complete.
    Zugeordnet,
    /// Process rejected due to validation failure or deadline expiry.
    Rejected {
        /// Human-readable reason.
        reason: String,
    },
    /// A registered deadline expired.
    DeadlineExpired {
        /// Unique deadline ID.
        deadline_id: DeadlineId,
        /// Deadline label.
        label: Box<str>,
    },
}

impl EventPayload for AnkuendigungZuordnungLfEvent {
    fn event_type(&self) -> &'static str {
        match self {
            Self::AnkuendigungErhalten { .. } => "AnkuendigungZuordnungLfAnkuendigungErhalten",
            Self::ValidationPassed { .. } => "AnkuendigungZuordnungLfValidationPassed",
            Self::AntwortGesendet { .. } => "AnkuendigungZuordnungLfAntwortGesendet",
            Self::AssignmentReceived { .. } => "GenerationSupplierAssignmentReceived",
            Self::Zugeordnet => "AnkuendigungZuordnungLfZugeordnet",
            Self::Rejected { .. } => "AnkuendigungZuordnungLfRejected",
            Self::DeadlineExpired { .. } => "AnkuendigungZuordnungLfDeadlineExpired",
        }
    }

    fn verlauf(&self) -> Option<Verlauf> {
        match self {
            Self::AnkuendigungErhalten {
                pruefidentifikator,
                message_ref,
                ..
            } => Some(Verlauf {
                richtung: Richtung::Eingang,
                pid: Some(pruefidentifikator.as_u32()),
                message_ref: Some(message_ref.as_str().to_owned()),
            }),
            Self::AntwortGesendet { response_pid, .. } => Some(Verlauf {
                richtung: Richtung::Ausgang,
                pid: Some(response_pid.as_u32()),
                message_ref: None,
            }),
            Self::AssignmentReceived { message_ref, .. } => Some(Verlauf {
                richtung: Richtung::Eingang,
                pid: Some(55_607),
                message_ref: Some(message_ref.as_str().to_owned()),
            }),
            Self::Zugeordnet | Self::DeadlineExpired { .. } => None,
            // `ValidationPassed` is emitted only beside the APERAK 312
            // Anerkennungsmeldung `handle` queues for it, `Rejected` only beside
            // the APERAK 313 Verarbeitbarkeitsfehlermeldung; an APERAK carries
            // no Prüfidentifikator.
            Self::ValidationPassed { .. } | Self::Rejected { .. } => Some(Verlauf {
                richtung: Richtung::Ausgang,
                pid: None,
                message_ref: None,
            }),
        }
    }

    fn antwort(&self) -> Option<Antwortcode> {
        match self {
            Self::AntwortGesendet { antwort, .. } => Some(antwort.antwortcode()),
            _ => None,
        }
    }
}

// ── Domain state ──────────────────────────────────────────────────────────────

/// Business data captured at `AnkuendigungErhalten` time.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct AnkuendigungZuordnungLfData {
    /// EIC/MaLo code.
    pub location_id: MaLo,
    /// GLN of the NB who sent the assignment announcement.
    pub sender: MarktpartnerCode,
    /// GLN of the new LF (LFN).
    pub receiver: MarktpartnerCode,
    /// EDIFACT document date (`YYYYMMDD`).
    pub document_date: String,
    /// Announced assignment date (`YYYYMMDD`).
    pub process_date: String,
    /// Original end and reason restated on a 55608.
    pub fixed_term: Option<mako_engine::lf_vorgang::FixedSupplyTerm>,
    /// Original answer cutoff, also the earliest step-3 receipt.
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub answer_due: Option<time::OffsetDateTime>,
    /// BDEW Prüfidentifikator (55607).
    pub pruefidentifikator: Pruefidentifikator,
    /// `SG4 IDE+24` DE 7402 of the **request**.
    ///
    /// Retained because the answer must carry it back in `SG4 RFF+TN`
    /// („Referenz Vorgangsnummer (aus Anfragenachricht)", Muss on every
    /// Antwortnachricht). It is never reused as the answer's own `IDE+24`.
    pub vorgangsnummer: Option<String>,
    /// `SG4 STS+7` DE 9013 of the request — `E03` and the Ergänzung
    /// `ZW8`/`ZW9`/`ZX0`/`ZX1`, which 55608 and 55609 restate (UTILMD AHB
    /// Strom 2.2, Muss on both columns).
    #[serde(default)]
    pub transaktionsgrund: Option<String>,
    /// `SG4 STS+7` DE 9013 element 3 of the request.
    #[serde(default)]
    pub transaktionsgrund_ergaenzung: Option<String>,
}

/// State of a GPKE Ankündigung Zuordnung LF process.
///
/// # Lifecycle
///
/// ```text
/// New → Eingegangen → ValidationPassed → AntwortGesendet → Zugeordnet
///                                       ↘ Rejected
///     ↘ Rejected (failed validation)
/// ```
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "status", content = "data")]
#[derive(Default)]
pub enum AnkuendigungZuordnungLfState {
    /// No events yet.
    #[default]
    New,
    /// Ankündigung received; AHB validation pending.
    Eingegangen(AnkuendigungZuordnungLfData),
    /// Validation passed; response not yet sent.
    ValidationPassed(AnkuendigungZuordnungLfData),
    /// Response dispatched; awaiting assignment confirmation.
    AntwortGesendet {
        /// Data from the Ankündigung.
        data: AnkuendigungZuordnungLfData,
        /// Response PID sent (55608 or 55609).
        response_pid: Pruefidentifikator,
    },
    /// Assignment acknowledged — process complete.
    Zugeordnet(AnkuendigungZuordnungLfData),
    /// Process rejected.
    Rejected {
        /// Human-readable reason.
        reason: String,
    },
    /// A window lapsed while the process still waited in `offen`, and no
    /// Festlegung gives that lapse an outcome.
    ///
    /// GPKE Teil 2 Kap. 2.4.2 Prozessschritt 3 has the NB assign the LFN „aufgrund fehlender Antwort" when the LFN does not answer in time — an act of the NB, which reaches this process as the NB's own message, so the lapse itself decides nothing here. The lapse is a Frist breach for the operator to act on,
    /// not a rejection: every command `offen` accepts is still accepted — a
    /// late answer is still an answer — and the next event moves the process
    /// on from `offen`.
    FristAbgelaufen {
        /// Label of the lapsed window.
        label: String,
        /// The state the process was waiting in.
        offen: Box<AnkuendigungZuordnungLfState>,
    },
}

/// Whether a received Ankündigung der Zuordnung still holds its Marktlokation against a new one.
///
/// Live while the answer is owed or the accepted Vorgang awaits its
/// Zuordnung; settled once refused or assigned. A settled process must not
/// take the next 55607 for the same Marktlokation — its receive command
/// refuses anything but `New`.
impl mako_engine::workflow::OccupiesBusinessKey for AnkuendigungZuordnungLfState {
    fn occupies_business_key(&self) -> bool {
        match self {
            // A lapsed window leaves the Vorgang open.
            Self::FristAbgelaufen { offen, .. } => offen.occupies_business_key(),
            Self::Eingegangen(_) | Self::ValidationPassed(_) | Self::AntwortGesendet { .. } => true,
            Self::New | Self::Zugeordnet(_) | Self::Rejected { .. } => false,
        }
    }
}

impl AnkuendigungZuordnungLfState {
    /// Stable string label for the current variant.
    #[must_use]
    pub fn label(&self) -> &'static str {
        match self {
            Self::New => "New",
            Self::Eingegangen(_) => "Eingegangen",
            Self::ValidationPassed(_) => "ValidationPassed",
            Self::AntwortGesendet { .. } => "AntwortGesendet",
            Self::Zugeordnet(_) => "Zugeordnet",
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

    /// Return `Some(&AnkuendigungZuordnungLfData)` if the process has been initiated.
    #[must_use]
    pub fn data(&self) -> Option<&AnkuendigungZuordnungLfData> {
        match self {
            Self::FristAbgelaufen { offen, .. } => offen.data(),
            Self::Eingegangen(d) | Self::ValidationPassed(d) | Self::Zugeordnet(d) => Some(d),
            Self::AntwortGesendet { data, .. } => Some(data),
            Self::New | Self::Rejected { .. } => None,
        }
    }
}

// ── Domain commands ───────────────────────────────────────────────────────────

/// Commands for the GPKE Ankündigung Zuordnung LF workflow.
#[derive(Clone)]
#[cfg_attr(feature = "testing", derive(serde::Serialize, serde::Deserialize))]
pub enum AnkuendigungZuordnungLfCommand {
    /// Inbound UTILMD PID 55607 Ankündigung received from the NB.
    ReceiveAnkuendigung {
        /// BDEW Prüfidentifikator (55607).
        pid: Pruefidentifikator,
        /// GLN of the NB.
        sender: MarktpartnerCode,
        /// GLN of the LFN.
        receiver: MarktpartnerCode,
        /// Marktlokation EIC code.
        location_id: MaLo,
        /// EDIFACT document date (`YYYYMMDD`).
        document_date: String,
        /// Announced assignment date (`YYYYMMDD`).
        process_date: String,
        /// DTM+93 and its STS+7 end reason for a bounded assignment.
        fixed_term: Option<mako_engine::lf_vorgang::FixedSupplyTerm>,
        /// 15:00 cutoff selected from the actual receipt and the announced start.
        answer_due: Option<time::OffsetDateTime>,
        /// EDIFACT message reference.
        message_ref: MessageRef,
        /// The `SG4` facts the trees branch on, forwarded to `processd` on
        /// the `de.mako.engine.process.initiated` notification.
        vorgang: Box<crate::lf_antwort::LfVorgangsdaten>,
        /// `true` if validation returned no errors.
        validation_passed: bool,
        /// Validation error strings.
        validation_errors: Vec<String>,
    },
    /// A step-3 BGM+Z89 correlated to the original announcement, UTILMD AHB Strom 2.2 pp. 145, 151.
    ReceiveAssignment {
        /// Original announcement's IDE+24.
        original: MessageRef,
        /// The received step-3 message.
        message_ref: MessageRef,
        /// Date restated in the assignment.
        start: String,
        /// End and reason restated in the assignment.
        fixed_term: Option<mako_engine::lf_vorgang::FixedSupplyTerm>,
        /// Actual transmission receipt for the subsequent assignment.
        received_at: time::OffsetDateTime,
        /// Case restated in the assignment.
        case: String,
    },
    /// Send the outbound UTILMD response (55608 = Bestätigung, 55609 = Ablehnung).
    ///
    /// Due at 15:00 on the day selected by the original receipt and Zuordnungsbeginn.
    SendAntwort {
        /// The resolved answer: Antwortcode, its EBD, and the Cluster that
        /// selects the response PID.
        antwort: crate::lf_antwort::LfAntwort,
    },
    /// Confirm that the assignment has been acknowledged and the process is complete.
    ZuordnungBestaetigen,
    /// A registered deadline fired; close the process.
    TimeoutExpired {
        /// Unique deadline ID.
        deadline_id: DeadlineId,
        /// Deadline label.
        label: Box<str>,
    },
}

impl CommandPayload for AnkuendigungZuordnungLfCommand {}

// ── Workflow ──────────────────────────────────────────────────────────────────

/// GPKE Ankündigung Zuordnung LF workflow (PID 55607 inbound, 55608/55609 outbound).
///
/// The NB sends a UTILMD 55607 "Ankündigung Zuordnung LF" to the new Lieferant
/// (LFN) after a Lieferantenwechsel or Neuanlage has been processed. The LFN
/// answers by the deadline determined by its actual receipt and the Zuordnungsbeginn.
///
/// Spawn via [`mako_engine::process::Process`]:
/// ```rust,ignore
/// let process = ctx.spawn::<GpkeAnkuendigungZuordnungLfWorkflow>(
///     tenant_id,
///     WorkflowId::new("gpke-ankuendigung-zuordnung-lf", "FV2025-10-01"),
/// );
/// ```
pub struct GpkeAnkuendigungZuordnungLfWorkflow;

/// The one guard a fired deadline passes: is the window `label` names still
/// open in `state`?
///
/// The answer window is open while the LFN still owes its answer to the
/// Ankündigung (`Eingegangen`, `ValidationPassed`).
fn window_open(label: &str, state: &AnkuendigungZuordnungLfState) -> bool {
    label == ANKUENDIGUNG_ZUORDNUNG_ANTWORT_WINDOW_LABEL
        && matches!(
            state,
            AnkuendigungZuordnungLfState::Eingegangen(_)
                | AnkuendigungZuordnungLfState::ValidationPassed(_)
        )
}

impl Workflow for GpkeAnkuendigungZuordnungLfWorkflow {
    type State = AnkuendigungZuordnungLfState;
    type Event = AnkuendigungZuordnungLfEvent;
    type Command = AnkuendigungZuordnungLfCommand;

    const DEADLINE_LABELS: &'static [&'static str] = &[ANKUENDIGUNG_ZUORDNUNG_ANTWORT_WINDOW_LABEL];

    fn on_deadline(deadline: &Deadline, state: &Self::State) -> Option<Self::Command> {
        window_open(deadline.label(), state).then(|| {
            AnkuendigungZuordnungLfCommand::TimeoutExpired {
                deadline_id: deadline.deadline_id(),
                label: deadline.label().into(),
            }
        })
    }

    fn apply(state: Self::State, event: &Self::Event) -> Self::State {
        // A lapsed window leaves the process waiting where it was; the next
        // event moves it on from there.
        let state = match state {
            AnkuendigungZuordnungLfState::FristAbgelaufen { offen, .. } => *offen,
            other => other,
        };
        match event {
            AnkuendigungZuordnungLfEvent::AnkuendigungErhalten {
                location_id,
                sender,
                receiver,
                document_date,
                process_date,
                fixed_term,
                answer_due,
                pruefidentifikator,
                vorgangsnummer,
                transaktionsgrund,
                transaktionsgrund_ergaenzung,
                ..
            } => AnkuendigungZuordnungLfState::Eingegangen(AnkuendigungZuordnungLfData {
                location_id: location_id.clone(),
                sender: sender.clone(),
                receiver: receiver.clone(),
                document_date: document_date.clone(),
                process_date: process_date.clone(),
                fixed_term: fixed_term.clone(),
                answer_due: *answer_due,
                pruefidentifikator: *pruefidentifikator,
                vorgangsnummer: vorgangsnummer.clone(),
                transaktionsgrund: transaktionsgrund.clone(),
                transaktionsgrund_ergaenzung: transaktionsgrund_ergaenzung.clone(),
            }),
            AnkuendigungZuordnungLfEvent::ValidationPassed { .. } => match state {
                AnkuendigungZuordnungLfState::Eingegangen(data) => {
                    AnkuendigungZuordnungLfState::ValidationPassed(data)
                }
                other => other,
            },
            AnkuendigungZuordnungLfEvent::AntwortGesendet {
                accepted,
                response_pid,
                ..
            } => {
                if *accepted {
                    match state {
                        AnkuendigungZuordnungLfState::ValidationPassed(data) => {
                            AnkuendigungZuordnungLfState::AntwortGesendet {
                                response_pid: *response_pid,
                                data,
                            }
                        }
                        other => other,
                    }
                } else {
                    AnkuendigungZuordnungLfState::Rejected {
                        reason: "Zuordnung abgelehnt".to_owned(),
                    }
                }
            }
            AnkuendigungZuordnungLfEvent::AssignmentReceived { .. } => match state {
                AnkuendigungZuordnungLfState::ValidationPassed(data) => {
                    AnkuendigungZuordnungLfState::Zugeordnet(data)
                }
                other => other,
            },
            AnkuendigungZuordnungLfEvent::Zugeordnet => match state {
                AnkuendigungZuordnungLfState::AntwortGesendet { data, .. } => {
                    AnkuendigungZuordnungLfState::Zugeordnet(data)
                }
                other => other,
            },
            AnkuendigungZuordnungLfEvent::Rejected { reason } => {
                AnkuendigungZuordnungLfState::Rejected {
                    reason: reason.clone(),
                }
            }
            AnkuendigungZuordnungLfEvent::DeadlineExpired { label, .. } => match state {
                AnkuendigungZuordnungLfState::Eingegangen(_)
                | AnkuendigungZuordnungLfState::ValidationPassed(_) => {
                    AnkuendigungZuordnungLfState::FristAbgelaufen {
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
            AnkuendigungZuordnungLfCommand::ReceiveAnkuendigung {
                pid,
                sender,
                receiver,
                location_id,
                document_date,
                process_date,
                fixed_term,
                answer_due,
                message_ref,
                vorgang,
                validation_passed,
                validation_errors,
            } => {
                if !matches!(state, AnkuendigungZuordnungLfState::New) {
                    return Err(WorkflowError::invalid_state("New", state.label()));
                }
                if !ANKUENDIGUNG_ZUORDNUNG_PIDS.contains(&pid.as_u32()) {
                    return Err(WorkflowError::rejected(format!(
                        "expected Ankündigung Zuordnung LF PID (55607), got {pid}",
                    )));
                }
                // Clone before move for APERAK emission in the validation-failed path.
                let sender_mp_id = sender.clone();
                let receiver_gln = receiver.clone();
                let notify_malo = location_id.clone();
                let notify_termin = process_date.clone();

                let mut events = vec![AnkuendigungZuordnungLfEvent::AnkuendigungErhalten {
                    location_id,
                    sender,
                    receiver,
                    document_date,
                    process_date,
                    fixed_term,
                    answer_due,
                    message_ref: message_ref.clone(),
                    pruefidentifikator: pid,
                    vorgangsnummer: vorgang.vorgangsnummer.clone(),
                    transaktionsgrund: vorgang.transaktionsgrund.clone(),
                    transaktionsgrund_ergaenzung: vorgang.transaktionsgrund_ergaenzung.clone(),
                }];
                if validation_passed {
                    events.push(AnkuendigungZuordnungLfEvent::ValidationPassed {
                        message_ref: message_ref.clone(),
                    });
                    // APERAK BGM+312 (Anerkennungsmeldung) — mandatory per APERAK AHB 1.1 Kap. 2.4.
                    // Strom UTILMD: 45 Min; Saturday: Sonntag 12 Uhr (APERAK AHB 1.1 Kap. 2.4.1).
                    let outbox = vec![
                        // The business notification. `processd`'s LF module
                        // decides this process, and it only ever sees a message
                        // that reaches the ERP fan-out — an APERAK is a
                        // technical acknowledgement, not one.
                        vorgang
                            .process_initiated(
                                pid,
                                &notify_malo,
                                &sender_mp_id,
                                &receiver_gln,
                                &notify_termin,
                                &serde_json::Value::Null,
                            )
                            .caused_by(1),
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
                    events.push(AnkuendigungZuordnungLfEvent::Rejected {
                        reason: reason.clone(),
                    });
                    // APERAK BGM+313 — mandatory per APERAK AHB 1.1 Kap. 2.1.1.
                    // Strom UTILMD: 45 Min; Saturday: Sonntag 12 Uhr (APERAK AHB 1.1 Kap. 2.4.1).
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

            AnkuendigungZuordnungLfCommand::ReceiveAssignment {
                original,
                message_ref,
                start,
                fixed_term,
                received_at,
                case,
            } => {
                let AnkuendigungZuordnungLfState::ValidationPassed(data) = state else {
                    return Err(WorkflowError::invalid_state(
                        "ValidationPassed",
                        state.label(),
                    ));
                };
                if data.vorgangsnummer.as_deref() != Some(original.as_str())
                    || data.process_date != start
                    || data.fixed_term != fixed_term
                    || data.answer_due.is_none_or(|due| received_at < due)
                    || data.transaktionsgrund_ergaenzung.as_deref() != Some(case.as_str())
                {
                    return Err(WorkflowError::rejected(
                        "the assignment does not match the announced date, reference and case",
                    ));
                }
                let ack = PendingOutbox::aperak_anerkennung(
                    data.receiver.as_str(),
                    data.sender.as_str(),
                    message_ref.as_str(),
                );
                Ok(WorkflowOutput::with_outbox(
                    vec![AnkuendigungZuordnungLfEvent::AssignmentReceived {
                        message_ref,
                        sender: data.sender.clone(),
                        receiver: data.receiver.clone(),
                    }],
                    vec![ack],
                ))
            }
            AnkuendigungZuordnungLfCommand::SendAntwort { antwort } => {
                let data = match state {
                    AnkuendigungZuordnungLfState::ValidationPassed(d) => d,
                    _ => {
                        return Err(WorkflowError::invalid_state(
                            "ValidationPassed",
                            state.label(),
                        ));
                    }
                };
                // The Cluster the Antwortcode sits in decides the PID. A caller
                // cannot pick one independently of the other — that is how an
                // Ablehnungscode could otherwise ride a Bestätigung.
                let accepted = antwort.zustimmung;
                let response_code: u32 = if accepted { 55608 } else { 55609 };
                let response_pid = Pruefidentifikator::new(response_code)
                    .map_err(|e| WorkflowError::rejected(e.clone()))?;

                // The outbox entry *is* the answer. Without it the event log
                // recorded the process as answered while the counterparty saw
                // nothing but its Frist expire.
                let mut answer = crate::lf_antwort::antwort_outbox(
                    response_code,
                    &antwort,
                    &data.location_id,
                    &data.sender,
                    &data.receiver,
                    &data.process_date,
                    data.vorgangsnummer.as_deref(),
                );
                // Neither answer column lists an `SG5` (UTILMD AHB Strom 2.2):
                // the Vorgang is identified by `SG6 RFF+TN`, not by a Lokation.
                if let Some(p) = answer.payload.as_object_mut() {
                    p.remove("malo");
                    if accepted && let Some(term) = &data.fixed_term {
                        p.insert("fixed_term".to_owned(), serde_json::json!(term));
                    }
                }
                // `SG4 STS+7` — the request's Transaktionsgrund and Ergänzung,
                // Muss on both answer columns.
                for (key, value) in [
                    ("transaktionsgrund", &data.transaktionsgrund),
                    (
                        "transaktionsgrund_ergaenzung",
                        &data.transaktionsgrund_ergaenzung,
                    ),
                ] {
                    if let Some(v) = value {
                        answer.payload[key] = serde_json::Value::String(v.clone());
                    }
                }
                let outbox = vec![answer.caused_by(0)];
                Ok(WorkflowOutput::with_outbox(
                    vec![AnkuendigungZuordnungLfEvent::AntwortGesendet {
                        response_pid,
                        accepted,
                        antwort,
                    }],
                    outbox,
                ))
            }

            AnkuendigungZuordnungLfCommand::ZuordnungBestaetigen => {
                if !matches!(state, AnkuendigungZuordnungLfState::AntwortGesendet { .. }) {
                    return Err(WorkflowError::invalid_state(
                        "AntwortGesendet",
                        state.label(),
                    ));
                }
                Ok(vec![AnkuendigungZuordnungLfEvent::Zugeordnet].into())
            }

            AnkuendigungZuordnungLfCommand::TimeoutExpired { deadline_id, label } => {
                if !window_open(&label, lapsed) {
                    return Ok(vec![].into());
                }
                Ok(
                    vec![AnkuendigungZuordnungLfEvent::DeadlineExpired { deadline_id, label }]
                        .into(),
                )
            }
        }
    }
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use mako_engine::{ids::DeadlineId, workflow::Workflow};

    use super::*;

    fn pid(code: u32) -> Pruefidentifikator {
        Pruefidentifikator::new(code).unwrap()
    }
    fn mcod(s: &str) -> MarktpartnerCode {
        MarktpartnerCode::new(s)
    }
    fn malo(s: &str) -> MaLo {
        MaLo::new(s)
    }
    fn mref(s: &str) -> MessageRef {
        MessageRef::new(s)
    }

    fn ankuendigung_cmd(ok: bool) -> AnkuendigungZuordnungLfCommand {
        AnkuendigungZuordnungLfCommand::ReceiveAnkuendigung {
            pid: pid(55607),
            sender: mcod("9900357000004"),
            receiver: mcod("4012345000023"),
            location_id: malo("51238696781"),
            document_date: "20251001".to_owned(),
            process_date: "20260101".to_owned(),
            fixed_term: None,
            answer_due: None,
            message_ref: mref("ZUORD-001"),
            vorgang: Box::new(crate::LfVorgangsdaten::default()),
            validation_passed: ok,
            validation_errors: if ok {
                vec![]
            } else {
                vec!["missing mandatory segment".to_owned()]
            },
        }
    }

    fn apply_all(
        init: AnkuendigungZuordnungLfState,
        events: &[AnkuendigungZuordnungLfEvent],
    ) -> AnkuendigungZuordnungLfState {
        events
            .iter()
            .fold(init, GpkeAnkuendigungZuordnungLfWorkflow::apply)
    }

    #[test]
    fn verlauf_states_the_inbound_55607_and_the_outbound_answer() {
        assert_eq!(
            AnkuendigungZuordnungLfEvent::Rejected {
                reason: "x".to_owned(),
            }
            .verlauf(),
            Some(Verlauf {
                richtung: Richtung::Ausgang,
                pid: None,
                message_ref: None,
            }),
            "the APERAK 313 queued beside the rejection"
        );
        let out = GpkeAnkuendigungZuordnungLfWorkflow::handle(
            &AnkuendigungZuordnungLfState::New,
            ankuendigung_cmd(true),
        )
        .unwrap();
        assert_eq!(
            out.events[0].verlauf(),
            Some(Verlauf {
                richtung: Richtung::Eingang,
                pid: Some(55_607),
                message_ref: Some("ZUORD-001".to_owned()),
            })
        );
        assert_eq!(
            out.events[1].verlauf(),
            Some(Verlauf {
                richtung: Richtung::Ausgang,
                pid: None,
                message_ref: None,
            }),
            "the APERAK 312 queued beside ValidationPassed"
        );
        assert!(
            out.outbox
                .iter()
                .any(|o| &*o.message_type == "APERAK" && o.caused_by_event_index == 1),
            "the APERAK 312 is caused by ValidationPassed"
        );
        let gesendet = AnkuendigungZuordnungLfEvent::AntwortGesendet {
            response_pid: pid(55_609),
            accepted: false,
            antwort: crate::lf_antwort::LfAntwort::ablehnung("A99", "x"),
        };
        assert_eq!(
            gesendet.verlauf(),
            Some(Verlauf {
                richtung: Richtung::Ausgang,
                pid: Some(55_609),
                message_ref: None,
            })
        );
        assert_eq!(AnkuendigungZuordnungLfEvent::Zugeordnet.verlauf(), None);
    }

    #[test]
    fn happy_path_bestaetigung() {
        // ── Step 1: receive 55607 Ankündigung ────────────────────────────────
        let out = GpkeAnkuendigungZuordnungLfWorkflow::handle(
            &AnkuendigungZuordnungLfState::New,
            ankuendigung_cmd(true),
        )
        .unwrap();
        assert_eq!(out.events.len(), 2); // AnkuendigungErhalten + ValidationPassed
        let state = apply_all(AnkuendigungZuordnungLfState::New, &out.events);
        assert!(
            matches!(state, AnkuendigungZuordnungLfState::ValidationPassed(_)),
            "must be ValidationPassed after receiving 55607"
        );

        // ── Step 2: LFN accepts (→ 55608 Bestätigung) ───────────────────────
        let out = GpkeAnkuendigungZuordnungLfWorkflow::handle(
            &state,
            AnkuendigungZuordnungLfCommand::SendAntwort {
                antwort: crate::lf_antwort::LfAntwort {
                    antwort_code: "E15".to_owned(),
                    ebd: None,
                    zustimmung: true,
                    bemerkung: None,
                    bilanzkreis: None,
                    termin: None,
                    ..crate::lf_antwort::LfAntwort::ablehnung("", "")
                },
            },
        )
        .unwrap();
        assert_eq!(out.events.len(), 1);
        if let AnkuendigungZuordnungLfEvent::AntwortGesendet {
            response_pid,
            accepted,
            ..
        } = &out.events[0]
        {
            assert!(accepted);
            assert_eq!(response_pid.as_u32(), 55608);
        } else {
            panic!("expected AntwortGesendet event");
        }
        let state = apply_all(state, &out.events);
        assert!(matches!(
            state,
            AnkuendigungZuordnungLfState::AntwortGesendet { .. }
        ));

        // ── Step 3: confirm assignment complete ──────────────────────────────
        let out = GpkeAnkuendigungZuordnungLfWorkflow::handle(
            &state,
            AnkuendigungZuordnungLfCommand::ZuordnungBestaetigen,
        )
        .unwrap();
        let state = apply_all(state, &out.events);
        assert!(
            matches!(state, AnkuendigungZuordnungLfState::Zugeordnet(_)),
            "must be Zugeordnet after ZuordnungBestaetigen"
        );
        if let AnkuendigungZuordnungLfState::Zugeordnet(data) = state {
            assert_eq!(data.location_id.as_str(), "51238696781");
            assert_eq!(data.pruefidentifikator.as_u32(), 55607);
        }
    }

    #[test]
    fn ablehnung_path() {
        // ── Receive 55607 ────────────────────────────────────────────────────
        let out = GpkeAnkuendigungZuordnungLfWorkflow::handle(
            &AnkuendigungZuordnungLfState::New,
            ankuendigung_cmd(true),
        )
        .unwrap();
        let state = apply_all(AnkuendigungZuordnungLfState::New, &out.events);

        // ── LFN rejects (→ 55609 Ablehnung) ─────────────────────────────────
        let out = GpkeAnkuendigungZuordnungLfWorkflow::handle(
            &state,
            AnkuendigungZuordnungLfCommand::SendAntwort {
                antwort: crate::lf_antwort::LfAntwort {
                    antwort_code: "E14".to_owned(),
                    ebd: None,
                    zustimmung: false,
                    bemerkung: None,
                    bilanzkreis: None,
                    termin: None,
                    ..crate::lf_antwort::LfAntwort::ablehnung("", "")
                }
                .with_bemerkung("Unbekannte Marktlokation"),
            },
        )
        .unwrap();
        assert_eq!(out.events.len(), 1);
        if let AnkuendigungZuordnungLfEvent::AntwortGesendet {
            response_pid,
            accepted,
            ..
        } = &out.events[0]
        {
            assert!(!accepted);
            assert_eq!(response_pid.as_u32(), 55609);
        } else {
            panic!("expected AntwortGesendet event");
        }
        let state = apply_all(state, &out.events);
        assert!(
            matches!(state, AnkuendigungZuordnungLfState::Rejected { .. }),
            "must be Rejected after SendAntwort(accepted=false)"
        );
    }

    #[test]
    fn validation_failure_rejects_immediately() {
        let out = GpkeAnkuendigungZuordnungLfWorkflow::handle(
            &AnkuendigungZuordnungLfState::New,
            ankuendigung_cmd(false),
        )
        .unwrap();
        assert_eq!(out.events.len(), 2); // AnkuendigungErhalten + Rejected
        let state = apply_all(AnkuendigungZuordnungLfState::New, &out.events);
        assert!(
            matches!(state, AnkuendigungZuordnungLfState::Rejected { .. }),
            "must be Rejected on validation failure"
        );
    }

    #[test]
    fn wrong_pid_rejected() {
        let bad_cmd = AnkuendigungZuordnungLfCommand::ReceiveAnkuendigung {
            pid: pid(55007), // NB-Lieferende, not Zuordnung LF
            sender: mcod("9900357000004"),
            receiver: mcod("4012345000023"),
            location_id: malo("51238696781"),
            document_date: "20251001".to_owned(),
            process_date: "20260101".to_owned(),
            fixed_term: None,
            answer_due: None,
            message_ref: mref("WRONG-001"),
            vorgang: Box::new(crate::LfVorgangsdaten::default()),
            validation_passed: true,
            validation_errors: vec![],
        };
        let result = GpkeAnkuendigungZuordnungLfWorkflow::handle(
            &AnkuendigungZuordnungLfState::New,
            bad_cmd,
        );
        assert!(result.is_err(), "wrong PID must produce an error");
    }

    #[test]
    fn duplicate_receive_rejected() {
        let out = GpkeAnkuendigungZuordnungLfWorkflow::handle(
            &AnkuendigungZuordnungLfState::New,
            ankuendigung_cmd(true),
        )
        .unwrap();
        let state = apply_all(AnkuendigungZuordnungLfState::New, &out.events);

        // Second ReceiveAnkuendigung in non-New state must fail.
        let result = GpkeAnkuendigungZuordnungLfWorkflow::handle(&state, ankuendigung_cmd(true));
        assert!(result.is_err(), "duplicate ReceiveAnkuendigung must fail");
    }

    #[test]
    fn send_antwort_rejected_in_new_state() {
        let result = GpkeAnkuendigungZuordnungLfWorkflow::handle(
            &AnkuendigungZuordnungLfState::New,
            AnkuendigungZuordnungLfCommand::SendAntwort {
                antwort: crate::lf_antwort::LfAntwort {
                    antwort_code: "E15".to_owned(),
                    ebd: None,
                    zustimmung: true,
                    bemerkung: None,
                    bilanzkreis: None,
                    termin: None,
                    ..crate::lf_antwort::LfAntwort::ablehnung("", "")
                },
            },
        );
        assert!(
            result.is_err(),
            "SendAntwort in New state must produce an error"
        );
    }

    #[test]
    fn zuordnung_bestaetigen_rejected_in_wrong_state() {
        let result = GpkeAnkuendigungZuordnungLfWorkflow::handle(
            &AnkuendigungZuordnungLfState::New,
            AnkuendigungZuordnungLfCommand::ZuordnungBestaetigen,
        );
        assert!(
            result.is_err(),
            "ZuordnungBestaetigen in New state must produce an error"
        );
    }

    #[test]
    fn deadline_in_eingegangen_is_a_frist_breach() {
        // Construct Eingegangen state directly (bypass handle to skip validation).
        let eingegangen = AnkuendigungZuordnungLfState::Eingegangen(AnkuendigungZuordnungLfData {
            location_id: malo("51238696781"),
            sender: mcod("9900357000004"),
            receiver: mcod("4012345000023"),
            document_date: "20251001".to_owned(),
            process_date: "20260101".to_owned(),
            fixed_term: None,
            answer_due: None,
            pruefidentifikator: pid(55607),
            vorgangsnummer: Some("NNV1234".to_owned()),
            transaktionsgrund: None,
            transaktionsgrund_ergaenzung: None,
        });
        let out = GpkeAnkuendigungZuordnungLfWorkflow::handle(
            &eingegangen,
            AnkuendigungZuordnungLfCommand::TimeoutExpired {
                deadline_id: DeadlineId::new(),
                label: ANKUENDIGUNG_ZUORDNUNG_ANTWORT_WINDOW_LABEL.into(),
            },
        )
        .unwrap();
        let state = apply_all(eingegangen, &out.events);
        assert!(
            matches!(state, AnkuendigungZuordnungLfState::FristAbgelaufen { .. }),
            "a lapse of the LFN's own answer window is a Frist breach, not a rejection"
        );
    }

    #[test]
    fn deadline_in_terminal_state_is_noop() {
        let terminal = AnkuendigungZuordnungLfState::Rejected {
            reason: "already closed".to_owned(),
        };
        let out = GpkeAnkuendigungZuordnungLfWorkflow::handle(
            &terminal,
            AnkuendigungZuordnungLfCommand::TimeoutExpired {
                deadline_id: DeadlineId::new(),
                label: ANKUENDIGUNG_ZUORDNUNG_ANTWORT_WINDOW_LABEL.into(),
            },
        )
        .unwrap();
        assert!(
            out.events.is_empty(),
            "deadline in terminal state must emit no events"
        );
    }

    #[test]
    fn deadline_in_validation_passed_is_a_frist_breach() {
        let out = GpkeAnkuendigungZuordnungLfWorkflow::handle(
            &AnkuendigungZuordnungLfState::New,
            ankuendigung_cmd(true),
        )
        .unwrap();
        let state = apply_all(AnkuendigungZuordnungLfState::New, &out.events);
        assert!(matches!(
            state,
            AnkuendigungZuordnungLfState::ValidationPassed(_)
        ));

        // Deadline fires before LFN responds.
        let out = GpkeAnkuendigungZuordnungLfWorkflow::handle(
            &state,
            AnkuendigungZuordnungLfCommand::TimeoutExpired {
                deadline_id: DeadlineId::new(),
                label: ANKUENDIGUNG_ZUORDNUNG_ANTWORT_WINDOW_LABEL.into(),
            },
        )
        .unwrap();
        let state = apply_all(state, &out.events);
        assert!(
            matches!(state, AnkuendigungZuordnungLfState::FristAbgelaufen { .. }),
            "a lapse of the LFN's own answer window is a Frist breach, not a rejection"
        );
    }

    #[test]
    fn deadline_in_terminal_zugeordnet_state_is_noop() {
        let terminal = AnkuendigungZuordnungLfState::Zugeordnet(AnkuendigungZuordnungLfData {
            location_id: malo("51238696781"),
            sender: mcod("9900357000004"),
            receiver: mcod("4012345000023"),
            document_date: "20251001".to_owned(),
            process_date: "20260101".to_owned(),
            fixed_term: None,
            answer_due: None,
            pruefidentifikator: pid(55607),
            vorgangsnummer: Some("NNV1234".to_owned()),
            transaktionsgrund: None,
            transaktionsgrund_ergaenzung: None,
        });
        let out = GpkeAnkuendigungZuordnungLfWorkflow::handle(
            &terminal,
            AnkuendigungZuordnungLfCommand::TimeoutExpired {
                deadline_id: DeadlineId::new(),
                label: ANKUENDIGUNG_ZUORDNUNG_ANTWORT_WINDOW_LABEL.into(),
            },
        )
        .unwrap();
        assert!(
            out.events.is_empty(),
            "deadline in terminal Zugeordnet state must emit no events"
        );
    }

    #[test]
    fn the_sent_answer_states_its_code_and_tree_and_a_state_change_none() {
        let gesendet = AnkuendigungZuordnungLfEvent::AntwortGesendet {
            response_pid: Pruefidentifikator::new(55609).expect("valid PID"),
            accepted: false,
            antwort: crate::lf_antwort::LfAntwort::ablehnung("A99", "E_0603"),
        };
        assert_eq!(
            gesendet.antwort(),
            Some(Antwortcode::new("A99", Some("E_0603")))
        );
        assert_eq!(
            AnkuendigungZuordnungLfEvent::Rejected {
                reason: "AHB".into()
            }
            .antwort(),
            None
        );
    }
}
