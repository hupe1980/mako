//! WiM **Weiterverpflichtung des MSB** — ORDERS 17002 → ORDRSP 19003 / 19004.
//!
//! # What this process is for
//!
//! WiM Strom Teil 1 Kap. 2.1.1 forbids a Messlokation ever being unassigned:
//! „Ist eine Messlokation zu einem Zeitpunkt in Bezug auf den
//! Messstellenbetrieb nicht einem wMSB zugeordnet, so ist sie dem gMSB
//! zuzuordnen." When an Ende Messstellenbetrieb has no successor lined up, the
//! NB may keep the outgoing MSB in place while the gMSB prepares to take over —
//! Kap. 2.4.2 Prozessschritte 5 and 6.
//!
//! ```text
//! MSBA ──UTILMD 55051 Abmeldung──────────────────────────────────▶ NB
//! MSBA ◀─UTILMD 55052 vorläufige Bestätigung──── 7 WT ────────────  NB
//!      gMSB ◀─UTILMD 55168 Verpflichtungsanfrage── 8.–5. WT vor ─── NB
//!      gMSB ──UTILMD 55169/55170 Antwort───────── 1 WT ───────────▶ NB
//! MSBA ◀─ORDERS 17002 Weiterverpflichtung─────── 1 WT ────────────  NB
//! MSBA ──ORDRSP 19003/19004 Antwort───────────── 1 WT ───────────▶ NB
//! ```
//!
//! # Not the Geräteübernahme
//!
//! 17001 is MSBN → MSBA and asks to buy equipment; 17002 is NB → MSBA and
//! orders the recipient to keep operating the metering point. Different
//! direction, Frist and Entscheidungsbaum, so a separate workflow.
//!
//! # The cap
//!
//! „Längstens drei Monate" on an Anschlussnutzerwechsel, „längstens einen
//! Monat" otherwise (Kap. 2.4.2 Nr. 4). Which of `Z13` / `Z14` / `Z22` an
//! overshoot earns is decided by
//! [`mako_pruefung::msb::pruefe_weiterverpflichtung`]; this module is the
//! process around it.

use std::collections::HashMap;

use mako_engine::envelope::{Antwortcode, Richtung, Verlauf};
use mako_engine::{
    envelope::EventEnvelope,
    error::WorkflowError,
    ids::DeadlineId,
    outbox::PendingOutbox,
    projection::Projection,
    types::{MarktpartnerCode, MeLo, MessageRef, Pruefidentifikator, Sparte},
    workflow::{CommandPayload, EventPayload, Workflow, WorkflowOutput},
};

/// Workflow name used for PID routing and `WorkflowId` construction.
pub const WORKFLOW_NAME: &str = "wim-weiterverpflichtung";

/// ORDERS 17002 — „Weiterverpflichtung", NB → MSBA (Kap. 2.4.2 Nr. 5).
pub const AUFTRAG_PID: u32 = 17_002;

/// ORDRSP 19003 / 19004 — Bestätigung / Ablehnung Weiterverpflichtung,
/// MSBA → NB (Kap. 2.4.2 Nr. 6), decided by `E_0203`.
pub const ANTWORT_PIDS: (u32, u32) = (19_003, 19_004);

/// Every PID this process family uses, inbound and outbound.
///
/// Only [`AUFTRAG_PID`] is routed: the answers are outbox entries this workflow
/// renders. A deployment acting as the *NB* would send 17002 and receive
/// 19003/19004, and that side is not implemented.
pub const WEITERVERPFLICHTUNG_PIDS: &[u32] = &[AUFTRAG_PID, ANTWORT_PIDS.0, ANTWORT_PIDS.1];

/// Deadline label for the MSBA's answer window (1 Werktag, Kap. 2.4.2 Nr. 6).
pub const ANTWORT_WINDOW_LABEL: &str = "wim-weiterverpflichtung-antwort";

// ── Domain events ─────────────────────────────────────────────────────────────

