//! GPKE Kündigung — the incoming supplier terminates the incumbent's contract.
//!
//! GPKE Teil 2 Kap. 1.2: the **LFN sends the Kündigung directly to the LFA**, with
//! no Netzbetreiber in between. Both parties are suppliers, which is what makes
//! this process its own workflow rather than a variant of the supplier change:
//! `gpke-supplier-change` is correlated by Marktlokation and hosts the NB-side
//! Anmeldung, so on one MaLo an integrated deployment would have the grid
//! operator's Anmeldung and this Kündigung contending for the same key.
//!
//! # Prüfidentifikatoren (UTILMD AHB Strom 2.1/2.2)
//!
//! | PID   | Process name (AHB)                     | Direction  |
//! |-------|----------------------------------------|------------|
//! | 55016 | Kündigung                              | LFN → LFA  |
//! | 55017 | Bestätigung Kündigung                  | LFA → LFN  |
//! | 55018 | Ablehnung Kündigung                    | LFA → LFN  |
//!
//! The answer is decided by `mako_pruefung::lf::pruefe_kuendigung` (EBD
//! `E_0614`) and carries its Antwortcode in `SG4 STS+E01`.
//!
//! # Regulatory basis
//!
//! - **BK6-24-174 GPKE Teil 2 Kap. 1.2** — UC/SD Kündigung; the LFA answers by the
//!   **Ablauf des 1. Werktags nach dem ÜT**
//! - **EBD 4.3 Kap. 6.2.1** — `E_0614` „Kündigung Vertrag prüfen"
//! - **APERAK AHB 1.1 Kap. 2.4.1** — the separate 45-minute technical window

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

/// Workflow name used for PID routing and `WorkflowId` construction.
///
/// Distinct from `gpke-supplier-change` on purpose: both are keyed by MaLo, and
/// an integrated NB+LF deployment runs them on the same Marktlokation.
pub const WORKFLOW_NAME: &str = "gpke-kuendigung";

/// Inbound PIDs handled by [`GpkeKuendigungWorkflow`].
///
/// | PID   | Process (AHB name)                            | AHB profile  |
/// |-------|-----------------------------------------------|--------------|
/// | 55016 | Kündigung (LFN→LFA) | S2.1–S2.2 ✅ |
pub const KUENDIGUNG_PIDS: &[u32] = &[55016];

/// Deadline label for the **business** answer window — Ablauf des 1. WT nach dem
/// ÜT (GPKE Teil 2 SD Kündigung Prozessschritt 2), resolved by
/// `mako_fristen::antwort`.
///
/// Not the APERAK clock: that is 45 Minuten for a UTILMD (APERAK AHB 1.1
/// Kap. 2.4.1) and rides `mako_fristen::APERAK_STROM_WINDOW_LABEL`.
pub const KUENDIGUNG_ANTWORT_WINDOW_LABEL: &str = "gpke-kuendigung-antwortfrist";

// ── Domain events ─────────────────────────────────────────────────────────────

