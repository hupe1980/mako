//! The NB's Berechnungsformel — UTILTS 25001 to an MSB of the Lokationsbündel,
//! answered by the MSB's 25010 (WiM Strom Teil 2 Kap. 2.3).
//!
//! The NB sends the formula „unverzüglich, jedoch spätester ÜT ist der 3. WT"
//! after the MSB's Zuordnung or the change becoming known; the MSB answers one
//! `E_0218` code per Verwendungszeitraum by the 5. WT, and „Verstreicht die
//! Frist, ohne dass eine Antwort eingeht, gilt dies als Zustimmung" (Kap. 2.3.2
//! Nr. 1–2). An answer is a Zustimmung only when every Zeitraum's code is in
//! `E_0218`'s Zustimmung cluster; a code the tree does not publish is held for
//! a person, never read as either.

use mako_engine::deadline::Deadline;
use mako_engine::envelope::{Antwortcode, Richtung, Verlauf};
use mako_engine::ids::DeadlineId;
use mako_engine::outbox::PendingOutbox;
use mako_engine::payload::{OutboundPayload, UtiltsPayload};
use mako_engine::types::{MarktpartnerCode, MessageRef};
use mako_engine::{
    error::WorkflowError,
    workflow::{CommandPayload, EventPayload, Workflow, WorkflowOutput},
};
use mako_pruefung::codes::{Cluster, EBD_BERECHNUNGSFORMEL, lookup};

/// Stable workflow name.
pub const WORKFLOW_NAME: &str = "gpke-berechnungsformel";

/// The Berechnungsformel the NB sends.
pub const FORMEL_PID: u32 = 25_001;

/// The MSB's Antwort auf Berechnungsformel.
pub const ANTWORT_PID: u32 = 25_010;

/// The 5-WT window for the MSB's answer.
pub const ANTWORT_WINDOW_LABEL: &str = "gpke-berechnungsformel-antwort";

/// The NB's three-Werktag transmission window, WiM Teil 2 Kap. 2.3.2 Nr. 1, p. 18.
pub const SEND_WINDOW_LABEL: &str = "gpke-berechnungsformel-send";

/// The authoritative market change that made one formula due to one MSB.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FormulaObligation {
    /// Immutable obligation ID issued by marktd.
    pub obligation_id: mako_engine::ids::FormulaObligationId,
    /// Formula revision or MSB assignment that originated this obligation.
    pub origin_id: mako_engine::ids::EventId,
    /// Market event that originated the notice.
    pub origin: FormulaOrigin,
    /// Time known to the NB or date of the effective MSB assignment.
    #[serde(with = "time::serde::rfc3339")]
    pub anchor: time::OffsetDateTime,
    /// Formula and parties frozen at the origin.
    pub formula: FrozenFormula,
}

/// The addressed UTILTS intent captured before the obligation is recorded.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FrozenFormula {
    data: FormelData,
    payload: serde_json::Value,
}

impl FrozenFormula {
    /// Bind one complete formula to its recipient and freeze its typed outbound fields for replay.
    ///
    /// # Errors
    /// An incomplete or incorrectly addressed 25001 cannot start a sender window.
    #[must_use = "an incomplete formula cannot be sent"]
    pub fn new(formula: &UtiltsPayload) -> Result<Self, WorkflowError> {
        let invalid = || {
            WorkflowError::rejected(
                "a 25001 requires its NB, MSB, location, IDE and distinct periods",
            )
        };
        let sender = formula
            .sender
            .as_deref()
            .filter(|s| !s.is_empty())
            .ok_or_else(invalid)?;
        let receiver = formula
            .receiver
            .as_deref()
            .filter(|s| !s.is_empty())
            .ok_or_else(invalid)?;
        let location = formula
            .lokation
            .as_ref()
            .filter(|s| !s.is_empty())
            .ok_or_else(invalid)?;
        let periods: std::collections::BTreeSet<_> =
            formula.zeitraeume.iter().map(|period| period.id).collect();
        if formula.pid != FORMEL_PID
            || formula.vorgangsnummer.is_empty()
            || periods.is_empty()
            || periods.len() != formula.zeitraeume.len()
        {
            return Err(invalid());
        }
        Ok(Self {
            data: FormelData {
                issuer: MarktpartnerCode::new(sender),
                empfaenger: MarktpartnerCode::new(receiver),
                lokation: location.clone(),
                vorgangsnummer: formula.vorgangsnummer.clone(),
                periods,
            },
            payload: PendingOutbox::typed(receiver, formula).payload,
        })
    }
}

