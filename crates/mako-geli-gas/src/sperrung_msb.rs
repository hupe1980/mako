//! Sperrung Gas — gMSB side: the GNB's Anfrage Sperrung (ORDERS 17116).
//!
//! The GNB asks the gMSB to agree to the Sperrung and the later Entsperrung
//! (Anwendungsübersicht der Prüfidentifikatoren 4.0 lfd. Nr. 12530–12550,
//! „AWH Sperrprozesse", NB an MSB). The gMSB answers with ORDRSP 19118
//! (Bestätigung) or 19119 (Ablehnung) out of `E_1001` „Anfrage prüfen (Basiert
//! auf Strom EBD: E_0488_Anfrage prüfen)" (EBD 4.3 Kap. 18.2.2, S. 814–815):
//! `BGM+Z51`, `SG1 RFF+ON` the 17116's `BGM` DE 1004 (Hinweis `[529]`), `SG2
//! AJT` the code with „EBD Nr. E_1001" (`[493]`, recipient of the Sparte Gas),
//! and beside `A02`/`A03` the problem named in `SG2 FTX+AAP` (`[43]`) — ORDRSP
//! AHB 1.1b Kap. 4.3.1, S. 17–18.
//!
//! | PID   | Message                       | Direction  |
//! |-------|-------------------------------|------------|
//! | 17116 | Anfrage Sperrung              | GNB → gMSB |
//! | 19118 | Bestätigung Anfrage Sperrung  | gMSB → GNB |
//! | 19119 | Ablehnung Anfrage Sperrung    | gMSB → GNB |
//!
//! # The Frist and its lapse
//!
//! BDEW-AWH Sperrprozesse Gas V1.0 Kap. 3.2.2 Nr. 4 (S. 11): „Unverzüglich,
//! spätestens jedoch innerhalb von 3 WT nach Eingang der Anfrage" —
//! [`mako_fristen::antwort`]'s 17116 row, which both Sparten share. The same
//! step states the lapse's outcome: „Verstreicht die Frist, ohne dass die
//! Antwort auf die Anfrage beim NB eingeht, gilt dies als Zustimmung im Sinne
//! „MSB hat Durchführung der Sperrung und Entsperrung durch NB zugestimmt“.
//! Nach Ablauf der Frist eingehende Antworten sind für den Fortlauf dieses
//! Prozesses unerheblich." A lapse is therefore the sourced end state
//! [`SperrungMsbGasState::ZustimmungFingiert`], not a `FristAbgelaufen`.
//!
//! # Why its own workflow
//!
//! The GNB's [`crate::sperrung_nb`] process runs on the same Marktlokation; a
//! deployment that is GNB and gMSB at once would otherwise resume its own
//! Sperrauftrag with the gMSB's copy of the Anfrage.

use mako_engine::envelope::{Antwortcode, Richtung, Verlauf};
use mako_engine::{
    error::WorkflowError,
    ids::DeadlineId,
    outbox::PendingOutbox,
    types::{MaLo, MarktpartnerCode, MessageRef, Pruefidentifikator},
    workflow::{CommandPayload, EventPayload, Workflow, WorkflowOutput},
};

/// Workflow name for the gMSB side of the Anfrage Sperrung Gas.
pub const WORKFLOW_NAME: &str = "geli-gas-sperrung-msb";

/// ORDERS 17116 „Anfrage Sperrung", GNB → gMSB.
pub const ANFRAGE_PID: u32 = 17_116;

/// NB → MSB cancellation (ORDCHG AHB 1.1 ch. 3.1, pp. 6–7).
pub const CANCELLATION_PID: u32 = 39_001;

/// ORDRSP 19118 „Bestätigung Anfrage Sperrung".
pub const BESTAETIGUNG_PID: u32 = mako_fristen::antwort::MSB_SUSPENSION_ANSWER_PIDS.0;

/// ORDRSP 19119 „Ablehnung Anfrage Sperrung".
pub const ABLEHNUNG_PID: u32 = mako_fristen::antwort::MSB_SUSPENSION_ANSWER_PIDS.1;

/// `BGM` DE 1001 of the answer — `Z51` „Sperrung", the only value the 19118 /
/// 19119 columns admit (ORDRSP AHB 1.1b Kap. 4.3.1, S. 17).
pub const BGM_SPERRUNG: &str = "Z51";

