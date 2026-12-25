//! The LF side of the Sperrprozesse, one workflow for both Sparten.
//!
//! The LF issues a Sperrauftrag (ORDERS 17115) or Entsperrauftrag (17117) to
//! the NB. ORDRSP 19116/19117 answers the order, IFTSTA 21039 reports its
//! execution outcome, and an LF cancellation (ORDCHG 39000) has a separate
//! ORDRSP 19128/19129.
//!
//! Strom: BK6-24-174 GPKE Teil 2 Kap. 3.5.1–3.5.3, S. 103–115. Gas:
//! BDEW-AWH Sperrprozesse Gas V1.0 Kap. 3.2–3.4, S. 5–23. The two describe the
//! same steps over the same Prüfidentifikatoren; what differs is the
//! [`SperrSparte`]: the Sparte the ORDERS states, the Entscheidungsbäume the
//! 21039 names and the label of the answer window.

use std::marker::PhantomData;

use crate::envelope::{Richtung, Verlauf};
use crate::types::{Pruefidentifikator, Sparte};
use crate::{
    error::WorkflowError,
    ids::DeadlineId,
    outbox::PendingOutbox,
    types::{MaLo, MarktpartnerCode, MessageRef},
    workflow::{CommandPayload, EventPayload, Workflow, WorkflowOutput},
};

// ── PID set ───────────────────────────────────────────────────────────────────

/// Outbound PIDs that start a [`SperrungLfWorkflow`] (LF sends to NB). Only the
/// NB side receives them.
pub const SPERRUNG_ANFRAGE_PIDS: &[u32] = &[
    17115, // Sperrauftrag (LF → NB)
    17117, // Entsperrauftrag (LF → NB)
];

/// ORDRSP inbound response PIDs the LF receives from the NB after sending Sperrauftrag.
///
/// - 19116: Bestätigung Sperr-/Entsperrauftrag (NB → LF)
/// - 19117: Ablehnung Sperr-/Entsperrauftrag (NB → LF)
pub const ORDRSP_SPERRUNG_PIDS: &[u32] = &[19116, 19117];

/// ORDRSP inbound response PIDs the LF receives from the NB after Stornierung.
///
/// - 19128: Bestätigung Stornierung Sperr-/Entsperrauftrag (NB → LF)
/// - 19129: Ablehnung Stornierung Sperr-/Entsperrauftrag (NB → LF)
pub const ORDRSP_STORNO_PIDS: &[u32] = &[19128, 19129];

/// IFTSTA inbound PID: Auftragsstatus (Sperren/Entsperren) from NB → LF.
///
/// 21039 is sent by the NB after executing the Sperrung/Entsperrung.
pub const IFTSTA_SPERRUNG_PID: Pruefidentifikator = Pruefidentifikator::const_new(21039);

/// What a Sparte changes in the LF's Sperrprozess.
pub trait SperrSparte: Send + Sync + 'static {
    /// The Sparte the outbound ORDERS and ORDCHG state.
    const SPARTE: Sparte;
    /// The name the workflow is registered and stored under.
    const WORKFLOW_NAME: &'static str;
    /// Label of the NB's answer window on the order — 1 WT, read by the caller
    /// from the 17115 / 17117 rows of `mako_fristen::antwort`.
    const ANTWORT_WINDOW_LABEL: &'static str;
}

// ── Domain data ───────────────────────────────────────────────────────────────

/// Contact and timing retained for a retry of the original commission.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CommissioningFacts {
    /// LF contact named in CTA.
    pub contact_name: Box<str>,
    /// COM qualifier and address, in the order sent.
    pub contact_channels: Vec<(Box<str>, Box<str>)>,
    /// Timing basis for the original order.
    pub timing: crate::payload::SupplierOrderTiming,
}

impl From<&crate::payload::SupplierInstruction> for CommissioningFacts {
    fn from(instruction: &crate::payload::SupplierInstruction) -> Self {
        Self {
            contact_name: instruction.contact.name.clone(),
            contact_channels: instruction
                .contact
                .channels
                .iter()
                .map(|channel| (channel.qualifier.clone(), channel.address.clone()))
                .collect(),
            timing: instruction.timing,
        }
    }
}

