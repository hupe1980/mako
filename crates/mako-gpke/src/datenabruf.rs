//! GPKE Datenabruf — LF requests data values / reclamations from NB or MSB.
//!
//! This module handles the LF-initiated data-request and reclamation processes
//! defined in **GPKE Teil 4** (BK6-22-024 Anlage 1d, Kap. 3
//! „Geschäftsdatenanfrage"):
//!
//! | PID   | Direction (Strom) | Description |
//! |-------|-------------|-------------|
//! | 17004 | LF · NB · MSB → MSB | Anforderung von Werten (ORDERS AHB 1.1b Kap. 4.13) |
//! | 17102 | LF → MSB | Anfrage von Werten (Kap. 4.1.2.2) |
//! | 17113 | LF · NB · ÜNB · MSB → MSB | Reklamation von Werten/Lastgängen (Kap. 4.8) |
//! | 19007 | MSB → LF · NB · MSB | Ablehnung Anforderung von Werten (ORDRSP AHB 1.1b Kap. 4.13) |
//! | 19102 | MSB → LF | Ablehnung Anfrage Werte |
//! | 19114 | MSB → LF · NB · ÜNB · MSB | Ablehnung der Reklamation von Werten |
//!
//! This is the requesting side; the MSB that receives the ORDERS runs
//! [`crate::datenabruf_msb`]. Positive responses arrive via **MSCONS**
//! (handled by [`crate::messwerte`]); only rejections (ORDRSP 19007/19102/19114)
//! are handled here. Each echoes the ORDERS' Dokumentennummer in `SG1 RFF+ON`
//! (ORDRSP AHB 1.1b, Hinweis \[519\] / \[529\]), which is the key the
//! requesting process runs under.
//!
//! The Anfrage von **Stammdaten** (ORDERS 17132) is a different exchange — its
//! answer is a UTILMD and its refusal the ORDRSP 19101 — and lives in
//! [`crate::geschaeftsdatenanfrage`].
//!
//! # Regulatory basis
//!
//! - **GPKE Teil 4 Kap. 3.2** (BK6-22-024 Anlage 1d) — „Unverzüglich, jedoch
//!   spätester ÜZ ist 1 WT nach dem ÜZ von Nr. 1"
//! - APERAK Frist: 45 Minuten für ORDERS (APERAK AHB 1.1 Kap. 2.4.1)

use mako_engine::envelope::{Richtung, Verlauf};
use mako_engine::{
    error::WorkflowError,
    ids::DeadlineId,
    outbox::PendingOutbox,
    types::{MaLo, MarktpartnerCode, MessageRef, Pruefidentifikator},
    workflow::{CommandPayload, EventPayload, PendingDeadline, Workflow, WorkflowOutput},
};

// ── PID sets ──────────────────────────────────────────────────────────────────

/// Workflow name for the GPKE Datenabruf process.
pub const WORKFLOW_NAME: &str = "gpke-datenabruf";

/// ORDERS PIDs this side sends to the MSB to request or reclaim values.
///
/// | PID   | Description |
/// |-------|-------------|
/// | 17004 | Anforderung von Werten |
/// | 17102 | Anfrage von Werten |
/// | 17113 | Reklamation von Werten/Lastgängen |
pub const ORDERS_ANFRAGE_PIDS: &[u32] = &[17004, 17102, 17113];

/// ORDRSP rejection PIDs received from the MSB, one per ORDERS.
///
/// | PID   | Answers | Description |
/// |-------|---------|-------------|
/// | 19007 | 17004 | Ablehnung Anforderung von Werten (ORDRSP AHB 1.1b Kap. 4.13, S. 56) |
/// | 19102 | 17102 | Ablehnung Anfrage Werte |
/// | 19114 | 17113 | Ablehnung der Reklamation von Werten |
///
/// 19007's Gas column (MSB an NB, Anwendungsübersicht 4.0 lfd. Nr. 37410,
/// GeLi Gas 2.0 „Anforderung und Bereitstellung") answers the Gas 17004,
/// which no GeLi Gas workflow sends: a Gas NB deployment does not load this
/// module.
pub const ORDRSP_ABLEHNUNG_PIDS: &[u32] = &[19007, 19102, 19114];

