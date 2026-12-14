//! WiM Strom Teil 1 Kap. 3.5 — **Ersteinbau eines iMS in eine bestehende
//! Messlokation** (IFTSTA 21029 → 21030 / 21031, `E_0233`).
//!
//! The one WiM Use-Case where two Messstellenbetreiber negotiate a rollout
//! rather than a Wechsel. The grundzuständiger MSB carries the § 29 MsbG
//! obligation to fit an intelligentes Messsystem, and it reaches Messlokationen
//! a *wettbewerblicher* MSB operates. Kap. 3.5 is how the two settle who
//! installs, and it runs on IFTSTA in both directions.
//!
//! ```text
//! gMSB ──IFTSTA 21029 Vorabinformation──── 3 Monate + 3 WT vor dem ÜZ ───▶ wMSB
//! gMSB ◀─IFTSTA 21030 Zustimmung (A03)──── 3 WT nach dem ÜT ─────────────  wMSB
//!      └IFTSTA 21031 Bestandsschutz / Eigenausbau (A01/A02/A04)
//! gMSB ──IFTSTA 21029 Vorabinformation──── 3 Monate vor dem ÜZ ──────────▶ LF, NB
//! gMSB ◀─IFTSTA 21027 Information über das Scheitern ────────────────────  wMSB
//!   NB ◀─IFTSTA 21027, LF ◀─IFTSTA 21025, the same Scheitermeldung ──────  wMSB
//! gMSB ──IFTSTA 21025 / 21027 „kein Ersteinbau" ─────────────────────────▶ LF, NB
//! ```
//!
//! # Why this is a workflow and not a status line
//!
//! 21029/21030/21031 look like the other IFTSTA Statusmeldungen and are not:
//! **21030 and 21031 name an Entscheidungsbaum.** The Anwendungsübersicht der
//! Prüfidentifikatoren 4.0 (lfd. Nr. 30800/30810) gives both `E_0233`, and the
//! tree publishes four codes with a real Zustimmungs-/Ablehnungsachse. Treating
//! them as informational drops a decision *and* the three-Werktage window the
//! wMSB has to make it in.
//!
//! # Silence is not consent
//!
//! `E_0233` `A04` is „Zum jetzigen Zeitpunkt noch keine Aussage hinsichtlich
//! Selbsteinbau möglich" and the BDEW clusters it as an **Ablehnung**. The
//! gMSB may not roll out against it. An expired Antwortfrist leaves the
//! rollout blocked too — a Vorabinformation nobody answered is not consent —
//! but WiM Teil 1 Kap. 3.5.2 Nr. 2 gives the lapse no outcome of its own, so
//! it lands in [`ErsteinbauState::FristAbgelaufen`]: blocked, visible to the
//! operator, and still open for the wMSB's late answer.
//!
//! # Sparte
//!
//! Strom only. AWH WiM Gas 2.0 restates WiM Strom Teil 1 use-case for use-case
//! *except* this one: there is no iMS rollout obligation in Gas, so the AWH has
//! no Kap. 3.5 equivalent and the Anwendungsübersicht publishes 21029–21031
//! under „WiM Strom Teil 1" alone.
//!
//! # Regulatory basis
//!
//! - **BK6-24-174 Anlage 2a**, WiM Strom Teil 1 Kap. 3.5
//! - **§§ 5, 19 Abs. 5, 29 MsbG** — freie Wahl, Bestandsschutz, Rolloutpflicht
//! - **Entscheidungsbaum-Diagramme und Codelisten 4.3** Kap. 8.8.2
//! - **Anwendungsübersicht der Prüfidentifikatoren 4.0**, lfd. Nr. 30790–30890

use std::collections::HashMap;

use mako_engine::envelope::{Antwortcode, Richtung, Verlauf};
use mako_engine::payload::IftstaPayload;
use mako_engine::types::Preisreferenz;

use crate::geraetewechsel::IftstaReferenz;
use mako_engine::{
    envelope::EventEnvelope,
    error::WorkflowError,
    ids::DeadlineId,
    outbox::PendingOutbox,
    projection::Projection,
    types::{MarktpartnerCode, MeLo, MessageRef, Pruefidentifikator},
    workflow::{CommandPayload, EventPayload, Workflow, WorkflowOutput},
};

/// Stable workflow name used as the `WorkflowId.name` and in the `ProcessRegistry`.
pub const WORKFLOW_NAME: &str = "wim-ersteinbau";

/// IFTSTA 21029 — „Vorabinformation zum Gerätewechsel", gMSB → wMSB / LF / NB.
pub const VORABINFORMATION_PID: u32 = mako_fristen::antwort::ERSTEINBAU_VORABINFORMATION_PID;

/// IFTSTA 21030 — „iMS-Ersteinbauzustimmung", wMSB → gMSB, carrying `E_0233`
/// `A03`; and IFTSTA 21031 — „Bestandsschutz / Eigenausbau iMS", wMSB → gMSB,
/// carrying `E_0233` `A01`, `A02` or `A04`. Defined once, beside the
/// Entscheidungsbaum that chooses between them.
pub use mako_pruefung::msb::ersteinbau::{ABLEHNUNG_PID, ZUSTIMMUNG_PID};

/// IFTSTA 21027 — „Information über das Scheitern", wMSB → gMSB (Kap. 3.5.2
/// Nr. 6), and „Information kein Ersteinbau", gMSB → NB (Nr. 10).
///
/// Shared with the Messlokationsänderung, where it carries `E_0286`; here it
/// carries `Z74`/`Z75` with no Codeliste ([`SCHEITERN_GRUENDE`]).
pub const SCHEITERN_PID: u32 = 21_027;

/// The grounds a 21027 between two MSB names in `SG15 STS` DE 9013: `Z74`
/// „kein Zugang", `Z75` „Kommunikationsstörung". The `E_0286` codes ride only
/// a Messlokationsänderung to an NB (Bedingungen `[155]`, `[26]`), so the
/// wMSB's Scheitermeldung names no Codeliste (IFTSTA AHB 2.1 Kap. 6.4,
/// S. 25–26, Bedingungen `[103]`/`[537]`).
pub const SCHEITERN_GRUENDE: &[&str] = &["Z74", "Z75"];

/// IFTSTA 21025 — „Information kein Ersteinbau", gMSB → LF (Kap. 3.5.2 Nr. 9),
/// and the wMSB's Scheitermeldung to the LF (IFTSTA AHB 2.1 Kap. 6.4, S. 24).
pub const KEIN_ERSTEINBAU_LF_PID: u32 = 21_025;

/// Every Prüfidentifikator this workflow routes.
pub const ERSTEINBAU_PIDS: &[u32] = &[VORABINFORMATION_PID, ZUSTIMMUNG_PID, ABLEHNUNG_PID];

/// Deadline label for the wMSB's three-Werktage answer window.
pub const ANTWORT_WINDOW_LABEL: &str = "wim-ersteinbau-antwort-frist";

/// The Entscheidungsbaum every answer in this Use-Case resolves against.
pub const ERSTEINBAU_EBD: &str = mako_pruefung::codes::EBD_ERSTEINBAU_IMS;

/// `E_0233` `A02` „Selbsteinbau eines iMS oder einer mME geplant" — the
/// answer after which the wMSB fits the device itself, and the only one a
/// Scheitermeldung 21027 can follow (WiM Teil 1 Kap. 3.5.2 Nr. 6).
pub const SELBSTEINBAU_CODE: &str = "A02";

// ── Domain events ─────────────────────────────────────────────────────────────

/// The gMSB's regular new-start dispatch cutoff (WiM Teil 1 Kap. 3.5.2 Nr. 3/4, S. 62–64).
pub const INFORMATION_WINDOW_LABEL: &str = "wim-ersteinbau-marktpartnerinformation-frist";

#[must_use = "an unavailable cutoff must hold the information"]
fn latest_information_day(umstellung: time::Date) -> Result<time::Date, WorkflowError> {
    let window = mako_fristen::vorlauf::vorlauf("wim.vorabinformation-ersteinbau-ims.an-lf-und-nb")
        .ok_or_else(|| WorkflowError::rejected("missing LF/NB advance notice window"))?;
    let mako_fristen::vorlauf::VorlaufShape::LatestMonateBefore(months) = window.shape else {
        return Err(WorkflowError::rejected(
            "expected a calendar-month LF/NB notice window",
        ));
    };
    mako_fristen::subtract_months(umstellung, months).ok_or_else(|| {
        WorkflowError::rejected("information deadline outside the supported calendar")
    })
}

/// Documented reason for shortening the advance notice (WiM Teil 1, 3.5.2 steps 1, 3 and 4, pp. 61–63).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShortNoticeReason {
    /// A failed calibration sample obliges the operator to replace the device.
    NegativeCalibrationSample,
    /// The installed device is defective.
    DeviceDefect,
}

/// The operator's evidence and case-specific dispatch cutoff for a shortened notice.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ShortNotice {
    /// Published exception that applies to the installation.
    pub reason: ShortNoticeReason,
    /// Operator's field report or calibration record for this Messlokation.
    pub evidence_ref: String,
    /// Date the triggering defect or failed sample was recorded.
    pub recorded_on: time::Date,
    /// Operator's last permitted LF/NB notice day before the planned installation.
    pub inform_by: time::Date,
}

impl ShortNotice {
    /// Validate the evidence as of the original announcement.
    ///
    /// # Errors
    /// Returns an error for an empty reference or a cutoff outside the available advance period.
    #[must_use = "insufficient evidence holds the notice"]
    pub fn validate(
        &self,
        sent_on: time::Date,
        installation: time::Date,
    ) -> Result<(), WorkflowError> {
        if self.evidence_ref.trim().is_empty()
            || self.evidence_ref.trim() != self.evidence_ref
            || self.recorded_on > sent_on
            || self.inform_by < sent_on
            || self.inform_by >= installation
        {
            return Err(WorkflowError::rejected(
                "short_notice requires a recorded field report and a dispatch cutoff between the sending day and the installation",
            ));
        }
        Ok(())
    }
}

/// A gMSB field report documenting an unsuccessful visit and continued installation planning
/// without a failure declaration to LF or NB (WiM Teil 1, Kap. 3.5.2 steps 3/4, 9/10, pp. 62–65).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ContinuedAttempt {
    /// For wMSB installation, the addressed step-6 failure named in the wMSB's request to continue.
    pub wmsb_request: Option<WmsbContinuation>,
    /// Local field report documenting the unsuccessful attempt and the decision to continue.
    pub field_report: String,
    /// Date of the unsuccessful installation visit.
    pub attempted_on: time::Date,
    /// Revised installation start for the addressed LF/NB notices.
    pub next_installation: time::Date,
}

/// A wMSB request to continue after its reported failure (WiM Teil 1, Kap. 3.5.2 steps 3/4, pp. 62–64).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct WmsbContinuation {
    /// BGM/CNI of the addressed step-6 report.
    pub failure_reference: IftstaReferenz,
    /// Reference of the wMSB's affirmative request to continue.
    pub request_ref: String,
}

/// The addressed step-6 receipt retained by the gMSB.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct WmsbFailure {
    /// BGM/CNI of the received IFTSTA 21027.
    pub reference: IftstaReferenz,
    /// Published failure reason (IFTSTA AHB 2.1, Kap. 6.4, pp. 24–26).
    pub reason: String,
    /// Original Berlin receipt date.
    pub received_on: time::Date,
}

/// End of the wMSB answer window, when the original receipt and deadline fit the Berlin calendar.
#[must_use]
pub fn antwort_deadline(receipt: time::OffsetDateTime) -> Option<time::OffsetDateTime> {
    let window = mako_fristen::vorlauf::vorlauf("wim.information-bestandsschutz-eigenausbau")?;
    let mako_fristen::vorlauf::VorlaufShape::LatestWerktageAfter(days) = window.shape else {
        return None;
    };
    let day = mako_fristen::checked_in_berlin(receipt)?.date();
    mako_fristen::checked_add_werktage(day, days, mako_fristen::HolidayCalendar::BdewMaKo)
        .map(mako_fristen::end_of_day_berlin)
}