/// Events emitted by the GPKE Kündigung workflow.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "type", content = "data")]
pub enum KuendigungEvent {
    /// PID 55016 Kündigung Lieferbeginn received (LFN → LFA).
    KuendigungErhalten {
        /// Marktlokation EIC code.
        location_id: MaLo,
        /// MP-ID of the sending LFN.
        sender: MarktpartnerCode,
        /// MP-ID of the receiving LFA.
        receiver: MarktpartnerCode,
        /// EDIFACT document date (`YYYYMMDD`).
        document_date: String,
        /// Requested Kündigungstermin (`YYYYMMDD`) — `SG4 DTM+93` „Ende zum", or
        /// `DTM+471` for a Kündigung „zum nächstmöglichen Termin".
        process_date: String,
        /// EDIFACT message reference.
        message_ref: MessageRef,
        /// BDEW Prüfidentifikator (55016).
        pruefidentifikator: Pruefidentifikator,
        /// `SG4 IDE+24` DE 7402 — carried into the answer's `SG4 RFF+TN`.
        vorgangsnummer: Option<String>,
        /// The Kündigung named its date in `DTM+471` „Ende zum
        /// (nächstmöglichem Termin)" rather than `DTM+93`.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        naechstmoeglich: bool,
        /// `SG4 STS+7` Transaktionsgrund of the 55016, which both answers
        /// restate.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        transaktionsgrund: Option<String>,
        /// `SG4 STS+7` Transaktionsgrundergänzung of the 55016, which the
        /// 55017 restates.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        transaktionsgrund_ergaenzung: Option<String>,
    },
    /// EDIFACT message passed profile validation.
    ValidationPassed {
        /// Reference of the validated message.
        message_ref: MessageRef,
    },
    /// Outbound response (55017 or 55018) dispatched to the LFN.
    AntwortGesendet {
        /// Response PID actually dispatched.
        response_pid: Pruefidentifikator,
        /// `true` = Bestätigung, `false` = Ablehnung — read from the
        /// Antwortcode's published Cluster, never supplied separately.
        accepted: bool,
        /// The answer as sent, kept for the audit trail.
        antwort: crate::lf_antwort::LfAntwort,
    },
    /// Zuordnung ended per the NB Anfrage.
    Beendet,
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

impl EventPayload for KuendigungEvent {
    fn event_type(&self) -> &'static str {
        match self {
            Self::KuendigungErhalten { .. } => "KuendigungKuendigungErhalten",
            Self::ValidationPassed { .. } => "KuendigungValidationPassed",
            Self::AntwortGesendet { .. } => "KuendigungAntwortGesendet",
            Self::Beendet => "KuendigungBeendet",
            Self::Rejected { .. } => "KuendigungRejected",
            Self::DeadlineExpired { .. } => "KuendigungDeadlineExpired",
        }
    }