/// Deadline label for the answer window on an inbound Geschäftsdatenanfrage.
///
/// **1 Werktag** — „Unverzüglich, jedoch spätester ÜZ ist 1 WT nach dem ÜZ von
/// Nr. 1" (GPKE Teil 4 Kap. 3.2 Prozessschritte 2 und 4), which
/// [`mako_fristen::antwort::GESCHAEFTSDATENANFRAGE_WERKTAGE`] holds. Not 24
/// wall-clock hours, and not a GPKE Teil 2 window: the Geschäftsdatenanfrage
/// lives in Teil 4.
pub const ANTWORT_WINDOW_LABEL: &str = "gpke-datenabruf-antwort";

// ── Domain events ─────────────────────────────────────────────────────────────

/// Events emitted by the GPKE Datenabruf workflow.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "type", content = "data")]
pub enum DatenabrufEvent {
    /// LF sent an ORDERS data request or reclamation.
    AnfrageGesendet {
        /// ORDERS Prüfidentifikator (17102 or 17113).
        orders_pid: Pruefidentifikator,
        /// Recipient GLN (NB or MSB).
        recipient: MarktpartnerCode,
        /// Affected MaLo (if known at request time).
        malo: Option<MaLo>,
        /// Message reference of the sent ORDERS.
        message_ref: MessageRef,
    },
    /// The LF issued a reviewed order for metered values.
    ReadingOrderIssued(mako_engine::types::ReadingOrder),
    /// Issued 17113 ORDERS, including the original MSCONS and disputed positions.
    ReadingComplaintIssued {
        /// Address and period of the reviewed ORDERS.
        order: mako_engine::types::ReadingOrder,
        /// Disputed registers.
        complaint: ReadingComplaint,
    },
    /// Values received on the addressed order and queued for metering.
    ReadingsDelivered {
        /// MSCONS Prüfidentifikator.
        pid: u32,
        /// MSCONS BGM.
        document: String,
        /// The metering data handed to the ERP.
        delivery: serde_json::Value,
    },
    /// The MSB rejected the data request (ORDRSP 19007/19102/19114).
    AnfrageAbgelehnt {
        /// Verified SG2 AJT verdict.
        answer: Option<mako_engine::envelope::Antwortcode>,
        /// ORDRSP Prüfidentifikator.
        ordrsp_pid: Pruefidentifikator,
        /// Rejection reason from the ORDRSP.
        reason: Option<String>,
        /// Message reference of the inbound ORDRSP.
        message_ref: MessageRef,
    },
    /// Deadline expired before the response arrived.
    DeadlineExpired {
        /// Unique ID of the expired deadline.
        deadline_id: DeadlineId,
        /// Deadline label.
        label: Box<str>,
    },
}

impl EventPayload for DatenabrufEvent {
    fn event_type(&self) -> &'static str {
        match self {
            Self::ReadingComplaintIssued { .. } => "DatenabrufReadingComplaintIssued",
            Self::ReadingOrderIssued(_) => "DatenabrufReadingOrderIssued",
            Self::ReadingsDelivered { .. } => "DatenabrufReadingsDelivered",
            Self::AnfrageGesendet { .. } => "DatenabrufAnfrageGesendet",
            Self::AnfrageAbgelehnt { .. } => "DatenabrufAnfrageAbgelehnt",
            Self::DeadlineExpired { .. } => "DatenabrufDeadlineExpired",
        }
    }

    fn verlauf(&self) -> Option<Verlauf> {
        match self {
            Self::ReadingComplaintIssued { order, .. } => Some(Verlauf {
                richtung: Richtung::Ausgang,
                pid: Some(17113),
                message_ref: Some(order.document.clone()),
            }),
            Self::ReadingOrderIssued(order) => Some(Verlauf {
                richtung: Richtung::Ausgang,
                pid: Some(17102),
                message_ref: Some(order.document.clone()),
            }),
            Self::ReadingsDelivered { pid, document, .. } => Some(Verlauf {
                richtung: Richtung::Eingang,
                pid: Some(*pid),
                message_ref: Some(document.clone()),
            }),
            Self::AnfrageGesendet {
                orders_pid,
                message_ref,
                ..
            } => Some(Verlauf {
                richtung: Richtung::Ausgang,
                pid: Some(orders_pid.as_u32()),
                message_ref: Some(message_ref.as_str().to_owned()),
            }),
            Self::AnfrageAbgelehnt {
                ordrsp_pid,
                message_ref,
                ..
            } => Some(Verlauf {
                richtung: Richtung::Eingang,
                pid: Some(ordrsp_pid.as_u32()),
                message_ref: Some(message_ref.as_str().to_owned()),
            }),
            Self::DeadlineExpired { .. } => None,
        }
    }
    fn antwort(&self) -> Option<mako_engine::envelope::Antwortcode> {
        match self {
            Self::AnfrageAbgelehnt { answer, .. } => answer.clone(),
            _ => None,
        }
    }
}

