//! Bilanzkreisabrechnung Strom — the settlement of **one Summenzeitreihe** over
//! one Bilanzierungsmonat (BNetzA BK6-24-174 Anlage 3, Kap. 3.8 and 3.10).
//!
//! # The stream is a Summenzeitreihe, not a message
//!
//! A MaBiS settlement is not request/response. One MaBiS-Zählpunkt in one
//! Bilanzierungsmonat receives a **sequence of versions** of the same
//! Summenzeitreihe, each of which may be checked, corrected and superseded
//! until its clearing window closes. Modelling a single inbound message as the
//! whole process makes the second version unrepresentable, and the second
//! version is the entire point of the Clearingphase.
//!
//! ```text
//! Version 1 ──► (Datenstatus)          ◄── Prüfmitteilung ± ── ►
//! Version 2 ──► (Datenstatus)          ◄── Prüfmitteilung ± ── ►   … until the
//! Version n ──► Datenstatus „abgerechnete Daten"                    window closes
//! ```
//!
//! # Three rules that are easy to get backwards
//!
//! **The Datenstatus is assigned exclusively by the BIKO** (Kap. 3.8.3). No
//! other party derives one, which is why [`BillingCommand::ReceiveIftsta`]
//! is the only way a [`Datenstatus`] enters the state.
//!
//! **Which Datenstatus a version gets depends on *when* it arrived, not on what
//! it says.** Inside the Erstaufschlag window it is „Abrechnungsdaten"
//! automatically; after it, „Prüfdaten", and only a **positive** Prüfmitteilung
//! promotes it (Kap. 3.8.3). The two windows differ per Summenzeitreihe — 10 WT
//! for the BG-SZR, 12 WT for the BK-SZR — so the phase comes from
//! [`crate::fristen::Bilanzierungsmonat::phase`] and never from a flag on the
//! message.
//!
//! **A negative Prüfmitteilung does not change the Datenstatus** (Kap. 3.8.3,
//! explicit sentence). It opens a correction obligation on the responsible
//! party; the version keeps whatever status it had.
//!
//! # There is no 1-Werktag Prüfmitteilung deadline
//!
//! Every Prüfmitteilung use case in the Festlegung carries an empty Frist cell
//! („–", e.g. Kap. 9.8.2 Nr. 1: „Der NB **kann** … eine positive oder eine
//! negative Prüfmitteilung übermitteln"). What bounds it is the clearing window
//! of Tabelle 2. The two genuine 1-Werktag Fristen belong to the **BIKO** —
//! forwarding a Prüfmitteilung (Kap. 9.8.2 Nr. 3) and dispatching the
//! Datenstatus (Kap. 9.9.2 Nr. 1) — and live in [`crate::fristen`].
//!
//! # Prüfidentifikatoren
//!
//! Verified against the BDEW *Anwendungsübersicht Prüfidentifikatoren 4.0*
//! (01.04.2026), sheet *Prüf-ID Prozessschritt*.
//!
//! | PID | Nachricht | Von → An | Rolle in this workflow |
//! |----:|-----------|----------|------------------------|
//! | 13003 | MSCONS Summenzeitreihe | ÜNB/NB/BIKO → … | the version itself |
//! | 21000 | IFTSTA Prüfmitteilung | LF → NB/ÜNB | assessment |
//! | 21001 | IFTSTA Prüfmitteilung | NB (benachbart) → NB (verantwortlich) | assessment |
//! | 21002 | IFTSTA **Abweisung** einer Summenzeitreihe | BIKO → NB/ÜNB | inbound |
//! | 21003 | IFTSTA Datenstatus **und** Weiterleitung Prüfmitteilung | BIKO → NB/ÜNB | inbound |
//! | 21004 | IFTSTA Datenstatus **und** Weiterleitung Prüfmitteilung | BIKO → BKV/NB | inbound |
//! | 21005 | IFTSTA Prüfmitteilung | BKV/NB → BIKO | assessment |
//!
//! 21000/21001/21005 assess the addressed MSCONS. The receiving party can
//! issue that assessment; the original issuer can receive it. A BIKO assigns
//! its Datenstatus in 21003/21004 and can separately refuse an assessment
//! on 21004 in SG7 STS+Z13.
//! # Regulatory basis
//!
//! - **BNetzA BK6-24-174 Anlage 3 (MaBiS)** — Kap. 2 (Tabelle 1), Kap. 3.8
//!   (Bildung, Versionierung, Prüfmitteilung und Datenstatus), Kap. 3.10
//!   (Tabelle 2 Fristenkalender), Kap. 9–13 (the use cases).
//! - **MSCONS AHB 3.1g / 3.2** — Summenzeitreihen (PID 13003).
//! - **IFTSTA AHB 2.0h / 2.1** — MaBiS Statusmeldungen (PIDs 21000–21005).

use std::collections::HashMap;

use mako_engine::envelope::{Antwortcode, Richtung, Verlauf};
use mako_engine::types::Pruefidentifikator;
use mako_engine::{
    envelope::EventEnvelope,
    error::WorkflowError,
    projection::Projection,
    types::{BikoId, BillingPeriod, MarktpartnerCode, MessageRef},
    workflow::{CommandPayload, EventPayload, PendingDeadline, Workflow, WorkflowOutput},
};

use mako_pruefung::mabis::MabisAntwort;

use crate::ids::MabisZaehlpunktId;
use crate::zeitreihen::Zeitreihe;

/// The addressed ZG-T11 triplet (IFTSTA AHB 2.1 ch. 5.2–5.3 pp. 9–13).
#[must_use]
pub fn series_reply_key(
    direction: Richtung,
    biko: &str,
    participant: &str,
    point: &str,
    month: &str,
    version: &str,
) -> String {
    mako_engine::registry::reference_tag(&serde_json::json!((
        "mabis-series",
        direction,
        biko,
        participant,
        point,
        month,
        version,
    )))
}

/// Resolve a BIKO reply against its original series and the recipient's role.
/// IFTSTA AHB 2.1 ch. 5.2–5.3 pp. 9–13, EBD 4.3 ch. 7.6–7.69 pp. 436–532.
#[must_use]
pub fn series_status_matches(
    series: Zeitreihe,
    axis: Option<crate::ZpSerie>,
    direction: Richtung,
    pid: u32,
    role: &str,
    code: &str,
    evidence: &StatusEvidence,
) -> bool {
    use crate::{
        Familie::{Aauez, BgSzr, BkSzr, Dzue, Nzr},
        Kategorie::{A, B},
        ZpSerie,
    };
    let (refusal, trees, issuer, reader, assessment, objection) =
        match (series.familie(), series.kategorie()) {
            (Nzr, _) => ("E_0008", ["E_0066", "E_0067", ""], "NB", "NB", "", ""),
            (BgSzr, Some(B)) => (
                "E_0036",
                ["E_0053", "E_0054", "E_0055"],
                "ÜNB",
                "NB",
                "E_0062",
                "E_0019",
            ),
            (BkSzr, Some(A)) => (
                "E_0038",
                ["E_0056", "E_0057", "E_0058"],
                "NB",
                "BKV",
                "E_0063",
                "E_0021",
            ),
            (BkSzr, Some(B)) => (
                "E_0023",
                ["E_0026", "E_0042", "E_0043"],
                "ÜNB",
                "BKV",
                "E_0064",
                "E_0025",
            ),
            (Dzue, _) => (
                "E_0029",
                ["E_0059", "E_0060", "E_0061"],
                "ÜNB",
                "NB",
                "E_0065",
                "E_0030",
            ),
            (Aauez, _) => match axis {
                Some(ZpSerie::MonatlicheAauezBkvLf) => (
                    "E_0073",
                    ["E_0075", "E_0076", "E_0077"],
                    "NB",
                    "BKV",
                    "E_0098",
                    "E_0074",
                ),
                Some(ZpSerie::MonatlicheAauezBkvAnfNb) => (
                    "E_0080",
                    ["E_0082", "E_0083", "E_0084"],
                    "NB",
                    "BKV",
                    "E_0099",
                    "E_0081",
                ),
                _ => return false,
            },
            _ => return false,
        };
    if pid == IFTSTA_ABWEISUNG_PID {
        return direction == Richtung::Ausgang
            && role == issuer
            && evidence.tree == refusal
            && matches!(code, "A01" | "A02" | "A03" | "A04" | "A05")
            && evidence.supplementary.is_empty();
    }
    let valid_leg = match (pid, direction, series.familie()) {
        (21_004, Richtung::Ausgang, Nzr) => role == "NB",
        (21_003, Richtung::Ausgang, f) if f != Nzr => role == issuer,
        (21_004, Richtung::Eingang, f) if f != Nzr => role == reader,
        _ => false,
    };
    let valid_code = match trees
        .iter()
        .position(|t| !t.is_empty() && *t == evidence.tree)
    {
        Some(0) => matches!(code, "A03" | "A06"),
        Some(1) => match evidence.tree.as_str() {
            "E_0060" => code == "A02",
            "E_0067" => matches!(code, "A01" | "A04"),
            _ => matches!(code, "A01" | "A02"),
        },
        Some(2) => {
            matches!(code, "A01" | "A02" | "A04") || (code == "A03" && evidence.tree != "E_0061")
        }
        _ => false,
    };
    valid_leg
        && valid_code
        && evidence
            .supplementary
            .iter()
            .all(|extra| match extra.category.as_str() {
                "Z03" => {
                    extra.tree == assessment
                        && mako_pruefung::mabis::lookup(assessment, &extra.code).is_some_and(|c| {
                            matches!(
                                (extra.result.as_str(), c.cluster),
                                ("Z07", mako_pruefung::Cluster::Zustimmung)
                                    | ("Z08", mako_pruefung::Cluster::Ablehnung)
                            )
                        })
                }
                "Z13" => {
                    pid == 21_004
                        && extra.tree == objection
                        && (extra.code == "A01"
                            || (objection == "E_0025"
                                && matches!(extra.code.as_str(), "A02" | "A03")))
                }
                _ => false,
            })
}

// ── Constants ────────────────────────────────────────────────────────────────

/// Workflow name used for PID routing and `WorkflowId` construction.
pub const WORKFLOW_NAME: &str = "mabis-billing";

/// MSCONS PID carrying a Summenzeitreihe („Summenzeitreihen und
/// Ausfallarbeitssummen", MSCONS AHB 3.1g Kap. 5).
///
/// Covers every BG-/BK-/LF-SZR, the DZÜ, the NZR and the
/// Abrechnungssummenzeitreihe.
pub const SUMMENZEITREIHE_PID: u32 = 13_003;

