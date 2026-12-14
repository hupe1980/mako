//! GPKE Anfrage zur Beendigung der Zuordnung — NB-initiated Abmeldeanfrage.
//!
//! GPKE Teil 2: the Netzbetreiber asks the current Lieferant (LFA) to end the
//! Zuordnung of a Marktlokation (e.g. after a Netzbetreiberwechsel or when the
//! NB's records require the assignment to end). The LFA confirms (55011) or
//! rejects (55012). This mirrors the GeLi Gas Abmeldungsanfrage (44010–44012).
//!
//! This module implements **both ends** of the exchange, distinguished by which
//! command opens the process:
//!
//! - **NB initiator** — [`BeendigungZuordnungCommand::Anfragen`] renders the
//!   55010, registers the LFA's 09:00 window, and
//!   [`BeendigungZuordnungCommand::ReceiveAntwort`] takes the 55011/55012 back.
//! - **LFA responder** — [`BeendigungZuordnungCommand::ReceiveAnfrage`] takes
//!   the inbound 55010 and [`BeendigungZuordnungCommand::SendAntwort`] answers
//!   it.
//!
//! # Why the NB side matters
//!
//! The Anfrage is not optional courtesy. GPKE Teil 2 Kap. 2.1.2 SD Lieferbeginn
//! Nr. 1 **Prüfschritt 4** routes an Anmeldung on an already-assigned
//! Marktlokation to Prozessschritt 3, and `E_0623` Prüfschritte 20–50 read the
//! answer: a Widerspruch that is not `A30` refuses the Anmeldung with `A50`.
//! An NB that skips the Anfrage cannot reach that outcome at all — it confirms
//! every Lieferantenwechsel without consulting the incumbent.
//!
//! **Silence is a result, not a timeout.** „Verstreicht die Frist, ohne dass
//! eine Antwort beim NB eingeht, gilt dies als Bestätigung nach Fall a). Nach
//! Ablauf der Frist eingehende Antworten sind für den Fortlauf dieses Prozesses
//! unerheblich." So the 09:00 deadline **completes** the process rather than
//! failing it, and a late 55011/55012 is recorded and ignored.
//!
//! # Prüfidentifikatoren (UTILMD AHB Strom 2.1/2.2)
//!
//! ## Inbound (NB → LFA)
//!
//! | PID   | Process name (AHB)                            | Direction |
//! |-------|-----------------------------------------------|-----------|
//! | 55010 | Anfrage zur Beendigung der Zuordnung (NB→LFA) | NB → LFA  |
//!
//! ## Outbound (LFA → NB)
//!
//! | PID   | Process name (AHB)                            | Derived from   |
//! |-------|-----------------------------------------------|----------------|
//! | 55011 | Bestätigung Beendigung der Zuordnung (LFA→NB) | 55010 accepted |
//! | 55012 | Ablehnung Beendigung der Zuordnung (LFA→NB)   | 55010 rejected |
//!
//! # Regulatory basis
//!
//! - **BDEW GPKE Teil 2** — Beendigung der Zuordnung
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
use mako_fristen::antwort::ASSIGNMENT_TERMINATION_ANSWER_PIDS;

// ── PID set ───────────────────────────────────────────────────────────────────

/// Workflow name used for PID routing and `WorkflowId` construction.
pub const WORKFLOW_NAME: &str = "gpke-beendigung-zuordnung";

/// The Entscheidungsbaum the LFA answers from — `mako_pruefung::codes`
/// publishes its codes, and the tests hold the two in step.
pub const BEENDIGUNG_EBD: &str = "E_0624";

/// Inbound PIDs handled by [`GpkeBeendigungZuordnungWorkflow`].
///
/// | PID   | Process (AHB name)                            | AHB profile  |
/// |-------|-----------------------------------------------|--------------|
/// | 55010 | Anfrage zur Beendigung der Zuordnung (NB→LFA) | S2.1–S2.2 ✅ |
/// | 55011 | Bestätigung Beendigung der Zuordnung (LFA→NB) | S2.1–S2.2 ✅ |
/// | 55012 | Ablehnung Beendigung der Zuordnung (LFA→NB)   | S2.1–S2.2 ✅ |
///
/// 55011 / 55012 are registered because the **NB** sends the Anfrage and
/// has to take the answer back. Each answer resumes the originating NB inquiry.
pub const BEENDIGUNG_ZUORDNUNG_PIDS: &[u32] = &[
    ANFRAGE_PID,
    ASSIGNMENT_TERMINATION_ANSWER_PIDS.0,
    ASSIGNMENT_TERMINATION_ANSWER_PIDS.1,
];

/// The Anfrage the NB sends (NB → LFA).
pub const ANFRAGE_PID: u32 = 55_010;

/// The answers the LFA sends back (LFA → NB).
pub const ANTWORT_PIDS: &[u32] = &[
    ASSIGNMENT_TERMINATION_ANSWER_PIDS.0,
    ASSIGNMENT_TERMINATION_ANSWER_PIDS.1,
];

/// Deadline label for the **LFA's** answer window, as the NB tracks it —
/// 09:00 Uhr des 1. WT nach dem ÜT der Anmeldung (GPKE Teil 2 Kap. 2.1.2 Nr. 4).
///
/// Its own label, distinct from
/// [`BEENDIGUNG_ZUORDNUNG_ANTWORT_WINDOW_LABEL`]: that one is the LFA's clock on
/// its own obligation to answer, and expiry there means *this deployment* was
/// late. Expiry here means the counterparty was, which the Festlegung turns into
/// a Zustimmung rather than a failure — opposite consequences, so they must not
/// share a label.
pub const NB_ANFRAGE_WINDOW_LABEL: &str = "gpke-beendigung-zuordnung-lfa-antwort";

/// Deadline label for the Information über existierende Zuordnung (55036) the
/// NB owes the LFN — 07:00 Uhr des 1. WT nach dem ÜT der Anmeldung (GPKE Teil 2
/// Kap. 2.1.2 Nr. 2, S. 20).
///
/// It is owed exactly where this Anfrage is: Prüfschritt 4 sends the NB to Nr. 2
/// whenever the Marktlokation „zum Zuordnungsbeginn einem LF zugeordnet" is, and
/// Nr. 3 is „Parallel zu Nr. 2" (S. 19 f.). So the Anfrage carries the window,
/// and the Meldung's own door discharges it.
pub const MELDEPFLICHT_INFORMATION_LABEL: &str = "gpke-beendigung-zuordnung-meldepflicht-55036";

/// Deadline label for the Beendigung der Zuordnung (55037) the NB owes the LFA
/// — „unverzüglich nach dem ÜZ von Nr. 5, jedoch spätester ÜZ ist 12:00 Uhr
/// des 1. WT nach dem ÜT von Nr. 1" (Nr. 10, S. 22 f.). Owed once the LFA
/// released the old assignment.
pub const MELDEPFLICHT_BEENDIGUNG_LABEL: &str = "gpke-beendigung-zuordnung-meldepflicht-55037";

/// Exact NB inquiry a 55011 or 55012 answers.
#[must_use]
pub fn antwort_key(nb: &str, lfa: &str, reference: &str) -> String {
    format!("gpke-55010:{nb}:{lfa}:{reference}")
}

/// The LF's inbound inquiry stream on a combined-role deployment.
#[must_use]
pub fn lfa_key(malo: &str) -> String {
    format!("gpke-lfa-55010:{malo}")
}

/// The NB-side deadline label of the Meldepflicht `pid` this Anfrage carries.
#[must_use]
pub fn meldepflicht_label(pid: u32) -> Option<&'static str> {
    match pid {
        crate::zuordnungsmeldung::INFORMATION_PID => Some(MELDEPFLICHT_INFORMATION_LABEL),
        crate::zuordnungsmeldung::BEENDIGUNG_PID => Some(MELDEPFLICHT_BEENDIGUNG_LABEL),
        _ => None,
    }
}

/// Deadline label for the **business** answer window — 09:00 Uhr des 1. WT nach
/// dem ÜT (GPKE Teil 2 Kap. 2.1.2), resolved by `mako_fristen::antwort`.
///
/// Not the APERAK clock: that is 45 Minuten for a UTILMD (APERAK AHB 1.1
/// Kap. 2.4.1) and rides `mako_fristen::APERAK_STROM_WINDOW_LABEL`.
pub const BEENDIGUNG_ZUORDNUNG_ANTWORT_WINDOW_LABEL: &str =
    "gpke-beendigung-zuordnung-antwortfrist";

// ── Domain events ─────────────────────────────────────────────────────────────