    fn verlauf(&self) -> Option<Verlauf> {
        match self {
            Self::KuendigungErhalten {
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
            Self::Beendet | Self::DeadlineExpired { .. } => None,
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

/// `SG4 STS+7` Transaktionsgrundergänzung `ZW4` „Verbrauchende Marktlokation".
const VERBRAUCHENDE_MALO: &str = "ZW4";

// ── Domain state ──────────────────────────────────────────────────────────────

/// Business data captured at `KuendigungErhalten` time.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct KuendigungData {
    /// EIC/MaLo code.
    pub location_id: MaLo,
    /// MP-ID of the LFN that sent the Kündigung.
    pub sender: MarktpartnerCode,
    /// MP-ID of the LFA whose contract is terminated.
    pub receiver: MarktpartnerCode,
    /// EDIFACT document date (`YYYYMMDD`).
    pub document_date: String,
    /// Requested Kündigungstermin (`YYYYMMDD`) — `SG4 DTM+93` „Ende zum", or
    /// `DTM+471` for a Kündigung „zum nächstmöglichen Termin".
    pub process_date: String,
    /// BDEW Prüfidentifikator (55016).
    pub pruefidentifikator: Pruefidentifikator,
    /// `SG4 IDE+24` DE 7402 of the **request**.
    ///
    /// Retained because the answer must carry it back in `SG4 RFF+TN`
    /// („Referenz Vorgangsnummer (aus Anfragenachricht)", Muss on every
    /// Antwortnachricht). It is never reused as the answer's own `IDE+24`.
    pub vorgangsnummer: Option<String>,
    /// The Kündigung named its date in `DTM+471` „Ende zum (nächstmöglichem
    /// Termin)", so the 55017 restates it there and not in `DTM+93`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub naechstmoeglich: bool,
    /// `SG4 STS+7` Transaktionsgrund of the 55016 (`E03` Wechsel), Muss on
    /// both answers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transaktionsgrund: Option<String>,
    /// `SG4 STS+7` Transaktionsgrundergänzung of the 55016 (`ZW3`/`ZW4`/
    /// `ZW5`), which the 55017 restates and the 55018 does not list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transaktionsgrund_ergaenzung: Option<String>,
}

/// State of a GPKE Kündigung process.
///
/// ```text
/// New → Eingegangen → ValidationPassed → AntwortGesendet → Beendet
///                                       ↘ Rejected
///     ↘ Rejected (failed validation)
/// ```
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "status", content = "data")]
#[derive(Default)]
pub enum KuendigungState {
    /// No events yet.
    #[default]
    New,
    /// Kündigung received.
    Eingegangen(KuendigungData),
    /// Validation passed; response not yet sent.
    ValidationPassed(KuendigungData),
    /// Response dispatched; awaiting the Kündigungstermin.
    AntwortGesendet {
        /// Data from the Anfrage.
        data: KuendigungData,
        /// Response PID sent (55017 or 55018).
        response_pid: Pruefidentifikator,
    },
    /// Zuordnung ended.
    Beendet(KuendigungData),
    /// Process rejected.
    Rejected {
        /// Human-readable reason.
        reason: String,
    },
    /// A window lapsed while the process still waited in `offen`, and no
    /// Festlegung gives that lapse an outcome.
    ///
    /// GPKE Teil 1 Kap. 1.2.2 gives the LFA its answer window on a Kündigung and no consequence of missing it. The lapse is a Frist breach for the operator to act on,
    /// not a rejection: every command `offen` accepts is still accepted — a
    /// late answer is still an answer — and the next event moves the process
    /// on from `offen`.
    FristAbgelaufen {
        /// Label of the lapsed window.
        label: String,
        /// The state the process was waiting in.
        offen: Box<KuendigungState>,
    },
}

/// Whether a received Kündigung still holds its Marktlokation against a new one.
///
/// Live while the answer is owed or the accepted Vorgang awaits its
/// Beendigung; settled once refused or ended. A settled process must not
/// take the next Kündigung for the same Marktlokation — its receive command
/// refuses anything but `New`.
impl mako_engine::workflow::OccupiesBusinessKey for KuendigungState {
    fn occupies_business_key(&self) -> bool {
        match self {
            // A lapsed window leaves the Vorgang open.
            Self::FristAbgelaufen { offen, .. } => offen.occupies_business_key(),
            Self::Eingegangen(_) | Self::ValidationPassed(_) | Self::AntwortGesendet { .. } => true,
            Self::New | Self::Beendet(_) | Self::Rejected { .. } => false,
        }
    }
}

impl KuendigungState {
    /// Stable string label for the current variant.
    #[must_use]
    pub fn label(&self) -> &'static str {
        match self {
            Self::New => "New",
            Self::Eingegangen(_) => "Eingegangen",
            Self::ValidationPassed(_) => "ValidationPassed",
            Self::AntwortGesendet { .. } => "AntwortGesendet",
            Self::Beendet(_) => "Beendet",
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

    /// Return `Some(&KuendigungData)` if the process has been initiated.
    #[must_use]
    pub fn data(&self) -> Option<&KuendigungData> {
        match self {
            Self::FristAbgelaufen { offen, .. } => offen.data(),
            Self::Eingegangen(d) | Self::ValidationPassed(d) | Self::Beendet(d) => Some(d),
            Self::AntwortGesendet { data, .. } => Some(data),
            Self::New | Self::Rejected { .. } => None,
        }
    }
}

// ── Domain commands ───────────────────────────────────────────────────────────

/// Commands for the GPKE Kündigung workflow.
#[derive(Clone)]
#[cfg_attr(feature = "testing", derive(serde::Serialize, serde::Deserialize))]
pub enum KuendigungCommand {
    /// Inbound UTILMD PID 55016 Kündigung received from the AS4 layer.
    ReceiveKuendigung {
        /// BDEW Prüfidentifikator (55016).
        pid: Pruefidentifikator,
        /// MP-ID of the sending LFN.
        sender: MarktpartnerCode,
        /// MP-ID of the receiving LFA.
        receiver: MarktpartnerCode,
        /// Marktlokation EIC code.
        location_id: MaLo,
        /// EDIFACT document date (`YYYYMMDD`).
        document_date: String,
        /// Requested Kündigungstermin (`YYYYMMDD`) — `SG4 DTM+93` „Ende zum", or
        /// `DTM+471` for a Kündigung „zum nächstmöglichen Termin".
        process_date: String,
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
    /// Send the outbound UTILMD response (55017 = Bestätigung, 55018 = Ablehnung).
    ///
    /// The LFA answers by the **Ablauf des 1. Werktags nach dem ÜT** — GPKE
    /// Teil 2 Kap. 1.2.2 SD Kündigung Prozessschritt 2, resolved by
    /// `mako_fristen::antwort` (trigger PID 55016).
    SendAntwort {
        /// The resolved answer: Antwortcode, its EBD, and the Cluster that
        /// selects the response PID.
        antwort: crate::lf_antwort::LfAntwort,
    },
    /// Record that the Zuordnung has ended.
    BeendenBestaetigen,
    /// A registered deadline fired; close the process.
    TimeoutExpired {
        /// Unique deadline ID.
        deadline_id: DeadlineId,
        /// Deadline label.
        label: Box<str>,
    },
}

impl CommandPayload for KuendigungCommand {}

// ── Workflow ──────────────────────────────────────────────────────────────────

/// GPKE Kündigung workflow (55016 inbound, 55017/55018
/// outbound).
pub struct GpkeKuendigungWorkflow;

/// The one guard a fired deadline passes: is the window `label` names still
/// open in `state`?
///
/// The answer window is open while the LFA still owes its answer
/// (`Eingegangen`, `ValidationPassed`).
fn window_open(label: &str, state: &KuendigungState) -> bool {
    label == KUENDIGUNG_ANTWORT_WINDOW_LABEL
        && matches!(
            state,
            KuendigungState::Eingegangen(_) | KuendigungState::ValidationPassed(_)
        )
}

impl Workflow for GpkeKuendigungWorkflow {
    type State = KuendigungState;
    type Event = KuendigungEvent;
    type Command = KuendigungCommand;

