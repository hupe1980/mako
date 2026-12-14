//! NB generation assignments and their Tranche notices. GPKE Teil 2 chapters 2.4.2.3–5,
//! steps 1–3 and 8, pp. 44–53. A receipt selects the day of all three cutoffs.

use mako_engine::{
    deadline::Deadline,
    envelope::{Richtung, Verlauf},
    error::WorkflowError,
    outbox::PendingOutbox,
    types::{MaLo, MarktpartnerCode, MessageRef},
    workflow::{CommandPayload, EventPayload, PendingDeadline, Workflow, WorkflowOutput},
};
use serde::{Deserialize, Serialize};
use time::{Date, OffsetDateTime};

/// NB perspective of cases 2–4.
pub const WORKFLOW_NAME: &str = "gpke-generation-assignment";
/// The LFN can answer until 15:00.
pub const ANSWER: &str = "gpke-generation-assignment-answer";
/// The step-3 assignment must reach the LFN by 16:00.
pub const ASSIGN: &str = "gpke-generation-assignment-silence";
/// Each prior Tranche supplier must receive step 8 by 17:00.
pub const NOTICE: &str = "gpke-generation-assignment-notices";

/// Profile-checked 55607 business facts and their original message.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Announcement {
    /// NB, NAD+MS.
    pub nb: MarktpartnerCode,
    /// Incoming supplier, NAD+MR.
    pub lfn: MarktpartnerCode,
    /// Parent Marktlokation, LOC+Z16.
    pub malo: MaLo,
    /// Named Tranche of Fall 4, LOC+Z21.
    pub tranche: Option<MaLo>,
    /// SG4 STS+7 case code.
    pub case: String,
    /// SG4 IDE+24.
    pub reference: MessageRef,
    /// Original IDE+24 in RFF+TN on a step-3 BGM+Z89.
    pub original: Option<MessageRef>,
    /// German business date from DTM+92.
    pub start: Date,
    /// End of a bounded assignment, DTM+93.
    pub end: Option<Date>,
    /// Complete UNH–UNT business message.
    pub wire: String,
}

/// A previously assigned Tranche and the supplier entitled to its notice.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreviousSupplier {
    /// Tranche MaLo-ID.
    pub tranche: MaLo,
    /// Confirmed incumbent from marktd.
    pub supplier: MarktpartnerCode,
}

/// Edition-pinned NB decision and its outstanding market receipts.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct State {
    /// Original announcement.
    pub announcement: Option<Announcement>,
    /// Frozen recipients of step 8.
    pub incumbents: Vec<PreviousSupplier>,
    /// Positive receipt for step 1.
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub received: Option<OffsetDateTime>,
    /// Protocol phase.
    pub phase: Phase,
    /// Tranche notices with positive delivery evidence.
    pub delivered: Vec<MaLo>,
    /// Open cutoffs which have elapsed.
    pub overdue: Vec<String>,
    /// Addressed transaction of the second 55607 when step 3 applies.
    pub assignment_reference: Option<MessageRef>,
    /// NB-selected reason on step 8 (UTILMD AHB Strom 2.2, chap. 8.11, p. 176).
    pub reason: String,
}

/// Position in the GPKE sequence.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Phase {
    /// Waiting for step 1 delivery.
    #[default]
    Announcing,
    /// Step 2 can be answered.
    AwaitingAnswer,
    /// Waiting for step 3 delivery.
    Assigning(MessageRef),
    /// LFN refused within its window.
    Refused,
    /// Each frozen Tranche notice has been queued.
    Assigned,
}

/// The two commercial facts confirmed by an accepted 55608.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Confirmation {
    /// Confirmed DTM+92.
    pub start: Date,
    /// Confirmed end for a bounded assignment.
    pub end: Option<Date>,
    /// The LFN's accepted product-package balancing circle.
    pub bilanzkreis: String,
}