/// Events emitted by the GPKE Beendigung-der-Zuordnung workflow.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "type", content = "data")]
pub enum BeendigungZuordnungEvent {
    /// PID 55010 Anfrage zur Beendigung der Zuordnung received.
    AnfrageErhalten {
        /// Marktlokation EIC code.
        location_id: MaLo,
        /// GLN of the sending NB.
        sender: MarktpartnerCode,
        /// GLN of the receiving LFA.
        receiver: MarktpartnerCode,
        /// EDIFACT document date (`YYYYMMDD`).
        document_date: String,
        /// Requested Zuordnungsende date (`YYYYMMDD`).
        process_date: String,
        /// EDIFACT message reference.
        message_ref: MessageRef,
        /// BDEW Prüfidentifikator (55010).
        pruefidentifikator: Pruefidentifikator,
        /// The inquiry reason echoed in SG4 STS+7 of either reply.
        transaktionsgrund: Option<String>,
        /// `SG4 IDE+24` DE 7402 — carried into the answer's `SG4 RFF+TN`.
        vorgangsnummer: Option<String>,
    },
    /// EDIFACT message passed profile validation.
    ValidationPassed {
        /// Reference of the validated message.
        message_ref: MessageRef,
    },
    /// Outbound response (55011 or 55012) dispatched to the NB.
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
    /// **NB side.** The Anfrage zur Beendigung der Zuordnung (55010) was
    /// rendered and queued for the LFA.
    AnfrageGesendet {
        /// Receipt cutoff for the LFA's answer.
        #[serde(with = "time::serde::rfc3339")]
        due_at: time::OffsetDateTime,
        /// The Prüfidentifikator the queued UTILMD carries (55010).
        pid: u32,
        /// Marktlokation or Tranche the Anfrage is about.
        location_id: MaLo,
        /// The NB.
        sender: MarktpartnerCode,
        /// The LFA being asked to release it.
        receiver: MarktpartnerCode,
        /// The Zuordnungsende requested — the Zuordnungsbeginn of the LFN's
        /// Anmeldung (SD Lieferbeginn Nr. 3).
        process_date: String,
        /// `SG4 IDE+24` of the outbound Anfrage.
        vorgangsnummer: String,
        /// The Anmeldung this Anfrage serves, so `processd` can resume the
        /// right decision when the answer lands.
        anmeldung_process_id: String,
        /// Original reference on the LFN application.
        anmeldung_vorgangsnummer: String,
        /// Whether the NB inquiry identifies a Tranche.
        tranche: bool,
        /// The Neulieferant named on the application.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        lfn_mp_id: Option<String>,
    },
    /// **NB side.** A Meldung this Anfrage carries the window of went out.
    MeldungGesendet {
        /// 55036 or 55037.
        pid: u32,
        /// Canonical UTILMD content committed to the outbox.
        payload: serde_json::Value,
    },
    /// **NB side.** A Meldepflicht's window closed with its Meldung owed and
    /// unsent.
    MeldepflichtVerstrichen {
        /// The window's label.
        label: Box<str>,
    },
    /// **NB side.** The LFA answered (55011 / 55012), or the 09:00 window
    /// lapsed and the Festlegung answered for it.
    LfaAntwortErhalten {
        /// 55011 or 55012; `None` when the window lapsed unanswered.
        response_pid: Option<Pruefidentifikator>,
        /// The `E_0624` Antwortcode, `None` on silence.
        antwortcode: Option<String>,
        /// `true` for a Zustimmung — including the one the Festlegung infers
        /// from silence („gilt dies als Bestätigung nach Fall a)").
        zustimmung: bool,
        /// „Hierbei übermittelt der LFA eine Begründung für den Widerspruch."
        grund: Option<String>,
        /// **Fall b** — the Zuordnungsende the LFA confirmed, when earlier than
        /// the one asked for.
        zuordnungsende: Option<String>,
        /// `true` when no answer arrived before the window closed.
        fristablauf: bool,
    },
}

impl EventPayload for BeendigungZuordnungEvent {
    fn event_type(&self) -> &'static str {
        match self {
            Self::AnfrageErhalten { .. } => "BeendigungZuordnungAnfrageErhalten",
            Self::ValidationPassed { .. } => "BeendigungZuordnungValidationPassed",
            Self::AntwortGesendet { .. } => "BeendigungZuordnungAntwortGesendet",
            Self::Beendet => "BeendigungZuordnungBeendet",
            Self::Rejected { .. } => "BeendigungZuordnungRejected",
            Self::DeadlineExpired { .. } => "BeendigungZuordnungDeadlineExpired",
            Self::AnfrageGesendet { .. } => "BeendigungZuordnungAnfrageGesendet",
            Self::LfaAntwortErhalten { .. } => "BeendigungZuordnungLfaAntwortErhalten",
            Self::MeldungGesendet { .. } => "BeendigungZuordnungMeldungGesendet",
            Self::MeldepflichtVerstrichen { .. } => "BeendigungZuordnungMeldepflichtVerstrichen",
        }
    }

    /// A `LfaAntwortErhalten` without a `response_pid` is the lapsed window
    /// the Festlegung answers for the LFA — no message arrived, so it states
    /// none.
    fn verlauf(&self) -> Option<Verlauf> {
        match self {
            Self::AnfrageErhalten {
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
            Self::AnfrageGesendet { pid, .. } => Some(Verlauf {
                richtung: Richtung::Ausgang,
                pid: Some(*pid),
                message_ref: None,
            }),
            Self::LfaAntwortErhalten { response_pid, .. } => response_pid.map(|p| Verlauf {
                richtung: Richtung::Eingang,
                pid: Some(p.as_u32()),
                message_ref: None,
            }),
            // The Meldung is its own process's message; this records only that
            // it went out.
            Self::Beendet
            | Self::DeadlineExpired { .. }
            | Self::MeldungGesendet { .. }
            | Self::MeldepflichtVerstrichen { .. } => None,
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

    /// The LFA answers from `E_0624` alone, so its code is stated with that
    /// tree. A lapsed window carries no message and states no answer, though
    /// the Festlegung counts it as a Zustimmung.
    fn antwort(&self) -> Option<Antwortcode> {
        match self {
            Self::AntwortGesendet { antwort, .. } => Some(antwort.antwortcode()),
            Self::LfaAntwortErhalten {
                response_pid: Some(_),
                antwortcode: Some(code),
                ..
            } => Some(Antwortcode::new(code.clone(), Some(BEENDIGUNG_EBD))),
            _ => None,
        }
    }
}

// ── Domain state ──────────────────────────────────────────────────────────────

/// Business data captured at `AnfrageErhalten` time.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct BeendigungZuordnungData {
    /// EIC/MaLo code.
    pub location_id: MaLo,
    /// GLN of the NB who initiated the request.
    pub sender: MarktpartnerCode,
    /// GLN of the affected LFA.
    pub receiver: MarktpartnerCode,
    /// EDIFACT document date (`YYYYMMDD`).
    pub document_date: String,
    /// Requested Zuordnungsende date (`YYYYMMDD`).
    pub process_date: String,
    /// BDEW Prüfidentifikator (55010).
    pub pruefidentifikator: Pruefidentifikator,
    /// The inbound inquiry reason for the LF reply (UTILMD AHB Strom 2.2, ch. 8.8, p. 160).
    pub transaktionsgrund: Option<String>,
    /// `SG4 IDE+24` DE 7402 of the **request**.
    ///
    /// Retained because the answer must carry it back in `SG4 RFF+TN`
    /// („Referenz Vorgangsnummer (aus Anfragenachricht)", Muss on every
    /// Antwortnachricht). It is never reused as the answer's own `IDE+24`.
    pub vorgangsnummer: Option<String>,
}

/// State of a GPKE Beendigung-der-Zuordnung process.
///
/// ```text
/// New → Eingegangen → ValidationPassed → AntwortGesendet → Beendet
///                                       ↘ Rejected
///     ↘ Rejected (failed validation)
/// ```
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "status", content = "data")]
#[derive(Default)]
pub enum BeendigungZuordnungState {
    /// No events yet.
    #[default]
    New,
    /// Anfrage received.
    Eingegangen(BeendigungZuordnungData),
    /// Validation passed; response not yet sent.
    ValidationPassed(BeendigungZuordnungData),
    /// Response dispatched; awaiting Zuordnungsende confirmation.
    AntwortGesendet {
        /// Data from the Anfrage.
        data: BeendigungZuordnungData,
        /// Response PID sent (55011 or 55012).
        response_pid: Pruefidentifikator,
    },
    /// Zuordnung ended.
    Beendet(BeendigungZuordnungData),
    /// Process rejected.
    Rejected {
        /// Human-readable reason.
        reason: String,
    },
    /// **NB side.** The Anfrage is out and the LFA's 09:00 window is running.
    AnfrageGesendet {
        /// The cutoff registered with the deadline store.
        #[serde(with = "time::serde::rfc3339")]
        due_at: time::OffsetDateTime,
        /// What went out.
        data: BeendigungZuordnungData,
        /// The Anmeldung this Anfrage serves.
        anmeldung_process_id: String,
        /// The Meldepflichten this Anfrage carries.
        #[serde(default)]
        meldepflichten: Meldepflichten,
    },
    /// **NB side.** Terminal: the LFA answered, or the window lapsed and the
    /// Festlegung answered for it.
    LfaAntwort {
        /// What went out.
        data: BeendigungZuordnungData,
        /// The Anmeldung this Anfrage serves.
        anmeldung_process_id: String,
        /// `true` for a Zustimmung, silence included.
        zustimmung: bool,
        /// The `E_0624` code, `None` on silence.
        antwortcode: Option<String>,
        /// DTM+93 of the incumbent's release.
        #[serde(default)]
        zuordnungsende: Option<String>,
        /// The Meldepflichten this Anfrage carries.
        #[serde(default)]
        meldepflichten: Meldepflichten,
    },
    /// A window lapsed while the process still waited in `offen`, and no
    /// Festlegung gives that lapse an outcome.
    ///
    /// GPKE Teil 2 Kap. 2.1.2 gives the LFA's answer window and no consequence of the LFA missing it; the fiction „gilt dies als Bestätigung" governs the NB's waiting, not the LFA's lapse. The lapse is a Frist breach for the operator to act on,
    /// not a rejection: every command `offen` accepts is still accepted — a
    /// late answer is still an answer — and the next event moves the process
    /// on from `offen`.
    FristAbgelaufen {
        /// Label of the lapsed window.
        label: String,
        /// The state the process was waiting in.
        offen: Box<BeendigungZuordnungState>,
    },
}

