//! Generic acknowledge-and-forward workflow for Redispatch 2.0.
//!
//! Shared state machine used by:
//! - Verfügbarkeitsmeldung (`redispatch-verfuegbarkeit`)
//! - Netzengpassinformation (`redispatch-netzengpass`)
//! - `Kaskade` §13 Abs. 2 (`redispatch-kaskade`)
//! - Planungsdaten Abruffahrplan (`redispatch-planungsdaten`)
//! - Statusanfrage (`redispatch-statusanfrage`)
//! - `Kostenblatt` (`redispatch-kostenblatt`)
//!
//! Each of these processes follows the same pattern:
//! 1. Receive an XML document.
//! 2. Send an `AcknowledgementDocument` within **3 minutes** (UTC) —
//!    „unverzüglich, jedoch spätestens 3 Minuten nach Erhalt der
//!    Übertragungsdatei" (`AcknowledgementDocument` FB 1.0g). It answers the
//!    transfer file's *syntax*; a late one must not fail the Geschäftsvorfall
//!    it carried.
//! 3. Optionally forward to an upstream party.
//!
//! A separate workflow struct per process is defined below so that workflow
//! names, BDEW references, and deadline labels remain distinct.

use mako_engine::envelope::{Richtung, Verlauf};
use mako_engine::{
    deadline::Deadline,
    error::WorkflowError,
    ids::DeadlineId,
    workflow::{CommandPayload, EventPayload, Workflow, WorkflowOutput},
};
use serde::{Deserialize, Serialize};

// ── Generic events ─────────────────────────────────────────────────────────────

/// Events shared by all acknowledge-and-forward workflows.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", content = "data")]
pub enum AckForwardEvent {
    /// XML document received.
    Received {
        /// MRID (UUID) of the received document.
        mrid: String,
        /// Document type string (e.g. `"Unavailability"`, `"`Kaskade`"`).
        doc_type: String,
        /// GLN of the sender.
        sender: String,
        /// GLN of the receiver.
        receiver: String,
        /// UTC receipt timestamp (ISO-8601).
        received_at: String,
    },
    /// `AcknowledgementDocument` dispatched within the 3-minute window.
    Acknowledged {
        /// MRID of the outbound `AcknowledgementDocument`.
        ack_mrid: String,
    },
    /// Document forwarded upstream (role-conditional).
    Forwarded {
        /// MRID of the forwarded document.
        upstream_mrid: String,
    },
    /// A registered deadline expired.
    DeadlineExpired {
        /// Unique ID of the expired deadline.
        deadline_id: DeadlineId,
        /// Label identifying the deadline.
        label: Box<str>,
    },
}

/// Commands shared by all acknowledge-and-forward workflows.
#[derive(Clone)]
#[cfg_attr(feature = "testing", derive(serde::Serialize, serde::Deserialize))]
pub enum AckForwardCommand {
    /// Inbound document received.
    Receive {
        /// MRID of the received document.
        mrid: String,
        /// Document type string.
        doc_type: String,
        /// Sender GLN.
        sender: String,
        /// Receiver GLN.
        receiver: String,
        /// UTC receipt timestamp.
        received_at: String,
    },
    /// `AcknowledgementDocument` dispatched.
    Acknowledge {
        /// MRID of the outbound `AcknowledgementDocument`.
        ack_mrid: String,
    },
    /// Document forwarded upstream.
    Forward {
        /// MRID of the forwarded document.
        upstream_mrid: String,
    },
    /// Deadline fired.
    TimeoutExpired {
        /// Unique ID of the expired deadline.
        deadline_id: DeadlineId,
        /// Label identifying the deadline.
        label: Box<str>,
    },
}

impl CommandPayload for AckForwardCommand {}

/// Core data captured on receipt.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReceivedData {
    /// MRID of the received document.
    pub mrid: String,
    /// Document type string.
    pub doc_type: String,
    /// Sender GLN.
    pub sender: String,
    /// Receiver GLN.
    pub receiver: String,
    /// Receipt timestamp.
    pub received_at: String,
}