/// Inputs verified at the wire, register or receipt boundary.
#[derive(Clone)]
#[cfg_attr(feature = "testing", derive(serde::Serialize, serde::Deserialize))]
pub enum Command {
    /// Initiate from a complete message and a confirmed roster.
    Announce {
        /// Complete profile-validated 55607.
        message: Announcement,
        /// Confirmed prior Tranche suppliers.
        incumbents: Vec<PreviousSupplier>,
        /// Ground for ending the previous assignments.
        reason: String,
        /// Time of the NB command.
        now: OffsetDateTime,
    },
    /// A signed or local recipient commit.
    Delivered {
        /// Delivered Prüfidentifikator.
        pid: u32,
        /// Transaction of the announcement, or the Tranche of the notice.
        reference: MessageRef,
        /// Receiving market participant.
        recipient: MarktpartnerCode,
        /// Original transmission receipt instant.
        at: OffsetDateTime,
    },
    /// Original, validated 55608 or 55609.
    Answer {
        /// The confirmation, absent on a 55609 refusal.
        confirmation: Option<Confirmation>,
        /// Addressed NB.
        nb: MarktpartnerCode,
        /// Answering supplier.
        lfn: MarktpartnerCode,
        /// Case stated in SG4 STS+7.
        case: String,
        /// Transaction of the announcement, or the Tranche of the notice.
        reference: MessageRef,
        /// UNH reference of the answer.
        message_ref: MessageRef,
        /// Original transmission receipt instant.
        at: OffsetDateTime,
    },
    /// Explicit second 55607 with a new transaction reference.
    AssignOnSilence {
        /// Complete profile-validated 55607.
        message: Announcement,
        /// Time of the NB command.
        now: OffsetDateTime,
    },
    /// A cutoff fired.
    Expire(String),
}
impl CommandPayload for Command {}

/// Durable market evidence and decision history.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", content = "data")]
pub enum Event {
    /// Step 1.
    Announced {
        /// Complete profile-validated 55607.
        message: Announcement,
        /// Confirmed prior Tranche suppliers.
        incumbents: Vec<PreviousSupplier>,
        /// Ground for ending the previous assignments.
        reason: String,
    },
    /// Step 1 reached the LFN.
    AnnouncementDelivered {
        /// Original transmission receipt instant.
        #[serde(with = "time::serde::rfc3339")]
        at: OffsetDateTime,
    },
    /// Step 2.
    AnswerReceived {
        /// The confirmation, absent on a 55609 refusal.
        confirmation: Option<Confirmation>,
        /// UNH reference of the answer.
        message_ref: MessageRef,
        /// Original transmission receipt instant.
        #[serde(with = "time::serde::rfc3339")]
        at: OffsetDateTime,
    },
    /// Step 3 has been queued.
    AssignmentSent {
        /// Transaction of the announcement, or the Tranche of the notice.
        reference: MessageRef,
    },
    /// Step 3 reached the LFN.
    AssignmentDelivered {
        /// Original transmission receipt instant.
        #[serde(with = "time::serde::rfc3339")]
        at: OffsetDateTime,
    },
    /// Step 8 has been queued.
    NoticeSent {
        /// Tranche MaLo-ID.
        tranche: MaLo,
        /// Receiving former supplier.
        supplier: MarktpartnerCode,
    },
    /// A specific previous supplier received its notice.
    NoticeDelivered {
        /// Tranche MaLo-ID.
        tranche: MaLo,
        /// Original transmission receipt instant.
        #[serde(with = "time::serde::rfc3339")]
        at: OffsetDateTime,
    },
    /// The identified duty remains visible.
    DeadlineElapsed {
        /// Regulated cutoff.
        label: String,
    },
}

impl EventPayload for Event {
    fn event_type(&self) -> &'static str {
        match self {
            Self::Announced { .. } => "GenerationAssignmentAnnounced",
            Self::AnnouncementDelivered { .. } => "GenerationAnnouncementDelivered",
            Self::AnswerReceived { .. } => "GenerationAnswerReceived",
            Self::AssignmentSent { .. } => "GenerationAssignmentSent",
            Self::AssignmentDelivered { .. } => "GenerationAssignmentDelivered",
            Self::NoticeSent { .. } => "GenerationTrancheNoticeSent",
            Self::NoticeDelivered { .. } => "GenerationTrancheNoticeDelivered",
            Self::DeadlineElapsed { .. } => "GenerationAssignmentDeadlineElapsed",
        }
    }

    fn verlauf(&self) -> Option<Verlauf> {
        let (richtung, pid, reference) = match self {
            Self::Announced { message, .. } => {
                (Richtung::Ausgang, 55_607, Some(&message.reference))
            }
            Self::AnswerReceived {
                confirmation,
                message_ref,
                ..
            } => (
                Richtung::Eingang,
                if confirmation.is_some() {
                    mako_fristen::antwort::GENERATION_ASSIGNMENT_CONFIRMATION_PID
                } else {
                    mako_fristen::antwort::GENERATION_ASSIGNMENT_REFUSAL_PID
                },
                Some(message_ref),
            ),
            Self::AssignmentSent { reference } => (Richtung::Ausgang, 55_607, Some(reference)),
            Self::NoticeSent { .. } => (Richtung::Ausgang, 55_037, None),
            _ => return None,
        };
        Some(Verlauf {
            richtung,
            pid: Some(pid),
            message_ref: reference.map(|r| r.as_str().to_owned()),
        })
    }
}