/// The Meldepflichten of the SD Lieferbeginn the NB-side Anfrage carries: who
/// the LFN is, and which Meldungen have gone out.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Meldepflichten {
    /// Original reference on the LFN application.
    pub anmeldung_vorgangsnummer: String,
    /// Whether the NB inquiry identifies a Tranche.
    pub tranche: bool,
    /// The Neulieferant, when the Anfrage named it.
    pub lfn_mp_id: Option<String>,
    /// The Prüfidentifikatoren of the Meldungen sent.
    pub gesendet: std::collections::BTreeMap<u32, serde_json::Value>,
}

impl BeendigungZuordnungState {
    /// Whether the Meldung `pid` is owed and unsent in this state.
    ///
    /// 55036 is owed from the Anfrage on — the two share their condition
    /// (Prüfschritt 4, S. 19 f.). 55037 is owed once the LFA released the
    /// Marktlokation, silence included (GPKE Teil 2, chapter 2.1.2, pp. 21–24).
    #[must_use]
    pub fn meldung_offen(&self, pid: u32) -> bool {
        let (m, freigegeben) = match self {
            Self::AnfrageGesendet { meldepflichten, .. } => (meldepflichten, false),
            Self::LfaAntwort {
                meldepflichten,
                zustimmung,
                ..
            } => (meldepflichten, *zustimmung),
            _ => return false,
        };
        if m.gesendet.contains_key(&pid) {
            return false;
        }
        match pid {
            crate::zuordnungsmeldung::INFORMATION_PID => true,
            crate::zuordnungsmeldung::BEENDIGUNG_PID => freigegeben,
            _ => false,
        }
    }
}

/// Whether a Beendigung der Zuordnung still holds its Marktlokation against a new one.
///
/// Live while the answer is owed or the accepted Vorgang awaits its
/// Beendigung; settled once refused or ended. A settled process must not
/// take the next 55010 for the same Marktlokation — its receive command
/// refuses anything but `New`.
impl mako_engine::workflow::OccupiesBusinessKey for BeendigungZuordnungState {
    fn occupies_business_key(&self) -> bool {
        match self {
            // A lapsed window leaves the Vorgang open.
            Self::FristAbgelaufen { offen, .. } => offen.occupies_business_key(),
            // NB side: the Anfrage is out, or the LFA's answer is being
            // carried to the Anmeldung.
            Self::AnfrageGesendet { .. } | Self::LfaAntwort { .. } => true,
            Self::Eingegangen(_) | Self::ValidationPassed(_) | Self::AntwortGesendet { .. } => true,
            Self::New | Self::Beendet(_) | Self::Rejected { .. } => false,
        }
    }
}

impl BeendigungZuordnungState {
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
            Self::AnfrageGesendet { .. } => "AnfrageGesendet",
            Self::LfaAntwort { .. } => "LfaAntwort",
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

    /// Return `Some(&BeendigungZuordnungData)` if the process has been initiated.
    #[must_use]
    pub fn data(&self) -> Option<&BeendigungZuordnungData> {
        match self {
            Self::FristAbgelaufen { offen, .. } => offen.data(),
            Self::Eingegangen(d) | Self::ValidationPassed(d) | Self::Beendet(d) => Some(d),
            Self::AntwortGesendet { data, .. }
            | Self::AnfrageGesendet { data, .. }
            | Self::LfaAntwort { data, .. } => Some(data),
            Self::New | Self::Rejected { .. } => None,
        }
    }
}

// ── Domain commands ───────────────────────────────────────────────────────────

/// Commands for the GPKE Beendigung-der-Zuordnung workflow.
#[derive(Clone)]
#[cfg_attr(feature = "testing", derive(serde::Serialize, serde::Deserialize))]
pub enum BeendigungZuordnungCommand {
    /// Inbound UTILMD PID 55010 Anfrage received from the AS4 layer.
    ReceiveAnfrage {
        /// BDEW Prüfidentifikator (55010).
        pid: Pruefidentifikator,
        /// GLN of the NB.
        sender: MarktpartnerCode,
        /// GLN of the LFA.
        receiver: MarktpartnerCode,
        /// Marktlokation EIC code.
        location_id: MaLo,
        /// EDIFACT document date (`YYYYMMDD`).
        document_date: String,
        /// Requested Zuordnungsende date (`YYYYMMDD`).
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
    /// Send the outbound UTILMD response (55011 = Bestätigung, 55012 = Ablehnung).
    ///
    /// The LFA answers by **09:00 Uhr des 1. WT nach dem ÜT** — GPKE Teil 2
    /// Kap. 2.1.2 SD Lieferbeginn Prozessschritt 4, resolved by
    /// `mako_fristen::antwort` (trigger PID 55010). It is a clock time on a
    /// Werktag, not a 24-hour duration.
    SendAntwort {
        /// The resolved answer: Antwortcode, its EBD, and the Cluster that
        /// selects the response PID.
        antwort: crate::lf_antwort::LfAntwort,
    },
    /// **NB side.** Render and queue the Anfrage zur Beendigung der Zuordnung
    /// (55010) and start the LFA's 09:00 window.
    ///
    /// GPKE Teil 2 Kap. 2.1.2 Nr. 3, „parallel zu Nr. 2". Issued by `processd`
    /// when `mako_pruefung` answers
    /// `NbEntscheidung::AnfrageErforderlich` — `mako-gpke` is a transport-layer
    /// crate and does not depend on `mako-pruefung`, so the link is a name.
    Anfragen {
        /// The NB's own MP-ID.
        sender: MarktpartnerCode,
        /// The LFA to ask.
        receiver: MarktpartnerCode,
        /// Marktlokations-ID, or the MaLo-ID of the Tranche.
        location_id: MaLo,
        /// Berlin receipt day of the original Anmeldung.
        uet_lieferanmeldung: time::Date,
        /// The deadline resolved from the original application receipt.
        due_at: time::OffsetDateTime,
        /// The reason for the Anmeldung on SG4 STS+7.
        transaktionsgrund: String,
        /// The object of this inquiry on SG4 STS+7.
        ergaenzung: String,
        /// The Zuordnungsende to request, `YYYYMMDD`.
        process_date: String,
        /// `SG4 IDE+24` of the outbound Anfrage.
        vorgangsnummer: String,
        /// The Anmeldung this Anfrage serves.
        anmeldung_process_id: String,
        /// Original reference on the LFN application.
        anmeldung_vorgangsnummer: String,
        /// The Letztverbraucher, `SG12 NAD+Z09` („Kundenname aus Anmeldung
        /// Lieferant neu", UTILMD AHB Strom Bedingung `[279]`/`[572]`) — Muss
        /// on a verbrauchende oder ruhende Marktlokation.
        kunde_name: Option<String>,
        /// SG12 NAD DE 3045 from the same customer as the name.
        kunde_namensformat: Option<String>,
        /// The Neulieferant, `SG12 NAD+VY` (Bedingung `[567]`).
        lfn_mp_id: Option<String>,
    },
    /// **NB side.** The LFA answered the Anfrage (55011 / 55012).
    ReceiveAntwort {
        /// Receipt at the grid operator.
        received_at: time::OffsetDateTime,
        /// 55011 or 55012.
        response_pid: Pruefidentifikator,
        /// The `E_0624` Antwortcode.
        antwortcode: String,
        /// `true` when the code sits in the Zustimmung cluster.
        zustimmung: bool,
        /// The Begründung a Widerspruch carries.
        grund: Option<String>,
        /// **Fall b** — the Zuordnungsende the LFA confirmed instead.
        zuordnungsende: Option<String>,
    },
    /// **NB side.** The LFA's 09:00 window lapsed unanswered.
    ///
    /// Not a failure: „Verstreicht die Frist, ohne dass eine Antwort beim NB
    /// eingeht, gilt dies als Bestätigung nach Fall a). Nach Ablauf der Frist
    /// eingehende Antworten sind für den Fortlauf dieses Prozesses
    /// unerheblich." The Festlegung supplies the answer.
    AntwortfristAbgelaufen,
    /// Record that the Zuordnung has ended.
    BeendenBestaetigen,
    /// Queue a notice and close its own dispatch window in one append.
    SendeMeldung(Box<crate::zuordnungsmeldung::ZuordnungsmeldungCommand>),
    /// **NB side.** A Meldepflicht window fired.
    MeldepflichtVerstrichen {
        /// The window's label.
        label: Box<str>,
    },
    /// A registered deadline fired; close the process.
    TimeoutExpired {
        /// Unique deadline ID.
        deadline_id: DeadlineId,
        /// Deadline label.
        label: Box<str>,
    },
}

impl CommandPayload for BeendigungZuordnungCommand {}

// ── Workflow ──────────────────────────────────────────────────────────────────

/// GPKE Anfrage-zur-Beendigung-der-Zuordnung workflow (55010 inbound, 55011/55012
/// outbound).
pub struct GpkeBeendigungZuordnungWorkflow;

/// Is the Meldepflicht window `label` still open — its Meldung owed and unsent?
fn meldepflicht_offen(label: &str, state: &BeendigungZuordnungState) -> bool {
    let pid = if label == MELDEPFLICHT_INFORMATION_LABEL {
        crate::zuordnungsmeldung::INFORMATION_PID
    } else if label == MELDEPFLICHT_BEENDIGUNG_LABEL {
        crate::zuordnungsmeldung::BEENDIGUNG_PID
    } else {
        return false;
    };
    state.meldung_offen(pid)
}

/// Is the LFA's own answer window still open — the answer owed
/// (`Eingegangen`, `ValidationPassed`) and not yet lapsed?
fn answer_owed(state: &BeendigungZuordnungState) -> bool {
    matches!(
        state,
        BeendigungZuordnungState::Eingegangen(_) | BeendigungZuordnungState::ValidationPassed(_)
    )
}

fn sende_meldung(
    state: &BeendigungZuordnungState,
    nachricht: crate::zuordnungsmeldung::ZuordnungsmeldungCommand,
) -> Result<WorkflowOutput<BeendigungZuordnungEvent>, WorkflowError> {
    use crate::zuordnungsmeldung::{
        GpkeZuordnungsmeldungWorkflow, LOC_MARKTLOKATION, LOC_TRANCHE, ZuordnungsmeldungCommand,
        ZuordnungsmeldungState,
    };
    let ZuordnungsmeldungCommand::Senden {
        meldung,
        location_id,
        sender,
        receiver,
        beteiligte,
        lokationstyp,
        referenz_vorgangsnummer,
        ..
    } = &nachricht
    else {
        return Err(WorkflowError::rejected("an outbound notice is required"));
    };
    let (d, pflicht, parent) = match state {
        BeendigungZuordnungState::AnfrageGesendet {
            data,
            meldepflichten,
            anmeldung_process_id,
            ..
        }
        | BeendigungZuordnungState::LfaAntwort {
            data,
            meldepflichten,
            anmeldung_process_id,
            ..
        } => (data, meldepflichten, anmeldung_process_id),
        _ => {
            return Err(WorkflowError::rejected(
                "no NB Abmeldeanfrage for this notice",
            ));
        }
    };
    let pid = meldung.pid();
    let recipient = match pid {
        55_036 => pflicht.lfn_mp_id.as_deref(),
        55_037 => Some(d.receiver.as_str()),
        _ => None,
    };
    if location_id != &d.location_id || sender != &d.sender || recipient != Some(receiver.as_str())
    {
        return Err(WorkflowError::rejected(
            "notice does not match the originating assignment and parties",
        ));
    }
    let expected_location = if pflicht.tranche {
        LOC_TRANCHE
    } else {
        LOC_MARKTLOKATION
    };
    if lokationstyp.as_deref().unwrap_or(LOC_MARKTLOKATION) != expected_location {
        return Err(WorkflowError::rejected(
            "notice location kind differs from the originating inquiry",
        ));
    }
    if pid == 55_036
        && (pflicht.anmeldung_vorgangsnummer.trim().is_empty()
            || referenz_vorgangsnummer.as_deref()
                != Some(pflicht.anmeldung_vorgangsnummer.as_str()))
    {
        return Err(WorkflowError::rejected(
            "the Information must reference the originating Anmeldung",
        ));
    }
    if pid == 55_036 && beteiligte.as_slice() != std::slice::from_ref(&d.receiver) {
        return Err(WorkflowError::rejected(
            "the Information must name the incumbent on this inquiry",
        ));
    }
    let mut notice =
        GpkeZuordnungsmeldungWorkflow::handle(&ZuordnungsmeldungState::New, nachricht)?;
    let [message] = notice.outbox.as_mut_slice() else {
        return Err(WorkflowError::rejected(
            "an inquiry notice must queue one UTILMD",
        ));
    };
    if pid == 55_037 {
        message.payload["anmeldung_process_id"] = serde_json::Value::String(parent.clone());
    }
    if let Some(committed) = pflicht.gesendet.get(&pid) {
        return if committed == &message.payload {
            Ok(Vec::new().into())
        } else {
            Err(WorkflowError::rejected(
                "a different notice is already queued for this duty",
            ))
        };
    }
    if !state.meldung_offen(pid) {
        return Err(WorkflowError::rejected(
            "this process does not owe the notice",
        ));
    }
    Ok(WorkflowOutput::with_outbox(
        vec![BeendigungZuordnungEvent::MeldungGesendet {
            pid,
            payload: message.payload.clone(),
        }],
        notice.outbox,
    ))
}

impl Workflow for GpkeBeendigungZuordnungWorkflow {
    type State = BeendigungZuordnungState;
    type Event = BeendigungZuordnungEvent;
    type Command = BeendigungZuordnungCommand;