/// MSCONS PIDs carrying the MaBiS Ausfallarbeit series (Kap. 17).
///
/// | PID | Serie | Von → An |
/// |----:|-------|----------|
/// | 13020 | Ausfallarbeitsüberführungszeitreihe | NB (ANB) → BIKO → BKV; ÜNB → BIKO |
/// | 13023 | Lieferantenausfallarbeitssummenzeitreihe | NB (ANB) → LF |
///
/// Both are **MaBiS**, not Redispatch: the PID overview files them under the
/// MaBiS Prozessbeschreibung and both carry the full Prüfmitteilung/Datenstatus
/// cycle. 13021 (meteorologische Ex-post-Daten), 13022 (Einzelzeitreihe
/// Ausfallarbeit, TR-scharf) and 13026 (EEG-Überführungszeitreihe) are not.
pub const AUSFALLARBEIT_PIDS: &[u32] = &[13_020, 13_023];

/// Whether `pid` may carry a version into this workflow.
#[must_use]
pub fn ist_zeitreihen_pid(pid: u32) -> bool {
    pid == SUMMENZEITREIHE_PID || AUSFALLARBEIT_PIDS.contains(&pid)
}

/// Every MaBiS IFTSTA Prüfidentifikator (21000–21005).
///
/// PID 21006 does not exist; PID 21007 is WiM Strom Teil 1 / WiM Gas and is
/// registered in `mako-wim`.
pub const IFTSTA_PIDS: &[u32] = &[21_000, 21_001, 21_002, 21_003, 21_004, 21_005];

/// The IFTSTA PIDs that carry a [`Datenstatus`] (both are BIKO-originated).
///
/// 21003 addresses the NB/ÜNB, 21004 the BKV — and the NB for the DZÜ. A
/// participant sees one or the other depending on its role, never neither.
pub const IFTSTA_DATENSTATUS_PIDS: &[u32] = &[21_003, 21_004];

/// The IFTSTA PIDs on which **this** participant sends a Prüfmitteilung.
///
/// 21000 LF → NB/ÜNB, 21001 benachbarter NB → verantwortlicher NB (NZR),
/// 21005 BKV/NB → BIKO.
pub const IFTSTA_PRUEFMITTEILUNG_PIDS: &[u32] = &[21_000, 21_001, 21_005];

/// IFTSTA 21002 rejects the original series version (IFTSTA AHB 2.1 ch. 5.2 pp. 8–9).
pub const IFTSTA_ABWEISUNG_PID: u32 = 21_002;

// ── Version ──────────────────────────────────────────────────────────────────

/// Version of a Summenzeitreihe — its **Erstellungszeitpunkt**.
///
/// Kap. 3.8.2 requires versions to ascend („jeweils aufsteigend zu vergeben …
/// über die gesamte BKA"), and the wire implements that with a timestamp rather
/// than a counter:
///
/// > „Über dieses Segment erfolgt die Referenzierung auf die Version der
/// > betrachteten Summenzeitreihe. **Die Versionsangabe erfolgt über den
/// > Erstellungszeitpunkt**, der in der MSCONS übermittelt wurde.
/// > Beispiel: `RFF+AUU:20110503121544?+00`"
/// >
/// > — IFTSTA MIG 2.1, SG4 `RFF+AUU`, DE 1154 (`an17`)
///
/// So a version is 17 characters of `CCYYMMDDHHMMSSZZZ`, and it is what both
/// ends match on: the sender puts it in MSCONS SG6 `DTM+293`, the BIKO echoes
/// it back in the IFTSTA. Modelling it as an integer would make every inbound
/// reference unmatchable, because there is no integer on the wire to match.
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
#[serde(transparent)]
pub struct SzrVersion(String);

/// A Versionsangabe that is not a `CCYYMMDDHHMMSSZZZ` Erstellungszeitpunkt.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum InvalidSzrVersion {
    /// Not 17 characters (IFTSTA MIG 2.1 DE 1154 `an17`).
    #[error("Versionsangabe hat {0} Zeichen, erwartet 17 (CCYYMMDDHHMMSSZZZ)")]
    FalscheLaenge(usize),
    /// The first 14 characters are not all digits.
    #[error("Versionsangabe '{0}': die ersten 14 Zeichen sind kein Zeitstempel")]
    KeinZeitstempel(String),
}

impl SzrVersion {
    /// Build a version from an Erstellungszeitpunkt as it arrived on the wire.
    ///
    /// # Errors
    ///
    /// [`InvalidSzrVersion`] when the value is not 17 characters or does not
    /// open with a 14-digit timestamp. Refusing rather than normalising is
    /// deliberate: the string is a **matching key** against the counterparty's
    /// records, and a repaired one no longer matches what they hold.
    pub fn new(erstellungszeitpunkt: impl Into<String>) -> Result<Self, InvalidSzrVersion> {
        let v: String = erstellungszeitpunkt.into();
        let n = v.chars().count();
        if n != 17 {
            return Err(InvalidSzrVersion::FalscheLaenge(n));
        }
        if !v.chars().take(14).all(|c| c.is_ascii_digit()) {
            return Err(InvalidSzrVersion::KeinZeitstempel(v));
        }
        Ok(Self(v))
    }

    /// The Erstellungszeitpunkt as it travels in `RFF+AUU` and `DTM+293`.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for SzrVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// `RFF` qualifier carrying the Versionsangabe (IFTSTA MIG 2.1, DE 1153).
pub const RFF_QUALIFIER_VERSION: &str = "AUU";

// ── Datenstatus ──────────────────────────────────────────────────────────────

/// Datenstatus of one version of a Summenzeitreihe (Kap. 3.8.3).
///
/// Assigned **exclusively by the BIKO**. The five values are the complete set
/// the Festlegung names, and they are exactly the five codes the Datenstatus
/// Entscheidungsbäume emit — „Prüfdaten" in particular is the ordinary status
/// of every version filed after the Erstaufschlag, so a model without it cannot
/// represent the common case.
///
/// # On the wire
///
/// `STS+Z04+<code>:<EBD>` — Statuskategorie `Z04` „Datenstatus zur
/// Summenzeitreihe", DE 4405 the code, DE 1131 the EBD it was read against
/// (IFTSTA MIG 2.1, SG7 `STS`; example `STS+Z04+A03:E_0026`).
///
/// | Code | Datenstatus |
/// |------|-------------|
/// | `A01` | Abrechnungsdaten |
/// | `A02` | Prüfdaten |
/// | `A03` | Abgerechnete Daten |
/// | `A04` | Abrechnungsdaten KBKA |
/// | `A06` | Abgerechnete Daten KBKA |
///
/// Source: *Entscheidungsbaum-Diagramme und Codelisten* 4.3 (01.04.2026),
/// `E_0026` / `E_0042` / `E_0043` and the parallel triples.
///
/// The EBD triples are the three **occasions** a Datenstatus is assigned, and
/// they line up one-to-one with Kap. 3.8.3:
///
/// | EBD name | Occasion |
/// |---|---|
/// | „…nach Eingang einer Summenzeitreihe vergeben" | arrival — Erstaufschlag → `A01`, otherwise `A02` |
/// | „…nach Vorliegen einer Prüfmitteilung vergeben" | a positive check promotes `A02` → `A01` |
/// | „…nach erfolgter Bilanzkreisabrechnung vergeben" | the Abrechnungsstichtag → `A03` / `A06` |
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Datenstatus {
    /// `A02` „Prüfdaten" — filed after the Erstaufschlag; needs a positive
    /// Prüfmitteilung to be promoted.
    Pruefdaten,
    /// `A01` „Abrechnungsdaten" — will settle in the BKA if it is the highest
    /// such version.
    Abrechnungsdaten,
    /// `A04` „Abrechnungsdaten KBKA" — the same, in the Korrekturlauf.
    AbrechnungsdatenKbka,
    /// `A03` „Abgerechnete Daten" — used in the completed BKA.
    AbgerechneteDaten,
    /// `A06` „Abgerechnete Daten KBKA" — used in the completed KBKA.
    AbgerechneteDatenKbka,
}

impl Datenstatus {
    /// Resolve the `STS+Z04` DE 4405 code.
    ///
    /// The code space is shared by every Datenstatus EBD, so — unlike the GPKE
    /// Antwortcodes — it does **not** have to be read against its tree. The EBD
    /// number still travels alongside it and is worth recording, because it
    /// says *which occasion* assigned the status.
    #[must_use]
    pub fn from_code(code: &str) -> Option<Self> {
        Some(match code {
            "A01" => Self::Abrechnungsdaten,
            "A02" => Self::Pruefdaten,
            "A03" => Self::AbgerechneteDaten,
            "A04" => Self::AbrechnungsdatenKbka,
            "A06" => Self::AbgerechneteDatenKbka,
            _ => return None,
        })
    }

    /// The `STS+Z04` DE 4405 code for this status.
    #[must_use]
    pub fn code(self) -> &'static str {
        match self {
            Self::Abrechnungsdaten => "A01",
            Self::Pruefdaten => "A02",
            Self::AbgerechneteDaten => "A03",
            Self::AbrechnungsdatenKbka => "A04",
            Self::AbgerechneteDatenKbka => "A06",
        }
    }

    /// Whether this status marks the version as settled (Abrechnungsstichtag
    /// reached, Kap. 3.10 Tabelle 2).
    #[must_use]
    pub fn ist_abgerechnet(self) -> bool {
        matches!(self, Self::AbgerechneteDaten | Self::AbgerechneteDatenKbka)
    }

    /// Whether this status makes the version eligible to settle — the highest
    /// such version comes to Abrechnung (Kap. 3.8.3).
    #[must_use]
    pub fn ist_abrechnungsrelevant(self) -> bool {
        matches!(self, Self::Abrechnungsdaten | Self::AbrechnungsdatenKbka)
    }
}

/// `STS` Statuskategorie for a Datenstatus zur Summenzeitreihe
/// (IFTSTA MIG 2.1, DE 9015).
pub const STS_KATEGORIE_DATENSTATUS: &str = "Z04";

// ── Prüfergebnis ─────────────────────────────────────────────────────────────

