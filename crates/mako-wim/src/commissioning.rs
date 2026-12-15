//! Verpflichtung gMSB, WiM Strom Teil 1 Kap. 2.5.2, pp. 38–39, and AWH WiM Gas 2.0 Kap. 3.8.2, pp. 39–40.

use mako_engine::{
    deadline::Deadline,
    envelope::{Richtung, Verlauf},
    error::WorkflowError,
    ids::{DeadlineId, ProcessId},
    types::{MarktpartnerCode, MeLo, MessageRef},
    workflow::{CommandPayload, EventPayload, PendingDeadline, Workflow, WorkflowOutput},
};
use serde::{Deserialize, Serialize};
use time::{Date, OffsetDateTime};

/// The gMSB commissioning the equipment change or takeover.
pub const WORKFLOW_NAME: &str = "wim-gmsb-commissioning";
/// The latest transmission day of the first equipment change or takeover request.
pub const WINDOW_LABEL: &str = "wim-gmsb-commissioning-frist";

/// Addressed NB instruction and its provisional or shifted assignment end.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Commitment {
    /// Sector of the original UTILMD.
    pub sector: mako_engine::types::Sparte,
    /// Issuing NB.
    pub nb: MarktpartnerCode,
    /// Responsible gMSB.
    pub gmsb: MarktpartnerCode,
    /// Messlokation affected by the obligation.
    pub melo: MeLo,
    /// BGM document containing the instruction.
    pub document: String,
    /// IDE+24 of the NB's instruction.
    pub transaction: String,
    /// NB's SG4 DTM+76.
    pub assignment_end: Date,
}

impl Commitment {
    /// Indexed identity of an NB transaction within the addressed gMSB.
    #[must_use]
    pub fn key(&self) -> String {
        format!(
            "wim-commissioning:{}:{}:{}:{}",
            self.sector, self.nb, self.gmsb, self.transaction
        )
    }

    /// The inclusive end of the last permitted Berlin transmission day.
    ///
    /// # Errors
    /// The rule or the business-day window is unavailable.
    #[must_use = "retain the published commissioning deadline"]
    pub fn deadline(&self) -> Result<OffsetDateTime, WorkflowError> {
        use mako_fristen::vorlauf::{VorlaufShape, vorlauf};
        let Some(VorlaufShape::LatestWerktageBefore(days)) =
            vorlauf("wim.gmsb-uebernahme-anstoss").map(|entry| entry.shape)
        else {
            return Err(WorkflowError::rejected("missing gMSB commissioning rule"));
        };
        mako_fristen::checked_sub_werktage(
            self.assignment_end,
            days,
            mako_fristen::HolidayCalendar::BdewMaKo,
        )
        .map(mako_fristen::end_of_day_berlin)
        .ok_or_else(|| WorkflowError::rejected("assignment end outside the commissioning calendar"))
    }

    /// The start must address the incumbent MSB for this Messlokation and request a transfer inside the published corridor.
    ///
    /// # Errors
    /// The equipment request, its recipient or its transfer date conflicts with the instruction.
    #[must_use = "validate before issuing the linked market document"]
    pub fn check_start(&self, step: &EquipmentRequest) -> Result<(), WorkflowError> {
        if !matches!(step.pid, 17009 | 35001)
            || step.gmsb != self.gmsb
            || step.melo != self.melo
            || step.incumbent == step.gmsb
            || step.incumbent.as_str().is_empty()
            || step.document.as_str().trim().is_empty()
        {
            return Err(WorkflowError::rejected(
                "equipment request does not match the addressed commitment",
            ));
        }
        let corridor = mako_fristen::vorlauf::realisierungskorridor(
            self.assignment_end,
            mako_fristen::HolidayCalendar::BdewMaKo,
        )
        .ok_or_else(|| {
            WorkflowError::rejected("assignment end outside the realisation calendar")
        })?;
        if !corridor.contains(&step.transfer_date) {
            return Err(WorkflowError::rejected(format!(
                "requested transfer must be between {} and {}",
                corridor.start(),
                corridor.end()
            )));
        }
        Ok(())
    }
}

