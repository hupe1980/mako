//! GPKE Teil 4 Stammdatenänderung — master-data change process family.
//!
//! Keeps a downstream role's master data in sync with the Verantwortlicher's
//! authoritative truth. The whole 55615–55694 / 55109 / 55110 band is **one**
//! abstract use-case replicated across (initiator → receiver) × (master-data
//! object). Every instance is a cascade:
//!
//! 1. **Änderung** — the Verantwortlicher notifies the Berechtigter of changed
//!    master data (`resp = --`, no back-reference). *Sofort nach Kenntnisnahme.*
//! 2. **Rückmeldung** — the Berechtigter's **quality feedback** on the change.
//! 3. **Bearbeitungsstand** — IFTSTA PID 21047 from the party responsible for the clearing transaction.
//!
//! ## Strom is quality feedback, not accept/reject
//!
//! Unlike a Lieferbeginn Anmeldung, a GPKE Teil 4 Stammdatenänderung is
//! **always applied** — the new values are valid from the Änderungsdatum
//! regardless of the Rückmeldung, and a missing Rückmeldung counts as tacit
//! acceptance (GPKE Teil 4 Kap. 1.4.2). The Rückmeldung only reports:
//!
//! - **A01** — „Empfänger übernimmt die Stammdaten ohne Anmerkung".
//! - **A02** — „Empfänger übernimmt die Stammdaten, teilt aber mit, dass sie aus
//!   seiner Sicht nicht korrekt sind" (and returns corrected values).
//!
//! There is no hard Ablehnung in Strom — contrast the Gas twin
//! (`mako-geli-gas::stammdatenaenderung`, genuine Zustimmung/Ablehnung).
//!
//! ## Roles are implied by receipt
//!
//! The inbound dispatcher does not need to know the deployment's role: receiving
//! an **Änderung** PID (e.g. 55616, „Änderung Daten der MaLo NB → LF") means we
//! are the *Berechtigter* — we apply the change and send the paired Rückmeldung
//! (55622). Receiving a **Rückmeldung** PID resumes a change **we** initiated
//! (e.g. an LF that sent 55109 to its NB awaits 55137).
//!
//! ## Master-data objects and Fristen
//!
//! Each family carries one object per PID, identified in the message by the
//! SG5 `LOC` qualifier: MaLo (`Z16`), MeLo (`Z17`), NeLo (`Z18`), SR (`Z19`),
//! TR (`Z20`), Tranche (`Z21`), plus the MaLo Paket-ID.
//!
//! ## Object-generic apply
//!
//! The workflow emits an object-tagged `ProcessCompleted` apply intent whenever
//! the `makod` adapter extracted a non-empty attribute patch — `marktd` then
//! dispatches by the `objekt` marker to the matching typed-column patch
//! (`MaLo` → `malo`, `MeLo` → `melo`, `NeLo` → `nelo`, `Tranche` → `tranche`).
//! The extracted attributes are the grounded generic ones (Netzebene, Regelzone,
//! Bilanzierungsgebiet, Energierichtung, …); the §14a-specific SR/TR columns
//! (`steuerkanal`, `ist_fernschaltbar`, Konfigurationsprodukte) travel in
//! specialized characteristic groups whose extraction is gated on the §14a
//! UTILMD AHB, so those objects are acknowledged without a typed
//! apply.
//!
//! Frist: Rückmeldung „unverzüglich, spätester ÜT = **2. Werktag** nach dem
//! Eingang" (GPKE Teil 4 Kap. 1.4.2). Not the Teil-2 Lieferbeginn window either —
//! that one is a clock time on the 1. Werktag, and neither is a 24-hour
//! duration, which no GPKE Festlegung contains.
//!
//! # Regulatory basis
//!
//! - **GPKE Teil 4 (BK6-22-024 Anlage 1d)** Kap. 1.4 Stammdatenänderung
//! - **UTILMD AHB Strom 2.1** ch. 3 (object → PID → LOC map)
//! - **EBD 4.3** (Entscheidungsbaum-Diagramme und Codelisten, binding from
//!   01.10.2026) E_0408/E_0409/E_0410/E_0412/E_0415/… (Rückmeldung A01/A02)
//! - **APERAK AHB 1.1 Kap. 2.4.1** — Strom UTILMD 45-min APERAK Frist

use mako_engine::envelope::{Richtung, Verlauf};
use mako_engine::types::Pruefidentifikator;
use mako_engine::{
    deadline::Deadline,
    error::WorkflowError,
    ids::DeadlineId,
    outbox::PendingOutbox,
    types::{MaLo, MarktpartnerCode, MessageRef},
    workflow::{CommandPayload, EventPayload, PendingDeadline, Workflow, WorkflowOutput},
};
use mako_fristen::{HolidayCalendar, deadline_at_werktage};

// ── PID model ─────────────────────────────────────────────────────────────────

/// Workflow name used for PID routing and `WorkflowId` construction.
pub const WORKFLOW_NAME: &str = "gpke-stammdatenaenderung";

/// Deadline label for the 2-Werktage Rückmeldung window (GPKE Teil 4 Kap. 1.4.2).
pub const RUECKMELDUNG_WINDOW_LABEL: &str = "gpke-stammdaten-rueckmeldung-window";

/// Master-data object a Stammdatenänderung targets (SG5 `LOC` qualifier).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum StammdatenObjekt {
    /// Marktlokation (`LOC+Z16`) — attributes applied to `marktd`.
    Marktlokation,
    /// Messlokation (`LOC+Z17`).
    Messlokation,
    /// Netzlokation (`LOC+Z18`).
    Netzlokation,
    /// Steuerbare Ressource (`LOC+Z19`, §14a).
    SteuerbareRessource,
    /// Technische Ressource (`LOC+Z20`, §14a/Redispatch).
    TechnischeRessource,
    /// Tranche (`LOC+Z21`).
    Tranche,
    /// Paket-ID der Marktlokation (NB-Wechsel bundling).
    PaketId,
    /// The Lokationsbündelstruktur — every `SG5 LOC` of the bundle (`Z18`,
    /// `Z16`, `Z22`, `Z20`, `Z19`, `Z17`; UTILMD AHB Strom 2.2 Kap. 9.1.10).
    Lokationsbuendel,
    /// „Daten auf individuelle Bestellung" (55553, Kap. 9.3.8), which names
    /// no `SG5 LOC`.
    IndividuelleBestellung,
}

impl StammdatenObjekt {
    /// SG5 `LOC` qualifier (DE3227), or `None` for an object that names
    /// several Lokationen (the Lokationsbündel) or none.
    #[must_use]
    pub fn loc_qualifier(self) -> Option<&'static str> {
        Some(match self {
            Self::Marktlokation => "Z16",
            Self::Messlokation => "Z17",
            Self::Netzlokation => "Z18",
            Self::SteuerbareRessource => "Z19",
            Self::TechnischeRessource => "Z20",
            Self::Tranche => "Z21",
            Self::PaketId => "Z16", // carried on the MaLo
            Self::Lokationsbuendel | Self::IndividuelleBestellung => return None,
        })
    }

    /// Whether `marktd` holds what this object's Änderung patches.
    ///
    /// The Daten auf individuelle Bestellung have nothing there, so their
    /// Änderung is answered without an apply intent.
    #[must_use]
    pub fn hat_marktd_spalten(self) -> bool {
        self != Self::IndividuelleBestellung
    }

    /// Stable wire label.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Marktlokation => "MARKTLOKATION",
            Self::Messlokation => "MESSLOKATION",
            Self::Netzlokation => "NETZLOKATION",
            Self::SteuerbareRessource => "STEUERBARE_RESSOURCE",
            Self::TechnischeRessource => "TECHNISCHE_RESSOURCE",
            Self::Tranche => "TRANCHE",
            Self::PaketId => "PAKET_ID",
            Self::Lokationsbuendel => "LOKATIONSBUENDEL",
            Self::IndividuelleBestellung => "INDIVIDUELLE_BESTELLUNG",
        }
    }
}