/// Outcome of checking one version of a Summenzeitreihe.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "ergebnis", rename_all = "snake_case")]
pub enum Pruefergebnis {
    /// Positive Prüfmitteilung — after the Erstaufschlag this promotes the
    /// version from „Prüfdaten" to „Abrechnungsdaten" (Kap. 3.8.3). The
    /// promotion itself is the BIKO's; this only states the check passed.
    Positiv {
        /// The tree's own Zustimmungscode.
        antwort: MabisAntwort,
    },
    /// Negative Prüfmitteilung. Kap. 3.8.3: this **does not** change the
    /// Datenstatus — it opens a correction obligation on the responsible party.
    Negativ {
        /// The published Antwortcode, resolved within the tree that decides
        /// this Summenzeitreihe.
        antwort: MabisAntwort,
        /// Free-text Erläuterung for the counterparty and the audit log.
        grund: String,
    },
}

/// A Prüfmitteilung could not be built because the code is not published by
/// the tree that decides the series.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PruefergebnisError {
    /// Checking this Summenzeitreihe is not mako's obligation — see
    /// [`Zeitreihe::pruef_ebd`].
    #[error("für {zeitreihe} führt mako keinen Entscheidungsbaum")]
    KeinPruefbaum {
        /// The series that was asked about.
        zeitreihe: Zeitreihe,
    },
    /// The tree does not publish that code.
    #[error("{ebd} veröffentlicht den Antwortcode {code} nicht")]
    UnbekannterCode {
        /// The tree that decides the series.
        ebd: &'static str,
        /// The code that was asked for.
        code: String,
    },
    /// The code is published but sits on the wrong side of the tree.
    #[error("{code} aus {ebd} ist {cluster} und trägt keine {erwartet}e Prüfmitteilung")]
    FalschesCluster {
        /// The tree.
        ebd: &'static str,
        /// The code.
        code: String,
        /// The cluster it actually sits in.
        cluster: &'static str,
        /// What was asked for.
        erwartet: &'static str,
    },
}

impl Pruefergebnis {
    /// A positive Prüfmitteilung, drawing the Zustimmungscode of the tree that
    /// decides `zeitreihe`.
    ///
    /// The code is never passed in: „Zeitreihe akzeptiert" is `A06` in the
    /// LF-SZR trees, `A03` in `E_0062` and `A04` in `E_0065`, and a caller that
    /// picks it puts an undefined code on the wire.
    ///
    /// # Errors
    ///
    /// [`PruefergebnisError::KeinPruefbaum`] when checking the series is not
    /// mako's obligation.
    pub fn positiv(zeitreihe: Zeitreihe) -> Result<Self, PruefergebnisError> {
        let ebd = zeitreihe
            .pruef_ebd()
            .ok_or(PruefergebnisError::KeinPruefbaum { zeitreihe })?;
        let code =
            mako_pruefung::mabis::zustimmung(ebd).ok_or(PruefergebnisError::UnbekannterCode {
                ebd,
                code: "<Zustimmung>".to_owned(),
            })?;
        Ok(Self::Positiv {
            antwort: MabisAntwort::from_code(ebd, code, 0, None),
        })
    }

    /// A negative Prüfmitteilung carrying a published Ablehnungs- or
    /// Abweisungscode.
    ///
    /// # Errors
    ///
    /// When the series has no tree, when the tree does not publish `code`, or
    /// when `code` is that tree's Zustimmung.
    pub fn negativ(
        zeitreihe: Zeitreihe,
        code: &str,
        grund: impl Into<String>,
    ) -> Result<Self, PruefergebnisError> {
        let ebd = zeitreihe
            .pruef_ebd()
            .ok_or(PruefergebnisError::KeinPruefbaum { zeitreihe })?;
        let entry = mako_pruefung::mabis::lookup(ebd, code).ok_or_else(|| {
            PruefergebnisError::UnbekannterCode {
                ebd,
                code: code.to_owned(),
            }
        })?;
        if entry.ist_zustimmung() == Some(true) {
            return Err(PruefergebnisError::FalschesCluster {
                ebd,
                code: code.to_owned(),
                cluster: entry.cluster.label(),
                erwartet: "negativ",
            });
        }
        Ok(Self::Negativ {
            antwort: MabisAntwort::from_code(ebd, entry, 0, None),
            grund: grund.into(),
        })
    }

    /// Resolve `code` against the tree that decides `zeitreihe` and build the
    /// matching Prüfmitteilung.
    ///
    /// The cluster — not the caller — decides whether the result is positive:
    /// only the tree's Zustimmung is.
    ///
    /// # Errors
    ///
    /// When the series has no tree mako runs, or the tree does not publish the
    /// code.
    pub fn aus_code(
        zeitreihe: Zeitreihe,
        code: &str,
        grund: impl Into<String>,
    ) -> Result<Self, PruefergebnisError> {
        let ebd = zeitreihe
            .pruef_ebd()
            .ok_or(PruefergebnisError::KeinPruefbaum { zeitreihe })?;
        let entry = mako_pruefung::mabis::lookup(ebd, code).ok_or_else(|| {
            PruefergebnisError::UnbekannterCode {
                ebd,
                code: code.to_owned(),
            }
        })?;
        let antwort = MabisAntwort::from_code(ebd, entry, 0, None);
        Ok(if entry.ist_zustimmung() == Some(true) {
            Self::Positiv { antwort }
        } else {
            Self::Negativ {
                antwort,
                grund: grund.into(),
            }
        })
    }

    /// Whether this is a positive check.
    #[must_use]
    pub fn ist_positiv(&self) -> bool {
        matches!(self, Self::Positiv { .. })
    }

    /// The resolved Antwortcode either way.
    #[must_use]
    pub fn antwort(&self) -> &MabisAntwort {
        match self {
            Self::Positiv { antwort } | Self::Negativ { antwort, .. } => antwort,
        }
    }

    /// Whether the BIKO forwards this Prüfmitteilung to the next market partner.
    ///
    /// MaBiS Kap. 9.8.2 Nr. 2: an **abgewiesene** Prüfmitteilung is not
    /// forwarded. A negative one carrying an Ablehnungscode is — so this is not
    /// the negation of [`Self::ist_positiv`].
    #[must_use]
    pub fn wird_weitergeleitet(&self) -> bool {
        self.antwort().wird_weitergeleitet()
    }
}

// ── Version record ───────────────────────────────────────────────────────────

/// Additional Prüfstatus or Abweisung of the assessment accompanying a Datenstatus (IFTSTA AHB 2.1 ch. 5.3 pp. 12–13).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AdditionalStatus {
    /// SG7 STS DE 9015.
    pub category: String,
    /// SG7 STS DE 4405 when present.
    pub result: String,
    /// SG7 STS DE 9013.
    pub code: String,
    /// SG7 STS DE 1131.
    pub tree: String,
}

/// Decision evidence from one status change at the BIKO.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct StatusEvidence {
    /// UTC status assignment time from DTM+334.
    pub at: String,
    /// Entscheidungsbaum giving the main decision.
    pub tree: String,
    /// Any additional decision in the same report.
    pub supplementary: Vec<AdditionalStatus>,
}

/// The assessment of one addressed series version (IFTSTA AHB 2.1 ch. 5.1 and 5.3).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SeriesAssessment {
    /// The published assessment PID.
    pub pid: Pruefidentifikator,
    /// SG4 RFF+AUU identifies the assessed version.
    pub version: SzrVersion,
    /// SG6 DTM+334 timestamps the decision.
    pub at: String,
    /// The SG7 status, its tree and its decision code.
    pub status: AdditionalStatus,
}

impl SeriesAssessment {
    fn matches(
        &self,
        series: Zeitreihe,
        axis: Option<crate::ZpSerie>,
        outgoing: bool,
        role: &str,
    ) -> bool {
        use crate::{Familie, Kategorie, ZpSerie};
        use mako_pruefung::mabis::codes;
        let (assessor, recipient, tree) = match (series.familie(), series.kategorie()) {
            (Familie::LfSzr, Some(Kategorie::A)) => ("LF", "NB", codes::EBD_LF_SZR_A),
            (Familie::LfSzr, Some(Kategorie::B)) => ("LF", "ÜNB", codes::EBD_LF_SZR_B),
            (Familie::LfAaszr, _) => ("LF", "NB", codes::EBD_LF_AASZR),
            (Familie::Nzr, _) => ("NB", "NB", codes::EBD_NZR),
            (Familie::BgSzr, Some(Kategorie::B)) => ("NB", "BIKO", codes::EBD_BG_SZR_B),
            (Familie::BkSzr, Some(Kategorie::A)) => ("BKV", "BIKO", codes::EBD_BK_SZR_A),
            (Familie::BkSzr, Some(Kategorie::B)) => ("BKV", "BIKO", codes::EBD_BK_SZR_B),
            (Familie::Dzue, _) => ("NB", "BIKO", codes::EBD_DZUE),
            (Familie::Aauez, _) => match axis {
                Some(ZpSerie::MonatlicheAauezBkvLf) => {
                    ("BKV", "BIKO", codes::EBD_AAUEZ_MONATLICH_A)
                }
                Some(ZpSerie::MonatlicheAauezBkvAnfNb) => {
                    ("BKV", "BIKO", codes::EBD_AAUEZ_MONATLICH_B)
                }
                _ => return false,
            },
            _ => return false,
        };
        let Some(&(pid, _)) = codes::SERIES_ASSESSMENTS
            .iter()
            .find(|(_, trees)| trees.contains(&tree))
        else {
            return false;
        };
        let Some(code) = mako_pruefung::mabis::lookup(tree, &self.status.code) else {
            return false;
        };
        let (category, result) = match code.cluster {
            mako_pruefung::Cluster::Abweisung => ("Z02", ""),
            mako_pruefung::Cluster::Zustimmung => {
                (if pid == 21_005 { "Z03" } else { "Z01" }, "Z07")
            }
            mako_pruefung::Cluster::Ablehnung => (if pid == 21_005 { "Z03" } else { "Z01" }, "Z08"),
            _ => return false,
        };
        self.pid.as_u32() == pid
            && self.status.tree == tree
            && self.status.category == category
            && self.status.result == result
            && role == if outgoing { assessor } else { recipient }
    }
}

/// One version of the Summenzeitreihe, and what has happened to it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct VersionRecord {
    /// Ascending version number (Kap. 3.8.2).
    pub version: SzrVersion,
    /// Direction of the original MSCONS.
    pub direction: Richtung,
    /// Message reference of the MSCONS that carried it.
    pub message_ref: MessageRef,
    /// Whether it arrived inside the Erstaufschlag window (Kap. 3.8.3). The
    /// caller derives this from [`crate::fristen::Phase::ist_erstaufschlag`];
    /// it decides whether the version starts as „Abrechnungsdaten" or needs a
    /// positive Prüfmitteilung to get there.
    pub im_erstaufschlag: bool,
    /// Datenstatus the BIKO last assigned to this version, if any.
    pub datenstatus: Option<Datenstatus>,
    /// Latest wire assessment of the version and its assigned time.
    pub assessment: Option<SeriesAssessment>,
    /// BIKO rejection of this series version (IFTSTA 21002).
    pub series_rejection: Option<String>,
    /// Assignment time and decisions in the latest BIKO report.
    pub status_evidence: Option<StatusEvidence>,
}