    const DEADLINE_LABELS: &'static [&'static str] = &[KUENDIGUNG_ANTWORT_WINDOW_LABEL];

    fn on_deadline(deadline: &Deadline, state: &Self::State) -> Option<Self::Command> {
        window_open(deadline.label(), state).then(|| KuendigungCommand::TimeoutExpired {
            deadline_id: deadline.deadline_id(),
            label: deadline.label().into(),
        })
    }

    fn apply(state: Self::State, event: &Self::Event) -> Self::State {
        // A lapsed window leaves the process waiting where it was; the next
        // event moves it on from there.
        let state = match state {
            KuendigungState::FristAbgelaufen { offen, .. } => *offen,
            other => other,
        };
        match event {
            KuendigungEvent::KuendigungErhalten {
                location_id,
                sender,
                receiver,
                document_date,
                process_date,
                pruefidentifikator,
                vorgangsnummer,
                naechstmoeglich,
                transaktionsgrund,
                transaktionsgrund_ergaenzung,
                ..
            } => KuendigungState::Eingegangen(KuendigungData {
                location_id: location_id.clone(),
                sender: sender.clone(),
                receiver: receiver.clone(),
                document_date: document_date.clone(),
                process_date: process_date.clone(),
                pruefidentifikator: *pruefidentifikator,
                vorgangsnummer: vorgangsnummer.clone(),
                naechstmoeglich: *naechstmoeglich,
                transaktionsgrund: transaktionsgrund.clone(),
                transaktionsgrund_ergaenzung: transaktionsgrund_ergaenzung.clone(),
            }),
            KuendigungEvent::ValidationPassed { .. } => match state {
                KuendigungState::Eingegangen(data) => KuendigungState::ValidationPassed(data),
                other => other,
            },
            KuendigungEvent::AntwortGesendet {
                accepted,
                response_pid,
                ..
            } => {
                if *accepted {
                    match state {
                        KuendigungState::ValidationPassed(data) => {
                            KuendigungState::AntwortGesendet {
                                response_pid: *response_pid,
                                data,
                            }
                        }
                        other => other,
                    }
                } else {
                    KuendigungState::Rejected {
                        reason: "Anfrage abgelehnt".to_owned(),
                    }
                }
            }
            KuendigungEvent::Beendet => match state {
                KuendigungState::AntwortGesendet { data, .. } => KuendigungState::Beendet(data),
                other => other,
            },
            KuendigungEvent::Rejected { reason } => KuendigungState::Rejected {
                reason: reason.clone(),
            },
            KuendigungEvent::DeadlineExpired { label, .. } => match state {
                KuendigungState::Eingegangen(_) | KuendigungState::ValidationPassed(_) => {
                    KuendigungState::FristAbgelaufen {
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
            KuendigungCommand::ReceiveKuendigung {
                pid,
                sender,
                receiver,
                location_id,
                document_date,
                process_date,
                message_ref,
                vorgang,
                validation_passed,
                validation_errors,
            } => {
                if !matches!(state, KuendigungState::New) {
                    return Err(WorkflowError::invalid_state("New", state.label()));
                }
                if !KUENDIGUNG_PIDS.contains(&pid.as_u32()) {
                    return Err(WorkflowError::rejected(format!(
                        "expected Anfrage zur Beendigung der Zuordnung PID (55016), got {pid}",
                    )));
                }
                let sender_mp_id = sender.clone();
                let receiver_gln = receiver.clone();
                let notify_malo = location_id.clone();
                let notify_termin = process_date.clone();

                let mut events = vec![KuendigungEvent::KuendigungErhalten {
                    location_id,
                    sender,
                    receiver,
                    document_date,
                    process_date,
                    message_ref: message_ref.clone(),
                    pruefidentifikator: pid,
                    vorgangsnummer: vorgang.vorgangsnummer.clone(),
                    naechstmoeglich: vorgang.naechstmoeglicher_termin.is_some(),
                    transaktionsgrund: vorgang.transaktionsgrund.clone(),
                    transaktionsgrund_ergaenzung: vorgang.transaktionsgrund_ergaenzung.clone(),
                }];
                if validation_passed {
                    events.push(KuendigungEvent::ValidationPassed {
                        message_ref: message_ref.clone(),
                    });
                    // APERAK BGM+312 (Anerkennungsmeldung) — APERAK AHB 1.1 Kap. 2.4.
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
                    events.push(KuendigungEvent::Rejected {
                        reason: reason.clone(),
                    });
                    // APERAK BGM+313 — APERAK AHB 1.1 Kap. 2.1.1.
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

            KuendigungCommand::SendAntwort { antwort } => {
                let data = match state {
                    KuendigungState::ValidationPassed(d) => d,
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
                // `SG8` „Daten der Marktlokation" with the Vorjahresverbrauch is
                // Muss on a 55017 under `ZW4` and listed nowhere else
                // (Bedingung `[480]`, UTILMD AHB Strom 2.2 Kap. 8.1, S. 63).
                // The renderer states `ZW4` where the 55016 named none, so the
                // rule reads a missing Ergänzung the same way.
                let verbrauchend = accepted
                    && data
                        .transaktionsgrund_ergaenzung
                        .as_deref()
                        .is_none_or(|e| e == VERBRAUCHENDE_MALO);
                match (verbrauchend, antwort.vorjahresverbrauch_kwh.is_some()) {
                    (true, false) => {
                        return Err(WorkflowError::validation(
                            "the Bestätigung Kündigung 55017 of a verbrauchende Marktlokation \
                             (ZW4) states the Vorjahresverbrauch in SG9 QTY+Z09 (UTILMD AHB \
                             Strom 2.2 Kap. 8.1, Bedingung [480])"
                                .to_owned(),
                        ));
                    }
                    (false, true) => {
                        return Err(WorkflowError::validation(
                            "the Vorjahresverbrauch rides only the Bestätigung Kündigung 55017 \
                             of a verbrauchende Marktlokation (ZW4; UTILMD AHB Strom 2.2 \
                             Kap. 8.1, Bedingung [480])"
                                .to_owned(),
                        ));
                    }
                    _ => {}
                }
                match (accepted, &antwort.kuendigungsangaben) {
                    (true, None) => {}
                    (true, Some(_)) => {
                        return Err(WorkflowError::validation(
                            "the Bestätigung Kündigung 55017 carries no contract facts of an \
                             Ablehnung (UTILMD AHB Strom 2.2 Kap. 8.1)"
                                .to_owned(),
                        ));
                    }
                    (false, angaben) => angaben
                        .as_deref()
                        .cloned()
                        .unwrap_or_default()
                        .pruefe(data.pruefidentifikator.as_u32(), &antwort.antwort_code)
                        .map_err(WorkflowError::validation)?,
                }
                let (confirmation, refusal) =
                    mako_fristen::antwort::SUPPLIER_TERMINATION_ANSWER_PIDS;
                let response_code = if accepted { confirmation } else { refusal };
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
                // Neither answer column lists an `SG5` (UTILMD AHB Strom 2.2
                // Kap. 8.1, S. 62): `SG6 RFF+TN` ties the answer to the 55016.
                // Both restate its `SG4 STS+7` Transaktionsgrund, Muss; only
                // the 55017 lists the Ergänzung (S. 61).
                if let Some(p) = answer.payload.as_object_mut() {
                    p.remove("malo");
                }
                if let Some(grund) = &data.transaktionsgrund {
                    answer.payload["transaktionsgrund"] = serde_json::Value::String(grund.clone());
                }
                if accepted && let Some(ergaenzung) = &data.transaktionsgrund_ergaenzung {
                    answer.payload["transaktionsgrund_ergaenzung"] =
                        serde_json::Value::String(ergaenzung.clone());
                }
                // A 55017 restates the date in the qualifier the 55016 used:
                // `DTM+93` and `DTM+471` are each „zu verwenden, wenn es in
                // Anfrage vorhanden war" (`[704]`), and `DTM+471` is Muss when
                // `DTM+93` is absent (`[18]`) — UTILMD AHB Strom 2.2 Kap. 8.1,
                // S. 60. The 55018 lists neither; its dates are the
                // `Kuendigungsangaben`.
                if accepted && data.naechstmoeglich {
                    answer.payload["dtm_qualifier"] = serde_json::Value::String("471".to_owned());
                }
                let outbox = vec![answer.caused_by(0)];
                Ok(WorkflowOutput::with_outbox(
                    vec![KuendigungEvent::AntwortGesendet {
                        response_pid,
                        accepted,
                        antwort,
                    }],
                    outbox,
                ))
            }

            KuendigungCommand::BeendenBestaetigen => {
                if !matches!(state, KuendigungState::AntwortGesendet { .. }) {
                    return Err(WorkflowError::invalid_state(
                        "AntwortGesendet",
                        state.label(),
                    ));
                }
                Ok(vec![KuendigungEvent::Beendet].into())
            }

            KuendigungCommand::TimeoutExpired { deadline_id, label } => {
                if !window_open(&label, lapsed) {
                    return Ok(vec![].into());
                }
                Ok(vec![KuendigungEvent::DeadlineExpired { deadline_id, label }].into())
            }
        }
    }
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use mako_engine::workflow::Workflow;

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

    fn anfrage_cmd(ok: bool) -> KuendigungCommand {
        KuendigungCommand::ReceiveKuendigung {
            pid: pid(55016),
            sender: mcod("9900357000004"),
            receiver: mcod("4012345000023"),
            location_id: malo("51238696781"),
            document_date: "20251001".to_owned(),
            process_date: "20260101".to_owned(),
            message_ref: mref("BEEND-001"),
            vorgang: Box::new(crate::LfVorgangsdaten::default()),
            validation_passed: ok,
            validation_errors: if ok {
                vec![]
            } else {
                vec!["missing mandatory segment".to_owned()]
            },
        }
    }

    fn apply_all(init: KuendigungState, events: &[KuendigungEvent]) -> KuendigungState {
        events.iter().fold(init, GpkeKuendigungWorkflow::apply)
    }

    #[test]
    fn verlauf_states_the_inbound_55016_and_the_outbound_answer() {
        assert_eq!(
            KuendigungEvent::Rejected {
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
        let out = GpkeKuendigungWorkflow::handle(&KuendigungState::New, anfrage_cmd(true)).unwrap();
        assert_eq!(
            out.events[0].verlauf(),
            Some(Verlauf {
                richtung: Richtung::Eingang,
                pid: Some(55_016),
                message_ref: Some("BEEND-001".to_owned()),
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
        let state = apply_all(KuendigungState::New, &out.events);
        let out = GpkeKuendigungWorkflow::handle(
            &state,
            KuendigungCommand::SendAntwort {
                antwort: crate::lf_antwort::LfAntwort::zustimmung("A36", "E_0624")
                    .with_vorjahresverbrauch(3_250),
            },
        )
        .unwrap();
        let KuendigungEvent::AntwortGesendet { response_pid, .. } = &out.events[0] else {
            panic!("expected AntwortGesendet, got {:?}", out.events[0]);
        };
        assert_eq!(
            out.events[0].verlauf(),
            Some(Verlauf {
                richtung: Richtung::Ausgang,
                pid: Some(response_pid.as_u32()),
                message_ref: None,
            })
        );
        assert_eq!(KuendigungEvent::Beendet.verlauf(), None);
    }

    /// A 55017 restates the Kündigungstermin in the qualifier the 55016 used:
    /// `DTM+471` answers a Kündigung „zum nächstmöglichen Termin" (UTILMD AHB
    /// Strom 2.2 Kap. 8.1, S. 60, Bedingungen `[18]`, `[704]`), and the
    /// 55018 lists neither date.
    #[test]
    fn a_55017_restates_a_naechstmoeglich_kuendigung_in_dtm_471() {
        let answer = |naechstmoeglich: bool, antwort: crate::lf_antwort::LfAntwort| {
            let mut cmd = anfrage_cmd(true);
            if let KuendigungCommand::ReceiveKuendigung { vorgang, .. } = &mut cmd {
                vorgang.naechstmoeglicher_termin = naechstmoeglich.then(|| "20260101".to_owned());
            }
            let out = GpkeKuendigungWorkflow::handle(&KuendigungState::New, cmd).unwrap();
            let state = apply_all(KuendigungState::New, &out.events);
            GpkeKuendigungWorkflow::handle(&state, KuendigungCommand::SendAntwort { antwort })
                .unwrap()
                .outbox
                .remove(0)
                .payload
        };
        let zustimmung = crate::lf_antwort::LfAntwort::zustimmung("A17", "E_0614")
            .with_termin("20260331")
            .with_vorjahresverbrauch(3_250);
        let p = answer(true, zustimmung.clone());
        assert_eq!(p["pid"], 55017);
        assert_eq!(p["dtm_qualifier"], "471");
        assert_eq!(p["process_date"], "20260331");

        let p = answer(false, zustimmung);
        assert!(
            p.get("dtm_qualifier").is_none(),
            "a fixed-date Kündigung keeps DTM+93"
        );

        let p = answer(
            true,
            crate::lf_antwort::LfAntwort::ablehnung("A16", "E_0614"),
        );
        assert_eq!(p["pid"], 55018);
        assert!(p.get("dtm_qualifier").is_none());
    }

    /// The Vorjahresverbrauch is Muss on the 55017 of a verbrauchende
    /// Marktlokation and listed under no other Ergänzung (UTILMD AHB Strom 2.2
    /// Kap. 8.1, Bedingung `[480]`, S. 63).
    #[test]
    fn the_vorjahresverbrauch_rides_a_verbrauchende_bestaetigung_alone() {
        let answer = |ergaenzung: &str, antwort: crate::lf_antwort::LfAntwort| {
            let mut cmd = anfrage_cmd(true);
            if let KuendigungCommand::ReceiveKuendigung { vorgang, .. } = &mut cmd {
                vorgang.transaktionsgrund_ergaenzung = Some(ergaenzung.to_owned());
            }
            let out = GpkeKuendigungWorkflow::handle(&KuendigungState::New, cmd).unwrap();
            let state = apply_all(KuendigungState::New, &out.events);
            GpkeKuendigungWorkflow::handle(&state, KuendigungCommand::SendAntwort { antwort })
        };
        let zustimmung = crate::lf_antwort::LfAntwort::zustimmung("A09", "E_0614");
        assert!(
            answer("ZW4", zustimmung.clone()).is_err(),
            "ZW4 without the figure"
        );
        let out = answer("ZW4", zustimmung.clone().with_vorjahresverbrauch(3_250)).unwrap();
        let p = &out.outbox[0].payload;
        assert_eq!(p["transaktionsgrund_ergaenzung"], "ZW4");
        assert_eq!(p["stammdaten"]["bloecke"][0]["seq"], "Z01");
        assert_eq!(
            p["stammdaten"]["bloecke"][0]["segmente"][0]["elemente"][0],
            serde_json::json!(["Z09", "3250", "KWH"])
        );
        assert!(p.get("malo").is_none(), "the 55017 names no SG5");
        assert!(answer("ZW3", zustimmung.clone()).is_ok());
        assert!(
            answer("ZW3", zustimmung.with_vorjahresverbrauch(3_250)).is_err(),
            "ZW3 lists no SG8"
        );
    }

    #[test]
    fn happy_path_bestaetigung() {
        let out = GpkeKuendigungWorkflow::handle(&KuendigungState::New, anfrage_cmd(true)).unwrap();
        // KuendigungErhalten + ValidationPassed events; ProcessInitiated + APERAK 312
        // outbox. Both are load-bearing: the APERAK discharges the 45-minute
        // technical clock, the ProcessInitiated is what puts the Vorgang in
        // front of `processd` (or the ERP) at all.
        assert_eq!(out.events.len(), 2);
        assert_eq!(out.outbox.len(), 2);
        assert_eq!(out.outbox[0].message_type.as_ref(), "ProcessInitiated");
        // An APERAK Anerkennungsmeldung: the payload carries no error code,
        // and the renderer derives `BGM+312` from its absence.
        assert!(out.outbox[1].payload.get("error_code").is_none());
        assert!(
            out.outbox[1].payload["orig_message_ref"].is_string(),
            "SG2 RFF+ACE is Muss for an acknowledgement — an APERAK without the reference \
             cannot be rendered",
        );
        let state = apply_all(KuendigungState::New, &out.events);
        assert!(matches!(state, KuendigungState::ValidationPassed(_)));

        let out = GpkeKuendigungWorkflow::handle(
            &state,
            KuendigungCommand::SendAntwort {
                antwort: crate::lf_antwort::LfAntwort::zustimmung("A36", "E_0624")
                    .with_vorjahresverbrauch(3_250),
            },
        )
        .unwrap();
        if let KuendigungEvent::AntwortGesendet { response_pid, .. } = &out.events[0] {
            assert_eq!(response_pid.as_u32(), 55017);
        } else {
            panic!("expected AntwortGesendet");
        }
        let state = apply_all(state, &out.events);
        let out =
            GpkeKuendigungWorkflow::handle(&state, KuendigungCommand::BeendenBestaetigen).unwrap();
        let state = apply_all(state, &out.events);
        assert!(matches!(state, KuendigungState::Beendet(_)));
    }

    #[test]
    fn ablehnung_yields_55018() {
        let out = GpkeKuendigungWorkflow::handle(&KuendigungState::New, anfrage_cmd(true)).unwrap();
        let state = apply_all(KuendigungState::New, &out.events);
        let out = GpkeKuendigungWorkflow::handle(
            &state,
            KuendigungCommand::SendAntwort {
                antwort: crate::lf_antwort::LfAntwort::ablehnung("A35", "E_0624")
                    .with_bemerkung("Widerspruch"),
            },
        )
        .unwrap();
        if let KuendigungEvent::AntwortGesendet { response_pid, .. } = &out.events[0] {
            assert_eq!(response_pid.as_u32(), 55018);
        } else {
            panic!("expected AntwortGesendet");
        }
        let state = apply_all(state, &out.events);
        assert!(matches!(state, KuendigungState::Rejected { .. }));
    }

    #[test]
    fn validation_failure_emits_aperak_313() {
        let out =
            GpkeKuendigungWorkflow::handle(&KuendigungState::New, anfrage_cmd(false)).unwrap();
        assert_eq!(out.outbox[0].payload["error_code"], "Z29");
        let state = apply_all(KuendigungState::New, &out.events);
        assert!(matches!(state, KuendigungState::Rejected { .. }));
    }

    #[test]
    fn wrong_pid_rejected() {
        let mut cmd = anfrage_cmd(true);
        if let KuendigungCommand::ReceiveKuendigung { pid: p, .. } = &mut cmd {
            *p = pid(55001);
        }
        assert!(GpkeKuendigungWorkflow::handle(&KuendigungState::New, cmd).is_err());
    }

    #[test]
    fn the_sent_answer_states_its_code_and_tree_and_a_state_change_none() {
        let gesendet = KuendigungEvent::AntwortGesendet {
            response_pid: Pruefidentifikator::new(55017).expect("valid PID"),
            accepted: false,
            antwort: crate::lf_antwort::LfAntwort::ablehnung("A36", "E_0624"),
        };
        assert_eq!(
            gesendet.antwort(),
            Some(Antwortcode::new("A36", Some("E_0624")))
        );
        assert_eq!(
            KuendigungEvent::Rejected {
                reason: "AHB".into()
            }
            .antwort(),
            None
        );
    }
}