/// The gMSB's answer window on an Anfrage Sperrung — 3 WT nach Eingang (AWH
/// Sperrprozesse Gas V1.0 Kap. 3.2.2 Nr. 4), read from [`mako_fristen::antwort`].
pub const ANTWORT_WINDOW_LABEL: &str = "geli-gas-sperrung-msb-antwort";

/// When the gMSB's answer to an Anfrage Sperrung received at `eingang` is due:
/// the 17116 row of [`mako_fristen::antwort`].
#[must_use]
pub fn antwortfrist(eingang: time::OffsetDateTime) -> Option<time::OffsetDateTime> {
    mako_fristen::antwort::antwort_deadline(ANFRAGE_PID, eingang)
}

/// The Anfrage as the gMSB received it.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct AnfrageSperrungGas {
    /// Digest of the original ORDERS business segments.
    pub content_digest: String,
    /// The GNB asking — `NAD+MS`.
    pub netzbetreiber: MarktpartnerCode,
    /// The gMSB asked — `NAD+MR`; the answer's sender.
    pub msb: MarktpartnerCode,
    /// The Marktlokation — `SG2 LOC+172`.
    pub malo: MaLo,
    /// The ORDERS' `BGM` DE 1004, echoed in the answer's `SG1 RFF+ON`.
    pub dokumentennummer: String,
    /// Interchange reference of the inbound ORDERS.
    pub message_ref: MessageRef,
}

impl AnfrageSperrungGas {
    fn notification(&self, kind: &'static str) -> PendingOutbox {
        PendingOutbox::new(
            kind,
            "",
            serde_json::json!({
                "pid": ANFRAGE_PID, "malo_id": self.malo, "sparte": "GAS",
                "own_mp_id": self.msb, "own_role": "MSB", "partner_mp_id": self.netzbetreiber,
                "order_reference": self.dokumentennummer, "answer_context": "owed"
            }),
        )
        .caused_by(0)
    }
}

/// The gMSB's answer as sent.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct AntwortSperrungGas {
    /// 19118 or 19119 — picked by the code's Cluster.
    pub pid: Pruefidentifikator,
    /// The `E_1001` code.
    pub antwortcode: String,
    /// Reference of the outbound ORDRSP.
    pub message_ref: MessageRef,
}

/// Events of the gMSB-side Anfrage Sperrung.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "type", content = "data")]
pub enum SperrungMsbGasEvent {
    /// ORDERS 17116 received.
    AnfrageEingegangen {
        /// ORDERS Prüfidentifikator (17116).
        pid: Pruefidentifikator,
        /// The Anfrage.
        anfrage: AnfrageSperrungGas,
    },
    /// The NB forwarded the cancellation of its original 17116.
    CancellationReceived {
        /// UNH reference of the inbound 39001.
        message_ref: MessageRef,
    },
    /// An identical order delivered with its own transport reference.
    Redelivered {
        /// UNH reference of the delivery being acknowledged.
        message_ref: MessageRef,
    },
    /// The ORDERS failed its AHB check.
    AnfrageUngueltig {
        /// The findings.
        reason: String,
    },
    /// The gMSB answered with ORDRSP 19118 / 19119.
    AntwortGesendet {
        /// The answer.
        antwort: AntwortSperrungGas,
        /// The tree the code was read from (`E_1001`).
        codeliste: String,
    },
    /// The 3-WT window passed without an answer: the AWH counts that as the
    /// Zustimmung (Kap. 3.2.2 Nr. 4).
    ZustimmungFingiert {
        /// The fired deadline.
        deadline_id: DeadlineId,
        /// Its label.
        label: Box<str>,
    },
}