    const DEADLINE_LABELS: &'static [&'static str] = &[
        BEENDIGUNG_ZUORDNUNG_ANTWORT_WINDOW_LABEL,
        NB_ANFRAGE_WINDOW_LABEL,
        MELDEPFLICHT_INFORMATION_LABEL,
        MELDEPFLICHT_BEENDIGUNG_LABEL,
    ];

    fn on_deadline(deadline: &Deadline, state: &Self::State) -> Option<Self::Command> {
        match (deadline.label(), state) {
            (BEENDIGUNG_ZUORDNUNG_ANTWORT_WINDOW_LABEL, _) if answer_owed(state) => {
                Some(BeendigungZuordnungCommand::TimeoutExpired {
                    deadline_id: deadline.deadline_id(),
                    label: deadline.label().into(),
                })
            }
            // The **NB's** window on the LFA. „Verstreicht die Frist, ohne dass
            // eine Antwort beim NB eingeht, gilt dies als Bestätigung nach
            // Fall a)" — so this closes the process with a Zustimmung the
            // Festlegung supplies, and must not take the `TimeoutExpired` arm,
            // which records a Frist breach.
            (NB_ANFRAGE_WINDOW_LABEL, BeendigungZuordnungState::AnfrageGesendet { .. }) => {
                Some(BeendigungZuordnungCommand::AntwortfristAbgelaufen)
            }
            (label @ (MELDEPFLICHT_INFORMATION_LABEL | MELDEPFLICHT_BEENDIGUNG_LABEL), _)
                if meldepflicht_offen(label, state) =>
            {
                Some(BeendigungZuordnungCommand::MeldepflichtVerstrichen {
                    label: label.into(),
                })
            }
            _ => None,
        }
    }

