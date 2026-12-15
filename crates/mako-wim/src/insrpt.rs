//! WiM INSRPT Störungsbehebung — the fault report and everything that answers it.
//!
//! One workflow hosts **both sides**. The deployment's Marktrolle decides which
//! commands it issues:
//!
//! - **Störungsmelder (LF/NB):** [`StoerungsmeldungCommand::Open`]
//!   records the outbound 23001 and awaits the MSB's answer.
//! - **MSB:** [`StoerungsmeldungCommand::ReceiveStoerungsmeldung`] ingests the
//!   inbound 23001, then [`DispatchAntwort`] returns 23003/23004 and
//!   [`DispatchErgebnisbericht`] the 23008 that closes the Use-Case.
//!
//! [`DispatchAntwort`]: StoerungsmeldungCommand::DispatchAntwort
//! [`DispatchErgebnisbericht`]: StoerungsmeldungCommand::DispatchErgebnisbericht
//!
//! ## Prüfidentifikatoren
//!
//! The INSRPT AHB is Sparte-neutral: the same Prüfidentifikatoren carry the
//! Strom and the Gas Use-Case, except for two informational messages Gas adds.
//!
//! | PID   | Description | Direction | Sparte |
//! |-------|-------------|-----------|--------|
//! | 23001 | Störungsmeldung | Störungsmelder (LF/NB) → MSB | beide |
//! | 23003 | Ablehnung der Störungsmeldung | MSB → Melder | beide |
//! | 23004 | Bestätigung der Störungsmeldung | MSB → Melder | beide |
//! | 23005 | Informationsmeldung über die Störung | MSB → MSB (Strom) · MSB → NB (Gas) | beide |
//! | 23008 | Ergebnisbericht (Mitteilung Ergebnis) | MSB → Melder | beide |
//! | 23009 | Informationsmeldung über die Behebung | MSB → MSB (Strom) · MSB → NB (Gas) | beide |
//! | 23011 | Information über Störung an betroffener Marktlokation | MSB → LF/NB | Strom |
//! | 23012 | Information über Ergebnis an betroffener Marktlokation | MSB → LF/NB | Strom |
//!
//! ## Drei Fristen, und zwei davon hängen an der Messtechnik
//!
//! Neither window is stated per PID, and the message carries nothing that
//! decides them — the MSB's own device registry does.
//!
//! | Prozessschritt | Messtechnik | Strom | Gas |
//! |---|---|---|---|
//! | Antwort (23003/23004) | kME ohne RLM, mME | **3 WT** | **3 WT** |
//! | | kME mit RLM, iMS | **1 WT** | 3 WT ¹ |
//! | Mitteilung Ergebnis (23008) | kME ohne RLM, mME (NS), iMS ohne ¼-h (NS) | **7 WT** | **7 WT** |
//! | | kME mit RLM (NS), iMS mit ¼-h (NS) | **4 WT** | 7 WT ¹ |
//! | | kME mit RLM (MS/HS), iMS (MS/HS) | **2 WT** | 7 WT ¹ |
//! | Weiterleitung an betroffene MaLo (23011/23012) | — | **1 WT** | — |
//!
//! ¹ Gas states one flat number per Prozessschritt: it has no iMS rollout
//! obligation, so no Messtechnik branch. AWH WiM Gas 2.0 Kap. 4.3.2 Nr. 2/4.
//!
//! The Ergebnisbericht window runs from the ÜT of the **Bestätigung**, not of
//! the Störungsmeldung, so the workflow arms it when it confirms — see
//! [`ERGEBNIS_WINDOW_LABEL`].
//!
//! The Weiterleitung an die betroffenen Marktlokationen (23011 nach der
//! Bestätigung, 23012 nach dem Ergebnisbericht, je 1 WT) is the one window a
//! terminal state does not close: the 23012 falls due *after* the Use-Case
//! ends. `weiterleitung_offen` tracks what is still owed, and only sending it
//! discharges the window.
//!
//! ## Regulatory basis
//!
//! - **BK6-24-174 Anlage 2b** — WiM Strom Teil 2 Kap. 1.2
//! - **AWH WiM Gas 2.0 Kap. 4.3** (gültig ab 01.10.2026)
//! - **INSRPT AHB 1.1g / MIG 1.1a** — EDI@Energy inspection report format

use mako_engine::envelope::{Richtung, Verlauf};
use mako_engine::types::Pruefidentifikator;
use mako_engine::{
    error::WorkflowError,
    ids::DeadlineId,
    outbox::PendingOutbox,
    types::{MarktpartnerCode, MeLo, MessageRef, Sparte},
    workflow::{CommandPayload, EventPayload, PendingDeadline, Workflow, WorkflowOutput},
};
use mako_fristen::{HolidayCalendar, antwort::Messtechnik};
use time::OffsetDateTime;

// ── PID set ───────────────────────────────────────────────────────────────────

/// Stable workflow name for the INSRPT Störungsbehebung workflow.
pub const WORKFLOW_NAME: &str = "wim-insrpt";

/// The Störungsmeldung that opens the Use-Case (Melder → MSB), in both Sparten.
pub const INSRPT_ANFRAGE_PIDS: &[u32] = &[23001];

/// PIDs the MSB sends back, in **both Sparten**.
///
/// | PID | Meaning | Sparte |
/// |---|---|---|
/// | 23003 | Ablehnung der Störungsmeldung | beide |
/// | 23004 | Bestätigung der Störungsmeldung | beide |
/// | 23005 | Informationsmeldung über die Störung (Strom an den MSB der Marktlokation, Gas an den NB) | beide |
/// | 23008 | Ergebnisbericht — „Mitteilung Ergebnis" | beide |
/// | 23009 | Informationsmeldung über die Behebung (Strom an den MSB der Marktlokation, Gas an den NB) | beide |
/// | 23011 | Information über die Störung an betroffener Marktlokation | Strom |
/// | 23012 | Information über das Ergebnis an betroffener Marktlokation | Strom |
///
/// One workflow owns all of them: the INSRPT AHB is Sparte-neutral, and what
/// differs between the Sparten is the Frist, which
/// [`antwort_werktage`]/[`ergebnis_werktage`] take as an argument.
pub const INSRPT_ANTWORT_PIDS: &[u32] = &[23003, 23004, 23005, 23008, 23009, 23011, 23012];

/// The two PIDs that decide the Störungsmeldung — Ablehnung and Bestätigung.
pub const INSRPT_ENTSCHEIDUNGS_PIDS: &[u32] = &[23003, 23004];

/// The Ergebnisbericht that closes the Use-Case.
pub const INSRPT_ERGEBNIS_PID: u32 = 23008;

/// The accompanying messages that decide nothing: the Gas Informationsmeldungen
/// an den NB (23005/23009) and the Strom Weiterleitung an die betroffenen
/// Marktlokationen (23011/23012).
pub const INSRPT_INFORMATIONS_PIDS: &[u32] = &[23005, 23009, 23011, 23012];