// ── Domain events ────────────────────────────────────────────────────────────

/// Events emitted by the MaBiS Bilanzkreisabrechnung workflow.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "type", content = "data")]
pub enum BillingEvent {
    /// A version of the Summenzeitreihe arrived (MSCONS 13003).
    SummenzeitreiheRecorded {
        /// Direction of the original MSCONS.
        direction: Richtung,
        /// MSCONS PID it arrived on (13003, 13020 or 13023).
        pid: Pruefidentifikator,
        /// Which Summenzeitreihe of Tabelle 1 this stream settles.
        zeitreihe: Zeitreihe,
        /// The MaBiS-Zählpunkt the series is filed against.
        mabis_zp: MabisZaehlpunktId,
        /// Bilanzierungsmonat, `YYYY-MM`.
        bilanzierungsmonat: BillingPeriod,
        /// Ascending version number.
        version: SzrVersion,
        /// Whether it arrived inside the Erstaufschlag window.
        im_erstaufschlag: bool,
        /// Party that sent it.
        absender: MarktpartnerCode,
        /// Bilanzkoordinator of this settlement.
        biko_id: BikoId,
        /// EDIFACT message reference.
        message_ref: MessageRef,
    },
    /// A participant issued or received the addressed assessment.
    SeriesAssessed {
        /// Direction of the assessment.
        direction: Richtung,
        /// The published decision and its original version.
        assessment: Box<SeriesAssessment>,
        /// The IFTSTA UNH reference.
        message_ref: MessageRef,
    },
    /// The BIKO rejected the series on IFTSTA 21002 (IFTSTA AHB 2.1 ch. 5.2 pp. 8–9).
    SummenzeitreiheAbgewiesen {
        /// Assignment time and decision.
        evidence: Option<StatusEvidence>,
        /// IFTSTA PID it arrived on (21002).
        pid: Pruefidentifikator,
        /// Version of the rejected series.
        version: SzrVersion,
        /// Rejection reason from the BIKO.
        grund: String,
        /// Message reference of the inbound IFTSTA.
        message_ref: MessageRef,
    },
    /// The BIKO assigned a Datenstatus to one version (IFTSTA 21003 / 21004).
    DatenstatusReceived {
        /// Assignment time and accompanying decisions.
        evidence: Option<StatusEvidence>,
        /// Version the status refers to.
        version: SzrVersion,
        /// The status assigned.
        datenstatus: Datenstatus,
        /// IFTSTA PID it arrived on.
        pid: Pruefidentifikator,
        /// Message reference of the inbound IFTSTA.
        message_ref: MessageRef,
    },
    /// A clearing window for this stream closed (Kap. 3.10 Tabelle 2). The
    /// BKA close opens the KBKA Clearingphase; the KBKA close ends the stream,
    /// and no further version can change the settlement.
    ClearingGeschlossen {
        /// Which run closed.
        lauf: crate::fristen::Abrechnungslauf,
    },
}

impl EventPayload for BillingEvent {
    fn event_type(&self) -> &'static str {
        match self {
            Self::SummenzeitreiheRecorded {
                direction: Richtung::Eingang,
                ..
            } => "MabisSummenzeitreiheReceived",
            Self::SummenzeitreiheRecorded {
                direction: Richtung::Ausgang,
                ..
            } => "MabisSummenzeitreiheIssued",
            Self::SeriesAssessed { .. } => "MabisSeriesAssessed",
            Self::SummenzeitreiheAbgewiesen { .. } => "MabisSummenzeitreiheAbgewiesen",
            Self::DatenstatusReceived { .. } => "MabisDatenstatusReceived",
            Self::ClearingGeschlossen { .. } => "MabisClearingGeschlossen",
        }
    }

    fn verlauf(&self) -> Option<Verlauf> {
        match self {
            Self::SummenzeitreiheRecorded {
                direction,
                pid,
                message_ref,
                ..
            } => Some(Verlauf {
                richtung: *direction,
                pid: Some(pid.as_u32()),
                message_ref: Some(message_ref.as_str().to_owned()),
            }),
            Self::SeriesAssessed {
                direction,
                assessment,
                message_ref,
            } => Some(Verlauf {
                richtung: *direction,
                pid: Some(assessment.pid.as_u32()),
                message_ref: Some(message_ref.as_str().to_owned()),
            }),
            Self::SummenzeitreiheAbgewiesen {
                pid, message_ref, ..
            } => Some(Verlauf {
                richtung: Richtung::Eingang,
                pid: Some(pid.as_u32()),
                message_ref: Some(message_ref.as_str().to_owned()),
            }),
            Self::DatenstatusReceived {
                pid, message_ref, ..
            } => Some(Verlauf {
                richtung: Richtung::Eingang,
                pid: Some(pid.as_u32()),
                message_ref: Some(message_ref.as_str().to_owned()),
            }),
            Self::ClearingGeschlossen { .. } => None,
        }
    }

    /// A Prüfmitteilung states its code with the EBD that publishes it (DE
    /// 1131), else the tree it was resolved in.
    fn antwort(&self) -> Option<Antwortcode> {
        match self {
            Self::SeriesAssessed { assessment, .. } => Some(Antwortcode::new(
                assessment.status.code.clone(),
                Some(assessment.status.tree.clone()),
            )),
            _ => None,
        }
    }
}

// ── Domain state ─────────────────────────────────────────────────────────────

/// Settlement facts shared by every version of one stream.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct BillingData {
    /// Which Summenzeitreihe of Tabelle 1 this stream settles.
    pub zeitreihe: Zeitreihe,
    /// MaBiS-Zählpunkt the series is filed against.
    pub mabis_zp: MabisZaehlpunktId,
    /// Bilanzierungsmonat, `YYYY-MM`.
    pub bilanzierungsmonat: BillingPeriod,
    /// Bilanzkoordinator of this settlement.
    pub biko_id: BikoId,
    /// Every version received, in arrival order.
    pub versionen: Vec<VersionRecord>,
}

impl BillingData {
    /// The record for `version`, if it was received.
    #[must_use]
    pub fn version(&self, version: &SzrVersion) -> Option<&VersionRecord> {
        self.versionen.iter().find(|v| &v.version == version)
    }

    /// Highest version received so far.
    #[must_use]
    pub fn hoechste_version(&self) -> Option<&SzrVersion> {
        self.versionen.iter().map(|v| &v.version).max()
    }

    /// The version that settles: the highest one carrying an
    /// abrechnungsrelevanter or already-settled Datenstatus (Kap. 3.8.3).
    #[must_use]
    pub fn abrechnungsrelevante_version(&self) -> Option<&VersionRecord> {
        self.versionen
            .iter()
            .filter(|v| {
                v.series_rejection.is_none()
                    && v.datenstatus
                        .is_some_and(|d| d.ist_abrechnungsrelevant() || d.ist_abgerechnet())
            })
            .max_by_key(|v| &v.version)
    }

    /// The highest version with an outstanding negative assessment.
    #[must_use]
    pub fn offener_korrekturbedarf(&self) -> Vec<&SzrVersion> {
        let hoechste = self.hoechste_version();
        self.versionen
            .iter()
            .filter(|v| {
                v.assessment
                    .as_ref()
                    .is_some_and(|a| a.status.result != "Z07")
                    && Some(&v.version) == hoechste
            })
            .map(|v| &v.version)
            .collect()
    }
}

/// Lifecycle of one Summenzeitreihen-Settlement.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "status", content = "data")]
#[derive(Default)]
pub enum BillingState {
    /// No version received yet.
    #[default]
    New,
    /// At least one version received; versions may still arrive and be checked
    /// in the BKA (ohne KBKA) clearing window.
    Offen(BillingData),
    /// The BKA clearing window closed and the KBKA Clearingphase is running:
    /// „Summenzeitreihen, die nach Ablauf der Clearingfrist der BKA (ohne KBKA)
    /// vom BIKO empfangen werden und deren Version von der höchsten Version mit
    /// ‚Abrechnungsdaten' abweicht, gehen in die Clearingphase zur KBKA ein"
    /// (BK6-24-174 Anlage 3 Kap. 9.7.1, S. 112). Versions and Prüfmitteilungen
    /// are still accepted until the KBKA window of Tabelle 2 closes.
    KbkaOffen(BillingData),
    /// Both clearing windows closed: the Abrechnungsstichtag of MaBiS Kap. 3.10
    /// Tabelle 2 (S. 23) has passed, and the settling versions „erhalten nun den
    /// Datenstatus ‚abgerechnete Daten' bzw. ‚abgerechnete Daten KBKA'".
    Geschlossen(BillingData),
}

impl mako_engine::workflow::OccupiesBusinessKey for BillingState {
    /// A settlement holds its MaBiS-Zählpunkt and Bilanzierungsmonat for good:
    /// versions accumulate while it is open, and a closed one refuses a late
    /// version rather than yielding to a second settlement of the same
    /// Zählpunkt and month.
    fn occupies_business_key(&self) -> bool {
        !matches!(self, Self::New)
    }
}

impl BillingState {
    /// Stable string label for the current variant.
    #[must_use]
    pub fn status_str(&self) -> &'static str {
        match self {
            Self::New => "New",
            Self::Offen(_) => "Offen",
            Self::KbkaOffen(_) => "KbkaOffen",
            Self::Geschlossen(_) => "Geschlossen",
        }
    }

    /// Settlement facts, once the first version has arrived.
    #[must_use]
    pub fn data(&self) -> Option<&BillingData> {
        match self {
            Self::New => None,
            Self::Offen(d) | Self::KbkaOffen(d) | Self::Geschlossen(d) => Some(d),
        }
    }
}

// ── Domain commands ──────────────────────────────────────────────────────────