/// The assigned MSB in SEQ+Z18 (UTILMD AHB Strom 2.2 ch. 10.3 p. 775, Gas 1.2 ch. 6.3 p. 263).
pub(crate) fn self_assignment(
    sector: mako_engine::types::Sparte,
    master: &mako_engine::payload::Stammdaten,
    melo: &MeLo,
    gmsb: &MarktpartnerCode,
) -> Result<bool, WorkflowError> {
    let mut assigned = None;
    for block in master.bloecke.iter().filter(|b| {
        b.seq == "Z18"
            && b.segmente.iter().any(|s| {
                s.tag == "RFF"
                    && s.elemente
                        .first()
                        .is_some_and(|e| e.len() == 2 && e[0] == "Z19" && e[1] == melo.as_str())
            })
    }) {
        let mut in_parties = false;
        for seg in &block.segmente {
            if seg.tag != "CAV" {
                in_parties = seg.tag == "CCI"
                    && seg
                        .elemente
                        .get(2)
                        .and_then(|e| e.first())
                        .is_some_and(|e| e == "ZB3");
                continue;
            }
            if !in_parties {
                continue;
            }
            let components = seg.elemente.first().map_or(&[][..], Vec::as_slice);
            if components.first().is_none_or(|kind| kind != "Z91") {
                continue;
            }
            use mako_engine::types::Sparte;
            let own = match (sector, components) {
                (Sparte::Strom, [_, mp, _, role, basis])
                    if mp == gmsb.as_str() && role == "Z39" && basis == "Z19" =>
                {
                    true
                }
                (Sparte::Strom, [_, mp, _, role, basis])
                    if !mp.is_empty()
                        && mp != gmsb.as_str()
                        && matches!(role.as_str(), "Z40" | "Z41")
                        && basis == "Z20" =>
                {
                    false
                }
                (Sparte::Gas, [_, mp, _, basis]) if mp == gmsb.as_str() && basis == "Z19" => true,
                (Sparte::Gas, [_, mp, _, basis])
                    if !mp.is_empty() && mp != gmsb.as_str() && basis == "Z20" =>
                {
                    false
                }
                _ => {
                    return Err(WorkflowError::rejected(
                        "the positive assignment must identify the gMSB taking over or the incumbent's continued assignment",
                    ));
                }
            };
            if assigned.replace(own).is_some() {
                return Err(WorkflowError::rejected(
                    "ambiguous Messlokation MSB assignment in 55169",
                ));
            }
        }
    }
    assigned.ok_or_else(|| {
        WorkflowError::rejected("missing addressed Messlokation MSB assignment in 55169")
    })
}

/// The equipment process whose actual addressed first message discharges the duty.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EquipmentRequest {
    /// ORDERS 17009 or REQOTE 35001.
    pub pid: u32,
    /// Original BGM DE 1004.
    pub document: MessageRef,
    /// MSBN acting as gMSB.
    pub gmsb: MarktpartnerCode,
    /// Incumbent MSB of the Messlokation.
    pub incumbent: MarktpartnerCode,
    /// Addressed Messlokation.
    pub melo: MeLo,
    /// Requested date in the realisation corridor.
    pub transfer_date: Date,
}

/// Lifecycle of the gMSB sender's duty.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(tag = "status", content = "data")]
pub enum CommissioningState {
    /// No source instruction.
    #[default]
    New,
    /// An actual first request is owed.
    Open(Commitment),
    /// The deadline passed and an actual request is still owed.
    Overdue(Commitment),
    /// The market received the first causally linked equipment request.
    Started {
        /// Original addressed commitment.
        commitment: Commitment,
        /// Actual first market request.
        request: EquipmentRequest,
        /// Originating equipment process.
        child: ProcessId,
        /// Recipient's documented receipt.
        #[serde(with = "time::serde::rfc3339")]
        received_at: OffsetDateTime,
    },
}

impl CommissioningState {
    pub(crate) fn status(&self) -> &'static str {
        match self {
            Self::New => "New",
            Self::Open(_) => "GmsbCommissioning",
            Self::Overdue(_) => "FristAbgelaufen",
            Self::Started { .. } => "EquipmentStarted",
        }
    }

    /// The retained original including a settled obligation.
    #[must_use]
    pub fn commitment(&self) -> Option<&Commitment> {
        match self {
            Self::New => None,
            Self::Open(c) | Self::Overdue(c) | Self::Started { commitment: c, .. } => Some(c),
        }
    }
}