/// Deadline label for the MSB's **Antwort** window (23003/23004).
///
/// Sized per Messtechnik and Sparte — see [`antwort_werktage`]. Never flat.
pub const ANTWORT_WINDOW_LABEL: &str = "wim-insrpt-antwort";

/// Deadline label for the MSB's **Ergebnisbericht** window (23008).
///
/// Counted from the ÜT of the MSB's own Bestätigung, **not** from the
/// Störungsmeldung (WiM Strom Teil 2 Kap. 1.2 Nr. 7: „spätester ÜT ist der 4.
/// WT nach dem ÜT von Nr. 2" for a kME mit RLM in Niederspannung — 7 and 2
/// Werktage for the other Messtechniken, [`ergebnis_werktage`]). Anchoring it
/// on the Störungsmeldung shortens every window by the answer time that has
/// already elapsed.
pub const ERGEBNIS_WINDOW_LABEL: &str = "wim-insrpt-ergebnis";

/// Deadline label for the Weiterleitung an die betroffenen Marktlokationen
/// (23011/23012), one Werktag after the Information an die Messlokation.
pub const WEITERLEITUNG_WINDOW_LABEL: &str = "wim-insrpt-weiterleitung";

/// The Antwortfrist on a Störungsmeldung, in Werktagen.
///
/// Strom branches on the Messtechnik (WiM Strom Teil 2 Kap. 1.2 Nr. 2); Gas
/// states one number for every Messlokation (AWH WiM Gas 2.0 Kap. 4.3.2 Nr. 2),
/// because it has no iMS rollout obligation to branch on.
#[must_use]
pub fn antwort_werktage(sparte: Sparte, messtechnik: Messtechnik) -> u32 {
    match sparte {
        Sparte::Strom => messtechnik.stoerungsmeldung_werktage(),
        Sparte::Gas => mako_fristen::antwort::STOERUNGSMELDUNG_KME_WERKTAGE,
    }
}

/// The Frist for the Ergebnisbericht, in Werktagen from the ÜT of the
/// Bestätigung.
///
/// Strom branches three ways on Messtechnik **and Spannungsebene** — the one
/// WiM window whose branch is the voltage level. Gas states a flat 7 WT.
#[must_use]
pub fn ergebnis_werktage(sparte: Sparte, messtechnik: Option<Messtechnik>) -> Option<u32> {
    match sparte {
        Sparte::Strom => messtechnik.map(Messtechnik::ergebnisbericht_werktage),
        Sparte::Gas => Some(mako_fristen::antwort::ERGEBNISBERICHT_GAS_WERKTAGE),
    }
}

/// A pending deadline at the end of the `n`-th Werktag after `from`
/// (Europe/Berlin).
fn window(label: &'static str, from: OffsetDateTime, werktage: u32) -> PendingDeadline {
    PendingDeadline::new(
        label,
        mako_fristen::deadline_at_werktage(from, werktage, HolidayCalendar::BdewMaKo),
    )
}

// ── Domain data ───────────────────────────────────────────────────────────────

/// Which side of the exchange this process stream is.
///
/// Both sides reach `Bestaetigt` — the MSB by sending the 23004, the Melder by
/// receiving it — and only the MSB owes the Ergebnisbericht that follows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Seite {
    /// The LF or NB that reported the Störung.
    Melder,
    /// The MSB that owes the answer and the Ergebnisbericht.
    Msb,
}

/// A notification issued to one participant for one reported location.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct IssuedInspectionNotice {
    pid: Pruefidentifikator,
    receiver: MarktpartnerCode,
    location: String,
    affected_meter: Option<String>,
    document: MessageRef,
    original: Option<String>,
}

/// Data captured when a Störungsmeldung opens the process.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct StoerungsmeldungData {
    /// Which side of the exchange this deployment is on.
    pub seite: Seite,
    /// BDEW Prüfidentifikator of the opening INSRPT (23001).
    pub pruefidentifikator: Pruefidentifikator,
    /// GLN of the Störungsmelder (LF or NB).
    pub melder_mp_id: MarktpartnerCode,
    /// GLN of the MSB that owes the answer.
    pub msb_mp_id: MarktpartnerCode,
    /// Messlokation the Störung concerns (`LOC+172`).
    pub melo_id: MeLo,
    /// Sparte the process runs in — it selects both Fristen.
    pub sparte: Sparte,
    /// EDIFACT document date.
    pub document_date: String,
    /// EDIFACT message reference of the Störungsmeldung.
    pub message_ref: MessageRef,
    /// SG3 DOC of the 23004 named by an ensuing 23008.
    pub confirmation: Option<MessageRef>,
    notices: Vec<IssuedInspectionNotice>,
    /// The Weiterleitungen an die betroffenen Marktlokationen that are still
    /// owed — 23011 after the Bestätigung, 23012 after dem Ergebnisbericht,
    /// each within einem Werktag (WiM Teil 2 Kap. 1.2 Nr. 4–6 / 9–11).
    ///
    /// Strom only: Gas has no Weiterleitung, so the set stays empty there and
    /// no window is armed.
    #[serde(default)]
    pub weiterleitung_offen: Vec<u32>,
}

// ── Domain events ─────────────────────────────────────────────────────────────

/// Events emitted by the INSRPT Störungsbehebung workflow.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "type", content = "data")]
pub enum StoerungsmeldungEvent {
    /// Melder side: INSRPT 23001 dispatched to the MSB.
    StoerungsmeldungGesendet(Box<StoerungsmeldungData>),
    /// MSB side: INSRPT 23001 received; the Antwortfrist runs.
    StoerungsmeldungEmpfangen(Box<StoerungsmeldungData>),
    /// MSB side: INSRPT 23003/23004 dispatched.
    AntwortGesendet {
        /// 23003 (Ablehnung) or 23004 (Bestätigung).
        pruefidentifikator: Pruefidentifikator,
        /// Outbound message reference.
        message_ref: MessageRef,
    },
    /// Melder side: INSRPT 23003/23004/23008 received.
    AntwortErhalten {
        /// Response PID.
        pruefidentifikator: Pruefidentifikator,
        /// GLN of the responding MSB.
        sender: MarktpartnerCode,
        /// `true` for Bestätigung (23004) and Ergebnisbericht (23008).
        is_confirmation: bool,
        /// Message reference.
        message_ref: MessageRef,
    },
    /// MSB side: INSRPT 23008 dispatched — the Use-Case is closed.
    ErgebnisberichtGesendet {
        /// Outbound message reference.
        message_ref: MessageRef,
    },
    /// An accompanying INSRPT was issued to the recipient at its location.
    NoticeIssued(IssuedInspectionNotice),
    /// An accompanying INSRPT (23005/23009/23011/23012) arrived.
    Informationsmeldung {
        /// PID.
        pruefidentifikator: Pruefidentifikator,
        /// GLN of the counterparty.
        counterparty: MarktpartnerCode,
        /// Message reference.
        message_ref: MessageRef,
        /// `true` when mako sent it, `false` when it arrived.
        outbound: bool,
    },
    /// A window closed before the obligation it tracks was met.
    DeadlineExpired {
        /// Unique ID of the expired deadline.
        deadline_id: DeadlineId,
        /// Deadline label.
        label: Box<str>,
    },
}