/// Commands for the MaBiS Bilanzkreisabrechnung workflow.
///
/// `Workflow::handle()` is pure — no I/O, no EDIFACT parsing, no clock.
#[derive(Clone)]
#[cfg_attr(feature = "testing", derive(serde::Serialize, serde::Deserialize))]
pub enum BillingCommand {
    /// Issue a series and retain its version in the same commit as the wire payload.
    FileSummenzeitreihe {
        /// The filed 13003 and its addressed parties.
        payload: Box<mako_engine::payload::MsconsPayload>,
        /// Series identified by the filer.
        zeitreihe: Zeitreihe,
        /// Calendar phase at submission.
        im_erstaufschlag: bool,
    },
    /// A version of the Summenzeitreihe arrived (MSCONS 13003).
    ///
    /// `im_erstaufschlag` comes from
    /// [`crate::fristen::Bilanzierungsmonat::phase`] evaluated on the arrival
    /// date — it is a calendar fact about this Zeitreihe, not something the
    /// message states.
    ReceiveSummenzeitreihe {
        /// MSCONS PID; must be 13003.
        pid: Pruefidentifikator,
        /// Which Summenzeitreihe of Tabelle 1 this stream settles.
        zeitreihe: Zeitreihe,
        /// MaBiS-Zählpunkt the series is filed against.
        mabis_zp: MabisZaehlpunktId,
        /// Bilanzierungsmonat, `YYYY-MM`.
        bilanzierungsmonat: BillingPeriod,
        /// Ascending version number.
        version: SzrVersion,
        /// Whether the arrival date fell inside the Erstaufschlag window.
        im_erstaufschlag: bool,
        /// When the BKA clearing window for this Zeitreihe closes —
        /// [`crate::fristen::Bilanzierungsmonat::clearing_ende`], a calendar
        /// fact like `im_erstaufschlag`. The version that opens the settlement
        /// registers it as the [`crate::fristen::CLEARING_ENDE_LABEL`]
        /// deadline; `None` where Tabelle 2 defines no window.
        clearing_ende: Option<time::OffsetDateTime>,
        /// When the KBKA clearing window for this Zeitreihe closes — the same
        /// calendar fact for [`crate::fristen::Abrechnungslauf::Kbka`]. The
        /// version that opens the settlement registers it as the
        /// [`crate::fristen::KBKA_CLEARING_ENDE_LABEL`] deadline.
        kbka_clearing_ende: Option<time::OffsetDateTime>,
        /// Party that sent it.
        absender: MarktpartnerCode,
        /// Bilanzkoordinator of this settlement.
        biko_id: BikoId,
        /// EDIFACT message reference.
        message_ref: MessageRef,
    },
    /// Apply a reviewed IFTSTA to its original MSCONS. An outgoing decision carries its wire.
    AssessVersion {
        /// The assessment's source role for sending, or the addressed role for receipt.
        role: String,
        /// The activated monthly AAÜZ leg, when applicable.
        axis: Option<crate::ZpSerie>,
        /// Parsed, scoped triplet and decision.
        assessment: Box<SeriesAssessment>,
        /// Populated only when issuing the IFTSTA.
        wire: Option<Box<mako_engine::payload::InvoicPayload>>,
        /// Message reference of the IFTSTA.
        message_ref: MessageRef,
    },
    /// An inbound MaBiS IFTSTA arrived (21002 / 21003 / 21004).
    ///
    /// 21002 rejects the series,
    /// 21003 and 21004 both carry a Datenstatus.
    ReceiveIftsta {
        /// Wire evidence for the assignment.
        evidence: Option<StatusEvidence>,
        /// IFTSTA Prüfidentifikator.
        pid: Pruefidentifikator,
        /// Version the message refers to.
        version: SzrVersion,
        /// Datenstatus, required for 21003 and 21004.
        datenstatus: Option<Datenstatus>,
        /// Rejection reason, required for 21002.
        abweisungsgrund: Option<String>,
        /// EDIFACT message reference.
        message_ref: MessageRef,
    },
    /// A clearing window closed (Kap. 3.10 Tabelle 2) — off the
    /// [`crate::fristen::CLEARING_ENDE_LABEL`] (BKA) or
    /// [`crate::fristen::KBKA_CLEARING_ENDE_LABEL`] (KBKA) deadline, or by hand.
    CloseClearing {
        /// Which run closed.
        lauf: crate::fristen::Abrechnungslauf,
    },
}

impl CommandPayload for BillingCommand {}

// ── Workflow ─────────────────────────────────────────────────────────────────

/// MaBiS Bilanzkreisabrechnung Strom workflow.
pub struct MabisBillingWorkflow;

impl Workflow for MabisBillingWorkflow {
    type State = BillingState;
    type Event = BillingEvent;
    type Command = BillingCommand;