/// Facts retained on the gMSB obligation.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", content = "data")]
pub enum CommissioningEvent {
    /// The NB's validated instruction makes the gMSB responsible.
    Committed(Commitment),
    /// An already applied instruction reached this party again.
    Redelivered,
    /// The first equipment request reached its market recipient.
    Started {
        /// Originating equipment process.
        child: ProcessId,
        /// Addressed equipment request.
        request: EquipmentRequest,
        /// First market receipt.
        #[serde(with = "time::serde::rfc3339")]
        received_at: OffsetDateTime,
    },
    /// No evidenced first request reached the incumbent in time.
    Overdue(DeadlineId),
}

impl EventPayload for CommissioningEvent {
    fn event_type(&self) -> &'static str {
        match self {
            Self::Committed(_) => "WimCommissioningCommitted",
            Self::Redelivered => "WimCommissioningRedelivered",
            Self::Started { .. } => "WimCommissioningStarted",
            Self::Overdue(_) => "WimCommissioningOverdue",
        }
    }
    fn verlauf(&self) -> Option<Verlauf> {
        match self {
            Self::Committed(c) => Some(Verlauf {
                richtung: Richtung::Eingang,
                pid: Some(match c.sector {
                    mako_engine::types::Sparte::Strom => 55168,
                    mako_engine::types::Sparte::Gas => 44168,
                }),
                message_ref: Some(c.transaction.clone()),
            }),
            Self::Started { request, .. } => Some(Verlauf {
                richtung: Richtung::Ausgang,
                pid: Some(request.pid),
                message_ref: Some(request.document.as_str().into()),
            }),
            Self::Redelivered | Self::Overdue(_) => None,
        }
    }
}

/// Trusted source and transport commands.
#[derive(Debug, Clone)]
#[cfg_attr(feature = "testing", derive(serde::Serialize, serde::Deserialize))]
pub enum CommissioningCommand {
    /// Open using the original addressed commitment.
    Open(Commitment),
    /// Discharge from the child process's retained market receipt.
    RecordStart {
        /// Originating equipment process.
        child: ProcessId,
        /// 17009 or 35001 as sent.
        request: EquipmentRequest,
        /// Physical delivery instant.
        received_at: OffsetDateTime,
    },
    /// Fire the commissioning deadline.
    Timeout(DeadlineId),
}
impl CommandPayload for CommissioningCommand {}