/// Identifies the original 25001 by its sender, recipient and SG5 IDE+24.
#[must_use]
pub fn issued_formula_key(nb: &str, msb: &str, transaction: &str) -> String {
    serde_json::json!(["gpke-issued-formula", nb, msb, transaction]).to_string()
}

/// Source of the sender's obligation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FormulaOrigin {
    /// A new MSB is assigned to a MeLo in the bundle.
    MsbAssignment,
    /// The NB learns of a formula revision.
    FormulaChange,
    /// A change to the structure of the dated Lokationsbündel.
    BundleChange,
}

/// One `STS+E01` of the MSB's 25010: an `E_0218` code for a Zeitraum. Events
/// carry it, so it reads a field it does not know rather than refuse it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ZeitraumAntwort {
    /// DE 9013 — an `E_0218` code.
    pub code: String,
    /// DE 9012 — the Zeitraum-ID it answers.
    pub zeitraum_id: u32,
}

/// What the NB sent.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FormelData {
    /// `IDE+24` — the Vorgangsnummer the 25010 names in `RFF+TN`.
    pub vorgangsnummer: String,
    /// The original sending NB.
    pub issuer: MarktpartnerCode,
    /// The MSB it went to.
    pub empfaenger: MarktpartnerCode,
    /// The SG6 period identifiers the recipient must answer exactly once.
    pub periods: std::collections::BTreeSet<u32>,
    /// The Markt- or Netzlokation the formula computes.
    pub lokation: String,
}

/// State of one Berechnungsformel.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "status", content = "data")]
pub enum FormelState {
    /// Nothing sent.
    #[default]
    New,
    /// The NB owes one frozen formula to the addressed MSB.
    Owed(Box<FormulaObligation>),
    /// The NB did not send by the third Werktag.
    FristAbgelaufen(Box<FormulaObligation>),
    /// Sent; the MSB's answer is owed.
    Gesendet(FormelData),
    /// Every Zeitraum agreed — by its code, or by the lapse of the window.
    Zugestimmt {
        /// What was sent.
        data: FormelData,
        /// `true` when no answer came within the window.
        stillschweigend: bool,
    },
    /// At least one Zeitraum refused, each with its `E_0218` code.
    Abgelehnt {
        /// What was sent.
        data: FormelData,
        /// The answer, per Zeitraum.
        antworten: Vec<ZeitraumAntwort>,
    },
    /// A code `E_0218` does not publish — held for a person.
    Klaerung {
        /// What was sent.
        data: FormelData,
        /// The answer, per Zeitraum.
        antworten: Vec<ZeitraumAntwort>,
    },
}

impl FormelState {
    /// Stable label.
    #[must_use]
    pub fn label(&self) -> &'static str {
        match self {
            Self::New => "New",
            Self::Owed(_) => "Owed",
            Self::FristAbgelaufen(_) => "FristAbgelaufen",
            Self::Gesendet(_) => "Gesendet",
            Self::Zugestimmt { .. } => "Zugestimmt",
            Self::Abgelehnt { .. } => "Abgelehnt",
            Self::Klaerung { .. } => "Klaerung",
        }
    }
}

/// Live while the answer is owed.
impl mako_engine::workflow::OccupiesBusinessKey for FormelState {
    fn occupies_business_key(&self) -> bool {
        matches!(
            self,
            Self::Owed(_) | Self::Gesendet(_) | Self::FristAbgelaufen(_)
        )
    }
}

/// Commands.
#[derive(Debug, Clone)]
#[cfg_attr(feature = "testing", derive(serde::Serialize, serde::Deserialize))]
pub enum FormelCommand {
    /// Record the issuer, recipient, formula and original knowledge date.
    Record(Box<FormulaObligation>),
    /// Send the stored formula.
    SendFormel {
        /// Instant supplied by the transport boundary.
        sent_at: time::OffsetDateTime,
    },
    /// The MSB's 25010 arrived.
    ReceiveAntwort {
        /// The MSB answering the NB.
        sender: MarktpartnerCode,
        /// The NB addressed by the MSB.
        receiver: MarktpartnerCode,
        /// Original formula IDE referenced by RFF+TN.
        reference: String,
        /// One code per Zeitraum.
        antworten: Vec<ZeitraumAntwort>,
        /// `UNH` DE 0062 of the 25010.
        message_ref: MessageRef,
    },
    /// A registered deadline fired.
    TimeoutExpired {
        /// The deadline.
        deadline_id: DeadlineId,
        /// Its label.
        label: Box<str>,
    },
}