    const DEADLINE_LABELS: &'static [&'static str] = &[
        crate::fristen::CLEARING_ENDE_LABEL,
        crate::fristen::KBKA_CLEARING_ENDE_LABEL,
    ];

    /// Close a clearing window when it lapses — each label its own run.
    ///
    /// Neither is a response window: nothing is owed *by* this participant
    /// when one fires. The BKA close moves the settlement into the KBKA
    /// Clearingphase; the KBKA close ends it. A KBKA close that fires while the
    /// BKA window is somehow still open closes both, since nothing can be filed
    /// after the KBKA window.
    fn on_deadline(
        deadline: &mako_engine::deadline::Deadline,
        state: &Self::State,
    ) -> Option<Self::Command> {
        let lauf = match (deadline.label(), state) {
            (crate::fristen::CLEARING_ENDE_LABEL, BillingState::Offen(_)) => {
                crate::fristen::Abrechnungslauf::Bka
            }
            (
                crate::fristen::KBKA_CLEARING_ENDE_LABEL,
                BillingState::Offen(_) | BillingState::KbkaOffen(_),
            ) => crate::fristen::Abrechnungslauf::Kbka,
            _ => return None,
        };
        Some(BillingCommand::CloseClearing { lauf })
    }

    fn apply(state: Self::State, event: &Self::Event) -> Self::State {
        match event {
            BillingEvent::SummenzeitreiheRecorded {
                direction,
                zeitreihe,
                mabis_zp,
                bilanzierungsmonat,
                version,
                im_erstaufschlag,
                biko_id,
                message_ref,
                ..
            } => {
                let record = VersionRecord {
                    direction: *direction,
                    version: version.clone(),
                    message_ref: message_ref.clone(),
                    im_erstaufschlag: *im_erstaufschlag,
                    datenstatus: None,
                    series_rejection: None,
                    assessment: None,
                    status_evidence: None,
                };
                match state {
                    BillingState::Offen(mut d) => {
                        d.versionen.push(record);
                        BillingState::Offen(d)
                    }
                    BillingState::KbkaOffen(mut d) => {
                        d.versionen.push(record);
                        BillingState::KbkaOffen(d)
                    }
                    BillingState::New => BillingState::Offen(BillingData {
                        zeitreihe: *zeitreihe,
                        mabis_zp: mabis_zp.clone(),
                        bilanzierungsmonat: bilanzierungsmonat.clone(),
                        biko_id: biko_id.clone(),
                        versionen: vec![record],
                    }),
                    // A closed settlement takes no further version.
                    other @ BillingState::Geschlossen(_) => other,
                }
            }

            BillingEvent::SeriesAssessed { assessment, .. } => {
                mutate_version(state, &assessment.version, |v| {
                    v.assessment = Some((**assessment).clone());
                })
            }
            BillingEvent::SummenzeitreiheAbgewiesen {
                version,
                grund,
                evidence,
                ..
            } => mutate_version(state, version, |v| {
                v.series_rejection = Some(grund.clone());
                v.status_evidence.clone_from(evidence);
            }),

            BillingEvent::DatenstatusReceived {
                version,
                datenstatus,
                evidence,
                ..
            } => mutate_version(state, version, |v| {
                v.datenstatus = Some(*datenstatus);
                v.status_evidence.clone_from(evidence);
            }),

            BillingEvent::ClearingGeschlossen { lauf } => match (lauf, state) {
                (crate::fristen::Abrechnungslauf::Bka, BillingState::Offen(d)) => {
                    BillingState::KbkaOffen(d)
                }
                (
                    crate::fristen::Abrechnungslauf::Kbka,
                    BillingState::Offen(d) | BillingState::KbkaOffen(d),
                ) => BillingState::Geschlossen(d),
                (_, other) => other,
            },
        }
    }

    fn handle(
        state: &Self::State,
        command: Self::Command,
    ) -> Result<WorkflowOutput<Self::Event>, WorkflowError> {
        match command {
            BillingCommand::FileSummenzeitreihe {
                payload,
                zeitreihe,
                im_erstaufschlag,
            } => {
                if !matches!(state, BillingState::New) {
                    return Err(WorkflowError::rejected("this version is already filed"));
                }
                let (
                    Some(13_003),
                    Some(point),
                    Some(month),
                    Some(version),
                    Some(issuer),
                    Some(biko),
                    Some(reference),
                ) = (
                    payload.pid,
                    payload.mabis_zp_id.as_deref(),
                    payload.balancing_period.as_deref(),
                    payload.version.as_deref(),
                    payload.sender_mp_id.as_deref(),
                    payload.receiver_mp_id.as_deref(),
                    payload.message_ref.as_deref(),
                )
                else {
                    return Err(WorkflowError::validation("incomplete issued 13003"));
                };
                let event = BillingEvent::SummenzeitreiheRecorded {
                    direction: Richtung::Ausgang,
                    pid: Pruefidentifikator::const_new(13_003),
                    zeitreihe,
                    mabis_zp: MabisZaehlpunktId::new(point)
                        .map_err(|e| WorkflowError::validation(e.to_string()))?,
                    bilanzierungsmonat: BillingPeriod::new(month),
                    version: SzrVersion::new(version)
                        .map_err(|e| WorkflowError::validation(e.to_string()))?,
                    im_erstaufschlag,
                    absender: MarktpartnerCode::new(issuer),
                    biko_id: BikoId::new(biko),
                    message_ref: MessageRef::new(reference),
                };
                Ok(WorkflowOutput {
                    events: vec![event],
                    outbox: vec![mako_engine::outbox::PendingOutbox::typed(
                        biko,
                        payload.as_ref(),
                    )],
                    deadlines: vec![],
                })
            }
            BillingCommand::ReceiveSummenzeitreihe {
                pid,
                zeitreihe,
                mabis_zp,
                bilanzierungsmonat,
                version,
                im_erstaufschlag,
                clearing_ende,
                kbka_clearing_ende,
                absender,
                biko_id,
                message_ref,
            } => {
                if !ist_zeitreihen_pid(pid.as_u32()) {
                    return Err(WorkflowError::not_implemented(pid.as_u32()));
                }
                if !zeitreihe.hat_pruefmitteilung_und_datenstatus() {
                    // Kap. 3.8.3: BG-SZR and BK-SZR of Kategorie C carry
                    // neither, so they do not settle and have no stream here.
                    return Err(WorkflowError::validation(format!(
                        "{zeitreihe} sendet weder Prüfmitteilung noch Datenstatus \
                         (BK6-24-174 Anlage 3 Kap. 3.8.3) und wird nicht abgerechnet"
                    )));
                }
                match state {
                    BillingState::Geschlossen(_) => {
                        return Err(WorkflowError::invalid_state("Offen", "Geschlossen"));
                    }
                    BillingState::Offen(d) | BillingState::KbkaOffen(d) => {
                        // Kap. 3.8.2: versions ascend across the whole BKA.
                        if let Some(h) = d.hoechste_version()
                            && &version <= h
                        {
                            return Err(WorkflowError::validation(format!(
                                "Version {version} ist nicht aufsteigend — \
                                 zuletzt empfangen {h} (BK6-24-174 Anlage 3 Kap. 3.8.2)"
                            )));
                        }
                        if d.zeitreihe != zeitreihe {
                            return Err(WorkflowError::validation(format!(
                                "Stream führt {} — {zeitreihe} gehört in einen eigenen Stream",
                                d.zeitreihe
                            )));
                        }
                    }
                    BillingState::New => {}
                }
                // The version that opens the settlement starts both clearing
                // windows; later versions arrive inside the ones already running.
                let fenster: Vec<PendingDeadline> = if matches!(state, BillingState::New) {
                    [
                        (crate::fristen::CLEARING_ENDE_LABEL, clearing_ende),
                        (crate::fristen::KBKA_CLEARING_ENDE_LABEL, kbka_clearing_ende),
                    ]
                    .into_iter()
                    .filter_map(|(label, due)| due.map(|due| PendingDeadline::new(label, due)))
                    .collect()
                } else {
                    Vec::new()
                };
                let events = vec![BillingEvent::SummenzeitreiheRecorded {
                    direction: Richtung::Eingang,
                    pid,
                    zeitreihe,
                    mabis_zp,
                    bilanzierungsmonat,
                    version,
                    im_erstaufschlag,
                    absender,
                    biko_id,
                    message_ref,
                }];
                Ok(WorkflowOutput::with_outbox_and_deadlines(
                    events,
                    Vec::new(),
                    fenster,
                ))
            }

            BillingCommand::AssessVersion {
                role,
                axis,
                assessment,
                wire,
                message_ref,
            } => {
                let data = open_data(state)?;
                let record = data
                    .version(&assessment.version)
                    .ok_or_else(|| WorkflowError::rejected("the assessed version is unknown"))?;
                let outgoing = wire.is_some();
                if (record.direction == Richtung::Eingang) != outgoing
                    || !assessment.matches(data.zeitreihe, axis, outgoing, &role)
                {
                    return Err(WorkflowError::rejected(format!(
                        "{} / {} is not the assessed series’ addressed decision for {role}",
                        assessment.status.tree, assessment.status.code
                    )));
                }
                if let Some(prior) = &record.assessment {
                    if prior == assessment.as_ref() {
                        return Ok(WorkflowOutput::events(vec![]));
                    }
                    if prior.at >= assessment.at {
                        return Err(WorkflowError::rejected(
                            "an equal or newer assessment is already recorded",
                        ));
                    }
                }
                let outbox = wire
                    .map(|p| {
                        let payload = mako_engine::payload::ReviewedIftstaPayload(*p);
                        mako_engine::outbox::PendingOutbox::typed(&payload.0.receiver, &payload)
                    })
                    .into_iter()
                    .collect();
                Ok(WorkflowOutput::with_outbox(
                    vec![BillingEvent::SeriesAssessed {
                        direction: if outgoing {
                            Richtung::Ausgang
                        } else {
                            Richtung::Eingang
                        },
                        assessment,
                        message_ref,
                    }],
                    outbox,
                ))
            }
            BillingCommand::ReceiveIftsta {
                evidence,
                pid,
                version,
                datenstatus,
                abweisungsgrund,
                message_ref,
            } => {
                let data = state.data().ok_or_else(|| {
                    WorkflowError::invalid_state("filed or received series", state.status_str())
                })?;
                let record = data.version(&version).ok_or_else(|| {
                    WorkflowError::validation(format!(
                        "IFTSTA {pid} names an unknown version {version}"
                    ))
                })?;
                if let (Some(prior), Some(incoming)) = (&record.status_evidence, &evidence) {
                    if incoming.at < prior.at {
                        return Err(WorkflowError::validation(
                            "a newer BIKO assignment is already recorded",
                        ));
                    }
                    if incoming.at == prior.at {
                        return if incoming == prior
                            && record.datenstatus == datenstatus
                            && record.series_rejection == abweisungsgrund
                        {
                            Ok(vec![].into())
                        } else {
                            Err(WorkflowError::validation(
                                "contradictory BIKO decision at the same instant",
                            ))
                        };
                    }
                }
                let raw = pid.as_u32();
                if raw == IFTSTA_ABWEISUNG_PID {
                    if record.direction != Richtung::Ausgang || record.datenstatus.is_some() {
                        return Err(WorkflowError::validation(
                            "21002 must reject a filed version without a BIKO assignment",
                        ));
                    }
                    let grund = abweisungsgrund.ok_or_else(|| {
                        WorkflowError::validation(
                            "IFTSTA 21002 (Abweisung der Summenzeitreihe): Grund ist erforderlich",
                        )
                    })?;
                    if let Some(recorded) = &record.series_rejection {
                        return if recorded == &grund {
                            Ok(vec![].into())
                        } else {
                            Err(WorkflowError::validation(
                                "contradictory rejection for the same version",
                            ))
                        };
                    }
                    return Ok(vec![BillingEvent::SummenzeitreiheAbgewiesen {
                        evidence,
                        pid,
                        version,
                        grund,
                        message_ref,
                    }]
                    .into());
                }
                if IFTSTA_DATENSTATUS_PIDS.contains(&raw) {
                    let ds = datenstatus.ok_or_else(|| {
                        WorkflowError::validation(format!(
                            "IFTSTA {raw} (Datenstatus): der Datenstatus-Code ist erforderlich"
                        ))
                    })?;
                    if record.series_rejection.is_some() {
                        return Err(WorkflowError::validation("the BIKO rejected this version"));
                    }
                    if evidence.is_none() && record.datenstatus == Some(ds) {
                        return Ok(vec![].into());
                    }
                    return Ok(vec![BillingEvent::DatenstatusReceived {
                        evidence,
                        version,
                        datenstatus: ds,
                        pid,
                        message_ref,
                    }]
                    .into());
                }
                // 21000/21001/21005 are this participant's own outbound
                // Prüfmitteilungen. Accepting one as inbound would record a
                // check nobody performed.
                Err(WorkflowError::validation(format!(
                    "IFTSTA {raw} ist eine ausgehende Prüfmitteilung dieses Teilnehmers \
                     und kein Eingang — erwartet 21002, 21003 oder 21004"
                )))
            }

            BillingCommand::CloseClearing { lauf } => {
                let offen = match lauf {
                    crate::fristen::Abrechnungslauf::Bka => matches!(state, BillingState::Offen(_)),
                    crate::fristen::Abrechnungslauf::Kbka => {
                        matches!(state, BillingState::Offen(_) | BillingState::KbkaOffen(_))
                    }
                };
                if !offen {
                    return Ok(WorkflowOutput::events(vec![]));
                }
                Ok(vec![BillingEvent::ClearingGeschlossen { lauf }].into())
            }
        }
    }
}

/// Apply `f` to the record of `version`, leaving every other state untouched.
fn mutate_version(
    state: BillingState,
    version: &SzrVersion,
    f: impl FnOnce(&mut VersionRecord),
) -> BillingState {
    match state {
        BillingState::Offen(mut d) => {
            if let Some(v) = d.versionen.iter_mut().find(|v| &v.version == version) {
                f(v);
            }
            BillingState::Offen(d)
        }
        BillingState::KbkaOffen(mut d) => {
            if let Some(v) = d.versionen.iter_mut().find(|v| &v.version == version) {
                f(v);
            }
            BillingState::KbkaOffen(d)
        }
        BillingState::Geschlossen(mut d) => {
            // A Datenstatus („abgerechnete Daten") still lands after the window
            // closes — it is the BIKO recording what settled.
            if let Some(v) = d.versionen.iter_mut().find(|v| &v.version == version) {
                f(v);
            }
            BillingState::Geschlossen(d)
        }
        new @ BillingState::New => new,
    }
}

/// The settlement facts of a stream that is still open, or an error naming the
/// state that blocked.
fn open_data(state: &BillingState) -> Result<&BillingData, WorkflowError> {
    match state {
        BillingState::Offen(d) | BillingState::KbkaOffen(d) => Ok(d),
        other => Err(WorkflowError::invalid_state("Offen", other.status_str())),
    }
}

// ── Read-model projection ────────────────────────────────────────────────────

/// Read-model record for one MaBiS settlement stream.
#[derive(Debug, Default)]
pub struct BillingRecord {
    /// Current lifecycle stage.
    pub status: &'static str,
    /// Which Summenzeitreihe the stream settles, once known.
    pub zeitreihe: Option<Zeitreihe>,
    /// Bilanzierungsmonat, once known.
    pub bilanzierungsmonat: Option<BillingPeriod>,
    /// Highest version received.
    pub hoechste_version: Option<SzrVersion>,
    /// Datenstatus of the highest version, as last assigned by the BIKO.
    pub datenstatus: Option<Datenstatus>,
    /// Versions with an outstanding negative Prüfmitteilung.
    pub offene_korrekturen: Vec<SzrVersion>,
    /// Total events applied.
    pub event_count: usize,
}

/// In-process read model across MaBiS settlement streams.
#[derive(Debug, Default)]
pub struct BillingProjection {
    /// Map of stream ID → record.
    pub records: HashMap<String, BillingRecord>,
    /// Highest event sequence number processed.
    pub last_seq: u64,
}