/// The authoritative `(Änderung PID, Rückmeldung PID, object)` pairs across all
/// GPKE Teil 4 directions (NB↔LF, NB↔MSB, MSB↔LF/wMSB, ÜNB flows). Source of
/// truth for PID routing and for [`rueckmeldung_pid_for`] / [`objekt_of`].
///
/// Direction is implied by receipt (see module docs); one row per
/// (direction × object). ÜNB-directed rows are defined but currently inert
/// ("ÜNB ist für kein Stammdatum berechtigt").
pub const STAMMDATEN_PAIRS: &[(u32, u32, StammdatenObjekt)] = &[
    // S1 — NB → LF
    (55615, 55621, StammdatenObjekt::Netzlokation),
    (55616, 55622, StammdatenObjekt::Marktlokation),
    (55617, 55623, StammdatenObjekt::TechnischeRessource),
    (55618, 55624, StammdatenObjekt::SteuerbareRessource),
    (55619, 55625, StammdatenObjekt::Tranche),
    (55620, 55626, StammdatenObjekt::Messlokation),
    (55691, 55692, StammdatenObjekt::PaketId),
    // S2 — NB → MSB
    (55627, 55633, StammdatenObjekt::Netzlokation),
    (55628, 55634, StammdatenObjekt::Marktlokation),
    (55629, 55635, StammdatenObjekt::TechnischeRessource),
    (55630, 55636, StammdatenObjekt::SteuerbareRessource),
    (55632, 55638, StammdatenObjekt::Messlokation),
    // S3 — NB → ÜNB (inert)
    (55688, 55689, StammdatenObjekt::Marktlokation),
    // S4 — LF → NB
    (55109, 55137, StammdatenObjekt::Marktlokation),
    (55230, 55232, StammdatenObjekt::Netzlokation),
    (55693, 55694, StammdatenObjekt::TechnischeRessource),
    // S5 — LF → MSB
    (55110, 55136, StammdatenObjekt::Marktlokation),
    // S6 — MSB → NB
    //
    // Two rows carry the Marktlokation: 55640 the ordinary Stammdaten and 55557
    // the **MSB-Abrechnungsdaten**. Same object, different data set — the pair
    // table keys on the Änderung PID, so both resolve.
    (55557, 55559, StammdatenObjekt::Marktlokation),
    (55639, 55644, StammdatenObjekt::Netzlokation),
    (55640, 55645, StammdatenObjekt::Marktlokation),
    (55641, 55646, StammdatenObjekt::SteuerbareRessource),
    (55642, 55647, StammdatenObjekt::Tranche),
    (55643, 55648, StammdatenObjekt::Messlokation),
    // S7 — MSB → LF
    (55649, 55654, StammdatenObjekt::Netzlokation),
    (55650, 55655, StammdatenObjekt::Marktlokation),
    (55651, 55656, StammdatenObjekt::SteuerbareRessource),
    (55652, 55657, StammdatenObjekt::Tranche),
    (55653, 55658, StammdatenObjekt::Messlokation),
    // S8 — MSB → weiterer MSB
    (55659, 55664, StammdatenObjekt::Netzlokation),
    (55660, 55665, StammdatenObjekt::Marktlokation),
    (55661, 55666, StammdatenObjekt::SteuerbareRessource),
    (55662, 55667, StammdatenObjekt::Tranche),
    (55663, 55669, StammdatenObjekt::Messlokation),
    // S9 — MSB → ÜNB (inert)
    (55684, 55685, StammdatenObjekt::Marktlokation),
    (55686, 55687, StammdatenObjekt::Tranche),
    // S11 — NB → ÜNB (Stammdaten Bilanzkreistreue); 55671 is the ÜNB's Rückmeldung (inert)
    (55670, 55671, StammdatenObjekt::Marktlokation),
    // S12 — NB → MSB / NB → LF, Änderung der Lokationsbündelstruktur and its
    // Rückmeldung (UTILMD AHB Strom 2.2 Kap. 9.1.10; Anwendungsübersicht 4.0
    // lfd. Nr. 23990/24060 and 23830/23900, `E_0409` / `E_0408`).
    (55173, 55177, StammdatenObjekt::Lokationsbuendel),
    (55175, 55180, StammdatenObjekt::Lokationsbuendel),
    // S13 — NB → LF, Änderung der Blindabrechnungsdaten der NeLo (Kap. 9.1.9;
    // lfd. Nr. 23840/23910, `E_0408`).
    (55225, 55227, StammdatenObjekt::Netzlokation),
    // S14 — MSB → NB / LF / weiterer MSB, Daten auf individuelle Bestellung
    // (GPKE Teil 4 Kap. 1.4.4 Nr. 1/4/7, S. 12–14). Its Rückmeldung 55555
    // (lfd. Nr. 24370/24510/24640, „Reaktion auf" 55553) is answered by the MSB
    // with IFTSTA 21047. `gpke-anfrage-bestellung` receives the 55555 —
    // see [`RUECKMELDUNG_ROUTED_ELSEWHERE`].
    (55553, 55555, StammdatenObjekt::IndividuelleBestellung),
    // S15 — NB → LF, the Abrechnungsdaten of GPKE Teil 2 Kap. 3.1.1.2 / 3.1.2.2
    // Nr. 2 (S. 68 / 73): the LF's Rückmeldung is due „spätester ÜT ist der 2. WT
    // nach dem ÜT von Nr. 1", and a lapse „gilt dies als Qualitätsrückmeldung ohne
    // die Erwartung abweichender Inhalte" — the Stammdatenänderung shape. Their
    // trees `E_0610` / `E_0611` are „Basiert auf EBD: E_0408" (EBD 4.3
    // Kap. 6.8.1, S. 91; 6.16.1, S. 253). The NB receives the Rückmeldungen in
    // `gpke-abrechnungsdaten`.
    (55218, 55220, StammdatenObjekt::Marktlokation),
    (55126, 55156, StammdatenObjekt::Marktlokation),
    (55672, 55673, StammdatenObjekt::Marktlokation),
];

/// Rückmeldung PIDs of [`STAMMDATEN_PAIRS`] whose inbound copy another
/// workflow answers, with that workflow: the party receiving them owes a
/// Bearbeitungsstand (IFTSTA 21047), not a resumed Änderung. Only the
/// Änderung of these pairs routes here.
pub const RUECKMELDUNG_ROUTED_ELSEWHERE: &[(u32, &str)] = &[
    (55_555, crate::anfrage_bestellung::WORKFLOW_NAME),
    (55_156, crate::abrechnungsdaten::WORKFLOW_NAME),
    (55_220, crate::abrechnungsdaten::WORKFLOW_NAME),
    (55_673, crate::abrechnungsdaten::WORKFLOW_NAME),
];

/// Return the object of an **Änderung** PID (the initiate direction).
#[must_use]
pub fn objekt_of(aenderung_pid: u32) -> Option<StammdatenObjekt> {
    STAMMDATEN_PAIRS
        .iter()
        .find(|(a, _, _)| *a == aenderung_pid)
        .map(|(_, _, o)| *o)
}

/// Return the **Rückmeldung** PID an inbound Änderung must be answered with.
#[must_use]
pub fn rueckmeldung_pid_for(aenderung_pid: u32) -> Option<u32> {
    STAMMDATEN_PAIRS
        .iter()
        .find(|(a, _, _)| *a == aenderung_pid)
        .map(|(_, r, _)| *r)
}