/// Owing gMSB and its linked equipment request.
pub struct WimCommissioningWorkflow;
impl Workflow for WimCommissioningWorkflow {
    type State = CommissioningState;
    type Event = CommissioningEvent;
    type Command = CommissioningCommand;
    const DEADLINE_LABELS: &'static [&'static str] = &[WINDOW_LABEL];
    const FRIST_LABELS: &'static [&'static str] = Self::DEADLINE_LABELS;
    fn on_deadline(deadline: &Deadline, state: &Self::State) -> Option<Self::Command> {
        (deadline.label() == WINDOW_LABEL && matches!(state, CommissioningState::Open(_)))
            .then(|| CommissioningCommand::Timeout(deadline.deadline_id()))
    }
    fn apply(state: Self::State, event: &Self::Event) -> Self::State {
        match (event, state) {
            (CommissioningEvent::Committed(c), _) => CommissioningState::Open(c.clone()),
            (CommissioningEvent::Overdue(_), CommissioningState::Open(c)) => {
                CommissioningState::Overdue(c)
            }
            (
                CommissioningEvent::Started {
                    child,
                    request,
                    received_at,
                },
                CommissioningState::Open(commitment) | CommissioningState::Overdue(commitment),
            ) => CommissioningState::Started {
                commitment,
                child: *child,
                request: request.clone(),
                received_at: *received_at,
            },
            (_, other) => other,
        }
    }
    fn handle(
        state: &Self::State,
        command: Self::Command,
    ) -> Result<WorkflowOutput<Self::Event>, WorkflowError> {
        match command {
            CommissioningCommand::Open(c) => {
                if let Some(previous) = state.commitment() {
                    return if previous == &c {
                        Ok(vec![CommissioningEvent::Redelivered].into())
                    } else {
                        Err(WorkflowError::rejected(
                            "the NB transaction already has a different commitment",
                        ))
                    };
                }
                if c.nb == c.gmsb
                    || c.nb.as_str().is_empty()
                    || c.gmsb.as_str().is_empty()
                    || c.melo.as_str().is_empty()
                    || c.transaction.trim().is_empty()
                {
                    return Err(WorkflowError::rejected(
                        "the commitment requires its parties, MeLo and NB transaction",
                    ));
                }
                let deadline = PendingDeadline::new(WINDOW_LABEL, c.deadline()?);
                Ok(WorkflowOutput::with_outbox_and_deadline(
                    vec![CommissioningEvent::Committed(c)],
                    vec![],
                    deadline,
                ))
            }
            CommissioningCommand::RecordStart {
                request,
                child,
                received_at,
            } => {
                let c = state
                    .commitment()
                    .ok_or_else(|| WorkflowError::rejected("no original gMSB commitment"))?;
                c.check_start(&request)?;
                if matches!(state, CommissioningState::Started { .. }) {
                    return Ok(vec![].into());
                }
                Ok(vec![CommissioningEvent::Started {
                    child,
                    request,
                    received_at,
                }]
                .into())
            }
            CommissioningCommand::Timeout(id) => {
                if matches!(state, CommissioningState::Open(_)) {
                    Ok(vec![CommissioningEvent::Overdue(id)].into())
                } else {
                    Ok(vec![].into())
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::{date, datetime};

    #[test]
    fn only_a_linked_equipment_start_discharges_the_fourth_werktag_window() {
        // fristen-and-deadlines/SR-035
        let source = Commitment {
            document: "BGM-TEST-1".into(),
            sector: mako_engine::types::Sparte::Strom,
            nb: MarktpartnerCode::new("9900077000006"),
            gmsb: MarktpartnerCode::new("9900357000004"),
            melo: MeLo::new("DE0001000001234567890000000000001"),
            transaction: "NB-44".into(),
            assignment_end: date!(2027 - 04 - 02),
        };
        let open = |state: &CommissioningState, source: &Commitment| {
            WimCommissioningWorkflow::handle(state, CommissioningCommand::Open(source.clone()))
        };
        let output = open(&CommissioningState::New, &source).unwrap();
        assert_eq!(output.deadlines.len(), 1);
        assert_eq!(output.deadlines[0].label, WINDOW_LABEL);
        assert_eq!(
            output.deadlines[0].due_at,
            mako_fristen::end_of_day_berlin(date!(2027 - 03 - 25))
        );
        let pending = WimCommissioningWorkflow::apply(CommissioningState::New, &output.events[0]);
        assert!(open(&pending, &source).unwrap().deadlines.is_empty());
        let mut shifted = source.clone();
        shifted.assignment_end = date!(2027 - 04 - 09);
        assert!(open(&pending, &shifted).is_err());
        assert_eq!(
            shifted.deadline().unwrap(),
            mako_fristen::end_of_day_berlin(date!(2027 - 04 - 05))
        );
        let request = EquipmentRequest {
            pid: 17009,
            document: MessageRef::new("GW-7"),
            gmsb: source.gmsb.clone(),
            incumbent: MarktpartnerCode::new("9905550000005"),
            melo: source.melo.clone(),
            transfer_date: source.assignment_end,
        };
        let child = ProcessId::new();
        let start = |state: &CommissioningState, req: EquipmentRequest| {
            WimCommissioningWorkflow::handle(
                state,
                CommissioningCommand::RecordStart {
                    child,
                    request: req,
                    received_at: datetime!(2027-03-30 10:00 UTC),
                },
            )
        };
        let mut wrong = request.clone();
        wrong.pid = 17001;
        assert!(start(&pending, wrong).is_err());
        let mut wrong = request.clone();
        wrong.transfer_date = date!(2027 - 04 - 30);
        assert!(start(&pending, wrong).is_err());
        let mut wrong = request.clone();
        wrong.melo = MeLo::new("DE0000011000000000000000012345678");
        assert!(start(&pending, wrong).is_err());
        let lapse = WimCommissioningWorkflow::handle(
            &pending,
            CommissioningCommand::Timeout(DeadlineId::new()),
        )
        .unwrap();
        assert!(lapse.outbox.is_empty());
        let overdue = WimCommissioningWorkflow::apply(pending, &lapse.events[0]);
        assert!(matches!(overdue, CommissioningState::Overdue(_)));
        for pid in [17009, 35001] {
            let req = EquipmentRequest {
                pid,
                ..request.clone()
            };
            let output = start(&overdue, req.clone()).unwrap();
            let settled = WimCommissioningWorkflow::apply(overdue.clone(), &output.events[0]);
            assert!(
                matches!(&settled, CommissioningState::Started { child: id, request, .. } if *id == child && request == &req)
            );
            assert!(start(&settled, req).unwrap().events.is_empty());
            assert!(open(&settled, &source).unwrap().deadlines.is_empty());
        }
    }
}