    fn apply(state: Self::State, event: &Self::Event) -> Self::State {
        // A lapsed window leaves the process waiting where it was; the next
        // event moves it on from there.
        let state = match state {
            BeendigungZuordnungState::FristAbgelaufen { offen, .. } => *offen,
            other => other,
        };
        match event {
            BeendigungZuordnungEvent::AnfrageErhalten {
                location_id,
                sender,
                receiver,
                document_date,
                process_date,
                pruefidentifikator,
                transaktionsgrund,
                vorgangsnummer,
                ..
            } => BeendigungZuordnungState::Eingegangen(BeendigungZuordnungData {
                location_id: location_id.clone(),
                sender: sender.clone(),
                receiver: receiver.clone(),
                document_date: document_date.clone(),
                process_date: process_date.clone(),
                pruefidentifikator: *pruefidentifikator,
                transaktionsgrund: transaktionsgrund.clone(),
                vorgangsnummer: vorgangsnummer.clone(),
            }),
            BeendigungZuordnungEvent::ValidationPassed { .. } => match state {
                BeendigungZuordnungState::Eingegangen(data) => {
                    BeendigungZuordnungState::ValidationPassed(data)
                }
                other => other,
            },
            BeendigungZuordnungEvent::AntwortGesendet {
                accepted,
                response_pid,
                ..
            } => {
                if *accepted {
                    match state {
                        BeendigungZuordnungState::ValidationPassed(data) => {
                            BeendigungZuordnungState::AntwortGesendet {
                                response_pid: *response_pid,
                                data,
                            }
                        }
                        other => other,
                    }
                } else {
                    BeendigungZuordnungState::Rejected {
                        reason: "Anfrage abgelehnt".to_owned(),
                    }
                }
            }
            BeendigungZuordnungEvent::Beendet => match state {
                BeendigungZuordnungState::AntwortGesendet { data, .. } => {
                    BeendigungZuordnungState::Beendet(data)
                }
                other => other,
            },
            BeendigungZuordnungEvent::AnfrageGesendet {
                due_at,
                location_id,
                sender,
                receiver,
                process_date,
                vorgangsnummer,
                anmeldung_process_id,
                anmeldung_vorgangsnummer,
                tranche,
                lfn_mp_id,
                ..
            } => BeendigungZuordnungState::AnfrageGesendet {
                due_at: *due_at,
                data: BeendigungZuordnungData {
                    location_id: location_id.clone(),
                    sender: sender.clone(),
                    receiver: receiver.clone(),
                    document_date: process_date.clone(),
                    process_date: process_date.clone(),
                    pruefidentifikator: Pruefidentifikator::new(ANFRAGE_PID)
                        .unwrap_or_else(|_| unreachable!("55010 is a valid Prüfidentifikator")),
                    transaktionsgrund: None,
                    vorgangsnummer: Some(vorgangsnummer.clone()),
                },
                anmeldung_process_id: anmeldung_process_id.clone(),
                meldepflichten: Meldepflichten {
                    tranche: *tranche,
                    anmeldung_vorgangsnummer: anmeldung_vorgangsnummer.clone(),
                    lfn_mp_id: lfn_mp_id.clone(),
                    gesendet: std::collections::BTreeMap::new(),
                },
            },
            BeendigungZuordnungEvent::LfaAntwortErhalten {
                zustimmung,
                antwortcode,
                zuordnungsende,
                ..
            } => match state {
                BeendigungZuordnungState::AnfrageGesendet {
                    data,
                    anmeldung_process_id,
                    meldepflichten,
                    ..
                } => BeendigungZuordnungState::LfaAntwort {
                    data,
                    anmeldung_process_id,
                    zustimmung: *zustimmung,
                    antwortcode: antwortcode.clone(),
                    zuordnungsende: zuordnungsende.clone(),
                    meldepflichten,
                },
                other => other,
            },
            BeendigungZuordnungEvent::MeldungGesendet { pid, payload } => match state {
                BeendigungZuordnungState::AnfrageGesendet {
                    due_at,
                    data,
                    anmeldung_process_id,
                    mut meldepflichten,
                } => {
                    meldepflichten.gesendet.insert(*pid, payload.clone());
                    BeendigungZuordnungState::AnfrageGesendet {
                        due_at,
                        data,
                        anmeldung_process_id,
                        meldepflichten,
                    }
                }
                BeendigungZuordnungState::LfaAntwort {
                    data,
                    anmeldung_process_id,
                    zustimmung,
                    antwortcode,
                    zuordnungsende,
                    mut meldepflichten,
                } => {
                    meldepflichten.gesendet.insert(*pid, payload.clone());
                    BeendigungZuordnungState::LfaAntwort {
                        data,
                        anmeldung_process_id,
                        zustimmung,
                        antwortcode,
                        zuordnungsende,
                        meldepflichten,
                    }
                }
                other => other,
            },
            BeendigungZuordnungEvent::MeldepflichtVerstrichen { .. } => state,
            BeendigungZuordnungEvent::Rejected { reason } => BeendigungZuordnungState::Rejected {
                reason: reason.clone(),
            },
            BeendigungZuordnungEvent::DeadlineExpired { label, .. } => {
                if answer_owed(&state) {
                    BeendigungZuordnungState::FristAbgelaufen {
                        label: label.to_string(),
                        offen: Box::new(state),
                    }
                } else {
                    state
                }
            }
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
            BeendigungZuordnungCommand::ReceiveAnfrage {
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
                if !matches!(state, BeendigungZuordnungState::New) {
                    return Err(WorkflowError::invalid_state("New", state.label()));
                }
                if !BEENDIGUNG_ZUORDNUNG_PIDS.contains(&pid.as_u32()) {
                    return Err(WorkflowError::rejected(format!(
                        "expected Anfrage zur Beendigung der Zuordnung PID (55010), got {pid}",
                    )));
                }
                let sender_mp_id = sender.clone();
                let receiver_gln = receiver.clone();
                let notify_malo = location_id.clone();
                let notify_termin = process_date.clone();

                let mut events = vec![BeendigungZuordnungEvent::AnfrageErhalten {
                    location_id,
                    sender,
                    receiver,
                    document_date,
                    process_date,
                    message_ref: message_ref.clone(),
                    pruefidentifikator: pid,
                    transaktionsgrund: vorgang.transaktionsgrund.clone(),
                    vorgangsnummer: vorgang.vorgangsnummer.clone(),
                }];
                if validation_passed {
                    events.push(BeendigungZuordnungEvent::ValidationPassed {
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
                    events.push(BeendigungZuordnungEvent::Rejected {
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

            BeendigungZuordnungCommand::SendAntwort { antwort } => {
                let data = match state {
                    BeendigungZuordnungState::ValidationPassed(d) => d,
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
                let response_code: u32 = if accepted {
                    ASSIGNMENT_TERMINATION_ANSWER_PIDS.0
                } else {
                    ASSIGNMENT_TERMINATION_ANSWER_PIDS.1
                };
                let response_pid = Pruefidentifikator::new(response_code)
                    .map_err(|e| WorkflowError::rejected(e.clone()))?;

                // UTILMD AHB Strom 2.2 ch. 8.8, pp. 159–162. Both replies echo
                // the reason and reference. Only the confirmation carries DTM+93.
                let reason = data
                    .transaktionsgrund
                    .as_deref()
                    .filter(|r| matches!(*r, "E01" | "E03"))
                    .ok_or_else(|| {
                        WorkflowError::rejected("55010 requires an E01 or E03 transaction reason")
                    })?;
                let reference = data
                    .vorgangsnummer
                    .as_deref()
                    .filter(|r| !r.trim().is_empty())
                    .ok_or_else(|| {
                        WorkflowError::rejected("55010 requires a transaction reference")
                    })?;
                let payload = mako_engine::payload::UtilmdPayload {
                    pid: response_code,
                    sender: data.receiver.as_str().to_owned(),
                    receiver: Some(data.sender.as_str().to_owned()),
                    document_code: Some("E02".into()),
                    process_date: accepted.then(|| {
                        antwort
                            .termin
                            .as_deref()
                            .unwrap_or(&data.process_date)
                            .to_owned()
                    }),
                    transaktionsgrund: Some(reason.to_owned()),
                    referenz_vorgangsnummer: Some(reference.to_owned()),
                    antwort_code: Some(antwort.antwort_code.clone()),
                    antwort_codeliste: antwort.ebd.clone(),
                    bemerkung: antwort.bemerkung.clone(),
                    ..Default::default()
                };
                let outbox =
                    vec![PendingOutbox::typed(data.sender.as_str(), &payload).caused_by(0)];
                Ok(WorkflowOutput::with_outbox(
                    vec![BeendigungZuordnungEvent::AntwortGesendet {
                        response_pid,
                        accepted,
                        antwort,
                    }],
                    outbox,
                ))
            }

            BeendigungZuordnungCommand::Anfragen {
                sender,
                receiver,
                location_id,
                uet_lieferanmeldung,
                due_at,
                transaktionsgrund,
                ergaenzung,
                process_date,
                vorgangsnummer,
                anmeldung_process_id,
                anmeldung_vorgangsnummer,
                kunde_name,
                kunde_namensformat,
                lfn_mp_id,
            } => {
                if !matches!(state, BeendigungZuordnungState::New) {
                    return Err(WorkflowError::invalid_state("New", state.label()));
                }
                if anmeldung_vorgangsnummer.trim().is_empty()
                    || lfn_mp_id.as_deref().is_none_or(|id| id.trim().is_empty())
                {
                    return Err(WorkflowError::rejected(
                        "the inquiry requires the incoming LF and its original Anmeldung reference",
                    ));
                }
                if process_date.trim().is_empty() {
                    return Err(WorkflowError::rejected(
                        "the Anfrage zur Beendigung der Zuordnung names the Zuordnungsende it \
                         asks for (SG4 DTM+93); UTILMD AHB Strom marks it Muss on 55010"
                            .to_owned(),
                    ));
                }
                // `SG5 LOC+Z21` when the Vorgang is about a Tranche. Both carry
                // a MaLo-ID, so the qualifier is the only thing that says which
                // object the LFA is being asked to release.
                // `SG12 NAD+Z09` „Kunde des LF" — Muss on a verbrauchende oder
                // ruhende Marktlokation (UTILMD AHB Strom Bedingung [279]),
                // „Kundenname aus Anmeldung Lieferant neu" ([572]). It is how
                // the LFA tells an Einzug from a Wechsel, which `E_0624`
                // Prüfschritt 30 branches on. `SG12 NAD+VY` — the Neulieferant
                // (Bedingung [567]).
                // UTILMD AHB Strom 2.2 (29 June 2026), chapter 8.8, pp. 160–162, condition [192].
                let grund_ok = match transaktionsgrund.as_str() {
                    "E03" => crate::nb_lieferende::ERGAENZUNGEN.contains(&ergaenzung.as_str()),
                    "E01" => matches!(ergaenzung.as_str(), "ZW4" | "ZAP"),
                    _ => false,
                };
                if !grund_ok {
                    return Err(WorkflowError::rejected(
                        "invalid transaction reason or location kind for 55010",
                    ));
                }
                // UTILMD AHB Strom 2.2 (29 June 2026), chapter 8.8, p. 162, [279]/[572].
                let (kunde_name, kunde_namensformat) = if matches!(
                    ergaenzung.as_str(),
                    "ZW4" | "ZAP"
                ) {
                    if kunde_name.as_deref().is_none_or(|s| s.trim().is_empty())
                        || !matches!(kunde_namensformat.as_deref(), Some("Z01" | "Z02"))
                    {
                        return Err(WorkflowError::rejected(
                            "the inquiry requires the original customer name and its Z01 or Z02 format",
                        ));
                    }
                    (kunde_name, kunde_namensformat)
                } else {
                    (None, None)
                };
                let lokationstyp = crate::nb_lieferende::lokationstyp(&ergaenzung);
                let tranche = lokationstyp == crate::zuordnungsmeldung::LOC_TRANCHE;
                let lfn_fuer_meldung = lfn_mp_id.clone().filter(|m| !m.is_empty());
                let payload = mako_engine::payload::UtilmdPayload {
                    pid: ANFRAGE_PID,
                    sender: sender.as_str().to_owned(),
                    receiver: Some(receiver.as_str().to_owned()),
                    malo: Some(location_id.as_str().to_owned()),
                    process_date: Some(process_date.clone()),
                    vorgangsnummer: Some(vorgangsnummer.clone()),
                    document_code: Some("E02".to_owned()),
                    lokationstyp: Some(lokationstyp.to_owned()),
                    uet_lieferanmeldung: Some(uet_lieferanmeldung.to_string()),
                    transaktionsgrund: Some(transaktionsgrund),
                    transaktionsgrund_ergaenzung: Some(ergaenzung),
                    kunde_name,
                    kunde_namensformat,
                    beteiligte_marktpartner: lfn_mp_id
                        .filter(|m| !m.is_empty())
                        .into_iter()
                        .collect(),
                    ..Default::default()
                };
                let outbox = vec![PendingOutbox::typed(receiver.as_str(), &payload)];
                Ok(WorkflowOutput::with_outbox(
                    vec![BeendigungZuordnungEvent::AnfrageGesendet {
                        due_at,
                        pid: ANFRAGE_PID,
                        location_id,
                        sender,
                        receiver,
                        process_date,
                        vorgangsnummer,
                        anmeldung_process_id,
                        lfn_mp_id: lfn_fuer_meldung,
                        anmeldung_vorgangsnummer,
                        tranche,
                    }],
                    outbox,
                ))
            }

            BeendigungZuordnungCommand::ReceiveAntwort {
                received_at,
                response_pid,
                antwortcode,
                zustimmung,
                grund,
                zuordnungsende,
            } => {
                let BeendigungZuordnungState::AnfrageGesendet {
                    due_at,
                    data,
                    anmeldung_process_id,
                    ..
                } = state
                else {
                    // „Nach Ablauf der Frist eingehende Antworten sind für den
                    // Fortlauf dieses Prozesses unerheblich" — a late answer is
                    // recorded by the ingest layer and changes nothing here.
                    return Err(WorkflowError::invalid_state(
                        "AnfrageGesendet",
                        state.label(),
                    ));
                };
                if !ANTWORT_PIDS.contains(&response_pid.as_u32()) {
                    return Err(WorkflowError::rejected(format!(
                        "expected an Antwort auf die Anfrage zur Beendigung der Zuordnung \
                         ({ANTWORT_PIDS:?}), got {response_pid}",
                    )));
                }
                // GPKE Teil 2 Kap. 2.1.2 Nr. 4, S. 22: receipt decides even if the timer worker is delayed.
                if received_at > *due_at {
                    return Self::handle(state, BeendigungZuordnungCommand::AntwortfristAbgelaufen);
                }
                Ok(WorkflowOutput::with_outbox(
                    vec![BeendigungZuordnungEvent::LfaAntwortErhalten {
                        response_pid: Some(response_pid),
                        antwortcode: Some(antwortcode.clone()),
                        zustimmung,
                        grund: grund.clone(),
                        zuordnungsende: zuordnungsende.clone(),
                        fristablauf: false,
                    }],
                    vec![lfa_antwort_notification(
                        data,
                        anmeldung_process_id,
                        Some(&antwortcode),
                        zustimmung,
                        grund.as_deref(),
                        zuordnungsende.as_deref(),
                        false,
                    )],
                ))
            }

            BeendigungZuordnungCommand::AntwortfristAbgelaufen => {
                let BeendigungZuordnungState::AnfrageGesendet {
                    data,
                    anmeldung_process_id,
                    ..
                } = state
                else {
                    // Already answered — the scheduler and the inbound message
                    // raced, and the answer won.
                    return Ok(vec![].into());
                };
                Ok(WorkflowOutput::with_outbox(
                    vec![BeendigungZuordnungEvent::LfaAntwortErhalten {
                        response_pid: None,
                        antwortcode: None,
                        // „gilt dies als Bestätigung nach Fall a)" — the
                        // Festlegung answers for the LFA, so silence is a
                        // Zustimmung and not an unanswered question.
                        zustimmung: true,
                        grund: None,
                        zuordnungsende: None,
                        fristablauf: true,
                    }],
                    vec![lfa_antwort_notification(
                        data,
                        anmeldung_process_id,
                        None,
                        true,
                        None,
                        None,
                        true,
                    )],
                ))
            }

            BeendigungZuordnungCommand::SendeMeldung(nachricht) => sende_meldung(state, *nachricht),

            BeendigungZuordnungCommand::MeldepflichtVerstrichen { label } => {
                if !meldepflicht_offen(&label, state) {
                    return Ok(vec![].into());
                }
                Ok(vec![BeendigungZuordnungEvent::MeldepflichtVerstrichen { label }].into())
            }

            BeendigungZuordnungCommand::BeendenBestaetigen => {
                if !matches!(state, BeendigungZuordnungState::AntwortGesendet { .. }) {
                    return Err(WorkflowError::invalid_state(
                        "AntwortGesendet",
                        state.label(),
                    ));
                }
                Ok(vec![BeendigungZuordnungEvent::Beendet].into())
            }

            BeendigungZuordnungCommand::TimeoutExpired { deadline_id, label } => {
                if &*label != BEENDIGUNG_ZUORDNUNG_ANTWORT_WINDOW_LABEL || !answer_owed(lapsed) {
                    return Ok(vec![].into());
                }
                Ok(vec![BeendigungZuordnungEvent::DeadlineExpired { deadline_id, label }].into())
            }
        }
    }
}

// ── Tests ─────────────────────────────────────────────────────────────────────

/// The notification `processd` resumes the Anmeldung decision from.
///
/// A Meldung to our own ERP fan-out, not to the market: the LFA's answer is an
/// input to `E_0623` Prüfschritte 30–50, and the process that has to act on it
/// is the Anmeldung's, not this one.
fn lfa_antwort_notification(
    data: &BeendigungZuordnungData,
    anmeldung_process_id: &str,
    antwortcode: Option<&str>,
    zustimmung: bool,
    grund: Option<&str>,
    zuordnungsende: Option<&str>,
    fristablauf: bool,
) -> PendingOutbox {
    let mut payload = serde_json::json!({
        "type":                 "LfaAntwortAufAbmeldeanfrage",
        "pid":                  ANFRAGE_PID,
        "malo_id":              data.location_id.as_str(),
        "grid_operator":        data.sender.as_str(),
        "lfa_mp_id":            data.receiver.as_str(),
        "anmeldung_process_id": anmeldung_process_id,
        "zustimmung":           zustimmung,
        "fristablauf":          fristablauf,
    });
    let obj = payload.as_object_mut().expect("json! built an object");
    if let Some(c) = antwortcode {
        obj.insert("antwortcode".into(), c.into());
    }
    if let Some(g) = grund {
        obj.insert("grund".into(), g.into());
    }
    if let Some(ende) = zuordnungsende {
        obj.insert("zuordnungsende".into(), ende.into());
    }
    PendingOutbox::new("LfaAntwortAufAbmeldeanfrage", data.sender.as_str(), payload)
}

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

    fn anfrage_cmd(ok: bool) -> BeendigungZuordnungCommand {
        BeendigungZuordnungCommand::ReceiveAnfrage {
            pid: pid(55010),
            sender: mcod("9900357000004"),
            receiver: mcod("4012345000023"),
            location_id: malo("51238696781"),
            document_date: "20251001".to_owned(),
            process_date: "20260101".to_owned(),
            message_ref: mref("BEEND-001"),
            vorgang: Box::new(crate::LfVorgangsdaten {
                transaktionsgrund: Some("E03".into()),
                vorgangsnummer: Some("NB-INQUIRY".into()),
                ..Default::default()
            }),
            validation_passed: ok,
            validation_errors: if ok {
                vec![]
            } else {
                vec!["missing mandatory segment".to_owned()]
            },
        }
    }

    fn apply_all(
        init: BeendigungZuordnungState,
        events: &[BeendigungZuordnungEvent],
    ) -> BeendigungZuordnungState {
        events
            .iter()
            .fold(init, GpkeBeendigungZuordnungWorkflow::apply)
    }

    #[test]
    fn verlauf_states_each_side_and_not_the_lapsed_window() {
        assert_eq!(
            BeendigungZuordnungEvent::Rejected {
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
        let out = GpkeBeendigungZuordnungWorkflow::handle(
            &BeendigungZuordnungState::New,
            anfrage_cmd(true),
        )
        .unwrap();
        assert_eq!(
            out.events[0].verlauf(),
            Some(Verlauf {
                richtung: Richtung::Eingang,
                pid: Some(55_010),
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
        let antwort = BeendigungZuordnungEvent::LfaAntwortErhalten {
            response_pid: Some(pid(55_012)),
            antwortcode: Some("A01".to_owned()),
            zustimmung: false,
            grund: None,
            zuordnungsende: None,
            fristablauf: false,
        };
        assert_eq!(
            antwort.verlauf(),
            Some(Verlauf {
                richtung: Richtung::Eingang,
                pid: Some(55_012),
                message_ref: None,
            })
        );
        let lapsed = BeendigungZuordnungEvent::LfaAntwortErhalten {
            response_pid: None,
            antwortcode: None,
            zustimmung: true,
            grund: None,
            zuordnungsende: None,
            fristablauf: true,
        };
        assert_eq!(lapsed.verlauf(), None, "silence is no message");
        let anfrage = BeendigungZuordnungEvent::AnfrageGesendet {
            due_at: time::macros::datetime!(2026-10-27 09:00 +01:00),
            pid: 55010,
            location_id: malo("51238696012"),
            sender: mcod("9900357000004"),
            receiver: mcod("4012345000023"),
            process_date: "20260101".to_owned(),
            vorgangsnummer: "V1".to_owned(),
            anmeldung_process_id: "p".to_owned(),
            anmeldung_vorgangsnummer: "VG-LFN".into(),
            tranche: false,
            lfn_mp_id: None,
        };
        assert_eq!(
            anfrage.verlauf(),
            Some(Verlauf {
                richtung: Richtung::Ausgang,
                pid: Some(55010),
                message_ref: None,
            })
        );
    }

    #[test]
    fn happy_path_bestaetigung() {
        let out = GpkeBeendigungZuordnungWorkflow::handle(
            &BeendigungZuordnungState::New,
            anfrage_cmd(true),
        )
        .unwrap();
        // AnfrageErhalten + ValidationPassed events; ProcessInitiated + APERAK 312
        // outbox. Both are load-bearing: the APERAK discharges the 45-minute
        // technical clock, the ProcessInitiated is what puts the Vorgang in
        // front of `processd` (or the ERP) at all.
        assert_eq!(out.events.len(), 2);
        assert_eq!(out.outbox.len(), 2);
        assert_eq!(out.outbox[0].message_type.as_ref(), "ProcessInitiated");
        // Anwendungsfall 29002 — `BGM+312` follows from it and is derived by
        // the renderer, so the payload names the PID, not the code.
        assert!(out.outbox[1].payload.get("error_code").is_none());
        assert!(
            out.outbox[1].payload["orig_message_ref"].is_string(),
            "SG2 RFF+ACE is Muss for an acknowledgement — an APERAK without the reference \
             cannot be rendered",
        );
        let state = apply_all(BeendigungZuordnungState::New, &out.events);
        assert!(matches!(
            state,
            BeendigungZuordnungState::ValidationPassed(_)
        ));

        let out = GpkeBeendigungZuordnungWorkflow::handle(
            &state,
            BeendigungZuordnungCommand::SendAntwort {
                antwort: crate::lf_antwort::LfAntwort::zustimmung("A36", "E_0624"),
            },
        )
        .unwrap();
        if let BeendigungZuordnungEvent::AntwortGesendet { response_pid, .. } = &out.events[0] {
            assert_eq!(response_pid.as_u32(), 55011);
        } else {
            panic!("expected AntwortGesendet");
        }
        let state = apply_all(state, &out.events);
        let out = GpkeBeendigungZuordnungWorkflow::handle(
            &state,
            BeendigungZuordnungCommand::BeendenBestaetigen,
        )
        .unwrap();
        let state = apply_all(state, &out.events);
        assert!(matches!(state, BeendigungZuordnungState::Beendet(_)));
    }

    #[test]
    fn ablehnung_yields_55012() {
        let out = GpkeBeendigungZuordnungWorkflow::handle(
            &BeendigungZuordnungState::New,
            anfrage_cmd(true),
        )
        .unwrap();
        let state = apply_all(BeendigungZuordnungState::New, &out.events);
        let out = GpkeBeendigungZuordnungWorkflow::handle(
            &state,
            BeendigungZuordnungCommand::SendAntwort {
                antwort: crate::lf_antwort::LfAntwort::ablehnung("A35", "E_0624")
                    .with_bemerkung("Widerspruch"),
            },
        )
        .unwrap();
        if let BeendigungZuordnungEvent::AntwortGesendet { response_pid, .. } = &out.events[0] {
            assert_eq!(response_pid.as_u32(), 55012);
        } else {
            panic!("expected AntwortGesendet");
        }
        let state = apply_all(state, &out.events);
        assert!(matches!(state, BeendigungZuordnungState::Rejected { .. }));
    }

    #[test]
    fn validation_failure_emits_aperak_313() {
        let out = GpkeBeendigungZuordnungWorkflow::handle(
            &BeendigungZuordnungState::New,
            anfrage_cmd(false),
        )
        .unwrap();
        assert_eq!(out.outbox[0].payload["error_code"], "Z29");
        let state = apply_all(BeendigungZuordnungState::New, &out.events);
        assert!(matches!(state, BeendigungZuordnungState::Rejected { .. }));
    }

    #[test]
    fn wrong_pid_rejected() {
        let mut cmd = anfrage_cmd(true);
        if let BeendigungZuordnungCommand::ReceiveAnfrage { pid: p, .. } = &mut cmd {
            *p = pid(55001);
        }
        assert!(
            GpkeBeendigungZuordnungWorkflow::handle(&BeendigungZuordnungState::New, cmd).is_err()
        );
    }
}

#[cfg(test)]
mod nb_initiator_tests {
    use super::*;

    fn mp(v: &str) -> MarktpartnerCode {
        MarktpartnerCode::new(v.to_owned())
    }

    fn anfragen() -> BeendigungZuordnungCommand {
        BeendigungZuordnungCommand::Anfragen {
            sender: mp("9900357000004"),
            receiver: mp("9900111000002"),
            location_id: MaLo::new("51238696781".to_owned()),
            due_at: time::macros::datetime!(2026-10-27 09:00 +01:00),
            uet_lieferanmeldung: time::macros::date!(2026 - 10 - 26),
            transaktionsgrund: "E03".into(),
            ergaenzung: "ZW4".into(),
            process_date: "20261101".to_owned(),
            vorgangsnummer: "ANF-1".to_owned(),
            anmeldung_process_id: "11111111-1111-1111-1111-111111111111".to_owned(),
            anmeldung_vorgangsnummer: "ORIGINAL".into(),
            kunde_name: Some("Mustermann".to_owned()),
            kunde_namensformat: Some("Z01".into()),
            lfn_mp_id: Some("9900555000005".to_owned()),
        }
    }

    fn after_anfrage() -> BeendigungZuordnungState {
        let out =
            GpkeBeendigungZuordnungWorkflow::handle(&BeendigungZuordnungState::New, anfragen())
                .expect("Anfragen accepted");
        out.events
            .iter()
            .fold(BeendigungZuordnungState::New, |st, e| {
                GpkeBeendigungZuordnungWorkflow::apply(st, e)
            })
    }

    fn deadline(label: &str) -> mako_engine::deadline::Deadline {
        mako_engine::deadline::Deadline::new(
            mako_engine::ids::StreamId::new("test-stream-anfrage"),
            mako_engine::ids::ProcessId::new(),
            mako_engine::ids::TenantId::from_tenant("9900357000004"),
            mako_engine::version::WorkflowId::new(WORKFLOW_NAME, "FV2026-10-01"),
            label,
            time::OffsetDateTime::UNIX_EPOCH,
        )
    }

    fn run(
        state: BeendigungZuordnungState,
        cmd: BeendigungZuordnungCommand,
    ) -> (BeendigungZuordnungState, Vec<BeendigungZuordnungEvent>) {
        let out = GpkeBeendigungZuordnungWorkflow::handle(&state, cmd).expect("handled");
        let next = out
            .events
            .iter()
            .fold(state, GpkeBeendigungZuordnungWorkflow::apply);
        (next, out.events)
    }

    fn send_notice(information: bool) -> BeendigungZuordnungCommand {
        use crate::zuordnungsmeldung::{Zuordnungsmeldung, ZuordnungsmeldungCommand};
        let BeendigungZuordnungState::AnfrageGesendet {
            data: d,
            meldepflichten,
            ..
        } = after_anfrage()
        else {
            panic!("NB inquiry");
        };
        let lfn = mp(meldepflichten.lfn_mp_id.as_ref().unwrap());
        BeendigungZuordnungCommand::SendeMeldung(Box::new(ZuordnungsmeldungCommand::Senden {
            meldung: if information {
                Zuordnungsmeldung::Information
            } else {
                Zuordnungsmeldung::Beendigung
            },
            sender: d.sender,
            receiver: if information { lfn } else { d.receiver.clone() },
            location_id: d.location_id,
            lokationstyp: None,
            transaktionsgrund: if information { "Z26" } else { "ZC8" }.into(),
            process_date: (!information).then(|| "20261101".to_owned()),
            beteiligte: if information {
                vec![d.receiver]
            } else {
                vec![]
            },
            referenz_vorgangsnummer: information.then(|| "ORIGINAL".into()),
        }))
    }

    /// GPKE Teil 2 Kap. 2.1.2 (S. 19 f.): the Information über existierende
    /// Zuordnung (Nr. 2) is owed exactly where this Anfrage (Nr. 3, „Parallel zu
    /// Nr. 2") is. Its window fires while it is unsent and is discharged by
    /// the Meldung door.
    #[test]
    fn the_information_is_owed_from_the_anfrage_until_it_is_sent() {
        let state = after_anfrage();
        let cmd = GpkeBeendigungZuordnungWorkflow::on_deadline(
            &deadline(MELDEPFLICHT_INFORMATION_LABEL),
            &state,
        )
        .expect("owed and unsent");
        let (state, events) = run(state, cmd);
        assert!(matches!(
            events[..],
            [BeendigungZuordnungEvent::MeldepflichtVerstrichen { .. }]
        ));
        let (state, _) = run(state, send_notice(true));
        assert!(
            GpkeBeendigungZuordnungWorkflow::on_deadline(
                &deadline(MELDEPFLICHT_INFORMATION_LABEL),
                &state
            )
            .is_none()
        );
        // A redelivered door call records nothing twice.
        assert!(run(state, send_notice(true)).1.is_empty());
    }

    /// The old assignment ends even when both suppliers share an MP-ID
    /// (GPKE Teil 2 ch. 2.1.2, steps 2–3, pp. 20–21 and step 10, pp. 23–24).
    #[test]
    fn the_beendigung_is_owed_once_the_lfa_released() {
        let waiting = after_anfrage();
        assert!(!waiting.meldung_offen(55_037), "nothing is released yet");
        let (released, _) = run(waiting, BeendigungZuordnungCommand::AntwortfristAbgelaufen);
        assert!(released.meldung_offen(55_037));
        assert!(
            GpkeBeendigungZuordnungWorkflow::on_deadline(
                &deadline(MELDEPFLICHT_BEENDIGUNG_LABEL),
                &released
            )
            .is_some()
        );
        let (sent, _) = run(released, send_notice(false));
        assert!(!sent.meldung_offen(55_037));

        let mut selbst = anfragen();
        let BeendigungZuordnungCommand::Anfragen {
            receiver,
            lfn_mp_id,
            ..
        } = &mut selbst
        else {
            unreachable!()
        };
        *lfn_mp_id = Some(receiver.as_str().to_owned());
        let (state, _) = run(BeendigungZuordnungState::New, selbst);
        let (state, _) = run(state, BeendigungZuordnungCommand::AntwortfristAbgelaufen);
        assert!(
            state.meldung_offen(55_037),
            "the old assignment ends even when both suppliers share an MP-ID"
        );
        assert!(
            state.meldung_offen(55_036),
            "„auch dann …, sofern LFA und LFN identisch sind\""
        );
    }

    /// The NB-initiated arm: a 55010 carrying the SG12 parties `[279]` requires.
    #[test]
    fn the_nb_renders_the_anfrage_with_its_sg12_parties() {
        let out =
            GpkeBeendigungZuordnungWorkflow::handle(&BeendigungZuordnungState::New, anfragen())
                .expect("Anfragen accepted");
        let p = &out.outbox[0].payload;
        assert_eq!(&*out.outbox[0].message_type, "UTILMD");
        assert_eq!(p["pid"], 55_010);
        // 55010 is an Abmeldung, and it names the Zuordnungsende it asks for.
        assert_eq!(p["document_code"], "E02");
        assert_eq!(p["process_date"], "20261101");
        // Bedingung [279]/[572]: „Kundenname aus Anmeldung Lieferant neu" —
        // how the LFA tells an Einzug from a Wechsel at `E_0624` Prüfschritt 30.
        assert_eq!(p["kunde_name"], "Mustermann");
        assert_eq!(p["kunde_namensformat"], "Z01");
        // Bedingung [567]: the Neulieferant in `SG12 NAD+VY`.
        assert_eq!(p["beteiligte_marktpartner"][0], "9900555000005");
    }

    #[test]
    fn a_tranche_anfrage_names_the_tranche_qualifier() {
        let mut request = anfragen();
        let BeendigungZuordnungCommand::Anfragen { ergaenzung, .. } = &mut request else {
            unreachable!()
        };
        *ergaenzung = "ZW5".into();
        let out = GpkeBeendigungZuordnungWorkflow::handle(&BeendigungZuordnungState::New, request)
            .expect("accepted");
        assert_eq!(out.outbox[0].payload["lokationstyp"], "Z21");
        assert!(out.outbox[0].payload.get("kunde_name").is_none());
    }

    #[test]
    fn a_late_refusal_cannot_beat_a_delayed_deadline_worker() {
        let reply = |received_at| BeendigungZuordnungCommand::ReceiveAntwort {
            received_at,
            response_pid: Pruefidentifikator::new(55_012).expect("valid PID"),
            antwortcode: "A30".to_owned(),
            zustimmung: false,
            grund: None,
            zuordnungsende: None,
        };
        let due = time::macros::datetime!(2026-10-27 09:00 +01:00);
        for (arrived, expired) in [(due, false), (due + time::Duration::nanoseconds(1), true)] {
            let result =
                GpkeBeendigungZuordnungWorkflow::handle(&after_anfrage(), reply(arrived)).unwrap();
            assert!(
                matches!(&result.events[..], [BeendigungZuordnungEvent::LfaAntwortErhalten {zustimmung,fristablauf,..}] if *zustimmung==expired && *fristablauf==expired)
            );
        }
    }

    /// „Verstreicht die Frist … gilt dies als Bestätigung nach Fall a)."
    /// The lapse is a **Zustimmung**, and it must not take the rejecting
    /// `TimeoutExpired` path.
    #[test]
    fn a_lapsed_window_is_a_zustimmung_not_a_timeout() {
        let out = GpkeBeendigungZuordnungWorkflow::handle(
            &after_anfrage(),
            BeendigungZuordnungCommand::AntwortfristAbgelaufen,
        )
        .expect("lapse accepted");
        let BeendigungZuordnungEvent::LfaAntwortErhalten {
            zustimmung,
            fristablauf,
            antwortcode,
            ..
        } = &out.events[0]
        else {
            panic!("expected LfaAntwortErhalten, got {:?}", out.events[0]);
        };
        assert!(zustimmung, "silence releases the Marktlokation");
        assert!(fristablauf);
        assert!(antwortcode.is_none(), "the LFA named no code");
        // `processd` has to hear about it — the Anmeldung is waiting.
        assert_eq!(&*out.outbox[0].message_type, "LfaAntwortAufAbmeldeanfrage");
        assert_eq!(out.outbox[0].payload["zustimmung"], true);
    }

    /// The deadline routes to the lapse command, not to `TimeoutExpired`: the
    /// two have opposite consequences, so they must not share a label.
    #[test]
    fn the_nb_window_and_the_lfa_window_do_not_share_a_label() {
        assert_ne!(
            NB_ANFRAGE_WINDOW_LABEL,
            BEENDIGUNG_ZUORDNUNG_ANTWORT_WINDOW_LABEL
        );
    }

    #[test]
    fn a_widerspruch_reaches_processd_with_its_grund() {
        let out = GpkeBeendigungZuordnungWorkflow::handle(
            &after_anfrage(),
            BeendigungZuordnungCommand::ReceiveAntwort {
                received_at: time::macros::datetime!(2026-10-27 09:00 +01:00),
                response_pid: Pruefidentifikator::new(55_012).expect("valid"),
                antwortcode: "A35".to_owned(),
                zustimmung: false,
                grund: Some("Vertragsbindung bis 31.12.2026".to_owned()),
                zuordnungsende: None,
            },
        )
        .expect("answer accepted");
        let p = &out.outbox[0].payload;
        assert_eq!(p["antwortcode"], "A35");
        assert_eq!(p["zustimmung"], false);
        assert_eq!(p["grund"], "Vertragsbindung bis 31.12.2026");
        assert_eq!(p["fristablauf"], false);
        // The Anmeldung to resume is named, because `E_0623` runs there.
        assert_eq!(
            p["anmeldung_process_id"],
            "11111111-1111-1111-1111-111111111111"
        );
    }

    /// Fall b — the LFA agrees to an *earlier* Zuordnungsende, which is what
    /// the NB's own 55037 must then state.
    #[test]
    fn fall_b_carries_the_earlier_zuordnungsende() {
        let out = GpkeBeendigungZuordnungWorkflow::handle(
            &after_anfrage(),
            BeendigungZuordnungCommand::ReceiveAntwort {
                received_at: time::macros::datetime!(2026-10-27 09:00 +01:00),
                response_pid: Pruefidentifikator::new(55_011).expect("valid"),
                antwortcode: "A34".to_owned(),
                zustimmung: true,
                grund: None,
                zuordnungsende: Some("20261015".to_owned()),
            },
        )
        .expect("answer accepted");
        assert_eq!(out.outbox[0].payload["zuordnungsende"], "20261015");
    }

    /// „Nach Ablauf der Frist eingehende Antworten sind für den Fortlauf dieses
    /// Prozesses unerheblich" — once the lapse closed the process, a late
    /// answer changes nothing.
    #[test]
    fn a_late_answer_is_refused_rather_than_reopening_the_process() {
        let closed = {
            let out = GpkeBeendigungZuordnungWorkflow::handle(
                &after_anfrage(),
                BeendigungZuordnungCommand::AntwortfristAbgelaufen,
            )
            .expect("lapse");
            out.events.iter().fold(after_anfrage(), |st, e| {
                GpkeBeendigungZuordnungWorkflow::apply(st, e)
            })
        };
        let err = GpkeBeendigungZuordnungWorkflow::handle(
            &closed,
            BeendigungZuordnungCommand::ReceiveAntwort {
                received_at: time::macros::datetime!(2026-10-27 09:00 +01:00),
                response_pid: Pruefidentifikator::new(55_011).expect("valid"),
                antwortcode: "A36".to_owned(),
                zustimmung: true,
                grund: None,
                zuordnungsende: None,
            },
        )
        .expect_err("a late answer must not reopen the process");
        assert!(format!("{err}").contains("AnfrageGesendet"), "{err}");
    }

    /// The Anfrage names the Zuordnungsende it asks for; the AHB marks
    /// `SG4 DTM+93` Muss on a 55010.
    #[test]
    fn an_anfrage_without_a_zuordnungsende_is_refused() {
        let mut request = anfragen();
        let BeendigungZuordnungCommand::Anfragen { process_date, .. } = &mut request else {
            unreachable!()
        };
        process_date.clear();
        let err = GpkeBeendigungZuordnungWorkflow::handle(&BeendigungZuordnungState::New, request)
            .expect_err("55010 must name a Zuordnungsende");
        assert!(format!("{err}").contains("Zuordnungsende"), "{err}");
    }

    #[test]
    fn an_lfa_answer_states_its_e_0624_code_and_a_lapsed_window_none() {
        assert_eq!(
            BEENDIGUNG_EBD,
            mako_pruefung::codes::EBD_BEENDIGUNG_ZUORDNUNG
        );
        let erhalten = BeendigungZuordnungEvent::LfaAntwortErhalten {
            response_pid: Some(Pruefidentifikator::new(55012).expect("valid PID")),
            antwortcode: Some("A35".into()),
            zustimmung: false,
            grund: None,
            zuordnungsende: None,
            fristablauf: false,
        };
        assert_eq!(
            erhalten.antwort(),
            Some(Antwortcode::new("A35", Some("E_0624")))
        );
        let gesendet = BeendigungZuordnungEvent::AntwortGesendet {
            response_pid: Pruefidentifikator::new(55011).expect("valid PID"),
            accepted: true,
            antwort: crate::lf_antwort::LfAntwort::zustimmung("A36", "E_0624"),
        };
        assert_eq!(
            gesendet.antwort(),
            Some(Antwortcode::new("A36", Some("E_0624")))
        );
        let lapsed = BeendigungZuordnungEvent::LfaAntwortErhalten {
            response_pid: None,
            antwortcode: None,
            zustimmung: true,
            grund: None,
            zuordnungsende: None,
            fristablauf: true,
        };
        assert_eq!(lapsed.antwort(), None, "no message arrived");
    }
}