impl EventPayload for SperrungMsbGasEvent {
    fn event_type(&self) -> &'static str {
        match self {
            Self::CancellationReceived { .. } => "SperrungMsbGasCancellationReceived",
            Self::Redelivered { .. } => "SperrungMsbGasRedelivered",
            Self::AnfrageEingegangen { .. } => "SperrungMsbGasAnfrageEingegangen",
            Self::AnfrageUngueltig { .. } => "SperrungMsbGasAnfrageUngueltig",
            Self::AntwortGesendet { .. } => "SperrungMsbGasAntwortGesendet",
            Self::ZustimmungFingiert { .. } => "SperrungMsbGasZustimmungFingiert",
        }
    }

    fn verlauf(&self) -> Option<Verlauf> {
        match self {
            Self::CancellationReceived { message_ref } => Some(Verlauf {
                richtung: Richtung::Eingang,
                pid: Some(CANCELLATION_PID),
                message_ref: Some(message_ref.as_str().to_owned()),
            }),
            Self::Redelivered { message_ref } => Some(Verlauf {
                richtung: Richtung::Eingang,
                pid: Some(ANFRAGE_PID),
                message_ref: Some(message_ref.as_str().to_owned()),
            }),
            Self::AnfrageEingegangen { pid, anfrage } => Some(Verlauf {
                richtung: Richtung::Eingang,
                pid: Some(pid.as_u32()),
                message_ref: Some(anfrage.message_ref.as_str().to_owned()),
            }),
            Self::AntwortGesendet { antwort, .. } => Some(Verlauf {
                richtung: Richtung::Ausgang,
                pid: Some(antwort.pid.as_u32()),
                message_ref: Some(antwort.message_ref.as_str().to_owned()),
            }),
            Self::AnfrageUngueltig { .. } | Self::ZustimmungFingiert { .. } => None,
        }
    }

    fn antwort(&self) -> Option<Antwortcode> {
        match self {
            Self::AntwortGesendet { antwort, codeliste } => Some(Antwortcode {
                code: antwort.antwortcode.clone(),
                codeliste: Some(codeliste.clone()),
            }),
            _ => None,
        }
    }
}

/// State of the gMSB-side Anfrage Sperrung.
///
/// ```text
/// New → Offen → Beantwortet          (ORDRSP 19118 / 19119 sent)
///            ↘ ZustimmungFingiert   (3 WT passed without an answer)
///     ↘ Ungueltig                    (AHB check failed)
/// ```
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(tag = "status", content = "data")]
pub enum SperrungMsbGasState {
    /// Nothing received yet.
    #[default]
    New,
    /// The Anfrage is open; the gMSB owes its answer.
    Offen(AnfrageSperrungGas),
    /// The NB withdrew the order naming this original 17116.
    Cancelled(AnfrageSperrungGas),
    /// The Anfrage failed its AHB check.
    Ungueltig {
        /// The findings.
        reason: String,
    },
    /// The Frist passed: the AWH counts the silence as Zustimmung.
    ZustimmungFingiert(AnfrageSperrungGas),
    /// The gMSB answered.
    Beantwortet {
        /// The Anfrage.
        anfrage: AnfrageSperrungGas,
        /// The answer.
        antwort: AntwortSperrungGas,
    },
}

impl SperrungMsbGasState {
    /// Stable label of the variant.
    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self {
            Self::Cancelled(_) => "Cancelled",
            Self::New => "New",
            Self::Offen(_) => "Offen",
            Self::Ungueltig { .. } => "Ungueltig",
            Self::ZustimmungFingiert(_) => "ZustimmungFingiert",
            Self::Beantwortet { .. } => "Beantwortet",
        }
    }

    /// Whether the process has ended.
    #[must_use]
    pub const fn is_terminal(&self) -> bool {
        matches!(
            self,
            Self::Cancelled(_)
                | Self::Ungueltig { .. }
                | Self::ZustimmungFingiert(_)
                | Self::Beantwortet { .. }
        )
    }
}

impl mako_engine::workflow::OccupiesBusinessKey for SperrungMsbGasState {
    /// An open Anfrage holds the Marktlokation; a settled one does not.
    fn occupies_business_key(&self) -> bool {
        matches!(self, Self::Offen(_))
    }
}