/// Business data captured when the LF initiates a Sperrauftrag.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SperrungAuftragData {
    /// Commissioning facts kept for an exact retry of this original.
    pub instruction: CommissioningFacts,
    /// Commissioning time at wire minute precision.
    #[serde(with = "time::serde::rfc3339")]
    pub issued_at: time::OffsetDateTime,
    /// Issuing LF named in the original ORDERS.
    pub lf_mp_id: MarktpartnerCode,
    /// MaLo of the supply point.
    pub location_id: MaLo,
    /// MP-ID of the NB that will execute the Sperrung.
    pub nb_mp_id: MarktpartnerCode,
    /// BDEW Prüfidentifikator of the outbound ORDERS (17115 or 17117).
    pub pruefidentifikator: Pruefidentifikator,
    /// EDIFACT message reference of the outbound ORDERS.
    pub message_ref: MessageRef,
}

// ── Domain events ─────────────────────────────────────────────────────────────

/// Result reported in IFTSTA AHB 2.1 chapter 7.2, pp. 46–47, SG15 STS DE 4405.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ExecutionStatus {
    /// Z14 — the NB carried out the order.
    Executed,
    /// Z13 — the NB reports unsuccessful execution.
    Failed,
    /// Z32 — the NB refused a Sperrung.
    Rejected,
}

impl ExecutionStatus {
    /// The order and outcome an LF-facing 21039 states, or `None` for a
    /// combination `sparte` does not publish.
    ///
    /// EBD 4.3: Strom `E_0472`/`E_0501`/`E_0499` (Kap. 6.12.3–4, S. 244–246 and
    /// Kap. 6.13.2, S. 249), Gas `E_1003`/`E_1002`/`E_1005` (Kap. 18.2.3–4,
    /// S. 815–817 and Kap. 18.3.2, S. 820).
    #[must_use]
    pub fn from_sts(
        sparte: Sparte,
        operation: &str,
        status: &str,
        code: &str,
        table: &str,
    ) -> Option<(u32, Self)> {
        let (ausfuehrung, ablehnung, entsperrung) = match sparte {
            Sparte::Strom => ("E_0472", "E_0501", "E_0499"),
            Sparte::Gas => ("E_1003", "E_1002", "E_1005"),
        };
        Some(match (operation, status, code) {
            ("Z37", "Z14", "A07") if table == ausfuehrung => (17115, Self::Executed),
            ("Z37", "Z13", "A01" | "A02" | "A03" | "A04" | "A05" | "A06" | "A08")
                if table == ausfuehrung =>
            {
                (17115, Self::Failed)
            }
            ("Z37", "Z32", "A01") if table == ablehnung => (17115, Self::Rejected),
            ("Z38", "Z14", "A01") if table == entsperrung => (17117, Self::Executed),
            ("Z38", "Z13", "A02") if table == entsperrung => (17117, Self::Failed),
            _ => return None,
        })
    }
}

/// Events emitted by the LF-side Sperrung workflow.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "type", content = "data")]
pub enum SperrungLfEvent {
    /// LF initiated a Sperrauftrag (ORDERS 17115 or Entsperrauftrag 17117).
    ///
    /// The ORDERS message is dispatched via the outbox at the same time.
    AuftragInitiiert {
        /// Contact and timing of the commissioned order.
        instruction: CommissioningFacts,
        /// Commissioning time at wire minute precision.
        #[serde(with = "time::serde::rfc3339")]
        issued_at: time::OffsetDateTime,
        /// Issuing LF named in the original ORDERS.
        lf_mp_id: MarktpartnerCode,
        /// MaLo of the supply point.
        location_id: MaLo,
        /// MP-ID of the NB.
        nb_mp_id: MarktpartnerCode,
        /// Prüfidentifikator (17115 = Sperrauftrag, 17117 = Entsperrauftrag).
        pruefidentifikator: Pruefidentifikator,
        /// EDIFACT message reference of the outbound ORDERS.
        message_ref: MessageRef,
    },
    /// ORDRSP 19116 (Bestätigung) or 19117 (Ablehnung) received from NB.
    OrdrsepEmpfangen {
        /// 19116 = Bestätigung, 19117 = Ablehnung.
        pruefidentifikator: Pruefidentifikator,
        /// `true` for 19116 (NB accepts and will execute), `false` for 19117 (NB rejects).
        is_confirmed: bool,
        /// EDIFACT message reference of the inbound ORDRSP.
        message_ref: MessageRef,
        /// MP-ID of the sending NB.
        sender: MarktpartnerCode,
    },
    /// The NB reports its execution outcome through IFTSTA 21039.
    IftstaAuftragsstatus {
        /// Completion time for success, document time for failure or refusal.
        #[serde(with = "time::serde::rfc3339")]
        outcome_at: time::OffsetDateTime,
        /// Outcome stated by the reporting NB.
        outcome: ExecutionStatus,
        /// Prüfidentifikator (always 21039).
        pruefidentifikator: Pruefidentifikator,
        /// EDIFACT message reference of the inbound IFTSTA.
        message_ref: MessageRef,
        /// MP-ID of the sending NB.
        sender: MarktpartnerCode,
    },
    /// LF sent a Stornierung (ORDCHG 39000) to cancel the pending Sperrauftrag.
    StornierungGesendet {
        /// The Prüfidentifikator the queued ORDCHG carries (39000).
        pid: u32,
        /// EDIFACT message reference of the outbound ORDCHG.
        message_ref: MessageRef,
    },
    /// ORDRSP 19128 (Bestätigung) or 19129 (Ablehnung Stornierung) received from NB.
    StornoOrdrsepEmpfangen {
        /// 19128 = Bestätigung, 19129 = Ablehnung.
        pruefidentifikator: Pruefidentifikator,
        /// `true` for 19128 (NB accepted cancellation), `false` for 19129 (cancellation rejected).
        is_confirmed: bool,
        /// EDIFACT message reference of the inbound ORDRSP.
        message_ref: MessageRef,
        /// MP-ID of the sending NB.
        sender: MarktpartnerCode,
    },
    /// A registered deadline expired before the NB responded.
    DeadlineExpired {
        /// Unique ID of the expired deadline.
        deadline_id: DeadlineId,
        /// Label identifying the deadline type.
        label: Box<str>,
    },
}