/// `true` when `pid` is a Rückmeldung PID this workflow receives (resumes a
/// change we initiated) — not one [`RUECKMELDUNG_ROUTED_ELSEWHERE`] names.
#[must_use]
pub fn is_rueckmeldung_pid(pid: u32) -> bool {
    STAMMDATEN_PAIRS.iter().any(|(_, r, _)| *r == pid)
        && !RUECKMELDUNG_ROUTED_ELSEWHERE.iter().any(|(r, _)| *r == pid)
}

/// `true` when `pid` is an Änderung PID (an inbound change to apply + answer).
#[must_use]
pub fn is_aenderung_pid(pid: u32) -> bool {
    STAMMDATEN_PAIRS.iter().any(|(a, _, _)| *a == pid)
}

// ── Quality feedback ───────────────────────────────────────────────────────────

/// The Rückmeldung outcome (EBD E_0408 family) — Strom never rejects.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Qualitaet {
    /// A01 — übernommen ohne Anmerkung.
    Uebernommen,
    /// A02 — übernommen, aber aus Empfängersicht nicht korrekt (Korrekturwerte
    /// werden als Qualitätsrückmeldung zurückgegeben).
    UebernommenMitKorrektur,
}

impl Qualitaet {
    /// EBD DE1131 status code.
    #[must_use]
    pub fn code(self) -> &'static str {
        match self {
            Self::Uebernommen => "A01",
            Self::UebernommenMitKorrektur => "A02",
        }
    }
}

// ── Domain events ─────────────────────────────────────────────────────────────

/// Events emitted by the GPKE Stammdatenänderung workflow.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "type", content = "data")]
pub enum StammdatenEvent {
    /// Inbound Änderung received (we are the Berechtigter).
    AenderungErhalten {
        /// SG4 IDE+24 of the Änderung.
        vorgangsnummer: String,
        /// Marktlokation the change concerns (LOC/IDE object id).
        location_id: MaLo,
        /// GLN of the Verantwortlicher (sender).
        sender: MarktpartnerCode,
        /// GLN of the receiving Berechtigter.
        receiver: MarktpartnerCode,
        /// Änderung PID (e.g. 55616).
        pruefidentifikator: Pruefidentifikator,
        /// Which master-data object changed.
        objekt: StammdatenObjekt,
        /// Änderungsdatum (`YYYYMMDD`) — the values are valid from here.
        aenderungsdatum: String,
        /// Dated Paket operations and authenticated transport origin.
        paket: Option<Box<mako_markt::repository::PaketChange>>,
        /// EDIFACT message reference.
        message_ref: MessageRef,
    },
    /// EDIFACT message passed structural validation.
    ValidationPassed {
        /// Reference of the validated message.
        message_ref: MessageRef,
    },
    /// Our Rückmeldung (quality feedback) dispatched to the Verantwortlicher.
    RueckmeldungGesendet {
        /// Rückmeldung PID (e.g. 55622).
        response_pid: Pruefidentifikator,
        /// A01 / A02.
        qualitaet: Qualitaet,
    },
    /// NB/initiator: we dispatched an Änderung (e.g. LF → NB 55109).
    AenderungGesendet {
        /// SG4 IDE+24 of the Änderung.
        vorgangsnummer: String,
        /// Marktlokation.
        location_id: MaLo,
        /// GLN of the Verantwortlicher (us).
        sender: MarktpartnerCode,
        /// GLN of the Berechtigter (receiver).
        receiver: MarktpartnerCode,
        /// Änderung PID.
        pruefidentifikator: Pruefidentifikator,
        /// Object.
        objekt: StammdatenObjekt,
        /// Änderungsdatum.
        aenderungsdatum: String,
    },
    /// Initiator: the Berechtigter's Rückmeldung arrived.
    RueckmeldungErhalten {
        /// Rückmeldung PID.
        response_pid: Pruefidentifikator,
        /// A01 / A02.
        qualitaet: Qualitaet,
    },
    /// The Rückmeldung window elapsed with no answer — tacit acceptance
    /// (GPKE Teil 4 Kap. 1.4.2).
    StillschweigendAngenommen {
        /// The expired deadline.
        deadline_id: DeadlineId,
    },
    /// Structural validation failed — APERAK 313 dispatched.
    Rejected {
        /// Human-readable reason.
        reason: String,
    },
}

impl EventPayload for StammdatenEvent {
    fn event_type(&self) -> &'static str {
        match self {
            Self::AenderungErhalten { .. } => "StammdatenAenderungErhalten",
            Self::ValidationPassed { .. } => "StammdatenValidationPassed",
            Self::RueckmeldungGesendet { .. } => "StammdatenRueckmeldungGesendet",
            Self::AenderungGesendet { .. } => "StammdatenAenderungGesendet",
            Self::RueckmeldungErhalten { .. } => "StammdatenRueckmeldungErhalten",
            Self::StillschweigendAngenommen { .. } => "StammdatenStillschweigendAngenommen",
            Self::Rejected { .. } => "StammdatenRejected",
        }
    }

    /// Both roles: the Berechtigter receives the Änderung and sends the
    /// Rückmeldung; the Verantwortlicher sends the Änderung and receives it.
    fn verlauf(&self) -> Option<Verlauf> {
        match self {
            Self::AenderungErhalten {
                pruefidentifikator,
                message_ref,
                ..
            } => Some(Verlauf {
                richtung: Richtung::Eingang,
                pid: Some(pruefidentifikator.as_u32()),
                message_ref: Some(message_ref.as_str().to_owned()),
            }),
            Self::RueckmeldungGesendet { response_pid, .. } => Some(Verlauf {
                richtung: Richtung::Ausgang,
                pid: Some(response_pid.as_u32()),
                message_ref: None,
            }),
            Self::AenderungGesendet {
                pruefidentifikator, ..
            } => Some(Verlauf {
                richtung: Richtung::Ausgang,
                pid: Some(pruefidentifikator.as_u32()),
                message_ref: None,
            }),
            Self::RueckmeldungErhalten { response_pid, .. } => Some(Verlauf {
                richtung: Richtung::Eingang,
                pid: Some(response_pid.as_u32()),
                message_ref: None,
            }),
            Self::StillschweigendAngenommen { .. } => None,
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
}

// ── Domain state ──────────────────────────────────────────────────────────────

/// Business data captured when the process starts (either role).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct StammdatenData {
    /// Original SG4 IDE+24 echoed by the Rückmeldung.
    pub vorgangsnummer: String,
    /// Marktlokation.
    pub location_id: MaLo,
    /// GLN of the Verantwortlicher.
    pub sender: MarktpartnerCode,
    /// GLN of the Berechtigter.
    pub receiver: MarktpartnerCode,
    /// Änderung PID.
    pub pruefidentifikator: Pruefidentifikator,
    /// Object.
    pub objekt: StammdatenObjekt,
    /// Änderungsdatum (`YYYYMMDD`).
    pub aenderungsdatum: String,
    /// Dated Paket operations retained for replay.
    pub paket: Option<Box<mako_markt::repository::PaketChange>>,
}