impl EventPayload for StoerungsmeldungEvent {
    fn event_type(&self) -> &'static str {
        match self {
            Self::StoerungsmeldungGesendet(_) => "InsrptStoerungsmeldungGesendet",
            Self::StoerungsmeldungEmpfangen(_) => "InsrptStoerungsmeldungEmpfangen",
            Self::AntwortGesendet { .. } => "InsrptAntwortGesendet",
            Self::AntwortErhalten { .. } => "InsrptAntwortErhalten",
            Self::ErgebnisberichtGesendet { .. } => "InsrptErgebnisberichtGesendet",
            Self::NoticeIssued(_) => "InsrptNoticeIssued",
            Self::Informationsmeldung { .. } => "InsrptInformationsmeldung",
            Self::DeadlineExpired { .. } => "InsrptDeadlineExpired",
        }
    }

    fn verlauf(&self) -> Option<Verlauf> {
        let (richtung, pid, message_ref) = match self {
            Self::StoerungsmeldungGesendet(data) => (
                Richtung::Ausgang,
                Some(data.pruefidentifikator),
                &data.message_ref,
            ),
            Self::StoerungsmeldungEmpfangen(data) => (
                Richtung::Eingang,
                Some(data.pruefidentifikator),
                &data.message_ref,
            ),
            Self::AntwortGesendet {
                pruefidentifikator,
                message_ref,
            } => (Richtung::Ausgang, Some(*pruefidentifikator), message_ref),
            Self::AntwortErhalten {
                pruefidentifikator,
                message_ref,
                ..
            } => (Richtung::Eingang, Some(*pruefidentifikator), message_ref),
            Self::ErgebnisberichtGesendet { message_ref } => (Richtung::Ausgang, None, message_ref),
            Self::NoticeIssued(n) => (Richtung::Ausgang, Some(n.pid), &n.document),
            Self::Informationsmeldung {
                pruefidentifikator,
                message_ref,
                outbound,
                ..
            } => (
                if *outbound {
                    Richtung::Ausgang
                } else {
                    Richtung::Eingang
                },
                Some(*pruefidentifikator),
                message_ref,
            ),
            Self::DeadlineExpired { .. } => return None,
        };
        Some(Verlauf {
            richtung,
            pid: pid.map(Pruefidentifikator::as_u32),
            message_ref: Some(message_ref.as_str().to_owned()),
        })
    }
}

// ── Domain state ──────────────────────────────────────────────────────────────

/// Current state of an INSRPT Störungsbehebung process stream.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "status", content = "data")]
#[derive(Default)]
pub enum StoerungsmeldungState {
    /// No events yet.
    #[default]
    New,
    /// Last standalone information document received about this fault or repair.
    Information(Pruefidentifikator),
    /// Melder side: 23001 sent, awaiting the MSB's decision.
    StoerungsmeldungGesendet(Box<StoerungsmeldungData>),
    /// MSB side: 23001 received, the Antwort is owed.
    StoerungsmeldungEmpfangen(Box<StoerungsmeldungData>),
    /// Confirmed (23004). **Not terminal** — the Ergebnisbericht follows, and
    /// closing here dropped every 23008 the MSB sent afterwards.
    Bestaetigt(Box<StoerungsmeldungData>),
    /// Rejected (23003) — terminal.
    Abgelehnt(Box<StoerungsmeldungData>),
    /// Ergebnisbericht exchanged (23008) — terminal.
    Ergebnisbericht(Box<StoerungsmeldungData>),
    /// A window lapsed while the process still waited in `offen`, and no
    /// Festlegung gives that lapse an outcome.
    ///
    /// WiM Teil 2 Kap. 1.2 states the Antwort, Ergebnisbericht and Weiterleitung windows and no consequence of missing them. The lapse is a Frist breach for the operator to act on,
    /// not a rejection: every command `offen` accepts is still accepted — a
    /// late answer is still an answer — and the next event moves the process
    /// on from `offen`.
    FristAbgelaufen {
        /// Label of the lapsed window.
        label: String,
        /// The state the process was waiting in.
        offen: Box<StoerungsmeldungState>,
    },
}

impl StoerungsmeldungState {
    /// Stable string label for the current variant.
    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self {
            Self::New => "New",
            Self::Information(_) => "Information",
            Self::StoerungsmeldungGesendet(_) => "StoerungsmeldungGesendet",
            Self::StoerungsmeldungEmpfangen(_) => "StoerungsmeldungEmpfangen",
            Self::Bestaetigt(_) => "Bestaetigt",
            Self::Abgelehnt(_) => "Abgelehnt",
            Self::Ergebnisbericht(_) => "Ergebnisbericht",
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
    pub const fn is_terminal(&self) -> bool {
        matches!(self, Self::Abgelehnt(_) | Self::Ergebnisbericht(_))
    }

    /// The process data, where the state carries any.
    #[must_use]
    pub fn data(&self) -> Option<&StoerungsmeldungData> {
        match self {
            Self::FristAbgelaufen { offen, .. } => offen.data(),
            Self::StoerungsmeldungGesendet(d)
            | Self::StoerungsmeldungEmpfangen(d)
            | Self::Bestaetigt(d)
            | Self::Abgelehnt(d)
            | Self::Ergebnisbericht(d) => Some(d),
            Self::New | Self::Information(_) => None,
        }
    }
}

// ── Domain commands ───────────────────────────────────────────────────────────

/// An AHB-checked inspection document including its field readings and SG4 reference.
#[derive(Debug, Clone)]
pub struct ReviewedInspection {
    pid: u32,
    sender: String,
    receiver: String,
    location: String,
    affected_meter: Option<String>,
    document: MessageRef,
    original: Option<String>,
    wire: String,
}

impl ReviewedInspection {
    /// Check the full document against its pinned INSRPT column.
    ///
    /// # Errors
    /// Rejects inconsistent envelopes, missing field evidence and ambiguous transactions.
    #[must_use = "only reviewed inspection documents may be issued"]
    pub fn parse(
        wire: String,
        profile: &edi_energy::Profile,
        pid: u32,
    ) -> Result<Self, WorkflowError> {
        let msg = edi_energy::builders::parse_profile_message(
            &wire,
            profile,
            pid,
            &edi_energy::profile::PartnerContext::default(),
        )
        .map_err(|error| WorkflowError::rejected(error.to_string()))?;
        let edi_energy::AnyMessage::Insrpt(report) = msg else {
            return Err(WorkflowError::rejected("expected INSRPT"));
        };
        let tx = report.transaction(pid).ok_or_else(|| {
            WorkflowError::rejected("expected one addressed inspection transaction")
        })?;
        Ok(Self {
            pid,
            sender: tx.sender.into(),
            receiver: tx.receiver.into(),
            location: tx.location.into(),
            affected_meter: tx.affected_meter.map(str::to_owned),
            document: MessageRef::new(tx.transaction),
            original: tx.original.map(str::to_owned),
            wire,
        })
    }

