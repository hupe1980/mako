//! GPKE NB-initiated Lieferende — Kündigung by the Netzbetreiber.
//!
//! Covers GPKE Teil 2 Kap. 2.5: the Netzbetreiber proactively terminates a supply
//! relationship (e.g., for non-payment under §41 EnWG or after judicial order).
//! This is distinct from the Abmeldung (PID 55004) where the **Lieferant** initiates.
//!
//! This module implements the **receiving-party perspective** (Lieferant / LFN):
//! the system receives an inbound Ankündigung from the NB and responds with
//! Bestätigung or Ablehnung.
//!
//! # Prüfidentifikatoren (UTILMD AHB Strom 2.1/2.2, FV2025-10-01)
//!
//! ## Inbound (NB → LF)
//!
//! | PID   | Process name (AHB)                                   | Direction |
//! |-------|------------------------------------------------------|-----------|
//! | 55007 | Ankündigung NB-seitiges Lieferende (NB → LFN)        | NB → LF   |
//!
//! ## Outbound (LF → NB)
//!
//! | PID   | Process name (AHB)                                   | Derived from |
//! |-------|------------------------------------------------------|--------------|
//! | 55008 | Bestätigung NB-seitiges Lieferende (LFN → NB)        | 55007 accepted |
//! | 55009 | Ablehnung NB-seitiges Lieferende (LFN → NB)          | 55007 rejected |
//!
//! # Note on LFW24 context
//!
//! PIDs 55007–55009 are **present in UTILMD AHB Strom 2.1 (FV2025-10-01)** and
//! in the BDEW Anwendungsübersicht 3.3 / 4.0. LFW24 (BK6-24-174) redesigned
//! only the LF-initiated Lieferbeginn/Abmeldung (55001/55004); the NB-initiated
//! Lieferende is a separate process under GPKE Teil 2 Kap. 2.5, answered by the LF
//! at **05:00 Uhr des 1. Werktags nach dem ÜT**.
//!
//! # Regulatory basis
//!
//! - **BDEW GPKE Teil 2 Kap. 2.5** — NB-seitiges Lieferende
//! - **UTILMD S2.1/S2.2** — EDI@Energy message format
//! - **APERAK AHB 1.1 Kap. 2.4.1** — technical acknowledgement, **45 Minuten** on a
//!   weekday for a UTILMD. A separate clock from the business answer window,
//!   which GPKE Teil 2 states as a wall-clock instant on the 1. Werktag nach
//!   dem ÜT.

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
pub const WORKFLOW_NAME: &str = "gpke-lf-abmeldung";

/// Inbound PIDs for NB-initiated Lieferende handled by [`GpkeLfAbmeldungWorkflow`].
///
/// | PID   | Process (AHB name)                          | AHB profile  |
/// |-------|---------------------------------------------|--------------|
/// | 55007 | Ankündigung NB-seitiges Lieferende (NB→LFN) | S2.1–S2.2 ✅ |
pub const LF_ABMELDUNG_PIDS: &[u32] = &[55007];

/// Deadline label for the **business** answer window — 05:00 Uhr des 1. WT nach
/// dem ÜT (GPKE Teil 2 Kap. 2.5.2.2), resolved by `mako_fristen::antwort`.
///
/// Not the APERAK clock: that is 45 Minuten for a UTILMD (APERAK AHB 1.1
/// Kap. 2.4.1) and rides `mako_fristen::APERAK_STROM_WINDOW_LABEL`.
pub const LF_ABMELDUNG_ANTWORT_WINDOW_LABEL: &str = "gpke-lf-abmeldung-antwortfrist";

/// `BGM` DE 1001 of the NB's Beendigung der Zuordnung aufgrund fehlender
/// Antwort — the 55007 of Nr. 3 (UTILMD AHB Strom 2.2 Kap. 8.10, Bedingung
/// `[713]`). Nr. 1 carries `E02`.
pub const BGM_BEENDIGUNG: &str = "Z90";

/// Correlation key under which the NB's Nr. 3 finds this process: its `SG6
/// RFF+TN` names the `SG4 IDE+24` of the Ankündigung that opened it
/// (Bedingung `[60]`).
#[must_use]
pub fn vorgang_key(nb: &str, lf: &str, vorgangsnummer: &str) -> String {
    format!(
        "gpke-received-lieferende:{}",
        serde_json::json!([nb, lf, vorgangsnummer])
    )
}

// ── Domain events ─────────────────────────────────────────────────────────────