/// Commands of the gMSB-side Anfrage Sperrung.
#[derive(Debug, Clone)]
#[cfg_attr(feature = "testing", derive(serde::Serialize, serde::Deserialize))]
pub enum SperrungMsbGasCommand {
    /// Forwarded cancellation that names this original 17116.
    ReceiveCancellation {
        /// UNH reference of the inbound 39001.
        message_ref: MessageRef,
    },
    /// Inbound ORDERS 17116.
    ReceiveAnfrage {
        /// Prüfidentifikator read from `SG1 RFF+Z13`.
        pid: Pruefidentifikator,
        /// The Anfrage.
        anfrage: AnfrageSperrungGas,
        /// `true` when the AHB check passed.
        validation_passed: bool,
        /// The findings when it did not.
        validation_errors: Vec<String>,
    },
    /// The gMSB answers out of `E_1001`.
    SendAntwort {
        /// The `E_1001` code; its Cluster picks 19118 or 19119.
        antwortcode: String,
        /// `SG2 FTX+AAP` — the problem named, Muss beside `A02`/`A03`.
        freitext: Option<String>,
        /// Reference of the outbound ORDRSP.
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

impl CommandPayload for SperrungMsbGasCommand {}

/// The answer PID for `antwortcode` out of `E_1001`.
fn antwort_pid(antwortcode: &str, freitext: Option<&str>) -> Result<u32, WorkflowError> {
    let tree = mako_pruefung::codes::EBD_ANFRAGE_SPERRUNG_MSB_GAS;
    let code = mako_pruefung::codes::lookup(tree, antwortcode).ok_or_else(|| {
        WorkflowError::validation(format!(
            "{antwortcode:?} is not published in {tree} (EBD 4.3 Kap. 18.2.2)"
        ))
    })?;
    if code.braucht_bemerkung && freitext.is_none_or(|t| t.trim().is_empty()) {
        return Err(WorkflowError::validation(format!(
            "{antwortcode:?} of {tree} requires the problem named — SG2 FTX+AAP is Muss beside \
             it (ORDRSP AHB 1.1b Kap. 4.3.1, [43])"
        )));
    }
    match code.ist_zustimmung() {
        Some(true) => Ok(BESTAETIGUNG_PID),
        Some(false) => Ok(ABLEHNUNG_PID),
        None => Err(WorkflowError::validation(format!(
            "{antwortcode:?} of {tree} is neither a Zustimmung nor an Ablehnung"
        ))),
    }
}

/// The gMSB side of the Anfrage Sperrung Gas (ORDERS 17116).
pub struct GeliGasSperrungMsbWorkflow;

/// The one guard a fired deadline passes: the answer window is open while the
/// Anfrage is.
fn window_open(label: &str, state: &SperrungMsbGasState) -> bool {
    label == ANTWORT_WINDOW_LABEL && matches!(state, SperrungMsbGasState::Offen(_))
}

impl Workflow for GeliGasSperrungMsbWorkflow {
    type State = SperrungMsbGasState;
    type Event = SperrungMsbGasEvent;
    type Command = SperrungMsbGasCommand;

    const DEADLINE_LABELS: &'static [&'static str] = &[ANTWORT_WINDOW_LABEL];
    /// The lapse is the Zustimmung the source states: the process goes on and
    /// nobody is in breach.
    const SCHEDULE_LABELS: &'static [&'static str] = Self::DEADLINE_LABELS;

    fn on_deadline(
        deadline: &mako_engine::deadline::Deadline,
        state: &Self::State,
    ) -> Option<Self::Command> {
        window_open(deadline.label(), state).then(|| SperrungMsbGasCommand::TimeoutExpired {
            deadline_id: deadline.deadline_id(),
            label: deadline.label().into(),
        })
    }

    fn apply(state: Self::State, event: &Self::Event) -> Self::State {
        match event {
            SperrungMsbGasEvent::CancellationReceived { .. } => match state {
                SperrungMsbGasState::Offen(order)
                | SperrungMsbGasState::Beantwortet { anfrage: order, .. }
                | SperrungMsbGasState::ZustimmungFingiert(order) => {
                    SperrungMsbGasState::Cancelled(order)
                }
                other => other,
            },
            SperrungMsbGasEvent::Redelivered { .. } => state,
            SperrungMsbGasEvent::AnfrageEingegangen { anfrage, .. } => {
                SperrungMsbGasState::Offen(anfrage.clone())
            }
            SperrungMsbGasEvent::AnfrageUngueltig { reason } => SperrungMsbGasState::Ungueltig {
                reason: reason.clone(),
            },
            SperrungMsbGasEvent::ZustimmungFingiert { .. } => match state {
                SperrungMsbGasState::Offen(anfrage) => {
                    SperrungMsbGasState::ZustimmungFingiert(anfrage)
                }
                other => other,
            },
            SperrungMsbGasEvent::AntwortGesendet { antwort, .. } => match state {
                SperrungMsbGasState::Offen(anfrage) => SperrungMsbGasState::Beantwortet {
                    anfrage,
                    antwort: antwort.clone(),
                },
                other => other,
            },
        }
    }