impl Projection for BillingProjection {
    fn name(&self) -> &'static str {
        "BillingProjection"
    }

    fn handle_event(&mut self, envelope: &EventEnvelope) {
        self.last_seq = self.last_seq.max(envelope.sequence_number);

        let Ok(event) = envelope.decode::<BillingEvent>() else {
            return;
        };
        let record = self
            .records
            .entry(envelope.stream_id.as_str().to_owned())
            .or_default();
        record.event_count += 1;

        match event {
            BillingEvent::SummenzeitreiheRecorded {
                zeitreihe,
                bilanzierungsmonat,
                version,
                ..
            } => {
                record.status = "Offen";
                record.zeitreihe = Some(zeitreihe);
                record.bilanzierungsmonat = Some(bilanzierungsmonat);
                if record
                    .hoechste_version
                    .as_ref()
                    .is_none_or(|h| &version > h)
                {
                    record.hoechste_version = Some(version);
                    // A new highest version carries no status until the BIKO
                    // assigns one, and supersedes the previous correction need.
                    record.datenstatus = None;
                    record.offene_korrekturen.clear();
                }
            }
            BillingEvent::SeriesAssessed { assessment, .. } => {
                record
                    .offene_korrekturen
                    .retain(|v| v != &assessment.version);
                if assessment.status.result != "Z07" {
                    record.offene_korrekturen.push(assessment.version);
                }
            }
            BillingEvent::SummenzeitreiheAbgewiesen { .. } => {}
            BillingEvent::DatenstatusReceived {
                version,
                datenstatus,
                ..
            } => {
                if record.hoechste_version.as_ref() == Some(&version) {
                    record.datenstatus = Some(datenstatus);
                }
            }
            BillingEvent::ClearingGeschlossen { lauf } => {
                record.status = match lauf {
                    crate::fristen::Abrechnungslauf::Bka if record.status == "Offen" => "KbkaOffen",
                    crate::fristen::Abrechnungslauf::Bka => record.status,
                    crate::fristen::Abrechnungslauf::Kbka => "Geschlossen",
                };
            }
        }
    }
}