impl EventPayload for SperrungLfEvent {
    fn event_type(&self) -> &'static str {
        match self {
            Self::AuftragInitiiert { .. } => "SperrungLfAuftragInitiiert",
            Self::OrdrsepEmpfangen { .. } => "SperrungLfOrdrsepEmpfangen",
            Self::IftstaAuftragsstatus { .. } => "SperrungLfIftstaAuftragsstatus",
            Self::StornierungGesendet { .. } => "SperrungLfStornierungGesendet",
            Self::StornoOrdrsepEmpfangen { .. } => "SperrungLfStornoOrdrsepEmpfangen",
            Self::DeadlineExpired { .. } => "SperrungLfDeadlineExpired",
        }
    }

    fn verlauf(&self) -> Option<Verlauf> {
        match self {
            Self::AuftragInitiiert {
                pruefidentifikator,
                message_ref,
                ..
            } => Some(Verlauf {
                richtung: Richtung::Ausgang,
                pid: Some(pruefidentifikator.as_u32()),
                message_ref: Some(message_ref.as_str().to_owned()),
            }),
            Self::OrdrsepEmpfangen {
                pruefidentifikator,
                message_ref,
                ..
            }
            | Self::IftstaAuftragsstatus {
                pruefidentifikator,
                message_ref,
                ..
            }
            | Self::StornoOrdrsepEmpfangen {
                pruefidentifikator,
                message_ref,
                ..
            } => Some(Verlauf {
                richtung: Richtung::Eingang,
                pid: Some(pruefidentifikator.as_u32()),
                message_ref: Some(message_ref.as_str().to_owned()),
            }),
            Self::StornierungGesendet { pid, message_ref } => Some(Verlauf {
                richtung: Richtung::Ausgang,
                pid: Some(*pid),
                message_ref: Some(message_ref.as_str().to_owned()),
            }),
            Self::DeadlineExpired { .. } => None,
        }
    }
}

// ── Domain state ──────────────────────────────────────────────────────────────