/// Generic state for acknowledge-and-forward workflows.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(tag = "status", content = "data")]
pub enum AckForwardState {
    /// No events yet.
    #[default]
    New,
    /// Document received; acknowledgement not yet sent.
    Received(ReceivedData),
    /// `AcknowledgementDocument` dispatched.
    Acknowledged(ReceivedData),
    /// Document forwarded upstream.
    Forwarded(ReceivedData),
    /// A window lapsed while the process still waited in `offen`, and no
    /// Festlegung gives that lapse an outcome.
    ///
    /// The `AcknowledgementDocument` answers the transfer file's syntax and is due within 3 minutes; a late one must not fail the Geschäftsvorfall it carried, and no document gives the lapse another outcome. The lapse is a Frist breach for the operator to act on,
    /// not a rejection: every command `offen` accepts is still accepted — a
    /// late answer is still an answer — and the next event moves the process
    /// on from `offen`.
    FristAbgelaufen {
        /// Label of the lapsed window.
        label: String,
        /// The state the process was waiting in.
        offen: Box<AckForwardState>,
    },
}

impl AckForwardState {
    /// Stable string label.
    #[must_use]
    pub fn label(&self) -> &'static str {
        match self {
            Self::New => "New",
            Self::Received(_) => "Received",
            Self::Acknowledged(_) => "Acknowledged",
            Self::Forwarded(_) => "Forwarded",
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

/// The one guard a fired deadline passes: the acknowledgement window is open
/// while the received document is unacknowledged (`Received`).
fn window_open(label: &str, state: &AckForwardState, ack_window_label: &str) -> bool {
    label == ack_window_label && matches!(state, AckForwardState::Received(_))
}

impl EventPayload for AckForwardEvent {
    fn event_type(&self) -> &'static str {
        match self {
            Self::Received { .. } => "AckForwardReceived",
            Self::Acknowledged { .. } => "AckForwardAcknowledged",
            Self::Forwarded { .. } => "AckForwardForwarded",
            Self::DeadlineExpired { .. } => "AckForwardDeadlineExpired",
        }
    }

    /// Redispatch 2.0 documents are XML and carry no Prüfidentifikator; the
    /// document's MRID is its reference.
    fn verlauf(&self) -> Option<Verlauf> {
        match self {
            Self::Received { mrid, .. } => Some(Verlauf {
                richtung: Richtung::Eingang,
                pid: None,
                message_ref: Some(mrid.clone()),
            }),
            Self::Acknowledged { ack_mrid } => Some(Verlauf {
                richtung: Richtung::Ausgang,
                pid: None,
                message_ref: Some(ack_mrid.clone()),
            }),
            Self::Forwarded { upstream_mrid } => Some(Verlauf {
                richtung: Richtung::Ausgang,
                pid: None,
                message_ref: Some(upstream_mrid.clone()),
            }),
            Self::DeadlineExpired { .. } => None,
        }
    }
}

// ── Per-workflow event newtypes ────────────────────────────────────────────────
//
// Each workflow needs distinct event_type() strings so that event logs,
// projections, and observability tools can identify events unambiguously
// across all six ack-forward process families.
//
// The macro below generates a thin newtype `FooEvent(AckForwardEvent)` for each
// workflow, with `EventPayload::event_type()` returning prefixed names such as
// `"VerfuegbarkeitReceived"`.  All apply/handle logic delegates to the shared
// `AckForwardEvent` via `From<FooEvent> for AckForwardEvent`.

macro_rules! define_workflow_event {
    ($event_type:ident, $prefix:expr) => {
        /// Workflow-specific event newtype for one of the six ack-forward process
        /// families.
        ///
        /// Wraps [`AckForwardEvent`] and returns a workflow-specific prefix from
        /// [`EventPayload::event_type`] so events from different ack-forward
        /// workflows are distinguishable in projections and the event log.
        #[derive(Debug, Clone, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $event_type(pub AckForwardEvent);

        impl From<AckForwardEvent> for $event_type {
            fn from(e: AckForwardEvent) -> Self {
                Self(e)
            }
        }

        impl From<$event_type> for AckForwardEvent {
            fn from(e: $event_type) -> AckForwardEvent {
                e.0
            }
        }

        impl EventPayload for $event_type {
            fn event_type(&self) -> &'static str {
                match &self.0 {
                    AckForwardEvent::Received { .. } => concat!($prefix, "Received"),
                    AckForwardEvent::Acknowledged { .. } => concat!($prefix, "Acknowledged"),
                    AckForwardEvent::Forwarded { .. } => concat!($prefix, "Forwarded"),
                    AckForwardEvent::DeadlineExpired { .. } => {
                        concat!($prefix, "DeadlineExpired")
                    }
                }
            }

            fn verlauf(&self) -> Option<Verlauf> {
                self.0.verlauf()
            }
        }
    };
}