/// Events emitted by the GPKE LF Abmeldung workflow.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "type", content = "data")]
pub enum LfAbmeldungEvent {
    /// PID 55007 Ankündigung NB-seitiges Lieferende received.
    AnkuendigungErhalten {
        /// Marktlokation EIC code.
        location_id: MaLo,
        /// GLN of the sending NB.
        sender: MarktpartnerCode,
        /// GLN of the receiving LF.
        receiver: MarktpartnerCode,
        /// EDIFACT document date (`YYYYMMDD`).
        document_date: String,
        /// Announced supply end date (`YYYYMMDD`).
        process_date: String,
        /// EDIFACT message reference.
        message_ref: MessageRef,
        /// BDEW Prüfidentifikator (55007).
        pruefidentifikator: Pruefidentifikator,
        /// `SG4 IDE+24` DE 7402 — carried into the answer's `SG4 RFF+TN`.
        vorgangsnummer: Option<String>,
        /// `SG4 STS+7` Transaktionsgrund — restated on the answer.
        #[serde(default)]
        transaktionsgrund: Option<String>,
        /// `SG4 STS+7` DE 9013 element 3 — restated on the answer.
        #[serde(default)]
        transaktionsgrund_ergaenzung: Option<String>,
        /// `SG4 DTM+206` of a Stilllegung — restated on a 55008.
        #[serde(default)]
        geraeteausbaudatum: Option<String>,
    },
    /// EDIFACT message passed profile validation.
    ValidationPassed {
        /// Reference of the validated message.
        message_ref: MessageRef,
    },
    /// The NB ended the Zuordnung for want of an answer — its 55007
    /// `BGM+Z90` (GPKE Teil 2 Kap. 2.5.2.2 Nr. 3).
    BeendigungErhalten {
        /// Marktlokation or the MaLo-ID of the Tranche.
        location_id: MaLo,
        /// The NB.
        sender: MarktpartnerCode,
        /// This LF.
        receiver: MarktpartnerCode,
        /// EDIFACT document date (`YYYYMMDD`).
        document_date: String,
        /// The Zuordnungsende (`YYYYMMDD`).
        process_date: String,
        /// EDIFACT message reference.
        message_ref: MessageRef,
        /// `SG6 RFF+TN` — the Ankündigung's Vorgangsnummer.
        referenz_vorgangsnummer: String,
        /// `SG4 STS+7` Transaktionsgrund.
        transaktionsgrund: Option<String>,
        /// `SG4 STS+7` Ergänzung.
        transaktionsgrund_ergaenzung: Option<String>,
    },
    /// The NB's Beendigung failed its profile and was answered with an APERAK
    /// 313; the process stays where it was.
    BeendigungAbgewiesen {
        /// EDIFACT message reference.
        message_ref: MessageRef,
        /// The validation errors.
        reason: String,
    },
    /// Outbound response (55008 or 55009) dispatched to the NB.
    AntwortGesendet {
        /// Response PID actually dispatched.
        response_pid: Pruefidentifikator,
        /// `true` = Bestätigung, `false` = Ablehnung — read from the
        /// Antwortcode's published Cluster, never supplied separately.
        accepted: bool,
        /// The answer as sent, kept for the audit trail.
        antwort: crate::lf_antwort::LfAntwort,
    },
    /// Supply relationship ended per NB notice.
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

impl EventPayload for LfAbmeldungEvent {
    fn event_type(&self) -> &'static str {
        match self {
            Self::AnkuendigungErhalten { .. } => "LfAbmeldungAnkuendigungErhalten",
            Self::ValidationPassed { .. } => "LfAbmeldungValidationPassed",
            Self::BeendigungErhalten { .. } => "LfAbmeldungBeendigungErhalten",
            Self::BeendigungAbgewiesen { .. } => "LfAbmeldungBeendigungAbgewiesen",
            Self::AntwortGesendet { .. } => "LfAbmeldungAntwortGesendet",
            Self::Beendet => "LfAbmeldungBeendet",
            Self::Rejected { .. } => "LfAbmeldungRejected",
            Self::DeadlineExpired { .. } => "LfAbmeldungDeadlineExpired",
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
            Self::BeendigungErhalten { message_ref, .. } => Some(Verlauf {
                richtung: Richtung::Eingang,
                pid: Some(55_007),
                message_ref: Some(message_ref.as_str().to_owned()),
            }),
            Self::Beendet | Self::DeadlineExpired { .. } => None,
            // Beside the APERAK 313 it is recorded with.
            Self::BeendigungAbgewiesen { .. } => Some(Verlauf {
                richtung: Richtung::Ausgang,
                pid: None,
                message_ref: None,
            }),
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
pub struct LfAbmeldungData {
    /// EIC/MaLo code.
    pub location_id: MaLo,
    /// GLN of the NB who initiated the termination.
    pub sender: MarktpartnerCode,
    /// GLN of the affected LF.
    pub receiver: MarktpartnerCode,
    /// EDIFACT document date (`YYYYMMDD`).
    pub document_date: String,
    /// Announced supply end date (`YYYYMMDD`).
    pub process_date: String,
    /// BDEW Prüfidentifikator (55007).
    pub pruefidentifikator: Pruefidentifikator,
    /// `SG4 IDE+24` DE 7402 of the **request**.
    ///
    /// Retained because the answer must carry it back in `SG4 RFF+TN`
    /// („Referenz Vorgangsnummer (aus Anfragenachricht)", Muss on every
    /// Antwortnachricht). It is never reused as the answer's own `IDE+24`.
    pub vorgangsnummer: Option<String>,
    /// `SG4 STS+7` Transaktionsgrund of the 55007 — Muss on both answer
    /// columns (UTILMD AHB Strom 2.2 Kap. 8.10).
    #[serde(default)]
    pub transaktionsgrund: Option<String>,
    /// `SG4 STS+7` Ergänzung of the 55007, restated beside it.
    #[serde(default)]
    pub transaktionsgrund_ergaenzung: Option<String>,
    /// `SG4 DTM+206` of a Stilllegung 55007 — Muss on the 55008 under `Z33`
    /// (Bedingung `[79]`).
    #[serde(default)]
    pub geraeteausbaudatum: Option<String>,
}

/// State of a GPKE LF Abmeldung process.
///
/// # Lifecycle
///
/// ```text
/// New → Eingegangen → ValidationPassed → AntwortGesendet → Beendet
///                                       ↘ Rejected
///     ↘ Rejected (failed validation)
/// ```
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "status", content = "data")]
#[derive(Default)]
pub enum LfAbmeldungState {
    /// No events yet.
    #[default]
    New,
    /// Ankündigung received.
    Eingegangen(LfAbmeldungData),
    /// Validation passed; response not yet sent.
    ValidationPassed(LfAbmeldungData),
    /// Response dispatched; awaiting supply-end confirmation.
    AntwortGesendet {
        /// Data from the Ankündigung.
        data: LfAbmeldungData,
        /// Response PID sent (55008 or 55009).
        response_pid: Pruefidentifikator,
    },
    /// Supply relationship ended.
    Beendet(LfAbmeldungData),
    /// Process rejected.
    Rejected {
        /// Human-readable reason.
        reason: String,
    },
    /// A window lapsed while the process still waited in `offen`, and no
    /// Festlegung gives that lapse an outcome.
    ///
    /// GPKE Teil 2 Kap. 2.5.2.2 gives the LF its answer window on the NB's Abmeldung and no consequence of missing it. The lapse is a Frist breach for the operator to act on,
    /// not a rejection: every command `offen` accepts is still accepted — a
    /// late answer is still an answer — and the next event moves the process
    /// on from `offen`.
    FristAbgelaufen {
        /// Label of the lapsed window.
        label: String,
        /// The state the process was waiting in.
        offen: Box<LfAbmeldungState>,
    },
}

impl mako_engine::workflow::OccupiesBusinessKey for LfAbmeldungState {
    /// Occupied while the Lieferant still owes its answer to the NB's
    /// Ankündigung: „Antwort auf Ankündigung der Beendigung der Zuordnung …
    /// spätester ÜZ ist 05:00 Uhr des 1. WT nach dem ÜT von Nr. 1"
    /// (BK6-24-174 GPKE Teil 2 Kap. 2.5.2.2 Prozessschritt 2, S. 61). A lapsed
    /// window keeps it open — the NB's Beendigung aufgrund fehlender Antwort
    /// (Prozessschritt 3) still answers it. Once answered, the process is
    /// settled, and a later Ankündigung on the MaLo opens its own.
    fn occupies_business_key(&self) -> bool {
        match self {
            Self::FristAbgelaufen { offen, .. } => offen.occupies_business_key(),
            Self::Eingegangen(_) | Self::ValidationPassed(_) => true,
            Self::New | Self::AntwortGesendet { .. } | Self::Beendet(_) | Self::Rejected { .. } => {
                false
            }
        }
    }
}

impl LfAbmeldungState {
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