    fn handle(
        state: &Self::State,
        command: Self::Command,
    ) -> Result<WorkflowOutput<Self::Event>, WorkflowError> {
        match command {
            SperrungMsbGasCommand::ReceiveCancellation { message_ref } => {
                let notification = match state {
                    SperrungMsbGasState::Offen(order) => {
                        Some(order.notification("ProcessCompleted"))
                    }
                    SperrungMsbGasState::Beantwortet { .. }
                    | SperrungMsbGasState::Cancelled(_)
                    | SperrungMsbGasState::ZustimmungFingiert(_) => None,
                    _ => {
                        return Err(WorkflowError::invalid_state(
                            "received 17116",
                            state.label(),
                        ));
                    }
                };
                Ok(WorkflowOutput::with_outbox(
                    vec![SperrungMsbGasEvent::CancellationReceived { message_ref }],
                    notification.into_iter().collect(),
                ))
            }
            SperrungMsbGasCommand::ReceiveAnfrage {
                pid,
                anfrage,
                validation_passed,
                validation_errors,
            } => {
                let previous = match state {
                    SperrungMsbGasState::Offen(original)
                    | SperrungMsbGasState::Cancelled(original)
                    | SperrungMsbGasState::Beantwortet {
                        anfrage: original, ..
                    }
                    | SperrungMsbGasState::ZustimmungFingiert(original) => Some(original),
                    _ => None,
                };
                if validation_passed
                    && pid.as_u32() == ANFRAGE_PID
                    && previous.is_some_and(|p| p.content_digest == anfrage.content_digest)
                {
                    return Ok(vec![SperrungMsbGasEvent::Redelivered {
                        message_ref: anfrage.message_ref,
                    }]
                    .into());
                }
                if !matches!(state, SperrungMsbGasState::New) {
                    return Err(WorkflowError::invalid_state("New", state.label()));
                }
                if pid.as_u32() != ANFRAGE_PID {
                    return Err(WorkflowError::rejected(format!(
                        "expected the Anfrage Sperrung {ANFRAGE_PID}, got {pid}"
                    )));
                }
                let notification =
                    validation_passed.then(|| anfrage.notification("ProcessInitiated"));
                let mut events = vec![SperrungMsbGasEvent::AnfrageEingegangen { pid, anfrage }];
                if !validation_passed {
                    events.push(SperrungMsbGasEvent::AnfrageUngueltig {
                        reason: validation_errors.join("; "),
                    });
                }
                Ok(WorkflowOutput::with_outbox(
                    events,
                    notification.into_iter().collect(),
                ))
            }
            SperrungMsbGasCommand::SendAntwort {
                antwortcode,
                freitext,
                message_ref,
            } => {
                let SperrungMsbGasState::Offen(anfrage) = state else {
                    return Err(WorkflowError::invalid_state("Offen", state.label()));
                };
                let pid = antwort_pid(&antwortcode, freitext.as_deref())?;
                let codeliste = mako_pruefung::codes::EBD_ANFRAGE_SPERRUNG_MSB_GAS;
                let antwort = AntwortSperrungGas {
                    pid: Pruefidentifikator::new(pid)
                        .map_err(|e| WorkflowError::validation(format!("answer PID {pid}: {e}")))?,
                    antwortcode,
                    message_ref,
                };
                let outbox = vec![
                    PendingOutbox::typed(
                        anfrage.netzbetreiber.as_str(),
                        &mako_engine::payload::OrdrspPayload {
                            pid: Some(pid),
                            sender: Some(anfrage.msb.as_str().to_owned()),
                            receiver: Some(anfrage.netzbetreiber.as_str().to_owned()),
                            message_ref: Some(antwort.message_ref.as_str().to_owned()),
                            document_code: Some(BGM_SPERRUNG.to_owned()),
                            document_id: Some(antwort.message_ref.as_str().to_owned()),
                            order_reference: Some(anfrage.dokumentennummer.clone()),
                            antwort_code: Some(antwort.antwortcode.clone()),
                            antwort_codeliste: Some(codeliste.to_owned()),
                            antwort_freitext: freitext,
                            ..Default::default()
                        },
                    )
                    .caused_by(0),
                    anfrage.notification("ProcessCompleted"),
                ];
                Ok(WorkflowOutput::with_outbox(
                    vec![SperrungMsbGasEvent::AntwortGesendet {
                        antwort,
                        codeliste: codeliste.to_owned(),
                    }],
                    outbox,
                ))
            }
            SperrungMsbGasCommand::TimeoutExpired { deadline_id, label } => {
                let SperrungMsbGasState::Offen(order) = state else {
                    return Ok(WorkflowOutput::events(vec![]));
                };
                if !window_open(&label, state) {
                    return Ok(WorkflowOutput::events(vec![]));
                }
                Ok(WorkflowOutput::with_outbox(
                    vec![SperrungMsbGasEvent::ZustimmungFingiert { deadline_id, label }],
                    vec![order.notification("ProcessCompleted")],
                ))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn offen() -> SperrungMsbGasState {
        let out = GeliGasSperrungMsbWorkflow::handle(
            &SperrungMsbGasState::New,
            SperrungMsbGasCommand::ReceiveAnfrage {
                pid: Pruefidentifikator::new(ANFRAGE_PID).expect("pid"),
                anfrage: AnfrageSperrungGas {
                    content_digest: "test-order".into(),
                    netzbetreiber: MarktpartnerCode::new("9870012345678"),
                    msb: MarktpartnerCode::new("9807317000007"),
                    malo: MaLo::new("51238696012"),
                    dokumentennummer: "SPERR-GAS-1".to_owned(),
                    message_ref: MessageRef::new("UNH-17116"),
                },
                validation_passed: true,
                validation_errors: vec![],
            },
        )
        .expect("received");
        out.events
            .iter()
            .fold(SperrungMsbGasState::New, GeliGasSperrungMsbWorkflow::apply)
    }

    fn antwort(code: &str, freitext: Option<&str>) -> SperrungMsbGasCommand {
        SperrungMsbGasCommand::SendAntwort {
            antwortcode: code.to_owned(),
            freitext: freitext.map(str::to_owned),
            message_ref: MessageRef::new("ORDRSP-1"),
        }
    }

    /// The Cluster of the `E_1001` code picks the PID, and the answer ends the
    /// process.
    #[test]
    fn the_e_1001_cluster_picks_the_answer_pid() {
        let out =
            GeliGasSperrungMsbWorkflow::handle(&offen(), antwort("A01", None)).expect("Zustimmung");
        assert_eq!(out.outbox[0].payload["pid"], BESTAETIGUNG_PID);
        assert_eq!(out.outbox[0].payload["antwort_codeliste"], "E_1001");
        assert_eq!(out.outbox[0].payload["order_reference"], "SPERR-GAS-1");
        let typed = <mako_engine::payload::OrdrspPayload as mako_engine::payload::OutboundPayload>::from_payload(&out.outbox[0].payload)
            .expect("the ORDRSP reads back as its typed payload");
        assert_eq!(typed.antwort_code.as_deref(), Some("A01"));
        let ende = out
            .events
            .iter()
            .fold(offen(), GeliGasSperrungMsbWorkflow::apply);
        assert!(ende.is_terminal());

        let out = GeliGasSperrungMsbWorkflow::handle(
            &offen(),
            antwort("A02", Some("Verhinderungsgrund angezeigt")),
        )
        .expect("Ablehnung");
        assert_eq!(out.outbox[0].payload["pid"], ABLEHNUNG_PID);
    }

    /// `A02`/`A03` need the problem named; a code `E_1001` does not publish is
    /// refused.
    #[test]
    fn an_unnamed_problem_or_a_foreign_code_is_refused() {
        assert!(GeliGasSperrungMsbWorkflow::handle(&offen(), antwort("A03", None)).is_err());
        assert!(GeliGasSperrungMsbWorkflow::handle(&offen(), antwort("A09", None)).is_err());
    }

    /// Three Werktage after receipt: received Freitag 06.11.2026, due by the
    /// end of Mittwoch 11.11.2026. The lapse is the Zustimmung the AWH states,
    /// and an answer after it has no open Anfrage to answer.
    #[test]
    fn a_lapsed_window_is_the_fingierte_zustimmung() {
        assert_eq!(
            antwortfrist(time::macros::datetime!(2026-11-06 09:00 UTC)),
            Some(mako_fristen::end_of_day_berlin(time::macros::date!(
                2026 - 11 - 11
            )))
        );
        let expired = || SperrungMsbGasCommand::TimeoutExpired {
            deadline_id: DeadlineId::new(),
            label: ANTWORT_WINDOW_LABEL.into(),
        };
        let out = GeliGasSperrungMsbWorkflow::handle(&offen(), expired()).expect("accepted");
        let ende = out
            .events
            .iter()
            .fold(offen(), GeliGasSperrungMsbWorkflow::apply);
        assert!(
            matches!(ende, SperrungMsbGasState::ZustimmungFingiert(_)),
            "{ende:?}"
        );
        assert!(ende.is_terminal());
        assert!(
            GeliGasSperrungMsbWorkflow::handle(&ende, expired())
                .expect("accepted")
                .events
                .is_empty()
        );
        assert!(GeliGasSperrungMsbWorkflow::handle(&ende, antwort("A01", None)).is_err());
    }
}