fn announcement_outbox(m: &Announcement) -> PendingOutbox {
    PendingOutbox::typed(
        m.lfn.as_str(),
        &mako_engine::payload::CompleteUtilmdPayload {
            pid: 55_607,
            sender: m.nb.as_str().into(),
            receiver: m.lfn.as_str().into(),
            vorgangsnummer: m.reference.as_str().into(),
            nachricht: m.wire.clone(),
        },
    )
    .caused_by(0)
}

fn notice_cutoff(received: OffsetDateTime, start: Date) -> Result<OffsetDateTime, WorkflowError> {
    let row = mako_fristen::meldung::meldepflicht(55_607, 55_037)
        .ok_or_else(|| WorkflowError::rejected("missing 55607 Tranche notice deadline"))?;
    Ok(row.due_at(received, start, mako_fristen::HolidayCalendar::BdewMaKo))
}

fn window_open(state: &State, label: &str) -> bool {
    if state.overdue.iter().any(|past| past == label) {
        return false;
    }
    match label {
        ANSWER => state.phase == Phase::AwaitingAnswer,
        ASSIGN => matches!(state.phase, Phase::AwaitingAnswer | Phase::Assigning(_)),
        NOTICE => state.phase == Phase::Assigned && state.incumbents.len() > state.delivered.len(),
        _ => false,
    }
}

/// The NB's generation assignment.
#[derive(Clone, Copy, Default)]
pub struct WorkflowNb;