/// Events emitted by the Weiterverpflichtung workflow.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "type", content = "data")]
pub enum WeiterverpflichtungEvent {
    /// Inbound ORDERS 17002 accepted — the NB has ordered continuation.
    AuftragEmpfangen {
        /// The Messlokation to keep operating.
        melo_id: MeLo,
        /// MP-ID of the ordering Netzbetreiber.
        nb: MarktpartnerCode,
        /// MP-ID of this party (the abgebender MSB).
        msba: MarktpartnerCode,
        /// The date up to which the NB wants the Messstellenbetrieb continued
        /// („verschobenes Zuordnungsende", YYYYMMDD).
        verschobenes_zuordnungsende: String,
        /// EDIFACT message reference of the ORDERS.
        message_ref: MessageRef,
        /// `BGM` DE 1004 of the ORDERS — what the answer names in `SG1
        /// RFF+ON`.
        #[serde(default)]
        dokumentennummer: String,
        /// Digest of the business segments, independent of the delivery.
        content_digest: String,
        /// Which Sparte the Use-Case runs in.
        ///
        /// ORDERS 17002 and its ORDRSP answers are Sparte-neutral AHBs — the
        /// same Prüfidentifikatoren carry the Strom and the Gas
        /// Weiterverpflichtung. The Sparte comes from the interchange
        /// recipient's MP-ID and decides the Entscheidungsbaum (`E_0203`
        /// against `E_2004`) and therefore the Codeliste DE 1082 must name
        /// (`S_0061`/`S_0062` against `G_0072`/`G_0073`).
        sparte: Sparte,
    },
    /// An unchanged order arrived under another delivery.
    Redelivered {
        /// UNH reference of the new delivery.
        message_ref: MessageRef,
    },
    /// The ORDRSP answer went out.
    AntwortGesendet {
        /// Original ordering NB.
        nb: MarktpartnerCode,
        /// Original addressed MSBA.
        msba: MarktpartnerCode,
        /// Original ORDERS BGM echoed by SG1 RFF+ON.
        dokumentennummer: String,
        /// 19003 (Bestätigung) or 19004 (Ablehnung).
        pruefidentifikator: Pruefidentifikator,
        /// `AJT` DE 4465 — `Z13`, `Z14` or `Z22`.
        antwort_code: String,
        /// The tree the code was resolved against — `E_0203` in Strom,
        /// `E_2004` in Gas, by the Sparte of the order.
        antwort_ebd: String,
        /// The corrected Abmeldetermin (`DTM` DE 2380), where the code names one.
        abweichender_termin: Option<String>,
    },
    /// The order was refused before it could be answered (validation failure).
    Rejected {
        /// Human-readable reason.
        reason: String,
    },
    /// A registered deadline expired.
    DeadlineExpired {
        /// Unique ID of the expired deadline.
        deadline_id: DeadlineId,
        /// Label identifying the deadline.
        label: Box<str>,
    },
}

impl EventPayload for WeiterverpflichtungEvent {
    fn event_type(&self) -> &'static str {
        match self {
            Self::AuftragEmpfangen { .. } => "WimWeiterverpflichtungAuftragEmpfangen",
            Self::Redelivered { .. } => "WimWeiterverpflichtungRedelivered",
            Self::AntwortGesendet { .. } => "WimWeiterverpflichtungAntwortGesendet",
            Self::Rejected { .. } => "WimWeiterverpflichtungRejected",
            Self::DeadlineExpired { .. } => "WimWeiterverpflichtungDeadlineExpired",
        }
    }

    fn verlauf(&self) -> Option<Verlauf> {
        match self {
            Self::AuftragEmpfangen { message_ref, .. } | Self::Redelivered { message_ref } => {
                Some(Verlauf {
                    richtung: Richtung::Eingang,
                    pid: Some(AUFTRAG_PID),
                    message_ref: Some(message_ref.as_str().to_owned()),
                })
            }
            Self::AntwortGesendet {
                pruefidentifikator, ..
            } => Some(Verlauf {
                richtung: Richtung::Ausgang,
                pid: Some(pruefidentifikator.as_u32()),
                message_ref: None,
            }),
            Self::Rejected { .. } | Self::DeadlineExpired { .. } => None,
        }
    }

    /// The ORDRSP states its `AJT` code and the tree it was resolved against;
    /// the wire Codeliste (`S_`/`G_`) is resolved from it on read.
    fn antwort(&self) -> Option<Antwortcode> {
        match self {
            Self::AntwortGesendet {
                antwort_code,
                antwort_ebd,
                ..
            } => Some(Antwortcode::new(
                antwort_code.clone(),
                Some(antwort_ebd.clone()),
            )),
            _ => None,
        }
    }
}

// ── Domain state ──────────────────────────────────────────────────────────────