    /// Return `Some(&LfAbmeldungData)` if the process has been initiated.
    #[must_use]
    pub fn data(&self) -> Option<&LfAbmeldungData> {
        match self {
            Self::FristAbgelaufen { offen, .. } => offen.data(),
            Self::Eingegangen(d) | Self::ValidationPassed(d) | Self::Beendet(d) => Some(d),
            Self::AntwortGesendet { data, .. } => Some(data),
            Self::New | Self::Rejected { .. } => None,
        }
    }
}

// ── Domain commands ───────────────────────────────────────────────────────────

/// Commands for the GPKE LF Abmeldung workflow.
#[derive(Clone)]
#[cfg_attr(feature = "testing", derive(serde::Serialize, serde::Deserialize))]
pub enum LfAbmeldungCommand {
    /// Inbound UTILMD PID 55007 Ankündigung received from the AS4 layer.
    ReceiveAnkuendigung {
        /// BDEW Prüfidentifikator (55007).
        pid: Pruefidentifikator,
        /// GLN of the NB.
        sender: MarktpartnerCode,
        /// GLN of the LF.
        receiver: MarktpartnerCode,
        /// Marktlokation EIC code.
        location_id: MaLo,
        /// EDIFACT document date (`YYYYMMDD`).
        document_date: String,
        /// Announced supply end date (`YYYYMMDD`).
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
    /// The NB's Beendigung der Zuordnung aufgrund fehlender Antwort — a 55007
    /// `BGM+Z90` found by its `SG6 RFF+TN` (GPKE Teil 2 Kap. 2.5.2.2 Nr. 3).
    /// „In der Nachricht teilt der NB dem LF insbesondere die bereits in
    /// Prozessschritt 1 genannten Daten mit", so it carries its own facts.
    ReceiveBeendigung {
        /// GLN of the NB.
        sender: MarktpartnerCode,
        /// GLN of the LF.
        receiver: MarktpartnerCode,
        /// Marktlokation or the MaLo-ID of the Tranche.
        location_id: MaLo,
        /// EDIFACT document date (`YYYYMMDD`).
        document_date: String,
        /// The Zuordnungsende (`YYYYMMDD`).
        process_date: String,
        /// EDIFACT message reference.
        message_ref: MessageRef,
        /// `SG6 RFF+TN` and the `SG4 STS+7` facts.
        vorgang: Box<crate::lf_antwort::LfVorgangsdaten>,
        /// `SG6 RFF+TN` — the Ankündigung's Vorgangsnummer.
        referenz_vorgangsnummer: String,
        /// `true` if validation returned no errors.
        validation_passed: bool,
        /// Validation error strings.
        validation_errors: Vec<String>,
    },
    /// Send the outbound UTILMD response (55008 = Bestätigung, 55009 = Ablehnung).
    ///
    /// The LF answers by **05:00 Uhr des 1. WT nach dem ÜT** — GPKE Teil 2
    /// Kap. 2.5.2.2 SD Lieferende von NB an LF Prozessschritt 2, resolved by
    /// `mako_fristen::antwort` (trigger PID 55007).
    SendAntwort {
        /// The resolved answer: Antwortcode, its EBD, and the Cluster that
        /// selects the response PID.
        antwort: crate::lf_antwort::LfAntwort,
    },
    /// Record that the supply relationship has ended.
    BeendenBestaetigen,
    /// A registered deadline fired; close the process.
    TimeoutExpired {
        /// Unique deadline ID.
        deadline_id: DeadlineId,
        /// Deadline label.
        label: Box<str>,
    },
}

impl CommandPayload for LfAbmeldungCommand {}

// ── Workflow ──────────────────────────────────────────────────────────────────

/// GPKE NB-initiated Lieferende workflow (PID 55007 inbound, 55008/55009 outbound).
///
/// Spawn via [`mako_engine::process::Process`]:
/// ```rust,ignore
/// let process = ctx.spawn::<GpkeLfAbmeldungWorkflow>(
///     tenant_id,
///     WorkflowId::new("gpke-lf-abmeldung", "FV2025-10-01"),
/// );
/// ```
pub struct GpkeLfAbmeldungWorkflow;

/// The one guard a fired deadline passes: is the window `label` names still
/// open in `state`?
///
/// The answer window is open while the LF still owes its answer
/// (`Eingegangen`, `ValidationPassed`).
fn window_open(label: &str, state: &LfAbmeldungState) -> bool {
    label == LF_ABMELDUNG_ANTWORT_WINDOW_LABEL
        && matches!(
            state,
            LfAbmeldungState::Eingegangen(_) | LfAbmeldungState::ValidationPassed(_)
        )
}

impl Workflow for GpkeLfAbmeldungWorkflow {
    type State = LfAbmeldungState;
    type Event = LfAbmeldungEvent;
    type Command = LfAbmeldungCommand;