impl Workflow for WorkflowNb {
    type Command = Command;
    type Event = Event;
    type State = State;
    const DEADLINE_LABELS: &'static [&'static str] = &[ANSWER, ASSIGN, NOTICE];
    const FRIST_LABELS: &'static [&'static str] = Self::DEADLINE_LABELS;

    fn on_deadline(deadline: &Deadline, state: &State) -> Option<Command> {
        window_open(state, deadline.label()).then(|| Command::Expire(deadline.label().to_owned()))
    }
    fn apply(mut state: State, e: &Event) -> State {
        match e {
            Event::Announced {
                message,
                incumbents,
                reason,
            } => {
                state.announcement = Some(message.clone());
                state.incumbents.clone_from(incumbents);
                state.reason.clone_from(reason);
            }
            Event::AnnouncementDelivered { at } => {
                state.received = Some(*at);
                state.phase = Phase::AwaitingAnswer;
            }
            Event::AnswerReceived { confirmation, .. } => {
                state.phase = if confirmation.is_some() {
                    Phase::Assigned
                } else {
                    Phase::Refused
                }
            }
            Event::AssignmentSent { reference } => {
                state.assignment_reference = Some(reference.clone());
                state.phase = Phase::Assigning(reference.clone());
            }
            Event::AssignmentDelivered { .. } => state.phase = Phase::Assigned,
            Event::NoticeSent { .. } => {}
            Event::NoticeDelivered { tranche, .. } => state.delivered.push(tranche.clone()),
            Event::DeadlineElapsed { label } => state.overdue.push(label.clone()),
        }
        state
    }
    fn handle(state: &State, command: Command) -> Result<WorkflowOutput<Event>, WorkflowError> {
        use mako_fristen::HolidayCalendar::BdewMaKo;
        let invalid = || {
            WorkflowError::rejected(
                "generation assignment evidence does not match the outstanding step",
            )
        };
        if let Command::Expire(label) = command {
            return Ok(if window_open(state, &label) {
                vec![Event::DeadlineElapsed { label }]
            } else {
                vec![]
            }
            .into());
        }
        if let Command::Announce {
            message,
            incumbents,
            reason,
            now,
        } = command
        {
            let today = mako_fristen::berlin_date(now);
            let latest =
                mako_fristen::meldung::future_generation_announcement(message.start, BdewMaKo);
            if state.announcement.is_some()
                || message.original.is_some()
                || message.end.is_some_and(|end| end <= message.start)
                || !matches!(message.case.as_str(), "ZW9" | "ZX0" | "ZX1")
                || (message.case == "ZX1") != message.tranche.is_some()
                || !(reason == "ZC8" || reason == "ZG6" && message.case == "ZW9")
                || message.start > today
                    && (today != mako_fristen::berlin_date(latest) || now > latest)
                || incumbents.iter().enumerate().any(|(i, x)| {
                    x.tranche == message.malo
                        || x.supplier == message.lfn
                        || message.tranche.as_ref().is_some_and(|t| t != &x.tranche)
                        || incumbents[..i].iter().any(|p| p.tranche == x.tranche)
                })
            {
                return Err(invalid());
            }
            let outbox = announcement_outbox(&message);
            return Ok(WorkflowOutput::with_outbox(
                vec![Event::Announced {
                    message,
                    incumbents,
                    reason,
                }],
                vec![outbox],
            ));
        }
        let m = state.announcement.as_ref().ok_or_else(invalid)?;
        let mut events = Vec::new();
        match command {
            Command::Delivered {
                pid: 55_607,
                reference,
                recipient,
                at,
            } if recipient == m.lfn && reference == m.reference => {
                if state.received.is_some() {
                    return Ok(vec![].into());
                }
                let (due, end) =
                    mako_fristen::meldung::generation_assignment_window(at, m.start, BdewMaKo);
                return Ok(WorkflowOutput::with_outbox_and_deadlines(
                    vec![Event::AnnouncementDelivered { at }],
                    vec![],
                    vec![
                        PendingDeadline::new(ANSWER, due),
                        PendingDeadline::new(ASSIGN, end),
                    ],
                ));
            }
            Command::Answer {
                confirmation,
                nb,
                lfn,
                case,
                reference,
                message_ref,
                at,
            } => {
                let received = state.received.ok_or_else(invalid)?;
                let (due, _) = mako_fristen::meldung::generation_assignment_window(
                    received, m.start, BdewMaKo,
                );
                if state.phase != Phase::AwaitingAnswer
                    || nb != m.nb
                    || lfn != m.lfn
                    || confirmation.as_ref().is_some_and(|c| {
                        c.start != m.start || c.end != m.end || c.bilanzkreis.is_empty()
                    })
                    || case != m.case
                    || reference != m.reference
                    || at < received
                    || at > due
                {
                    return Err(invalid());
                }
                let accepted = confirmation.is_some();
                events.push(Event::AnswerReceived {
                    confirmation,
                    message_ref,
                    at,
                });
                if !accepted {
                    return Ok(events.into());
                }
            }
            Command::AssignOnSilence { message, now } => {
                let (from, to) = mako_fristen::meldung::generation_assignment_window(
                    state.received.ok_or_else(invalid)?,
                    m.start,
                    BdewMaKo,
                );
                if state.phase != Phase::AwaitingAnswer
                    || now < from
                    || now > to
                    || message.nb != m.nb
                    || message.lfn != m.lfn
                    || message.malo != m.malo
                    || message.tranche != m.tranche
                    || message.case != m.case
                    || message.start != m.start
                    || message.end != m.end
                    || message.original.as_ref() != Some(&m.reference)
                    || message.reference == m.reference
                {
                    return Err(invalid());
                }
                return Ok(WorkflowOutput::with_outbox(
                    vec![Event::AssignmentSent {
                        reference: message.reference.clone(),
                    }],
                    vec![announcement_outbox(&message)],
                ));
            }
            Command::Delivered {
                pid: 55_607,
                reference,
                recipient,
                at,
            } if recipient == m.lfn
                && matches!(&state.phase,Phase::Assigning(r) if r == &reference) =>
            {
                let (_, end) = mako_fristen::meldung::generation_assignment_window(
                    state.received.ok_or_else(invalid)?,
                    m.start,
                    BdewMaKo,
                );
                if at > end && window_open(state, ASSIGN) {
                    events.push(Event::DeadlineElapsed {
                        label: ASSIGN.to_owned(),
                    });
                }
                events.push(Event::AssignmentDelivered { at });
            }
            Command::Delivered {
                pid: 55_607,
                reference,
                recipient,
                ..
            } if state.phase == Phase::Assigned
                && state.assignment_reference.as_ref() == Some(&reference)
                && recipient == m.lfn =>
            {
                return Ok(vec![].into());
            }
            Command::Delivered {
                pid: 55_037,
                reference,
                recipient,
                at,
            } if state.phase == Phase::Assigned => {
                let incumbent = state
                    .incumbents
                    .iter()
                    .find(|x| x.tranche.as_str() == reference.as_str() && x.supplier == recipient)
                    .ok_or_else(invalid)?;
                if !state.delivered.contains(&incumbent.tranche) {
                    if at > notice_cutoff(state.received.ok_or_else(invalid)?, m.start)?
                        && window_open(state, NOTICE)
                    {
                        events.push(Event::DeadlineElapsed {
                            label: NOTICE.to_owned(),
                        });
                    }
                    events.push(Event::NoticeDelivered {
                        tranche: incumbent.tranche.clone(),
                        at,
                    });
                }
                return Ok(events.into());
            }
            _ => return Err(invalid()),
        }
        let deadline = notice_cutoff(state.received.ok_or_else(invalid)?, m.start)?;
        let mut outbox = Vec::new();
        for x in &state.incumbents {
            let payload = crate::zuordnungsmeldung::meldung_payload(
                crate::Zuordnungsmeldung::Beendigung,
                &m.nb,
                &x.supplier,
                &x.tranche,
                Some(crate::zuordnungsmeldung::LOC_TRANCHE),
                &state.reason,
                Some(&m.start.to_string()),
                &[],
                None,
            );
            outbox
                .push(PendingOutbox::typed(x.supplier.as_str(), &payload).caused_by(events.len()));
            events.push(Event::NoticeSent {
                tranche: x.tranche.clone(),
                supplier: x.supplier.clone(),
            });
        }
        let deadlines = if outbox.is_empty() {
            vec![]
        } else {
            vec![PendingDeadline::new(NOTICE, deadline)]
        };
        Ok(WorkflowOutput::with_outbox_and_deadlines(
            events, outbox, deadlines,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::{date, datetime};

    const TRANSMITTED: OffsetDateTime = datetime!(2026-03-27 10:00 UTC);

    fn message(case: &str, start: Date) -> Announcement {
        Announcement {
            nb: MarktpartnerCode::new("9900357000004"),
            lfn: MarktpartnerCode::new("9900123456789"),
            malo: MaLo::new("51238696781"),
            tranche: (case == "ZX1").then(|| MaLo::new("51238696012")),
            case: case.into(),
            reference: MessageRef::new("OPEN"),
            original: None,
            start,
            end: None,
            wire: "profile-checked by makod".into(),
        }
    }

    fn roster(message: &Announcement) -> Vec<PreviousSupplier> {
        let ids = if message.tranche.is_some() {
            vec!["51238696012"]
        } else {
            vec!["51238696012", "51111111111"]
        };
        ids.into_iter()
            .map(|id| PreviousSupplier {
                tranche: MaLo::new(id),
                supplier: MarktpartnerCode::new("9905550000005"),
            })
            .collect()
    }
    fn fold(s: State, out: &WorkflowOutput<Event>) -> State {
        out.events.iter().fold(s, WorkflowNb::apply)
    }
    fn opening(m: &Announcement) -> State {
        let s = State::default();
        let out = WorkflowNb::handle(
            &s,
            Command::Announce {
                message: m.clone(),
                incumbents: roster(m),
                reason: "ZC8".into(),
                now: TRANSMITTED,
            },
        )
        .unwrap();
        assert_eq!(out.outbox.len(), 1);
        assert!(out.deadlines.is_empty());
        fold(s, &out)
    }
    fn delivered(m: &Announcement, at: OffsetDateTime) -> Command {
        Command::Delivered {
            pid: 55_607,
            reference: m.reference.clone(),
            recipient: m.lfn.clone(),
            at,
        }
    }
    fn answer(m: &Announcement, accepted: bool, at: OffsetDateTime) -> Command {
        Command::Answer {
            confirmation: accepted.then(|| Confirmation {
                start: m.start,
                end: m.end,
                bilanzkreis: "11XBK-EEG------Q".into(),
            }),
            nb: m.nb.clone(),
            lfn: m.lfn.clone(),
            case: m.case.clone(),
            reference: m.reference.clone(),
            message_ref: MessageRef::new("REPLY"),
            at,
        }
    }
    #[test]
    fn each_case_releases_only_confirmed_tranchen_on_the_original_receipt_clock() {
        for case in ["ZW9", "ZX0", "ZX1"] {
            for (start, answer_due, notice_due) in [
                (
                    date!(2026 - 03 - 30),
                    datetime!(2026-03-27 14:00 UTC),
                    datetime!(2026-03-27 16:00 UTC),
                ),
                (
                    date!(2026 - 03 - 27),
                    datetime!(2026-03-30 13:00 UTC),
                    datetime!(2026-03-30 15:00 UTC),
                ),
            ] {
                let m = message(case, start);
                let s = opening(&m);
                assert!(WorkflowNb::handle(&s, answer(&m, true, TRANSMITTED)).is_err());
                let out = WorkflowNb::handle(&s, delivered(&m, TRANSMITTED)).unwrap();
                assert_eq!(out.deadlines[0].due_at, answer_due);
                let s = fold(s, &out);
                assert!(
                    WorkflowNb::handle(&s, delivered(&m, answer_due))
                        .unwrap()
                        .is_empty()
                );
                let mut foreign = m.clone();
                foreign.reference = MessageRef::new("OTHER");
                assert!(WorkflowNb::handle(&s, answer(&foreign, true, TRANSMITTED)).is_err());
                foreign = m.clone();
                foreign.lfn = MarktpartnerCode::new("9900000000002");
                assert!(WorkflowNb::handle(&s, answer(&foreign, true, TRANSMITTED)).is_err());
                assert!(
                    WorkflowNb::handle(&s, answer(&m, false, answer_due))
                        .unwrap()
                        .outbox
                        .is_empty()
                );
                assert!(
                    WorkflowNb::handle(
                        &s,
                        answer(&m, true, answer_due + time::Duration::nanoseconds(1))
                    )
                    .is_err()
                );
                let out = WorkflowNb::handle(&s, answer(&m, true, answer_due)).unwrap();
                assert_eq!(out.deadlines[0].due_at, notice_due);
                assert_eq!(out.outbox.len(), roster(&m).len());
                let mut pending = fold(s, &out);
                let late =
                    WorkflowNb::handle(&pending, Command::Expire(NOTICE.to_owned())).unwrap();
                assert!(
                    matches!(late.events.as_slice(),[Event::DeadlineElapsed{label}] if label==NOTICE)
                );
                assert!(late.outbox.is_empty());
                assert_eq!(fold(pending.clone(), &late).delivered.len(), 0);
                for o in out.outbox {
                    assert_eq!(o.payload["pid"], 55_037);
                    assert_eq!(o.payload["process_date"], start.to_string());
                    let cmd = Command::Delivered {
                        pid: 55_037,
                        reference: MessageRef::new(o.payload["malo"].as_str().unwrap()),
                        recipient: MarktpartnerCode::new(o.recipient.to_string()),
                        at: notice_due,
                    };
                    assert!(window_open(&pending, NOTICE));
                    let evidence = WorkflowNb::handle(&pending, cmd.clone()).unwrap();
                    pending = fold(pending, &evidence);
                    assert!(WorkflowNb::handle(&pending, cmd).unwrap().is_empty());
                }
                assert!(!window_open(&pending, NOTICE));
            }
        }
    }
    #[test]
    fn silence_requires_a_distinct_linked_step_three_and_its_own_receipt() {
        let m = message("ZW9", date!(2026 - 03 - 30));
        let s = opening(&m);
        let s = fold(
            s.clone(),
            &WorkflowNb::handle(&s, delivered(&m, TRANSMITTED)).unwrap(),
        );
        let mut step = m.clone();
        step.reference = MessageRef::new("NEXT");
        step.original = Some(m.reference.clone());
        let assign = |message: Announcement, now| Command::AssignOnSilence { message, now };
        let opens = datetime!(2026-03-27 14:00 UTC);
        let closes = datetime!(2026-03-27 15:00 UTC);
        let mut other = step.clone();
        other.original = Some(MessageRef::new("OTHER"));
        assert!(WorkflowNb::handle(&s, assign(other, opens)).is_err());
        assert!(
            WorkflowNb::handle(
                &s,
                assign(step.clone(), opens - time::Duration::nanoseconds(1))
            )
            .is_err()
        );
        assert!(
            WorkflowNb::handle(
                &s,
                assign(step.clone(), closes + time::Duration::nanoseconds(1))
            )
            .is_err()
        );
        let out = WorkflowNb::handle(&s, assign(step.clone(), opens)).unwrap();
        assert_eq!(out.outbox.len(), 1);
        assert_eq!(out.outbox[0].payload["pid"], 55_607);
        let pending = fold(s, &out);
        assert!(
            WorkflowNb::handle(&pending, delivered(&m, opens))
                .unwrap()
                .is_empty()
        );
        assert!(WorkflowNb::handle(&pending, answer(&m, true, opens)).is_err());
        let out = WorkflowNb::handle(&pending, delivered(&step, closes)).unwrap();
        assert_eq!(out.outbox.len(), 2);
        let done = fold(pending, &out);
        assert!(
            WorkflowNb::handle(&done, delivered(&step, closes))
                .unwrap()
                .is_empty()
        );
    }
}