/// Business data carried from `AuftragEmpfangen` onwards.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct WeiterverpflichtungData {
    /// The Messlokation.
    pub melo_id: MeLo,
    /// The ordering Netzbetreiber.
    pub nb: MarktpartnerCode,
    /// This party.
    pub msba: MarktpartnerCode,
    /// The date the NB asked for.
    pub verschobenes_zuordnungsende: String,
    /// `UNH` reference of the inbound ORDERS.
    pub message_ref: MessageRef,
    /// `BGM` DE 1004 of the inbound ORDERS — `SG1 RFF+ON` of the answer
    /// (ORDRSP AHB 1.1b Kap. 4.11, S. 49).
    #[serde(default)]
    pub dokumentennummer: String,
    /// Digest that identifies a redelivery of the same business contents.
    pub content_digest: String,
    /// The Sparte the Use-Case runs in — it picks the Entscheidungsbaum.
    pub sparte: Sparte,
}

/// The Weiterverpflichtung Entscheidungsbaum for a Sparte.
///
/// One Prozessschritt, two alphabets: `E_0203` publishes `Z13`/`Z14`/`Z22`
/// through the Strom Codelisten `S_0061`/`S_0062`, `E_2004` the same three
/// codes through the Gas lists `G_0072`/`G_0073`. The codes happen to spell the
/// same, the Codelisten do not — and DE 1082 names the Codeliste.
#[must_use]
pub const fn weiterverpflichtung_ebd(sparte: Sparte) -> &'static str {
    match sparte {
        Sparte::Strom => mako_pruefung::codes::EBD_WEITERVERPFLICHTUNG,
        Sparte::Gas => mako_pruefung::codes::EBD_WEITERVERPFLICHTUNG_GAS,
    }
}

/// State of a Weiterverpflichtung process.
///
/// ```text
/// New → AuftragEmpfangen → Beantwortet
///     ↘ Rejected
/// ```
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, Default)]
#[serde(tag = "status", content = "data")]
pub enum WeiterverpflichtungState {
    /// No events yet.
    #[default]
    New,
    /// Order received; the answer is owed within one Werktag.
    AuftragEmpfangen(WeiterverpflichtungData),
    /// The ORDRSP went out.
    Beantwortet(WeiterverpflichtungData),
    /// Terminal failure.
    Rejected {
        /// Reason.
        reason: String,
    },
    /// A window lapsed while the process still waited in `offen`, and no
    /// Festlegung gives that lapse an outcome.
    ///
    /// WiM Strom Teil 1 ch. 2.4.2 step 6, p. 35, and AWH WiM Gas 2.0 ch. 3.6.2 step 6, p. 33,
    /// leave the answer due after the one-Werktag deadline.
    FristAbgelaufen {
        /// Label of the lapsed window.
        label: String,
        /// The state the process was waiting in.
        offen: Box<WeiterverpflichtungState>,
    },
}