// ── Domain state ──────────────────────────────────────────────────────────────

/// Data captured when the ORDERS request is sent.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct AnfrageData {
    /// Address and period of a reviewed reading order.
    pub reading: Option<mako_engine::types::ReadingOrder>,
    /// Positions and original MSCONS of an issued complaint.
    #[serde(default)]
    pub complaint: Option<ReadingComplaint>,
    /// ORDERS PID sent.
    pub orders_pid: Pruefidentifikator,
    /// Recipient GLN.
    pub recipient: MarktpartnerCode,
    /// Affected MaLo (optional).
    pub malo: Option<MaLo>,
    /// Message reference.
    pub message_ref: MessageRef,
}

/// Original MSCONS and SG29 positions of a 17113 Reklamation (ORDERS AHB 1.1b ch. 4.8 pp. 70–74).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ReadingComplaint {
    /// SG1 ACW when a previously received value is disputed.
    pub original: Option<String>,
    /// SG29 OBIS, period and complaint reason per position.
    pub positions: Vec<ComplaintPosition>,
    /// The S-code list for the original requester on ORDRSP 19114.
    pub rejection_list: String,
}

/// One disputed register and its period, including the point-in-time form of a Zählerstand.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ComplaintPosition {
    /// SG29 PIA DE7140.
    pub obis: String,
    /// FTX Z04/Z05 (high/low) or Z06 (missing).
    pub reason: String,
    /// SG29 DTM+163 or DTM+7.
    #[serde(with = "time::serde::rfc3339")]
    pub from: time::OffsetDateTime,
    /// SG29 DTM+164 or the same DTM+7 instant.
    #[serde(with = "time::serde::rfc3339")]
    pub until: time::OffsetDateTime,
}

impl ReadingComplaint {
    fn includes(&self, obis: Option<&str>, start: &str, end: &str) -> bool {
        let instant = |v: &str| {
            time::OffsetDateTime::parse(v, &time::format_description::well_known::Rfc3339).ok()
        };
        instant(start)
            .zip(instant(end))
            .is_some_and(|(start, end)| {
                self.positions.iter().any(|p| {
                    Some(p.obis.as_str()) == obis
                        && p.from <= start
                        && start <= end
                        && end <= p.until
                })
            })
    }
}

/// Current state of a GPKE Datenabruf process stream.
///
/// ```text
/// New → AnfrageGesendet → DatenErhalten
///                      ↘ Abgelehnt
///                      ↘ FristAbgelaufen → DatenErhalten | Abgelehnt
/// ```
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "status", content = "data")]
#[derive(Default)]
pub enum DatenabrufState {
    /// No request sent yet.
    #[default]
    New,
    /// LF sent the ORDERS; awaiting ORDRSP or MSCONS delivery.
    AnfrageGesendet(AnfrageData),
    /// The MSB rejected the request (ORDRSP 19007/19102/19114).
    Abgelehnt {
        /// Verified SG2 AJT verdict.
        answer: Option<mako_engine::envelope::Antwortcode>,
        /// Original request.
        anfrage: AnfrageData,
        /// Rejection ORDRSP PID.
        ordrsp_pid: Pruefidentifikator,
        /// Rejection reason.
        reason: Option<String>,
    },
    /// Data was delivered (MSCONS arrived; positive outcome).
    DatenErhalten {
        /// Original request.
        anfrage: AnfrageData,
    },
    /// A window lapsed while the process still waited in `offen`, and no
    /// Festlegung gives that lapse an outcome.
    ///
    /// No Festlegung states a consequence of the NB or MSB leaving the Anfrage unanswered. The lapse is a Frist breach for the operator to act on,
    /// not a rejection: every command `offen` accepts is still accepted — a
    /// late answer is still an answer — and the next event moves the process
    /// on from `offen`.
    FristAbgelaufen {
        /// Label of the lapsed window.
        label: String,
        /// The state the process was waiting in.
        offen: Box<DatenabrufState>,
    },
}