fn edifact_date(date: time::Date) -> String {
    format!(
        "{:04}{:02}{:02}",
        date.year(),
        u8::from(date.month()),
        date.day()
    )
}

/// Information for the addressed party (WiM Teil 1 Kap. 3.5.2 Nr. 3–4, S. 62–64).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Informationsempfaenger {
    /// LF receives the linked MaLo and the price list entry applying to the installation.
    Lieferant {
        /// Referenced Marktlokation from RFF+AVE.
        malo: mako_engine::types::MaLo,
        /// Price reference from RFF+Z17 or RFF+Z45.
        preisreferenz: Preisreferenz,
    },
    /// NB responsible for the Messlokation.
    Netzbetreiber,
}

/// Addressees and LF price reference resolved for a regular new installation.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Marktpartnerinformation {
    /// Marktlokation linked to the Messlokation.
    pub malo: mako_engine::types::MaLo,
    /// The responsible NB.
    pub nb: MarktpartnerCode,
    /// Every current and known future LF at dispatch, once per MP-ID.
    pub lieferanten: std::collections::BTreeSet<MarktpartnerCode>,
    /// The price reference carried only on the LF notices.
    pub preisreferenz: Preisreferenz,
}

/// The immutable facts retained by the LF or NB about its addressed 21029.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct EmpfangeneInformation {
    /// Messlokation named in LOC.
    pub melo_id: MeLo,
    /// MP-ID of the announcing gMSB.
    pub gmsb: MarktpartnerCode,
    /// MP-ID addressed in NAD+MR.
    pub empfaenger: MarktpartnerCode,
    /// Market role of the addressed local party.
    pub rolle: Informationsempfaenger,
    /// Planned installation date from DTM+76.
    pub umstellungszeitpunkt: time::Date,
    /// UNH reference of the first receipt.
    pub message_ref: MessageRef,
    /// Document and Vorgang identifying this announcement.
    pub referenz: IftstaReferenz,
}

/// Events emitted by the Ersteinbau workflow.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "type", content = "data")]
pub enum ErsteinbauEvent {
    /// The wMSB received the original gMSB request.
    WmsbDeliveryConfirmed {
        /// First evidenced physical receipt.
        #[serde(with = "time::serde::rfc3339")]
        received_at: time::OffsetDateTime,
    },
    /// A Vorabinformation arrived — this party is the wMSB and owes an answer.
    VorabinformationEmpfangen {
        /// The Messlokation the gMSB wants to fit an iMS at.
        melo_id: MeLo,
        /// MP-ID of the grundzuständiger MSB.
        gmsb: MarktpartnerCode,
        /// MP-ID of this party (the wettbewerblicher MSB).
        wmsb: MarktpartnerCode,
        /// The planned Umstellungszeitpunkt the Vorabinformation names.
        umstellungszeitpunkt: time::Date,
        /// Reference of the inbound IFTSTA.
        message_ref: MessageRef,
        /// The 21029's `BGM` DE 1004 and `CNI` DE 1490 — what the answer
        /// names in `SG15 RFF+ACW` / `RFF+ADY`.
        referenz: IftstaReferenz,
    },
    /// The addressed LF or NB received the planned installation date.
    InformationEmpfangen(EmpfangeneInformation),
    /// A Vorabinformation went out — this party is the gMSB.
    VorabinformationGesendet {
        /// Case evidence when the gMSB shortens the regular notice period.
        short_notice: Option<ShortNotice>,
        /// The Messlokation.
        melo_id: MeLo,
        /// MP-ID of this party (the grundzuständiger MSB).
        gmsb: MarktpartnerCode,
        /// MP-ID of the wettbewerblicher MSB addressed.
        wmsb: MarktpartnerCode,
        /// The planned Umstellungszeitpunkt.
        umstellungszeitpunkt: time::Date,
        /// Reference of the outbound IFTSTA.
        message_ref: MessageRef,
    },
    /// This party is the wMSB and its `E_0233` answer went out to the gMSB
    /// (WiM Teil 1 Kap. 3.5.2 Nr. 2: „Das Ergebnis der Prüfung teilt der MSB
    /// dem gMSB mit").
    AntwortGesendet {
        /// 21030 (Zustimmung) or 21031 (Ablehnung).
        pruefidentifikator: Pruefidentifikator,
        /// `E_0233` `A01`–`A04`.
        antwort_code: String,
    },
    /// This party is the gMSB and the wMSB's `E_0233` answer arrived.
    AntwortErhalten {
        /// 21030 (Zustimmung) or 21031 (Ablehnung), as the IFTSTA carried it.
        pruefidentifikator: Pruefidentifikator,
        /// `E_0233` `A01`–`A04`.
        antwort_code: String,
        /// Reference of the inbound IFTSTA.
        message_ref: MessageRef,
    },
    /// A further delivery of an accepted business message supplies a new protocol receipt.
    ErneutEmpfangen {
        /// PID of the replayed announcement or answer.
        pruefidentifikator: Pruefidentifikator,
        /// UNH reference to acknowledge on this delivery.
        message_ref: MessageRef,
    },
    /// The gMSB queued one 21029 per notice recipient in this transaction.
    MarktpartnerinformationBeauftragt {
        /// Preflighted recipients and price reference.
        information: Marktpartnerinformation,
        /// Field report for a continued installation attempt.
        continuation: Option<ContinuedAttempt>,
    },
    /// The gMSB received the wMSB’s addressed step-6 failure.
    WmsbFailureReceived {
        /// Accepted report and original receipt date.
        failure: WmsbFailure,
        /// Protocol receipt.
        message_ref: MessageRef,
    },
    /// The rollout failed on site (21027, Kap. 3.5.2 Nr. 6).
    ScheiternGemeldet {
        /// Human-readable reason, for the audit trail.
        reason: String,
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

impl EventPayload for ErsteinbauEvent {
    fn event_type(&self) -> &'static str {
        match self {
            Self::MarktpartnerinformationBeauftragt { .. } => {
                "WimErsteinbauMarktpartnerinformationBeauftragt"
            }
            Self::WmsbDeliveryConfirmed { .. } => "WimErsteinbauWmsbDeliveryConfirmed",
            Self::WmsbFailureReceived { .. } => "WimErsteinbauWmsbFailureReceived",
            Self::ErneutEmpfangen { .. } => "WimErsteinbauErneutEmpfangen",
            Self::InformationEmpfangen(_) => "WimErsteinbauInformationEmpfangen",
            Self::VorabinformationEmpfangen { .. } => "WimErsteinbauVorabinformationEmpfangen",
            Self::VorabinformationGesendet { .. } => "WimErsteinbauVorabinformationGesendet",
            Self::AntwortGesendet { .. } => "WimErsteinbauAntwortGesendet",
            Self::AntwortErhalten { .. } => "WimErsteinbauAntwortErhalten",
            Self::ScheiternGemeldet { .. } => "WimErsteinbauScheiternGemeldet",
            Self::Rejected { .. } => "WimErsteinbauRejected",
            Self::DeadlineExpired { .. } => "WimErsteinbauDeadlineExpired",
        }
    }

    fn verlauf(&self) -> Option<Verlauf> {
        match self {
            Self::VorabinformationEmpfangen { message_ref, .. }
            | Self::InformationEmpfangen(EmpfangeneInformation { message_ref, .. }) => {
                Some(Verlauf {
                    richtung: Richtung::Eingang,
                    pid: Some(VORABINFORMATION_PID),
                    message_ref: Some(message_ref.as_str().to_owned()),
                })
            }
            Self::VorabinformationGesendet { message_ref, .. } => Some(Verlauf {
                richtung: Richtung::Ausgang,
                pid: None,
                message_ref: Some(message_ref.as_str().to_owned()),
            }),
            // The 21027 Scheitermeldung: `MeldeScheitern` always enqueues it
            // to the gMSB, so it leaves this party.
            Self::WmsbFailureReceived { message_ref, .. } => Some(Verlauf {
                richtung: Richtung::Eingang,
                pid: Some(SCHEITERN_PID),
                message_ref: Some(message_ref.as_str().to_owned()),
            }),
            Self::ScheiternGemeldet { .. } => Some(Verlauf {
                richtung: Richtung::Ausgang,
                pid: None,
                message_ref: None,
            }),
            // Only `DispatchAntwort` emits it, and only on the wMSB side: the
            // answer leaves this party. The event carries no reference of its
            // own — the outbound IFTSTA's is assigned at rendering.
            Self::AntwortGesendet {
                pruefidentifikator, ..
            } => Some(Verlauf {
                richtung: Richtung::Ausgang,
                pid: Some(pruefidentifikator.as_u32()),
                message_ref: None,
            }),
            // Only `ReceiveAntwort` emits it, on the gMSB side.
            Self::AntwortErhalten {
                pruefidentifikator,
                message_ref,
                ..
            }
            | Self::ErneutEmpfangen {
                pruefidentifikator,
                message_ref,
            } => Some(Verlauf {
                richtung: Richtung::Eingang,
                pid: Some(pruefidentifikator.as_u32()),
                message_ref: Some(message_ref.as_str().to_owned()),
            }),
            Self::WmsbDeliveryConfirmed { .. }
            | Self::MarktpartnerinformationBeauftragt { .. }
            | Self::Rejected { .. }
            | Self::DeadlineExpired { .. } => None,
        }
    }

    /// Both answers carry an `E_0233` code; the workflow answers from that one
    /// tree.
    fn antwort(&self) -> Option<Antwortcode> {
        match self {
            Self::AntwortGesendet { antwort_code, .. }
            | Self::AntwortErhalten { antwort_code, .. } => {
                Some(Antwortcode::new(antwort_code.clone(), Some(ERSTEINBAU_EBD)))
            }
            _ => None,
        }
    }
}

// ── Domain state ──────────────────────────────────────────────────────────────

/// Which of the two Messstellenbetreiber this party is in the Vorgang.
///
/// Fixed by the event that opened it, and the only thing that tells a
/// 21030/21031 the wMSB owes (WiM Teil 1 Kap. 3.5.2 Nr. 2) from one the gMSB
/// receives: the same `Angekuendigt` state is held on both sides.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Seite {
    /// This party sent the Vorabinformation and awaits the answer.
    Gmsb,
    /// This party received the Vorabinformation and owes the answer.
    Wmsb,
}

/// Business data carried from the first event onwards.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ErsteinbauData {
    /// Confirmed receipt of this sender's announcement by its wMSB.
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub wmsb_received_at: Option<time::OffsetDateTime>,
    /// wMSB failure received after its A02 decision.
    pub wmsb_failure: Option<WmsbFailure>,
    /// Original reason and cutoff for a shortened gMSB notice.
    pub short_notice: Option<ShortNotice>,
    /// Last continued installation reported to LF and NB.
    pub continuation: Option<ContinuedAttempt>,
    /// Whether the gMSB has atomically queued the regular LF/NB notices.
    pub information_beauftragt: bool,
    /// Which side of the Vorgang this party is on.
    pub seite: Seite,
    /// The Messlokation.
    pub melo_id: MeLo,
    /// The grundzuständiger MSB — sender on the inbound branch, this party on
    /// the outbound one.
    pub gmsb: MarktpartnerCode,
    /// The wettbewerblicher MSB — this party on the inbound branch.
    pub wmsb: MarktpartnerCode,
    /// The planned Umstellungszeitpunkt the Vorabinformation names.
    pub umstellungszeitpunkt: time::Date,
    /// Reference of the IFTSTA that opened the Vorgang.
    pub message_ref: MessageRef,
    /// The received 21029's `BGM` and `CNI`, which the 21030/21031 name in
    /// `SG15 RFF+ACW` / `RFF+ADY` (IFTSTA AHB 2.1 Kap. 6.7, S. 33).
    pub vorabinformation: IftstaReferenz,
}

impl ErsteinbauData {
    fn information_cutoff(&self) -> Result<time::Date, WorkflowError> {
        match &self.short_notice {
            Some(evidence) => Ok(evidence.inform_by),
            None => latest_information_day(self.umstellungszeitpunkt),
        }
    }
}