impl WeiterverpflichtungState {
    /// Stable label for the current variant.
    #[must_use]
    pub fn label(&self) -> &'static str {
        match self {
            Self::New => "New",
            Self::AuftragEmpfangen(_) => "AuftragEmpfangen",
            Self::Beantwortet(_) => "Beantwortet",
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

impl mako_engine::workflow::OccupiesBusinessKey for WeiterverpflichtungState {
    fn occupies_business_key(&self) -> bool {
        matches!(self.offen(), Self::AuftragEmpfangen(_))
    }
}

// ── Domain commands ───────────────────────────────────────────────────────────

/// Commands for the Weiterverpflichtung workflow.
#[derive(Clone)]
#[cfg_attr(feature = "testing", derive(serde::Serialize, serde::Deserialize))]
pub enum WeiterverpflichtungCommand {
    /// Inbound ORDERS 17002 from the NB.
    ReceiveAuftrag {
        /// Must be [`AUFTRAG_PID`].
        pid: Pruefidentifikator,
        /// MP-ID of the ordering Netzbetreiber.
        nb: MarktpartnerCode,
        /// MP-ID of this party.
        msba: MarktpartnerCode,
        /// The Messlokation.
        melo_id: MeLo,
        /// The date the NB wants the Messstellenbetrieb continued to.
        verschobenes_zuordnungsende: String,
        /// EDIFACT message reference.
        message_ref: MessageRef,
        /// `BGM` DE 1004 of the ORDERS.
        dokumentennummer: String,
        /// Digest of the business segments, independent of the delivery.
        content_digest: String,
        /// `true` if the ORDERS passed AHB validation.
        validation_passed: bool,
        /// Validation issues, for the `Rejected` event.
        validation_errors: Vec<String>,
        /// The Sparte of the interchange — the Sparte of **our own** MP-ID in
        /// `UNB` DE 0010, since every MP-ID covers exactly one (BDEW Allgemeine
        /// Festlegungen Kap. 2.13). ORDERS 17002 is a Sparte-neutral AHB, so this
        /// is the only thing that tells `E_0203` from `E_2004`.
        sparte: Sparte,
    },
    /// Send the ORDRSP answer.
    ///
    /// `antwort_code` must be published by the Sparte's tree — `E_0203` in
    /// Strom, `E_2004` in Gas: `Z13` (plain agreement),
    /// `Z14` (agreement to a corrected Abmeldetermin) or `Z22` (refusal, and
    /// only on a further order after the maximum was already reached). The
    /// cluster the code sits in — not a boolean — picks 19003 or 19004.
    DispatchAntwort {
        /// `AJT` DE 4465.
        antwort_code: String,
        /// `DTM` DE 2380 — required with `Z14` and `Z22`, which both name a
        /// corrected date.
        abweichender_termin: Option<String>,
    },
    /// A registered deadline fired.
    TimeoutExpired {
        /// Unique deadline ID.
        deadline_id: DeadlineId,
        /// Deadline label.
        label: Box<str>,
    },
}

impl CommandPayload for WeiterverpflichtungCommand {}

// ── Workflow ──────────────────────────────────────────────────────────────────

/// The WiM Weiterverpflichtung workflow (ORDERS 17002 → ORDRSP 19003/19004).
pub struct WimWeiterverpflichtungWorkflow;

/// The one guard a fired deadline passes: is the window `label` names still
/// open in `state`?
///
/// The answer window is open while the ORDRSP is owed (`AuftragEmpfangen`).
fn window_open(label: &str, state: &WeiterverpflichtungState) -> bool {
    label == ANTWORT_WINDOW_LABEL && matches!(state, WeiterverpflichtungState::AuftragEmpfangen(_))
}

impl Workflow for WimWeiterverpflichtungWorkflow {
    type State = WeiterverpflichtungState;
    type Event = WeiterverpflichtungEvent;
    type Command = WeiterverpflichtungCommand;

    const DEADLINE_LABELS: &'static [&'static str] = &[ANTWORT_WINDOW_LABEL];

    fn on_deadline(
        deadline: &mako_engine::deadline::Deadline,
        state: &Self::State,
    ) -> Option<Self::Command> {
        window_open(deadline.label(), state).then(|| WeiterverpflichtungCommand::TimeoutExpired {
            deadline_id: deadline.deadline_id(),
            label: deadline.label().into(),
        })
    }

    fn apply(state: Self::State, event: &Self::Event) -> Self::State {
        // A lapsed window leaves the process waiting where it was; the next
        // event moves it on from there.
        let state = match state {
            WeiterverpflichtungState::FristAbgelaufen { offen, .. }
                if !matches!(event, WeiterverpflichtungEvent::Redelivered { .. }) =>
            {
                *offen
            }
            other => other,
        };
        match event {
            WeiterverpflichtungEvent::Redelivered { .. } => state,
            WeiterverpflichtungEvent::AuftragEmpfangen {
                melo_id,
                nb,
                msba,
                verschobenes_zuordnungsende,
                message_ref,
                content_digest,
                dokumentennummer,
                sparte,
            } => WeiterverpflichtungState::AuftragEmpfangen(WeiterverpflichtungData {
                content_digest: content_digest.clone(),
                dokumentennummer: dokumentennummer.clone(),
                sparte: *sparte,
                melo_id: melo_id.clone(),
                nb: nb.clone(),
                msba: msba.clone(),
                verschobenes_zuordnungsende: verschobenes_zuordnungsende.clone(),
                message_ref: message_ref.clone(),
            }),
            WeiterverpflichtungEvent::AntwortGesendet { .. } => match state {
                WeiterverpflichtungState::AuftragEmpfangen(d) => {
                    WeiterverpflichtungState::Beantwortet(d)
                }
                other => other,
            },
            WeiterverpflichtungEvent::Rejected { reason } => WeiterverpflichtungState::Rejected {
                reason: reason.clone(),
            },
            WeiterverpflichtungEvent::DeadlineExpired { label, .. } => match state {
                WeiterverpflichtungState::AuftragEmpfangen(_) => {
                    WeiterverpflichtungState::FristAbgelaufen {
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
            WeiterverpflichtungCommand::ReceiveAuftrag {
                pid,
                nb,
                msba,
                melo_id,
                verschobenes_zuordnungsende,
                message_ref,
                content_digest,
                dokumentennummer,
                validation_passed,
                validation_errors,
                sparte,
            } => {
                if let WeiterverpflichtungState::AuftragEmpfangen(previous)
                | WeiterverpflichtungState::Beantwortet(previous) = state
                {
                    if validation_passed
                        && pid.as_u32() == AUFTRAG_PID
                        && !content_digest.is_empty()
                        && content_digest == previous.content_digest
                    {
                        return Ok(
                            vec![WeiterverpflichtungEvent::Redelivered { message_ref }].into()
                        );
                    }
                    return Err(WorkflowError::rejected(
                        "the addressed 17002 already has different business contents",
                    ));
                }
                if !matches!(state, WeiterverpflichtungState::New) {
                    return Err(WorkflowError::invalid_state("New", state.label()));
                }
                if pid.as_u32() != AUFTRAG_PID {
                    return Err(WorkflowError::rejected(format!(
                        "PID {} is not the Weiterverpflichtung ({AUFTRAG_PID})",
                        pid.as_u32()
                    )));
                }
                if !validation_passed {
                    return Ok(vec![WeiterverpflichtungEvent::Rejected {
                        reason: validation_errors.join("; "),
                    }]
                    .into());
                }
                Ok(vec![WeiterverpflichtungEvent::AuftragEmpfangen {
                    melo_id,
                    nb,
                    msba,
                    verschobenes_zuordnungsende,
                    message_ref,
                    content_digest,
                    dokumentennummer,
                    sparte,
                }]
                .into())
            }

            WeiterverpflichtungCommand::DispatchAntwort {
                antwort_code,
                abweichender_termin,
            } => {
                let WeiterverpflichtungState::AuftragEmpfangen(data) = state else {
                    return Err(WorkflowError::invalid_state(
                        "AuftragEmpfangen",
                        state.label(),
                    ));
                };
                let tree = weiterverpflichtung_ebd(data.sparte);
                let code = mako_pruefung::codes::lookup(tree, &antwort_code).ok_or_else(|| {
                    WorkflowError::rejected(format!(
                        "Antwortcode {antwort_code:?} is not published in {tree}"
                    ))
                })?;
                // `Z14` and `Z22` both state the corrected Abmeldetermin, and
                // `Z14`'s Bedingung names the element it goes in.
                if abweichender_termin.is_none() && matches!(code.code, "Z14" | "Z22") {
                    return Err(WorkflowError::rejected(format!(
                        "{tree} {} ({}) requires the corrected Abmeldetermin in DTM DE 2380",
                        code.code, code.bedeutung
                    )));
                }
                if code.code == "Z13" && abweichender_termin.is_some() {
                    return Err(WorkflowError::rejected(
                        "Z13 confirms the requested date; a corrected date requires Z14",
                    ));
                }
                let bestaetigt = code.ist_zustimmung().ok_or_else(|| {
                    WorkflowError::rejected(format!("{} sits off the agreement axis", code.code))
                })?;
                let antwort_pid = if bestaetigt {
                    ANTWORT_PIDS.0
                } else {
                    ANTWORT_PIDS.1
                };
                // `SG1 RFF+ON` names the ORDERS by its `BGM` DE 1004, Muss on
                // both answers.
                if data.dokumentennummer.is_empty() {
                    return Err(WorkflowError::rejected(
                        "the answer names the ORDERS 17002 by its BGM Dokumentennummer \
                         (SG1 RFF+ON), and none was recorded with it",
                    ));
                }

                // ORDRSP AHB 1.1b Kap. 4.11 (S. 49–50): `BGM+Z11`, `DTM+Z02`
                // the day the MSBA is obliged to continue to (`[503]`) — the
                // corrected one where the code names one (`[504]`), else the
                // one asked for — `SG1 RFF+ON`, and `SG2 AJT` with the
                // `S_0061`/`S_0062` resp. `G_0072`/`G_0073` Codeliste.
                let payload = mako_engine::payload::OrdrspPayload {
                    pid: Some(antwort_pid),
                    sender: Some(data.msba.as_str().to_owned()),
                    receiver: Some(data.nb.as_str().to_owned()),
                    document_code: Some("Z11".to_owned()),
                    order_reference: Some(data.dokumentennummer.clone()),
                    abmeldetermin: Some(
                        abweichender_termin
                            .clone()
                            .unwrap_or_else(|| data.verschobenes_zuordnungsende.clone()),
                    ),
                    sparte: Some(data.sparte),
                    antwort_code: Some(code.code.to_owned()),
                    antwort_codeliste: Some(
                        code.wire_codeliste()
                            .ok_or_else(|| {
                                WorkflowError::rejected(format!(
                                    "{tree} {} names no Codeliste",
                                    code.code
                                ))
                            })?
                            .to_owned(),
                    ),
                    ..Default::default()
                };

                Ok(WorkflowOutput::with_outbox(
                    vec![WeiterverpflichtungEvent::AntwortGesendet {
                        nb: data.nb.clone(),
                        msba: data.msba.clone(),
                        dokumentennummer: data.dokumentennummer.clone(),
                        pruefidentifikator: Pruefidentifikator::new(antwort_pid)
                            .map_err(WorkflowError::rejected)?,
                        antwort_code: code.code.to_owned(),
                        antwort_ebd: tree.to_owned(),
                        abweichender_termin,
                    }],
                    vec![PendingOutbox::typed(data.nb.as_str(), &payload).caused_by(0)],
                ))
            }

            WeiterverpflichtungCommand::TimeoutExpired { deadline_id, label } => {
                if !window_open(&label, lapsed) {
                    return Ok(WorkflowOutput::events(vec![]));
                }
                Ok(vec![WeiterverpflichtungEvent::DeadlineExpired { deadline_id, label }].into())
            }
        }
    }
}

// ── Read-model projection ─────────────────────────────────────────────────────

/// One Weiterverpflichtung stream, as the read model sees it.
#[derive(Debug, Default)]
pub struct WeiterverpflichtungRecord {
    /// Current lifecycle label.
    pub status: &'static str,
    /// The Messlokation, once known.
    pub melo_id: Option<String>,
    /// The Antwortcode that closed the process, once sent.
    pub antwort_code: Option<String>,
}

/// Read model over [`WeiterverpflichtungEvent`].
#[derive(Debug, Default)]
pub struct WeiterverpflichtungProjection {
    /// One record per process stream.
    pub records: HashMap<String, WeiterverpflichtungRecord>,
}

impl Projection for WeiterverpflichtungProjection {
    fn name(&self) -> &'static str {
        "WeiterverpflichtungProjection"
    }

    fn handle_event(&mut self, envelope: &EventEnvelope) {
        let Ok(event) = envelope.decode::<WeiterverpflichtungEvent>() else {
            return;
        };
        let record = self
            .records
            .entry(envelope.stream_id.as_str().to_owned())
            .or_default();
        match event {
            WeiterverpflichtungEvent::Redelivered { .. } => {}
            WeiterverpflichtungEvent::AuftragEmpfangen { melo_id, .. } => {
                record.status = "AuftragEmpfangen";
                record.melo_id = Some(melo_id.as_str().to_owned());
            }
            WeiterverpflichtungEvent::AntwortGesendet { antwort_code, .. } => {
                record.status = "Beantwortet";
                record.antwort_code = Some(antwort_code);
            }
            WeiterverpflichtungEvent::Rejected { .. } => {
                record.status = "Rejected";
            }
            WeiterverpflichtungEvent::DeadlineExpired { .. } => {
                record.status = "FristAbgelaufen";
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn auftrag_in(sparte: Sparte) -> WeiterverpflichtungCommand {
        WeiterverpflichtungCommand::ReceiveAuftrag {
            pid: Pruefidentifikator::new(AUFTRAG_PID).expect("17002 is a valid PID"),
            nb: MarktpartnerCode::new("9900357000004"),
            msba: MarktpartnerCode::new("4012345000023"),
            melo_id: MeLo::new("DE0000000001234567890000000000001"),
            verschobenes_zuordnungsende: "20260501".to_owned(),
            message_ref: MessageRef::new("ORD-17002-1"),
            content_digest: "order-content".into(),
            dokumentennummer: "ORD-17002-1".to_owned(),
            validation_passed: true,
            validation_errors: vec![],
            sparte,
        }
    }

    fn empfangen_in(sparte: Sparte) -> WeiterverpflichtungState {
        let s = WeiterverpflichtungState::default();
        let ev = WimWeiterverpflichtungWorkflow::handle(&s, auftrag_in(sparte)).expect("valid");
        ev.iter().fold(s, WimWeiterverpflichtungWorkflow::apply)
    }

    fn empfangen() -> WeiterverpflichtungState {
        empfangen_in(Sparte::Strom)
    }

    /// One Prüfidentifikator, two Sparten, two Codelisten. ORDERS 17002 and its
    /// ORDRSP answers are Sparte-neutral AHBs, so nothing in the message says
    /// whether `Z13` comes from `S_0061` or `G_0072` — only the recipient
    /// MP-ID does. Naming the wrong list is a rejected ORDRSP.
    #[test]
    fn the_sparte_picks_the_codeliste_on_a_shared_pid() {
        for (sparte, ebd, codeliste) in [
            (Sparte::Strom, "E_0203", "S_0061"),
            (Sparte::Gas, "E_2004", "G_0072"),
        ] {
            let out = WimWeiterverpflichtungWorkflow::handle(
                &empfangen_in(sparte),
                WeiterverpflichtungCommand::DispatchAntwort {
                    antwort_code: "Z13".to_owned(),
                    abweichender_termin: None,
                },
            )
            .expect("Z13");
            assert_eq!(out.outbox[0].payload["pid"], 19_003, "{sparte}");
            assert_eq!(
                out.events[0].antwort().and_then(|a| a.codeliste).as_deref(),
                Some(ebd)
            );
            assert_eq!(out.outbox[0].payload["antwort_codeliste"], codeliste);
        }
    }

    /// The answer event names the Sparte's tree, so the Verlauf reads the
    /// code's wording: `Z22` is defined in `E_0203` for Strom and in `E_2004`
    /// for Gas, and the event of each Sparte resolves to its own.
    #[test]
    fn the_answer_event_names_the_tree_of_its_sparte() {
        for (sparte, ebd) in [(Sparte::Strom, "E_0203"), (Sparte::Gas, "E_2004")] {
            let out = WimWeiterverpflichtungWorkflow::handle(
                &empfangen_in(sparte),
                WeiterverpflichtungCommand::DispatchAntwort {
                    antwort_code: "Z22".to_owned(),
                    abweichender_termin: Some("20260601".to_owned()),
                },
            )
            .expect("Z22");
            let antwort = out.events[0].antwort().expect("the ORDRSP states its code");
            assert_eq!(antwort.code, "Z22", "{sparte}");
            assert_eq!(antwort.codeliste.as_deref(), Some(ebd), "{sparte}");
            let wording = mako_pruefung::codes::lies(ebd, &antwort.code)
                .unwrap_or_else(|| panic!("{ebd} Z22 has its wording"));
            assert_eq!(wording.ebd, Some(ebd), "{sparte}");
        }
    }

    #[test]
    fn a_plain_agreement_answers_on_19003() {
        let out = WimWeiterverpflichtungWorkflow::handle(
            &empfangen(),
            WeiterverpflichtungCommand::DispatchAntwort {
                antwort_code: "Z13".to_owned(),
                abweichender_termin: None,
            },
        )
        .expect("Z13");
        assert_eq!(&*out.outbox[0].message_type, "ORDRSP");
        assert_eq!(out.outbox[0].payload["pid"], 19_003);
        // ORDRSP AHB 1.1b Kap. 4.11: `BGM+Z11`, and the entry reads back as
        // the ORDRSP's typed payload.
        assert_eq!(out.outbox[0].payload["document_code"], "Z11");
        use mako_engine::payload::OutboundPayload as _;
        let typed = mako_engine::payload::OrdrspPayload::from_payload(&out.outbox[0].payload)
            .expect("an ORDRSP payload");
        assert_eq!(typed.antwort_code.as_deref(), Some("Z13"));
        // DE 1082 names the **Codeliste**, not the Entscheidungsbaum.
        assert_eq!(out.outbox[0].payload["antwort_codeliste"], "S_0061");
    }

    /// `Z22` is the refusal and rides 19004 — the cluster picks the PID, not a
    /// boolean the caller passes alongside the code.
    #[test]
    fn a_refusal_answers_on_19004_and_names_the_capped_date() {
        let out = WimWeiterverpflichtungWorkflow::handle(
            &empfangen(),
            WeiterverpflichtungCommand::DispatchAntwort {
                antwort_code: "Z22".to_owned(),
                abweichender_termin: Some("20260401".to_owned()),
            },
        )
        .expect("Z22");
        assert_eq!(out.outbox[0].payload["pid"], 19_004);
        assert!(matches!(
            &out.events[0],
            WeiterverpflichtungEvent::AntwortGesendet {
                abweichender_termin: Some(t),
                ..
            } if t == "20260401"
        ));
    }

    /// `Z14` means „to a corrected Abmeldetermin", and its Bedingung names the
    /// element the date goes in. Without it the answer asserts a change it does
    /// not state.
    #[test]
    fn a_terminaenderung_without_its_date_is_refused() {
        let err = WimWeiterverpflichtungWorkflow::handle(
            &empfangen(),
            WeiterverpflichtungCommand::DispatchAntwort {
                antwort_code: "Z14".to_owned(),
                abweichender_termin: None,
            },
        )
        .expect_err("Z14 without a date");
        assert!(err.to_string().contains("DE 2380"), "{err}");
    }

    /// A code from another tree never reaches the wire. `Z34` is `E_0200`.
    #[test]
    fn a_foreign_code_is_refused() {
        let err = WimWeiterverpflichtungWorkflow::handle(
            &empfangen(),
            WeiterverpflichtungCommand::DispatchAntwort {
                antwort_code: "Z34".to_owned(),
                abweichender_termin: None,
            },
        )
        .expect_err("Z34 is E_0200");
        assert!(err.to_string().contains("E_0203"), "{err}");
    }

    /// An equipment purchase (17001) belongs to Geräteübernahme.
    #[test]
    fn the_geraeteubernahme_bestellung_is_not_a_weiterverpflichtung() {
        let mut cmd = auftrag_in(Sparte::Strom);
        if let WeiterverpflichtungCommand::ReceiveAuftrag { ref mut pid, .. } = cmd {
            *pid = Pruefidentifikator::new(17_001).expect("valid");
        }
        assert!(
            WimWeiterverpflichtungWorkflow::handle(&WeiterverpflichtungState::default(), cmd)
                .is_err()
        );
    }

    /// The answer window is one Werktag, from the same table `makod` registers
    /// the deadline from and `processd` raises the breach against.
    #[test]
    fn the_answer_window_is_one_werktag() {
        use mako_fristen::antwort::{FristShape, antwort_obligation};
        let o = antwort_obligation(AUFTRAG_PID).expect("published");
        assert_eq!(o.frist, FristShape::EndOfWerktag(1));
        assert_eq!(o.antwort_pids, ANTWORT_PIDS);
        assert_eq!(o.ebd, Some(mako_pruefung::codes::EBD_WEITERVERPFLICHTUNG));
    }
}

#[cfg(test)]
mod verlauf_tests {
    use super::*;
    use mako_engine::types::Pruefidentifikator;

    fn pid(p: u32) -> Pruefidentifikator {
        Pruefidentifikator::new(p).expect("valid PID")
    }

    fn stated(richtung: Richtung, pid: Option<u32>, message_ref: Option<&str>) -> Verlauf {
        Verlauf {
            richtung,
            pid,
            message_ref: message_ref.map(str::to_owned),
        }
    }

    #[test]
    fn the_ordrsp_states_its_code_and_a_refused_order_states_none() {
        assert_eq!(
            WeiterverpflichtungEvent::AntwortGesendet {
                nb: MarktpartnerCode::new("9900357000004"),
                msba: MarktpartnerCode::new("4012345000023"),
                dokumentennummer: "ORD-17002-1".into(),
                pruefidentifikator: pid(19_003),
                antwort_code: "Z13".into(),
                antwort_ebd: "E_0203".into(),
                abweichender_termin: None,
            }
            .antwort(),
            Some(Antwortcode::new("Z13", Some("E_0203")))
        );
        assert_eq!(
            WeiterverpflichtungEvent::Rejected { reason: "x".into() }.antwort(),
            None
        );
    }

    #[test]
    fn verlauf_states_the_messages_and_only_the_messages() {
        let antwort = WeiterverpflichtungEvent::AntwortGesendet {
            nb: MarktpartnerCode::new("9900357000004"),
            msba: MarktpartnerCode::new("4012345000023"),
            dokumentennummer: "ORD-17002-1".into(),
            pruefidentifikator: pid(19_003),
            antwort_code: "Z13".into(),
            antwort_ebd: "E_0203".into(),
            abweichender_termin: None,
        };
        assert_eq!(
            antwort.verlauf(),
            Some(stated(Richtung::Ausgang, Some(19_003), None))
        );
        assert_eq!(
            WeiterverpflichtungEvent::Rejected { reason: "x".into() }.verlauf(),
            None
        );
    }
}