impl DatenabrufState {
    /// Stable string label for the current variant.
    #[must_use]
    pub fn label(&self) -> &'static str {
        match self {
            Self::New => "New",
            Self::AnfrageGesendet(_) => "AnfrageGesendet",
            Self::Abgelehnt { .. } => "Abgelehnt",
            Self::DatenErhalten { .. } => "DatenErhalten",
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

    /// Whether the process is terminal.
    #[must_use]
    pub fn is_terminal(&self) -> bool {
        matches!(self, Self::Abgelehnt { .. } | Self::DatenErhalten { .. })
    }
}

// ── Domain commands ───────────────────────────────────────────────────────────

/// Commands for the GPKE Datenabruf workflow.
#[derive(Clone)]
#[cfg_attr(feature = "testing", derive(serde::Serialize, serde::Deserialize))]
pub enum DatenabrufCommand {
    /// LF sends a data-value request or reclamation.
    SendAnfrage {
        /// ORDERS PID (17102 or 17113).
        orders_pid: Pruefidentifikator,
        /// Recipient GLN.
        recipient: MarktpartnerCode,
        /// Affected MaLo (optional).
        malo: Option<MaLo>,
        /// Message reference of the outbound ORDERS.
        message_ref: MessageRef,
        /// ORDERS payload.
        payload: serde_json::Value,
        /// When the ORDERS leaves — the Übertragungstag the counterparty's
        /// Antwortfrist counts from ([`mako_fristen::antwort::antwort_deadline`]).
        gesendet_am: time::OffsetDateTime,
    },
    /// Queue a reviewed reading request 17102 or complaint 17113.
    IssueReadings {
        /// Positions and original MSCONS when the ORDERS is a 17113.
        complaint: Option<ReadingComplaint>,
        /// Wire identity, product and period.
        order: mako_engine::types::ReadingOrder,
        /// Complete reviewed message.
        message: String,
        /// Transmission instant for the answer window.
        sent_at: time::OffsetDateTime,
    },
    /// Verify the addressed MSCONS and record its metering payload.
    ReceiveReadings {
        /// SG1 RFF+AGI.
        original: String,
        /// NAD+MR of the MSCONS.
        recipient: String,
        /// BGM of the MSCONS.
        document: String,
        /// Decoded readings and their profile verdict.
        values: Box<crate::MesswerteLieferungCommand>,
    },
    /// Inbound ORDRSP rejection received.
    ReceiveAblehnung {
        /// ORDRSP Prüfidentifikator (19007/19102/19114).
        ordrsp_pid: Pruefidentifikator,
        /// Original product and requester-specific S-list on a 19114.
        complaint_answer: Option<(String, mako_engine::envelope::Antwortcode)>,
        /// Rejection reason.
        reason: Option<String>,
        /// Message reference.
        message_ref: MessageRef,
    },
    /// Deadline expired.
    TimeoutExpired {
        /// Deadline ID.
        deadline_id: DeadlineId,
        /// Deadline label.
        label: Box<str>,
    },
}

impl CommandPayload for DatenabrufCommand {}

/// The counterparty's Antwortfrist on an outbound Datenabruf ORDERS.
///
/// Only the Anfrage von Werten (17102) is a Geschäftsdatenanfrage of GPKE
/// Teil 4 Kap. 3.2, answered „spätester ÜZ ist 1 WT nach dem ÜZ von Nr. 3"
/// ([`mako_fristen::antwort::GESCHAEFTSDATENANFRAGE_WERKTAGE`]). The
/// Anforderung (17004) and the Reklamation von Werten (17113) are WiM Teil 2
/// Use-Cases, which Kap. 3.1 excludes, and register no window here.
fn antwortfrist(
    orders_pid: u32,
    gesendet_am: time::OffsetDateTime,
) -> Option<time::OffsetDateTime> {
    (orders_pid == 17_102).then(|| {
        mako_fristen::antwort::FristShape::EndOfWerktag(
            mako_fristen::antwort::GESCHAEFTSDATENANFRAGE_WERKTAGE,
        )
        .due_at(gesendet_am, mako_fristen::HolidayCalendar::BdewMaKo)
    })
}

// ── Workflow ──────────────────────────────────────────────────────────────────

/// GPKE Datenabruf workflow — LF-initiated data requests and reclamations.
pub struct GpkeDatenabrufWorkflow;

/// The one guard a fired deadline passes: is the window `label` names still
/// open in `state`?
///
/// The answer window is open while the Anfrage waits for its answer
/// (`AnfrageGesendet`).
fn window_open(label: &str, state: &DatenabrufState) -> bool {
    label == ANTWORT_WINDOW_LABEL && matches!(state, DatenabrufState::AnfrageGesendet(_))
}

impl Workflow for GpkeDatenabrufWorkflow {
    type State = DatenabrufState;
    type Event = DatenabrufEvent;
    type Command = DatenabrufCommand;