impl CommandPayload for FormelCommand {}

/// Events.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "type")]
pub enum FormelEvent {
    /// The original duty and the snapshot it carries.
    FormulaOwed {
        /// Frozen evidence used at transmission.
        obligation: Box<FormulaObligation>,
    },
    /// The NB did not send within its own window.
    SendWindowLapsed {
        /// Expired NB sender deadline.
        deadline_id: DeadlineId,
    },
    /// The 25001 went out.
    FormelGesendet {
        /// What was sent.
        data: FormelData,
    },
    /// The 25010 arrived, with the verdict its codes give.
    AntwortErhalten {
        /// One code per Zeitraum.
        antworten: Vec<ZeitraumAntwort>,
        /// `UNH` DE 0062.
        message_ref: MessageRef,
        /// The verdict.
        urteil: Urteil,
    },
    /// The window lapsed without an answer: Zustimmung.
    StillschweigendZugestimmt {
        /// The deadline.
        deadline_id: DeadlineId,
    },
}

/// What an answer's codes say, read through `E_0218`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Urteil {
    /// Every code is in the Zustimmung cluster.
    Zugestimmt,
    /// At least one code is in the Ablehnung cluster.
    Abgelehnt,
    /// At least one code is not published in `E_0218`.
    Unbekannt,
}

/// Judge a 25010 through `E_0218` (EBD 4.3 Kap. 8.17.1): an unpublished code
/// outweighs every other, an Ablehnung outweighs a Zustimmung.
#[must_use]
pub fn urteil(antworten: &[ZeitraumAntwort]) -> Urteil {
    let mut ablehnung = false;
    for a in antworten {
        match lookup(EBD_BERECHNUNGSFORMEL, &a.code).map(|c| c.cluster) {
            None => return Urteil::Unbekannt,
            Some(Cluster::Ablehnung) => ablehnung = true,
            Some(_) => {}
        }
    }
    if antworten.is_empty() {
        Urteil::Unbekannt
    } else if ablehnung {
        Urteil::Abgelehnt
    } else {
        Urteil::Zugestimmt
    }
}

impl EventPayload for FormelEvent {
    fn event_type(&self) -> &'static str {
        match self {
            Self::FormulaOwed { .. } => "FormulaOwed",
            Self::SendWindowLapsed { .. } => "FormulaSendWindowLapsed",
            Self::FormelGesendet { .. } => "BerechnungsformelGesendet",
            Self::AntwortErhalten { .. } => "BerechnungsformelAntwortErhalten",
            Self::StillschweigendZugestimmt { .. } => "BerechnungsformelStillschweigendZugestimmt",
        }
    }

    fn verlauf(&self) -> Option<Verlauf> {
        match self {
            Self::FormelGesendet { data } => Some(Verlauf {
                richtung: Richtung::Ausgang,
                pid: Some(FORMEL_PID),
                message_ref: Some(data.vorgangsnummer.clone()),
            }),
            Self::AntwortErhalten { message_ref, .. } => Some(Verlauf {
                richtung: Richtung::Eingang,
                pid: Some(ANTWORT_PID),
                message_ref: Some(message_ref.as_str().to_owned()),
            }),
            Self::FormulaOwed { .. }
            | Self::SendWindowLapsed { .. }
            | Self::StillschweigendZugestimmt { .. } => None,
        }
    }

    /// The code that decides: the first refusal, else the first code.
    fn antwort(&self) -> Option<Antwortcode> {
        let Self::AntwortErhalten { antworten, .. } = self else {
            return None;
        };
        let entscheidend = antworten
            .iter()
            .find(|a| {
                lookup(EBD_BERECHNUNGSFORMEL, &a.code)
                    .is_none_or(|c| c.cluster == Cluster::Ablehnung)
            })
            .or_else(|| antworten.first())?;
        Some(Antwortcode::new(
            entscheidend.code.clone(),
            Some(EBD_BERECHNUNGSFORMEL),
        ))
    }
}