/// Current state of a LF-side Sperrung process stream.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "status", content = "data")]
#[derive(Default)]
pub enum SperrungLfState {
    /// No events yet.
    #[default]
    New,
    /// Sperrauftrag sent outbound; awaiting NB's ORDRSP.
    AuftragGesendet(SperrungAuftragData),
    /// NB confirmed the Sperrauftrag (ORDRSP 19116); awaiting execution (IFTSTA 21039).
    OrdrsepBestaetigt(SperrungAuftragData),
    /// NB rejected the Sperrauftrag (ORDRSP 19117, terminal).
    OrdrsepAbgelehnt {
        /// The declined original remains addressable.
        order: SperrungAuftragData,
        /// Rejection reason from ORDRSP.
        reason: Option<String>,
    },
    /// IFTSTA 21039 received: NB has executed the Sperrung (terminal success).
    Ausgefuehrt(SperrungAuftragData),
    /// The NB reported unsuccessful execution via IFTSTA.
    ExecutionFailed(SperrungAuftragData),
    /// The NB reported a refused Sperrung via IFTSTA.
    ExecutionRefused(SperrungAuftragData),
    /// Stornierung sent; awaiting NB's Storno-ORDRSP (19128/19129).
    StornierungGesendet(SperrungAuftragData),
    /// NB accepted the Stornierung (ORDRSP 19128, terminal).
    StornoBestaetigt(SperrungAuftragData),
    /// The NB rejected the cancellation. The original order still awaits its outcome.
    StornoAbgelehnt(SperrungAuftragData),
    /// A window lapsed while the process still waited in `offen`, and no
    /// Festlegung gives that lapse an outcome.
    ///
    /// Neither GPKE Teil 2 Kap. 3.5.1.2 Nr. 2 nor the AWH Sperrprozesse Gas
    /// Kap. 3.2.2 Nr. 2 states a consequence of the NB missing its answer
    /// window. The lapse is a Frist breach for the operator to act on,
    /// not a rejection: every command `offen` accepts is still accepted — a
    /// late answer is still an answer — and the next event moves the process
    /// on from `offen`.
    FristAbgelaufen {
        /// Label of the lapsed window.
        label: String,
        /// The state the process was waiting in.
        offen: Box<SperrungLfState>,
    },
}

impl crate::workflow::OccupiesBusinessKey for SperrungLfState {
    fn occupies_business_key(&self) -> bool {
        match self {
            // Awaiting the NB: the ORDRSP for the Sperrauftrag, the IFTSTA
            // execution notice, or the ORDRSP for a Stornierung.
            Self::AuftragGesendet(_)
            | Self::OrdrsepBestaetigt(_)
            | Self::StornierungGesendet(_)
            | Self::StornoAbgelehnt(_) => true,
            // Every terminal outcome. `Ausgefuehrt` matters most: once the NB
            // has executed the Sperrung this process is done, and the
            // Entsperrung that follows — which reuses this workflow — must not
            // be refused as a duplicate.
            Self::New
            | Self::OrdrsepAbgelehnt { .. }
            | Self::ExecutionFailed(_)
            | Self::ExecutionRefused(_)
            | Self::Ausgefuehrt(_)
            | Self::StornoBestaetigt(_) => false,
            // A lapsed window leaves the Vorgang open.
            Self::FristAbgelaufen { offen, .. } => offen.occupies_business_key(),
        }
    }
}

impl SperrungLfState {
    /// Stable string label for the current variant.
    #[must_use]
    pub fn label(&self) -> &'static str {
        match self {
            Self::New => "New",
            Self::AuftragGesendet(_) => "AuftragGesendet",
            Self::OrdrsepBestaetigt(_) => "OrdrsepBestaetigt",
            Self::OrdrsepAbgelehnt { .. } => "OrdrsepAbgelehnt",
            Self::Ausgefuehrt(_) => "Ausgefuehrt",
            Self::ExecutionFailed(_) => "ExecutionFailed",
            Self::ExecutionRefused(_) => "ExecutionRefused",
            Self::StornierungGesendet(_) => "StornierungGesendet",
            Self::StornoBestaetigt(_) => "StornoBestaetigt",
            Self::StornoAbgelehnt(_) => "StornoAbgelehnt",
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

    /// Returns `true` if this is a terminal state.
    #[must_use]
    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            Self::OrdrsepAbgelehnt { .. }
                | Self::ExecutionFailed(_)
                | Self::ExecutionRefused(_)
                | Self::Ausgefuehrt(_)
                | Self::StornoBestaetigt(_)
        )
    }

    /// Return `Some(&SperrungAuftragData)` if the process has domain data.
    #[must_use]
    pub fn auftrag_data(&self) -> Option<&SperrungAuftragData> {
        match self {
            Self::AuftragGesendet(d)
            | Self::OrdrsepBestaetigt(d)
            | Self::Ausgefuehrt(d)
            | Self::StornierungGesendet(d)
            | Self::StornoBestaetigt(d)
            | Self::StornoAbgelehnt(d) => Some(d),
            Self::FristAbgelaufen { offen, .. } => offen.auftrag_data(),
            Self::ExecutionFailed(order)
            | Self::ExecutionRefused(order)
            | Self::OrdrsepAbgelehnt { order, .. } => Some(order),
            Self::New => None,
        }
    }
}