/// State of an Ersteinbau process.
///
/// ```text
/// New ─┬─ VorabinformationEmpfangen ─▶ Angekündigt ─┬─ Zugestimmt (A03)
///      │  (inbound, we are the wMSB)                ├─ Eigenausbau (A02) ─▶ Gescheitert
///      │                                            └─ Abgelehnt (A01, A04)
///      └─ VorabinformationGesendet ──▶ Angekündigt
///         (outbound, we are the gMSB)
/// ```
///
/// Both branches share `Angekündigt` because the three-Werktage window is the
/// same fact from either side: the wMSB owes the answer, the gMSB awaits it,
/// and neither may roll out until it arrives. [`ErsteinbauData::seite`] keeps
/// the two apart: the wMSB answers with `DispatchAntwort` (`AntwortGesendet`,
/// outbound), the gMSB records the answer with `ReceiveAntwort`
/// (`AntwortErhalten`, inbound).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, Default)]
#[serde(tag = "status", content = "data")]
pub enum ErsteinbauState {
    /// No events yet.
    #[default]
    New,
    /// The LF or NB has received its notice and owes no reply.
    Informiert(EmpfangeneInformation),
    /// The Vorabinformation is out; the wMSB owes an answer in 3 Werktagen.
    Angekuendigt(ErsteinbauData),
    /// `A03` — the wMSB waived its Selbsteinbau; the gMSB may fit the iMS.
    Zugestimmt(ErsteinbauData),
    /// `A02` — the wMSB plans its own Selbsteinbau. The gMSB may **not** fit
    /// the iMS; the wMSB reports its change by Stammdatenänderung (WiM Teil 1
    /// Kap. 3.5.2 Nr. 5) or its failure by 21027 (Nr. 6).
    Eigenausbau(ErsteinbauData),
    /// `A01` or `A04`. The gMSB may **not** fit the iMS.
    Abgelehnt {
        /// Original announcement to which the answer belongs.
        daten: ErsteinbauData,
        /// The `E_0233` code, or `None` when no code was stated.
        antwort_code: Option<String>,
        /// Why, for the operator queue.
        reason: String,
    },
    /// The wMSB's own Selbsteinbau failed (21027, WiM Teil 1 Kap. 3.5.2 Nr. 6).
    Gescheitert {
        /// Announcement for which the wMSB reported failure.
        daten: ErsteinbauData,
        /// Why.
        reason: String,
    },
    /// Terminal failure before any answer — a malformed Vorabinformation.
    Rejected {
        /// Reason.
        reason: String,
    },
    /// A window lapsed while the process still waited in `offen`, and no
    /// Festlegung gives that lapse an outcome.
    ///
    /// WiM Teil 1 Kap. 3.5.2 Nr. 2 gives the wMSB until the 3. WT nach dem ÜT and no consequence of missing it; the rollout stays blocked meanwhile. The lapse is a Frist breach for the operator to act on,
    /// not a rejection: every command `offen` accepts is still accepted — a
    /// late answer is still an answer — and the next event moves the process
    /// on from `offen`.
    FristAbgelaufen {
        /// Label of the lapsed window.
        label: String,
        /// The state the process was waiting in.
        offen: Box<ErsteinbauState>,
    },
}

impl ErsteinbauState {
    /// An accepted 21029 keeps its BGM/CNI receipt key after a decision or lapse.
    #[must_use]
    pub fn occupies_announcement_key(&self) -> bool {
        !matches!(self, Self::Rejected { .. })
    }

    /// Last LF/NB sending day under this Vorgang's recorded notice conditions.
    ///
    /// # Errors
    /// Returns an error when no notice is pending or the cutoff is outside the calendar.
    #[must_use = "check the cutoff before resolving recipients or queuing notices"]
    pub fn information_deadline(&self) -> Result<time::Date, WorkflowError> {
        let data = self.offen().pending_information().ok_or_else(|| {
            WorkflowError::invalid_state("pending market partner notices", self.label())
        })?;
        data.information_cutoff()
    }

    /// Original announcement eligible to continue after the gMSB visit or an addressed wMSB failure.
    #[must_use]
    pub fn notified_installation(&self) -> Option<&ErsteinbauData> {
        match self.offen() {
            Self::Eigenausbau(data)
                if data.seite == Seite::Gmsb
                    && data.information_beauftragt
                    && data.wmsb_failure.is_some() =>
            {
                Some(data)
            }
            Self::Zugestimmt(data) if data.seite == Seite::Gmsb && data.information_beauftragt => {
                Some(data)
            }
            _ => None,
        }
    }

    /// Validate the visit against the last announced installation and retain the original eight-week limit.
    ///
    /// # Errors
    /// Returns an error for an unreported installation or an inconsistent field report.
    #[must_use = "check the notice window before dispatch"]
    pub fn continued_information_deadline(
        &self,
        evidence: &ContinuedAttempt,
        sent_on: time::Date,
    ) -> Result<time::Date, WorkflowError> {
        let data = self
            .notified_installation()
            .ok_or_else(|| WorkflowError::invalid_state("notified installation", self.label()))?;
        match (&data.wmsb_failure, &evidence.wmsb_request) {
            (None, None) => {}
            (Some(failure), Some(request))
                if failure.reference == request.failure_reference
                    && failure.received_on <= sent_on
                    && evidence.attempted_on <= failure.received_on
                    && !request.request_ref.trim().is_empty()
                    && request.request_ref.trim() == request.request_ref
                    && data
                        .continuation
                        .as_ref()
                        .and_then(|last| last.wmsb_request.as_ref())
                        .is_none_or(|last| last.failure_reference != request.failure_reference) => {
            }
            _ => {
                return Err(WorkflowError::rejected(
                    "the wMSB continuation request must name its recorded 21027",
                ));
            }
        }
        let planned = data
            .continuation
            .as_ref()
            .map_or(data.umstellungszeitpunkt, |last| last.next_installation);
        if evidence.field_report.trim().is_empty()
            || evidence.field_report.trim() != evidence.field_report
            || evidence.attempted_on < planned
            || evidence.attempted_on > sent_on
            || evidence.next_installation <= sent_on
            || data
                .continuation
                .as_ref()
                .is_some_and(|last| last.field_report == evidence.field_report)
        {
            return Err(WorkflowError::rejected(
                "the continuation needs a new field report for an unsuccessful planned visit and a later installation date",
            ));
        }
        data.umstellungszeitpunkt
            .checked_add(time::Duration::weeks(8))
            .ok_or_else(|| {
                WorkflowError::rejected("continuation cutoff outside the supported calendar")
            })
    }

    /// Stable label for the current variant.
    #[must_use]
    pub fn label(&self) -> &'static str {
        match self {
            Self::New => "New",
            Self::Informiert(_) => "Informiert",
            Self::Angekuendigt(_) => "Angekuendigt",
            Self::Zugestimmt(_) => "Zugestimmt",
            Self::Eigenausbau(_) => "Eigenausbau",
            Self::Abgelehnt { .. } => "Abgelehnt",
            Self::Gescheitert { .. } => "Gescheitert",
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

    // WiM Teil 1 Kap. 3.5.2 Nr. 2–4, pp. 62–64: only retained Bestandsschutz ends the process here.
    /// Original announcement for which the gMSB still owes LF/NB notices.
    #[must_use]
    pub fn pending_information(&self) -> Option<&ErsteinbauData> {
        let data = match self {
            Self::Zugestimmt(data) | Self::Eigenausbau(data) => data,
            Self::Abgelehnt {
                daten,
                antwort_code: Some(code),
                ..
            } if code == "A04" => daten,
            _ => return None,
        };
        (data.seite == Seite::Gmsb && !data.information_beauftragt).then_some(data)
    }

    /// Whether the gMSB is cleared to fit the iMS.
    ///
    /// Only an explicit `A03` clears it. Silence does not, and neither does
    /// `A04` — see the module note.
    #[must_use]
    pub const fn rollout_freigegeben(&self) -> bool {
        matches!(self, Self::Zugestimmt(_))
    }
}

impl mako_engine::workflow::OccupiesBusinessKey for ErsteinbauState {
    fn occupies_business_key(&self) -> bool {
        let open = self.offen();
        matches!(open, Self::Angekuendigt(_)) || open.pending_information().is_some()
    }
}

// ── Domain commands ───────────────────────────────────────────────────────────

/// Commands for the Ersteinbau workflow.
#[derive(Clone)]
#[cfg_attr(feature = "testing", derive(serde::Serialize, serde::Deserialize))]
pub enum ErsteinbauCommand {
    /// Record the verified delivery of the original request.
    ConfirmWmsbDelivery {
        /// Original announcement document number.
        document: MessageRef,
        /// Recipient named by the delivery evidence.
        recipient: MarktpartnerCode,
        /// First confirmed receipt.
        received_at: time::OffsetDateTime,
    },
    /// Inbound IFTSTA 21029 from the gMSB, addressed by the recipient MP-ID.
    ReceiveVorabinformation {
        /// Must be [`VORABINFORMATION_PID`].
        pid: Pruefidentifikator,
        /// MP-ID of the grundzuständiger MSB.
        gmsb: MarktpartnerCode,
        /// MP-ID addressed in NAD+MR.
        empfaenger: MarktpartnerCode,
        /// LF or NB receives information. The wMSB owes an answer.
        information_an: Option<Informationsempfaenger>,
        /// The Messlokation.
        melo_id: MeLo,
        /// The planned Umstellungszeitpunkt.
        umstellungszeitpunkt: time::Date,
        /// EDIFACT message reference.
        message_ref: MessageRef,
        /// The 21029's `BGM` DE 1004 and `CNI` DE 1490.
        referenz: IftstaReferenz,
        /// `true` if the IFTSTA passed AHB validation.
        validation_passed: bool,
        /// Validation issues, for the `Rejected` event.
        validation_errors: Vec<String>,
    },
    /// Send an IFTSTA 21029 — this party is the gMSB.
    ///
    /// The Vorlauffrist („3 Monate und 3 WT vor dem geplanten Umstellungs­
    /// zeitpunkt", Kap. 3.5.2 Nr. 1) is checked by the caller against
    /// `mako_fristen::vorlauf::vorlauf("wim.vorabinformation-ersteinbau-ims")`;
    /// a workflow cannot know today's date.
    SendVorabinformation {
        /// Berlin sending date captured at the command boundary.
        sent_on: time::Date,
        /// Case evidence when the gMSB shortens the regular notice period.
        short_notice: Option<ShortNotice>,
        /// MP-ID of this party.
        gmsb: MarktpartnerCode,
        /// MP-ID of the wettbewerblicher MSB.
        wmsb: MarktpartnerCode,
        /// The Messlokation.
        melo_id: MeLo,
        /// The planned Umstellungszeitpunkt.
        umstellungszeitpunkt: time::Date,
        /// EDIFACT message reference.
        message_ref: MessageRef,
    },
    /// Send the wMSB's `E_0233` answer to the gMSB — this party is the wMSB.
    ///
    /// The code's **cluster** picks 21030 or 21031 — never a boolean beside it.
    DispatchAntwort {
        /// `E_0233` `A01`–`A04`.
        antwort_code: String,
    },
    /// Inbound IFTSTA 21030/21031 from the wMSB — this party is the gMSB.
    ///
    /// Records the answer and sends nothing: the gMSB is the answer's
    /// recipient (WiM Teil 1 Kap. 3.5.2 Nr. 2).
    ReceiveAntwort {
        /// BGM/CNI of the announcement named by ACW and ADY.
        referenz: IftstaReferenz,
        /// MP-ID of the responding wMSB from NAD+MS.
        wmsb: MarktpartnerCode,
        /// MP-ID of the addressed gMSB from NAD+MR.
        gmsb: MarktpartnerCode,
        /// [`ZUSTIMMUNG_PID`] or [`ABLEHNUNG_PID`], as the IFTSTA carried it.
        pid: Pruefidentifikator,
        /// `E_0233` `A01`–`A04`.
        antwort_code: String,
        /// EDIFACT message reference.
        message_ref: MessageRef,
    },
    /// Queue the gMSB's LF and NB notices for the approved regular new start.
    InformiereMarktpartner {
        /// Evidence for a subsequent installation attempt.
        continuation: Option<ContinuedAttempt>,
        /// gMSB issuing the command.
        gmsb: MarktpartnerCode,
        /// Marktd's recipients and the operator's LF price reference.
        information: Marktpartnerinformation,
        /// Berlin date when the operator requests dispatch.
        versandtag: time::Date,
    },
    /// Receive the failure of the wMSB's announced Eigenausbau.
    ReceiveWmsbFailure {
        /// gMSB addressed by NAD+MR.
        gmsb: MarktpartnerCode,
        /// wMSB named by NAD+MS.
        wmsb: MarktpartnerCode,
        /// Messlokation named by LOC+172.
        melo: MeLo,
        /// Received BGM/CNI, reason and Berlin receipt day.
        failure: WmsbFailure,
        /// Protocol receipt.
        message_ref: MessageRef,
    },
    /// The rollout failed on site — IFTSTA 21027 (Kap. 3.5.2 Nr. 6).
    MeldeScheitern {
        /// `SG15 STS` DE 9013 — [`SCHEITERN_GRUENDE`]: `Z74` kein Zugang or
        /// `Z75` Kommunikationsstörung.
        grund: String,
        /// Why, for the audit trail.
        reason: String,
        /// The NB of the Messlokation — a 21027 goes to it too; `None` when
        /// nobody resolved it, which escalates by name.
        nb: Option<MarktpartnerCode>,
        /// The LF of its Marktlokation — the 21025; `None` escalates.
        lf: Option<MarktpartnerCode>,
    },
    /// A registered deadline fired.
    TimeoutExpired {
        /// Unique deadline ID.
        deadline_id: DeadlineId,
        /// Deadline label.
        label: Box<str>,
    },
}

impl CommandPayload for ErsteinbauCommand {}

// ── Workflow ──────────────────────────────────────────────────────────────────

/// The WiM Ersteinbau workflow (IFTSTA 21029 → 21030 / 21031).
pub struct WimErsteinbauWorkflow;

/// Resolve an `E_0233` code and the answer PID its cluster puts it on.
fn antwort_pid(
    antwort_code: &str,
) -> Result<(&'static mako_pruefung::codes::AntwortCode, u32), WorkflowError> {
    let code = mako_pruefung::codes::lookup(ERSTEINBAU_EBD, antwort_code).ok_or_else(|| {
        WorkflowError::rejected(format!(
            "Antwortcode {antwort_code:?} is not published in {ERSTEINBAU_EBD}"
        ))
    })?;
    let zustimmung = code.ist_zustimmung().ok_or_else(|| {
        WorkflowError::rejected(format!("{} sits off the agreement axis", code.code))
    })?;
    Ok((
        code,
        if zustimmung {
            ZUSTIMMUNG_PID
        } else {
            ABLEHNUNG_PID
        },
    ))
}

/// The one guard a fired deadline passes: is the window `label` names still
/// open in `state`?
///
/// The wMSB's answer window is open while the Vorabinformation is unanswered
/// (`Angekuendigt`).
fn window_open(label: &str, state: &ErsteinbauState) -> bool {
    match label {
        ANTWORT_WINDOW_LABEL => {
            matches!(state, ErsteinbauState::Angekuendigt(data) if data.seite == Seite::Wmsb || data.wmsb_received_at.is_some())
        }
        INFORMATION_WINDOW_LABEL => state.pending_information().is_some(),
        _ => false,
    }
}

impl Workflow for WimErsteinbauWorkflow {
    type State = ErsteinbauState;
    type Event = ErsteinbauEvent;
    type Command = ErsteinbauCommand;