/// Whether `label`'s window is still open: the answer window while the
/// answer is owed.
fn window_open(label: &str, state: &FormelState) -> bool {
    (label == SEND_WINDOW_LABEL && matches!(state, FormelState::Owed(_)))
        || (label == ANTWORT_WINDOW_LABEL && matches!(state, FormelState::Gesendet(_)))
}

fn send_cutoff(anchor: time::OffsetDateTime) -> Result<time::OffsetDateTime, WorkflowError> {
    use mako_fristen::vorlauf::{VorlaufShape, vorlauf};
    let Some(VorlaufShape::LatestWerktageAfter(days)) =
        vorlauf("wim.berechnungsformel").map(|r| r.shape)
    else {
        return Err(WorkflowError::rejected("missing formula sending window"));
    };
    mako_fristen::checked_add_werktage(
        mako_fristen::berlin_date(anchor),
        days,
        mako_fristen::HolidayCalendar::BdewMaKo,
    )
    .map(mako_fristen::end_of_day_berlin)
    .ok_or_else(|| WorkflowError::rejected("formula deadline outside the calendar"))
}

/// The NB's Berechnungsformel workflow.
pub struct GpkeBerechnungsformelWorkflow;

impl Workflow for GpkeBerechnungsformelWorkflow {
    type State = FormelState;
    type Event = FormelEvent;
    type Command = FormelCommand;