/// State of a GPKE Stammdatenänderung process.
///
/// ```text
/// Berechtigter: New → Eingegangen → ValidationPassed → Beantwortet
///                                  ↘ Rejected (structural)
/// Verantwortlicher: New → Gesendet → Abgeschlossen (Rückmeldung / tacit)
/// ```
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "status", content = "data")]
#[derive(Default)]
pub enum StammdatenState {
    /// No events yet.
    #[default]
    New,
    /// Berechtigter: inbound Änderung received.
    Eingegangen(StammdatenData),
    /// Berechtigter: validation passed; Rückmeldung not yet sent.
    ValidationPassed(StammdatenData),
    /// Berechtigter: Rückmeldung dispatched (terminal).
    Beantwortet {
        /// Data from the Änderung.
        data: StammdatenData,
        /// Quality reported.
        qualitaet: Qualitaet,
    },
    /// Verantwortlicher: Änderung dispatched; awaiting Rückmeldung.
    Gesendet(StammdatenData),
    /// Verantwortlicher: closed by explicit Rückmeldung or tacit acceptance.
    Abgeschlossen {
        /// Data from the Änderung.
        data: StammdatenData,
        /// Quality reported, or `None` on tacit acceptance.
        qualitaet: Option<Qualitaet>,
    },
    /// Process rejected (structural validation failure).
    Rejected {
        /// Human-readable reason.
        reason: String,
    },
}

impl StammdatenState {
    /// Stable label.
    #[must_use]
    pub fn label(&self) -> &'static str {
        match self {
            Self::New => "New",
            Self::Eingegangen(_) => "Eingegangen",
            Self::ValidationPassed(_) => "ValidationPassed",
            Self::Beantwortet { .. } => "Beantwortet",
            Self::Gesendet(_) => "Gesendet",
            Self::Abgeschlossen { .. } => "Abgeschlossen",
            Self::Rejected { .. } => "Rejected",
        }
    }

    /// `true` when terminal.
    #[must_use]
    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            Self::Beantwortet { .. } | Self::Abgeschlossen { .. } | Self::Rejected { .. }
        )
    }
}

// ── Domain commands ───────────────────────────────────────────────────────────

/// Commands for the GPKE Stammdatenänderung workflow.
#[derive(Clone)]
#[cfg_attr(feature = "testing", derive(serde::Serialize, serde::Deserialize))]
pub enum StammdatenCommand {
    /// Berechtigter: inbound UTILMD Änderung received from the AS4 layer.
    ReceiveAenderung {
        /// SG4 IDE+24 of the Änderung.
        vorgangsnummer: String,
        /// Änderung PID.
        pid: Pruefidentifikator,
        /// GLN of the Verantwortlicher.
        sender: MarktpartnerCode,
        /// GLN of the Berechtigter.
        receiver: MarktpartnerCode,
        /// Marktlokation.
        location_id: MaLo,
        /// Änderungsdatum (`YYYYMMDD`).
        aenderungsdatum: String,
        /// The applied MaLo attribute patch (only for MaLo objects; the makod
        /// adapter carries the extracted values, serialized as JSON).
        patch: serde_json::Value,
        /// Dated Paket operations and authenticated transport origin.
        paket: Option<Box<mako_markt::repository::PaketChange>>,
        /// EDIFACT message reference.
        message_ref: MessageRef,
        /// `true` if structural validation returned no errors.
        validation_passed: bool,
        /// Validation error strings.
        validation_errors: Vec<String>,
        /// Receipt timestamp (drives the APERAK + Rückmeldung deadlines).
        received_at: time::OffsetDateTime,
    },
    /// Berechtigter: send the Rückmeldung (quality feedback).
    ///
    /// Defaults to A01 (übernommen) via the ingest auto-path; an operator may
    /// send A02 with corrected values from the ERP.
    SendRueckmeldung {
        /// A01 / A02.
        qualitaet: Qualitaet,
    },
    /// Verantwortlicher: dispatch an Änderung (ERP-initiated, e.g. LF → NB).
    SendAenderung {
        /// SG4 IDE+24 of the Änderung.
        vorgangsnummer: String,
        /// Änderung PID.
        pid: Pruefidentifikator,
        /// GLN of the Verantwortlicher (us).
        sender: MarktpartnerCode,
        /// GLN of the Berechtigter.
        receiver: MarktpartnerCode,
        /// Marktlokation.
        location_id: MaLo,
        /// Änderungsdatum (`YYYYMMDD`).
        aenderungsdatum: String,
        /// The Stammdaten the Änderung carries whole — for a change of the
        /// Lokationsbündelstruktur its `SG5 LOC`, `SG6` Verwendungszeitraum and
        /// the `SG8 SEQ+Z78`/`Z58` blocks.
        stammdaten: mako_engine::payload::Stammdaten,
    },
    /// Verantwortlicher: the Berechtigter's Rückmeldung arrived.
    ReceiveRueckmeldung {
        /// Rückmeldung PID.
        response_pid: Pruefidentifikator,
        /// A01 / A02.
        qualitaet: Qualitaet,
    },
    /// A registered deadline fired.
    TimeoutExpired {
        /// Unique deadline ID.
        deadline_id: DeadlineId,
        /// Deadline label.
        label: Box<str>,
    },
}

impl CommandPayload for StammdatenCommand {}

#[cfg(test)]
#[path = "stammdatenaenderung/paket_tests.rs"]
mod paket_tests;

// ── Workflow ──────────────────────────────────────────────────────────────────

/// Build the `ProcessCompleted` outbox payload that drives the marktd apply.
///
/// Emitted for any object carrying a non-empty patch; `marktd` dispatches by the
/// `objekt` marker to that object's write. The `malo_id` key carries the
/// object's own location id (the SG5 `LOC`/IDE object id) — the MaLo for a
/// Marktlokation and a Lokationsbündel — and `sender` the Verantwortlicher
/// whose authority marktd checks.
fn apply_outbox(data: &StammdatenData, patch: &serde_json::Value) -> PendingOutbox {
    PendingOutbox::new(
        "ProcessCompleted",
        "",
        serde_json::json!({
            "pid":             data.pruefidentifikator.as_u32(),
            "malo_id":         data.location_id.as_str(),
            "objekt":          data.objekt.as_str(),
            "sender":          data.sender.as_str(),
            "aenderungsdatum": data.aenderungsdatum,
            "stammdaten_patch": patch,
            "paket": data.paket,
        }),
    )
}

/// Whether `patch` is exactly `{"lokationsbuendel": <BuendelAenderung>}` — the
/// one shape a 55173 / 55175 apply intent carries.
fn ist_buendel_patch(patch: &serde_json::Value) -> bool {
    patch.as_object().is_some_and(|o| {
        o.len() == 1
            && o.get("lokationsbuendel").is_some_and(|b| {
                serde_json::from_value::<mako_markt::lokationsbuendel::BuendelAenderung>(b.clone())
                    .is_ok_and(|b| {
                        !b.zeitraeume.is_empty()
                            && b.zeitraeume.iter().all(|z| !z.objekte.is_empty())
                    })
            })
    })
}

/// GPKE Teil 4 Stammdatenänderung workflow (PIDs 55615–55694, 55109/55110).
pub struct GpkeStammdatenaenderungWorkflow;

/// The one guard a fired deadline passes: is the window `label` names still
/// open in `state`?
///
/// The Rückmeldung window is open while a Rückmeldung is owed: by this party
/// (`Eingegangen`, `ValidationPassed`) or to it (`Gesendet`).
fn window_open(label: &str, state: &StammdatenState) -> bool {
    label == RUECKMELDUNG_WINDOW_LABEL
        && matches!(
            state,
            StammdatenState::Eingegangen(_)
                | StammdatenState::ValidationPassed(_)
                | StammdatenState::Gesendet(_)
        )
}

impl Workflow for GpkeStammdatenaenderungWorkflow {
    type State = StammdatenState;
    type Event = StammdatenEvent;
    type Command = StammdatenCommand;