define_workflow_event!(VerfuegbarkeitEvent, "Verfuegbarkeit");
define_workflow_event!(NetzengpassEvent, "Netzengpass");
define_workflow_event!(KaskadeEvent, "Kaskade");
define_workflow_event!(PlanungsdatenEvent, "Planungsdaten");
define_workflow_event!(StatusanfrageEvent, "Statusanfrage");
define_workflow_event!(KostenblattEvent, "Kostenblatt");

// ── Shared apply / handle logic ───────────────────────────────────────────────

/// Apply an `AckForwardEvent` to `AckForwardState`.
pub(crate) fn apply(state: AckForwardState, event: &AckForwardEvent) -> AckForwardState {
    // A lapsed window leaves the process waiting where it was; the next
    // event moves it on from there.
    let state = match state {
        AckForwardState::FristAbgelaufen { offen, .. } => *offen,
        other => other,
    };
    match event {
        AckForwardEvent::Received {
            mrid,
            doc_type,
            sender,
            receiver,
            received_at,
        } => AckForwardState::Received(ReceivedData {
            mrid: mrid.clone(),
            doc_type: doc_type.clone(),
            sender: sender.clone(),
            receiver: receiver.clone(),
            received_at: received_at.clone(),
        }),

        AckForwardEvent::Acknowledged { .. } => match state {
            AckForwardState::Received(data) => AckForwardState::Acknowledged(data),
            other => other,
        },

        AckForwardEvent::Forwarded { .. } => match state {
            AckForwardState::Acknowledged(data) => AckForwardState::Forwarded(data),
            other => other,
        },

        AckForwardEvent::DeadlineExpired { label, .. } => match state {
            AckForwardState::Received(_) => AckForwardState::FristAbgelaufen {
                label: label.to_string(),
                offen: Box::new(state),
            },
            other => other,
        },
    }
}

/// Handle an `AckForwardCommand` against `AckForwardState`.
pub(crate) fn handle(
    state: &AckForwardState,
    command: AckForwardCommand,
    ack_window_label: &str,
) -> Result<WorkflowOutput<AckForwardEvent>, WorkflowError> {
    // A lapsed window changes nothing about what the process accepts; only
    // the timeout itself asks about the lapse.
    let lapsed = state;
    let state = state.offen();
    match command {
        AckForwardCommand::Receive {
            mrid,
            doc_type,
            sender,
            receiver,
            received_at,
        } => {
            if !matches!(state, AckForwardState::New) {
                return Ok(vec![].into());
            }
            Ok(vec![AckForwardEvent::Received {
                mrid,
                doc_type,
                sender,
                receiver,
                received_at,
            }]
            .into())
        }

        AckForwardCommand::Acknowledge { ack_mrid } => match state {
            AckForwardState::Received(_) => {
                Ok(vec![AckForwardEvent::Acknowledged { ack_mrid }].into())
            }
            AckForwardState::Acknowledged(_) | AckForwardState::Forwarded(_) => Ok(vec![].into()),
            other => Err(WorkflowError::rejected(format!(
                "Acknowledge not valid in state {}",
                other.label()
            ))),
        },

        AckForwardCommand::Forward { upstream_mrid } => match state {
            AckForwardState::Acknowledged(_) => {
                Ok(vec![AckForwardEvent::Forwarded { upstream_mrid }].into())
            }
            AckForwardState::Forwarded(_) => Ok(vec![].into()),
            other => Err(WorkflowError::rejected(format!(
                "Forward not valid in state {}",
                other.label()
            ))),
        },

        AckForwardCommand::TimeoutExpired { deadline_id, label } => {
            if !window_open(&label, lapsed, ack_window_label) {
                return Ok(vec![].into());
            }
            Ok(vec![AckForwardEvent::DeadlineExpired { deadline_id, label }].into())
        }
    }
}

// ── Per-process workflow structs ───────────────────────────────────────────────