// ── Domain commands ───────────────────────────────────────────────────────────

/// Commands for the LF-side Sperrung workflow.
#[derive(Clone)]
#[cfg_attr(feature = "testing", derive(serde::Serialize, serde::Deserialize))]
pub enum SperrungLfCommand {
    /// ERP instructs the LF to issue a Sperrauftrag (17115) or Entsperrauftrag (17117) to NB.
    ///
    /// Emits `AuftragInitiiert` + an outbox entry for the ORDERS message.
    InitiateSperrung {
        /// Commissioning time at wire minute precision.
        issued_at: time::OffsetDateTime,
        /// Issuing LF named in the original ORDERS.
        lf_mp_id: MarktpartnerCode,
        /// Contact and timing the LF commissioned.
        instruction: crate::payload::SupplierInstruction,
        /// MP-ID of the NB to send the Sperrauftrag to.
        nb_mp_id: MarktpartnerCode,
        /// MaLo of the supply point.
        location_id: MaLo,
        /// EDIFACT message reference of the outbound ORDERS.
        message_ref: MessageRef,
    },
    /// Inbound ORDRSP 19116/19117 from NB received by the AS4 layer.
    ReceiveOrdrsp {
        /// 19116 = Bestätigung, 19117 = Ablehnung.
        pid: Pruefidentifikator,
        /// `true` for 19116, `false` for 19117.
        is_confirmed: bool,
        /// EDIFACT message reference of the inbound ORDRSP.
        message_ref: MessageRef,
        /// MP-ID of the NB sender.
        sender: MarktpartnerCode,
        /// Optional rejection reason from the ORDRSP (19117 only).
        reason: Option<String>,
    },
    /// Inbound IFTSTA 21039 from NB: Auftragsstatus after Sperrung execution.
    ReceiveIftsta {
        /// Creation time of the market document (DTM+137).
        document_at: time::OffsetDateTime,
        /// Completion time for success, document time for failure or refusal.
        outcome_at: time::OffsetDateTime,
        /// LF named by NAD+MR.
        receiver: MarktpartnerCode,
        /// MaLo named by LOC+172.
        location_id: MaLo,
        /// Order PID identified by the STS category (Sperren or Entsperren).
        order_pid: Pruefidentifikator,
        /// Outcome stated by the reporting NB.
        outcome: ExecutionStatus,
        /// Prüfidentifikator (always 21039).
        pid: Pruefidentifikator,
        /// EDIFACT message reference of the inbound IFTSTA.
        message_ref: MessageRef,
        /// MP-ID of the NB sender.
        sender: MarktpartnerCode,
    },
    /// ERP instructs the LF to stornieren the pending Sperrauftrag.
    ///
    /// Emits `StornierungGesendet` + outbox entry for ORDCHG 39000.
    SendStornierung {
        /// EDIFACT message reference of the outbound ORDCHG.
        message_ref: MessageRef,
    },
    /// Inbound ORDRSP 19128/19129 from NB received after Stornierung.
    ReceiveStornoOrdrsp {
        /// 19128 = Bestätigung, 19129 = Ablehnung.
        pid: Pruefidentifikator,
        /// `true` for 19128, `false` for 19129.
        is_confirmed: bool,
        /// EDIFACT message reference of the inbound ORDRSP.
        message_ref: MessageRef,
        /// MP-ID of the NB sender.
        sender: MarktpartnerCode,
    },
    /// Registered deadline expired.
    TimeoutExpired {
        /// Unique ID of the expired deadline.
        deadline_id: DeadlineId,
        /// Label of the expired deadline.
        label: Box<str>,
    },
}

impl CommandPayload for SperrungLfCommand {}

// ── Workflow ──────────────────────────────────────────────────────────────────

/// LF-side Sperrung / Entsperrung workflow.
///
/// Handles the Lieferant's outbound Sperrauftrag lifecycle and all inbound
/// responses from the Netzbetreiber (ORDRSP 19116/19117, IFTSTA 21039) and
/// Stornierung responses (ORDRSP 19128/19129).
pub struct SperrungLfWorkflow<S>(PhantomData<S>);