    const DEADLINE_LABELS: &'static [&'static str] = &[RUECKMELDUNG_WINDOW_LABEL];

    /// The Rückmeldung window elapsed while a Rückmeldung was still owed —
    /// by us, or to us on a change we sent. „Verstreicht die Frist, ohne dass
    /// eine Rückmeldung eingeht, gilt dies als Qualitätsrückmeldung ohne die
    /// Erwartung abweichender Inhalte" (GPKE Teil 4 Kap. 1.4.2 Nr. 2): the
    /// lapse is a tacit acceptance on both sides. The APERAK delivery window
    /// riding beside it is not this workflow's to decide.
    fn on_deadline(deadline: &Deadline, state: &Self::State) -> Option<Self::Command> {
        window_open(deadline.label(), state).then(|| StammdatenCommand::TimeoutExpired {
            deadline_id: deadline.deadline_id(),
            label: deadline.label().into(),
        })
    }

    fn apply(state: Self::State, event: &Self::Event) -> Self::State {
        match event {
            StammdatenEvent::AenderungErhalten {
                vorgangsnummer,
                location_id,
                sender,
                receiver,
                pruefidentifikator,
                objekt,
                aenderungsdatum,
                paket,
                ..
            } => StammdatenState::Eingegangen(StammdatenData {
                vorgangsnummer: vorgangsnummer.clone(),
                location_id: location_id.clone(),
                sender: sender.clone(),
                receiver: receiver.clone(),
                pruefidentifikator: *pruefidentifikator,
                objekt: *objekt,
                aenderungsdatum: aenderungsdatum.clone(),
                paket: paket.clone(),
            }),
            StammdatenEvent::ValidationPassed { .. } => match state {
                StammdatenState::Eingegangen(data) => StammdatenState::ValidationPassed(data),
                other => other,
            },
            StammdatenEvent::RueckmeldungGesendet { qualitaet, .. } => match state {
                StammdatenState::ValidationPassed(data) => StammdatenState::Beantwortet {
                    data,
                    qualitaet: *qualitaet,
                },
                other => other,
            },
            StammdatenEvent::AenderungGesendet {
                vorgangsnummer,
                location_id,
                sender,
                receiver,
                pruefidentifikator,
                objekt,
                aenderungsdatum,
            } => StammdatenState::Gesendet(StammdatenData {
                vorgangsnummer: vorgangsnummer.clone(),
                location_id: location_id.clone(),
                sender: sender.clone(),
                receiver: receiver.clone(),
                pruefidentifikator: *pruefidentifikator,
                objekt: *objekt,
                aenderungsdatum: aenderungsdatum.clone(),
                paket: None,
            }),
            StammdatenEvent::RueckmeldungErhalten { qualitaet, .. } => match state {
                StammdatenState::Gesendet(data) => StammdatenState::Abgeschlossen {
                    data,
                    qualitaet: Some(*qualitaet),
                },
                other => other,
            },
            StammdatenEvent::StillschweigendAngenommen { .. } => match state {
                StammdatenState::Gesendet(data) => StammdatenState::Abgeschlossen {
                    data,
                    qualitaet: None,
                },
                // Berechtigter side: our own Rückmeldung Frist lapsed — record
                // as answered (tacit) so the process closes cleanly.
                StammdatenState::Eingegangen(data) | StammdatenState::ValidationPassed(data) => {
                    StammdatenState::Beantwortet {
                        data,
                        qualitaet: Qualitaet::Uebernommen,
                    }
                }
                other => other,
            },
            StammdatenEvent::Rejected { reason } => StammdatenState::Rejected {
                reason: reason.clone(),
            },
        }
    }

    fn handle(
        state: &Self::State,
        command: Self::Command,
    ) -> Result<WorkflowOutput<Self::Event>, WorkflowError> {
        match command {
            // ── Berechtigter: inbound Änderung ───────────────────────────────
            StammdatenCommand::ReceiveAenderung {
                vorgangsnummer,
                pid,
                sender,
                receiver,
                location_id,
                aenderungsdatum,
                patch,
                paket,
                message_ref,
                validation_passed,
                validation_errors,
                received_at,
            } => {
                if !matches!(state, StammdatenState::New) {
                    return Err(WorkflowError::invalid_state("New", state.label()));
                }
                let Some(objekt) = objekt_of(pid.as_u32()) else {
                    return Err(WorkflowError::rejected(format!(
                        "PID {pid} is not a Stammdatenänderung Änderung PID",
                    )));
                };
                if (pid.as_u32() == 55_691) != paket.is_some() {
                    return Err(WorkflowError::rejected(
                        "55691 requires explicit dated Paket operations",
                    ));
                }
                if let Some(change) = &paket {
                    let Some(origin) = &change.origin else {
                        return Err(WorkflowError::rejected(
                            "55691 requires an authenticated receipt",
                        ));
                    };
                    if change.changes.is_empty()
                        || origin.pid != 55_691
                        || origin.malo_id.as_ref() != location_id.as_str()
                        || origin.nba.as_ref() != sender.as_str()
                        || origin.receiver.as_ref() != receiver.as_str()
                        || !patch.as_object().is_some_and(serde_json::Map::is_empty)
                    {
                        return Err(WorkflowError::rejected(
                            "inconsistent Paket receipt binding",
                        ));
                    }
                }
                let sender_mp_id = sender.clone();
                let receiver_gln = receiver.clone();

                let mut events = vec![StammdatenEvent::AenderungErhalten {
                    vorgangsnummer: vorgangsnummer.clone(),
                    location_id: location_id.clone(),
                    sender,
                    receiver,
                    pruefidentifikator: pid,
                    objekt,
                    aenderungsdatum: aenderungsdatum.clone(),
                    message_ref: message_ref.clone(),
                    paket: paket.clone(),
                }];

                if !validation_passed {
                    let reason = if validation_errors.is_empty() {
                        "structural validation failed".to_owned()
                    } else {
                        validation_errors.join("; ")
                    };
                    events.push(StammdatenEvent::Rejected {
                        reason: reason.clone(),
                    });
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
                    return Ok(WorkflowOutput::with_outbox(events, outbox));
                }

                // A Verstoss is answered above; a message that passed carries
                // its decoded bündel or never reaches the workflow.
                if objekt == StammdatenObjekt::Lokationsbuendel && !ist_buendel_patch(&patch) {
                    return Err(WorkflowError::rejected(format!(
                        "PID {pid} requires the decoded Lokationsbündelstruktur as its only patch",
                    )));
                }
                events.push(StammdatenEvent::ValidationPassed {
                    message_ref: message_ref.clone(),
                });

                // APERAK 312 (Anerkennung).
                let mut outbox = vec![
                    PendingOutbox::aperak_anerkennung(
                        receiver_gln.as_str(),
                        sender_mp_id.as_str(),
                        message_ref.as_str(),
                    )
                    .caused_by(1),
                ];

                // Apply the extracted change to marktd: any object with a
                // non-empty patch emits an `objekt`-tagged apply intent, which
                // `marktd` routes to that object's columns — a Lokationsbündel to
                // its objects' Objektcodes and its edges' structure code. An
                // empty patch is acknowledged without an apply.
                if paket.is_some()
                    || objekt.hat_marktd_spalten()
                        && patch.as_object().is_some_and(|o| !o.is_empty())
                {
                    let data = StammdatenData {
                        vorgangsnummer,
                        location_id,
                        sender: sender_mp_id,
                        receiver: receiver_gln,
                        pruefidentifikator: pid,
                        objekt,
                        aenderungsdatum,
                        paket,
                    };
                    outbox.push(apply_outbox(&data, &patch).caused_by(1));
                }

                let deadlines = vec![PendingDeadline::new(
                    RUECKMELDUNG_WINDOW_LABEL,
                    deadline_at_werktage(
                        received_at,
                        mako_fristen::antwort::STAMMDATEN_RUECKMELDUNG_WERKTAGE,
                        HolidayCalendar::BdewMaKo,
                    ),
                )];
                Ok(WorkflowOutput::with_outbox_and_deadlines(
                    events, outbox, deadlines,
                ))
            }

            StammdatenCommand::SendRueckmeldung { qualitaet } => {
                let data = match state {
                    StammdatenState::ValidationPassed(d) => d,
                    _ => {
                        return Err(WorkflowError::invalid_state(
                            "ValidationPassed",
                            state.label(),
                        ));
                    }
                };
                let response_pid = rueckmeldung_pid_for(data.pruefidentifikator.as_u32())
                    .and_then(|p| Pruefidentifikator::new(p).ok())
                    .ok_or_else(|| {
                        WorkflowError::rejected(format!(
                            "no Rückmeldung PID for Änderung {}",
                            data.pruefidentifikator
                        ))
                    })?;
                let outbox = vec![PendingOutbox::typed(
                    data.sender.as_str(),
                    &mako_engine::payload::UtilmdPayload {
                        referenz_vorgangsnummer: Some(data.vorgangsnummer.clone()),
                        pid: response_pid.as_u32(),
                        sender: data.receiver.as_str().to_owned(),
                        receiver: Some(data.sender.as_str().to_owned()),
                        malo: Some(data.location_id.as_str().to_owned()),
                        process_date: Some(data.aenderungsdatum.clone()),
                        // `SG4 STS+E01` — the Qualitätsrückmeldung's code
                        // (`A01`/`A02`, EBD 4.3 Kap. 6.19.1 `E_0408` …); the
                        // renderer writes the tree the column names in DE 1131.
                        antwort_code: Some(qualitaet.code().to_owned()),
                        ..Default::default()
                    },
                )];
                Ok(WorkflowOutput::with_outbox(
                    vec![StammdatenEvent::RueckmeldungGesendet {
                        response_pid,
                        qualitaet,
                    }],
                    outbox,
                ))
            }

            // ── Verantwortlicher: outbound Änderung ──────────────────────────
            StammdatenCommand::SendAenderung {
                vorgangsnummer,
                pid,
                sender,
                receiver,
                location_id,
                aenderungsdatum,
                stammdaten,
            } => {
                if !matches!(state, StammdatenState::New) {
                    return Err(WorkflowError::invalid_state("New", state.label()));
                }
                let Some(objekt) = objekt_of(pid.as_u32()) else {
                    return Err(WorkflowError::rejected(format!(
                        "PID {pid} is not a Stammdatenänderung Änderung PID",
                    )));
                };
                // A change of the Lokationsbündelstruktur is the structure: one
                // without its `SEQ+Z78` would tell the Berechtigter nothing.
                if objekt == StammdatenObjekt::Lokationsbuendel
                    && !stammdaten.bloecke.iter().any(|b| b.seq == "Z78")
                {
                    return Err(WorkflowError::rejected(format!(
                        "PID {pid} carries the Lokationsbündelstruktur (SG8 SEQ+Z78), and none is given",
                    )));
                }
                let utilmd = PendingOutbox::typed(
                    receiver.as_str(),
                    &mako_engine::payload::UtilmdPayload {
                        vorgangsnummer: Some(vorgangsnummer.clone()),
                        pid: pid.as_u32(),
                        sender: sender.as_str().to_owned(),
                        receiver: Some(receiver.as_str().to_owned()),
                        malo: Some(location_id.as_str().to_owned()),
                        process_date: Some(aenderungsdatum.clone()),
                        transaktionsgrund: (objekt == StammdatenObjekt::Lokationsbuendel)
                            .then(|| "ZY2".to_owned()),
                        stammdaten,
                        ..Default::default()
                    },
                );
                Ok(WorkflowOutput::with_outbox(
                    vec![StammdatenEvent::AenderungGesendet {
                        vorgangsnummer,
                        location_id,
                        sender,
                        receiver,
                        pruefidentifikator: pid,
                        objekt,
                        aenderungsdatum,
                    }],
                    vec![utilmd],
                ))
            }

            StammdatenCommand::ReceiveRueckmeldung {
                response_pid,
                qualitaet,
            } => {
                let StammdatenState::Gesendet(original) = state else {
                    return Err(WorkflowError::invalid_state("Gesendet", state.label()));
                };
                if rueckmeldung_pid_for(original.pruefidentifikator.as_u32())
                    != Some(response_pid.as_u32())
                {
                    return Err(WorkflowError::rejected(format!(
                        "PID {response_pid} is not a Stammdatenänderung Rückmeldung PID",
                    )));
                }
                Ok(vec![StammdatenEvent::RueckmeldungErhalten {
                    response_pid,
                    qualitaet,
                }]
                .into())
            }

            StammdatenCommand::TimeoutExpired { deadline_id, label } => {
                if window_open(&label, state) {
                    Ok(vec![StammdatenEvent::StillschweigendAngenommen { deadline_id }].into())
                } else {
                    Ok(vec![].into())
                }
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
    fn now() -> time::OffsetDateTime {
        time::macros::datetime!(2026-07-01 10:00:00 UTC)
    }

    fn receive_malo_cmd(patch: serde_json::Value, ok: bool) -> StammdatenCommand {
        StammdatenCommand::ReceiveAenderung {
            vorgangsnummer: "CHANGE-TX".to_owned(),
            pid: pid(55616), // NB → LF, MaLo
            sender: mcod("9900357000004"),
            receiver: mcod("9900357000011"),
            location_id: malo("51238696781"),
            aenderungsdatum: "20260801".to_owned(),
            patch,
            paket: None,
            message_ref: mref("SD-001"),
            validation_passed: ok,
            validation_errors: if ok {
                vec![]
            } else {
                vec!["missing mandatory segment".to_owned()]
            },
            received_at: now(),
        }
    }

    fn apply_all(init: StammdatenState, events: &[StammdatenEvent]) -> StammdatenState {
        events
            .iter()
            .fold(init, GpkeStammdatenaenderungWorkflow::apply)
    }

    #[test]
    fn verlauf_states_both_roles_and_not_tacit_acceptance() {
        assert_eq!(
            StammdatenEvent::Rejected {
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
        let out = GpkeStammdatenaenderungWorkflow::handle(
            &StammdatenState::New,
            receive_malo_cmd(serde_json::json!({}), true),
        )
        .unwrap();
        assert_eq!(
            out.events[0].verlauf(),
            Some(Verlauf {
                richtung: Richtung::Eingang,
                pid: Some(55_616),
                message_ref: Some("SD-001".to_owned()),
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
        let rueck = StammdatenEvent::RueckmeldungErhalten {
            response_pid: pid(55_137),
            qualitaet: Qualitaet::Uebernommen,
        };
        assert_eq!(
            rueck.verlauf(),
            Some(Verlauf {
                richtung: Richtung::Eingang,
                pid: Some(55_137),
                message_ref: None,
            })
        );
        let gesendet = StammdatenEvent::RueckmeldungGesendet {
            response_pid: pid(55_622),
            qualitaet: Qualitaet::Uebernommen,
        };
        assert_eq!(
            gesendet.verlauf(),
            Some(Verlauf {
                richtung: Richtung::Ausgang,
                pid: Some(55_622),
                message_ref: None,
            })
        );
        let tacit = StammdatenEvent::StillschweigendAngenommen {
            deadline_id: DeadlineId::new(),
        };
        assert_eq!(tacit.verlauf(), None, "silence is no message");
    }

    // ── Classification ─────────────────────────────────────────────────────────

    #[test]
    fn pid_classification_and_pairing() {
        assert_eq!(objekt_of(55616), Some(StammdatenObjekt::Marktlokation));
        assert_eq!(objekt_of(55620), Some(StammdatenObjekt::Messlokation));
        assert_eq!(rueckmeldung_pid_for(55616), Some(55622));
        assert_eq!(rueckmeldung_pid_for(55109), Some(55137));
        assert!(is_aenderung_pid(55616));
        assert!(is_rueckmeldung_pid(55622));
        assert!(!is_rueckmeldung_pid(55616));
        // 55230 „Änderung Blindabr.-Daten der NeLo" (LF → NB) and 55557
        // „Änderung MSB-Abr.-Daten der MaLo" (MSB → NB) are ordinary GPKE
        // Teil 4 Stammdatenänderungen — PID overview 4.0, „Stammdatenänderung
        // vom LF / vom MSB (verantwortlich) ausgehend" Prozessschritte 1/2.
        assert_eq!(rueckmeldung_pid_for(55230), Some(55232));
        assert_eq!(objekt_of(55230), Some(StammdatenObjekt::Netzlokation));
        assert_eq!(rueckmeldung_pid_for(55557), Some(55559));
        assert_eq!(objekt_of(55557), Some(StammdatenObjekt::Marktlokation));
        // The IFTSTA Bearbeitungsstandsmeldung is not a Stammdaten pair.
        assert!(objekt_of(21047).is_none());
    }

    #[test]
    fn pairs_table_has_no_duplicate_pids() {
        let mut seen = std::collections::HashSet::new();
        for (a, r, _) in STAMMDATEN_PAIRS {
            assert!(seen.insert(*a), "duplicate Änderung PID {a}");
            assert!(seen.insert(*r), "duplicate Rückmeldung PID {r}");
        }
    }

    /// The Lokationsbündel, NeLo-Blindabrechnungs and Abrechnungsdaten pairs
    /// answer their Änderung here, and the PIDs no AHB publishes stay out.
    #[test]
    fn the_teil_2_and_bundle_pairs_answer_here_and_the_unassigned_pids_stay_out() {
        for (aenderung, rueckmeldung, objekt) in [
            (55_173, 55_177, StammdatenObjekt::Lokationsbuendel),
            (55_175, 55_180, StammdatenObjekt::Lokationsbuendel),
            (55_225, 55_227, StammdatenObjekt::Netzlokation),
            (55_126, 55_156, StammdatenObjekt::Marktlokation),
            (55_218, 55_220, StammdatenObjekt::Marktlokation),
            (55_672, 55_673, StammdatenObjekt::Marktlokation),
            (55_553, 55_555, StammdatenObjekt::IndividuelleBestellung),
        ] {
            assert!(is_aenderung_pid(aenderung), "{aenderung}");
            assert_eq!(rueckmeldung_pid_for(aenderung), Some(rueckmeldung));
            assert_eq!(objekt_of(aenderung), Some(objekt));
        }
        // Received here: the Rückmeldung to a bundle or NeLo change we sent.
        for pid in [55_177, 55_180, 55_227] {
            assert!(is_rueckmeldung_pid(pid), "{pid}");
        }
        // Received elsewhere: the MSB's and the NB's Bearbeitungsstand legs.
        for pid in [55_555, 55_156, 55_220, 55_673] {
            assert!(!is_rueckmeldung_pid(pid), "{pid} is answered elsewhere");
        }
        // 55174, 55176, 55178 and 55179 exist in no AHB; 44170 is the WiM Gas
        // Ablehnung der Verpflichtungsanfrage, answered in `mako-wim`.
        for pid in [55_174, 55_176, 55_178, 55_179, 44_170] {
            assert!(!is_aenderung_pid(pid) && rueckmeldung_pid_for(pid).is_none());
            assert!(!STAMMDATEN_PAIRS.iter().any(|(_, r, _)| *r == pid), "{pid}");
        }
        assert!(StammdatenObjekt::Lokationsbuendel.hat_marktd_spalten());
        assert!(!StammdatenObjekt::IndividuelleBestellung.hat_marktd_spalten());
        assert_eq!(StammdatenObjekt::Lokationsbuendel.loc_qualifier(), None);
    }

    // ── Berechtigter (receive → apply → Rückmeldung) ────────────────────────────

    #[test]
    fn malo_change_applied_and_answered_a01() {
        let patch = serde_json::json!({ "bilanzierungsmethode": "RLM", "netzebene": "NSP" });
        let out = GpkeStammdatenaenderungWorkflow::handle(
            &StammdatenState::New,
            receive_malo_cmd(patch, true),
        )
        .unwrap();
        // APERAK 312 + ProcessCompleted apply outbox.
        assert_eq!(out.outbox.len(), 2);
        assert_eq!(out.outbox[0].message_type.as_ref(), "APERAK");
        assert_eq!(out.outbox[1].message_type.as_ref(), "ProcessCompleted");
        assert_eq!(out.outbox[1].payload["objekt"], "MARKTLOKATION");
        assert_eq!(
            out.outbox[1].payload["stammdaten_patch"]["bilanzierungsmethode"],
            "RLM"
        );
        // The 2-WT Rückmeldung alone: the APERAK window is the ingest door's.
        assert_eq!(out.deadlines.len(), 1);
        let state = apply_all(StammdatenState::New, &out.events);
        assert!(matches!(state, StammdatenState::ValidationPassed(_)));

        let out = GpkeStammdatenaenderungWorkflow::handle(
            &state,
            StammdatenCommand::SendRueckmeldung {
                qualitaet: Qualitaet::Uebernommen,
            },
        )
        .unwrap();
        assert_eq!(out.outbox[0].payload["pid"], 55622);
        assert_eq!(out.outbox[0].payload["antwort_code"], "A01");
        let state = apply_all(state, &out.events);
        assert!(matches!(
            state,
            StammdatenState::Beantwortet {
                qualitaet: Qualitaet::Uebernommen,
                ..
            }
        ));
    }

    #[test]
    fn empty_patch_acknowledged_without_apply_outbox() {
        // A MaLo change carrying no extractable attributes still gets APERAK +
        // Rückmeldung, but no marktd apply.
        let out = GpkeStammdatenaenderungWorkflow::handle(
            &StammdatenState::New,
            receive_malo_cmd(serde_json::json!({}), true),
        )
        .unwrap();
        assert_eq!(out.outbox.len(), 1);
        assert_eq!(out.outbox[0].message_type.as_ref(), "APERAK");
    }

    #[test]
    fn nelo_change_emits_object_tagged_apply() {
        // NeLo change (55615) with a grounded attribute emits an
        // `objekt`-tagged apply intent alongside the APERAK — marktd routes it
        // to PgNeLoRepository::patch_stammdaten.
        let mut cmd = receive_malo_cmd(serde_json::json!({ "netzebene": "NSP" }), true);
        if let StammdatenCommand::ReceiveAenderung { pid: p, .. } = &mut cmd {
            *p = pid(55615); // NeLo
        }
        let out = GpkeStammdatenaenderungWorkflow::handle(&StammdatenState::New, cmd).unwrap();
        assert_eq!(out.outbox.len(), 2);
        assert_eq!(out.outbox[0].message_type.as_ref(), "APERAK");
        assert_eq!(out.outbox[1].message_type.as_ref(), "ProcessCompleted");
        assert_eq!(out.outbox[1].payload["objekt"], "NETZLOKATION");
        assert_eq!(
            out.outbox[1].payload["stammdaten_patch"]["netzebene"],
            "NSP"
        );
    }

    /// A received Änderung der Lokationsbündelstruktur is applied to marktd:
    /// its one patch is the decoded bündel, and anything else is refused
    /// rather than acknowledged without the structure.
    #[test]
    fn a_received_bundle_change_is_applied_and_a_hollow_one_refused() {
        let buendel = serde_json::json!({ "lokationsbuendel": { "zeitraeume": [{
            "ab": "2027-01-01",
            "struktur": "9992000000026",
            "objekte": [{ "typ": "MALO", "id": "51238696012", "objektcode": "9992000001016" }],
        }]}});
        let with_verdict = |patch: serde_json::Value, ok: bool| {
            let mut cmd = receive_malo_cmd(patch, ok);
            if let StammdatenCommand::ReceiveAenderung { pid: p, .. } = &mut cmd {
                *p = pid(55173);
            }
            GpkeStammdatenaenderungWorkflow::handle(&StammdatenState::New, cmd)
        };
        let with = |patch| with_verdict(patch, true);
        let out = with(buendel.clone()).unwrap();
        assert_eq!(out.outbox[1].message_type.as_ref(), "ProcessCompleted");
        assert_eq!(out.outbox[1].payload["objekt"], "LOKATIONSBUENDEL");
        assert_eq!(out.outbox[1].payload["stammdaten_patch"], buendel);

        let mut extra = buendel.clone();
        extra["netzebene"] = "NSP".into();
        for hollow in [
            serde_json::json!({}),
            extra,
            serde_json::json!({ "lokationsbuendel": { "zeitraeume": [] }}),
            serde_json::json!({ "lokationsbuendel": { "zeitraeume": [{
                "ab": "2027-01-01", "struktur": null, "objekte": [] }]}}),
        ] {
            assert!(with(hollow.clone()).is_err(), "{hollow}");
        }

        // A message that fails the AHB carries no bündel, and is answered.
        let out = with_verdict(serde_json::json!({}), false).unwrap();
        assert_eq!(out.outbox[0].payload["error_code"], "Z29");
    }

    #[test]
    fn non_malo_object_without_grounded_attributes_is_acknowledged_only() {
        // An SR change (55618) whose §14a-specific attributes the adapter cannot
        // yet ground carries an empty patch → APERAK only, no apply intent.
        let mut cmd = receive_malo_cmd(serde_json::json!({}), true);
        if let StammdatenCommand::ReceiveAenderung { pid: p, .. } = &mut cmd {
            *p = pid(55618); // Steuerbare Ressource
        }
        let out = GpkeStammdatenaenderungWorkflow::handle(&StammdatenState::New, cmd).unwrap();
        assert_eq!(out.outbox.len(), 1);
        assert_eq!(out.outbox[0].message_type.as_ref(), "APERAK");
    }

    #[test]
    fn a02_reports_correction() {
        let out = GpkeStammdatenaenderungWorkflow::handle(
            &StammdatenState::New,
            receive_malo_cmd(serde_json::json!({ "regelzone": "10YDE-EON------1" }), true),
        )
        .unwrap();
        let state = apply_all(StammdatenState::New, &out.events);
        let out = GpkeStammdatenaenderungWorkflow::handle(
            &state,
            StammdatenCommand::SendRueckmeldung {
                qualitaet: Qualitaet::UebernommenMitKorrektur,
            },
        )
        .unwrap();
        assert_eq!(out.outbox[0].payload["antwort_code"], "A02");
    }

    #[test]
    fn validation_failure_rejects_with_aperak_313() {
        let out = GpkeStammdatenaenderungWorkflow::handle(
            &StammdatenState::New,
            receive_malo_cmd(serde_json::json!({}), false),
        )
        .unwrap();
        assert_eq!(out.outbox.len(), 1);
        assert_eq!(out.outbox[0].message_type.as_ref(), "APERAK");
        assert_eq!(out.outbox[0].payload["error_code"], "Z29");
        let state = apply_all(StammdatenState::New, &out.events);
        assert!(matches!(state, StammdatenState::Rejected { .. }));
    }

    #[test]
    fn rueckmeldung_timeout_is_tacit_acceptance() {
        let out = GpkeStammdatenaenderungWorkflow::handle(
            &StammdatenState::New,
            receive_malo_cmd(serde_json::json!({ "netzebene": "NSP" }), true),
        )
        .unwrap();
        let state = apply_all(StammdatenState::New, &out.events);
        let out = GpkeStammdatenaenderungWorkflow::handle(
            &state,
            StammdatenCommand::TimeoutExpired {
                deadline_id: DeadlineId::new(),
                label: RUECKMELDUNG_WINDOW_LABEL.into(),
            },
        )
        .unwrap();
        let state = apply_all(state, &out.events);
        assert!(matches!(
            state,
            StammdatenState::Beantwortet {
                qualitaet: Qualitaet::Uebernommen,
                ..
            }
        ));
    }

    // ── Verantwortlicher (send → receive) ───────────────────────────────────────

    #[test]
    fn initiator_send_and_receive_rueckmeldung() {
        let out = GpkeStammdatenaenderungWorkflow::handle(
            &StammdatenState::New,
            StammdatenCommand::SendAenderung {
                vorgangsnummer: "CHANGE-TX".to_owned(),
                pid: pid(55109), // LF → NB, MaLo
                sender: mcod("9900357000011"),
                receiver: mcod("9900357000004"),
                location_id: malo("51238696781"),
                aenderungsdatum: "20260801".to_owned(),
                stammdaten: mako_engine::payload::Stammdaten::default(),
            },
        )
        .unwrap();
        assert_eq!(out.outbox[0].message_type.as_ref(), "UTILMD");
        assert_eq!(out.outbox[0].payload["pid"], 55109);
        let state = apply_all(StammdatenState::New, &out.events);
        assert!(matches!(state, StammdatenState::Gesendet(_)));

        let out = GpkeStammdatenaenderungWorkflow::handle(
            &state,
            StammdatenCommand::ReceiveRueckmeldung {
                response_pid: pid(55137),
                qualitaet: Qualitaet::Uebernommen,
            },
        )
        .unwrap();
        let state = apply_all(state, &out.events);
        assert!(matches!(state, StammdatenState::Abgeschlossen { .. }));
    }

    /// A 55173 is the Lokationsbündelstruktur; without its `SEQ+Z78` it is
    /// refused, and with it the UTILMD carries the structure and `ZY2`.
    #[test]
    fn a_bundle_change_without_its_structure_is_refused() {
        use mako_engine::payload::{Stammdaten, StammdatenBlock, StammdatenSegment};
        let send = |stammdaten| StammdatenCommand::SendAenderung {
            vorgangsnummer: "CHANGE-TX".to_owned(),
            pid: pid(55173),
            sender: mcod("9900357000004"),
            receiver: mcod("9900357000011"),
            location_id: malo("51238696781"),
            aenderungsdatum: "20261015".to_owned(),
            stammdaten,
        };
        let hohl = GpkeStammdatenaenderungWorkflow::handle(
            &StammdatenState::New,
            send(Stammdaten::default()),
        );
        assert!(hohl.is_err(), "a hollow 55173 is refused");
        let struktur = Stammdaten {
            bloecke: vec![StammdatenBlock {
                zeitraum_id: Some(1),
                seq: "Z78".to_owned(),
                segmente: vec![StammdatenSegment {
                    tag: "RFF".to_owned(),
                    elemente: vec![vec!["Z31".to_owned(), "9992000000026".to_owned()]],
                }],
            }],
            ..Stammdaten::default()
        };
        let out =
            GpkeStammdatenaenderungWorkflow::handle(&StammdatenState::New, send(struktur)).unwrap();
        assert_eq!(out.outbox[0].payload["transaktionsgrund"], "ZY2");
        assert_eq!(
            out.outbox[0].payload["stammdaten"]["bloecke"][0]["seq"],
            "Z78"
        );
    }

    #[test]
    fn wrong_pid_rejected() {
        let mut cmd = receive_malo_cmd(serde_json::json!({}), true);
        if let StammdatenCommand::ReceiveAenderung { pid: p, .. } = &mut cmd {
            *p = pid(55001); // Lieferbeginn — not a Stammdaten PID
        }
        assert!(GpkeStammdatenaenderungWorkflow::handle(&StammdatenState::New, cmd).is_err());
    }
}