macro_rules! ack_forward_workflow {
    (
        $(#[$meta:meta])*
        $name:ident,
        $event_newtype:ident,
        $workflow_name:expr,
        $ack_label:expr,
        $event_prefix:expr $(,)?
    ) => {
        $(#[$meta])*
        pub struct $name;

        impl Workflow for $name {
            type State   = AckForwardState;
            type Event   = $event_newtype;
            type Command = AckForwardCommand;

            const DEADLINE_LABELS: &'static [&'static str] = &[$ack_label];

            fn on_deadline(
                deadline: &Deadline,
                state: &Self::State,
            ) -> Option<Self::Command> {
                window_open(deadline.label(), state, $ack_label).then(|| {
                    AckForwardCommand::TimeoutExpired {
                        deadline_id: deadline.deadline_id(),
                        label: deadline.label().into(),
                    }
                })
            }

            fn apply(state: Self::State, event: &Self::Event) -> Self::State {
                crate::ack_forward::apply(state, &event.0)
            }

            fn handle(
                state: &Self::State,
                command: Self::Command,
            ) -> Result<WorkflowOutput<Self::Event>, WorkflowError> {
                let output = crate::ack_forward::handle(state, command, $ack_label)?;
                Ok(WorkflowOutput::with_outbox(
                    output.events.into_iter().map($event_newtype).collect(),
                    output.outbox,
                ))
            }
        }

        impl $name {
            /// The name this workflow's processes are spawned and resumed
            /// under — the module constant, restated on the type so a reader
            /// holding the struct can reach it.
            pub const WORKFLOW_NAME: &'static str = $workflow_name;

            /// Return the event-type prefix for this workflow's events.
            #[must_use]
            pub fn event_prefix() -> &'static str {
                $event_prefix
            }
        }
    };
}

ack_forward_workflow!(
    /// Verfügbarkeitsmeldung workflow — `UnavailabilityMarketDocument`.
    ///
    /// ANB → VNB. Receiver acknowledges within 3 minutes
    /// ([`crate::fristen::ACK_FRIST`]).
    VerfuegbarkeitWorkflow,
    VerfuegbarkeitEvent,
    verfuegbarkeit::WORKFLOW_NAME,
    verfuegbarkeit::ACK_WINDOW_LABEL,
    "Verfuegbarkeit",
);

ack_forward_workflow!(
    /// Netzengpassinformation workflow — `NetworkConstraintDocument`.
    ///
    /// ÜNB ↔ VNB. Receiver acknowledges within 3 minutes
    /// ([`crate::fristen::ACK_FRIST`]).
    NetzengpassWorkflow,
    NetzengpassEvent,
    netzengpass::WORKFLOW_NAME,
    netzengpass::ACK_WINDOW_LABEL,
    "Netzengpass",
);

ack_forward_workflow!(
    /// `Kaskade` workflow — emergency measures per § 13 Abs. 2 `EnWG`.
    ///
    /// ÜNB → VNB → ANB. Receiver acknowledges within 3 minutes
    /// ([`crate::fristen::ACK_FRIST`]).
    /// Only active for `Marktrolle::Nb` and `Marktrolle::Unb` deployments.
    KaskadeWorkflow,
    KaskadeEvent,
    kaskade::WORKFLOW_NAME,
    kaskade::ACK_WINDOW_LABEL,
    "Kaskade",
);

ack_forward_workflow!(
    /// Planungsdaten (Abruffahrplan) workflow — `PlannedResourceScheduleDocument`.
    ///
    /// ÜNB → VNB → ANB. Receiver acknowledges within 3 minutes
    /// ([`crate::fristen::ACK_FRIST`]).
    PlanungsdatenWorkflow,
    PlanungsdatenEvent,
    planungsdaten::WORKFLOW_NAME,
    planungsdaten::ACK_WINDOW_LABEL,
    "Planungsdaten",
);

ack_forward_workflow!(
    /// Statusanfrage workflow — `StatusRequest_MarketDocument`.
    ///
    /// **Not a request/response pair.** The document's `type` is `A60` (status
    /// request for a position independently from a specific process) or `Z15`
    /// Erreichbarkeitsinformation, and its `status` carries `A03` Deactivated /
    /// `A04` Reactivated / `A13` Withdrawn — a communication-availability
    /// notification about a Marktpartner. There is no answer document and no
    /// 24-hour window; the acknowledgement is the only thing owed back
    /// (`StatusRequest_MarketDocument` FB 1.1).
    StatusanfrageWorkflow,
    StatusanfrageEvent,
    statusanfrage::WORKFLOW_NAME,
    statusanfrage::ACK_WINDOW_LABEL,
    "Statusanfrage",
);