/// The one guard a fired deadline passes: is the window `label` names still
/// open in `state`?
///
/// The NB's answer window is open while the Sperrauftrag waits for the
/// ORDRSP (`AuftragGesendet`). Once the NB has answered, the window is
/// discharged: a confirmed Sperrauftrag waits for the execution, not for an
/// answer.
fn window_open<S: SperrSparte>(label: &str, state: &SperrungLfState) -> bool {
    label == S::ANTWORT_WINDOW_LABEL && matches!(state, SperrungLfState::AuftragGesendet(_))
}

impl<S: SperrSparte> Workflow for SperrungLfWorkflow<S> {
    type State = SperrungLfState;
    type Event = SperrungLfEvent;
    type Command = SperrungLfCommand;

    const DEADLINE_LABELS: &'static [&'static str] = &[S::ANTWORT_WINDOW_LABEL];
    /// The NB owes the answer; its lapse announces itself.
    const FRIST_LABELS: &'static [&'static str] = Self::DEADLINE_LABELS;

    fn on_deadline(
        deadline: &crate::deadline::Deadline,
        state: &Self::State,
    ) -> Option<Self::Command> {
        window_open::<S>(deadline.label(), state).then(|| SperrungLfCommand::TimeoutExpired {
            deadline_id: deadline.deadline_id(),
            label: deadline.label().into(),
        })
    }

    fn apply(state: Self::State, event: &Self::Event) -> Self::State {
        // A lapsed window leaves the process waiting where it was; the next
        // event moves it on from there.
        let state = match state {
            SperrungLfState::FristAbgelaufen { offen, .. } => *offen,
            other => other,
        };
        match event {
            SperrungLfEvent::AuftragInitiiert {
                instruction,
                issued_at,
                lf_mp_id,
                location_id,
                nb_mp_id,
                pruefidentifikator,
                message_ref,
            } => SperrungLfState::AuftragGesendet(SperrungAuftragData {
                instruction: instruction.clone(),
                issued_at: *issued_at,
                lf_mp_id: lf_mp_id.clone(),
                location_id: location_id.clone(),
                nb_mp_id: nb_mp_id.clone(),
                pruefidentifikator: *pruefidentifikator,
                message_ref: message_ref.clone(),
            }),
            SperrungLfEvent::OrdrsepEmpfangen {
                is_confirmed,
                pruefidentifikator: _,
                message_ref: _,
                sender: _,
            } => match state {
                SperrungLfState::AuftragGesendet(data) => {
                    if *is_confirmed {
                        SperrungLfState::OrdrsepBestaetigt(data)
                    } else {
                        SperrungLfState::OrdrsepAbgelehnt {
                            order: data,
                            reason: None,
                        }
                    }
                }
                other => other,
            },
            SperrungLfEvent::IftstaAuftragsstatus { outcome, .. } => match state {
                SperrungLfState::OrdrsepBestaetigt(data)
                | SperrungLfState::AuftragGesendet(data)
                | SperrungLfState::StornierungGesendet(data)
                | SperrungLfState::StornoAbgelehnt(data) => match outcome {
                    ExecutionStatus::Executed => SperrungLfState::Ausgefuehrt(data),
                    ExecutionStatus::Failed => SperrungLfState::ExecutionFailed(data),
                    ExecutionStatus::Rejected => SperrungLfState::ExecutionRefused(data),
                },
                other => other,
            },
            SperrungLfEvent::StornierungGesendet { .. } => match state {
                SperrungLfState::AuftragGesendet(data)
                | SperrungLfState::OrdrsepBestaetigt(data) => {
                    SperrungLfState::StornierungGesendet(data)
                }
                other => other,
            },
            SperrungLfEvent::StornoOrdrsepEmpfangen {
                is_confirmed,
                pruefidentifikator: _,
                message_ref: _,
                sender: _,
            } => match state {
                SperrungLfState::StornierungGesendet(data) => {
                    if *is_confirmed {
                        SperrungLfState::StornoBestaetigt(data)
                    } else {
                        SperrungLfState::StornoAbgelehnt(data)
                    }
                }
                other => other,
            },
            SperrungLfEvent::DeadlineExpired { label, .. } => match state {
                SperrungLfState::AuftragGesendet(_) => SperrungLfState::FristAbgelaufen {
                    label: label.to_string(),
                    offen: Box::new(state),
                },
                other => other,
            },
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "one arm per command, read against the Prozessschritte in order"
    )]
    fn handle(
        state: &Self::State,
        command: Self::Command,
    ) -> Result<WorkflowOutput<Self::Event>, WorkflowError> {
        // A lapsed window changes nothing about what the process accepts; only
        // the timeout itself asks about the lapse.
        let lapsed = state;
        let state = state.offen();
        match command {
            SperrungLfCommand::InitiateSperrung {
                issued_at,
                lf_mp_id,
                instruction,
                nb_mp_id,
                location_id,
                message_ref,
            } => {
                if !matches!(state, SperrungLfState::New) {
                    return Err(WorkflowError::invalid_state("New", state.label()));
                }
                let pid = instruction.timing.pid();
                // Both Sparten send these PIDs, so the ORDERS states its own. `BGM` DE 1004 is the message
                // reference, which the Stornierung's `RFF+ON` names.
                let outbox = PendingOutbox::typed(
                    nb_mp_id.as_str(),
                    &crate::payload::OrdersPayload {
                        pid: Some(pid.as_u32()),
                        sparte: Some(S::SPARTE),
                        sender: Some(lf_mp_id.as_str().to_owned()),
                        document_code: Some(
                            if pid.as_u32() == 17115 { "Z51" } else { "Z52" }.into(),
                        ),
                        supplier_instruction: Some(instruction.clone()),
                        location: Some(location_id.as_str().to_owned()),
                        message_ref: Some(message_ref.as_str().to_owned()),
                        document_id: Some(message_ref.as_str().to_owned()),
                        ..Default::default()
                    },
                );
                let event = SperrungLfEvent::AuftragInitiiert {
                    instruction: (&instruction).into(),
                    issued_at,
                    lf_mp_id,
                    location_id,
                    nb_mp_id,
                    pruefidentifikator: pid,
                    message_ref,
                };
                Ok(WorkflowOutput::with_outbox(vec![event], vec![outbox]))
            }

            SperrungLfCommand::ReceiveOrdrsp {
                pid,
                is_confirmed,
                message_ref,
                sender,
                reason: _,
            } => {
                if !ORDRSP_SPERRUNG_PIDS.contains(&pid.as_u32()) {
                    return Err(WorkflowError::rejected(format!(
                        "expected a Sperrung-ORDRSP PID (19116 or 19117), got {pid}",
                    )));
                }
                if state.is_terminal() {
                    return Ok(WorkflowOutput::events(vec![]));
                }
                Ok(vec![SperrungLfEvent::OrdrsepEmpfangen {
                    pruefidentifikator: pid,
                    is_confirmed,
                    message_ref,
                    sender,
                }]
                .into())
            }

            SperrungLfCommand::ReceiveIftsta {
                document_at,
                outcome_at,
                location_id,
                receiver,
                order_pid,
                outcome,
                pid,
                message_ref,
                sender,
            } => {
                if pid != IFTSTA_SPERRUNG_PID {
                    return Err(WorkflowError::rejected(format!(
                        "expected IFTSTA PID 21039, got {pid}",
                    )));
                }
                if state.is_terminal() {
                    return Ok(WorkflowOutput::events(vec![]));
                }
                let order = state.auftrag_data().ok_or_else(|| {
                    WorkflowError::rejected("execution report has no original order")
                })?;
                if outcome_at < order.issued_at || outcome_at > document_at {
                    return Err(WorkflowError::rejected(
                        "execution must fall between order issue and report creation",
                    ));
                }
                if order.nb_mp_id != sender
                    || order.lf_mp_id != receiver
                    || order.location_id != location_id
                    || order.pruefidentifikator != order_pid
                {
                    return Err(WorkflowError::rejected(
                        "execution report does not match the ordered operation and NB",
                    ));
                }
                Ok(vec![SperrungLfEvent::IftstaAuftragsstatus {
                    outcome_at,
                    outcome,
                    pruefidentifikator: pid,
                    message_ref,
                    sender,
                }]
                .into())
            }

            SperrungLfCommand::SendStornierung { message_ref } => {
                let (SperrungLfState::AuftragGesendet(order)
                | SperrungLfState::OrdrsepBestaetigt(order)) = state
                else {
                    return Err(WorkflowError::invalid_state(
                        "AuftragGesendet or OrdrsepBestaetigt",
                        state.label(),
                    ));
                };
                let pid = 39000_u32;
                // `SG1 RFF+ON` — the ORDERS being cancelled, by its `BGM` DE
                // 1004: without it the NB cannot tell which Auftrag to stop.
                let outbox = PendingOutbox::typed(
                    order.nb_mp_id.as_str(),
                    &crate::payload::OrdchgPayload {
                        pid: Some(pid),
                        sparte: Some(S::SPARTE),
                        message_ref: Some(message_ref.as_str().to_owned()),
                        sender: Some(order.lf_mp_id.as_str().into()),
                        document_code: Some(
                            if order.pruefidentifikator.as_u32() == 17115 {
                                "Z51"
                            } else {
                                "Z52"
                            }
                            .into(),
                        ),
                        order_reference: Some(order.message_ref.as_str().into()),
                        ..Default::default()
                    },
                );
                Ok(WorkflowOutput::with_outbox(
                    vec![SperrungLfEvent::StornierungGesendet { pid, message_ref }],
                    vec![outbox],
                ))
            }

            SperrungLfCommand::ReceiveStornoOrdrsp {
                pid,
                is_confirmed,
                message_ref,
                sender,
            } => {
                if !ORDRSP_STORNO_PIDS.contains(&pid.as_u32()) {
                    return Err(WorkflowError::rejected(format!(
                        "expected a Storno-ORDRSP PID (19128 or 19129), got {pid}",
                    )));
                }
                if state.is_terminal() {
                    return Ok(WorkflowOutput::events(vec![]));
                }
                Ok(vec![SperrungLfEvent::StornoOrdrsepEmpfangen {
                    pruefidentifikator: pid,
                    is_confirmed,
                    message_ref,
                    sender,
                }]
                .into())
            }

            SperrungLfCommand::TimeoutExpired { deadline_id, label } => {
                if !window_open::<S>(&label, lapsed) {
                    return Ok(WorkflowOutput::events(vec![]));
                }
                Ok(vec![SperrungLfEvent::DeadlineExpired { deadline_id, label }].into())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pid(code: u32) -> Pruefidentifikator {
        Pruefidentifikator::new(code).expect("valid PID")
    }

    #[test]
    fn verlauf_states_orders_out_and_ordrsp_and_iftsta_in() {
        let auftrag = SperrungLfEvent::AuftragInitiiert {
            instruction: CommissioningFacts {
                contact_name: "Operations".into(),
                contact_channels: vec![("EM".into(), "supply@example.org".into())],
                timing: crate::payload::SupplierOrderTiming::EarliestStart(
                    time::OffsetDateTime::UNIX_EPOCH,
                ),
            },
            issued_at: time::OffsetDateTime::UNIX_EPOCH,
            lf_mp_id: MarktpartnerCode::new("9900357000004"),
            location_id: MaLo::new("51238696012"),
            nb_mp_id: MarktpartnerCode::new("9900357000004"),
            pruefidentifikator: pid(17_115),
            message_ref: MessageRef::new("ORD-1"),
        };
        let mut stored = serde_json::to_value(&auftrag).unwrap();
        stored["data"]["instruction"]["obsolete_contact_key"] = serde_json::json!("old value");
        let replayed: SperrungLfEvent = serde_json::from_value(stored).unwrap();
        assert_eq!(replayed.verlauf(), auftrag.verlauf());
        assert_eq!(
            auftrag.verlauf(),
            Some(Verlauf {
                richtung: Richtung::Ausgang,
                pid: Some(17_115),
                message_ref: Some("ORD-1".to_owned()),
            })
        );
        let iftsta = SperrungLfEvent::IftstaAuftragsstatus {
            outcome_at: time::OffsetDateTime::UNIX_EPOCH,
            outcome: ExecutionStatus::Executed,
            pruefidentifikator: pid(21_039),
            message_ref: MessageRef::new("IFT-1"),
            sender: MarktpartnerCode::new("9900357000004"),
        };
        assert_eq!(
            iftsta.verlauf(),
            Some(Verlauf {
                richtung: Richtung::Eingang,
                pid: Some(21_039),
                message_ref: Some("IFT-1".to_owned()),
            })
        );
        let storno = SperrungLfEvent::StornierungGesendet {
            pid: 39000,
            message_ref: MessageRef::new("CHG-1"),
        };
        assert_eq!(
            storno.verlauf(),
            Some(Verlauf {
                richtung: Richtung::Ausgang,
                pid: Some(39000),
                message_ref: Some("CHG-1".to_owned()),
            })
        );
        let expired = SperrungLfEvent::DeadlineExpired {
            deadline_id: DeadlineId::new(),
            label: "x".into(),
        };
        assert_eq!(expired.verlauf(), None);
    }
}