// ── Unit tests ───────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    mod checked_assessment {
        use crate::bilanzkreisabrechnung as domain;
        include!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/examples/support/assessment.rs"
        ));
    }
    use super::*;
    use crate::zeitreihen::{Familie, Kategorie};
    use checked_assessment::assessment;

    fn bg() -> Zeitreihe {
        Zeitreihe::new(Familie::BgSzr, Some(Kategorie::B)).expect("Tabelle-1 row")
    }

    /// Build a version from an ordinal — the wire form is an
    /// Erstellungszeitpunkt, so the test ordinals become ascending seconds.
    fn v(n: u32) -> SzrVersion {
        SzrVersion::new(format!("202601011200{n:02}+00")).expect("17 chars")
    }

    fn zp() -> MabisZaehlpunktId {
        MabisZaehlpunktId::new("DE0001111222233334444555566667777").expect("33 chars")
    }

    #[test]
    fn a_pruefmitteilung_states_its_code_and_a_series_states_none() {
        let ergebnis = Pruefergebnis::positiv(bg()).expect("the series has a tree");
        let expected = ergebnis.antwort().clone();
        let BillingCommand::AssessVersion {
            assessment,
            message_ref,
            ..
        } = assessment(v(1), 21_005, "E_0062", "A03", "IFTSTA-1")
        else {
            unreachable!()
        };
        let sent = BillingEvent::SeriesAssessed {
            direction: Richtung::Ausgang,
            assessment,
            message_ref,
        };
        let antwort = sent.antwort().expect("a Prüfmitteilung is an answer");
        assert_eq!(antwort.code, expected.code);
        assert_eq!(
            antwort.codeliste,
            Some(expected.ebd.unwrap_or(expected.tree)),
            "the code travels with the list that publishes it"
        );
        let empfangen = MabisBillingWorkflow::handle(&BillingState::New, receive(1, true))
            .expect("command accepted");
        assert_eq!(empfangen.events[0].antwort(), None);
    }

    #[test]
    fn verlauf_states_the_messages_and_nothing_else() {
        assert_eq!(
            BillingEvent::SummenzeitreiheAbgewiesen {
                evidence: None,
                pid: Pruefidentifikator::new(IFTSTA_ABWEISUNG_PID).expect("valid"),
                version: v(1),
                grund: "x".to_owned(),
                message_ref: MessageRef::new("IFTSTA-1"),
            }
            .verlauf(),
            Some(Verlauf {
                richtung: Richtung::Eingang,
                pid: Some(21_002),
                message_ref: Some("IFTSTA-1".to_owned()),
            })
        );
        let empfangen = MabisBillingWorkflow::handle(&BillingState::New, receive(1, true))
            .expect("command accepted");
        assert_eq!(
            empfangen.events[0].verlauf(),
            Some(Verlauf {
                richtung: Richtung::Eingang,
                pid: Some(SUMMENZEITREIHE_PID),
                message_ref: Some("MSCONS-1".to_owned()),
            })
        );
        assert_eq!(
            BillingEvent::ClearingGeschlossen {
                lauf: crate::fristen::Abrechnungslauf::Bka,
            }
            .verlauf(),
            None
        );
    }

    fn receive(version: u32, im_erstaufschlag: bool) -> BillingCommand {
        receive_as(SUMMENZEITREIHE_PID, bg(), version, im_erstaufschlag)
    }

    fn receive_as(
        pid: u32,
        zeitreihe: Zeitreihe,
        version: u32,
        im_erstaufschlag: bool,
    ) -> BillingCommand {
        BillingCommand::ReceiveSummenzeitreihe {
            pid: Pruefidentifikator::new(pid).expect("valid PID"),
            zeitreihe,
            mabis_zp: zp(),
            bilanzierungsmonat: BillingPeriod::new("2026-01"),
            version: v(version),
            im_erstaufschlag,
            clearing_ende: Some(time::OffsetDateTime::UNIX_EPOCH),
            kbka_clearing_ende: Some(time::OffsetDateTime::UNIX_EPOCH),
            absender: MarktpartnerCode::new("9900357000004"),
            biko_id: BikoId::new("10YDE-VE-------2"),
            message_ref: MessageRef::new(format!("MSCONS-{version}")),
        }
    }

    fn apply_all(state: BillingState, events: &[BillingEvent]) -> BillingState {
        events.iter().fold(state, MabisBillingWorkflow::apply)
    }

    fn run(cmds: Vec<BillingCommand>) -> BillingState {
        run_from(BillingState::default(), cmds)
    }

    fn run_from(state: BillingState, cmds: Vec<BillingCommand>) -> BillingState {
        cmds.into_iter().fold(state, |s, c| {
            let out = MabisBillingWorkflow::handle(&s, c).expect("command accepted");
            apply_all(s, &out.events)
        })
    }

    /// The version that opens the settlement registers the close of both its
    /// clearing windows, BKA and KBKA; a later version registers nothing,
    /// because the windows are already running.
    #[test]
    fn the_first_version_registers_the_clearing_close() {
        let first = MabisBillingWorkflow::handle(&BillingState::default(), receive(1, true))
            .expect("accepted");
        let labels: Vec<&str> = first.deadlines.iter().map(|d| d.label.as_str()).collect();
        assert_eq!(
            labels,
            [
                crate::fristen::CLEARING_ENDE_LABEL,
                crate::fristen::KBKA_CLEARING_ENDE_LABEL
            ]
        );

        let state = apply_all(BillingState::default(), &first.events);
        let second = MabisBillingWorkflow::handle(&state, receive(2, false)).expect("accepted");
        assert!(second.deadlines.is_empty());
    }

    #[test]
    fn a_stream_accumulates_versions() {
        let state = run(vec![receive(1, true), receive(2, false), receive(7, false)]);
        let d = state.data().expect("open");
        assert_eq!(d.versionen.len(), 3);
        assert_eq!(d.hoechste_version(), Some(&v(7)));
        assert!(d.versionen[0].im_erstaufschlag);
        assert!(!d.versionen[1].im_erstaufschlag);
    }

    #[test]
    fn versions_must_ascend() {
        // Kap. 3.8.2 — a repeated or lower version is a filing error, not a
        // second attempt at the same one.
        let state = run(vec![receive(3, true)]);
        for v in [1, 3] {
            assert!(
                MabisBillingWorkflow::handle(&state, receive(v, false)).is_err(),
                "version {v} must be refused after 3"
            );
        }
        assert!(MabisBillingWorkflow::handle(&state, receive(4, false)).is_ok());
    }

    #[test]
    fn a_kategorie_c_series_has_no_settlement_stream() {
        // Kap. 3.8.3 — neither Prüfmitteilung nor Datenstatus, so nothing to
        // settle and nothing this workflow can do with it.
        let cmd = receive_as(
            SUMMENZEITREIHE_PID,
            Zeitreihe::new(Familie::BgSzr, Some(Kategorie::C)).unwrap(),
            1,
            true,
        );
        assert!(MabisBillingWorkflow::handle(&BillingState::New, cmd).is_err());
    }

    #[test]
    fn only_the_mabis_zeitreihen_pids_open_a_settlement() {
        for pid in [SUMMENZEITREIHE_PID, 13_020, 13_023] {
            assert!(ist_zeitreihen_pid(pid), "{pid}");
            let cmd = receive_as(pid, bg(), 1, true);
            assert!(MabisBillingWorkflow::handle(&BillingState::New, cmd).is_ok());
        }
        // 13021 meteorologische Daten, 13022 TR-scharfe Einzelzeitreihe and
        // 13026 EEG-Überführungszeitreihe are not MaBiS Summenzeitreihen.
        for pid in [13_021_u32, 13_022, 13_026] {
            assert!(!ist_zeitreihen_pid(pid), "{pid}");
            let cmd = receive_as(pid, bg(), 1, true);
            assert!(MabisBillingWorkflow::handle(&BillingState::New, cmd).is_err());
        }
    }

    #[test]
    fn pruefmitteilung_needs_a_version_that_arrived() {
        let state = run(vec![receive(1, true)]);
        let cmd = assessment(v(2), 21_005, "E_0062", "A03", "PM-1");
        assert!(MabisBillingWorkflow::handle(&state, cmd).is_err());
    }

    #[test]
    fn an_inbound_pid_cannot_be_sent_as_a_pruefmitteilung() {
        let state = run(vec![receive(1, true)]);
        for pid in [21_002_u32, 21_003, 21_004] {
            let cmd = assessment(v(1), pid, "E_0062", "A03", "PM-1");
            assert!(
                MabisBillingWorkflow::handle(&state, cmd).is_err(),
                "{pid} is inbound"
            );
        }
    }

    #[test]
    fn an_outbound_pid_cannot_arrive_as_an_inbound_iftsta() {
        // 21000/21001/21005 are this participant's own Prüfmitteilungen.
        let state = run(vec![receive(1, true)]);
        for pid in IFTSTA_PRUEFMITTEILUNG_PIDS {
            let cmd = BillingCommand::ReceiveIftsta {
                evidence: None,
                pid: Pruefidentifikator::new(*pid).expect("valid"),
                version: v(1),
                datenstatus: Some(Datenstatus::Abrechnungsdaten),
                abweisungsgrund: None,
                message_ref: MessageRef::new("IN-1"),
            };
            assert!(
                MabisBillingWorkflow::handle(&state, cmd).is_err(),
                "{pid} is outbound"
            );
        }
    }

    #[test]
    fn both_21003_and_21004_carry_a_datenstatus() {
        for pid in IFTSTA_DATENSTATUS_PIDS {
            let state = run(vec![
                receive(1, false),
                BillingCommand::ReceiveIftsta {
                    evidence: None,
                    pid: Pruefidentifikator::new(*pid).expect("valid"),
                    version: v(1),
                    datenstatus: Some(Datenstatus::Pruefdaten),
                    abweisungsgrund: None,
                    message_ref: MessageRef::new("DS-1"),
                },
            ]);
            assert_eq!(
                state.data().unwrap().version(&v(1)).unwrap().datenstatus,
                Some(Datenstatus::Pruefdaten),
                "PID {pid} must set the Datenstatus"
            );
        }
    }

    #[test]
    fn a_datenstatus_message_without_a_code_is_refused() {
        let state = run(vec![receive(1, false)]);
        let cmd = BillingCommand::ReceiveIftsta {
            evidence: None,
            pid: Pruefidentifikator::new(21_004).expect("valid"),
            version: v(1),
            datenstatus: None,
            abweisungsgrund: None,
            message_ref: MessageRef::new("DS-1"),
        };
        assert!(MabisBillingWorkflow::handle(&state, cmd).is_err());
    }

    #[test]
    fn a_negative_pruefmitteilung_leaves_the_datenstatus_alone() {
        // Kap. 3.8.3: „Eine negative Prüfmitteilung verändert nicht den
        // Datenstatus einer Summenzeitreihe."
        let state = run(vec![
            receive(1, true),
            BillingCommand::ReceiveIftsta {
                evidence: None,
                pid: Pruefidentifikator::new(21_004).expect("valid"),
                version: v(1),
                datenstatus: Some(Datenstatus::Abrechnungsdaten),
                abweisungsgrund: None,
                message_ref: MessageRef::new("DS-1"),
            },
            assessment(v(1), 21_005, "E_0062", "A02", "PM-1"),
        ]);
        let v = state.data().unwrap().version(&v(1)).unwrap();
        assert_eq!(v.datenstatus, Some(Datenstatus::Abrechnungsdaten));
        assert_eq!(v.assessment.as_ref().unwrap().status.result, "Z08");
    }

    #[test]
    fn a_received_series_cannot_be_rejected_as_our_filing() {
        let state = run(vec![receive(1, true)]);
        let rejection = BillingCommand::ReceiveIftsta {
            evidence: None,
            pid: Pruefidentifikator::new(IFTSTA_ABWEISUNG_PID).expect("valid"),
            version: v(1),
            datenstatus: None,
            abweisungsgrund: Some("MaBiS-ZP nicht aktiv".into()),
            message_ref: MessageRef::new("AB-1"),
        };
        assert!(MabisBillingWorkflow::handle(&state, rejection).is_err());
    }

    #[test]
    fn an_abweisung_without_a_reason_is_refused() {
        let state = run(vec![receive(1, true)]);
        let cmd = BillingCommand::ReceiveIftsta {
            evidence: None,
            pid: Pruefidentifikator::new(IFTSTA_ABWEISUNG_PID).expect("valid"),
            version: v(1),
            datenstatus: None,
            abweisungsgrund: None,
            message_ref: MessageRef::new("AB-1"),
        };
        assert!(MabisBillingWorkflow::handle(&state, cmd).is_err());
    }

    #[test]
    fn the_highest_abrechnungsrelevante_version_settles() {
        let ds = |n: u32, s: Datenstatus| BillingCommand::ReceiveIftsta {
            evidence: None,
            pid: Pruefidentifikator::new(21_004).expect("valid"),
            version: v(n),
            datenstatus: Some(s),
            abweisungsgrund: None,
            message_ref: MessageRef::new(format!("DS-{n}")),
        };
        let state = run(vec![
            receive(1, true),
            ds(1, Datenstatus::Abrechnungsdaten),
            receive(2, false),
            ds(2, Datenstatus::Pruefdaten),
            receive(3, false),
            ds(3, Datenstatus::Abrechnungsdaten),
        ]);
        let d = state.data().unwrap();
        assert_eq!(
            d.abrechnungsrelevante_version().map(|r| &r.version),
            Some(&v(3)),
            "V2 is only Prüfdaten, so V3 settles — not the highest version overall"
        );
    }

    /// After the BKA window a version enters the KBKA Clearingphase
    /// (Kap. 9.7.1, S. 112); after the KBKA window nothing is filed.
    #[test]
    fn a_closed_window_takes_no_further_version() {
        let state = run(vec![
            receive(1, true),
            BillingCommand::CloseClearing {
                lauf: crate::fristen::Abrechnungslauf::Bka,
            },
        ]);
        assert_eq!(state.status_str(), "KbkaOffen");
        let out = MabisBillingWorkflow::handle(&state, receive(2, false))
            .expect("a KBKA version is accepted");
        assert!(out.deadlines.is_empty(), "the windows are already running");
        let state = apply_all(state, &out.events);
        assert_eq!(state.data().map(|d| d.versionen.len()), Some(2));

        let state = run_from(
            state,
            vec![BillingCommand::CloseClearing {
                lauf: crate::fristen::Abrechnungslauf::Kbka,
            }],
        );
        assert_eq!(state.status_str(), "Geschlossen");
        assert!(MabisBillingWorkflow::handle(&state, receive(3, false)).is_err());
    }

    /// Each label closes its own run, and only from the state it closes.
    #[test]
    fn each_clearing_label_closes_its_own_run() {
        let deadline = |label: &str| {
            mako_engine::deadline::Deadline::new(
                mako_engine::ids::StreamId::new("process/t/p"),
                mako_engine::ids::ProcessId::new(),
                mako_engine::ids::TenantId::new(),
                mako_engine::version::WorkflowId::new(
                    WORKFLOW_NAME,
                    mako_engine::version::FormatVersion::new("FV2026-10-01"),
                ),
                label,
                time::OffsetDateTime::UNIX_EPOCH,
            )
        };
        let bka = deadline(crate::fristen::CLEARING_ENDE_LABEL);
        let kbka = deadline(crate::fristen::KBKA_CLEARING_ENDE_LABEL);
        let lauf = |d: &mako_engine::deadline::Deadline, s: &BillingState| {
            match MabisBillingWorkflow::on_deadline(d, s) {
                Some(BillingCommand::CloseClearing { lauf }) => Some(lauf),
                _ => None,
            }
        };
        let offen = run(vec![receive(1, true)]);
        assert_eq!(
            lauf(&bka, &offen),
            Some(crate::fristen::Abrechnungslauf::Bka)
        );
        assert_eq!(
            lauf(&kbka, &offen),
            Some(crate::fristen::Abrechnungslauf::Kbka)
        );
        let kbka_offen = run_from(
            offen,
            vec![BillingCommand::CloseClearing {
                lauf: crate::fristen::Abrechnungslauf::Bka,
            }],
        );
        assert_eq!(lauf(&bka, &kbka_offen), None, "the BKA window is closed");
        assert_eq!(
            lauf(&kbka, &kbka_offen),
            Some(crate::fristen::Abrechnungslauf::Kbka)
        );
        let geschlossen = run_from(
            kbka_offen,
            vec![BillingCommand::CloseClearing {
                lauf: crate::fristen::Abrechnungslauf::Kbka,
            }],
        );
        assert_eq!(lauf(&bka, &geschlossen), None);
        assert_eq!(lauf(&kbka, &geschlossen), None);
    }

    #[test]
    fn a_datenstatus_still_lands_after_the_window_closed() {
        // The Abrechnungsstichtag is *after* the clearing window: the BIKO
        // assigns „abgerechnete Daten" on the 42. WT, long after the 30. WT.
        let state = run(vec![
            receive(1, true),
            BillingCommand::CloseClearing {
                lauf: crate::fristen::Abrechnungslauf::Bka,
            },
        ]);
        let evt = BillingEvent::DatenstatusReceived {
            evidence: None,
            version: v(1),
            datenstatus: Datenstatus::AbgerechneteDaten,
            pid: Pruefidentifikator::new(21_004).expect("valid"),
            message_ref: MessageRef::new("DS-final"),
        };
        let state = MabisBillingWorkflow::apply(state, &evt);
        assert!(
            state
                .data()
                .unwrap()
                .version(&v(1))
                .unwrap()
                .datenstatus
                .unwrap()
                .ist_abgerechnet()
        );
    }

    #[test]
    fn closing_twice_is_a_no_op() {
        let close = |lauf| BillingCommand::CloseClearing { lauf };
        let state = run(vec![
            receive(1, true),
            close(crate::fristen::Abrechnungslauf::Bka),
        ]);
        let out = MabisBillingWorkflow::handle(&state, close(crate::fristen::Abrechnungslauf::Bka))
            .expect("idempotent");
        assert!(out.events.is_empty());
        let state = run_from(state, vec![close(crate::fristen::Abrechnungslauf::Kbka)]);
        let out =
            MabisBillingWorkflow::handle(&state, close(crate::fristen::Abrechnungslauf::Kbka))
                .expect("idempotent");
        assert!(out.events.is_empty());
    }

    #[test]
    fn korrekturbedarf_tracks_only_the_highest_version() {
        let state = run(vec![
            receive(1, true),
            assessment(v(1), 21_005, "E_0062", "A02", "PM-1"),
        ]);
        assert_eq!(state.data().unwrap().offener_korrekturbedarf(), vec![&v(1)]);
        // The correction arrives as a new version: the need is met.
        let state = {
            let out = MabisBillingWorkflow::handle(&state, receive(2, false)).unwrap();
            apply_all(state, &out.events)
        };
        assert!(state.data().unwrap().offener_korrekturbedarf().is_empty());
    }

    #[test]
    fn no_command_is_accepted_before_the_first_version() {
        for cmd in [
            assessment(v(1), 21_005, "E_0062", "A03", "PM-1"),
            BillingCommand::ReceiveIftsta {
                evidence: None,
                pid: Pruefidentifikator::new(21_004).expect("valid"),
                version: v(1),
                datenstatus: Some(Datenstatus::Pruefdaten),
                abweisungsgrund: None,
                message_ref: MessageRef::new("DS-1"),
            },
        ] {
            assert!(MabisBillingWorkflow::handle(&BillingState::New, cmd).is_err());
        }
    }
}