ack_forward_workflow!(
    /// `Kostenblatt` workflow — monthly cost reconciliation.
    ///
    /// VNB → ÜNB. Receiver acknowledges within 3 minutes
    /// ([`crate::fristen::ACK_FRIST`]). The submission day is
    /// operator-configured — BK6-23-241 Tenorziffer 3 repealed BK6-20-061, so
    /// the 15th of the following month is a historical default rather than a
    /// published obligation
    /// ([`crate::fristen::`Betreiberfristen`::kostenblatt_stichtag`]).
    KostenblattWorkflow,
    KostenblattEvent,
    kostenblatt::WORKFLOW_NAME,
    kostenblatt::ACK_WINDOW_LABEL,
    "Kostenblatt",
);

// ── Workflow names and deadline labels ────────────────────────────────────────
//
// One module per process, each carrying the two strings both ends of the
// platform have to agree on: the name a process is spawned and resumed under,
// and the label its acknowledgement deadline fires with. Spelled once here and
// read everywhere else — a second spelling that drifts writes the stream under
// one name and looks it up under another, and a deadline no `on_deadline`
// matches expires into `None`.

/// Verfügbarkeitsmeldung — `UnavailabilityMarketDocument` (ANB → VNB).
pub mod verfuegbarkeit {
    /// Stable workflow name — used in `ProcessRegistry` lookups and log output.
    pub const WORKFLOW_NAME: &str = "redispatch-verfuegbarkeit";
    /// Deadline label for the 3-minute `AcknowledgementDocument` window
    /// ([`crate::fristen::ACK_FRIST`]).
    pub const ACK_WINDOW_LABEL: &str = "redispatch-verfuegbarkeit-ack-window";
}

/// Netzengpassinformation — `NetworkConstraintDocument` (ÜNB ↔ VNB).
pub mod netzengpass {
    /// Stable workflow name — used in `ProcessRegistry` lookups and log output.
    pub const WORKFLOW_NAME: &str = "redispatch-netzengpass";
    /// Deadline label for the 3-minute `AcknowledgementDocument` window
    /// ([`crate::fristen::ACK_FRIST`]).
    pub const ACK_WINDOW_LABEL: &str = "redispatch-netzengpass-ack-window";
}

/// `Kaskade` — § 13 Abs. 2 `EnWG` emergency measures (ÜNB → VNB → ANB).
pub mod kaskade {
    /// Stable workflow name — used in `ProcessRegistry` lookups and log output.
    pub const WORKFLOW_NAME: &str = "redispatch-kaskade";
    /// Deadline label for the 3-minute `AcknowledgementDocument` window
    /// ([`crate::fristen::ACK_FRIST`]).
    pub const ACK_WINDOW_LABEL: &str = "redispatch-kaskade-ack-window";
}

/// Planungsdaten (Abruffahrplan) — `PlannedResourceScheduleDocument`.
pub mod planungsdaten {
    /// Stable workflow name — used in `ProcessRegistry` lookups and log output.
    pub const WORKFLOW_NAME: &str = "redispatch-planungsdaten";
    /// Deadline label for the 3-minute `AcknowledgementDocument` window
    /// ([`crate::fristen::ACK_FRIST`]).
    pub const ACK_WINDOW_LABEL: &str = "redispatch-planungsdaten-ack-window";
}

/// Statusanfrage — `StatusRequest_MarketDocument`.
pub mod statusanfrage {
    /// Stable workflow name — used in `ProcessRegistry` lookups and log output.
    pub const WORKFLOW_NAME: &str = "redispatch-statusanfrage";
    /// Deadline label for the 3-minute `AcknowledgementDocument` window
    /// ([`crate::fristen::ACK_FRIST`]).
    pub const ACK_WINDOW_LABEL: &str = "redispatch-statusanfrage-response-window";
}

/// `Kostenblatt` — monthly cost reconciliation (VNB → ÜNB).
pub mod kostenblatt {
    /// Stable workflow name — used in `ProcessRegistry` lookups and log output.
    pub const WORKFLOW_NAME: &str = "redispatch-kostenblatt";
    /// Deadline label for the 3-minute `AcknowledgementDocument` window
    /// ([`crate::fristen::ACK_FRIST`]).
    pub const ACK_WINDOW_LABEL: &str = "redispatch-kostenblatt-ack-window";
}