    const DEADLINE_LABELS: &'static [&'static str] = &[SEND_WINDOW_LABEL, ANTWORT_WINDOW_LABEL];
    const FRIST_LABELS: &'static [&'static str] = &[SEND_WINDOW_LABEL, ANTWORT_WINDOW_LABEL];

    /// The window lapsed while the answer was owed: „gilt dies als Zustimmung".
    fn on_deadline(deadline: &Deadline, state: &Self::State) -> Option<Self::Command> {
        window_open(deadline.label(), state).then(|| FormelCommand::TimeoutExpired {
            deadline_id: deadline.deadline_id(),
            label: deadline.label().into(),
        })
    }

    fn apply(state: Self::State, event: &Self::Event) -> Self::State {
        match (state, event) {
            (FormelState::New, FormelEvent::FormulaOwed { obligation }) => {
                FormelState::Owed(obligation.clone())
            }
            (FormelState::Owed(obligation), FormelEvent::SendWindowLapsed { .. }) => {
                FormelState::FristAbgelaufen(obligation)
            }
            (_, FormelEvent::FormelGesendet { data }) => FormelState::Gesendet(data.clone()),
            (
                FormelState::Gesendet(data),
                FormelEvent::AntwortErhalten {
                    antworten, urteil, ..
                },
            ) => match urteil {
                Urteil::Zugestimmt => FormelState::Zugestimmt {
                    data,
                    stillschweigend: false,
                },
                Urteil::Abgelehnt => FormelState::Abgelehnt {
                    data,
                    antworten: antworten.clone(),
                },
                Urteil::Unbekannt => FormelState::Klaerung {
                    data,
                    antworten: antworten.clone(),
                },
            },
            (FormelState::Gesendet(data), FormelEvent::StillschweigendZugestimmt { .. }) => {
                FormelState::Zugestimmt {
                    data,
                    stillschweigend: true,
                }
            }
            (other, _) => other,
        }
    }

    fn handle(
        state: &Self::State,
        command: Self::Command,
    ) -> Result<WorkflowOutput<Self::Event>, WorkflowError> {
        match command {
            FormelCommand::Record(obligation) => {
                if !matches!(state, FormelState::New) {
                    return Err(WorkflowError::invalid_state("New", state.label()));
                }
                let cutoff = send_cutoff(obligation.anchor)?;
                Ok(WorkflowOutput::with_outbox_and_deadline(
                    vec![FormelEvent::FormulaOwed { obligation }],
                    vec![],
                    mako_engine::workflow::PendingDeadline::new(SEND_WINDOW_LABEL, cutoff),
                ))
            }
            FormelCommand::SendFormel { sent_at } => {
                let FormelState::Owed(obligation) = state else {
                    return Err(WorkflowError::invalid_state("Owed", state.label()));
                };
                if sent_at > send_cutoff(obligation.anchor)? {
                    return Err(WorkflowError::rejected(
                        "the three-Werktag sending window has closed",
                    ));
                }
                let frozen = &obligation.formula;
                let data = frozen.data.clone();
                let outbox = PendingOutbox::new(
                    UtiltsPayload::MESSAGE_TYPE,
                    data.empfaenger.as_str(),
                    frozen.payload.clone(),
                )
                .caused_by(0);
                let due = mako_fristen::deadline_at_werktage(
                    sent_at,
                    mako_fristen::antwort::BERECHNUNGSFORMEL_ANTWORT_WERKTAGE,
                    mako_fristen::HolidayCalendar::BdewMaKo,
                );
                Ok(WorkflowOutput::with_outbox_and_deadline(
                    vec![FormelEvent::FormelGesendet { data }],
                    vec![outbox],
                    mako_engine::workflow::PendingDeadline::new(ANTWORT_WINDOW_LABEL, due),
                ))
            }
            FormelCommand::ReceiveAntwort {
                antworten,
                message_ref,
                sender,
                receiver,
                reference,
            } => {
                let FormelState::Gesendet(data) = state else {
                    return Err(WorkflowError::invalid_state("Gesendet", state.label()));
                };
                if sender != data.empfaenger
                    || receiver != data.issuer
                    || reference != data.vorgangsnummer
                {
                    return Err(WorkflowError::rejected(
                        "the UTILTS answer parties or RFF+TN do not match the issued formula",
                    ));
                }
                let periods: std::collections::BTreeSet<_> =
                    antworten.iter().map(|answer| answer.zeitraum_id).collect();
                if periods.len() != antworten.len() || periods != data.periods {
                    return Err(WorkflowError::rejected(
                        "the answer must identify every issued Verwendungszeitraum exactly once",
                    ));
                }
                let urteil = urteil(&antworten);
                Ok(vec![FormelEvent::AntwortErhalten {
                    antworten,
                    message_ref,
                    urteil,
                }]
                .into())
            }
            FormelCommand::TimeoutExpired { deadline_id, label } => {
                if !window_open(&label, state) {
                    return Ok(Vec::new().into());
                }
                if label.as_ref() == SEND_WINDOW_LABEL {
                    return Ok(vec![FormelEvent::SendWindowLapsed { deadline_id }].into());
                }
                Ok(vec![FormelEvent::StillschweigendZugestimmt { deadline_id }].into())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mako_engine::payload::UtiltsZeitraum;

    fn formel() -> UtiltsPayload {
        UtiltsPayload {
            pid: FORMEL_PID,
            sender: Some("9900259000001".into()),
            receiver: Some("9900259000002".into()),
            vorgangsnummer: "BF0001".into(),
            lokation: Some("51238696012".into()),
            zeitraeume: vec![UtiltsZeitraum {
                id: 1,
                ab: "202610142200".into(),
                bis: None,
                status: "Z33".into(),
                ergebnis_schritt: Some(1),
            }],
            ..UtiltsPayload::default()
        }
    }

    fn owed() -> FormelState {
        let out = GpkeBerechnungsformelWorkflow::handle(
            &FormelState::New,
            FormelCommand::Record(Box::new(FormulaObligation {
                obligation_id: mako_engine::ids::FormulaObligationId::new(),
                origin_id: mako_engine::ids::EventId::new(),
                origin: FormulaOrigin::FormulaChange,
                anchor: time::macros::datetime!(2026-10-12 10:00 UTC),
                formula: FrozenFormula::new(&formel()).unwrap(),
            })),
        )
        .unwrap();
        assert_eq!(out.deadlines[0].label, SEND_WINDOW_LABEL);
        GpkeBerechnungsformelWorkflow::apply(FormelState::New, &out.events[0])
    }

    fn gesendet() -> FormelState {
        let out = GpkeBerechnungsformelWorkflow::handle(
            &owed(),
            FormelCommand::SendFormel {
                sent_at: time::macros::datetime!(2026-10-13 10:00 UTC),
            },
        )
        .unwrap();
        assert_eq!(out.deadlines[0].label, ANTWORT_WINDOW_LABEL);
        assert_eq!(out.outbox[0].message_type.as_ref(), "UTILTS");
        out.events
            .iter()
            .fold(FormelState::New, GpkeBerechnungsformelWorkflow::apply)
    }

    fn antwort(codes: &[(&str, u32)]) -> FormelState {
        let antworten = codes
            .iter()
            .map(|(code, zeitraum_id)| ZeitraumAntwort {
                code: (*code).to_owned(),
                zeitraum_id: *zeitraum_id,
            })
            .collect();
        let mut sent = gesendet();
        if let FormelState::Gesendet(data) = &mut sent {
            data.periods = codes.iter().map(|(_, period)| *period).collect();
        }
        let out = GpkeBerechnungsformelWorkflow::handle(
            &sent,
            FormelCommand::ReceiveAntwort {
                antworten,
                message_ref: MessageRef::new("ANT1"),
                reference: "BF0001".into(),
                sender: MarktpartnerCode::new("9900259000002"),
                receiver: MarktpartnerCode::new("9900259000001"),
            },
        )
        .expect("receives");
        out.events
            .iter()
            .fold(sent, GpkeBerechnungsformelWorkflow::apply)
    }

    /// fristen-and-deadlines/SR-037 — an unsent formula lapses without presumed agreement.
    #[test]
    fn unsent_formula_lapses_without_agreement() {
        let owed = owed();
        let late = FormelCommand::SendFormel {
            sent_at: time::macros::datetime!(2026-10-16 10:00 UTC),
        };
        assert!(GpkeBerechnungsformelWorkflow::handle(&owed, late.clone()).is_err());
        let expiry = GpkeBerechnungsformelWorkflow::handle(
            &owed,
            FormelCommand::TimeoutExpired {
                deadline_id: DeadlineId::new(),
                label: SEND_WINDOW_LABEL.into(),
            },
        )
        .unwrap();
        let expired = GpkeBerechnungsformelWorkflow::apply(owed, &expiry.events[0]);
        assert!(matches!(expired, FormelState::FristAbgelaufen(_)));
        assert!(GpkeBerechnungsformelWorkflow::handle(&expired, late).is_err());
    }

    #[test]
    fn only_the_addressed_msb_can_answer_the_original_reference() {
        for (sender, receiver, reference, period) in [
            ("9900259000001", "9900259000002", "BF0001", 1),
            ("9900259000002", "9900259000001", "different", 1),
            ("9900259000002", "9900259000001", "BF0001", 2),
        ] {
            let cmd = FormelCommand::ReceiveAntwort {
                antworten: vec![ZeitraumAntwort {
                    code: "A12".into(),
                    zeitraum_id: period,
                }],
                message_ref: MessageRef::new("answer"),
                sender: MarktpartnerCode::new(sender),
                receiver: MarktpartnerCode::new(receiver),
                reference: reference.into(),
            };
            assert!(GpkeBerechnungsformelWorkflow::handle(&gesendet(), cmd).is_err());
        }
    }

    /// `E_0218` decides: `A12` agrees, `A06` refuses, and one refusal among
    /// several Zeiträume refuses the formula.
    #[test]
    fn the_answer_is_read_through_e_0218() {
        assert_eq!(antwort(&[("A12", 1)]).label(), "Zugestimmt");
        assert_eq!(antwort(&[("A06", 1)]).label(), "Abgelehnt");
        assert_eq!(antwort(&[("A12", 1), ("A05", 2)]).label(), "Abgelehnt");
    }

    /// A code `E_0218` does not publish is held for a person — never read as
    /// a Zustimmung, never as an Ablehnung.
    #[test]
    fn an_unpublished_code_is_held_for_a_person() {
        assert_eq!(antwort(&[("Z99", 1)]).label(), "Klaerung");
        assert_eq!(antwort(&[("A12", 1), ("Z99", 2)]).label(), "Klaerung");
    }

    /// „Verstreicht die Frist, ohne dass eine Antwort eingeht, gilt dies als
    /// Zustimmung" (WiM Strom Teil 2 Kap. 2.3.2 Nr. 2).
    #[test]
    fn silence_is_zustimmung() {
        let out = GpkeBerechnungsformelWorkflow::handle(
            &gesendet(),
            FormelCommand::TimeoutExpired {
                deadline_id: DeadlineId::new(),
                label: ANTWORT_WINDOW_LABEL.into(),
            },
        )
        .expect("lapses");
        let state = out
            .events
            .iter()
            .fold(gesendet(), GpkeBerechnungsformelWorkflow::apply);
        assert_eq!(
            state,
            FormelState::Zugestimmt {
                data: FormelData {
                    periods: [1].into_iter().collect(),
                    issuer: MarktpartnerCode::new("9900259000001"),
                    vorgangsnummer: "BF0001".into(),
                    empfaenger: MarktpartnerCode::new("9900259000002"),
                    lokation: "51238696012".into(),
                },
                stillschweigend: true,
            }
        );
    }
}