    const DEADLINE_LABELS: &'static [&'static str] = &[LF_ABMELDUNG_ANTWORT_WINDOW_LABEL];
    /// The answer to the Abmeldung is owed by its Antwortfrist.
    const FRIST_LABELS: &'static [&'static str] = &[LF_ABMELDUNG_ANTWORT_WINDOW_LABEL];

    fn on_deadline(deadline: &Deadline, state: &Self::State) -> Option<Self::Command> {
        window_open(deadline.label(), state).then(|| LfAbmeldungCommand::TimeoutExpired {
            deadline_id: deadline.deadline_id(),
            label: deadline.label().into(),
        })
    }

    fn apply(state: Self::State, event: &Self::Event) -> Self::State {
        // A lapsed window leaves the process waiting where it was; the next
        // event moves it on from there.
        let state = match state {
            LfAbmeldungState::FristAbgelaufen { offen, .. } => *offen,
            other => other,
        };
        match event {
            LfAbmeldungEvent::AnkuendigungErhalten {
                location_id,
                sender,
                receiver,
                document_date,
                process_date,
                pruefidentifikator,
                vorgangsnummer,
                transaktionsgrund,
                transaktionsgrund_ergaenzung,
                geraeteausbaudatum,
                ..
            } => LfAbmeldungState::Eingegangen(LfAbmeldungData {
                location_id: location_id.clone(),
                sender: sender.clone(),
                receiver: receiver.clone(),
                document_date: document_date.clone(),
                process_date: process_date.clone(),
                pruefidentifikator: *pruefidentifikator,
                vorgangsnummer: vorgangsnummer.clone(),
                transaktionsgrund: transaktionsgrund.clone(),
                transaktionsgrund_ergaenzung: transaktionsgrund_ergaenzung.clone(),
                geraeteausbaudatum: geraeteausbaudatum.clone(),
            }),
            LfAbmeldungEvent::ValidationPassed { .. } => match state {
                LfAbmeldungState::Eingegangen(data) => LfAbmeldungState::ValidationPassed(data),
                other => other,
            },
            LfAbmeldungEvent::BeendigungErhalten {
                location_id,
                sender,
                receiver,
                document_date,
                process_date,
                referenz_vorgangsnummer,
                transaktionsgrund,
                transaktionsgrund_ergaenzung,
                ..
            } => LfAbmeldungState::Beendet(LfAbmeldungData {
                location_id: location_id.clone(),
                sender: sender.clone(),
                receiver: receiver.clone(),
                document_date: document_date.clone(),
                process_date: process_date.clone(),
                pruefidentifikator: Pruefidentifikator::new(55_007)
                    .unwrap_or_else(|_| unreachable!("55007 is a valid Prüfidentifikator")),
                vorgangsnummer: Some(referenz_vorgangsnummer.clone()),
                transaktionsgrund: transaktionsgrund.clone(),
                transaktionsgrund_ergaenzung: transaktionsgrund_ergaenzung.clone(),
                geraeteausbaudatum: None,
            }),
            LfAbmeldungEvent::BeendigungAbgewiesen { .. } => state,
            LfAbmeldungEvent::AntwortGesendet {
                accepted,
                response_pid,
                ..
            } => {
                if *accepted {
                    match state {
                        LfAbmeldungState::ValidationPassed(data) => {
                            LfAbmeldungState::AntwortGesendet {
                                response_pid: *response_pid,
                                data,
                            }
                        }
                        other => other,
                    }
                } else {
                    LfAbmeldungState::Rejected {
                        reason: "Ankündigung abgelehnt".to_owned(),
                    }
                }
            }
            LfAbmeldungEvent::Beendet => match state {
                LfAbmeldungState::AntwortGesendet { data, .. } => LfAbmeldungState::Beendet(data),
                other => other,
            },
            LfAbmeldungEvent::Rejected { reason } => LfAbmeldungState::Rejected {
                reason: reason.clone(),
            },
            LfAbmeldungEvent::DeadlineExpired { label, .. } => match state {
                LfAbmeldungState::Eingegangen(_) | LfAbmeldungState::ValidationPassed(_) => {
                    LfAbmeldungState::FristAbgelaufen {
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
            LfAbmeldungCommand::ReceiveAnkuendigung {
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
                if !matches!(state, LfAbmeldungState::New) {
                    return Err(WorkflowError::invalid_state("New", state.label()));
                }
                if !LF_ABMELDUNG_PIDS.contains(&pid.as_u32()) {
                    return Err(WorkflowError::rejected(format!(
                        "expected NB-initiated Lieferende PID (55007), got {pid}",
                    )));
                }
                // Clone before move for APERAK emission in the validation-failed path.
                let sender_mp_id = sender.clone();
                let receiver_gln = receiver.clone();
                let notify_malo = location_id.clone();
                let notify_termin = process_date.clone();

                let mut events = vec![LfAbmeldungEvent::AnkuendigungErhalten {
                    location_id,
                    sender,
                    receiver,
                    document_date,
                    process_date,
                    message_ref: message_ref.clone(),
                    pruefidentifikator: pid,
                    vorgangsnummer: vorgang.vorgangsnummer.clone(),
                    transaktionsgrund: vorgang.transaktionsgrund.clone(),
                    transaktionsgrund_ergaenzung: vorgang.transaktionsgrund_ergaenzung.clone(),
                    geraeteausbaudatum: vorgang.geraeteausbaudatum.clone(),
                }];
                if validation_passed {
                    events.push(LfAbmeldungEvent::ValidationPassed {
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
                    events.push(LfAbmeldungEvent::Rejected {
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

            LfAbmeldungCommand::ReceiveBeendigung {
                sender,
                receiver,
                location_id,
                document_date,
                process_date,
                message_ref,
                vorgang,
                referenz_vorgangsnummer,
                validation_passed,
                validation_errors,
            } => {
                // Nr. 3 ends what Nr. 1 announced however the LF stood: still
                // owing the answer, answered too late, or refused too late —
                // „Antwortet der LF in Prozessschritt 2 nicht fristgerecht,
                // beendet der NB die Zuordnung". Only an ended or never-opened
                // Vorgang has nothing left to end.
                if matches!(state, LfAbmeldungState::New | LfAbmeldungState::Beendet(_)) {
                    return Err(WorkflowError::invalid_state(
                        "Eingegangen | ValidationPassed | AntwortGesendet | Rejected",
                        state.label(),
                    ));
                }
                if !validation_passed {
                    let reason = validation_errors.join("; ");
                    let outbox = vec![
                        PendingOutbox::aperak_fehler(
                            receiver.as_str(),
                            sender.as_str(),
                            message_ref.as_str(),
                            mako_engine::erc::codes::Z29,
                            reason.clone(),
                        )
                        .caused_by(0),
                    ];
                    return Ok(WorkflowOutput::with_outbox(
                        vec![LfAbmeldungEvent::BeendigungAbgewiesen {
                            message_ref,
                            reason,
                        }],
                        outbox,
                    ));
                }
                // The supply ends zum Zuordnungsende on this side too: the same
                // completion the NB's own process leaves.
                let completed = serde_json::json!({
                    "pid":          55_007,
                    "malo_id":      location_id.as_str(),
                    "process_date": process_date,
                    "accepted":     true,
                    "outcome":      "accepted",
                    "ohne_antwort": true,
                    "old_supplier": receiver.as_str(),
                });
                let outbox = vec![
                    PendingOutbox::aperak_anerkennung(
                        receiver.as_str(),
                        sender.as_str(),
                        message_ref.as_str(),
                    )
                    .caused_by(0),
                    PendingOutbox::new("ProcessCompleted", "", completed).caused_by(0),
                ];
                Ok(WorkflowOutput::with_outbox(
                    vec![LfAbmeldungEvent::BeendigungErhalten {
                        location_id,
                        sender,
                        receiver,
                        document_date,
                        process_date,
                        message_ref,
                        referenz_vorgangsnummer,
                        transaktionsgrund: vorgang.transaktionsgrund,
                        transaktionsgrund_ergaenzung: vorgang.transaktionsgrund_ergaenzung,
                    }],
                    outbox,
                ))
            }

            LfAbmeldungCommand::SendAntwort { antwort } => {
                let data = match state {
                    LfAbmeldungState::ValidationPassed(d) => d,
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
                let (confirmation, refusal) = mako_fristen::antwort::END_OF_SUPPLY_ANSWER_PIDS;
                let response_code = if accepted { confirmation } else { refusal };
                let response_pid = Pruefidentifikator::new(response_code)
                    .map_err(|e| WorkflowError::rejected(e.clone()))?;

                // The outbox entry *is* the answer. Without it the event log
                // recorded the process as answered while the counterparty saw
                // nothing but its Frist expire.
                //
                // The answer also completes the process for the ERP fan-out. On
                // a Zustimmung the NB ends the Zuordnung zum Zuordnungsende
                // (BK6-24-174 GPKE Teil 2 Kap. 2.5.2.2 Nr. 2, S. 62), so the
                // Lieferant's Schlussablesung keys on it; on an Ablehnung the
                // LF stays zugeordnet. `pid` is the answer sent, and
                // `accepted`/`outcome` carry the verdict.
                let completed = serde_json::json!({
                    "pid":          response_code,
                    "malo_id":      data.location_id.as_str(),
                    "process_date": data.process_date,
                    "accepted":     accepted,
                    "outcome":      if accepted { "accepted" } else { "rejected" },
                    "old_supplier": data.receiver.as_str(),
                });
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
                // Kap. 8.10): `SG6 RFF+TN` ties the answer to the 55007. Both
                // make `SG4 STS+7` with the 55007's Transaktionsgrund Muss.
                if let Some(p) = answer.payload.as_object_mut() {
                    p.remove("malo");
                }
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
                // `SG4 DTM+206` — Muss on the 55008 under `Z33` (`[79]`); the
                // 55009 column lists no date at all.
                if accepted && let Some(datum) = &data.geraeteausbaudatum {
                    answer.payload["geraeteausbaudatum"] = serde_json::Value::String(datum.clone());
                }
                let outbox = vec![
                    answer.caused_by(0),
                    PendingOutbox::new("ProcessCompleted", "", completed).caused_by(0),
                ];
                Ok(WorkflowOutput::with_outbox(
                    vec![LfAbmeldungEvent::AntwortGesendet {
                        response_pid,
                        accepted,
                        antwort,
                    }],
                    outbox,
                ))
            }

            LfAbmeldungCommand::BeendenBestaetigen => {
                if !matches!(state, LfAbmeldungState::AntwortGesendet { .. }) {
                    return Err(WorkflowError::invalid_state(
                        "AntwortGesendet",
                        state.label(),
                    ));
                }
                Ok(vec![LfAbmeldungEvent::Beendet].into())
            }

            LfAbmeldungCommand::TimeoutExpired { deadline_id, label } => {
                if !window_open(&label, lapsed) {
                    return Ok(vec![].into());
                }
                Ok(vec![LfAbmeldungEvent::DeadlineExpired { deadline_id, label }].into())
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

    fn ankuendigung_cmd(ok: bool) -> LfAbmeldungCommand {
        LfAbmeldungCommand::ReceiveAnkuendigung {
            pid: pid(55007),
            sender: mcod("9900357000004"),
            receiver: mcod("4012345000023"),
            location_id: malo("51238696781"),
            document_date: "20251001".to_owned(),
            process_date: "20260101".to_owned(),
            message_ref: mref("ABMELD-001"),
            vorgang: Box::new(crate::LfVorgangsdaten::default()),
            validation_passed: ok,
            validation_errors: if ok {
                vec![]
            } else {
                vec!["missing mandatory segment".to_owned()]
            },
        }
    }

    fn apply_all(init: LfAbmeldungState, events: &[LfAbmeldungEvent]) -> LfAbmeldungState {
        events.iter().fold(init, GpkeLfAbmeldungWorkflow::apply)
    }

    #[test]
    fn verlauf_states_the_inbound_55007_and_the_outbound_answer() {
        assert_eq!(
            LfAbmeldungEvent::Rejected {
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
        let out = GpkeLfAbmeldungWorkflow::handle(&LfAbmeldungState::New, ankuendigung_cmd(true))
            .unwrap();
        assert_eq!(
            out.events[0].verlauf(),
            Some(Verlauf {
                richtung: Richtung::Eingang,
                pid: Some(55_007),
                message_ref: Some("ABMELD-001".to_owned()),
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
        let state = apply_all(LfAbmeldungState::New, &out.events);
        let out = GpkeLfAbmeldungWorkflow::handle(
            &state,
            LfAbmeldungCommand::SendAntwort {
                antwort: crate::lf_antwort::LfAntwort::zustimmung("A10", "E_0609"),
            },
        )
        .unwrap();
        assert_eq!(
            out.events[0].verlauf(),
            Some(Verlauf {
                richtung: Richtung::Ausgang,
                pid: Some(55_008),
                message_ref: None,
            })
        );
        assert_eq!(LfAbmeldungEvent::Beendet.verlauf(), None);
    }

    /// The answer completes the process for the ERP fan-out: a Zustimmung is
    /// the step after which the NB ends the Zuordnung zum Zuordnungsende
    /// (BK6-24-174 GPKE Teil 2 Kap. 2.5.2.2 Nr. 2, S. 62), so edmd orders the
    /// Schlussablesung from it. An Ablehnung completes it as refused.
    #[test]
    fn the_answer_completes_the_process_with_its_verdict_and_date() {
        for (antwort, pid, accepted) in [
            (
                crate::lf_antwort::LfAntwort::zustimmung("A10", "E_0609"),
                55_008,
                true,
            ),
            (
                crate::lf_antwort::LfAntwort::ablehnung("A01", "E_0609"),
                55_009,
                false,
            ),
        ] {
            let out =
                GpkeLfAbmeldungWorkflow::handle(&LfAbmeldungState::New, ankuendigung_cmd(true))
                    .unwrap();
            let state = apply_all(LfAbmeldungState::New, &out.events);
            let out = GpkeLfAbmeldungWorkflow::handle(
                &state,
                LfAbmeldungCommand::SendAntwort { antwort },
            )
            .unwrap();
            let completed = out
                .outbox
                .iter()
                .find(|o| &*o.message_type == "ProcessCompleted")
                .expect("the answer completes the process");
            assert_eq!(completed.payload["pid"], pid);
            assert_eq!(completed.payload["accepted"], accepted);
            assert_eq!(
                completed.payload["outcome"],
                if accepted { "accepted" } else { "rejected" }
            );
            assert_eq!(completed.payload["malo_id"], "51238696781");
            assert_eq!(completed.payload["process_date"], "20260101");
            assert_eq!(completed.caused_by_event_index, 0);
        }
    }

    #[test]
    fn lf_abmeldung_happy_path_bestaetigung() {
        let out = GpkeLfAbmeldungWorkflow::handle(&LfAbmeldungState::New, ankuendigung_cmd(true))
            .unwrap();
        assert_eq!(out.events.len(), 2); // AnkuendigungErhalten + ValidationPassed
        let state = apply_all(LfAbmeldungState::New, &out.events);
        assert!(matches!(state, LfAbmeldungState::ValidationPassed(_)));

        let out = GpkeLfAbmeldungWorkflow::handle(
            &state,
            LfAbmeldungCommand::SendAntwort {
                antwort: crate::lf_antwort::LfAntwort::zustimmung("A10", "E_0609"),
            },
        )
        .unwrap();
        if let LfAbmeldungEvent::AntwortGesendet {
            response_pid,
            accepted,
            ..
        } = &out.events[0]
        {
            assert!(accepted);
            assert_eq!(response_pid.as_u32(), 55008);
        } else {
            panic!("expected AntwortGesendet");
        }
        let state = apply_all(state, &out.events);
        assert!(matches!(state, LfAbmeldungState::AntwortGesendet { .. }));

        let out = GpkeLfAbmeldungWorkflow::handle(&state, LfAbmeldungCommand::BeendenBestaetigen)
            .unwrap();
        let state = apply_all(state, &out.events);
        assert!(matches!(state, LfAbmeldungState::Beendet(_)));
    }

    fn beendigung_cmd(ok: bool) -> LfAbmeldungCommand {
        LfAbmeldungCommand::ReceiveBeendigung {
            sender: mcod("9900357000004"),
            receiver: mcod("4012345000023"),
            location_id: malo("51238696781"),
            document_date: "20251002".to_owned(),
            process_date: "20260101".to_owned(),
            message_ref: mref("BEENDIG-003"),
            vorgang: Box::new(crate::LfVorgangsdaten {
                transaktionsgrund: Some("ZQ7".to_owned()),
                ..Default::default()
            }),
            referenz_vorgangsnummer: "NNV1234".to_owned(),
            validation_passed: ok,
            validation_errors: if ok { vec![] } else { vec!["x".to_owned()] },
        }
    }

    /// GPKE Teil 2 Kap. 2.5.2.2 Nr. 3 (S. 62): the NB's Beendigung ends the
    /// Zuordnung on the LF's side too — from a lapsed window, and from a late
    /// answer the NB did not act on.
    #[test]
    fn the_nbs_beendigung_ends_the_lfs_process() {
        let out = GpkeLfAbmeldungWorkflow::handle(&LfAbmeldungState::New, ankuendigung_cmd(true))
            .unwrap();
        let waiting = apply_all(LfAbmeldungState::New, &out.events);
        let lapsed = LfAbmeldungState::FristAbgelaufen {
            label: LF_ABMELDUNG_ANTWORT_WINDOW_LABEL.to_owned(),
            offen: Box::new(waiting.clone()),
        };
        let late = apply_all(
            waiting.clone(),
            &GpkeLfAbmeldungWorkflow::handle(
                &waiting,
                LfAbmeldungCommand::SendAntwort {
                    antwort: crate::lf_antwort::LfAntwort::ablehnung("A02", "E_0609"),
                },
            )
            .unwrap()
            .events,
        );
        for state in [waiting, lapsed, late] {
            let out = GpkeLfAbmeldungWorkflow::handle(&state, beendigung_cmd(true)).unwrap();
            let ended = apply_all(state, &out.events);
            assert!(matches!(ended, LfAbmeldungState::Beendet(_)), "{ended:?}");
            let completed = out
                .outbox
                .iter()
                .find(|o| &*o.message_type == "ProcessCompleted")
                .expect("the supply ends");
            assert_eq!(completed.payload["pid"], 55_007);
            assert_eq!(completed.payload["ohne_antwort"], true);
            assert_eq!(completed.payload["old_supplier"], "4012345000023");
            assert_eq!(completed.payload["process_date"], "20260101");
            assert!(out.outbox.iter().any(|o| &*o.message_type == "APERAK"));
            // An ended Vorgang has nothing left to end.
            assert!(GpkeLfAbmeldungWorkflow::handle(&ended, beendigung_cmd(true)).is_err());
        }
        assert!(
            GpkeLfAbmeldungWorkflow::handle(&LfAbmeldungState::New, beendigung_cmd(true)).is_err(),
            "a Beendigung never opens a process"
        );
    }

    #[test]
    fn an_invalid_beendigung_is_refused_and_ends_nothing() {
        let out = GpkeLfAbmeldungWorkflow::handle(&LfAbmeldungState::New, ankuendigung_cmd(true))
            .unwrap();
        let waiting = apply_all(LfAbmeldungState::New, &out.events);
        let out = GpkeLfAbmeldungWorkflow::handle(&waiting, beendigung_cmd(false)).unwrap();
        assert!(matches!(
            apply_all(waiting, &out.events),
            LfAbmeldungState::ValidationPassed(_)
        ));
        assert!(
            out.outbox
                .iter()
                .all(|o| &*o.message_type != "ProcessCompleted")
        );
    }

    /// Neither answer column lists an `SG5`, and both make `SG4 STS+7` with
    /// the 55007's Transaktionsgrund Muss (UTILMD AHB Strom 2.2 Kap. 8.10).
    #[test]
    fn the_answer_restates_the_transaktionsgrund_and_names_no_lokation() {
        let LfAbmeldungCommand::ReceiveAnkuendigung {
            pid,
            sender,
            receiver,
            location_id,
            document_date,
            process_date,
            message_ref,
            validation_passed,
            validation_errors,
            ..
        } = ankuendigung_cmd(true)
        else {
            unreachable!("ankuendigung_cmd builds a ReceiveAnkuendigung")
        };
        let cmd = LfAbmeldungCommand::ReceiveAnkuendigung {
            pid,
            sender,
            receiver,
            location_id,
            document_date,
            process_date,
            message_ref,
            vorgang: Box::new(crate::LfVorgangsdaten {
                transaktionsgrund: Some("ZQ7".to_owned()),
                transaktionsgrund_ergaenzung: Some("ZW4".to_owned()),
                vorgangsnummer: Some("NNV1234".to_owned()),
                ..Default::default()
            }),
            validation_passed,
            validation_errors,
        };
        let out = GpkeLfAbmeldungWorkflow::handle(&LfAbmeldungState::New, cmd).unwrap();
        let state = apply_all(LfAbmeldungState::New, &out.events);
        for antwort in [
            crate::lf_antwort::LfAntwort::zustimmung("A10", "E_0609"),
            crate::lf_antwort::LfAntwort::ablehnung("A02", "E_0609"),
        ] {
            let out = GpkeLfAbmeldungWorkflow::handle(
                &state,
                LfAbmeldungCommand::SendAntwort { antwort },
            )
            .unwrap();
            let answer = out
                .outbox
                .iter()
                .find(|o| &*o.message_type == "UTILMD")
                .expect("the answer");
            assert_eq!(answer.payload["transaktionsgrund"], "ZQ7");
            assert_eq!(answer.payload["transaktionsgrund_ergaenzung"], "ZW4");
            assert_eq!(answer.payload["referenz_vorgangsnummer"], "NNV1234");
            assert!(answer.payload.get("malo").is_none(), "{}", answer.payload);
        }
    }

    /// Under `Z33` the 55008 restates the Geräteausbauzeitpunkt (`SG4
    /// DTM+206`, Bedingung `[79]`); the 55009 column lists no date.
    #[test]
    fn a_zustimmung_to_a_stilllegung_restates_the_geraeteausbaudatum() {
        let LfAbmeldungCommand::ReceiveAnkuendigung {
            pid,
            sender,
            receiver,
            location_id,
            document_date,
            process_date,
            message_ref,
            ..
        } = ankuendigung_cmd(true)
        else {
            unreachable!("ankuendigung_cmd builds a ReceiveAnkuendigung")
        };
        let cmd = LfAbmeldungCommand::ReceiveAnkuendigung {
            pid,
            sender,
            receiver,
            location_id,
            document_date,
            process_date,
            message_ref,
            vorgang: Box::new(crate::LfVorgangsdaten {
                transaktionsgrund: Some("Z33".to_owned()),
                transaktionsgrund_ergaenzung: Some("ZW4".to_owned()),
                geraeteausbaudatum: Some("20251215".to_owned()),
                ..Default::default()
            }),
            validation_passed: true,
            validation_errors: vec![],
        };
        let out = GpkeLfAbmeldungWorkflow::handle(&LfAbmeldungState::New, cmd).unwrap();
        let state = apply_all(LfAbmeldungState::New, &out.events);
        let answer = |antwort| {
            GpkeLfAbmeldungWorkflow::handle(&state, LfAbmeldungCommand::SendAntwort { antwort })
                .unwrap()
                .outbox
                .into_iter()
                .find(|o| &*o.message_type == "UTILMD")
                .expect("the answer")
                .payload
        };
        let zustimmung = answer(crate::lf_antwort::LfAntwort::zustimmung("A10", "E_0609"));
        assert_eq!(zustimmung["geraeteausbaudatum"], "20251215");
        let ablehnung = answer(crate::lf_antwort::LfAntwort::ablehnung("A02", "E_0609"));
        assert!(ablehnung.get("geraeteausbaudatum").is_none());
    }

    #[test]
    fn lf_abmeldung_ablehnung() {
        let out = GpkeLfAbmeldungWorkflow::handle(&LfAbmeldungState::New, ankuendigung_cmd(true))
            .unwrap();
        let state = apply_all(LfAbmeldungState::New, &out.events);
        let out = GpkeLfAbmeldungWorkflow::handle(
            &state,
            LfAbmeldungCommand::SendAntwort {
                antwort: crate::lf_antwort::LfAntwort::ablehnung("A99", "E_0609")
                    .with_bemerkung("Widerspruch"),
            },
        )
        .unwrap();
        if let LfAbmeldungEvent::AntwortGesendet {
            response_pid,
            accepted,
            ..
        } = &out.events[0]
        {
            assert!(!accepted);
            assert_eq!(response_pid.as_u32(), 55009);
        } else {
            panic!("expected AntwortGesendet");
        }
        let state = apply_all(state, &out.events);
        assert!(matches!(state, LfAbmeldungState::Rejected { .. }));
    }

    #[test]
    fn lf_abmeldung_wrong_pid_rejected() {
        let result = GpkeLfAbmeldungWorkflow::handle(
            &LfAbmeldungState::New,
            LfAbmeldungCommand::ReceiveAnkuendigung {
                pid: pid(55001),
                sender: mcod("9900357000004"),
                receiver: mcod("4012345000023"),
                location_id: malo("51238696781"),
                document_date: "20251001".to_owned(),
                process_date: "20260101".to_owned(),
                message_ref: mref("X"),
                vorgang: Box::new(crate::LfVorgangsdaten::default()),
                validation_passed: true,
                validation_errors: vec![],
            },
        );
        assert!(result.is_err());
    }

    #[test]
    fn timeout_in_beendet_is_noop() {
        let data = LfAbmeldungData {
            location_id: malo("51238696781"),
            sender: mcod("9900357000004"),
            receiver: mcod("4012345000023"),
            document_date: "20251001".to_owned(),
            process_date: "20260101".to_owned(),
            pruefidentifikator: pid(55007),
            vorgangsnummer: Some("NNV1234".to_owned()),
            transaktionsgrund: None,
            transaktionsgrund_ergaenzung: None,
            geraeteausbaudatum: None,
        };
        let state = LfAbmeldungState::Beendet(data);
        let dl_id = DeadlineId::new();
        let out = GpkeLfAbmeldungWorkflow::handle(
            &state,
            LfAbmeldungCommand::TimeoutExpired {
                deadline_id: dl_id,
                label: LF_ABMELDUNG_ANTWORT_WINDOW_LABEL.into(),
            },
        )
        .unwrap();
        assert!(out.events.is_empty());
    }

    #[test]
    fn the_sent_answer_states_its_code_and_tree_and_a_state_change_none() {
        let gesendet = LfAbmeldungEvent::AntwortGesendet {
            response_pid: Pruefidentifikator::new(55008).expect("valid PID"),
            accepted: false,
            antwort: crate::lf_antwort::LfAntwort::ablehnung("A10", "E_0609"),
        };
        assert_eq!(
            gesendet.antwort(),
            Some(Antwortcode::new("A10", Some("E_0609")))
        );
        assert_eq!(
            LfAbmeldungEvent::Rejected {
                reason: "AHB".into()
            }
            .antwort(),
            None
        );
    }

    /// Held while the LF's answer is owed (GPKE Teil 2 Kap. 2.5.2.2 Nr. 2).
    #[test]
    fn the_malo_is_occupied_only_while_the_lfs_answer_is_owed() {
        use mako_engine::workflow::OccupiesBusinessKey as _;
        let data = LfAbmeldungData {
            location_id: malo("51238696781"),
            sender: mcod("9900357000004"),
            receiver: mcod("4012345000023"),
            document_date: "20251001".to_owned(),
            process_date: "20260101".to_owned(),
            pruefidentifikator: pid(55007),
            vorgangsnummer: None,
            transaktionsgrund: None,
            transaktionsgrund_ergaenzung: None,
            geraeteausbaudatum: None,
        };
        for (state, occupied) in [
            (LfAbmeldungState::Eingegangen(data.clone()), true),
            (LfAbmeldungState::ValidationPassed(data.clone()), true),
            (
                LfAbmeldungState::FristAbgelaufen {
                    label: "x".to_owned(),
                    offen: Box::new(LfAbmeldungState::Eingegangen(data.clone())),
                },
                true,
            ),
            (LfAbmeldungState::New, false),
            (
                LfAbmeldungState::AntwortGesendet {
                    data: data.clone(),
                    response_pid: pid(55008),
                },
                false,
            ),
            (LfAbmeldungState::Beendet(data), false),
            (
                LfAbmeldungState::Rejected {
                    reason: "x".to_owned(),
                },
                false,
            ),
        ] {
            assert_eq!(state.occupies_business_key(), occupied, "{}", state.label());
        }
    }
}