#[cfg(test)]
mod tests {
    use super::*;
    use mako_engine::workflow::EventPayload;

    #[test]
    fn verlauf_states_the_messages_and_nothing_else() {
        let received = AckForwardEvent::Received {
            mrid: "m1".into(),
            doc_type: "Unavailability".into(),
            sender: "s".into(),
            receiver: "r".into(),
            received_at: "2025-10-15T10:00:00Z".into(),
        };
        let eingang = Some(Verlauf {
            richtung: Richtung::Eingang,
            pid: None,
            message_ref: Some("m1".to_owned()),
        });
        assert_eq!(received.verlauf(), eingang);
        // The workflows store the per-family newtype, so it must state the
        // same thread as the event it wraps.
        assert_eq!(KaskadeEvent(received).verlauf(), eingang);
        assert_eq!(
            AckForwardEvent::Acknowledged {
                ack_mrid: "a1".into(),
            }
            .verlauf(),
            Some(Verlauf {
                richtung: Richtung::Ausgang,
                pid: None,
                message_ref: Some("a1".to_owned()),
            })
        );
        assert_eq!(
            AckForwardEvent::DeadlineExpired {
                deadline_id: DeadlineId::new(),
                label: "x".into(),
            }
            .verlauf(),
            None
        );
    }

    #[test]
    fn verfuegbarkeit_receive_to_acknowledged() {
        let state = AckForwardState::New;
        let output = VerfuegbarkeitWorkflow::handle(
            &state,
            AckForwardCommand::Receive {
                mrid: "m1".into(),
                doc_type: "Unavailability".into(),
                sender: "s".into(),
                receiver: "r".into(),
                received_at: "2025-10-15T10:00:00Z".into(),
            },
        )
        .unwrap();
        assert_eq!(output.events.len(), 1);

        let state2 = VerfuegbarkeitWorkflow::apply(state, &output.events[0]);
        assert!(matches!(state2, AckForwardState::Received(_)));

        let output2 = VerfuegbarkeitWorkflow::handle(
            &state2,
            AckForwardCommand::Acknowledge {
                ack_mrid: "ack-1".into(),
            },
        )
        .unwrap();
        let state3 = VerfuegbarkeitWorkflow::apply(state2, &output2.events[0]);
        assert!(matches!(state3, AckForwardState::Acknowledged(_)));
    }

    #[test]
    fn kaskade_forward_requires_acknowledged_state() {
        let state = AckForwardState::Received(ReceivedData {
            mrid: "m".into(),
            doc_type: "Kaskade".into(),
            sender: "s".into(),
            receiver: "r".into(),
            received_at: "2025-10-15T10:00:00Z".into(),
        });
        let result = KaskadeWorkflow::handle(
            &state,
            AckForwardCommand::Forward {
                upstream_mrid: "u".into(),
            },
        );
        assert!(result.is_err());
    }

    /// Verify that each workflow's event types are unique and correctly prefixed.
    #[test]
    fn event_types_are_unique_per_workflow() {
        let inner = AckForwardEvent::Received {
            mrid: "m".into(),
            doc_type: "X".into(),
            sender: "s".into(),
            receiver: "r".into(),
            received_at: "t".into(),
        };

        let types: Vec<&'static str> = vec![
            VerfuegbarkeitEvent(inner.clone()).event_type(),
            NetzengpassEvent(inner.clone()).event_type(),
            KaskadeEvent(inner.clone()).event_type(),
            PlanungsdatenEvent(inner.clone()).event_type(),
            StatusanfrageEvent(inner.clone()).event_type(),
            KostenblattEvent(inner.clone()).event_type(),
        ];

        // All event types must be distinct.
        let unique: std::collections::HashSet<_> = types.iter().collect();
        assert_eq!(
            unique.len(),
            types.len(),
            "event_type() strings must be unique across all ack-forward workflows: {types:?}"
        );

        // All event types must be prefixed (not generic "AckForward…" names).
        for t in &types {
            assert!(
                !t.starts_with("AckForward"),
                "event_type '{t}' must not use the generic AckForward prefix"
            );
        }
    }
}