    const DEADLINE_LABELS: &'static [&'static str] = &[ANTWORT_WINDOW_LABEL];

    fn on_deadline(
        deadline: &mako_engine::deadline::Deadline,
        state: &Self::State,
    ) -> Option<Self::Command> {
        window_open(deadline.label(), state).then(|| DatenabrufCommand::TimeoutExpired {
            deadline_id: deadline.deadline_id(),
            label: deadline.label().into(),
        })
    }

    fn apply(state: Self::State, event: &Self::Event) -> Self::State {
        // A lapsed window leaves the process waiting where it was; the next
        // event moves it on from there.
        let state = match state {
            DatenabrufState::FristAbgelaufen { offen, .. } => *offen,
            other => other,
        };
        match event {
            DatenabrufEvent::ReadingComplaintIssued { order, .. }
            | DatenabrufEvent::ReadingOrderIssued(order) => {
                let complaint =
                    if let DatenabrufEvent::ReadingComplaintIssued { complaint, .. } = event {
                        Some(complaint.clone())
                    } else {
                        None
                    };
                DatenabrufState::AnfrageGesendet(AnfrageData {
                    orders_pid: if complaint.is_some() {
                        Pruefidentifikator::const_new(17113)
                    } else {
                        Pruefidentifikator::const_new(17102)
                    },
                    complaint,
                    reading: Some(order.clone()),
                    recipient: MarktpartnerCode::new(order.operator.as_str()),
                    malo: (!order.point.starts_with("config:"))
                        .then(|| MaLo::new(order.point.as_str())),
                    message_ref: MessageRef::new(order.document.as_str()),
                })
            }
            DatenabrufEvent::AnfrageGesendet {
                orders_pid,
                recipient,
                malo,
                message_ref,
            } => DatenabrufState::AnfrageGesendet(AnfrageData {
                reading: None,
                complaint: None,
                orders_pid: *orders_pid,
                recipient: recipient.clone(),
                malo: malo.clone(),
                message_ref: message_ref.clone(),
            }),
            DatenabrufEvent::AnfrageAbgelehnt {
                ordrsp_pid,
                reason,
                answer,
                ..
            } => match state {
                DatenabrufState::AnfrageGesendet(anfrage) => DatenabrufState::Abgelehnt {
                    answer: answer.clone(),
                    anfrage,
                    ordrsp_pid: *ordrsp_pid,
                    reason: reason.clone(),
                },
                other => other,
            },
            DatenabrufEvent::ReadingsDelivered { .. } => match state {
                DatenabrufState::AnfrageGesendet(anfrage) => {
                    DatenabrufState::DatenErhalten { anfrage }
                }
                other => other,
            },
            DatenabrufEvent::DeadlineExpired { label, .. } => match state {
                DatenabrufState::AnfrageGesendet(_) => DatenabrufState::FristAbgelaufen {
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
            DatenabrufCommand::IssueReadings {
                complaint,
                order,
                message,
                sent_at,
            } => {
                if !matches!(state, DatenabrufState::New)
                    || !matches!(order.reply_pid, 13016..=13019 | 13025)
                {
                    return Err(WorkflowError::rejected("invalid electricity reading order"));
                }
                let wire = mako_engine::payload::ReviewedOrderPayload(
                    mako_engine::payload::InvoicPayload {
                        sender: order.requester.clone(),
                        receiver: order.operator.clone(),
                        nachricht: message,
                    },
                );
                let send = PendingOutbox::typed(&order.operator, &wire);
                let pid = if complaint.is_some() { 17113 } else { 17102 };
                let deadlines = antwortfrist(pid, sent_at)
                    .map(|d| PendingDeadline::new(ANTWORT_WINDOW_LABEL, d))
                    .into_iter()
                    .collect();
                Ok(WorkflowOutput::with_outbox_and_deadlines(
                    vec![match complaint {
                        Some(complaint) => {
                            DatenabrufEvent::ReadingComplaintIssued { order, complaint }
                        }
                        None => DatenabrufEvent::ReadingOrderIssued(order),
                    }],
                    vec![send],
                    deadlines,
                ))
            }
            DatenabrufCommand::ReceiveReadings {
                original,
                document,
                recipient,
                values,
            } => {
                let anfrage = match state {
                    DatenabrufState::AnfrageGesendet(a)
                    | DatenabrufState::DatenErhalten { anfrage: a } => a,
                    _ => return Err(WorkflowError::rejected("no issued reading request")),
                };
                let crate::MesswerteLieferungCommand::ReceiveMscons {
                    pid,
                    location_id,
                    sender,
                    message_ref,
                    reads,
                    zaehlerstaende,
                    document_date,
                    validation_passed,
                    ..
                } = *values;
                if anfrage.complaint.as_ref().is_some_and(|c| {
                    reads
                        .iter()
                        .any(|r| !c.includes(r.obis_code.as_deref(), &r.dtm_from, &r.dtm_to))
                        || zaehlerstaende
                            .iter()
                            .any(|r| !c.includes(r.obis_code.as_deref(), &r.at, &r.at))
                }) || !validation_passed
                    || !anfrage.reading.as_ref().is_some_and(|o| {
                        o.document == original
                            && o.operator == sender.as_str()
                            && o.requester == recipient
                            && o.point == location_id.as_str()
                            && (o.reply_pid == pid.as_u32()
                                || anfrage.complaint.is_some()
                                    && o.reply_pid == 13019
                                    && pid.as_u32() == 13016)
                            && o.includes(&reads, &zaehlerstaende)
                    })
                {
                    return Err(WorkflowError::rejected(
                        "MSCONS does not match the issued reading order",
                    ));
                }
                let delivery = mako_engine::types::metering_delivery_payload(
                    pid,
                    &sender,
                    &location_id,
                    &message_ref,
                    &reads,
                    &zaehlerstaende,
                    None,
                    &document_date,
                );
                let out = PendingOutbox::new("ProcessCompleted", "", delivery.clone());
                Ok(WorkflowOutput::with_outbox(
                    vec![DatenabrufEvent::ReadingsDelivered {
                        pid: pid.as_u32(),
                        document,
                        delivery,
                    }],
                    vec![out],
                ))
            }
            DatenabrufCommand::SendAnfrage {
                orders_pid,
                recipient,
                malo,
                message_ref,
                payload,
                gesendet_am,
            } => {
                if !matches!(state, DatenabrufState::New) {
                    return Err(WorkflowError::invalid_state("New", state.label()));
                }
                if orders_pid.as_u32() != 17004 {
                    return Err(WorkflowError::rejected(format!(
                        "the 17004 writer cannot issue ORDERS {orders_pid}",
                    )));
                }
                let event = DatenabrufEvent::AnfrageGesendet {
                    orders_pid,
                    recipient: recipient.clone(),
                    malo: malo.clone(),
                    message_ref: message_ref.clone(),
                };
                // The ORDERS names its Anfrage by `BGM` DE 1004 — the reference
                // the MSB's Ablehnung echoes in `SG1 RFF+ON` — and the column's
                // own fields come in `payload`, merged at the top.
                let body = crate::outbound::mit_spalte(
                    &mako_engine::payload::OrdersPayload {
                        pid: Some(orders_pid.as_u32()),
                        location: malo.as_ref().map(|m| m.as_str().to_owned()),
                        message_ref: Some(message_ref.as_str().to_owned()),
                        document_id: Some(message_ref.as_str().to_owned()),
                        // 17102 is published for both Sparten; this is GPKE.
                        sparte: Some(mako_engine::types::Sparte::Strom),
                        ..Default::default()
                    },
                    &payload,
                )?;
                let outbox = vec![PendingOutbox::typed(recipient.as_str(), &body)];
                // The counterparty's Antwortfrist, from the published row for
                // this ORDERS; a PID no Festlegung quantifies registers nothing.
                let frist: Vec<PendingDeadline> = antwortfrist(orders_pid.as_u32(), gesendet_am)
                    .map(|due| PendingDeadline::new(ANTWORT_WINDOW_LABEL, due))
                    .into_iter()
                    .collect();
                Ok(WorkflowOutput::with_outbox_and_deadlines(
                    vec![event],
                    outbox,
                    frist,
                ))
            }

            DatenabrufCommand::ReceiveAblehnung {
                complaint_answer,
                ordrsp_pid,
                reason,
                message_ref,
            } => {
                if state.is_terminal() {
                    if ordrsp_pid.as_u32() == 19114 {
                        return Err(WorkflowError::rejected("the complaint is already settled"));
                    }
                    return Ok(WorkflowOutput::events(vec![]));
                }
                let DatenabrufState::AnfrageGesendet(request) = state else {
                    return Err(WorkflowError::invalid_state(
                        "AnfrageGesendet",
                        state.label(),
                    ));
                };
                if !matches!(
                    (request.orders_pid.as_u32(), ordrsp_pid.as_u32()),
                    (17004, 19007) | (17102, 19102) | (17113, 19114)
                ) {
                    return Err(WorkflowError::rejected(format!(
                        "ORDRSP {ordrsp_pid} does not answer this request"
                    )));
                }
                if ordrsp_pid.as_u32() == 19114 {
                    let matched = request
                        .reading
                        .as_ref()
                        .zip(request.complaint.as_ref())
                        .zip(complaint_answer.as_ref())
                        .is_some_and(|((order, complaint), (product, answer))| {
                            answer.codeliste.as_deref() == Some(complaint.rejection_list.as_str())
                                && matches!(
                                    (order.reply_pid, product.as_str()),
                                    (13018 | 13025, "Z11") | (13017, "Z12") | (13019, "Z35")
                                )
                        });
                    if !matched {
                        return Err(WorkflowError::rejected(
                            "the rejection does not match the complaint product and requester",
                        ));
                    }
                }
                Ok(vec![DatenabrufEvent::AnfrageAbgelehnt {
                    answer: complaint_answer.map(|(_, answer)| answer),
                    ordrsp_pid,
                    reason,
                    message_ref,
                }]
                .into())
            }

            DatenabrufCommand::TimeoutExpired { deadline_id, label } => {
                if !window_open(&label, lapsed) {
                    return Ok(WorkflowOutput::events(vec![]));
                }
                Ok(vec![DatenabrufEvent::DeadlineExpired { deadline_id, label }].into())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn anfrage(pid: u32, gesendet_am: time::OffsetDateTime) -> DatenabrufCommand {
        if pid == 17102 {
            return DatenabrufCommand::IssueReadings {
                complaint: None,
                order: mako_engine::types::ReadingOrder {
                    document: "ORDERS-1".into(),
                    requester: "9900357000004".into(),
                    operator: "9900555000005".into(),
                    point: "DE00056266802AO6G56M11SN51G21M24S".into(),
                    reply_pid: 13018,
                    from: gesendet_am,
                    until: gesendet_am + time::Duration::minutes(15),
                },
                message: "reviewed 17102".into(),
                sent_at: gesendet_am,
            };
        }
        DatenabrufCommand::SendAnfrage {
            orders_pid: Pruefidentifikator::new(pid).expect("valid PID"),
            recipient: MarktpartnerCode::new("9900000000003"),
            malo: None,
            message_ref: MessageRef::new("ORDERS-1"),
            payload: serde_json::json!({}),
            gesendet_am,
        }
    }

    /// The Anfrage von Werten is a Geschäftsdatenanfrage (GPKE Teil 4 Kap.
    /// 3.2): its answer is due by the end of the next Werktag. The WiM
    /// Anforderung starts no window here.
    #[test]
    fn an_anfrage_von_werten_registers_the_one_werktag_window() {
        // Mittwoch, 07.10.2026 → Ablauf Donnerstag, 08.10.2026.
        let sent = time::macros::datetime!(2026-10-07 10:00 UTC);
        let out =
            GpkeDatenabrufWorkflow::handle(&DatenabrufState::default(), anfrage(17_102, sent))
                .expect("accepted");
        assert_eq!(out.deadlines.len(), 1);
        assert_eq!(out.deadlines[0].label, ANTWORT_WINDOW_LABEL);
        assert_eq!(
            out.deadlines[0].due_at,
            mako_fristen::end_of_day_berlin(time::macros::date!(2026 - 10 - 08))
        );

        let out =
            GpkeDatenabrufWorkflow::handle(&DatenabrufState::default(), anfrage(17_004, sent))
                .expect("accepted");
        assert!(out.deadlines.is_empty());
    }

    /// The MSB's Ablehnung of an Anforderung von Werten (ORDRSP 19007, ORDRSP
    /// AHB 1.1b Kap. 4.13) closes the 17004 process this side sent.
    #[test]
    fn a_19007_closes_the_anforderung_von_werten() {
        let sent = time::macros::datetime!(2026-10-07 10:00 UTC);
        let out =
            GpkeDatenabrufWorkflow::handle(&DatenabrufState::default(), anfrage(17_004, sent))
                .expect("accepted");
        let state = out
            .events
            .iter()
            .fold(DatenabrufState::default(), GpkeDatenabrufWorkflow::apply);
        let out = GpkeDatenabrufWorkflow::handle(
            &state,
            DatenabrufCommand::ReceiveAblehnung {
                complaint_answer: None,
                ordrsp_pid: Pruefidentifikator::new(19_007).expect("valid PID"),
                reason: None,
                message_ref: MessageRef::new("ORDRSP-19007"),
            },
        )
        .expect("19007 answers a 17004");
        let state = out.events.iter().fold(state, GpkeDatenabrufWorkflow::apply);
        assert!(
            matches!(state, DatenabrufState::Abgelehnt { ordrsp_pid, .. } if ordrsp_pid.as_u32() == 19_007),
            "{state:?}"
        );
    }

    #[test]
    fn verlauf_states_orders_out_ordrsp_and_mscons_in() {
        let sent = time::macros::datetime!(2026-10-07 10:00 UTC);
        let out =
            GpkeDatenabrufWorkflow::handle(&DatenabrufState::default(), anfrage(17_102, sent))
                .expect("accepted");
        assert_eq!(
            out.events[0].verlauf(),
            Some(Verlauf {
                richtung: Richtung::Ausgang,
                pid: Some(17_102),
                message_ref: Some("ORDERS-1".to_owned()),
            })
        );
        let abgelehnt = DatenabrufEvent::AnfrageAbgelehnt {
            answer: None,
            ordrsp_pid: Pruefidentifikator::new(19_102).expect("valid PID"),
            reason: None,
            message_ref: MessageRef::new("ORDRSP-1"),
        };
        assert_eq!(
            abgelehnt.verlauf(),
            Some(Verlauf {
                richtung: Richtung::Eingang,
                pid: Some(19_102),
                message_ref: Some("ORDRSP-1".to_owned()),
            })
        );
        let expired = DatenabrufEvent::DeadlineExpired {
            deadline_id: DeadlineId::new(),
            label: ANTWORT_WINDOW_LABEL.into(),
        };
        assert_eq!(expired.verlauf(), None);
    }
}