    const DEADLINE_LABELS: &'static [&'static str] =
        &[ANTWORT_WINDOW_LABEL, INFORMATION_WINDOW_LABEL];
    const FRIST_LABELS: &'static [&'static str] = Self::DEADLINE_LABELS;

    fn on_deadline(
        deadline: &mako_engine::deadline::Deadline,
        state: &Self::State,
    ) -> Option<Self::Command> {
        window_open(deadline.label(), state).then(|| ErsteinbauCommand::TimeoutExpired {
            deadline_id: deadline.deadline_id(),
            label: deadline.label().into(),
        })
    }

    fn apply(state: Self::State, event: &Self::Event) -> Self::State {
        if matches!(event, ErsteinbauEvent::WmsbDeliveryConfirmed { .. })
            && let ErsteinbauState::FristAbgelaufen { label, offen } = state
        {
            return ErsteinbauState::FristAbgelaufen {
                label,
                offen: Box::new(Self::apply(*offen, event)),
            };
        }
        // A lapsed window leaves the process waiting where it was; the next
        // event moves it on from there.
        let state = match state {
            ErsteinbauState::FristAbgelaufen { offen, .. }
                if !matches!(event, ErsteinbauEvent::ErneutEmpfangen { .. }) =>
            {
                *offen
            }
            other => other,
        };
        match event {
            ErsteinbauEvent::ErneutEmpfangen { .. } => state,
            ErsteinbauEvent::WmsbDeliveryConfirmed { received_at } => {
                let mut state = state;
                match &mut state {
                    ErsteinbauState::Angekuendigt(data)
                    | ErsteinbauState::Zugestimmt(data)
                    | ErsteinbauState::Eigenausbau(data)
                    | ErsteinbauState::Abgelehnt { daten: data, .. } => {
                        data.wmsb_received_at = Some(*received_at);
                    }
                    _ => {}
                }
                state
            }
            ErsteinbauEvent::MarktpartnerinformationBeauftragt { continuation, .. } => {
                let mut state = state;
                match &mut state {
                    ErsteinbauState::Zugestimmt(d)
                    | ErsteinbauState::Eigenausbau(d)
                    | ErsteinbauState::Abgelehnt { daten: d, .. } => {
                        d.information_beauftragt = true;
                        d.continuation.clone_from(continuation);
                    }
                    _ => {}
                }
                state
            }
            ErsteinbauEvent::InformationEmpfangen(info) => {
                ErsteinbauState::Informiert(info.clone())
            }
            ErsteinbauEvent::VorabinformationEmpfangen {
                melo_id,
                gmsb,
                wmsb,
                umstellungszeitpunkt,
                message_ref,
                referenz,
            } => ErsteinbauState::Angekuendigt(ErsteinbauData {
                wmsb_received_at: None,
                information_beauftragt: false,
                wmsb_failure: None,
                continuation: None,
                short_notice: None,
                vorabinformation: referenz.clone(),
                seite: Seite::Wmsb,
                melo_id: melo_id.clone(),
                gmsb: gmsb.clone(),
                wmsb: wmsb.clone(),
                umstellungszeitpunkt: *umstellungszeitpunkt,
                message_ref: message_ref.clone(),
            }),
            ErsteinbauEvent::VorabinformationGesendet {
                short_notice,
                melo_id,
                wmsb,
                umstellungszeitpunkt,
                message_ref,
                gmsb,
            } => ErsteinbauState::Angekuendigt(ErsteinbauData {
                wmsb_received_at: None,
                information_beauftragt: false,
                wmsb_failure: None,
                continuation: None,
                short_notice: short_notice.clone(),
                vorabinformation: IftstaReferenz {
                    dokumentennummer: message_ref.as_str().into(),
                    vorgangsnummer: "1".into(),
                },
                seite: Seite::Gmsb,
                melo_id: melo_id.clone(),
                gmsb: gmsb.clone(),
                wmsb: wmsb.clone(),
                umstellungszeitpunkt: *umstellungszeitpunkt,
                message_ref: message_ref.clone(),
            }),
            ErsteinbauEvent::AntwortGesendet {
                pruefidentifikator,
                antwort_code,
            }
            | ErsteinbauEvent::AntwortErhalten {
                pruefidentifikator,
                antwort_code,
                ..
            } => match state {
                ErsteinbauState::Angekuendigt(d) => {
                    if pruefidentifikator.as_u32() == ZUSTIMMUNG_PID {
                        ErsteinbauState::Zugestimmt(d)
                    } else if antwort_code == SELBSTEINBAU_CODE {
                        ErsteinbauState::Eigenausbau(d)
                    } else {
                        ErsteinbauState::Abgelehnt {
                            daten: d,
                            antwort_code: Some(antwort_code.clone()),
                            reason: format!(
                                "E_0233 {antwort_code} — der Ersteinbau eines iMS durch den gMSB \
                                 darf nicht erfolgen"
                            ),
                        }
                    }
                }
                other => other,
            },
            ErsteinbauEvent::WmsbFailureReceived { failure, .. } => match state {
                ErsteinbauState::Eigenausbau(mut data) => {
                    data.wmsb_failure = Some(failure.clone());
                    ErsteinbauState::Eigenausbau(data)
                }
                other => other,
            },
            ErsteinbauEvent::ScheiternGemeldet { reason } => match state {
                ErsteinbauState::Eigenausbau(daten) => ErsteinbauState::Gescheitert {
                    daten,
                    reason: reason.clone(),
                },
                other => other,
            },
            ErsteinbauEvent::Rejected { reason } => ErsteinbauState::Rejected {
                reason: reason.clone(),
            },
            // An unanswered Vorabinformation blocks the rollout exactly as an
            // `A04` does: the gMSB never received the wMSB's waiver, so there
            // is nothing to install against.
            ErsteinbauEvent::DeadlineExpired { label, .. } => match state {
                _ if window_open(label, &state) => ErsteinbauState::FristAbgelaufen {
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
            ErsteinbauCommand::ConfirmWmsbDelivery {
                document,
                recipient,
                received_at,
            } => {
                let data = match state {
                    ErsteinbauState::Angekuendigt(data)
                    | ErsteinbauState::Zugestimmt(data)
                    | ErsteinbauState::Eigenausbau(data)
                    | ErsteinbauState::Abgelehnt { daten: data, .. } => data,
                    _ => {
                        return Err(WorkflowError::invalid_state(
                            "addressed gMSB announcement",
                            state.label(),
                        ));
                    }
                };
                if data.seite != Seite::Gmsb
                    || data.wmsb != recipient
                    || data.message_ref != document
                {
                    return Err(WorkflowError::rejected(
                        "delivery does not identify this wMSB announcement",
                    ));
                }
                if let Some(first) = data.wmsb_received_at {
                    return if first == received_at {
                        Ok(vec![].into())
                    } else {
                        Err(WorkflowError::rejected(
                            "the wMSB receipt is already anchored",
                        ))
                    };
                }
                let deadlines = if matches!(state, ErsteinbauState::Angekuendigt(_)) {
                    vec![mako_engine::workflow::PendingDeadline::new(
                        ANTWORT_WINDOW_LABEL,
                        antwort_deadline(received_at).ok_or_else(|| {
                            WorkflowError::rejected("unsupported wMSB receipt date")
                        })?,
                    )]
                } else {
                    vec![]
                };
                let notice = PendingOutbox::new("ProcessDelivered", "", serde_json::json!({
                    "pid": VORABINFORMATION_PID, "melo_id": data.melo_id, "own_mp_id": data.gmsb,
                    "partner_mp_id": recipient, "empfaengerrolle": "MSB", "own_role": "MSB",
                    "answer_context": "expected", "sparte": "STROM", "document_number": document,
                })).caused_by(0);
                Ok(WorkflowOutput::with_outbox_and_deadlines(
                    vec![ErsteinbauEvent::WmsbDeliveryConfirmed { received_at }],
                    vec![notice],
                    deadlines,
                ))
            }
            ErsteinbauCommand::ReceiveVorabinformation {
                pid,
                gmsb,
                empfaenger,
                information_an,
                melo_id,
                umstellungszeitpunkt,
                message_ref,
                referenz,
                validation_passed,
                validation_errors,
            } => {
                if pid.as_u32() != VORABINFORMATION_PID {
                    return Err(WorkflowError::rejected(format!(
                        "PID {} is not the Vorabinformation zum Ersteinbau ({VORABINFORMATION_PID})",
                        pid.as_u32()
                    )));
                }
                if !validation_passed {
                    if !matches!(state, ErsteinbauState::New) {
                        return Err(WorkflowError::rejected("invalid redelivery"));
                    }
                    return Ok(vec![ErsteinbauEvent::Rejected {
                        reason: validation_errors.join("; "),
                    }]
                    .into());
                }
                // A new UNH may redeliver the same BGM/CNI after a decision or a lapse.
                if gmsb == empfaenger {
                    return Err(WorkflowError::rejected(
                        "the gMSB and the 21029 recipient need distinct MP-IDs",
                    ));
                }
                let replay = match state {
                    ErsteinbauState::Informiert(info) => {
                        information_an.as_ref() == Some(&info.rolle)
                            && (info.melo_id == melo_id
                                && info.gmsb == gmsb
                                && info.empfaenger == empfaenger
                                && info.umstellungszeitpunkt == umstellungszeitpunkt
                                && info.referenz == referenz)
                    }
                    ErsteinbauState::Angekuendigt(data)
                    | ErsteinbauState::Zugestimmt(data)
                    | ErsteinbauState::Eigenausbau(data)
                    | ErsteinbauState::Abgelehnt { daten: data, .. }
                    | ErsteinbauState::Gescheitert { daten: data, .. } => {
                        information_an.is_none()
                            && data.seite == Seite::Wmsb
                            && data.melo_id == melo_id
                            && data.gmsb == gmsb
                            && data.wmsb == empfaenger
                            && data.umstellungszeitpunkt == umstellungszeitpunkt
                            && data.vorabinformation == referenz
                    }
                    _ => false,
                };
                if replay {
                    return Ok(vec![ErsteinbauEvent::ErneutEmpfangen {
                        pruefidentifikator: pid,
                        message_ref,
                    }]
                    .into());
                }
                if !matches!(state, ErsteinbauState::New) {
                    return Err(WorkflowError::invalid_state(
                        "New or identical announcement",
                        state.label(),
                    ));
                }
                let (role, kind) = match information_an {
                    Some(Informationsempfaenger::Lieferant { .. }) => ("LF", "ProcessCompleted"),
                    Some(Informationsempfaenger::Netzbetreiber) => ("NB", "ProcessCompleted"),
                    None => ("MSB", "ProcessInitiated"),
                };
                let notification = PendingOutbox::new(
                    kind,
                    "",
                    serde_json::json!({
                        "pid": VORABINFORMATION_PID, "melo_id": melo_id, "sender_mp_id": gmsb,
                        "empfaengerrolle": role, "own_role": role, "own_mp_id": empfaenger, "sparte": "STROM", "partner_mp_id": gmsb,
                        "answer_context": if information_an.is_some() { "informational" } else { "owed" },
                        "vorabinformation_ref": referenz.dokumentennummer, "vorgangsnummer": referenz.vorgangsnummer,
                    }),
                )
                .caused_by(0);
                let event = if let Some(rolle) = information_an {
                    ErsteinbauEvent::InformationEmpfangen(EmpfangeneInformation {
                        melo_id,
                        gmsb,
                        empfaenger,
                        rolle,
                        umstellungszeitpunkt,
                        message_ref,
                        referenz,
                    })
                } else {
                    ErsteinbauEvent::VorabinformationEmpfangen {
                        melo_id,
                        gmsb,
                        wmsb: empfaenger,
                        umstellungszeitpunkt,
                        message_ref,
                        referenz,
                    }
                };
                Ok(WorkflowOutput::with_outbox(vec![event], vec![notification]))
            }

            ErsteinbauCommand::SendVorabinformation {
                short_notice,
                sent_on,
                gmsb,
                wmsb,
                melo_id,
                umstellungszeitpunkt,
                message_ref,
            } => {
                if !matches!(state, ErsteinbauState::New) {
                    return Err(WorkflowError::invalid_state("New", state.label()));
                }
                if gmsb == wmsb {
                    return Err(WorkflowError::rejected(
                        "the gMSB and wMSB need distinct MP-IDs",
                    ));
                }
                if let Some(evidence) = &short_notice {
                    evidence.validate(sent_on, umstellungszeitpunkt)?;
                }
                let payload = IftstaPayload {
                    pid: VORABINFORMATION_PID,
                    document_id: Some(message_ref.as_str().to_owned()),
                    sender: Some(gmsb.as_str().to_owned()),
                    receiver: Some(wmsb.as_str().to_owned()),
                    melo: Some(melo_id.as_str().to_owned()),
                    umstellungszeitpunkt: Some(edifact_date(umstellungszeitpunkt)),
                    ..Default::default()
                };
                let opened = PendingOutbox::new("ProcessInitiated", "", serde_json::json!({
                    "pid": VORABINFORMATION_PID, "melo_id": melo_id, "empfaengerrolle": "MSB", "sparte": "STROM",
                    "own_role": "MSB", "own_mp_id": gmsb, "partner_mp_id": wmsb, "answer_context": "expected",
                    "vorabinformation_ref": message_ref, "vorgangsnummer": "1",
                })).caused_by(0);
                Ok(WorkflowOutput::with_outbox(
                    vec![ErsteinbauEvent::VorabinformationGesendet {
                        short_notice,
                        melo_id,
                        gmsb,
                        wmsb: wmsb.clone(),
                        umstellungszeitpunkt,
                        message_ref,
                    }],
                    vec![
                        PendingOutbox::typed(wmsb.as_str(), &payload).caused_by(0),
                        opened,
                    ],
                ))
            }

            ErsteinbauCommand::DispatchAntwort { antwort_code } => {
                let ErsteinbauState::Angekuendigt(data) = state else {
                    return Err(WorkflowError::invalid_state("Angekuendigt", state.label()));
                };
                // The answer is the wMSB's to give and goes to the gMSB; a
                // gMSB sending it would address its own MP-ID.
                if data.seite != Seite::Wmsb {
                    return Err(WorkflowError::rejected(
                        "the E_0233 answer is the wMSB's (WiM Teil 1 Kap. 3.5.2 Nr. 2); \
                         the gMSB records the one it receives with ReceiveAntwort",
                    ));
                }
                let (code, antwort_pid) = antwort_pid(&antwort_code)?;
                // `SG15 RFF+ACW` / `RFF+ADY` — Muss: the answer names the
                // 21029 by its `BGM` and `CNI` (IFTSTA AHB 2.1 Kap. 6.7, S. 33).
                let vorab = &data.vorabinformation;
                let payload = IftstaPayload {
                    pid: antwort_pid,
                    sender: Some(data.wmsb.as_str().to_owned()),
                    receiver: Some(data.gmsb.as_str().to_owned()),
                    melo: Some(data.melo_id.as_str().to_owned()),
                    antwort_code: Some(code.code.to_owned()),
                    antwort_codeliste: Some(ERSTEINBAU_EBD.to_owned()),
                    referenz_nachricht: Some(vorab.dokumentennummer.clone()),
                    referenz_vorgang: Some(vorab.vorgangsnummer.clone()),
                    // `SG15 DTM+76` — the planned Umstellungszeitpunkt the
                    // 21029 named: Muss on the Zustimmung 21030, not in the
                    // 21031 column (Kap. 6.7, S. 33).
                    umstellungszeitpunkt: (antwort_pid == ZUSTIMMUNG_PID)
                        .then(|| edifact_date(data.umstellungszeitpunkt)),
                    ..Default::default()
                };
                Ok(WorkflowOutput::with_outbox(
                    vec![ErsteinbauEvent::AntwortGesendet {
                        pruefidentifikator: Pruefidentifikator::new(antwort_pid)
                            .map_err(WorkflowError::rejected)?,
                        antwort_code: code.code.to_owned(),
                    }],
                    vec![PendingOutbox::typed(data.gmsb.as_str(), &payload).caused_by(0), PendingOutbox::new("ProcessCompleted", "", serde_json::json!({
                        "pid": VORABINFORMATION_PID, "melo_id": data.melo_id, "empfaengerrolle": "MSB", "own_role": "MSB", "partner_mp_id": data.gmsb, "answer_context": "owed", "sparte": "STROM", "antwortcode": code.code, "codeliste": ERSTEINBAU_EBD,
                    })).caused_by(0)],
                ))
            }

            ErsteinbauCommand::ReceiveAntwort {
                referenz,
                wmsb,
                gmsb,
                pid,
                antwort_code,
                message_ref,
            } => {
                let (data, recorded_code) = match state {
                    ErsteinbauState::Angekuendigt(data) => (data, None),
                    ErsteinbauState::Zugestimmt(data) => (data, Some("A03")),
                    ErsteinbauState::Eigenausbau(data) => (data, Some("A02")),
                    ErsteinbauState::Abgelehnt {
                        daten,
                        antwort_code,
                        ..
                    } => (daten, antwort_code.as_deref()),
                    _ => {
                        return Err(WorkflowError::invalid_state(
                            "announced rollout",
                            state.label(),
                        ));
                    }
                };
                if data.seite != Seite::Gmsb {
                    return Err(WorkflowError::rejected(
                        "an inbound 21030/21031 answers a Vorabinformation this party sent; \
                         this Vorgang was opened by one it received",
                    ));
                }
                if data.gmsb != gmsb || data.wmsb != wmsb || referenz != data.vorabinformation {
                    return Err(WorkflowError::rejected(
                        "the answer parties or ACW/ADY references do not match the announced rollout",
                    ));
                }
                let (code, cluster_pid) = antwort_pid(&antwort_code)?;
                // IFTSTA AHB 2.1 Kap. 6.7 pins each code to its Anwendungsfall's
                // cluster; a 21030 carrying an Ablehnungscode says two things.
                if pid.as_u32() != cluster_pid {
                    return Err(WorkflowError::rejected(format!(
                        "E_0233 {} rides {cluster_pid}, not {}",
                        code.code,
                        pid.as_u32()
                    )));
                }
                if let Some(recorded) = recorded_code {
                    return if recorded == code.code {
                        Ok(vec![ErsteinbauEvent::ErneutEmpfangen {
                            pruefidentifikator: pid,
                            message_ref,
                        }]
                        .into())
                    } else {
                        Err(WorkflowError::rejected(
                            "the recorded answer differs from this redelivery",
                        ))
                    };
                }
                let event = ErsteinbauEvent::AntwortErhalten {
                    pruefidentifikator: pid,
                    antwort_code: code.code.to_owned(),
                    message_ref,
                };
                let answered = PendingOutbox::new(if code.code == "A01" { "ProcessCompleted" } else { "ProcessAnswered" }, "", serde_json::json!({
                    "pid": VORABINFORMATION_PID, "melo_id": data.melo_id, "empfaengerrolle": "MSB",
                    "own_role": "MSB", "partner_mp_id": data.wmsb, "answer_context": "expected", "sparte": "STROM",
                    "antwortcode": code.code, "codeliste": ERSTEINBAU_EBD,
                })).caused_by(0);
                if antwort_code != "A01" {
                    let due = data.information_cutoff()?;
                    return Ok(WorkflowOutput::with_outbox_and_deadline(
                        vec![event],
                        vec![answered],
                        mako_engine::workflow::PendingDeadline::new(
                            INFORMATION_WINDOW_LABEL,
                            mako_fristen::end_of_day_berlin(due),
                        ),
                    ));
                }
                Ok(WorkflowOutput::with_outbox(vec![event], vec![answered]))
            }

            ErsteinbauCommand::InformiereMarktpartner {
                continuation,
                gmsb,
                information,
                versandtag,
            } => {
                let (data, cutoff, planned) = if let Some(evidence) = &continuation {
                    let cutoff = state.continued_information_deadline(evidence, versandtag)?;
                    let data = state
                        .notified_installation()
                        .ok_or_else(|| WorkflowError::rejected("no notified installation"))?;
                    (data, cutoff, evidence.next_installation)
                } else {
                    let data = state.pending_information().ok_or_else(|| {
                        WorkflowError::invalid_state(
                            "pending market partner notices",
                            state.label(),
                        )
                    })?;
                    (data, data.information_cutoff()?, data.umstellungszeitpunkt)
                };
                if data.seite != Seite::Gmsb
                    || gmsb != data.gmsb
                    || information.lieferanten.is_empty()
                {
                    return Err(WorkflowError::rejected(
                        "the announcing gMSB and current LF are required",
                    ));
                }
                if versandtag > cutoff {
                    return Err(WorkflowError::rejected(format!(
                        "the LF/NB information for the recorded Umstellungszeitpunkt {} was due on {cutoff}",
                        data.umstellungszeitpunkt
                    )));
                }
                let notice = |receiver: &MarktpartnerCode, lf: bool| {
                    let payload = IftstaPayload {
                        pid: VORABINFORMATION_PID,
                        sender: Some(gmsb.as_str().to_owned()),
                        receiver: Some(receiver.as_str().to_owned()),
                        melo: Some(data.melo_id.as_str().to_owned()),
                        umstellungszeitpunkt: Some(edifact_date(planned)),
                        malo: lf.then(|| information.malo.as_str().to_owned()),
                        preisreferenz: lf.then(|| information.preisreferenz.clone()),
                        ..Default::default()
                    };
                    PendingOutbox::typed(receiver.as_str(), &payload).caused_by(0)
                };
                let completed = PendingOutbox::new("ProcessCompleted", "", serde_json::json!({
                    "pid": VORABINFORMATION_PID, "melo_id": data.melo_id, "empfaengerrolle": "MSB",
                    "own_role": "MSB", "partner_mp_id": data.wmsb, "answer_context": "expected", "sparte": "STROM",
                })).caused_by(0);
                let outbox = std::iter::once(notice(&information.nb, false))
                    .chain(information.lieferanten.iter().map(|lf| notice(lf, true)))
                    .chain(continuation.is_none().then_some(completed))
                    .collect();
                Ok(WorkflowOutput::with_outbox(
                    vec![ErsteinbauEvent::MarktpartnerinformationBeauftragt {
                        information,
                        continuation,
                    }],
                    outbox,
                ))
            }

            ErsteinbauCommand::ReceiveWmsbFailure {
                gmsb,
                wmsb,
                melo,
                failure,
                message_ref,
            } => {
                let ErsteinbauState::Eigenausbau(data) = state else {
                    return Err(WorkflowError::invalid_state(
                        "A02 Eigenausbau",
                        state.label(),
                    ));
                };
                if data.seite != Seite::Gmsb
                    || data.gmsb != gmsb
                    || data.wmsb != wmsb
                    || data.melo_id != melo
                    || !SCHEITERN_GRUENDE.contains(&failure.reason.as_str())
                    || failure.reference.dokumentennummer.is_empty()
                    || failure.reference.vorgangsnummer.is_empty()
                {
                    return Err(WorkflowError::rejected(
                        "the wMSB failure must address the gMSB and identify the original installation",
                    ));
                }
                if let Some(recorded) = &data.wmsb_failure {
                    if recorded.reference == failure.reference && recorded.reason == failure.reason
                    {
                        return Ok(vec![ErsteinbauEvent::ErneutEmpfangen {
                            pruefidentifikator: Pruefidentifikator::new(SCHEITERN_PID)
                                .map_err(WorkflowError::rejected)?,
                            message_ref,
                        }]
                        .into());
                    }
                    return Err(WorkflowError::rejected(
                        "a different wMSB failure is already recorded",
                    ));
                }
                Ok(vec![ErsteinbauEvent::WmsbFailureReceived {
                    failure,
                    message_ref,
                }]
                .into())
            }

            ErsteinbauCommand::MeldeScheitern {
                grund,
                reason,
                nb,
                lf,
            } => {
                // Kap. 3.5.2 Nr. 6: „Der MSB teilt das Scheitern seines
                // Gerätewechsels auf ein iMS mit" — the wMSB's own Selbsteinbau,
                // announced by `A02`. After `A03` the wMSB waived it and has no
                // change of its own to fail.
                let ErsteinbauState::Eigenausbau(data) = state else {
                    return Err(WorkflowError::invalid_state("Eigenausbau", state.label()));
                };
                // Nr. 6: „Der MSB teilt das Scheitern seines Gerätewechsels …
                // mit" — the wMSB, to the gMSB.
                if data.seite != Seite::Wmsb {
                    return Err(WorkflowError::rejected(
                        "the Scheitermeldung 21027 is the wMSB's (WiM Teil 1 Kap. 3.5.2 Nr. 6)",
                    ));
                }
                // `STS+Z15+Z13+<grund>` with no Codeliste, and no `SG25`:
                // that group rides only beside `A99:E_0286` (IFTSTA AHB 2.1
                // Kap. 6.4, S. 25–26, `[103]`, `[154]`).
                if !SCHEITERN_GRUENDE.contains(&grund.as_str()) {
                    return Err(WorkflowError::rejected(format!(
                        "the 21027 between two MSB states its ground as one of \
                         {SCHEITERN_GRUENDE:?}, not {grund:?}"
                    )));
                }
                // „Wird die Scheitermeldung im Rahmen des Ersteinbaus eines iMS
                // verwendet, ist diese Statusmeldung an alle im Prozess
                // genannten Marktrollen zu senden" (IFTSTA AHB 2.1 Kap. 6.4,
                // S. 24) — MSB, NB and LF (WiM Teil 1 Kap. 3.5.1, S. 60): the
                // gMSB and the NB by 21027 „MSB an NB / MSB", the LF by 21025
                // „MSB an LF". A party nobody resolved is escalated by name.
                let mut outbox = Vec::new();
                for (rolle, pid, mp_id) in [
                    ("gMSB", SCHEITERN_PID, Some(data.gmsb.clone())),
                    ("NB", SCHEITERN_PID, nb),
                    ("LF", KEIN_ERSTEINBAU_LF_PID, lf),
                ] {
                    match mp_id {
                        Some(mp_id) => outbox.push(
                            PendingOutbox::typed(
                                mp_id.as_str(),
                                &IftstaPayload {
                                    pid,
                                    sender: Some(data.wmsb.as_str().to_owned()),
                                    receiver: Some(mp_id.as_str().to_owned()),
                                    melo: Some(data.melo_id.as_str().to_owned()),
                                    antwort_code: Some(grund.clone()),
                                    ..Default::default()
                                },
                            )
                            .caused_by(0),
                        ),
                        None => outbox.push(
                            PendingOutbox::new(
                                mako_engine::outbox::PROCESS_FAILED,
                                "",
                                serde_json::json!({
                                    "pid":    pid,
                                    "reason": format!(
                                        "IFTSTA {pid} an den {rolle} nicht versandt: kein {rolle} \
                                         zur Messlokation {} ermittelt (IFTSTA AHB 2.1 Kap. 6.4, \
                                         S. 24)",
                                        data.melo_id.as_str(),
                                    ),
                                    "undelivered_message_type": "IFTSTA",
                                    "recipient_role": rolle,
                                }),
                            )
                            .caused_by(0),
                        ),
                    }
                }
                Ok(WorkflowOutput::with_outbox(
                    vec![ErsteinbauEvent::ScheiternGemeldet { reason }],
                    outbox,
                ))
            }

            ErsteinbauCommand::TimeoutExpired { deadline_id, label } => {
                if !window_open(&label, lapsed) {
                    return Ok(WorkflowOutput::events(vec![]));
                }
                Ok(vec![ErsteinbauEvent::DeadlineExpired { deadline_id, label }].into())
            }
        }
    }
}

// ── Read-model projection ─────────────────────────────────────────────────────

/// One Ersteinbau stream, as the read model sees it.
#[derive(Debug, Default)]
pub struct ErsteinbauRecord {
    /// Whether the gMSB has queued the notices to the NB and LF.
    pub information_beauftragt: bool,
    /// Current lifecycle label.
    pub status: &'static str,
    /// The Messlokation, once known.
    pub melo_id: Option<String>,
    /// The `E_0233` code that closed the process, once answered.
    pub antwort_code: Option<String>,
    /// Whether the gMSB is cleared to fit the iMS.
    pub rollout_freigegeben: bool,
}

/// Read model over [`ErsteinbauEvent`].
#[derive(Debug, Default)]
pub struct ErsteinbauProjection {
    /// One record per process stream.
    pub records: HashMap<String, ErsteinbauRecord>,
}

impl Projection for ErsteinbauProjection {
    fn name(&self) -> &'static str {
        "ErsteinbauProjection"
    }

    fn handle_event(&mut self, envelope: &EventEnvelope) {
        let Ok(event) = envelope.decode::<ErsteinbauEvent>() else {
            return;
        };
        let record = self
            .records
            .entry(envelope.stream_id.as_str().to_owned())
            .or_default();
        match event {
            ErsteinbauEvent::WmsbDeliveryConfirmed { .. }
            | ErsteinbauEvent::ErneutEmpfangen { .. }
            | ErsteinbauEvent::WmsbFailureReceived { .. } => {}
            ErsteinbauEvent::MarktpartnerinformationBeauftragt { .. } => {
                record.information_beauftragt = true;
            }
            ErsteinbauEvent::InformationEmpfangen(EmpfangeneInformation { melo_id, .. }) => {
                record.status = "Informiert";
                record.melo_id = Some(melo_id.as_str().to_owned());
            }
            ErsteinbauEvent::VorabinformationEmpfangen { melo_id, .. }
            | ErsteinbauEvent::VorabinformationGesendet { melo_id, .. } => {
                record.status = "Angekuendigt";
                record.melo_id = Some(melo_id.as_str().to_owned());
            }
            ErsteinbauEvent::AntwortGesendet {
                pruefidentifikator,
                antwort_code,
            }
            | ErsteinbauEvent::AntwortErhalten {
                pruefidentifikator,
                antwort_code,
                ..
            } => {
                let zustimmung = pruefidentifikator.as_u32() == ZUSTIMMUNG_PID;
                record.status = if zustimmung {
                    "Zugestimmt"
                } else if antwort_code == SELBSTEINBAU_CODE {
                    "Eigenausbau"
                } else {
                    "Abgelehnt"
                };
                record.rollout_freigegeben = zustimmung;
                record.antwort_code = Some(antwort_code);
            }
            ErsteinbauEvent::ScheiternGemeldet { .. } => {
                record.status = "Gescheitert";
                record.rollout_freigegeben = false;
            }
            ErsteinbauEvent::Rejected { .. } => record.status = "Rejected",
            ErsteinbauEvent::DeadlineExpired { label, .. } => {
                if label.as_ref() == INFORMATION_WINDOW_LABEL {
                    record.status = "InformationUeberfaellig";
                } else if record.status == "Angekuendigt" {
                    record.status = "FristAbgelaufen";
                    record.rollout_freigegeben = false;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mp(s: &str) -> MarktpartnerCode {
        MarktpartnerCode::new(s)
    }

    fn melo() -> MeLo {
        MeLo::new("DE0000000001234567890000000000001")
    }

    fn vorabinformation() -> ErsteinbauCommand {
        ErsteinbauCommand::ReceiveVorabinformation {
            pid: Pruefidentifikator::new(VORABINFORMATION_PID).expect("valid PID"),
            gmsb: mp("9900000000001"),
            information_an: None,
            empfaenger: mp("9900000000003"),
            melo_id: melo(),
            umstellungszeitpunkt: time::macros::date!(2026 - 12 - 01),
            message_ref: MessageRef::new("MSG-1"),
            referenz: IftstaReferenz {
                dokumentennummer: "IFT-21029".to_owned(),
                vorgangsnummer: "1".to_owned(),
            },
            validation_passed: true,
            validation_errors: vec![],
        }
    }

    fn angekuendigt() -> ErsteinbauState {
        let out = WimErsteinbauWorkflow::handle(&ErsteinbauState::New, vorabinformation())
            .expect("accepted");
        out.events
            .iter()
            .fold(ErsteinbauState::New, WimErsteinbauWorkflow::apply)
    }

    #[test]
    fn a_wmsb_answer_uses_the_received_berlin_day_and_a_representable_deadline() {
        let receipt = time::macros::datetime!(2026-11-12 23:30 UTC);
        // Friday receipt; the BDEW calendar skips Wednesday (Buß- und Bettag).
        assert_eq!(
            antwort_deadline(receipt),
            Some(mako_fristen::end_of_day_berlin(time::macros::date!(
                2026 - 11 - 19
            )))
        );
        assert_eq!(
            antwort_deadline(receipt),
            mako_fristen::antwort::antwort_deadline(VORABINFORMATION_PID, receipt)
        );
        assert!(antwort_deadline(time::Date::MAX.midnight().assume_utc()).is_none());
    }

    #[test]
    fn a_vorabinformation_opens_the_answer_window() {
        assert!(matches!(angekuendigt(), ErsteinbauState::Angekuendigt(_)));
    }

    #[test]
    fn informational_recipients_owe_no_answer_and_cannot_clear_a_rollout() {
        for role in [
            Informationsempfaenger::Lieferant {
                malo: mako_engine::types::MaLo::new("51238696012"),
                preisreferenz: Preisreferenz::Preisschluesselstamm("P1".into()),
            },
            Informationsempfaenger::Netzbetreiber,
        ] {
            let mut cmd = vorabinformation();
            let ErsteinbauCommand::ReceiveVorabinformation {
                ref mut information_an,
                ..
            } = cmd
            else {
                unreachable!()
            };
            *information_an = Some(role.clone());
            let out = WimErsteinbauWorkflow::handle(&ErsteinbauState::New, cmd)
                .expect("informational notice");
            assert_eq!(out.outbox.len(), 1);
            assert_eq!(out.outbox[0].message_type.as_ref(), "ProcessCompleted");
            assert!(
                matches!(out.events.as_slice(), [ErsteinbauEvent::InformationEmpfangen(EmpfangeneInformation { rolle, .. })] if *rolle == role)
            );
            let state = out
                .events
                .iter()
                .fold(ErsteinbauState::New, WimErsteinbauWorkflow::apply);
            assert!(!window_open(ANTWORT_WINDOW_LABEL, &state));
            assert!(!state.rollout_freigegeben());
            assert!(
                WimErsteinbauWorkflow::handle(
                    &state,
                    ErsteinbauCommand::DispatchAntwort {
                        antwort_code: "A03".into()
                    }
                )
                .is_err()
            );
        }
    }

    #[test]
    fn an_answer_belongs_to_both_parties_of_the_announcement() {
        for (sender, receiver) in [
            ("9900000000002", "9900000000001"),
            ("9900000000003", "9900000000002"),
        ] {
            let answer = ErsteinbauCommand::ReceiveAntwort {
                referenz: IftstaReferenz {
                    dokumentennummer: "OUT-1".into(),
                    vorgangsnummer: "1".into(),
                },
                wmsb: mp(sender),
                gmsb: mp(receiver),
                pid: Pruefidentifikator::new(ZUSTIMMUNG_PID).unwrap(),
                antwort_code: "A03".into(),
                message_ref: MessageRef::new("IN-1"),
            };
            assert!(WimErsteinbauWorkflow::handle(&gmsb_angekuendigt(), answer).is_err());
        }
    }

    #[test]
    fn a03_clears_the_rollout_and_rides_21030() {
        let out = WimErsteinbauWorkflow::handle(
            &angekuendigt(),
            ErsteinbauCommand::DispatchAntwort {
                antwort_code: "A03".to_owned(),
            },
        )
        .expect("A03 is published in E_0233");
        let ErsteinbauEvent::AntwortGesendet {
            pruefidentifikator, ..
        } = &out.events[0]
        else {
            panic!("expected an AntwortGesendet");
        };
        assert_eq!(pruefidentifikator.as_u32(), ZUSTIMMUNG_PID);
        let state = out
            .events
            .iter()
            .fold(angekuendigt(), WimErsteinbauWorkflow::apply);
        assert!(state.rollout_freigegeben());
    }

    /// The finding this workflow exists for: `A04` reads like a deferral and is
    /// clustered as an Ablehnung, so it rides 21031 and blocks the rollout.
    #[test]
    fn a04_is_a_refusal_and_blocks_the_rollout() {
        let out = WimErsteinbauWorkflow::handle(
            &angekuendigt(),
            ErsteinbauCommand::DispatchAntwort {
                antwort_code: "A04".to_owned(),
            },
        )
        .expect("A04 is published in E_0233");
        let ErsteinbauEvent::AntwortGesendet {
            pruefidentifikator, ..
        } = &out.events[0]
        else {
            panic!("expected an AntwortGesendet");
        };
        assert_eq!(pruefidentifikator.as_u32(), ABLEHNUNG_PID);
        let state = out
            .events
            .iter()
            .fold(angekuendigt(), WimErsteinbauWorkflow::apply);
        assert!(!state.rollout_freigegeben());
        assert!(matches!(state, ErsteinbauState::Abgelehnt { .. }));
    }

    #[test]
    fn every_ablehnungscode_rides_21031() {
        for c in ["A01", "A02", "A04"] {
            let out = WimErsteinbauWorkflow::handle(
                &angekuendigt(),
                ErsteinbauCommand::DispatchAntwort {
                    antwort_code: c.to_owned(),
                },
            )
            .expect("published in E_0233");
            let ErsteinbauEvent::AntwortGesendet {
                pruefidentifikator, ..
            } = &out.events[0]
            else {
                panic!("expected an AntwortGesendet");
            };
            assert_eq!(pruefidentifikator.as_u32(), ABLEHNUNG_PID, "code {c}");
        }
    }

    /// Silence is not consent — an expired window leaves the rollout blocked,
    /// and the wMSB's answer still owed.
    #[test]
    fn an_expired_antwortfrist_blocks_the_rollout() {
        let state = WimErsteinbauWorkflow::apply(
            angekuendigt(),
            &ErsteinbauEvent::DeadlineExpired {
                deadline_id: DeadlineId::new(),
                label: ANTWORT_WINDOW_LABEL.into(),
            },
        );
        assert!(!state.rollout_freigegeben());
        assert_eq!(state.label(), "FristAbgelaufen");
        assert!(
            mako_engine::workflow::OccupiesBusinessKey::occupies_business_key(&state),
            "the unanswered announcement still holds its decision window"
        );
        let replay = WimErsteinbauWorkflow::handle(&state, vorabinformation()).unwrap();
        assert!(replay.outbox.is_empty() && replay.deadlines.is_empty());
        let after = replay
            .events
            .iter()
            .fold(state, WimErsteinbauWorkflow::apply);
        assert_eq!(after.label(), "FristAbgelaufen");
    }

    /// The gMSB side: the Vorgang this party opened with its own 21029.
    fn gmsb_angekuendigt() -> ErsteinbauState {
        let out = WimErsteinbauWorkflow::handle(
            &ErsteinbauState::New,
            ErsteinbauCommand::SendVorabinformation {
                short_notice: None,
                sent_on: time::macros::date!(2026 - 01 - 01),
                gmsb: mp("9900000000001"),
                wmsb: mp("9900000000003"),
                melo_id: melo(),
                umstellungszeitpunkt: time::macros::date!(2026 - 12 - 01),
                message_ref: MessageRef::new("OUT-1"),
            },
        )
        .expect("accepted");
        out.events
            .iter()
            .fold(ErsteinbauState::New, WimErsteinbauWorkflow::apply)
    }

    #[test]
    fn shortened_advance_keeps_the_recorded_lf_nb_cutoff_after_the_wmsb_reply() {
        use time::macros::date;
        let sent_on = date!(2027 - 02 - 26);
        let cutoff = date!(2027 - 03 - 03);
        for reason in [
            ShortNoticeReason::DeviceDefect,
            ShortNoticeReason::NegativeCalibrationSample,
        ] {
            let open = WimErsteinbauWorkflow::handle(
                &ErsteinbauState::New,
                ErsteinbauCommand::SendVorabinformation {
                    sent_on,
                    short_notice: Some(ShortNotice {
                        reason,
                        evidence_ref: "report-17".into(),
                        recorded_on: sent_on,
                        inform_by: cutoff,
                    }),
                    gmsb: mp("9900000000001"),
                    wmsb: mp("9900000000003"),
                    melo_id: melo(),
                    umstellungszeitpunkt: date!(2027 - 03 - 05),
                    message_ref: MessageRef::new("OUT-1"),
                },
            )
            .unwrap();
            let open = open
                .events
                .iter()
                .fold(ErsteinbauState::New, WimErsteinbauWorkflow::apply);
            let accepted = WimErsteinbauWorkflow::handle(
                &open,
                ErsteinbauCommand::ReceiveAntwort {
                    referenz: IftstaReferenz {
                        dokumentennummer: "OUT-1".into(),
                        vorgangsnummer: "1".into(),
                    },
                    wmsb: mp("9900000000003"),
                    gmsb: mp("9900000000001"),
                    pid: Pruefidentifikator::new(ZUSTIMMUNG_PID).unwrap(),
                    antwort_code: "A03".into(),
                    message_ref: MessageRef::new("ANSWER"),
                },
            )
            .unwrap();
            assert_eq!(
                mako_fristen::berlin_date(accepted.deadlines[0].due_at),
                cutoff
            );
            let state = accepted
                .events
                .iter()
                .fold(open, WimErsteinbauWorkflow::apply);
            assert_eq!(state.information_deadline().unwrap(), cutoff);
        }
    }

    #[test]
    fn only_retained_bestandsschutz_ends_the_regular_information_duty() {
        for (code, pid) in [
            ("A01", ABLEHNUNG_PID),
            ("A02", ABLEHNUNG_PID),
            ("A03", ZUSTIMMUNG_PID),
            ("A04", ABLEHNUNG_PID),
        ] {
            let start = gmsb_angekuendigt();
            let answer = WimErsteinbauWorkflow::handle(
                &start,
                ErsteinbauCommand::ReceiveAntwort {
                    referenz: IftstaReferenz {
                        dokumentennummer: "OUT-1".into(),
                        vorgangsnummer: "1".into(),
                    },
                    wmsb: mp("9900000000003"),
                    gmsb: mp("9900000000001"),
                    pid: Pruefidentifikator::new(pid).unwrap(),
                    antwort_code: code.into(),
                    message_ref: MessageRef::new("ANSWER"),
                },
            )
            .unwrap();
            let state = answer
                .events
                .iter()
                .fold(start, WimErsteinbauWorkflow::apply);
            assert_eq!(
                answer.outbox[0].message_type.as_ref(),
                if code == "A01" {
                    "ProcessCompleted"
                } else {
                    "ProcessAnswered"
                }
            );
            assert_eq!(answer.deadlines.len(), usize::from(code != "A01"), "{code}");
            assert_eq!(window_open(INFORMATION_WINDOW_LABEL, &state), code != "A01");
            let send = ErsteinbauCommand::InformiereMarktpartner {
                continuation: None,
                gmsb: mp("9900000000001"),
                versandtag: time::macros::date!(2026 - 09 - 01),
                information: Marktpartnerinformation {
                    malo: mako_engine::types::MaLo::new("51238696012"),
                    nb: mp("9900000000002"),
                    lieferanten: [mp("9900000000004")].into(),
                    preisreferenz: Preisreferenz::Preisschluesselstamm("P1".into()),
                },
            };
            let batch = WimErsteinbauWorkflow::handle(&state, send.clone());
            if code == "A01" {
                assert!(batch.is_err());
            } else {
                let lapsed = WimErsteinbauWorkflow::apply(
                    state.clone(),
                    &ErsteinbauEvent::DeadlineExpired {
                        deadline_id: DeadlineId::new(),
                        label: INFORMATION_WINDOW_LABEL.into(),
                    },
                );
                let cutoff = time::macros::date!(2026 - 09 - 01);
                assert_eq!(state.information_deadline().unwrap(), cutoff);
                assert_eq!(lapsed.information_deadline().unwrap(), cutoff);
                assert_eq!(
                    mako_fristen::berlin_date(answer.deadlines[0].due_at),
                    cutoff
                );
                let mut late = send.clone();
                if let ErsteinbauCommand::InformiereMarktpartner { versandtag, .. } = &mut late {
                    *versandtag = cutoff.next_day().unwrap();
                }
                for open in [&state, &lapsed] {
                    let error = WimErsteinbauWorkflow::handle(open, late.clone()).unwrap_err();
                    assert!(error.to_string().contains("2026-09-01"));
                }
                assert!(mako_engine::workflow::OccupiesBusinessKey::occupies_business_key(&lapsed));
                assert!(!window_open(INFORMATION_WINDOW_LABEL, &lapsed));
                let batch = batch.unwrap();
                assert_eq!(batch.outbox.len(), 3, "{code}");
                assert_eq!(
                    batch.outbox.last().unwrap().message_type.as_ref(),
                    "ProcessCompleted"
                );
                let queued = batch
                    .events
                    .iter()
                    .fold(state, WimErsteinbauWorkflow::apply);
                assert!(!window_open(INFORMATION_WINDOW_LABEL, &queued));
                assert!(WimErsteinbauWorkflow::handle(&queued, send).is_err());
                assert_eq!(queued.rollout_freigegeben(), code == "A03");
            }
        }
    }

    /// The gMSB is the recipient of the answer (Kap. 3.5.2 Nr. 2): recording
    /// an inbound 21030 sends nothing — least of all an IFTSTA to its own MP-ID.
    #[test]
    fn a_gmsb_receiving_21030_records_it_and_sends_nothing() {
        let out = WimErsteinbauWorkflow::handle(
            &gmsb_angekuendigt(),
            ErsteinbauCommand::ReceiveAntwort {
                referenz: IftstaReferenz {
                    dokumentennummer: "OUT-1".into(),
                    vorgangsnummer: "1".into(),
                },
                wmsb: mp("9900000000003"),
                gmsb: mp("9900000000001"),
                pid: Pruefidentifikator::new(ZUSTIMMUNG_PID).expect("valid PID"),
                antwort_code: "A03".to_owned(),
                message_ref: MessageRef::new("IN-21030"),
            },
        )
        .expect("the gMSB records the wMSB's answer");
        assert!(
            out.outbox
                .iter()
                .all(|item| item.message_type.as_ref() == "ProcessAnswered")
        );
        assert!(matches!(
            &out.events[0],
            ErsteinbauEvent::AntwortErhalten { message_ref, .. } if message_ref.as_str() == "IN-21030"
        ));
        let state = out
            .events
            .iter()
            .fold(gmsb_angekuendigt(), WimErsteinbauWorkflow::apply);
        assert!(state.rollout_freigegeben());
    }

    #[test]
    fn a_gmsb_receiving_21031_is_blocked() {
        let out = WimErsteinbauWorkflow::handle(
            &gmsb_angekuendigt(),
            ErsteinbauCommand::ReceiveAntwort {
                referenz: IftstaReferenz {
                    dokumentennummer: "OUT-1".into(),
                    vorgangsnummer: "1".into(),
                },
                wmsb: mp("9900000000003"),
                gmsb: mp("9900000000001"),
                pid: Pruefidentifikator::new(ABLEHNUNG_PID).expect("valid PID"),
                antwort_code: "A04".to_owned(),
                message_ref: MessageRef::new("IN-21031"),
            },
        )
        .expect("recorded");
        let state = out
            .events
            .iter()
            .fold(gmsb_angekuendigt(), WimErsteinbauWorkflow::apply);
        assert!(matches!(state, ErsteinbauState::Abgelehnt { .. }));
    }

    /// The `E_0233` answer is the wMSB's: on the gMSB side `DispatchAntwort`
    /// would address an IFTSTA to this party's own MP-ID.
    #[test]
    fn a_gmsb_cannot_send_the_wmsb_answer() {
        assert!(
            WimErsteinbauWorkflow::handle(
                &gmsb_angekuendigt(),
                ErsteinbauCommand::DispatchAntwort {
                    antwort_code: "A03".to_owned(),
                },
            )
            .is_err()
        );
    }

    #[test]
    fn a_wmsb_cannot_receive_an_answer() {
        assert!(
            WimErsteinbauWorkflow::handle(
                &angekuendigt(),
                ErsteinbauCommand::ReceiveAntwort {
                    referenz: IftstaReferenz {
                        dokumentennummer: "OUT-1".into(),
                        vorgangsnummer: "1".into()
                    },
                    wmsb: mp("9900000000003"),
                    gmsb: mp("9900000000001"),
                    pid: Pruefidentifikator::new(ZUSTIMMUNG_PID).expect("valid PID"),
                    antwort_code: "A03".to_owned(),
                    message_ref: MessageRef::new("IN-1"),
                },
            )
            .is_err()
        );
    }

    /// IFTSTA AHB 2.1 Kap. 6.7 Bedingungen `[47]`/`[48]`: a 21030 carries only
    /// Zustimmungscodes, a 21031 only Ablehnungscodes.
    #[test]
    fn an_answer_whose_code_contradicts_its_pid_is_refused() {
        assert!(
            WimErsteinbauWorkflow::handle(
                &gmsb_angekuendigt(),
                ErsteinbauCommand::ReceiveAntwort {
                    referenz: IftstaReferenz {
                        dokumentennummer: "OUT-1".into(),
                        vorgangsnummer: "1".into()
                    },
                    wmsb: mp("9900000000003"),
                    gmsb: mp("9900000000001"),
                    pid: Pruefidentifikator::new(ZUSTIMMUNG_PID).expect("valid PID"),
                    antwort_code: "A04".to_owned(),
                    message_ref: MessageRef::new("IN-1"),
                },
            )
            .is_err()
        );
    }

    #[test]
    fn a_code_from_another_tree_is_refused() {
        // `E15` is the WiM MSB-Wechsel Zustimmung and has no meaning in E_0233.
        assert!(
            WimErsteinbauWorkflow::handle(
                &angekuendigt(),
                ErsteinbauCommand::DispatchAntwort {
                    antwort_code: "E15".to_owned(),
                },
            )
            .is_err()
        );
    }

    #[test]
    fn a_scheitermeldung_follows_only_the_wmsbs_own_selbsteinbau() {
        let melde = || ErsteinbauCommand::MeldeScheitern {
            grund: "Z74".to_owned(),
            reason: "kein Zugang".to_owned(),
            nb: None,
            lf: None,
        };
        assert!(
            WimErsteinbauWorkflow::handle(&angekuendigt(), melde()).is_err(),
            "no answer yet: no Selbsteinbau to fail"
        );
        let nach = |code: &str| {
            let pid = if code == "A03" {
                ZUSTIMMUNG_PID
            } else {
                ABLEHNUNG_PID
            };
            WimErsteinbauWorkflow::apply(
                angekuendigt(),
                &ErsteinbauEvent::AntwortGesendet {
                    pruefidentifikator: Pruefidentifikator::new(pid).expect("pid"),
                    antwort_code: code.to_owned(),
                },
            )
        };
        // `A03` waives the Selbsteinbau: the wMSB has no change of its own.
        assert!(WimErsteinbauWorkflow::handle(&nach("A03"), melde()).is_err());
        // `A02` announces it: its failure is the wMSB's to report, by 21027.
        let gescheitert =
            WimErsteinbauWorkflow::handle(&nach("A02"), melde()).expect("A02 then 21027");
        assert_eq!(gescheitert.outbox[0].payload["pid"], SCHEITERN_PID);
        // The IFTSTA reads back as its typed payload, the ground in DE 9013
        // with no Codeliste and no free text.
        use mako_engine::payload::OutboundPayload as _;
        let typed =
            IftstaPayload::from_payload(&gescheitert.outbox[0].payload).expect("an IFTSTA payload");
        assert_eq!(typed.antwort_code.as_deref(), Some("Z74"));
        assert!(typed.antwort_codeliste.is_none() && typed.bemerkung.is_none());
        // NB and LF unresolved: each is escalated by name, never skipped
        // (IFTSTA AHB 2.1 Kap. 6.4, S. 24: „an alle im Prozess genannten
        // Marktrollen").
        let eskaliert: Vec<_> = gescheitert
            .outbox
            .iter()
            .filter(|o| &*o.message_type == mako_engine::outbox::PROCESS_FAILED)
            .map(|o| {
                o.payload["recipient_role"]
                    .as_str()
                    .unwrap_or("")
                    .to_owned()
            })
            .collect();
        assert_eq!(eskaliert, ["NB", "LF"]);
    }

    #[test]
    fn the_wrong_pid_is_refused() {
        let mut cmd = vorabinformation();
        if let ErsteinbauCommand::ReceiveVorabinformation { ref mut pid, .. } = cmd {
            *pid = Pruefidentifikator::new(21_007).expect("valid PID");
        }
        assert!(WimErsteinbauWorkflow::handle(&ErsteinbauState::New, cmd).is_err());
    }

    /// The window this workflow arms and the one `mako-fristen` publishes must
    /// be one number.
    #[test]
    fn the_answer_window_is_the_published_one() {
        assert_eq!(mako_fristen::antwort::ERSTEINBAU_ANTWORT_WERKTAGE, 3);
        let o = mako_fristen::antwort::WIM
            .iter()
            .find(|o| o.trigger_pid == VORABINFORMATION_PID)
            .expect("21029 is in the WiM Antwortfrist table");
        assert_eq!(o.antwort_pids, (ZUSTIMMUNG_PID, ABLEHNUNG_PID));
        assert_eq!(o.ebd, Some(ERSTEINBAU_EBD));

        // Being in that table is also what makes the window observable:
        // processd's `obs::project::derive_family` reads `antwort_obligation`
        // first, so the Ersteinbau breach is bucketed as WiM without the read
        // model knowing this workflow exists.
        let via_lookup = mako_fristen::antwort::antwort_obligation(VORABINFORMATION_PID)
            .expect("21029 is discoverable by PID");
        assert_eq!(via_lookup.family.as_str(), "wim");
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
    fn an_e_0233_answer_states_its_code_and_tree_and_a_vorabinformation_states_none() {
        assert_eq!(
            ErsteinbauEvent::AntwortErhalten {
                pruefidentifikator: pid(21_031),
                antwort_code: "A02".into(),
                message_ref: MessageRef::new("IFT-2"),
            }
            .antwort(),
            Some(Antwortcode::new("A02", Some(ERSTEINBAU_EBD)))
        );
        assert_eq!(
            ErsteinbauEvent::ScheiternGemeldet { reason: "x".into() }.antwort(),
            None
        );
    }

    #[test]
    fn verlauf_states_the_messages_and_only_the_messages() {
        let empfangen = ErsteinbauEvent::VorabinformationEmpfangen {
            melo_id: MeLo::new("DE0000000001234567890000000000001"),
            gmsb: MarktpartnerCode::new("9900000000001"),
            wmsb: MarktpartnerCode::new("9900000000002"),
            umstellungszeitpunkt: time::macros::date!(2027 - 01 - 01),
            message_ref: MessageRef::new("IFT-1"),
            referenz: IftstaReferenz {
                dokumentennummer: "IFT-1".into(),
                vorgangsnummer: "1".into(),
            },
        };
        assert_eq!(
            empfangen.verlauf(),
            Some(stated(
                Richtung::Eingang,
                Some(VORABINFORMATION_PID),
                Some("IFT-1")
            ))
        );
        let scheitern = ErsteinbauEvent::ScheiternGemeldet { reason: "x".into() };
        assert_eq!(
            scheitern.verlauf(),
            Some(stated(Richtung::Ausgang, None, None))
        );
        // The wMSB's own answer leaves this party …
        let gesendet = ErsteinbauEvent::AntwortGesendet {
            pruefidentifikator: pid(ZUSTIMMUNG_PID),
            antwort_code: "A03".into(),
        };
        assert_eq!(
            gesendet.verlauf(),
            Some(stated(Richtung::Ausgang, Some(ZUSTIMMUNG_PID), None))
        );
        // … and the one a gMSB receives arrives.
        let erhalten = ErsteinbauEvent::AntwortErhalten {
            pruefidentifikator: pid(ABLEHNUNG_PID),
            antwort_code: "A04".into(),
            message_ref: MessageRef::new("IFT-2"),
        };
        assert_eq!(
            erhalten.verlauf(),
            Some(stated(
                Richtung::Eingang,
                Some(ABLEHNUNG_PID),
                Some("IFT-2")
            ))
        );
        assert_eq!(
            ErsteinbauEvent::Rejected { reason: "x".into() }.verlauf(),
            None
        );
    }
}