    /// The addressed SG2 parties, SG8 location and SG3 DOC number.
    #[must_use]
    pub fn address(&self) -> (&str, &str, &str, &str) {
        (
            &self.sender,
            &self.receiver,
            &self.location,
            self.document.as_str(),
        )
    }

    fn issued(
        &self,
        pid: u32,
        sender: &str,
        receiver: &str,
        location: &str,
        original: Option<&str>,
    ) -> Result<PendingOutbox, WorkflowError> {
        if self.pid != pid
            || self.sender != sender
            || self.receiver != receiver
            || self.location != location
            || self.original.as_deref() != original
        {
            return Err(WorkflowError::rejected(
                "inspection report does not match the parties, location and original DOC",
            ));
        }
        Ok(PendingOutbox::typed(
            receiver,
            &mako_engine::payload::InspectionPayload(mako_engine::payload::InvoicPayload {
                sender: sender.into(),
                receiver: receiver.into(),
                nachricht: self.wire.clone(),
            }),
        ))
    }
}

#[cfg(feature = "testing")]
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(remote = "Messtechnik")]
enum MeterTechnology {
    KmeOhneRlm,
    RlmOderImsNs,
    RlmOderImsMsHs,
}

/// Commands for the INSRPT Störungsbehebung workflow.
#[derive(Clone)]
#[cfg_attr(feature = "testing", derive(serde::Serialize, serde::Deserialize))]
pub enum StoerungsmeldungCommand {
    /// Issue the reviewed 23001 as the reporting party.
    #[cfg_attr(feature = "testing", serde(skip))]
    Open {
        /// Reviewed request.
        report: ReviewedInspection,
        /// Electricity or gas market.
        sparte: Sparte,
    },
    /// MSB side: an inbound Störungsmeldung (23001) opens the process.
    ReceiveStoerungsmeldung {
        /// Prüfidentifikator (always 23001).
        pid: Pruefidentifikator,
        /// GLN of the Störungsmelder.
        melder_mp_id: MarktpartnerCode,
        /// GLN this deployment received it on.
        msb_mp_id: MarktpartnerCode,
        /// Messlokation the Störung concerns.
        melo_id: MeLo,
        /// Sparte, resolved from the recipient MP-ID.
        sparte: Sparte,
        /// Document date.
        document_date: String,
        /// Message reference of the inbound INSRPT.
        message_ref: MessageRef,
        /// Arrival instant, from which the Antwortfrist runs.
        received_at: OffsetDateTime,
        /// Messtechnik at the Messlokation — the MSB's own registry decides it,
        /// and it is what sizes both windows.
        #[cfg_attr(feature = "testing", serde(with = "MeterTechnology"))]
        messtechnik: Messtechnik,
    },
    /// MSB side: answer the Störungsmeldung with 23003 or 23004.
    #[cfg_attr(feature = "testing", serde(skip))]
    DispatchAntwort {
        /// Approved answer including SG4 AAV to the original 23001.
        report: ReviewedInspection,
        /// Arrival instant used to open the result window.
        sent_at: OffsetDateTime,
        /// Required for the Strom result window. Gas and refusals need no meter classification.
        messtechnik: Option<Messtechnik>,
    },
    /// Issue the reviewed 23008 result after confirmation.
    #[cfg_attr(feature = "testing", serde(skip))]
    DispatchErgebnisbericht {
        /// Approved result including SG4 TN to the 23004.
        report: ReviewedInspection,
    },
    /// MSB side: send an accompanying Informationsmeldung
    /// (23005/23009 both Sparten, 23011/23012 Strom).
    #[cfg_attr(feature = "testing", serde(skip))]
    DispatchInformationsmeldung {
        /// Approved notification and any predecessor named in SG4.
        report: ReviewedInspection,
    },
    /// Melder side: an inbound INSRPT answer (23003/23004/23008).
    ReceiveAntwort {
        /// Response PID.
        pid: Pruefidentifikator,
        /// GLN of the MSB.
        sender: MarktpartnerCode,
        /// Message reference.
        message_ref: MessageRef,
    },
    /// An inbound accompanying INSRPT (23005/23009/23011/23012).
    ReceiveInformationsmeldung {
        /// PID.
        pid: Pruefidentifikator,
        /// GLN of the sending MSB.
        sender: MarktpartnerCode,
        /// Message reference.
        message_ref: MessageRef,
    },
    /// A window expired.
    TimeoutExpired {
        /// Unique ID.
        deadline_id: DeadlineId,
        /// Label.
        label: Box<str>,
    },
}

impl CommandPayload for StoerungsmeldungCommand {}

// ── Workflow ──────────────────────────────────────────────────────────────────

/// INSRPT Störungsbehebung workflow — both the Melder and the MSB side.
pub struct WimInsrptWorkflow;

/// The one guard a fired deadline passes: is the window `label` names still
/// open in `state`?
///
/// | Label | Open while |
/// |---|---|
/// | [`ANTWORT_WINDOW_LABEL`] | the Antwort is owed (`StoerungsmeldungEmpfangen`, `StoerungsmeldungGesendet`) |
/// | [`ERGEBNIS_WINDOW_LABEL`] | the Ergebnisbericht is owed (`Bestaetigt`) |
/// | [`WEITERLEITUNG_WINDOW_LABEL`] | a 23011 / 23012 is still unsent — in any state, terminal ones included: the Ergebnisbericht ends the Use-Case and still owes the 23012 |
///
/// A lapsed window does not lapse twice, but another window on the same
/// waiting state still can.
fn window_open(label: &str, state: &StoerungsmeldungState) -> bool {
    use StoerungsmeldungState as S;
    match state {
        S::FristAbgelaufen {
            label: lapsed,
            offen,
        } => lapsed.as_str() != label && window_open(label, offen),
        _ => match label {
            ANTWORT_WINDOW_LABEL => matches!(
                state,
                S::StoerungsmeldungEmpfangen(_) | S::StoerungsmeldungGesendet(_)
            ),
            ERGEBNIS_WINDOW_LABEL => matches!(state, S::Bestaetigt(_)),
            WEITERLEITUNG_WINDOW_LABEL => state
                .data()
                .is_some_and(|d| !d.weiterleitung_offen.is_empty()),
            _ => false,
        },
    }
}

impl Workflow for WimInsrptWorkflow {
    type State = StoerungsmeldungState;
    type Event = StoerungsmeldungEvent;
    type Command = StoerungsmeldungCommand;

    const DEADLINE_LABELS: &'static [&'static str] = &[
        ANTWORT_WINDOW_LABEL,
        ERGEBNIS_WINDOW_LABEL,
        WEITERLEITUNG_WINDOW_LABEL,
    ];

    fn on_deadline(
        deadline: &mako_engine::deadline::Deadline,
        state: &Self::State,
    ) -> Option<Self::Command> {
        window_open(deadline.label(), state).then(|| StoerungsmeldungCommand::TimeoutExpired {
            deadline_id: deadline.deadline_id(),
            label: deadline.label().into(),
        })
    }

    fn apply(state: Self::State, event: &Self::Event) -> Self::State {
        // A lapsed window leaves the process waiting where it was; the next
        // event moves it on from there.
        let state = match state {
            StoerungsmeldungState::FristAbgelaufen { offen, .. } => *offen,
            other => other,
        };
        match event {
            StoerungsmeldungEvent::StoerungsmeldungGesendet(d) => {
                StoerungsmeldungState::StoerungsmeldungGesendet(d.clone())
            }
            StoerungsmeldungEvent::StoerungsmeldungEmpfangen(d) => {
                StoerungsmeldungState::StoerungsmeldungEmpfangen(d.clone())
            }
            StoerungsmeldungEvent::AntwortGesendet {
                pruefidentifikator,
                message_ref,
            } => match state {
                StoerungsmeldungState::StoerungsmeldungEmpfangen(mut d) => {
                    d.confirmation = Some(message_ref.clone());
                    if pruefidentifikator.as_u32() == 23_004 {
                        if d.sparte == Sparte::Strom {
                            d.weiterleitung_offen.push(23_011);
                        }
                        StoerungsmeldungState::Bestaetigt(d)
                    } else {
                        StoerungsmeldungState::Abgelehnt(d)
                    }
                }
                other => other,
            },
            StoerungsmeldungEvent::AntwortErhalten {
                pruefidentifikator,
                is_confirmation,
                message_ref,
                ..
            } => match state {
                StoerungsmeldungState::StoerungsmeldungGesendet(mut d)
                | StoerungsmeldungState::Bestaetigt(mut d) => {
                    if pruefidentifikator.as_u32() == INSRPT_ERGEBNIS_PID {
                        StoerungsmeldungState::Ergebnisbericht(d)
                    } else if *is_confirmation {
                        d.confirmation = Some(message_ref.clone());
                        StoerungsmeldungState::Bestaetigt(d)
                    } else {
                        StoerungsmeldungState::Abgelehnt(d)
                    }
                }
                other => other,
            },
            StoerungsmeldungEvent::ErgebnisberichtGesendet { .. } => match state {
                StoerungsmeldungState::Bestaetigt(mut d)
                | StoerungsmeldungState::StoerungsmeldungEmpfangen(mut d) => {
                    if d.sparte == Sparte::Strom {
                        d.weiterleitung_offen.push(23_012);
                    }
                    StoerungsmeldungState::Ergebnisbericht(d)
                }
                other => other,
            },
            StoerungsmeldungEvent::NoticeIssued(notice) => {
                let mut state = state;
                if let StoerungsmeldungState::Bestaetigt(data)
                | StoerungsmeldungState::Ergebnisbericht(data) = &mut state
                {
                    data.weiterleitung_offen
                        .retain(|pid| *pid != notice.pid.as_u32());
                    data.notices.push(notice.clone());
                }
                state
            }
            StoerungsmeldungEvent::Informationsmeldung {
                pruefidentifikator, ..
            } => match state {
                StoerungsmeldungState::New | StoerungsmeldungState::Information(_) => {
                    StoerungsmeldungState::Information(*pruefidentifikator)
                }
                other => other,
            },
            // `handle` records a lapse only for a window that was open, which
            // the Weiterleitung can be after the Use-Case ended.
            StoerungsmeldungEvent::DeadlineExpired { label, .. } => match state {
                StoerungsmeldungState::New => state,
                other => StoerungsmeldungState::FristAbgelaufen {
                    label: label.to_string(),
                    offen: Box::new(other),
                },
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
            StoerungsmeldungCommand::Open { report, sparte } => {
                if !matches!(state, StoerungsmeldungState::New) {
                    return Err(WorkflowError::invalid_state("New", state.label()));
                }
                let outbox = report.issued(
                    23001,
                    &report.sender,
                    &report.receiver,
                    &report.location,
                    None,
                )?;
                let data = StoerungsmeldungData {
                    seite: Seite::Melder,
                    pruefidentifikator: Pruefidentifikator::const_new(23001),
                    melder_mp_id: MarktpartnerCode::new(report.sender),
                    msb_mp_id: MarktpartnerCode::new(report.receiver),
                    melo_id: MeLo::new(report.location),
                    sparte,
                    document_date: String::new(),
                    message_ref: report.document,
                    confirmation: None,
                    notices: Vec::new(),
                    weiterleitung_offen: vec![],
                };
                Ok(WorkflowOutput::with_outbox(
                    vec![StoerungsmeldungEvent::StoerungsmeldungGesendet(Box::new(
                        data,
                    ))],
                    vec![outbox],
                ))
            }
            StoerungsmeldungCommand::ReceiveStoerungsmeldung {
                pid,
                melder_mp_id,
                msb_mp_id,
                melo_id,
                sparte,
                document_date,
                message_ref,
                received_at,
                messtechnik,
            } => {
                if !matches!(state, StoerungsmeldungState::New) {
                    return Err(WorkflowError::invalid_state("New", state.label()));
                }
                if !INSRPT_ANFRAGE_PIDS.contains(&pid.as_u32()) {
                    return Err(WorkflowError::rejected(format!(
                        "expected INSRPT PID 23001 for Störungsmeldung, got {pid}",
                    )));
                }
                let data = StoerungsmeldungData {
                    seite: Seite::Msb,
                    pruefidentifikator: pid,
                    melder_mp_id,
                    msb_mp_id,
                    melo_id,
                    sparte,
                    document_date,
                    message_ref,
                    confirmation: None,
                    notices: Vec::new(),
                    weiterleitung_offen: Vec::new(),
                };
                Ok(WorkflowOutput::with_outbox_and_deadlines(
                    vec![StoerungsmeldungEvent::StoerungsmeldungEmpfangen(Box::new(
                        data,
                    ))],
                    vec![],
                    vec![window(
                        ANTWORT_WINDOW_LABEL,
                        received_at,
                        antwort_werktage(sparte, messtechnik),
                    )],
                ))
            }

            StoerungsmeldungCommand::DispatchAntwort {
                report,
                sent_at,
                messtechnik,
            } => {
                let StoerungsmeldungState::StoerungsmeldungEmpfangen(data) = state else {
                    return Err(WorkflowError::invalid_state(
                        "StoerungsmeldungEmpfangen",
                        state.label(),
                    ));
                };
                if !INSRPT_ENTSCHEIDUNGS_PIDS.contains(&report.pid) {
                    return Err(WorkflowError::rejected("expected inspection decision"));
                }
                let pid = Pruefidentifikator::new(report.pid).map_err(WorkflowError::rejected)?;
                let outbox = report.issued(
                    report.pid,
                    data.msb_mp_id.as_str(),
                    data.melder_mp_id.as_str(),
                    data.melo_id.as_str(),
                    Some(data.message_ref.as_str()),
                )?;
                let message_ref = report.document;
                let events = vec![StoerungsmeldungEvent::AntwortGesendet {
                    pruefidentifikator: pid,
                    message_ref,
                }];
                // Only the Bestätigung opens the Ergebnisfrist: an Ablehnung
                // ends the Use-Case and owes no report.
                if pid.as_u32() == 23_004 {
                    let mut deadlines = vec![window(
                        ERGEBNIS_WINDOW_LABEL,
                        sent_at,
                        ergebnis_werktage(data.sparte, messtechnik).ok_or_else(|| {
                            WorkflowError::rejected("a Strom confirmation requires messtechnik")
                        })?,
                    )];
                    // Strom forwards the Störung to every affected Marktlokation
                    // within einem Werktag; Gas publishes no such step.
                    if data.sparte == Sparte::Strom {
                        deadlines.push(window(
                            WEITERLEITUNG_WINDOW_LABEL,
                            sent_at,
                            mako_fristen::antwort::STOERUNG_WEITERLEITUNG_WERKTAGE,
                        ));
                    }
                    Ok(WorkflowOutput::with_outbox_and_deadlines(
                        events,
                        vec![outbox],
                        deadlines,
                    ))
                } else {
                    Ok(WorkflowOutput::with_outbox(events, vec![outbox]))
                }
            }

            StoerungsmeldungCommand::DispatchErgebnisbericht { report } => {
                let StoerungsmeldungState::Bestaetigt(data) = state else {
                    return Err(WorkflowError::invalid_state("Bestaetigt", state.label()));
                };
                if data.seite != Seite::Msb {
                    return Err(WorkflowError::rejected(
                        "only the MSB issues an inspection result",
                    ));
                }
                let original = data.confirmation.as_ref().ok_or_else(|| {
                    WorkflowError::rejected("result requires the confirmed inspection DOC")
                })?;
                let outbox = report.issued(
                    23008,
                    data.msb_mp_id.as_str(),
                    data.melder_mp_id.as_str(),
                    data.melo_id.as_str(),
                    Some(original.as_str()),
                )?;
                let message_ref = report.document;
                Ok(WorkflowOutput::with_outbox(
                    vec![StoerungsmeldungEvent::ErgebnisberichtGesendet { message_ref }],
                    vec![outbox],
                ))
            }

            StoerungsmeldungCommand::DispatchInformationsmeldung { report } => {
                let pid = report.pid;
                let data = match (pid, state) {
                    (
                        23005 | 23011,
                        StoerungsmeldungState::Bestaetigt(data)
                        | StoerungsmeldungState::Ergebnisbericht(data),
                    )
                    | (23009 | 23012, StoerungsmeldungState::Ergebnisbericht(data)) => data,
                    _ => {
                        return Err(WorkflowError::rejected(
                            "this inspection stage cannot issue the requested notification",
                        ));
                    }
                };
                if data.seite != Seite::Msb
                    || (matches!(pid, 23011 | 23012) && data.sparte != Sparte::Strom)
                {
                    return Err(WorkflowError::rejected(
                        "this party or market cannot issue the inspection notification",
                    ));
                }
                if report
                    .affected_meter
                    .as_deref()
                    .is_some_and(|m| m != data.melo_id.as_str())
                {
                    return Err(WorkflowError::rejected(
                        "the notice names another affected Messlokation",
                    ));
                }
                let location = if matches!(pid, 23005 | 23009) {
                    data.melo_id.as_str()
                } else {
                    report.location.as_str()
                };
                let notices = || {
                    data.notices.iter().filter(|n| {
                        n.receiver.as_str() == report.receiver && n.location == location
                    })
                };
                if notices().any(|n| {
                    n.document == report.document
                        || (n.pid.as_u32() == pid && n.original == report.original)
                }) {
                    return Err(WorkflowError::rejected(
                        "notification already issued for this recipient and location",
                    ));
                }
                let original = match pid {
                    23009 | 23012 => {
                        let prior = if pid == 23009 { 23005 } else { 23011 };
                        let predecessor = notices().find(|notice| {
                            notice.pid.as_u32() == prior && notice.affected_meter==report.affected_meter
                                && Some(notice.document.as_str()) == report.original.as_deref()
                        }).ok_or_else(|| WorkflowError::rejected(
                            "result does not name this recipient's original inspection notice",
                        ))?;
                        Some(predecessor.document.as_str())
                    }
                    _ => None,
                };
                let outbox = report.issued(
                    pid,
                    data.msb_mp_id.as_str(),
                    &report.receiver,
                    location,
                    original,
                )?;
                let notice = IssuedInspectionNotice {
                    pid: Pruefidentifikator::new(pid).map_err(WorkflowError::rejected)?,
                    receiver: MarktpartnerCode::new(report.receiver),
                    location: report.location,
                    affected_meter: report.affected_meter,
                    document: report.document,
                    original: report.original,
                };
                Ok(WorkflowOutput::with_outbox(
                    vec![StoerungsmeldungEvent::NoticeIssued(notice)],
                    vec![outbox],
                ))
            }

            StoerungsmeldungCommand::ReceiveAntwort {
                pid,
                sender,
                message_ref,
            } => {
                if !INSRPT_ANTWORT_PIDS.contains(&pid.as_u32()) {
                    return Err(WorkflowError::rejected(format!(
                        "PID {pid} is not a handled INSRPT response PID",
                    )));
                }
                let expected = match state {
                    StoerungsmeldungState::StoerungsmeldungGesendet(data)
                        if INSRPT_ENTSCHEIDUNGS_PIDS.contains(&pid.as_u32()) =>
                    {
                        data
                    }
                    StoerungsmeldungState::Bestaetigt(data)
                        if pid.as_u32() == INSRPT_ERGEBNIS_PID =>
                    {
                        data
                    }
                    _ => {
                        return Err(WorkflowError::rejected(
                            "the inspection has no open decision for this report",
                        ));
                    }
                };
                if expected.seite != Seite::Melder || expected.msb_mp_id != sender {
                    return Err(WorkflowError::rejected(
                        "inspection decision must come from the addressed MSB",
                    ));
                }
                let is_confirmation = matches!(pid.as_u32(), 23_004 | INSRPT_ERGEBNIS_PID);
                Ok(vec![StoerungsmeldungEvent::AntwortErhalten {
                    pruefidentifikator: pid,
                    sender,
                    is_confirmation,
                    message_ref,
                }]
                .into())
            }

            StoerungsmeldungCommand::ReceiveInformationsmeldung {
                pid,
                sender,
                message_ref,
            } => {
                match (state, pid.as_u32()) {
                    (StoerungsmeldungState::New, 23005 | 23011) => {}
                    (StoerungsmeldungState::Information(previous), 23009)
                        if previous.as_u32() == 23005 => {}
                    (StoerungsmeldungState::Information(previous), 23012)
                        if previous.as_u32() == 23011 => {}
                    _ => {
                        return Err(WorkflowError::rejected(
                            "the inspection information does not follow its original notification",
                        ));
                    }
                }
                Ok(vec![StoerungsmeldungEvent::Informationsmeldung {
                    pruefidentifikator: pid,
                    counterparty: sender,
                    message_ref,
                    outbound: false,
                }]
                .into())
            }

            StoerungsmeldungCommand::TimeoutExpired { deadline_id, label } => {
                if !window_open(&label, lapsed) {
                    return Ok(WorkflowOutput::events(vec![]));
                }
                Ok(vec![StoerungsmeldungEvent::DeadlineExpired { deadline_id, label }].into())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pid(n: u32) -> Pruefidentifikator {
        Pruefidentifikator::new(n).expect("valid PID")
    }

    fn reviewed(pid: u32, document: &str, original: &str) -> ReviewedInspection {
        ReviewedInspection {
            pid,
            sender: "9900001000003".into(),
            receiver: "9900001000001".into(),
            location: "DE0001112223334445556667778889".into(),
            affected_meter: None,
            document: MessageRef::new(document),
            original: Some(original.into()),
            wire: "reviewed positions".into(),
        }
    }

    fn opening() -> StoerungsmeldungCommand {
        let mut report = reviewed(23001, "INS-1", "");
        std::mem::swap(&mut report.sender, &mut report.receiver);
        report.original = None;
        StoerungsmeldungCommand::Open {
            report,
            sparte: Sparte::Strom,
        }
    }

    fn now() -> OffsetDateTime {
        time::PrimitiveDateTime::new(
            time::Date::from_calendar_date(2026, time::Month::June, 15).expect("valid date"),
            time::Time::from_hms(9, 0, 0).expect("valid time"),
        )
        .assume_utc()
    }

    fn receive(sparte: Sparte, messtechnik: Messtechnik) -> StoerungsmeldungCommand {
        StoerungsmeldungCommand::ReceiveStoerungsmeldung {
            pid: pid(23_001),
            melder_mp_id: MarktpartnerCode::new("9900001000001"),
            msb_mp_id: MarktpartnerCode::new("9900001000003"),
            melo_id: MeLo::new("DE0001112223334445556667778889"),
            sparte,
            document_date: "20260615".into(),
            message_ref: MessageRef::new("INS-1"),
            received_at: now(),
            messtechnik,
        }
    }

    fn run(
        state: StoerungsmeldungState,
        cmd: StoerungsmeldungCommand,
    ) -> (StoerungsmeldungState, WorkflowOutput<StoerungsmeldungEvent>) {
        let out = WimInsrptWorkflow::handle(&state, cmd).expect("command accepted");
        let next = out.events.iter().fold(state, WimInsrptWorkflow::apply);
        (next, out)
    }

    /// An inbound 23001 reaches the MSB side and arms the Antwortfrist there.
    #[test]
    fn the_msb_receives_the_stoerungsmeldung_and_owes_an_answer() {
        let (state, out) = run(
            StoerungsmeldungState::default(),
            receive(Sparte::Strom, Messtechnik::RlmOderImsMsHs),
        );
        assert_eq!(state.label(), "StoerungsmeldungEmpfangen");
        assert!(!state.is_terminal());
        let labels: Vec<_> = out.deadlines.iter().map(|d| d.label.as_str()).collect();
        assert_eq!(labels, vec![ANTWORT_WINDOW_LABEL]);
    }

    /// Only the Bestätigung opens the Ergebnisfrist; the Ablehnung ends the
    /// Use-Case and owes no report.
    #[test]
    fn only_the_bestaetigung_arms_the_ergebnisfrist() {
        let (empfangen, _) = run(
            StoerungsmeldungState::default(),
            receive(Sparte::Strom, Messtechnik::KmeOhneRlm),
        );
        let antwort = |p: u32| StoerungsmeldungCommand::DispatchAntwort {
            report: reviewed(p, "INS-2", "INS-1"),
            sent_at: now(),
            messtechnik: Some(Messtechnik::KmeOhneRlm),
        };

        let (bestaetigt, out) = run(empfangen.clone(), antwort(23_004));
        assert_eq!(bestaetigt.label(), "Bestaetigt");
        // The INSRPT reads back as its typed payload.
        use mako_engine::payload::OutboundPayload as _;
        let typed = mako_engine::payload::InspectionPayload::from_payload(&out.outbox[0].payload)
            .expect("an INSRPT payload");
        assert_eq!(typed.0.nachricht, "reviewed positions");
        assert!(
            !bestaetigt.is_terminal(),
            "the Ergebnisbericht still follows"
        );
        assert_eq!(
            out.deadlines
                .iter()
                .map(|d| d.label.as_str())
                .collect::<Vec<_>>(),
            vec![ERGEBNIS_WINDOW_LABEL, WEITERLEITUNG_WINDOW_LABEL]
        );

        let (abgelehnt, out) = run(empfangen, antwort(23_003));
        assert_eq!(abgelehnt.label(), "Abgelehnt");
        assert!(abgelehnt.is_terminal());
        assert!(out.deadlines.is_empty());
    }

    /// A Melder-side stream that reached `Bestaetigt` by *receiving* the 23004
    /// must not go on to send the Ergebnisbericht — it has no MSB code to
    /// address it to.
    #[test]
    fn only_the_msb_side_sends_the_ergebnisbericht() {
        let (gesendet, _) = run(StoerungsmeldungState::default(), opening());
        let (bestaetigt, _) = run(
            gesendet,
            StoerungsmeldungCommand::ReceiveAntwort {
                pid: pid(23_004),
                sender: MarktpartnerCode::new("9900001000003"),
                message_ref: MessageRef::new("INS-3"),
            },
        );
        assert_eq!(bestaetigt.label(), "Bestaetigt");
        assert!(
            WimInsrptWorkflow::handle(
                &bestaetigt,
                StoerungsmeldungCommand::DispatchErgebnisbericht {
                    report: reviewed(23008, "INS-5", "INS-2"),
                },
            )
            .is_err()
        );
    }

    /// The Bestätigung must not close the process: the 23008 that follows it
    /// is the one that does.
    #[test]
    fn the_ergebnisbericht_closes_the_use_case_not_the_bestaetigung() {
        let (state, _) = run(StoerungsmeldungState::default(), opening());
        let recv = |p: u32| StoerungsmeldungCommand::ReceiveAntwort {
            pid: pid(p),
            sender: MarktpartnerCode::new("9900001000003"),
            message_ref: MessageRef::new("INS-3"),
        };
        let (bestaetigt, _) = run(state, recv(23_004));
        assert_eq!(bestaetigt.label(), "Bestaetigt");
        assert!(!bestaetigt.is_terminal());
        let (ergebnis, out) = run(bestaetigt, recv(23_008));
        assert_eq!(ergebnis.label(), "Ergebnisbericht");
        assert!(ergebnis.is_terminal());
        assert_eq!(out.events.len(), 1);
    }

    /// The Weiterleitung an die betroffenen Marktlokationen outlives the
    /// Ergebnisbericht: the 23012 is owed *after* the Use-Case closes, so a
    /// terminal state must not silence its window.
    #[test]
    fn the_weiterleitung_window_survives_the_ergebnisbericht() {
        let (empfangen, _) = run(
            StoerungsmeldungState::default(),
            receive(Sparte::Strom, Messtechnik::KmeOhneRlm),
        );
        let (bestaetigt, out) = run(
            empfangen,
            StoerungsmeldungCommand::DispatchAntwort {
                report: reviewed(23_004, "INS-2", "INS-1"),
                sent_at: now(),
                messtechnik: Some(Messtechnik::KmeOhneRlm),
            },
        );
        assert!(
            out.deadlines
                .iter()
                .any(|d| d.label == WEITERLEITUNG_WINDOW_LABEL)
        );
        assert_eq!(
            bestaetigt.data().map(|d| d.weiterleitung_offen.as_slice()),
            Some([23_011].as_slice())
        );

        // Sending the 23011 discharges it; the window then goes quiet.
        let (nach_23011, _) = run(
            bestaetigt.clone(),
            StoerungsmeldungCommand::DispatchInformationsmeldung {
                report: ReviewedInspection {
                    original: None,
                    ..reviewed(23011, "INS-6", "")
                },
            },
        );
        assert_eq!(
            nach_23011.data().map(|d| d.weiterleitung_offen.len()),
            Some(0)
        );

        // The Ergebnisbericht closes the Use-Case and opens the 23012 debt,
        // which a terminal state must not hide.
        let (ergebnis, _) = run(
            nach_23011,
            StoerungsmeldungCommand::DispatchErgebnisbericht {
                report: reviewed(23008, "INS-7", "INS-2"),
            },
        );
        assert!(ergebnis.is_terminal());
        assert_eq!(
            ergebnis.data().map(|d| d.weiterleitung_offen.as_slice()),
            Some([23_012].as_slice())
        );
    }

    /// Gas publishes no Weiterleitung, so no window is armed there.
    #[test]
    fn gas_arms_no_weiterleitung_window() {
        let (empfangen, _) = run(
            StoerungsmeldungState::default(),
            receive(Sparte::Gas, Messtechnik::KmeOhneRlm),
        );
        let (_, out) = run(
            empfangen,
            StoerungsmeldungCommand::DispatchAntwort {
                report: reviewed(23_004, "INS-2", "INS-1"),
                sent_at: now(),
                messtechnik: None,
            },
        );
        assert!(
            !out.deadlines
                .iter()
                .any(|d| d.label == WEITERLEITUNG_WINDOW_LABEL)
        );
    }

    /// The Gas Informationsmeldungen an den NB and the Strom Weiterleitung
    /// decide nothing and must never move the state.
    #[test]
    fn accompanying_messages_do_not_decide_the_process() {
        let (empfangen, _) = run(
            StoerungsmeldungState::default(),
            receive(Sparte::Gas, Messtechnik::KmeOhneRlm),
        );
        for p in INSRPT_INFORMATIONS_PIDS {
            assert!(
                WimInsrptWorkflow::handle(
                    &empfangen,
                    StoerungsmeldungCommand::ReceiveAntwort {
                        pid: pid(*p),
                        sender: MarktpartnerCode::new("9900001000003"),
                        message_ref: MessageRef::new("INS-4"),
                    }
                )
                .is_err()
            );
        }
    }

    /// Gas states one flat number per Prozessschritt; Strom branches.
    #[test]
    fn gas_does_not_branch_on_messtechnik() {
        for mt in [
            Messtechnik::KmeOhneRlm,
            Messtechnik::RlmOderImsNs,
            Messtechnik::RlmOderImsMsHs,
        ] {
            assert_eq!(antwort_werktage(Sparte::Gas, mt), 3);
            assert_eq!(ergebnis_werktage(Sparte::Gas, Some(mt)), Some(7));
        }
        assert_eq!(antwort_werktage(Sparte::Strom, Messtechnik::KmeOhneRlm), 3);
        assert_eq!(
            antwort_werktage(Sparte::Strom, Messtechnik::RlmOderImsMsHs),
            1
        );
        assert_eq!(ergebnis_werktage(Sparte::Strom, None), None);
        assert_eq!(ergebnis_werktage(Sparte::Gas, None), Some(7));
        for (meter, days) in [
            (Messtechnik::KmeOhneRlm, 7),
            (Messtechnik::RlmOderImsNs, 4),
            (Messtechnik::RlmOderImsMsHs, 2),
        ] {
            assert_eq!(ergebnis_werktage(Sparte::Strom, Some(meter)), Some(days));
        }
    }
}

#[cfg(test)]
mod verlauf_tests {
    use super::*;
    use mako_engine::types::{MessageRef, Pruefidentifikator};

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
    fn verlauf_states_the_messages_and_only_the_messages() {
        let antwort = StoerungsmeldungEvent::AntwortGesendet {
            pruefidentifikator: pid(23_004),
            message_ref: MessageRef::new("INS-1"),
        };
        assert_eq!(
            antwort.verlauf(),
            Some(stated(Richtung::Ausgang, Some(23_004), Some("INS-1")))
        );
        let information = StoerungsmeldungEvent::Informationsmeldung {
            pruefidentifikator: pid(23_005),
            counterparty: MarktpartnerCode::new("9900000000001"),
            message_ref: MessageRef::new("INS-2"),
            outbound: false,
        };
        assert_eq!(
            information.verlauf(),
            Some(stated(Richtung::Eingang, Some(23_005), Some("INS-2")))
        );
        let abgelaufen = StoerungsmeldungEvent::DeadlineExpired {
            deadline_id: DeadlineId::new(),
            label: "x".into(),
        };
        assert_eq!(abgelaufen.verlauf(), None);
    }
}
