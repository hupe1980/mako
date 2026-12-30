//! The Antwortcode catalogue — every code an LF may put in `SG4 STS+E01`.
//!
//! Each EBD is its own Codeliste (UTILMD MIG Strom S2.2, `STS` DE 1131:
//! „Diesem Datenelement werden Codes aus den Codelisten des Dokumentes
//! Entscheidungsbaum-Diagramme verwendet. Jeder Entscheidungsbaum gilt als
//! Codeliste."). The AHB then restricts a Bestätigung to that EBD's
//! **Zustimmungs**-Cluster and an Ablehnung to its **Ablehnungs**-Cluster.
//!
//! Two consequences the type system enforces here:
//!
//! 1. A code belongs to exactly one EBD. `A32` means „kein Einzug, Kunde
//!    identisch" in `E_0624` and appears in no other tree — putting it on a
//!    `55009` (whose tree is `E_0609`) is not a wrong reason, it is an
//!    undefined code.
//! 2. The **cluster decides the PID**. `A31` is a Zustimmung, so it rides
//!    `55011`; `A30` is an Ablehnung, so it rides `55012`. Deriving the PID
//!    from an `accepted: bool` the caller passes alongside the code lets the
//!    two disagree.
//!
//! Source: BDEW *Entscheidungsbaum-Diagramme und Codelisten* **4.3**
//! (01.04.2026) — Strom Kap. 6.2.1 (`E_0614`), 6.4.1 (`E_0609`), 6.6.3
//! (`E_0624`); Gas Kap. 13.3.1 (`E_3001`), 13.5.1 (`E_3002`), 13.6.3
//! (`E_3020`).

use serde::{Deserialize, Serialize};

/// Which side of an EBD a code sits on.
///
/// The BDEW prints „Cluster: …" beside every code, and **the name is the tree's
/// own**. Most answer trees pair Zustimmung with Ablehnung, and there the
/// cluster selects the answer PID. `E_0595` („Bestellung prüfen") pairs
/// „Änderung der Daten" with „keine Änderung der Daten", which is a *different
/// axis*: it says whether a Stammdatenänderung follows the Bearbeitungsstand,
/// not whether the Bestellung was granted. `A06` sits in „Änderung der Daten"
/// while stating that no change is made — because the Verantwortliche still
/// sends its own data back.
///
/// Collapsing the two pairs would read `A06` as an agreement, so they are
/// distinct variants and [`AntwortCode::ist_zustimmung`] answers `None` off the
/// agreement axis.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Cluster {
    /// The answer agrees — carried by the Bestätigungs-PID.
    Zustimmung,
    /// The answer refuses — carried by the Ablehnungs-PID.
    Ablehnung,
    /// `E_0595` — a Stammdatenänderung follows this Bearbeitungsstand.
    AenderungDerDaten,
    /// `E_0595` — none follows.
    KeineAenderungDerDaten,
    /// MaBiS — the message is **refused before it is assessed**.
    ///
    /// An Abweisung is not a weaker Ablehnung: it says the message never
    /// entered the check at all (arrived after the Clearingfrist, names an
    /// inactive Bilanzierungsmonat, repeats a version already held). MaBiS
    /// Kap. 9.8.2 Nr. 2 turns that into an observable difference — a
    /// **abgewiesene Prüfmitteilung is not forwarded**, an abgelehnte is.
    /// Collapsing the two into `Ablehnung` forwards traffic the BIKO must not
    /// see, so they stay distinct; ask [`Cluster::ist_abweisung`].
    Abweisung,
    /// MaBiS Listenabgleich — **the whole list is refused**.
    ///
    /// The answer carries no positions: the list was never assessable (not
    /// subscribed, version not permitted, implausible period). The sender must
    /// resend a whole list.
    AblehnungDerGesamtenListe,
    /// MaBiS Listenabgleich — refused **with a Korrekturliste**.
    ///
    /// The list was assessable and individual positions are wrong, so the
    /// answer is itself a list: one entry per disputed Marktlokation. The
    /// correction count is the payload, which is why this cannot share a
    /// variant with [`Cluster::AblehnungDerGesamtenListe`] — one carries
    /// positions and the other must not.
    KorrekturlisteWegenAblehnung,
    /// MaBiS — the tree publishes **only** reasons to complain.
    ///
    /// `E_0100` (Profile bzw. Profilscharen prüfen), `E_0068` and `E_0104`
    /// print no „Cluster:" line beside their codes, because every code in them
    /// is a Reklamationsgrund and there is no positive counterpart to
    /// distinguish. This crate still needs a cluster to key the catalogue on,
    /// so it names that single cluster rather than inventing an `Ablehnung`
    /// the document does not print.
    ///
    /// It is **off the agreement axis**: a Profil-Reklamation does not
    /// invalidate the profile it complains about, so
    /// [`AntwortCode::ist_zustimmung`] answers `None` here.
    Reklamation,
    /// Sperrprozess — the act is done (`E_0472`, `E_0499` and their Gas
    /// counterparts). It reports an outcome and agrees to nothing.
    Erfolgreich,
    /// Sperrprozess — the act could not be carried out.
    Gescheitert,
}

impl Cluster {
    /// The BDEW's own wording, as it appears beside the code.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Zustimmung => "Zustimmung",
            Self::Ablehnung => "Ablehnung",
            Self::AenderungDerDaten => "Änderung der Daten",
            Self::KeineAenderungDerDaten => "keine Änderung der Daten",
            Self::Abweisung => "Abweisung",
            Self::AblehnungDerGesamtenListe => "Ablehnung der gesamten Liste",
            Self::KorrekturlisteWegenAblehnung => "Korrekturliste wegen Ablehnung",
            Self::Reklamation => "Reklamation",
            Self::Erfolgreich => "erfolgreich",
            Self::Gescheitert => "gescheitert",
        }
    }

    /// `true` when the message was refused **before** it was assessed.
    ///
    /// MaBiS Kap. 9.8.2 Nr. 2: an abgewiesene Prüfmitteilung is not forwarded
    /// to the next market partner, an abgelehnte is. Every caller that decides
    /// whether to forward must branch on this and not on
    /// [`AntwortCode::ist_zustimmung`], which reads both as `Some(false)`.
    #[must_use]
    pub const fn ist_abweisung(self) -> bool {
        matches!(self, Self::Abweisung)
    }

    /// `true` when a Stammdatenänderung follows the answer carrying this code.
    ///
    /// `None` for the Zustimmung/Ablehnung pair, which says nothing about
    /// follow-up data.
    #[must_use]
    pub const fn sendet_stammdatenaenderung(self) -> Option<bool> {
        match self {
            Self::AenderungDerDaten => Some(true),
            Self::KeineAenderungDerDaten => Some(false),
            Self::Zustimmung
            | Self::Ablehnung
            | Self::Abweisung
            | Self::AblehnungDerGesamtenListe
            | Self::KorrekturlisteWegenAblehnung
            | Self::Reklamation
            | Self::Erfolgreich
            | Self::Gescheitert => None,
        }
    }
}

/// One published Antwortcode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AntwortCode {
    /// DE 9013 — the code itself (`A10`, `A35`, `E15`, `Z12`, …).
    pub code: &'static str,
    /// The **Entscheidungsbaum** that publishes it, or `None` where the answer
    /// names no tree at all.
    ///
    /// This is the identity a code is resolved against — it is *not* necessarily
    /// what goes on the wire. Several BDEW answer trees publish their codes
    /// through separately numbered **Codelisten** (`S_00xx` Strom, `G_00xx`
    /// Gas), and it is the Codeliste that DE 1131 / DE 1082 must name. Ask
    /// [`AntwortCode::wire_codeliste`] for the wire value.
    ///
    /// Where the **answer PID** rather than the cluster picks the Codeliste —
    /// the GeLi Gas Antwort auf Änderung, whose tree `E_3010` publishes
    /// `G_0016`, `G_0019` and `G_0022` for three different Antworten — the
    /// Codeliste is the identity, and this field names it.
    pub ebd: Option<&'static str>,
    /// Zustimmung or Ablehnung.
    pub cluster: Cluster,
    /// The BDEW's own wording, for the operator queue and the audit log.
    pub bedeutung: &'static str,
    /// `true` when the BDEW requires a written Erläuterung alongside the code
    /// (`FTX+ACB`). Sending one of these bare is an incomplete answer.
    pub braucht_bemerkung: bool,
}

impl AntwortCode {
    /// `true` when this code agrees with the request, `false` when it refuses.
    ///
    /// `None` on a tree whose cluster is not the agreement axis — `E_0595` says
    /// whether a Stammdatenänderung follows, and neither of its clusters is a
    /// Zustimmung. A caller that derives an answer PID from agreement must
    /// handle that rather than read `false` as a refusal.
    #[must_use]
    pub const fn ist_zustimmung(&self) -> Option<bool> {
        match self.cluster {
            Cluster::Zustimmung => Some(true),
            Cluster::Ablehnung
            | Cluster::Abweisung
            | Cluster::AblehnungDerGesamtenListe
            | Cluster::KorrekturlisteWegenAblehnung => Some(false),
            // Off the agreement axis: `E_0595` states whether data follows, and
            // a Profil-Reklamation does not invalidate the profile.
            // A field outcome answers nobody's request.
            Cluster::AenderungDerDaten
            | Cluster::KeineAenderungDerDaten
            | Cluster::Reklamation
            | Cluster::Erfolgreich
            | Cluster::Gescheitert => None,
        }
    }

    /// `true` when a Stammdatenänderung follows the answer carrying this code
    /// (`E_0595`); `None` on the agreement axis.
    #[must_use]
    pub const fn sendet_stammdatenaenderung(&self) -> Option<bool> {
        self.cluster.sendet_stammdatenaenderung()
    }

    /// The value the answer must carry in **UTILMD `SG4 STS+E01` DE 1131** or
    /// **ORDRSP `SG2 AJT` DE 1082** — the identifier of the *Codeliste*, which
    /// is not always the EBD number.
    ///
    /// The BDEW prints two different things in that data element:
    ///
    /// | AHB wording | Example | Trees |
    /// |---|---|---|
    /// | „EBD Nr. `E_xxxx`" | `E_0622`, `E_0249` | every GPKE/GeLi Gas tree, and the Messlokationsänderung |
    /// | „Codeliste Strom/Gas Nr. `S_xxxx`/`G_xxxx`" | `S_0090`, `G_0051` | every WiM MSB-Wechsel, Weiterverpflichtung, Gerätewechselabsicht and Geräteübernahme answer |
    ///
    /// Where a tree publishes through Codelisten, the **cluster** picks which
    /// one — a Bestätigung and an Ablehnung name different lists. Sending the
    /// EBD number instead is a rejected message, not a cosmetic difference.
    ///
    /// Source: UTILMD AHB Strom 2.2 Kap. 10, UTILMD AHB Gas 1.2 Kap. 6,
    /// ORDRSP AHB 1.1b Kap. 4.
    #[must_use]
    pub fn wire_codeliste(&self) -> Option<&'static str> {
        let ebd = self.ebd?;
        Some(wire_codeliste(ebd, self.cluster).unwrap_or(ebd))
    }
}

/// The Codeliste identifier DE 1131 / DE 1082 must carry for an answer drawn
/// from `ebd` on `cluster`, or `None` when the EBD number itself is the wire
/// value.
///
/// See [`AntwortCode::wire_codeliste`] for why the two differ.
#[must_use]
pub fn wire_codeliste(ebd: &str, cluster: Cluster) -> Option<&'static str> {
    let (_, zustimmung, ablehnung) = WIRE_CODELISTEN.iter().find(|(id, _, _)| *id == ebd)?;
    match cluster {
        Cluster::Zustimmung => Some(zustimmung),
        Cluster::Ablehnung => Some(ablehnung),
        // The Datenänderung axis belongs to `E_0595` and the MaBiS clusters to
        // the MaBiS trees; all of them name their EBD on the wire.
        Cluster::AenderungDerDaten
        | Cluster::KeineAenderungDerDaten
        | Cluster::Abweisung
        | Cluster::AblehnungDerGesamtenListe
        | Cluster::KorrekturlisteWegenAblehnung
        | Cluster::Reklamation
        | Cluster::Erfolgreich
        | Cluster::Gescheitert => None,
    }
}

/// Trees whose codes ride the wire under a **Codeliste** number rather than the
/// EBD number, as `(ebd, Zustimmungs-Codeliste, Ablehnungs-Codeliste)`.
///
/// Every entry is read off the AHB column „SG4 STS 1131" resp. „SG2 AJT 1082"
/// for the two answer Prüfidentifikatoren of that process. An EBD absent from
/// this table names itself, which is what every GPKE and GeLi Gas tree does.
///
/// Sources: UTILMD AHB Strom 2.2 (01.04.2026) Kap. 10.1–10.4; UTILMD AHB Gas
/// 1.2 (01.04.2026) Kap. 6.1–6.5; ORDRSP AHB 1.1b Kap. 4; and BDEW
/// *Entscheidungsbaum-Diagramme und Codelisten* 4.3 Kap. 8 (Strom) and 14 (Gas),
/// which is where the `S_`/`G_` lists themselves are published.
pub const WIRE_CODELISTEN: &[(&str, &str, &str)] = &[
    // ── WiM Strom (EBD 4.3 Kap. 8) ────────────────────────────────────────────
    (EBD_KUENDIGUNG_MSB, "S_0090", "S_0054"),
    (EBD_ANMELDUNG_MSB, "S_0055", "S_0056"),
    (EBD_ABMELDUNG_MSB, "S_0059", "S_0060"),
    (EBD_VERPFLICHTUNGSANFRAGE, "S_0063", "S_0064"),
    (EBD_WEITERVERPFLICHTUNG, "S_0061", "S_0062"),
    (EBD_GERAETEWECHSELABSICHT, "S_0065", "S_0066"),
    (EBD_BESTELLUNG_GERAETEUEBERNAHME, "S_0067", "S_0068"),
    (EBD_GESAMTVORGANG, "S_0057", "S_0057"),
    // ── GeLi Gas Anfrage zur Stammdatenänderung (EBD 4.3 Kap. 13.13–13.14) ──
    // The list each tree's 44142 column names (UTILMD AHB Gas 1.2 Kap.
    // 5.12.1, `[4]` / `[241]`); `E_3013`'s other lists answer other Antworten
    // and are catalogued under their own numbers (`G_0034`–`G_0036`).
    (EBD_ANFRAGE_STAMMDATEN_LF_GAS, "G_0031", "G_0031"),
    (EBD_ANFRAGE_STAMMDATEN_MSB_GAS, "G_0069", "G_0069"),
    // ── WiM Gas (EBD 4.3 Kap. 14) ─────────────────────────────────────────────
    (EBD_KUENDIGUNG_MSB_GAS, "G_0052", "G_0051"),
    (EBD_ANMELDUNG_MSB_GAS, "G_0054", "G_0053"),
    (EBD_ABMELDUNG_MSB_GAS, "G_0058", "G_0057"),
    (EBD_VERPFLICHTUNGSANFRAGE_GAS, "G_0070", "G_0071"),
    (EBD_WEITERVERPFLICHTUNG_GAS, "G_0072", "G_0073"),
    (EBD_GERAETEWECHSELABSICHT_GAS, "G_0059", "G_0060"),
    (EBD_BESTELLUNG_GERAETEUEBERNAHME_GAS, "G_0061", "G_0074"),
    (EBD_GESAMTVORGANG_GAS, "G_0055", "G_0055"),
    // ── Anforderung / Reklamation von Werten (EBD 4.3 Kap. 8.18–8.23) ──────
    (EBD_ANFORDERUNG_WERT_NB, "S_0073", "S_0073"),
    (EBD_ANFORDERUNG_WERT_NB_MSB, "S_0074", "S_0074"),
    (EBD_ANFORDERUNG_WERT_LF, "S_0075", "S_0075"),
    (EBD_ANFORDERUNG_WERT_LF_MSB, "S_0074", "S_0074"),
    (EBD_ANFORDERUNG_WERT_MSB, "S_0074", "S_0074"),
    (EBD_REKLAMATION_WERTE_NB, "S_0076", "S_0076"),
    (EBD_REKLAMATION_WERTE_NB_MSB, "S_0077", "S_0077"),
    (EBD_REKLAMATION_WERTE_LF, "S_0078", "S_0078"),
    (EBD_REKLAMATION_WERTE_LF_MSB, "S_0077", "S_0077"),
    (EBD_REKLAMATION_WERTE_UENB, "S_0079", "S_0079"),
    // ── MMM Allokationsliste Gas (EBD 4.3 Kap. 11.1.1) ─────────────────────
    (EBD_ABONNEMENT_ALLOKATIONSLISTE, "G_0001", "G_0001"),
    (
        EBD_MMM_RECHNUNG,
        MMM_RECHNUNG_CODELISTE,
        MMM_RECHNUNG_CODELISTE,
    ),
    (EBD_AGGREGATE_MMM, "G_0080", "G_0080"),
    (EBD_WIM_RECHNUNG_NB_GAS, "G_0083", "G_0083"),
    (EBD_WIM_RECHNUNG_MSBN_GAS, "G_0084", "G_0084"),
    (EBD_WIM_RECHNUNG_MELO_GAS, "G_0083", "G_0083"),
    (EBD_WIM_STORNO_GAS, "G_0085", "G_0085"),
    (EBD_WIM_STORNO_MSBN_GAS, "G_0086", "G_0086"),
    // ── Nicht-Zahlungsavis prüfen, Netznutzung (COMDIS AHB 1.0h Kap. 9, S. 8) ─
    (
        EBD_NNA_NICHT_ZAHLUNGSAVIS,
        NNA_NICHT_ZAHLUNGSAVIS_CODELISTE,
        NNA_NICHT_ZAHLUNGSAVIS_CODELISTE,
    ),
    (
        EBD_NNA_GAS_NICHT_ZAHLUNGSAVIS,
        NNA_GAS_NICHT_ZAHLUNGSAVIS_CODELISTE,
        NNA_GAS_NICHT_ZAHLUNGSAVIS_CODELISTE,
    ),
];

macro_rules! code {
    ($code:literal, $ebd:expr, $cluster:ident, $bedeutung:literal) => {
        $crate::codes::AntwortCode {
            code: $code,
            ebd: $ebd,
            cluster: $crate::codes::Cluster::$cluster,
            bedeutung: $bedeutung,
            braucht_bemerkung: false,
        }
    };
    ($code:literal, $ebd:expr, $cluster:ident, $bedeutung:literal, bemerkung) => {
        $crate::codes::AntwortCode {
            code: $code,
            ebd: $ebd,
            cluster: $crate::codes::Cluster::$cluster,
            bedeutung: $bedeutung,
            braucht_bemerkung: true,
        }
    };
}

// `mabis::codes` is the only module that names the macro by path
// (`use crate::codes::{AntwortCode, code}`); every other user is textually
// inside this file. Gated to match, so a role-scoped build that leaves MaBiS
// out does not carry an unused re-export — the role features exist precisely to
// build a binary containing only one Marktrolle's trees.
#[cfg(any(feature = "role-mabis", feature = "role-emob"))]
pub(crate) use code;

// ── E_0609 — Abmeldung prüfen (Lieferende von NB an LF, 55007 → 55008/55009) ──

/// EBD id of the „Abmeldung prüfen" tree the LF runs on an inbound `55007`.
pub const EBD_ABMELDUNG: &str = "E_0609";
const E_0609: Option<&'static str> = Some(EBD_ABMELDUNG);

/// `E_0609` — verbrauchende / ruhende Marktlokation branch (Prüfschritte 10–130).
pub const E_0609_CODES: &[AntwortCode] = &[
    code!(
        "A01",
        E_0609,
        Ablehnung,
        "Bei der in der Abmeldung genannten Marktlokation handelt es sich nicht um eine „ruhende Marktlokation\" einer Kundenanlage"
    ),
    code!(
        "A02",
        E_0609,
        Ablehnung,
        "Lieferende zum Abmeldedatum wurde bereits bestätigt"
    ),
    code!(
        "A03",
        E_0609,
        Ablehnung,
        "Vorlauffrist wurde nicht eingehalten"
    ),
    code!(
        "A04",
        E_0609,
        Ablehnung,
        "Dem LF liegen Informationen vor, dass die Marktlokation nicht stillgelegt wird/wurde",
        bemerkung
    ),
    code!(
        "A05",
        E_0609,
        Ablehnung,
        "Das Lieferende muss auf dem 1. eines Kalendermonats 00:00 Uhr liegen"
    ),
    code!(
        "A06",
        E_0609,
        Ablehnung,
        "Es liegt eine Änderung auf einen Zeitreihentyp vor, für welchen eine Zuordnungsermächtigung aus Sicht des LF besteht"
    ),
    code!(
        "A07",
        E_0609,
        Ablehnung,
        "Aus Sicht des LF wurde die Zuordnungsermächtigung für den an der Marktlokation genannten ZRT nicht deaktiviert"
    ),
    code!("A09", E_0609, Ablehnung, "Fristüberschreitung"),
    code!("A10", E_0609, Zustimmung, "Lieferende wird zugestimmt"),
    // Tranche / erzeugende Marktlokation branch (Prüfschritte 510–610).
    code!(
        "A21",
        E_0609,
        Ablehnung,
        "Lieferende zum Abmeldedatum wurde bereits bestätigt (Tranche)"
    ),
    code!(
        "A22",
        E_0609,
        Ablehnung,
        "Vorlauffrist wurde nicht eingehalten (Tranche)"
    ),
    code!(
        "A23",
        E_0609,
        Ablehnung,
        "Dem LF liegen Informationen vor, dass die Marktlokation bzw. Tranche nicht stillgelegt wird/wurde",
        bemerkung
    ),
    code!(
        "A24",
        E_0609,
        Ablehnung,
        "Das Lieferende muss auf dem 1. eines Kalendermonats 00:00 Uhr liegen (Tranche)"
    ),
    code!(
        "A25",
        E_0609,
        Ablehnung,
        "Es liegt eine Änderung auf einen Zeitreihentyp vor, für welchen eine Zuordnungsermächtigung aus Sicht des LF besteht (Tranche)"
    ),
    code!(
        "A26",
        E_0609,
        Ablehnung,
        "Aus Sicht des LF wurde die Zuordnungsermächtigung für den an der Tranche genannten ZRT nicht deaktiviert"
    ),
    code!("A28", E_0609, Ablehnung, "Fristüberschreitung (Tranche)"),
    code!(
        "A29",
        E_0609,
        Zustimmung,
        "Lieferende wird zugestimmt (Tranche)"
    ),
    code!("A99", E_0609, Ablehnung, "Sonstiges", bemerkung),
];

// ── E_0624 — Anfrage zur Beendigung der Zuordnung (55010 → 55011/55012) ───────

/// EBD id of the „Anfrage zur Beendigung der Zuordnung prüfen" tree.
pub const EBD_BEENDIGUNG_ZUORDNUNG: &str = "E_0624";
const E_0624: Option<&'static str> = Some(EBD_BEENDIGUNG_ZUORDNUNG);

/// `E_0624` — the LFA's answer to the NB's Abmeldeanfrage inside a Lieferbeginn.
pub const E_0624_CODES: &[AntwortCode] = &[
    code!(
        "A30",
        E_0624,
        Ablehnung,
        "Die Belieferung wurde zu dem angefragten Termin bereits beendet und eine vom NB bestätigte Abmeldung liegt vor"
    ),
    code!(
        "A31",
        E_0624,
        Zustimmung,
        "Zustimmung zum Termin der bereits versendeten, noch nicht beantworteten Abmeldung"
    ),
    code!(
        "A32",
        E_0624,
        Ablehnung,
        "Es handelt sich nicht um einen Einzug, da der Kunde aus der Anfrage identisch mit dem Kunden beim LFA ist"
    ),
    code!(
        "A33",
        E_0624,
        Ablehnung,
        "Der LFA hat die Information, dass der Kunde nicht ausgezogen ist"
    ),
    code!(
        "A34",
        E_0624,
        Zustimmung,
        "Der LFA beendet die Belieferung und teilt sein Lieferendedatum in der Antwort mit"
    ),
    code!("A35", E_0624, Ablehnung, "Es besteht eine Vertragsbindung"),
    code!(
        "A36",
        E_0624,
        Zustimmung,
        "Vertragsverhältnis wurde zum angefragten oder davor liegenden Termin beendet"
    ),
    code!(
        "A38",
        E_0624,
        Zustimmung,
        "Ersatzversorgung wurde zum angefragten Termin beendet"
    ),
    // Tranche branch (Prüfschritte 200–220).
    code!(
        "A39",
        E_0624,
        Ablehnung,
        "Es besteht eine Vertragsbindung (Tranche)"
    ),
    code!(
        "A40",
        E_0624,
        Zustimmung,
        "Vertragsverhältnis wurde zum angefragten oder davor liegenden Termin beendet (Tranche)"
    ),
    code!(
        "A41",
        E_0624,
        Ablehnung,
        "Die Belieferung wurde bereits beendet und eine vom NB bestätigte Abmeldung liegt vor (Tranche)"
    ),
    code!(
        "A42",
        E_0624,
        Zustimmung,
        "Zustimmung zum Termin der bereits versendeten Abmeldung (Tranche)"
    ),
    code!(
        "A43",
        E_0624,
        Ablehnung,
        "Fristüberschreitung — die Anfrage ging nicht bis 07:00 Uhr des nächsten Werktages nach dem ÜT der Lieferanmeldung ein"
    ),
];

// ── E_0614 — Kündigung Vertrag prüfen (55016 → 55017/55018) ───────────────────

/// EBD id of the „Kündigung Vertrag prüfen" tree the LFA runs on a `55016`.
pub const EBD_KUENDIGUNG: &str = "E_0614";
const E_0614: Option<&'static str> = Some(EBD_KUENDIGUNG);

/// `E_0614` — the LFA's answer to the LFN's Kündigung.
pub const E_0614_CODES: &[AntwortCode] = &[
    code!(
        "A01",
        E_0614,
        Ablehnung,
        "Fristüberschreitung — der Kündigungstermin liegt vor dem Nachrichteneingang"
    ),
    code!(
        "A03",
        E_0614,
        Zustimmung,
        "Vertrag wurde bereits zum angefragten Kündigungstermin gekündigt"
    ),
    code!(
        "A04",
        E_0614,
        Ablehnung,
        "Zum Kündigungstermin besteht kein Vertragsverhältnis mehr"
    ),
    code!(
        "A05",
        E_0614,
        Ablehnung,
        "Vertragsbindung bei bereits in der Zukunft beendetem Vertrag"
    ),
    code!("A06", E_0614, Ablehnung, "Vertragsbindung"),
    code!(
        "A08",
        E_0614,
        Ablehnung,
        "Die vom LFN eingereichte Vollmacht wird als nicht wirksam vom LFA betrachtet",
        bemerkung
    ),
    code!("A09", E_0614, Zustimmung, "Zustimmung"),
    // Non-verbrauchende branch (Prüfschritte 500–630).
    code!("A10", E_0614, Ablehnung, "Fristüberschreitung"),
    code!(
        "A12",
        E_0614,
        Zustimmung,
        "Vertrag wurde bereits zum angefragten Kündigungstermin gekündigt"
    ),
    code!(
        "A13",
        E_0614,
        Ablehnung,
        "Zum Kündigungstermin besteht kein Vertragsverhältnis mehr"
    ),
    code!(
        "A14",
        E_0614,
        Ablehnung,
        "Vertragsbindung bei bereits in der Zukunft beendetem Vertrag"
    ),
    code!("A15", E_0614, Ablehnung, "Vertragsbindung"),
    code!(
        "A16",
        E_0614,
        Ablehnung,
        "Die vom LFN eingereichte Vollmacht wird als nicht wirksam vom LFA betrachtet",
        bemerkung
    ),
    code!("A17", E_0614, Zustimmung, "Zustimmung"),
    code!(
        "A18",
        E_0614,
        Ablehnung,
        "Zu dem genannten Objekt liegt kein Vertrag vor"
    ),
    code!("A99", E_0614, Ablehnung, "Sonstiges", bemerkung),
];

// ── Gas ───────────────────────────────────────────────────────────────────────
//
// The Gas trees are published as plain Codelisten (`G_xxxx`) rather than as
// numbered Prüfschritte, and the MIG does not name them in DE 1131 — so their
// codes carry `ebd: None` and render as a bare `STS+E01++<code>'`.

/// `E_3001` / `G_0005` + `G_0006` — Kündigung Gasliefervertrag (44016 → 44017/44018).
pub const EBD_KUENDIGUNG_GAS: &str = "E_3001";
/// Antwortcodes of `E_3001`, taken from the Codelisten `G_0005` + `G_0006`; each carries
/// `ebd: None`, so it renders as a bare `STS+E01++<code>'`.
pub const E_3001_CODES: &[AntwortCode] = &[
    code!("E15", None, Zustimmung, "Zustimmung ohne Korrekturen"),
    code!(
        "Z01",
        None,
        Zustimmung,
        "Zustimmung mit Terminänderung — der nächstmögliche Kündigungszeitpunkt steht im DTM+471"
    ),
    code!(
        "Z44",
        None,
        Zustimmung,
        "Zustimmung mit Korrektur von nicht bilanzierungsrelevanten Daten"
    ),
    code!("E14", None, Ablehnung, "Ablehnung Sonstiges", bemerkung),
    code!("Z12", None, Ablehnung, "Ablehnung Vertragsbindung"),
    code!(
        "Z29",
        None,
        Ablehnung,
        "Ablehnung — kein Vertragsverhältnis mehr vorhanden"
    ),
    code!("Z34", None, Ablehnung, "Ablehnung — Mehrfachkündigung"),
    code!(
        "A03",
        None,
        Ablehnung,
        "Ablehnung — keine Identifizierung einer Marktlokation"
    ),
    code!(
        "A04",
        None,
        Ablehnung,
        "Ablehnung — mehrere Marktlokationen identifiziert, Kunde keiner bzw. mehreren zugeordnet"
    ),
];

/// `E_3002` / `G_0067` + `G_0068` — Abmeldung NN vom NB (44007 → 44008/44009).
pub const EBD_ABMELDUNG_GAS: &str = "E_3002";
/// Antwortcodes of `E_3002`, taken from the Codelisten `G_0067` + `G_0068`; each carries
/// `ebd: None`, so it renders as a bare `STS+E01++<code>'`.
pub const E_3002_CODES: &[AntwortCode] = &[
    code!("E15", None, Zustimmung, "Zustimmung ohne Korrekturen"),
    code!(
        "E13",
        None,
        Ablehnung,
        "Ablehnung — Bilanzierungsproblem (Bilanzkreis unbekannt oder nicht in der Zuordnungsermächtigung)"
    ),
    code!("E14", None, Ablehnung, "Ablehnung Sonstiges", bemerkung),
    code!(
        "E17",
        None,
        Ablehnung,
        "Ablehnung wegen Fristüberschreitung"
    ),
    code!(
        "Z08",
        None,
        Ablehnung,
        "Ablehnung — Transaktion schon stattgefunden"
    ),
    code!(
        "Z09",
        None,
        Ablehnung,
        "Ablehnung — Transaktionsgrund unplausibel"
    ),
    code!("Z14", None, Ablehnung, "Ablehnung — Doppelmeldung"),
];

/// `E_3020` / `G_0009` + `G_0010` — Abmeldungsanfrage des NB (44010 → 44011/44012).
pub const EBD_ABMELDUNGSANFRAGE_GAS: &str = "E_3020";
/// Antwortcodes of `E_3020`, taken from the Codelisten `G_0009` + `G_0010`; each carries
/// `ebd: None`, so it renders as a bare `STS+E01++<code>'`.
pub const E_3020_CODES: &[AntwortCode] = &[
    code!("E15", None, Zustimmung, "Zustimmung ohne Korrekturen"),
    code!(
        "Z01",
        None,
        Zustimmung,
        "Zustimmung mit Terminänderung (nur bei Transaktionsgrund E01 Ein-/Auszug)"
    ),
    code!(
        "E17",
        None,
        Ablehnung,
        "Ablehnung wegen Fristüberschreitung"
    ),
    code!(
        "Z08",
        None,
        Ablehnung,
        "Ablehnung — Transaktion schon stattgefunden"
    ),
    code!(
        "Z09",
        None,
        Ablehnung,
        "Ablehnung — Transaktionsgrund unplausibel"
    ),
    code!("Z12", None, Ablehnung, "Ablehnung Vertragsbindung"),
    code!("Z14", None, Ablehnung, "Ablehnung — Doppelmeldung"),
];

// ── E_0615 / E_3008 — Anmeldung E/G prüfen (55013 / 44013) ───────────────────

/// EBD id of „Anmeldung E/G prüfen" — the tree the Grund-/Ersatzversorger runs
/// when the NB assigns it a contractless Marktlokation (§ 36 / § 38 EnWG).
///
/// This is the LF's *Anmeldung* tree. The supplier has no other: it **sends**
/// the ordinary Anmeldung (55001) and the NB answers it (`E_0622`); the one
/// Anmeldung a supplier is asked to check is the one it is assigned.
pub const EBD_ANMELDUNG_EOG: &str = "E_0615";
const E_0615: Option<&'static str> = Some(EBD_ANMELDUNG_EOG);

/// `E_0615` — Anmeldung E/G (55013 → 55014 / 55015).
pub const E_0615_CODES: &[AntwortCode] = &[
    code!(
        "A02",
        E_0615,
        Ablehnung,
        "Keine Zuständigkeit — die Marktlokation liegt nicht im Grundversorgungsgebiet des Empfängers und es besteht keine vertragliche Vereinbarung zur Ersatzbelieferung"
    ),
    code!("A03", E_0615, Ablehnung, "Frist nicht eingehalten"),
    code!(
        "A04",
        E_0615,
        Ablehnung,
        "Doppelmeldung — der Geschäftsvorfall wurde bereits zum gleichen Zeitpunkt bestätigt"
    ),
    code!(
        "A05",
        E_0615,
        Ablehnung,
        "Kein Grund-/Ersatzversorgungsfall bzw. kein Ersatzbelieferungs- oder Übergangsversorgungsfall"
    ),
    code!("A09", E_0615, Zustimmung, "Zustimmung"),
    code!("A99", E_0615, Ablehnung, "Sonstiges", bemerkung),
];

/// `E_3008` / `G_0013` + `G_0014` — Anmeldung E/G Gas (44013 → 44014 / 44015).
pub const EBD_ANMELDUNG_EOG_GAS: &str = "E_3008";
/// EBD 4.3 ch. 13.7.1, pp. 728–730: `G_0013` and `G_0014` each carry
/// `ebd: None`, so it renders as a bare `STS+E01++<code>'`.
pub const E_3008_CODES: &[AntwortCode] = &[
    code!("E15", None, Zustimmung, "Zustimmung ohne Korrekturen"),
    code!(
        "Z43",
        None,
        Zustimmung,
        "Zustimmung mit Korrektur von bilanzierungsrelevanten Daten"
    ),
    code!(
        "Z44",
        None,
        Zustimmung,
        "Zustimmung mit Korrektur von nicht bilanzierungsrelevanten Daten"
    ),
    code!("E14", None, Ablehnung, "Ablehnung Sonstiges", bemerkung),
    code!(
        "E17",
        None,
        Ablehnung,
        "Ablehnung wegen Fristüberschreitung"
    ),
    code!(
        "Z08",
        None,
        Ablehnung,
        "Ablehnung (Transaktion schon stattgefunden)"
    ),
    code!(
        "Z09",
        None,
        Ablehnung,
        "Ablehnung (Transaktionsgrund unplausibel)"
    ),
    code!("Z14", None, Ablehnung, "Ablehnung (Doppelmeldung)"),
    code!(
        "Z30",
        None,
        Ablehnung,
        "Ablehnung (kein Grund-/Ersatzversorgungsfall)"
    ),
    code!(
        "ZI4",
        None,
        Ablehnung,
        "Energiemenge der Gas-SLP-Marktlokation über 2.250.000 kWh"
    ),
    code!("ZI6", None, Ablehnung, "Kundenwert nach TUM über 6.200 kWh"),
    code!(
        "ZI7",
        None,
        Ablehnung,
        "Energiemenge der Pauschalanlage über 200.000 kWh"
    ),
];

// ── E_3013 / E_3026 — Anfrage zur Stammdatenänderung prüfen (44139 / 44140 → 44142) ─

/// `E_3013` — „Anfrage zur Stammdatenänderung prüfen", the NB's check of a
/// Lieferant's Anfrage (EBD 4.3 Kap. 13.13.1, S. 741, „AD: Anfrage zur
/// Stammdatenänderung vom LF an NB (verantwortlich)").
pub const EBD_ANFRAGE_STAMMDATEN_LF_GAS: &str = "E_3013";
const E_3013: Option<&'static str> = Some(EBD_ANFRAGE_STAMMDATEN_LF_GAS);

/// The codes of `E_3013`'s Codeliste **`G_0031`** „Antwort auf Anfrage" — what
/// the NB's Antwort 44142 to a Lieferant carries in `SG4 STS+E01` (UTILMD AHB
/// Gas 1.2 Kap. 5.12.1: DE 1131 `G_0031` „Wenn MP-ID in SG2 NAD+MR
/// (Nachrichtenempfänger) in der Rolle LF", Bedingung `[4]`).
///
/// The tree publishes three further lists, each catalogued under its own
/// number below: `G_0034` (`ZG2`, `ZG4`) and `G_0035`/`G_0036` (`ZG2`, `ZJ5`).
/// The EBD prints no „Cluster:" beside a Codelisten table; `ZG0` opens with
/// „Ablehnung" and is one, and `ZG2` is the exit that transmits the master
/// data — „sendet der Verantwortliche … die zum Änderungsdatum gültigen
/// Stammdaten an den Anfragenden. Hierbei ist es unerheblich, ob die aus der
/// Anfrage enthaltenen Stammdaten vom Verantwortlichen übernommen wurden oder
/// nicht." (S. 742).
pub const E_3013_CODES: &[AntwortCode] = &[
    code!(
        "ZG0",
        E_3013,
        Ablehnung,
        "Ablehnung Stammdaten an der Markt- bzw. Messlokation nicht vorhanden"
    ),
    code!(
        "ZG2",
        E_3013,
        Zustimmung,
        "Gültiges Ergebnis nach der Datenprüfung"
    ),
];

/// `E_3026` — „Anfrage zur Stammdatenänderung prüfen", the NB's check of a
/// Messstellenbetreiber's Anfrage (EBD 4.3 Kap. 13.14.1, S. 745, „AD: Anfrage
/// zur Stammdatenänderung vom MSB an NB (verantwortlich)").
pub const EBD_ANFRAGE_STAMMDATEN_MSB_GAS: &str = "E_3026";
const E_3026: Option<&'static str> = Some(EBD_ANFRAGE_STAMMDATEN_MSB_GAS);

/// The codes of `E_3026`'s Codeliste **`G_0069`** „Antwort auf Anfrage" — the
/// 44142 to a Messstellenbetreiber (UTILMD AHB Gas 1.2 Kap. 5.12.1: DE 1131
/// `G_0069` „Wenn MP-ID in SG2 NAD+MR (Nachrichtenempfänger) in der Rolle
/// MSB", Bedingung `[241]`). The same two codes and wording as
/// [`E_3013_CODES`].
pub const E_3026_CODES: &[AntwortCode] = &[
    code!(
        "ZG0",
        E_3026,
        Ablehnung,
        "Ablehnung Stammdaten an der Markt- bzw. Messlokation nicht vorhanden"
    ),
    code!(
        "ZG2",
        E_3026,
        Zustimmung,
        "Gültiges Ergebnis nach der Datenprüfung"
    ),
];

// ── GeLi Gas Anfrage zur Stammdatenänderung — Antwort auf Anfrage (EBD 4.3 Kap. 13.13–13.15) ─
//
// Like the Änderung answers below, `E_3013` (Anfrage vom LF an NB) and `E_3028`
// (Anfrage vom NB an LF) publish **one Codeliste per Antwort column**, so the
// Codeliste is the identity: UTILMD AHB Gas 1.2 Kap. 5.12 names it in each
// column's `SG4 STS+E01` DE 1131. The 44142's `G_0031`/`G_0069` resolve
// through their trees (`E_3013_CODES`, `E_3026_CODES`, [`WIRE_CODELISTEN`]).
// The EBD prints no „Cluster:" beside a Codelisten table: `ZG0`, `ZJ5` and
// `ZG4` refuse the change — `ZG4` „Berechtigter hat Frist für
// bilanzierungsrelevante Stammdatenänderung nicht eingehalten …
// Verantwortlicher übermittelt die zum angefragten Datum gültigen Stammdaten"
// (S. 743) still transmits them —, and `ZG2` is the exit that transmits the
// master data.

/// `G_0034` „Antwort auf Anfrage" — the NB's Antwort **44157** to the LF's
/// bila.rel. Anfrage mit Abhängigkeiten 44156 (UTILMD AHB Gas 1.2 Kap. 5.12.2,
/// S. 163; EBD 4.3 Kap. 13.13.1.4 under `E_3013`, S. 743).
pub const CODELISTE_ANTWORT_ANFRAGE_BILA_NB_GAS: &str = "G_0034";
const G_0034: Option<&'static str> = Some(CODELISTE_ANTWORT_ANFRAGE_BILA_NB_GAS);

/// The codes of `G_0034`.
pub const G_0034_CODES: &[AntwortCode] = &[
    code!(
        "ZG2",
        G_0034,
        Zustimmung,
        "Gültiges Ergebnis nach der Datenprüfung"
    ),
    code!(
        "ZG4",
        G_0034,
        Ablehnung,
        "Frist nicht eingehalten, Übermittlung Datenstand"
    ),
];

/// `G_0035` „Antwort auf Anfrage der Marktlokationsstruktur" — the NB's
/// Antwort **44181** to the LF's 44180 (UTILMD AHB Gas 1.2 Kap. 5.12.3, S. 168;
/// EBD 4.3 Kap. 13.13.1.1, S. 742).
pub const CODELISTE_ANTWORT_ANFRAGE_MALO_STRUKTUR_GAS: &str = "G_0035";
const G_0035: Option<&'static str> = Some(CODELISTE_ANTWORT_ANFRAGE_MALO_STRUKTUR_GAS);

/// The codes of `G_0035`.
pub const G_0035_CODES: &[AntwortCode] = &[code!(
    "ZG2",
    G_0035,
    Zustimmung,
    "Gültiges Ergebnis nach der Datenprüfung"
)];

/// `G_0036` „Ablehnung der Anfrage der Marktlokationsstruktur" — the NB's
/// Ablehnung **44182** of the LF's 44180 (UTILMD AHB Gas 1.2 Kap. 5.12.3,
/// S. 168; EBD 4.3 Kap. 13.13.1.2, S. 742).
pub const CODELISTE_ABLEHNUNG_ANFRAGE_MALO_STRUKTUR_GAS: &str = "G_0036";
const G_0036: Option<&'static str> = Some(CODELISTE_ABLEHNUNG_ANFRAGE_MALO_STRUKTUR_GAS);

/// The codes of `G_0036`.
pub const G_0036_CODES: &[AntwortCode] = &[code!(
    "ZJ5",
    G_0036,
    Ablehnung,
    "Lieferrichtung steht im Widerspruch zur gemeldeten Marktlokation"
)];

/// `G_0038` „Antwort auf Anfrage" — the LF's Antwort **44151** to the NB's
/// bila.rel. Anfrage an LF 44150 (UTILMD AHB Gas 1.2 Kap. 5.12.5, S. 176; EBD
/// 4.3 Kap. 13.15.1.1 under `E_3028`, S. 748).
pub const CODELISTE_ANTWORT_ANFRAGE_BILA_LF_GAS: &str = "G_0038";
const G_0038: Option<&'static str> = Some(CODELISTE_ANTWORT_ANFRAGE_BILA_LF_GAS);

/// The codes of `G_0038`.
pub const G_0038_CODES: &[AntwortCode] = &[
    code!(
        "ZG2",
        G_0038,
        Zustimmung,
        "Gültiges Ergebnis nach der Datenprüfung"
    ),
    code!(
        "ZG4",
        G_0038,
        Ablehnung,
        "Frist nicht eingehalten, Übermittlung Datenstand"
    ),
];

/// `G_0039` „Ablehnung der Anfrage" — the LF's Ablehnung **44152** of the NB's
/// 44150 (UTILMD AHB Gas 1.2 Kap. 5.12.5, S. 176; EBD 4.3 Kap. 13.15.1.2,
/// S. 748).
pub const CODELISTE_ABLEHNUNG_ANFRAGE_BILA_LF_GAS: &str = "G_0039";
const G_0039: Option<&'static str> = Some(CODELISTE_ABLEHNUNG_ANFRAGE_BILA_LF_GAS);

/// The codes of `G_0039`.
pub const G_0039_CODES: &[AntwortCode] = &[code!(
    "ZG0",
    G_0039,
    Ablehnung,
    "Ablehnung Stammdaten an der Markt- bzw. Messlokation nicht vorhanden"
)];

/// `G_0040` „Antwort auf Anfrage" — the LF's Antwort **44138** to the NB's
/// nicht bila.rel. Anfrage an LF 44137 (UTILMD AHB Gas 1.2 Kap. 5.12.4,
/// S. 171; EBD 4.3 Kap. 13.15.1.3, S. 749).
pub const CODELISTE_ANTWORT_ANFRAGE_LF_GAS: &str = "G_0040";
const G_0040: Option<&'static str> = Some(CODELISTE_ANTWORT_ANFRAGE_LF_GAS);

/// The codes of `G_0040`.
pub const G_0040_CODES: &[AntwortCode] = &[
    code!(
        "ZG0",
        G_0040,
        Ablehnung,
        "Ablehnung Stammdaten an der Markt- bzw. Messlokation nicht vorhanden"
    ),
    code!(
        "ZG2",
        G_0040,
        Zustimmung,
        "Gültiges Ergebnis nach der Datenprüfung"
    ),
];

// ── GeLi Gas Stammdatenänderung — Antwort auf Änderung (EBD 4.3 Kap. 13.10–13.12) ─
//
// The five „Änderung prüfen" trees publish their codes through **Codelisten
// the answer PID picks, not the cluster**: `E_3010` alone publishes `G_0016`
// for the Antwort 44115, `G_0019` for the 44124 and `G_0022` for the 44176, and
// `G_0016` is shared by `E_3010` and `E_3021`. So the Codeliste is the identity
// these codes resolve against — it is what UTILMD AHB Gas 1.2 Kap. 5.10–5.11
// names in each Antwort column's `SG4 STS+E01` DE 1131, and what the wire
// carries. Each table is one Codeliste, its rows in the EBD's order.

/// `G_0016` „Antwort auf Änderung vom NB" — the Antwort **44115** of the LF or
/// MSB to a nicht bilanzierungsrelevante Änderung vom NB 44112/44113 (UTILMD
/// AHB Gas 1.2 Kap. 5.10.1; EBD 4.3 Kap. 13.10.1.1 under `E_3010` and
/// 13.10.2.1 under `E_3021`). It publishes `E15` alone.
pub const CODELISTE_ANTWORT_AENDERUNG_NB_GAS: &str = "G_0016";
const G_0016: Option<&'static str> = Some(CODELISTE_ANTWORT_AENDERUNG_NB_GAS);

/// The codes of `G_0016`.
pub const G_0016_CODES: &[AntwortCode] = &[code!(
    "E15",
    G_0016,
    Zustimmung,
    "Zustimmung ohne Korrekturen"
)];

/// `G_0019` „Antwort auf Änderung vom NB" — the Antwort **44124** of the LF to
/// a bilanzierungsrelevante Änderung vom NB 44123 (UTILMD AHB Gas 1.2 Kap.
/// 5.11.1; EBD 4.3 Kap. 13.10.1.2, S. 733–734).
pub const CODELISTE_ANTWORT_BILA_AENDERUNG_NB_GAS: &str = "G_0019";
const G_0019: Option<&'static str> = Some(CODELISTE_ANTWORT_BILA_AENDERUNG_NB_GAS);

/// The codes of `G_0019`.
pub const G_0019_CODES: &[AntwortCode] = &[
    code!("E15", G_0019, Zustimmung, "Zustimmung ohne Korrekturen"),
    code!(
        "E17",
        G_0019,
        Ablehnung,
        "Ablehnung wg. Fristüberschreitung"
    ),
    code!(
        "ZI4",
        G_0019,
        Ablehnung,
        "Ablehnung Die Energiemenge für eine Gas SLP Marktlokation wurde > 2.250.000 kWh angegeben"
    ),
    code!(
        "ZI6",
        G_0019,
        Ablehnung,
        "Ablehnung Der Kundenwert nach TUM wurde > 6.200 kWh angegeben"
    ),
    code!(
        "ZI7",
        G_0019,
        Ablehnung,
        "Ablehnung Die Energiemenge für eine Pauschalanlage wurde > 200.000 kWh angegeben"
    ),
];

/// `G_0022` „Antwort auf Änderung der Marktlokationsstruktur" — the Antwort
/// **44176** of the LF to the Änderung der Marktlokationsstruktur 44175 (UTILMD
/// AHB Gas 1.2 Kap. 5.11.2; EBD 4.3 Kap. 13.10.1.3, S. 734).
pub const CODELISTE_ANTWORT_MALO_STRUKTUR_GAS: &str = "G_0022";
const G_0022: Option<&'static str> = Some(CODELISTE_ANTWORT_MALO_STRUKTUR_GAS);

/// The codes of `G_0022`.
pub const G_0022_CODES: &[AntwortCode] = &[
    code!("E15", G_0022, Zustimmung, "Zustimmung ohne Korrekturen"),
    code!(
        "ZJ5",
        G_0022,
        Ablehnung,
        "Lieferrichtung steht im Widerspruch zur gemeldeten Marktlokation"
    ),
];

/// `G_0023` „Antwort auf Änderung vom LF" — the Antwort **44111** of the NB to
/// a nicht bilanzierungsrelevante Änderung vom LF 44109 (UTILMD AHB Gas 1.2
/// Kap. 5.11.3; EBD 4.3 Kap. 13.11.1.1, S. 736). It publishes `E15` alone.
pub const CODELISTE_ANTWORT_AENDERUNG_LF_GAS: &str = "G_0023";
const G_0023: Option<&'static str> = Some(CODELISTE_ANTWORT_AENDERUNG_LF_GAS);

/// The codes of `G_0023`.
pub const G_0023_CODES: &[AntwortCode] = &[code!(
    "E15",
    G_0023,
    Zustimmung,
    "Zustimmung ohne Korrekturen"
)];

/// `G_0025` „Antwort auf Änderung vom LF" — the Antwort **44121** of the NB to
/// a bilanzierungsrelevante Änderung vom LF 44120 (UTILMD AHB Gas 1.2 Kap.
/// 5.11.4; EBD 4.3 Kap. 13.11.1.2, S. 736–737).
pub const CODELISTE_ANTWORT_BILA_AENDERUNG_LF_GAS: &str = "G_0025";
const G_0025: Option<&'static str> = Some(CODELISTE_ANTWORT_BILA_AENDERUNG_LF_GAS);

/// The codes of `G_0025`.
pub const G_0025_CODES: &[AntwortCode] = &[
    code!("E13", G_0025, Ablehnung, "Ablehnung (Bilanzierungsproblem)"),
    code!("E15", G_0025, Zustimmung, "Zustimmung ohne Korrekturen"),
    code!(
        "E17",
        G_0025,
        Ablehnung,
        "Ablehnung wg. Fristüberschreitung"
    ),
    code!("ZE2", G_0025, Ablehnung, "Ablehnung Kapazitätsproblem"),
];

/// `G_0026` „Antwort auf Änderung vom MSB" — the NB's Antwort **44119** /
/// **44161** to the MSB's Änderung 44116 / 44159 (UTILMD AHB Gas 1.2 Kap.
/// 5.11.5 / 5.11.6, DE 1131 `G_0026` „Wenn MP-ID in SG2 NAD+MS … in der Rolle
/// NB", Bedingung `[98]`; EBD 4.3 Kap. 13.12.1.1, S. 738). `E15` alone.
pub const CODELISTE_ANTWORT_AENDERUNG_MSB_NB_GAS: &str = "G_0026";
const G_0026: Option<&'static str> = Some(CODELISTE_ANTWORT_AENDERUNG_MSB_NB_GAS);

/// The codes of `G_0026`.
pub const G_0026_CODES: &[AntwortCode] = &[code!(
    "E15",
    G_0026,
    Zustimmung,
    "Zustimmung ohne Korrekturen"
)];

/// `G_0027` „Antwort auf Änderung vom MSB" — the LF's Antwort **44119** to the
/// NB's forwarded 44117 (UTILMD AHB Gas 1.2 Kap. 5.11.5, DE 1131 `G_0027`
/// „… in der Rolle LF", Bedingung `[5]`; EBD 4.3 Kap. 13.12.2.1, S. 739).
pub const CODELISTE_ANTWORT_AENDERUNG_MSB_LF_GAS: &str = "G_0027";
const G_0027: Option<&'static str> = Some(CODELISTE_ANTWORT_AENDERUNG_MSB_LF_GAS);

/// The codes of `G_0027`.
pub const G_0027_CODES: &[AntwortCode] = &[code!(
    "E15",
    G_0027,
    Zustimmung,
    "Zustimmung ohne Korrekturen"
)];

/// `G_0030` „Antwort auf Änderung vom MSB" — the LF's Antwort **44161** to the
/// NB's forwarded 44160 (UTILMD AHB Gas 1.2 Kap. 5.11.6, Bedingung `[5]`; EBD
/// 4.3 Kap. 13.12.2.2, S. 740).
pub const CODELISTE_ANTWORT_AENDERUNG_MSB_OHNE_LF_GAS: &str = "G_0030";
const G_0030: Option<&'static str> = Some(CODELISTE_ANTWORT_AENDERUNG_MSB_OHNE_LF_GAS);

/// The codes of `G_0030`.
pub const G_0030_CODES: &[AntwortCode] = &[code!(
    "E15",
    G_0030,
    Zustimmung,
    "Zustimmung ohne Korrekturen"
)];

// ── E_0603…E_0606 — Zuordnung prüfen (55607 → 55608 / 55609) ─────────────────

/// The four „Zuordnung prüfen" trees, one per Anwendungsfall of the NB's
/// Ankündigung der LF-Zuordnung.
///
/// | EBD | Fall |
/// |---|---|
/// | `E_0603` | LF-Zuordnung bei EEG-Marktlokation (Fall 1) |
/// | `E_0604` | LF-Zuordnung bei EEG-Marktlokation mit DV-Pflicht (Fall 2) |
/// | `E_0605` | LF-Zuordnung bei KWKG-Marktlokation (Fall 3) |
/// | `E_0606` | LF-Zuordnung (Fall 4) |
///
/// All four publish the same two codes and differ only in which Anwendungsfall
/// they belong to, so one table serves them; the caller names the id the
/// inbound message carried in `SG4 STS+E01` DE 1131.
pub const EBD_ZUORDNUNG_LF: &[&str] = &[E_0603, E_0604, E_0605, E_0606];

macro_rules! zuordnung_codes {
    ($konst:ident, $ebd:ident) => {
        pub(crate) const $ebd: &str = stringify!($ebd);
        #[doc = concat!("`", stringify!($ebd), "` — Zuordnung prüfen (55607 → 55608 / 55609).")]
        pub const $konst: &[AntwortCode] = &[
            code!("A01", Some($ebd), Zustimmung, "Zustimmung"),
            code!("A99", Some($ebd), Ablehnung, "Sonstiges", bemerkung),
        ];
    };
}
zuordnung_codes!(E_0603_CODES, E_0603);
zuordnung_codes!(E_0604_CODES, E_0604);
zuordnung_codes!(E_0605_CODES, E_0605);
zuordnung_codes!(E_0606_CODES, E_0606);

// ── E_0406 — Netznutzungsrechnung prüfen (INVOIC → REMADV 33001 / 33002) ─────

/// The NB-to-LF MMM decision for electricity and gas (EBD 4.3 ch. 11.2.1, pp. 697–700).
pub const EBD_MMM_RECHNUNG: &str = "E_0801";
/// The wire codelist of E_0801 (REMADV AHB 1.0a ch. 3.1.1, SG7 AJT DE1082).
pub const MMM_RECHNUNG_CODELISTE: &str = "GS_002";

/// The NB-to-MGV aggregate Gas MMM decision (EBD 4.3 ch. 11.3.1, pp. 703–707).
pub const EBD_AGGREGATE_MMM: &str = "E_0802";

/// The MMM invoice decision for the original invoice PID (PID overview 4.0, pp. 26 and 28).
#[must_use]
pub const fn mmm_invoice_tree(pid: u32) -> Option<&'static str> {
    match pid {
        31_005 | 31_006 => Some(EBD_MMM_RECHNUNG),
        31_007 | 31_008 => Some(EBD_AGGREGATE_MMM),
        _ => None,
    }
}

const E_0801: Option<&str> = Some(EBD_MMM_RECHNUNG);
/// Individual MMM invoice refusal reasons (EBD 4.3 ch. 11.2.1.1, pp. 697–700).
pub const E_0801_CODES: &[AntwortCode] = &[
    code!("5", E_0801, Ablehnung, "Preis/Rechenregel falsch"),
    code!(
        "9",
        E_0801,
        Ablehnung,
        "Falscher Abrechnungszeitraum (innerhalb gültiger Vertragsgrenzen)"
    ),
    code!(
        "14",
        E_0801,
        Ablehnung,
        "Unbekannte Marktlokation, Messlokation"
    ),
    code!("53", E_0801, Ablehnung, "doppelte Rechnung"),
    code!(
        "Z01",
        E_0801,
        Ablehnung,
        "Abrechnungsbeginn ungleich Vertragsbeginn"
    ),
    code!(
        "Z02",
        E_0801,
        Ablehnung,
        "Abrechnungsende ungleich Vertragsende"
    ),
    code!("Z06", E_0801, Ablehnung, "Artikel nicht vereinbart"),
    code!(
        "Z07",
        E_0801,
        Ablehnung,
        "Netznutzungsmesswerte / -energiemengen fehlen"
    ),
    code!("Z08", E_0801, Ablehnung, "Rechnungsnummer bereits erhalten"),
    code!(
        "Z10",
        E_0801,
        Ablehnung,
        "Netznutzungsmesswerte / -energiemengen falsch"
    ),
    code!("Z35", E_0801, Ablehnung, "falscher Bilanzierungsbeginn"),
    code!("Z36", E_0801, Ablehnung, "falsches Netznutzungsende"),
    code!("Z37", E_0801, Ablehnung, "bilanzierte Menge fehlt"),
    code!("Z38", E_0801, Ablehnung, "bilanzierte Menge falsch"),
    code!("Z39", E_0801, Ablehnung, "Netznutzungsabrechnung fehlt"),
    code!(
        "Z40",
        E_0801,
        Ablehnung,
        "Reverse Charge Anwendung fehlt oder unzulässig"
    ),
    code!("Z41", E_0801, Ablehnung, "Allokationsliste fehlt"),
    code!("Z42", E_0801, Ablehnung, "Mehr-/Mindermenge falsch"),
    code!("Z43", E_0801, Ablehnung, "Ungültiges Rechnungsdatum"),
    code!(
        "Z44",
        E_0801,
        Ablehnung,
        "Zeitintervall der bilanzierten Menge inkonsistent"
    ),
    code!(
        "Z45",
        E_0801,
        Ablehnung,
        "Rechnungsempfänger widerspricht der steuerrechtlichen Einschätzung des Rechnungsstellers"
    ),
];

const E_0802: Option<&str> = Some(EBD_AGGREGATE_MMM);
/// Aggregate Gas MMM invoice refusal reasons (EBD 4.3 ch. 11.3.1.1, pp. 703–707).
pub const E_0802_CODES: &[AntwortCode] = &[
    code!("5", E_0802, Ablehnung, "Preis/Rechenregel falsch"),
    code!(
        "9",
        E_0802,
        Ablehnung,
        "Falscher Abrechnungszeitraum (innerhalb gültiger Vertragsgrenzen)"
    ),
    code!(
        "14",
        E_0802,
        Ablehnung,
        "Unbekannte Marktlokation, Messlokation"
    ),
    code!("28", E_0802, Ablehnung, "Sonstiges"),
    code!("53", E_0802, Ablehnung, "doppelte Rechnung"),
    code!(
        "Z01",
        E_0802,
        Ablehnung,
        "Abrechnungsbeginn ungleich Vertragsbeginn"
    ),
    code!(
        "Z02",
        E_0802,
        Ablehnung,
        "Abrechnungsende ungleich Vertragsende"
    ),
    code!("Z06", E_0802, Ablehnung, "Artikel nicht vereinbart"),
    code!(
        "Z07",
        E_0802,
        Ablehnung,
        "Netznutzungsmesswerte / -energiemengen fehlen"
    ),
    code!("Z08", E_0802, Ablehnung, "Rechnungsnummer bereits erhalten"),
    code!(
        "Z10",
        E_0802,
        Ablehnung,
        "Netznutzungsmesswerte / -energiemengen falsch"
    ),
    code!("Z35", E_0802, Ablehnung, "falscher Bilanzierungsbeginn"),
    code!("Z36", E_0802, Ablehnung, "falsches Netznutzungsende"),
    code!("Z37", E_0802, Ablehnung, "bilanzierte Menge fehlt"),
    code!("Z38", E_0802, Ablehnung, "bilanzierte Menge falsch"),
    code!("Z39", E_0802, Ablehnung, "Netznutzungsabrechnung fehlt"),
    code!(
        "Z40",
        E_0802,
        Ablehnung,
        "Reverse Charge Anwendung fehlt oder unzulässig"
    ),
    code!("Z41", E_0802, Ablehnung, "Allokationsliste fehlt"),
    code!("Z42", E_0802, Ablehnung, "Mehr-/Mindermenge falsch"),
    code!("Z43", E_0802, Ablehnung, "Ungültiges Rechnungsdatum"),
    code!(
        "Z44",
        E_0802,
        Ablehnung,
        "Zeitintervall der bilanzierten Menge inkonsistent"
    ),
    code!(
        "Z45",
        E_0802,
        Ablehnung,
        "Rechnungsempfänger widerspricht der steuerrechtlichen Einschätzung des Rechnungsstellers"
    ),
];

/// EBD id of „Netznutzungsrechnung prüfen" — the tree the invoice recipient
/// runs on an inbound Netznutzungsrechnung.
///
/// Its codes travel in REMADV `AJT` DE 4465, with this id in DE 1082 — the
/// REMADV counterpart of UTILMD's `STS+E01++<code>:<ebd>`.
pub const EBD_NETZNUTZUNGSRECHNUNG: &str = "E_0406";
const E_0406: Option<&'static str> = Some(EBD_NETZNUTZUNGSRECHNUNG);

/// Every `E_0406` code, in the document's words (EBD 4.3 Kap. 6.10.1; Hinweise
/// to the sender left out).
///
/// The tree has 211 Prüfschritte across three levels (Kopf, Position, Summe),
/// and its result is a *set* of (Positionsnummer, code) pairs. mako walks none
/// of it: an arithmetic invoice check lands on the codes `rechnung` names. The
/// list is complete so that a Netzbetreiber reads why its Rechnung was refused.
pub const E_0406_CODES: &[AntwortCode] = &[
    code!(
        "A01",
        E_0406,
        Ablehnung,
        "Der LF ist der Marktlokation nicht einen Tag des Abrechnungszeitraumes zugeordnet (Prüfschritt 1)"
    ),
    code!(
        "A02",
        E_0406,
        Ablehnung,
        "Der LF ist dem gesamten Abrechnungszeitraum nicht der Marktlokation zugeordnet (Prüfschritt 4)"
    ),
    code!(
        "A03",
        E_0406,
        Ablehnung,
        "Der Rechnungsempfänger ist nicht Zahler der Rechnung (Prüfschritt 7)"
    ),
    code!(
        "A04",
        E_0406,
        Ablehnung,
        "Der NB ist der Marktlokation nicht einen Tag des Abrechnungszeitraumes zugeordnet (Prüfschritt 10)"
    ),
    code!(
        "A05",
        E_0406,
        Ablehnung,
        "Der NB ist im gesamten Abrechnungszeitraum nicht der Marktlokation zugeordnet (Prüfschritt 13)"
    ),
    code!(
        "AF3",
        E_0406,
        Ablehnung,
        "Im Leistungszeitraum fand ein unterjähriger Netzbetreiberwechsel an der Marktlokation statt und es wurde im Segment Preise des Netzbetreibers (RFF+Z56) nicht der NBA der Marktlokation angegeben (Prüfschritt 18)"
    ),
    code!(
        "AF5",
        E_0406,
        Ablehnung,
        "Im Leistungszeitraum fand ein unterjähriger Netzbetreiberwechsel an der Marktlokation statt und mindestens ein Preis ist nicht mit dem des NBA identisch (Prüfschritt 19)"
    ),
    code!(
        "A07",
        E_0406,
        Ablehnung,
        "Rechnungsdatum liegt in der Zukunft (Prüfschritt 20)"
    ),
    code!(
        "A08",
        E_0406,
        Ablehnung,
        "Obwohl es sich um keine Abschlagsrechnung handelt, ist das Rechnungsdatum < das Ende des Abrechnungszeitraumes (Prüfschritt 23)"
    ),
    code!(
        "AC7",
        E_0406,
        Ablehnung,
        "Die Frist für die Abschlagsrechnung wurde nicht eingehalten (Prüfschritt 24)"
    ),
    code!(
        "AC8",
        E_0406,
        Ablehnung,
        "Die Vorgabe, dass die Zahlung nachschüssig zu leisten ist, wurde nicht eingehalten (Prüfschritt 25)"
    ),
    code!(
        "A09",
        E_0406,
        Ablehnung,
        "Rechnungsnummer wurde bereits verwendet (Prüfschritt 26)"
    ),
    code!(
        "A06",
        E_0406,
        Ablehnung,
        "Rechnung entspricht nicht §14 UStG (Prüfschritt 27)",
        bemerkung
    ),
    code!(
        "A10",
        E_0406,
        Ablehnung,
        "Das Zahlungsziel ist unterschritten (Prüfschritt 31)"
    ),
    code!(
        "A11",
        E_0406,
        Ablehnung,
        "Das Zahlungsziel ist überschritten (Prüfschritt 34)"
    ),
    code!(
        "A79",
        E_0406,
        Ablehnung,
        "Das Nachrichtendatum der Sonderrechnung ist ≤ 01.01.2023 00:00 Uhr (Prüfschritt 40)"
    ),
    code!(
        "A80",
        E_0406,
        Ablehnung,
        "Die Art der vorliegenden Abrechnung wurde bereits in einer vorherigen Sonderrechnung korrigiert (Prüfschritt 43)"
    ),
    code!(
        "A95",
        E_0406,
        Ablehnung,
        "Die Sonderrechnung ist aus Sicht des Rechnungsempfängers nicht in Ordnung (Prüfschritt 46)",
        bemerkung
    ),
    code!(
        "A12",
        E_0406,
        Ablehnung,
        "Abrechnungszeitraum wird doppelt abgerechnet (Prüfschritt 49)"
    ),
    code!(
        "AE1",
        E_0406,
        Ablehnung,
        "Abrechnungszeitraum wird doppelt abgerechnet (Prüfschritt 54)"
    ),
    code!(
        "A13",
        E_0406,
        Ablehnung,
        "Dem LF liegt zur Rechnung kein Lieferschein vor (Prüfschritt 55)"
    ),
    code!(
        "A14",
        E_0406,
        Ablehnung,
        "Der Lieferschein zur Rechnung wurde storniert (Prüfschritt 58)"
    ),
    code!(
        "AE0",
        E_0406,
        Ablehnung,
        "Der Netzbetreiber hat die Rechnung übermittelt, bevor die Frist für die Rückmeldung auf den Lieferschein abgelaufen ist (Prüfschritt 62)"
    ),
    code!(
        "A15",
        E_0406,
        Ablehnung,
        "Der Lieferschein zur Rechnung wurde erfolgreich abgelehnt und wurde nicht vom NB widersprochen und entkräftet (Prüfschritt 64)"
    ),
    code!(
        "A16",
        E_0406,
        Ablehnung,
        "Im referenzierten Lieferschein ist nicht der gesamte Abrechnungszeitraum der Rechnung enthalten (Prüfschritt 67)"
    ),
    code!(
        "A17",
        E_0406,
        Ablehnung,
        "Rechnungstyp passt nicht zu der vereinbarten Netznutzungsabrechnungsvariante (Prüfschritt 70)"
    ),
    code!(
        "AF4",
        E_0406,
        Ablehnung,
        "Dem LF liegt kein Preisblatt Netznutzung vor (Prüfschritt 76)"
    ),
    code!(
        "A18",
        E_0406,
        Ablehnung,
        "Dem LF liegt kein Preisblatt Netznutzung vor (Prüfschritt 77)"
    ),
    code!(
        "A19",
        E_0406,
        Ablehnung,
        "Es handelt sich um einen nicht zulässigen Rechnungstyp (Prüfschritt 80)"
    ),
    code!(
        "A90",
        E_0406,
        Ablehnung,
        "Sonstiger Fehler in den Kopfdaten (Prüfschritt 82)",
        bemerkung
    ),
    code!(
        "A20",
        E_0406,
        Ablehnung,
        "Die Aufteilung der Position in < und ≥ 01.01.2023 00:00 Uhr ist nicht erfolgt (Prüfschritt 115)"
    ),
    code!(
        "A22",
        E_0406,
        Ablehnung,
        "Für den Positionszeitraum und dem Rechnungstyp ist keine Artikelnummer erlaubt (Prüfschritt 120)"
    ),
    code!(
        "A23",
        E_0406,
        Ablehnung,
        "Ein Rechenfehler liegt vor (Prüfschritt 125)"
    ),
    code!(
        "A24",
        E_0406,
        Ablehnung,
        "Der auf der Position enthaltene Umsatzsteuersatz ist nicht korrekt (Prüfschritt 130)"
    ),
    code!(
        "A25",
        E_0406,
        Ablehnung,
        "Das Enddatum dieser Position > das Enddatum des Abrechnungszeitraums (Prüfschritt 135)"
    ),
    code!(
        "A26",
        E_0406,
        Ablehnung,
        "Die Abschlagshöhe ist nicht plausibel (Prüfschritt 200)"
    ),
    code!(
        "A81",
        E_0406,
        Ablehnung,
        "Das Beginndatum des Positionszeitraums < das Beginndatum des Abrechnungszeitraums (Prüfschritt 205)"
    ),
    code!(
        "A27",
        E_0406,
        Ablehnung,
        "Abrechnungszeitraum wird doppelt abgerechnet (Prüfschritt 210)"
    ),
    code!(
        "A82",
        E_0406,
        Ablehnung,
        "Zu große Überlappung von Abschlagszeitraum (Prüfschritt 215)"
    ),
    code!(
        "A28",
        E_0406,
        Ablehnung,
        "Die in dieser Position verwendete Artikelnummer ist nicht gültig (Prüfschritt 220)"
    ),
    code!(
        "A99",
        E_0406,
        Ablehnung,
        "Sonstiger Fehler auf Positionsebene (Prüfschritte 225, 395, 595, 795)",
        bemerkung
    ),
    code!(
        "A83",
        E_0406,
        Ablehnung,
        "Das Beginndatum des Positionszeitraums < das Beginndatum des Abrechnungszeitraums (Prüfschritt 300)"
    ),
    code!(
        "A84",
        E_0406,
        Ablehnung,
        "Die in der angegebenen Position verwendete Artikel-ID hätte nicht für den gesamten Positionszeitraum aufgeführt werden dürfen (Prüfschritt 305)"
    ),
    code!(
        "A85",
        E_0406,
        Ablehnung,
        "Das Stammdatum der Position ist aus Sicht des LF falsch (Prüfschritt 315)"
    ),
    code!(
        "A31",
        E_0406,
        Ablehnung,
        "Diese Artikel-ID ist für diesen Rechnungstyp in dem besagtem Positionszeitraum nicht zulässig (Prüfschritt 320)"
    ),
    code!(
        "A32",
        E_0406,
        Ablehnung,
        "Zu- oder Abschlag wurden nicht, wie in den Stammdaten ausgetauscht, berücksichtigt (Prüfschritt 325)"
    ),
    code!(
        "AE2",
        E_0406,
        Ablehnung,
        "Der LF lehnt die Rechnung ab, da die Summe der Mengen nicht zum Lieferschein passt (Prüfschritt 328)"
    ),
    code!(
        "A33",
        E_0406,
        Ablehnung,
        "Der LF lehnt die Rechnung mit dem Verweis auf die Position ab, welche nicht zu den Mengen auf dem übermittelten Lieferschein übereinstimmen (Prüfschritt 330)"
    ),
    code!(
        "A34",
        E_0406,
        Ablehnung,
        "Es fehlt/fehlen die Energiemenge(n) und wurde(n) bereits per ORDERS reklamiert (Prüfschritt 335)"
    ),
    code!(
        "A39",
        E_0406,
        Ablehnung,
        "Es fehlen Werte vom MSB bzw. es wurden fehlerhafte Werte vom MSB gesendet und diese wurden bereits per ORDERS reklamiert (Prüfschritt 340)"
    ),
    code!(
        "A35",
        E_0406,
        Ablehnung,
        "Der Preis für den Artikel ist falsch (Prüfschritt 350)"
    ),
    code!(
        "A36",
        E_0406,
        Ablehnung,
        "Der Preis für den Artikel ist falsch (Prüfschritt 360)"
    ),
    code!(
        "A37",
        E_0406,
        Ablehnung,
        "Der Preis wurde nicht angeben (weder im Preisblatt noch über Stammdaten) und ist auch nicht über „gesetzliche Vorgaben“ bekannt (Prüfschritt 365)"
    ),
    code!(
        "A38",
        E_0406,
        Ablehnung,
        "Der NB hat den falschen Preis für die gesetzliche festgelegte Umlage bzw. Abgabe benutzt (Prüfschritt 370)"
    ),
    code!(
        "A46",
        E_0406,
        Ablehnung,
        "Die in der angegebenen Position verwendete Artikel-ID hätte nicht für den gesamten Positionszeitraum aufgeführt werden dürfen (Prüfschritt 405)"
    ),
    code!(
        "AC9",
        E_0406,
        Ablehnung,
        "Es wird die Sondervertragskunden-Konzessionsabgabe abgerechnet, obwohl keine Abrechnung der Konzessionsabgabe über den Stammdatenaustausch vereinbart wurde (Prüfschritt 410)"
    ),
    code!(
        "A43",
        E_0406,
        Ablehnung,
        "Diese Artikel-ID ist für diesen Rechnungstyp in dem besagten Positionszeitraum nicht zulässig (Prüfschritt 415)"
    ),
    code!(
        "A42",
        E_0406,
        Ablehnung,
        "Diese Artikel-ID ist für diesen Rechnungstyp in dem besagtem Positionszeitraum nicht zulässig (Prüfschritt 420)"
    ),
    code!(
        "A44",
        E_0406,
        Ablehnung,
        "Zu- oder Abschlag wurden nicht, wie in den Stammdaten ausgetauscht, berücksichtigt (Prüfschritt 425)"
    ),
    code!(
        "A87",
        E_0406,
        Ablehnung,
        "Die Ermittlung der Resultierenden mit dieser Artikel-ID ist gescheitert (Prüfschritt 440)"
    ),
    code!(
        "A88",
        E_0406,
        Ablehnung,
        "Die Resultierende ist < 01.01.2023 00:00 Uhr (Prüfschritt 445)"
    ),
    code!(
        "A89",
        E_0406,
        Ablehnung,
        "Die Resultierende passt nicht zur korrespondierenden Resultierenden (Prüfschritt 460)"
    ),
    code!(
        "AA1",
        E_0406,
        Ablehnung,
        "Es wurden nicht alle Positionen vorangegangener MVR Rechnungen zurückgenommen (Prüfschritt 465)"
    ),
    code!(
        "AE3",
        E_0406,
        Ablehnung,
        "Der LF lehnt die Rechnung ab, da die Summe der Mengen nicht zum Lieferschein passt (Prüfschritt 473)"
    ),
    code!(
        "A45",
        E_0406,
        Ablehnung,
        "Der LF lehnt die Rechnung mit dem Verweis auf die Position ab, welche nicht zu den Mengen auf dem übermittelten Lieferschein übereinstimmen (Prüfschritt 475)"
    ),
    code!(
        "AA2",
        E_0406,
        Ablehnung,
        "Es fehlen Werte vom MSB bzw. es wurden fehlerhafte Werte vom MSB gesendet und diese wurden bereits per ORDERS reklamiert (Prüfschritt 485)"
    ),
    code!(
        "AA3",
        E_0406,
        Ablehnung,
        "Aufgrund des unterjährigen Lieferantenwechsels fehlt das Leistungsmaximum und die Energiemenge für den Zeitraum des Jahres vor dem Lieferantenwechsel, die der NB hätte senden müssen (Prüfschritt 490)"
    ),
    code!(
        "AA8",
        E_0406,
        Ablehnung,
        "Der LF lehnt die Rechnung mit dem Verweis auf die Position ab, welche nicht mit dem Leistungsmaximum des Lieferscheins übereinstimmt (Prüfschritt 494)"
    ),
    code!(
        "A47",
        E_0406,
        Ablehnung,
        "Der Preis für den Artikel ist falsch (Prüfschritt 500)"
    ),
    code!(
        "A48",
        E_0406,
        Ablehnung,
        "Der Preis für den Artikel ist falsch (Prüfschritt 510)"
    ),
    code!(
        "A60",
        E_0406,
        Ablehnung,
        "Der Preis wurde nicht angeben (weder im Preisblatt noch über Stammdaten) und ist auch nicht über „gesetzliche Vorgaben“ bekannt (Prüfschritt 515)"
    ),
    code!(
        "A50",
        E_0406,
        Ablehnung,
        "Der NB hat den falschen Preis für die gesetzliche festgelegte Umlage bzw. Abgabe benutzt (Prüfschritt 525)"
    ),
    code!(
        "A51",
        E_0406,
        Ablehnung,
        "Abrechnungszeitraum der Resultierenden wird doppelt abgerechnet (Prüfschritt 530)"
    ),
    code!(
        "AA4",
        E_0406,
        Ablehnung,
        "Es fand im Zeitraum der Resultierenden ein Anschlussnutzerwechsel statt (Prüfschritt 535)"
    ),
    code!(
        "AA6",
        E_0406,
        Ablehnung,
        "Die abzurechnende Leistung wurde bereits in einer vorangegangenen MVR abgerechnet (Prüfschritt 555)"
    ),
    code!(
        "AD0",
        E_0406,
        Ablehnung,
        "In derselben Rechnung wird die Konzessionsabgabe einmal für Tarifkunden und für Sondervertragskunden berechnet (Prüfschritt 561)"
    ),
    code!(
        "AA7",
        E_0406,
        Ablehnung,
        "Die Konzessionsabgabe für Tarifkunden wurde bereits in einer vorangegangenen MVR abgerechnet und wurde nicht zurückgenommen (Prüfschritt 565)"
    ),
    code!(
        "A77",
        E_0406,
        Ablehnung,
        "Die in der angegebenen Position verwendete Artikel-ID hätte nicht für den gesamten Positionszeitraum aufgeführt werden dürfen (Prüfschritt 607)"
    ),
    code!(
        "AD1",
        E_0406,
        Ablehnung,
        "Es wird die Sondervertragskunden-Konzessionsabgabe abgerechnet, obwohl keine Abrechnung der Konzessionsabgabe über den Stammdatenaustausch vereinbart wurde (Prüfschritt 610)"
    ),
    code!(
        "A53",
        E_0406,
        Ablehnung,
        "Diese Artikel-ID ist für diesen Rechnungstyp nicht zulässig (Prüfschritt 615)"
    ),
    code!(
        "A54",
        E_0406,
        Ablehnung,
        "Diese Artikel-ID ist für diesen Rechnungstyp in dem besagtem Positionszeitraum nicht zulässig (Prüfschritt 620)"
    ),
    code!(
        "A55",
        E_0406,
        Ablehnung,
        "Zu- oder Abschlag wurden nicht, wie in den Stammdaten ausgetauscht, berücksichtigt (Prüfschritt 625)"
    ),
    code!(
        "AA9",
        E_0406,
        Ablehnung,
        "Die Ermittlung der Resultierenden mit dieser Artikel-ID ist gescheitert (Prüfschritt 640)"
    ),
    code!(
        "AB1",
        E_0406,
        Ablehnung,
        "Die Resultierende < 01.01.2023 00:00 Uhr (Prüfschritt 645)"
    ),
    code!(
        "AE4",
        E_0406,
        Ablehnung,
        "Der LF lehnt die Rechnung ab, da die Summe der Mengen nicht zum Lieferschein passt (Prüfschritt 653)"
    ),
    code!(
        "A56",
        E_0406,
        Ablehnung,
        "Der LF lehnt die Rechnung mit dem Verweis auf die Position ab, welche nicht zu den Mengen auf dem übermittelten Lieferschein übereinstimmen (Prüfschritt 660)"
    ),
    code!(
        "AB2",
        E_0406,
        Ablehnung,
        "Es fehlen Werte vom MSB bzw. es wurden fehlerhafte Werte vom MSB gesendet und diese wurden bereits per ORDERS reklamiert (Prüfschritt 670)"
    ),
    code!(
        "AB3",
        E_0406,
        Ablehnung,
        "Aufgrund des unterjährigen Lieferantenwechsels fehlt das Leistungsmaximum und die Energiemenge für den Zeitraum des Jahres vor dem Lieferantenwechsel, die der NB hätte senden müssen (Prüfschritt 675)"
    ),
    code!(
        "AC6",
        E_0406,
        Ablehnung,
        "Der LF lehnt die Rechnung mit dem Verweis auf die Position ab, welche nicht mit dem Leistungsmaximum des Lieferscheins übereinstimmt (Prüfschritt 677)"
    ),
    code!(
        "A58",
        E_0406,
        Ablehnung,
        "Der Preis für den Artikel ist falsch (Prüfschritt 685)"
    ),
    code!(
        "A59",
        E_0406,
        Ablehnung,
        "Der Preis für den Artikel ist falsch (Prüfschritt 695)"
    ),
    code!(
        "AC2",
        E_0406,
        Ablehnung,
        "Der Preis wurde nicht angeben (weder im Preisblatt noch über Stammdaten) und ist auch nicht über „gesetzliche Vorgaben“ bekannt (Prüfschritt 700)"
    ),
    code!(
        "A61",
        E_0406,
        Ablehnung,
        "Der NB hat den falschen Preis für die gesetzliche festgelegte Umlage bzw. Abgabe benutzt (Prüfschritt 710)"
    ),
    code!(
        "A62",
        E_0406,
        Ablehnung,
        "Abrechnungszeitraum der Resultierenden wird doppelt abgerechnet (Prüfschritt 715)"
    ),
    code!(
        "AB4",
        E_0406,
        Ablehnung,
        "Es fand im Zeitraum der Resultierenden ein Anschlussnutzerwechsel statt (Prüfschritt 720)"
    ),
    code!(
        "AB5",
        E_0406,
        Ablehnung,
        "Falsche Artikel-ID verwendet (Prüfschritt 740)"
    ),
    code!(
        "AB7",
        E_0406,
        Ablehnung,
        "Falsche Artikel-ID verwendet (Prüfschritt 760)"
    ),
    code!(
        "A63",
        E_0406,
        Ablehnung,
        "Es liegt eine der beiden Fehlersituationen vor: 1) Es werden zu wenige bzw. zu viele Positionen aus den vorangegangenen MVR zurückgenommen. 2) Es wurde die Artikel-ID für die falschen Benutzungsstunden abgerechnet (Prüfschritt 765)"
    ),
    code!(
        "AB8",
        E_0406,
        Ablehnung,
        "Die abzurechnende Leistung wurde bereits in einer vorangegangenen MVR abgerechnet (Prüfschritt 772)"
    ),
    code!(
        "AD6",
        E_0406,
        Ablehnung,
        "Die Konzessionsabgabe wurde bereits in einer vorangegangenen MVR abgerechnet (Prüfschritt 780)"
    ),
    code!(
        "AD5",
        E_0406,
        Ablehnung,
        "Mit den Rücknahmepositionen werden nicht alle bereits bezahlten Konzessionsbeträge vollständig zurückgenommen (Prüfschritt 783)"
    ),
    code!(
        "AD3",
        E_0406,
        Ablehnung,
        "Es wird die falsche Konzessionsabgabe für das Kalenderjahr abgerechnet (Prüfschritt 785)"
    ),
    code!(
        "AD7",
        E_0406,
        Ablehnung,
        "Die Konzessionsabgabe wird falsch abgerechnet (Prüfschritt 786)"
    ),
    code!(
        "AD8",
        E_0406,
        Ablehnung,
        "Konzessionsabgabe wird doppelt abgerechnet (Prüfschritt 787)"
    ),
    code!(
        "AE5",
        E_0406,
        Ablehnung,
        "Der LF lehnt die Rechnung ab, da die Summe der Mengen nicht zum Lieferschein passt (Prüfschritt 790)"
    ),
    code!(
        "AD4",
        E_0406,
        Ablehnung,
        "Die Energiemenge der Resultierenden passt nicht zum Lieferschein (Prüfschritt 793)"
    ),
    code!(
        "AD9",
        E_0406,
        Ablehnung,
        "Die saldierte Energiemenge der Resultierenden passen nicht zum Lieferschein (Prüfschritt 794)"
    ),
    code!(
        "A78",
        E_0406,
        Ablehnung,
        "Erwartete Artikel-ID in der Rechnung nicht vorhanden (Prüfschritt 805)"
    ),
    code!(
        "AD2",
        E_0406,
        Ablehnung,
        "Die Netzentgelte unter Berücksichtigung der pauschalen Netzentgeltreduzierung nach §14a EnWG sind nicht richtig berechnet (Prüfschritt 810)"
    ),
    code!(
        "A66",
        E_0406,
        Ablehnung,
        "Genannte Besteuerungsgrundlage passt nicht zu der Summe der Einzelpositionen des Steuersatzes (Prüfschritt 815)"
    ),
    code!(
        "AC3",
        E_0406,
        Ablehnung,
        "Die Summe der vorausbezahlten Beträge mit diesem Steuersatz entspricht nicht dem in dieser Rechnung angegebenen vorausbezahlten Betrag mit diesem Steuersatz (Prüfschritt 817)"
    ),
    code!(
        "AC4",
        E_0406,
        Ablehnung,
        "Summe der Steuern der Rechnung entspricht nicht der Summe der Steuern der vorausbezahlten Rechnungen (Prüfschritt 818)"
    ),
    code!(
        "A67",
        E_0406,
        Ablehnung,
        "Die Summe der vorausbezahlten Beträge mit diesem Steuersatz entspricht nicht dem in dieser Rechnung angegebenen vorausbezahlten Betrag mit diesem Steuersatz (Prüfschritt 820)"
    ),
    code!(
        "A68",
        E_0406,
        Ablehnung,
        "Summe der Steuern entspricht nicht der Summe der vorausbezahlten Steuern aus den referenzierten Rechnungen (Prüfschritt 825)"
    ),
    code!(
        "A69",
        E_0406,
        Ablehnung,
        "Summe aller Rechnungspositionen (Netto) dieser Rechnung, denen dieser Steuersatz zugeordnet ist, multipliziert mit diesem Steuersatz entspricht nicht der Angabe des Steuerbetrages für diesen Steuersatz (Prüfschritt 830)"
    ),
    code!(
        "A70",
        E_0406,
        Ablehnung,
        "Rechnungsbetrag (Besteuerungsgrundlage inklusive Steuerbetrag) der Summe ist nicht korrekt (Prüfschritt 900)"
    ),
    code!(
        "A71",
        E_0406,
        Ablehnung,
        "Fälliger Betrag ist nicht korrekt (Prüfschritt 905)"
    ),
    code!(
        "A72",
        E_0406,
        Ablehnung,
        "Summe des Gemeinderabatts ist nicht korrekt (Prüfschritt 910)"
    ),
    code!(
        "AC5",
        E_0406,
        Ablehnung,
        "Für den Abrechnungszeitraum der Rechnung (JVR, ZVR, ABR) sind nicht alle zuvor bezahlten Abschlagsrechnungen enthalten (Prüfschritt 922)"
    ),
    code!(
        "A74",
        E_0406,
        Ablehnung,
        "Referenzen auf zuvor bezahlte Abschlagsrechnungen fehlen (Prüfschritt 925)"
    ),
    code!(
        "A73",
        E_0406,
        Ablehnung,
        "Ausgewiesener vorausgezahlter Betrag ist nicht korrekt (Prüfschritt 927)"
    ),
    code!(
        "A76",
        E_0406,
        Ablehnung,
        "Mindestens eine Abschlagsrechnung, die in dieser Rechnung berücksichtig wurde, wurde vom LF abgelehnt oder nicht beantwortet. Angeforderte, aber nicht beglichene Abschlagsrechnungen sind vom NB zu stornieren (Prüfschritt 930)"
    ),
    code!(
        "A75",
        E_0406,
        Ablehnung,
        "Mindestens eine referenzierte Abschlagsrechnung ist bereits verrechnet worden (Prüfschritt 935)"
    ),
    code!(
        "A96",
        E_0406,
        Ablehnung,
        "Sonstiger Fehler in den Summenteil (Prüfschritt 940)",
        bemerkung
    ),
];

// ── E_0622 — Prüfen, ob Anmeldung direkt ablehnbar (55001/55077 → 55003/55080) ─

/// EBD id of „Prüfen, ob Anmeldung direkt ablehnbar" — the Netzbetreiber's
/// first tree on an inbound Strom Anmeldung.
///
/// Every code it publishes is an **Ablehnung**: the tree has no Zustimmung of
/// its own. A message that survives it continues into `E_0621` and then
/// [`EBD_LIEFERBEGINN`] (`E_0623`), which is where the Bestätigungscode comes
/// from. That asymmetry is why `CODELISTEN`'s both-clusters invariant exempts
/// this tree by name.
pub const EBD_ANMELDUNG_DIREKT_ABLEHNBAR: &str = "E_0622";
const E_0622: Option<&'static str> = Some(EBD_ANMELDUNG_DIREKT_ABLEHNBAR);

/// `E_0622` — the codes of the **verbrauchende / ruhende** Marktlokation branch
/// (Prüfschritte 15–70) and of the **erzeugende** branch (220–830).
///
/// The two branches are disjoint and reached by Prüfschritt 10; they share no
/// code. `A06` „Andere Anmeldung in Bearbeitung" is the verbrauchende answer
/// and `A45` the erzeugende one for the *same* condition — sending `A06` on an
/// Anmeldung erzeugender Marktlokation is an undefined code, not a wrong reason.
pub const E_0622_CODES: &[AntwortCode] = &[
    // ── verbrauchende / ruhende Marktlokation (Prüfschritte 15–70) ──
    code!(
        "A07",
        E_0622,
        Ablehnung,
        "Vorlauffrist wurde nicht eingehalten (Prüfschritt 15)"
    ),
    code!(
        "A09",
        E_0622,
        Ablehnung,
        "Bei der angemeldeten „ruhenden Marktlokation\" handelt es sich nicht um eine verbrauchende Marktlokation (Prüfschritt 18)"
    ),
    code!(
        "A47",
        E_0622,
        Ablehnung,
        "Die genannte Marktlokation entspricht nicht den Anforderungen, da die messtechnische Einordnung nicht iMS ist (Prüfschritt 22)"
    ),
    code!(
        "A08",
        E_0622,
        Ablehnung,
        "Bei der in der Anmeldung genannten Marktlokation (SG5 LOC+Z16) handelt es sich nicht um eine „Kundenanlage\" (Prüfschritt 25)"
    ),
    code!(
        "A37",
        E_0622,
        Ablehnung,
        "Die zu integrierende Marktlokation befindet sich nicht hinter der/den gleichen Netzlokation(en) wie die Marktlokation der Kundenanlage (Prüfschritt 26)"
    ),
    code!(
        "A46",
        E_0622,
        Ablehnung,
        "Die zu integrierende Marktlokation entspricht nicht den Anforderungen, da die messtechnische Einordnung nicht iMS ist (Prüfschritt 28)"
    ),
    code!(
        "A02",
        E_0622,
        Ablehnung,
        "Marktlokation, die über die Marktlokations-ID identifiziert wurde, nimmt nicht an der Marktkommunikation teil (Prüfschritt 30)"
    ),
    code!(
        "A04",
        E_0622,
        Ablehnung,
        "Falscher Prozess — es handelt sich um eine Anmeldung für eine Neuanlage (Prüfschritt 50)"
    ),
    code!(
        "A05",
        E_0622,
        Ablehnung,
        "Anforderungen können nicht erfüllt werden — die Abweichungen sind zu benennen (Prüfschritt 60)",
        bemerkung
    ),
    code!(
        "A06",
        E_0622,
        Ablehnung,
        "Andere Anmeldung in Bearbeitung (Prüfschritt 70)"
    ),
    // ── erzeugende Marktlokation / Tranche (Prüfschritte 220–830) ──
    code!(
        "A21",
        E_0622,
        Ablehnung,
        "Falscher Prozess — es handelt sich um einen „Einzug in Neuanlage\" (Prüfschritt 220)"
    ),
    code!(
        "A24",
        E_0622,
        Ablehnung,
        "Es liegt nicht an allen Messeinrichtungen, die für die Energiemengenermittlung der Marktlokation notwendig sind, die Messtechnik für eine viertelstündliche Messung vor (Prüfschritt 250)"
    ),
    code!(
        "A25",
        E_0622,
        Ablehnung,
        "Anforderungen können nicht erfüllt werden — die Abweichungen sind zu benennen (Prüfschritt 260)",
        bemerkung
    ),
    code!(
        "A45",
        E_0622,
        Ablehnung,
        "Andere Anmeldung in Bearbeitung (Prüfschritt 270)"
    ),
    code!(
        "A34",
        E_0622,
        Ablehnung,
        "Die Vorlauffrist für eine „Nicht-EEG-/-KWKG\"-Marktlokation wurde nicht eingehalten (Geschäftsvorfall 1, Prüfschritt 406)"
    ),
    code!(
        "A27",
        E_0622,
        Ablehnung,
        "Vorgaben EEG nicht eingehalten — der Lieferbeginn ist nicht der 1. eines Kalendermonats, 00:00 Uhr (Geschäftsvorfall 1, Prüfschritt 410)"
    ),
    code!(
        "A28",
        E_0622,
        Ablehnung,
        "Die Vorlauffrist für EEG-/KWKG-Marktlokationen im Geschäftsvorfall 1 wurde nicht eingehalten (Prüfschritt 430)"
    ),
    code!(
        "A29",
        E_0622,
        Ablehnung,
        "Die verkürzte Vorlauffrist für EEG-/KWKG-Marktlokationen im Geschäftsvorfall 1 wurde nicht eingehalten (Prüfschritt 440)"
    ),
    code!(
        "A30",
        E_0622,
        Ablehnung,
        "Die Vorlauffrist für eine „Nicht-EEG-/-KWKG\"-Marktlokation im Geschäftsvorfall 2 wurde nicht eingehalten (Prüfschritt 610)"
    ),
    code!(
        "A31",
        E_0622,
        Ablehnung,
        "Der Lieferbeginn darf nur der 1. eines Kalendermonats, 00:00 Uhr sein (Geschäftsvorfall 2, Prüfschritt 620)"
    ),
    code!(
        "A32",
        E_0622,
        Ablehnung,
        "Die Vorlauffrist für EEG-/KWKG-Marktlokationen im Geschäftsvorfall 2 wurde nicht eingehalten (Prüfschritt 630)"
    ),
    code!(
        "A35",
        E_0622,
        Ablehnung,
        "Die Vorlauffrist für eine „Nicht-EEG-/-KWKG\"-Marktlokation wurde nicht eingehalten (Geschäftsvorfall 3, Prüfschritt 806)"
    ),
    code!(
        "A44",
        E_0622,
        Ablehnung,
        "Fristüberschreitung — die Vorlauffrist von einem Monat wurde nicht eingehalten (Geschäftsvorfall 3, Prüfschritt 810)"
    ),
];

// ── E_0623 — Lieferbeginn prüfen (55001/55077 → 55002/55078 · 55003/55080) ────

/// EBD id of „Lieferbeginn prüfen" — the tree that produces the **Bestätigung**
/// of an Anmeldung, once `E_0622` has not refused it and the `E_0621` Anfrage
/// zur Beendigung der Zuordnung (where one was needed) has been answered.
///
/// A Bestätigung is `A51` (verbrauchende / ruhende Marktlokation), `A58`
/// (erzeugende Marktlokation, Geschäftsvorfall 1 / 2) or `A55` / `A56`
/// (Geschäftsvorfall 3, with or without a direktvermarktungspflichtiger
/// Restanteil). „Kein Code" is not one of the options: the AHB marks
/// `SG4 STS+E01` Muss on every Antwortnachricht.
pub const EBD_LIEFERBEGINN: &str = "E_0623";
const E_0623: Option<&'static str> = Some(EBD_LIEFERBEGINN);

/// `E_0623` — Lieferbeginn prüfen.
pub const E_0623_CODES: &[AntwortCode] = &[
    code!(
        "A50",
        E_0623,
        Ablehnung,
        "Der LFA hat der Anfrage zur Beendigung der Zuordnung widersprochen (Prüfschritt 50)"
    ),
    code!("A51", E_0623, Zustimmung, "Zustimmung (Prüfschritt 60)"),
    code!(
        "A53",
        E_0623,
        Ablehnung,
        "Der gewünschte Prozentsatz an der Marktlokation ist nicht frei — keiner Anfrage zur Beendigung der Zuordnung wurde zugestimmt (Prüfschritt 510)"
    ),
    code!(
        "A54",
        E_0623,
        Ablehnung,
        "Der gewünschte Prozentsatz an der Marktlokation ist nicht frei (Prüfschritt 520)"
    ),
    code!(
        "A55",
        E_0623,
        Zustimmung,
        "Zustimmung unter Bildung einer neuen Tranche, mit Information über fehlende Anteile an der Marktlokation in der Bilanzierung (Prüfschritt 540)"
    ),
    code!(
        "A56",
        E_0623,
        Zustimmung,
        "Zustimmung unter Bildung einer neuen Tranche (Prüfschritt 600)"
    ),
    code!(
        "A57",
        E_0623,
        Ablehnung,
        "Der LFA hat der Anfrage zur Beendigung der Zuordnung widersprochen (Prüfschritt 440)"
    ),
    code!(
        "A58",
        E_0623,
        Zustimmung,
        "Zustimmung (erzeugende Marktlokation, Prüfschritt 450)"
    ),
    code!("A99", E_0623, Ablehnung, "Sonstiges", bemerkung),
];

// ── E_0607 — Abmeldung prüfen (55004 → 55005 / 55006) ────────────────────────

/// EBD id of „Abmeldung prüfen" — the NB's tree on an inbound Strom Abmeldung.
///
/// `A02` here is „Vorlauffrist nicht eingehalten"; in
/// [`EBD_ANMELDUNG_DIREKT_ABLEHNBAR`] the same
/// string means „nimmt nicht an der Marktkommunikation teil". The lookup is
/// per tree for exactly this reason.
pub const EBD_ABMELDUNG_NB: &str = "E_0607";
const E_0607: Option<&'static str> = Some(EBD_ABMELDUNG_NB);

/// `E_0607` — Abmeldung prüfen.
pub const E_0607_CODES: &[AntwortCode] = &[
    code!(
        "A01",
        E_0607,
        Ablehnung,
        "Bei der in der Abmeldung genannten Marktlokation handelt es sich nicht um eine Kundenanlage (Prüfschritt 30)"
    ),
    code!(
        "A02",
        E_0607,
        Ablehnung,
        "Vorlauffrist nicht eingehalten (Prüfschritt 50)"
    ),
    code!(
        "A05",
        E_0607,
        Ablehnung,
        "Die Marktlokation wurde nicht innerhalb der letzten 3 Monate zur Ersatz-/Grundversorgung angemeldet — es kann sich nicht um eine Beendigung einer ESV handeln (Prüfschritt 80)"
    ),
    code!(
        "A06",
        E_0607,
        Ablehnung,
        "Die Aufhebung einer zukünftigen Zuordnung muss zu demselben Zeitpunkt angegeben werden, der im Lieferbeginn bestätigt wurde (Prüfschritt 90)"
    ),
    code!(
        "A09",
        E_0607,
        Ablehnung,
        "Lieferende zum Abmeldedatum wurde bereits bestätigt (Prüfschritt 120)"
    ),
    code!(
        "A10",
        E_0607,
        Ablehnung,
        "Lieferende zum Abmeldedatum wurde aus gleichem Grund bereits bestätigt (Prüfschritt 130)"
    ),
    code!("A11", E_0607, Zustimmung, "Zustimmung (Prüfschritt 140)"),
    // ── Erzeugende Marktlokation (Prüfschritte 500–620) ─────────────────────
    //
    // Prüfschritt 10 „nein" leaves the verbrauchend/ruhend branch above for a
    // second one that shares **no** Antwortcode with it. Every question is
    // asked twice in this tree, once per branch, and each has its own code —
    // including the Zustimmung, which is `A27` here and `A11` there. Answering
    // an erzeugende Abmeldung out of the codes above states a code that is
    // valid for the tree and wrong for the Anwendungsfall.
    code!(
        "A21",
        E_0607,
        Ablehnung,
        "Das Lieferende muss auf dem 1. eines Kalendermonats 00:00 Uhr liegen (Prüfschritt 500)"
    ),
    code!(
        "A22",
        E_0607,
        Ablehnung,
        "Vorlauffrist nicht eingehalten (Prüfschritt 520)"
    ),
    code!(
        "A23",
        E_0607,
        Ablehnung,
        "Die Aufhebung einer zukünftigen Zuordnung muss zu demselben Zeitpunkt angegeben werden, der im Lieferbeginn bestätigt wurde (Prüfschritt 570)"
    ),
    code!(
        "A25",
        E_0607,
        Ablehnung,
        "Lieferende zum Abmeldedatum wurde aus gleichem Grund bereits bestätigt (Prüfschritt 600)"
    ),
    code!(
        "A26",
        E_0607,
        Ablehnung,
        "Lieferende zum Abmeldedatum wurde aus gleichem Grund bereits bestätigt (Prüfschritt 610)"
    ),
    code!("A27", E_0607, Zustimmung, "Zustimmung (Prüfschritt 620)"),
    code!("A99", E_0607, Ablehnung, "Sonstiges", bemerkung),
];

// ── E_0608 — Anmeldung einer Zuordnung / Neuanlage (55600/55601 → 55602–55605) ─

/// EBD id of „Anmeldung einer Zuordnung" — the NB's tree on a **Neuanlage**
/// (GPKE Teil 2 Kap. 2.2), where the Lieferant registers a Marktlokation that is
/// being commissioned for the first time.
///
/// Prüfschritte 110 and 590 are the tree's own loop: an Anmeldung whose
/// Marktlokation cannot yet be identified is **not refused** — the NB re-checks
/// it daily and only answers `A07` / `A16` once it has been open for more than
/// **60 Werktage**. That is why the answer Frist is 00:00 Uhr des 61. WT and
/// not a day.
pub const EBD_NEUANLAGE: &str = "E_0608";
const E_0608: Option<&'static str> = Some(EBD_NEUANLAGE);

/// `E_0608` — Anmeldung einer Zuordnung (Neuanlage).
///
/// Prüfschritte 10–130 are the verbrauchende branch (`A01`–`A09`), 500–610 the
/// erzeugende one (`A10`–`A19`). `A09` and `A18` are the two Zustimmungen.
pub const E_0608_CODES: &[AntwortCode] = &[
    // verbrauchende Marktlokation (Prüfschritte 20–130)
    code!(
        "A01",
        E_0608,
        Ablehnung,
        "Vorlauffrist wurde nicht eingehalten (Prüfschritt 20)"
    ),
    code!(
        "A02",
        E_0608,
        Ablehnung,
        "Identifizierte Marktlokation nimmt nicht an der Marktkommunikation teil; weiterhin handelt es sich nicht um eine Neuanlage (Prüfschritt 40)"
    ),
    code!(
        "A03",
        E_0608,
        Ablehnung,
        "Keine Neuanlage, falscher Anwendungsfall (Prüfschritt 60)"
    ),
    code!(
        "A04",
        E_0608,
        Ablehnung,
        "Falscher Anwendungsfall — es ist bereits ein LF zugeordnet (Prüfschritt 70)"
    ),
    code!(
        "A05",
        E_0608,
        Ablehnung,
        "Marktlokation befindet sich zum Eingangsdatum der Meldung nicht mehr im Netzgebiet des NB (Prüfschritt 80)"
    ),
    code!(
        "A06",
        E_0608,
        Ablehnung,
        "Anforderungen können nicht erfüllt werden — die Abweichungen sind zu benennen (Prüfschritt 90)",
        bemerkung
    ),
    code!(
        "A07",
        E_0608,
        Ablehnung,
        "Neu angelegte Marktlokation konnte nicht identifiziert werden (Prüfschritt 110 — mehr als 60 WT offen)"
    ),
    code!(
        "A08",
        E_0608,
        Ablehnung,
        "Keine- oder Mehrfachidentifizierung (Prüfschritt 55)"
    ),
    code!("A09", E_0608, Zustimmung, "Zustimmung (Prüfschritt 130)"),
    // erzeugende Marktlokation / Tranche (Prüfschritte 500–610)
    code!(
        "A10",
        E_0608,
        Ablehnung,
        "Vorlauffrist wurde nicht eingehalten (Prüfschritt 500)"
    ),
    code!(
        "A11",
        E_0608,
        Ablehnung,
        "Identifizierte Marktlokation nimmt nicht an der Marktkommunikation teil; weiterhin handelt es sich nicht um eine Neuanlage (Prüfschritt 520)"
    ),
    code!(
        "A12",
        E_0608,
        Ablehnung,
        "Keine Neuanlage, falscher Anwendungsfall (Prüfschritt 540)"
    ),
    code!(
        "A13",
        E_0608,
        Ablehnung,
        "Falscher Anwendungsfall — es ist bereits ein LF zugeordnet (Prüfschritt 550)"
    ),
    code!(
        "A14",
        E_0608,
        Ablehnung,
        "Marktlokation befindet sich zum Eingangsdatum der Meldung nicht mehr im Netzgebiet des NB (Prüfschritt 560)"
    ),
    code!(
        "A15",
        E_0608,
        Ablehnung,
        "Anforderungen können nicht erfüllt werden — die Abweichungen sind zu benennen (Prüfschritt 570)",
        bemerkung
    ),
    code!(
        "A16",
        E_0608,
        Ablehnung,
        "Neu angelegte Marktlokation konnte nicht identifiziert werden (Prüfschritt 590 — mehr als 60 WT offen)"
    ),
    code!(
        "A17",
        E_0608,
        Ablehnung,
        "Keine- oder Mehrfachidentifizierung (Prüfschritt 535)"
    ),
    code!("A18", E_0608, Zustimmung, "Zustimmung (Prüfschritt 610)"),
    code!(
        "A19",
        E_0608,
        Ablehnung,
        "Es liegt nicht an allen Messeinrichtungen, die für die Energiemengenermittlung der Marktlokation notwendig sind, die Messtechnik für eine viertelstündliche Messung vor (Prüfschritt 545)"
    ),
    code!("A99", E_0608, Ablehnung, "Sonstiges", bemerkung),
];

// ── E_3005 / E_3007 — Anmeldung Gas (44001 → 44002 / 44003) ──────────────────

/// EBD id of the Gas „Prüfen, ob Anmeldung direkt ablehnbar" (Codeliste
/// `G_0011`).
///
/// The Gas Ablehnungscodes are a **different alphabet** from Strom's: the
/// „nimmt nicht an der Marktkommunikation teil" refusal is `A16`, not `A02`;
/// „andere Anmeldung in Bearbeitung" is `ZC5`, not `A06`; a Fristüberschreitung
/// is `E17`, not `A07`; and a Bilanzkreis-/Zuordnungsermächtigungsproblem is
/// `E13`, not `A05`. Putting a Strom code on a 44003 is an undefined code.
pub const EBD_ANMELDUNG_DIREKT_ABLEHNBAR_GAS: &str = "E_3005";

/// `E_3005` / `G_0011` — Ablehnung der Anmeldung (Gas).
///
/// The AHB requires the checks behind `A03`, `A04`, `A16` and `A17` to run
/// **first**, before any of the Frist- or Bilanzierungsprüfungen.
pub const E_3005_CODES: &[AntwortCode] = &[
    code!("A03", None, Ablehnung, "Ablehnung (Keine Identifizierung)"),
    code!(
        "A04",
        None,
        Ablehnung,
        "Ablehnung — Marktlokation befindet sich zum Eingangsdatum der Meldung nicht mehr im Netzgebiet des NB"
    ),
    code!(
        "A16",
        None,
        Ablehnung,
        "Ablehnung — identifizierte Marktlokation nimmt nicht an der Marktkommunikation teil"
    ),
    code!(
        "A17",
        None,
        Ablehnung,
        "Ablehnung (Mehrfachidentifizierung)"
    ),
    code!(
        "E13",
        None,
        Ablehnung,
        "Ablehnung (Bilanzierungsproblem) — der Bilanzkreis ist unbekannt oder Bilanzkreis/Zeitreihentyp sind in der Zuordnungsermächtigung nicht aufgeführt"
    ),
    code!("E14", None, Ablehnung, "Ablehnung Sonstiges", bemerkung),
    code!(
        "E17",
        None,
        Ablehnung,
        "Ablehnung wegen Fristüberschreitung"
    ),
    code!(
        "Z08",
        None,
        Ablehnung,
        "Ablehnung (Transaktion schon stattgefunden)"
    ),
    code!(
        "Z09",
        None,
        Ablehnung,
        "Ablehnung (Transaktionsgrund unplausibel)"
    ),
    code!("Z14", None, Ablehnung, "Ablehnung (Doppelmeldung)"),
    code!(
        "Z35",
        None,
        Ablehnung,
        "Ablehnung der Abmeldeanfrage — negative Antwort des LFA auf die Abmeldeanfrage des NB"
    ),
    code!(
        "ZC5",
        None,
        Ablehnung,
        "Ablehnung (andere Anmeldung in Bearbeitung)"
    ),
    code!(
        "ZE2",
        None,
        Ablehnung,
        "Ablehnung Kapazitätsproblem — im angemeldeten Marktgebiet ist keine Kapazität vorhanden"
    ),
];

/// EBD id of the Gas „Lieferbeginn prüfen" (Codelisten `G_0012` Bestätigung and
/// `G_0011` Ablehnung).
pub const EBD_LIEFERBEGINN_GAS: &str = "E_3007";

/// `E_3007` — gas registration codes from EBD 4.3 ch. 13.6.4, pp. 725–727.
pub const E_3007_CODES: &[AntwortCode] = &[
    code!("E15", None, Zustimmung, "Zustimmung ohne Korrekturen"),
    code!("Z01", None, Zustimmung, "Zustimmung mit Terminänderung"),
    code!(
        "Z43",
        None,
        Zustimmung,
        "Zustimmung mit Korrektur von bilanzierungsrelevanten Daten"
    ),
    code!(
        "Z44",
        None,
        Zustimmung,
        "Zustimmung mit Korrektur von nicht bilanzierungsrelevanten Daten"
    ),
    code!(
        "E13",
        None,
        Ablehnung,
        "Ablehnung (Bilanzierungsproblem) — der Bilanzkreis ist unbekannt oder Bilanzkreis/Zeitreihentyp sind in der Zuordnungsermächtigung nicht aufgeführt"
    ),
    code!("E14", None, Ablehnung, "Ablehnung Sonstiges", bemerkung),
    code!(
        "E17",
        None,
        Ablehnung,
        "Ablehnung wegen Fristüberschreitung"
    ),
    code!(
        "Z08",
        None,
        Ablehnung,
        "Ablehnung (Transaktion schon stattgefunden)"
    ),
    code!(
        "Z09",
        None,
        Ablehnung,
        "Ablehnung (Transaktionsgrund unplausibel)"
    ),
    code!("Z14", None, Ablehnung, "Ablehnung (Doppelmeldung)"),
    code!(
        "Z35",
        None,
        Ablehnung,
        "Ablehnung der Abmeldeanfrage — negative Antwort des LFA auf die Abmeldeanfrage des NB"
    ),
    code!("A03", None, Ablehnung, "Ablehnung (Keine Identifizierung)"),
    code!(
        "A04",
        None,
        Ablehnung,
        "Ablehnung — Marktlokation befindet sich zum Eingangsdatum der Meldung nicht mehr im Netzgebiet des NB"
    ),
    code!(
        "A16",
        None,
        Ablehnung,
        "Ablehnung — identifizierte Marktlokation nimmt nicht an der Marktkommunikation teil"
    ),
    code!(
        "A17",
        None,
        Ablehnung,
        "Ablehnung (Mehrfachidentifizierung)"
    ),
    code!(
        "ZC5",
        None,
        Ablehnung,
        "Ablehnung (andere Anmeldung in Bearbeitung)"
    ),
    code!(
        "ZE2",
        None,
        Ablehnung,
        "Ablehnung Kapazitätsproblem — im angemeldeten Marktgebiet ist keine Kapazität vorhanden"
    ),
];

// ── E_3019 — Abmeldung prüfen Gas (44004 → 44005 / 44006) ────────────────────

/// EBD id of the Gas „Abmeldung prüfen" (Codelisten `G_0007` Ablehnung and
/// `G_0008` Bestätigung).
///
/// Four Ablehnungscodes only — the Strom tree's `A02` / `A09` / `A10` do not
/// exist here. A Fristüberschreitung is `E17`; a Lieferende that was already
/// confirmed is `Z08`; a redelivered message is `Z14`.
pub const EBD_ABMELDUNG_GAS_NB: &str = "E_3019";

/// `E_3019` — Bestätigung (`G_0008`) und Ablehnung (`G_0007`) der Gas-Abmeldung.
pub const E_3019_CODES: &[AntwortCode] = &[
    code!("E15", None, Zustimmung, "Zustimmung ohne Korrekturen"),
    code!("Z01", None, Zustimmung, "Zustimmung mit Terminänderung"),
    code!("E14", None, Ablehnung, "Ablehnung Sonstiges", bemerkung),
    code!(
        "E17",
        None,
        Ablehnung,
        "Ablehnung wegen Fristüberschreitung"
    ),
    code!(
        "Z08",
        None,
        Ablehnung,
        "Ablehnung (Transaktion schon stattgefunden)"
    ),
    code!("Z14", None, Ablehnung, "Ablehnung (Doppelmeldung)"),
];

// ── E_0595 — Bestellung prüfen (55156/55220/55673 → IFTSTA 21047) ────────────

/// EBD id of „Bestellung prüfen" — the NB's answer to a Bestellung einer
/// Änderung von Abrechnungsdaten (GPKE Teil 2 Kap. 3.1.3) and to a Bestellung zur
/// Stammdatenänderung (Teil 4 Kap. 1.5).
///
/// **Its clusters are not Zustimmung and Ablehnung.** The BDEW prints „Änderung
/// der Daten" / „keine Änderung der Daten", and the Hinweis spells out what that
/// decides: „Eine Stammdatenänderung wird versendet" versus „wird nicht
/// versendet". `A06` is „Änderung der Daten" *while stating that no change is
/// made*, because the Verantwortliche still sends its own data back. Reading
/// that cluster as agreement inverts five codes.
///
/// The answer always rides IFTSTA **21047** regardless of cluster, so nothing
/// here selects a PID — which is exactly why the axis had to stay separate.
pub const EBD_BESTELLUNG: &str = "E_0595";
const E_0595: Option<&'static str> = Some(EBD_BESTELLUNG);

/// The `E_0595` codes that answer a **UTILMD** Bestellung des Stammdaten-Clearing.
///
/// Prüfschritt 10 splits the tree: „ja" (→ 15) is a Bestellung mittels ORDERS,
/// „nein" (→ 210) the Clearing. Only the second branch answers 55156 / 55220 /
/// 55673 with an IFTSTA 21047, so an `A2x` code on one of those is a code the
/// branch does not define.
pub const E_0595_CLEARING_CODES: &[&str] = &["A01", "A02", "A03", "A04", "A05", "A06"];

/// `E_0595` — Bestellung prüfen.
///
/// Prüfschritte 10–200 answer an ORDERS Bestellung, 210–250 a UTILMD
/// Stammdaten-Clearing ([`E_0595_CLEARING_CODES`]). The six codes of the
/// Clearing branch encode a *pair* of facts — whether the Berechtigte's data
/// matched, and whether the Verantwortliche changes anything — which is why
/// there are six and not four.
pub const E_0595_CODES: &[AntwortCode] = &[
    // ── Stammdaten-Clearing (Prüfschritte 210–250) ──
    code!(
        "A01",
        E_0595,
        KeineAenderungDerDaten,
        "Die vorliegenden Daten stimmen überein; es wurden keine Stammdaten zur Änderung angegeben (Prüfschritt 220)"
    ),
    code!(
        "A02",
        E_0595,
        AenderungDerDaten,
        "Die vorliegenden Daten stimmen überein; Änderungen an den Stammdaten werden vorgenommen (Prüfschritt 230)"
    ),
    code!(
        "A03",
        E_0595,
        KeineAenderungDerDaten,
        "Die vorliegenden Daten stimmen überein; Änderungen an den Stammdaten werden nicht vorgenommen (Prüfschritt 230)"
    ),
    code!(
        "A04",
        E_0595,
        AenderungDerDaten,
        "Die vorliegenden Daten stimmen nicht überein; es wurden keine Stammdaten zur Änderung angegeben (Prüfschritt 240)"
    ),
    code!(
        "A05",
        E_0595,
        AenderungDerDaten,
        "Die vorliegenden Daten stimmen nicht überein; Änderungen an den Stammdaten werden vorgenommen (Prüfschritt 250)"
    ),
    code!(
        "A06",
        E_0595,
        AenderungDerDaten,
        "Die vorliegenden Daten stimmen nicht überein; Änderungen werden nicht vorgenommen — die Stammdaten werden dennoch versendet (Prüfschritt 250)"
    ),
    // ── ORDERS-Bestellung (Prüfschritte 10–200) ──
    code!(
        "A20",
        E_0595,
        AenderungDerDaten,
        "Der Bestellung der Stammdaten konnte zugestimmt werden — der NB versendet neue Stammdaten (Prüfschritt 200)"
    ),
    code!(
        "A21",
        E_0595,
        KeineAenderungDerDaten,
        "Die Frist zur Änderung wurde nicht eingehalten — Änderung der Netzentgelte aufgrund netzorientierter Steuerungsmöglichkeit, mindestens 2 WT vor dem Änderungszeitpunkt (Prüfschritt 17)"
    ),
    code!(
        "A22",
        E_0595,
        KeineAenderungDerDaten,
        "Die Frist zur Änderung von Bilanzkreis oder Jahresverbrauchsprognose wurde nicht eingehalten — mindestens 7 WT vor dem Änderungszeitpunkt (Prüfschritt 100)"
    ),
    code!(
        "A23",
        E_0595,
        KeineAenderungDerDaten,
        "Sondervertragskunden-Konzessionsabgabe gemäß § 2 Abs. 3 KAV, daher keine Änderung möglich (Prüfschritt 40)"
    ),
    code!(
        "A24",
        E_0595,
        KeineAenderungDerDaten,
        "Änderung nicht möglich, da die Marktlokation von der Konzessionsabgabe befreit ist (Prüfschritt 50)"
    ),
    code!(
        "A25",
        E_0595,
        KeineAenderungDerDaten,
        "Der gewünschte Zustand ist bereits an der Marktlokation hinterlegt (Prüfschritt 55)"
    ),
    code!(
        "A26",
        E_0595,
        KeineAenderungDerDaten,
        "Eine rückwirkende Änderung der Konzessionsabgabe wird abgelehnt (Prüfschritt 65)"
    ),
    code!(
        "A27",
        E_0595,
        KeineAenderungDerDaten,
        "An der Marktlokation kann die Energie in den Schwachlastzeiten nicht zum angefragten Zeitpunkt separat erfasst werden (Prüfschritt 70)"
    ),
    code!(
        "A28",
        E_0595,
        KeineAenderungDerDaten,
        "Bilanzkreis nicht gültig (Prüfschritt 110)"
    ),
    code!(
        "A29",
        E_0595,
        KeineAenderungDerDaten,
        "Bilanzkreis und der erforderliche Zeitreihentyp sind in der Zuordnungsermächtigung nicht aufgeführt (Prüfschritt 120)"
    ),
    code!(
        "A99",
        E_0595,
        KeineAenderungDerDaten,
        "Der Bestellung der Stammdaten konnte nicht zugestimmt werden — das identifizierte Problem ist zu benennen (Prüfschritt 200)",
        bemerkung
    ),
];

// ── E_0618 / E_0613 — the NB's Bearbeitungsstand to the ÜNB (IFTSTA 21047) ───

/// `E_0618` „Rückmeldung verarbeiten" — the NB processes the ÜNB's
/// Qualitätsrückmeldung on the Abrechnungsdaten Bilanzkreisabrechnung (EBD 4.3
/// Kap. 6.16.4, S. 258; GPKE Teil 2 Kap. 3.1.2.2 Nr. 5/6, S. 76). Prüfschritt
/// 10 ends without a code when the ÜNB took the data „ohne Anmerkung". IFTSTA
/// 21047 names it when the NB sends to a ÜNB (IFTSTA AHB 2.1 Kap. 7.7, S. 62,
/// `[115] ∧ [29]`).
pub const EBD_RUECKMELDUNG_ABRECHNUNGSDATEN_UENB: &str = "E_0618";
const E_0618: Option<&'static str> = Some(EBD_RUECKMELDUNG_ABRECHNUNGSDATEN_UENB);

/// `E_0618`.
pub const E_0618_CODES: &[AntwortCode] = &[
    code!(
        "A01",
        E_0618,
        AenderungDerDaten,
        "Der Verantwortliche teilt dem Berechtigten mit, dass er einen erneuten Versand der Stammdaten vornehmen wird (Prüfschritt 20)"
    ),
    code!(
        "A02",
        E_0618,
        KeineAenderungDerDaten,
        "Der Verantwortliche teilt mit, dass er seine Stammdaten für korrekt hält und keine Anpassung vornehmen wird (Prüfschritt 20)"
    ),
];

/// `E_0613` „Bestellung prüfen" — the NB's check of the ÜNB's Bestellung einer
/// Änderung von Abrechnungsdaten zur Bilanzkreisabrechnung (EBD 4.3 Kap.
/// 6.18.1, S. 265–267; GPKE Teil 2 Kap. 3.1.3.3 Nr. 2, S. 82). IFTSTA 21047
/// names it towards a ÜNB (IFTSTA AHB 2.1 Kap. 7.7, S. 62, `[115] ∧ [29]`).
pub const EBD_BESTELLUNG_ABRECHNUNGSDATEN_UENB: &str = "E_0613";
const E_0613: Option<&'static str> = Some(EBD_BESTELLUNG_ABRECHNUNGSDATEN_UENB);

/// `E_0613` — the same pair of facts as `E_0595`'s Clearing branch: whether the
/// Berechtigte's data matched, and whether a Stammdatenänderung is sent.
pub const E_0613_CODES: &[AntwortCode] = &[
    code!(
        "A01",
        E_0613,
        KeineAenderungDerDaten,
        "Die vorliegenden Daten stimmen überein; es wurden keine Stammdaten zur Änderung angegeben — eine Stammdatenänderung wird nicht versendet (Prüfschritt 20)"
    ),
    code!(
        "A02",
        E_0613,
        AenderungDerDaten,
        "Die vorliegenden Daten stimmen überein; Änderungen an den Stammdaten werden vorgenommen — eine Stammdatenänderung wird versendet (Prüfschritt 30)"
    ),
    code!(
        "A03",
        E_0613,
        KeineAenderungDerDaten,
        "Die vorliegenden Daten stimmen überein; Änderungen an den Stammdaten werden nicht vorgenommen — eine Stammdatenänderung wird nicht versendet (Prüfschritt 30)"
    ),
    code!(
        "A04",
        E_0613,
        AenderungDerDaten,
        "Die vorliegenden Daten stimmen nicht überein; es wurden keine Stammdaten zur Änderung angegeben — eine Stammdatenänderung wird versendet (Prüfschritt 40)"
    ),
    code!(
        "A05",
        E_0613,
        AenderungDerDaten,
        "Die vorliegenden Daten stimmen nicht überein; Änderungen an den Stammdaten werden vorgenommen — eine Stammdatenänderung wird versendet (Prüfschritt 50)"
    ),
    code!(
        "A06",
        E_0613,
        AenderungDerDaten,
        "Die vorliegenden Daten stimmen nicht überein; Änderungen an den Stammdaten werden nicht vorgenommen — eine Stammdatenänderung wird versendet (Prüfschritt 50)"
    ),
];

// ── E_0441 / E_0443 — Geschäftsdatenanfrage zu Stammdaten (17132 → ORDRSP 19101) ─

/// `E_0441` — „Geschäftsdatenanfrage zu Stammdaten prüfen", the NB's check of
/// a Lieferant's Anfrage (EBD 4.3 Kap. 6.25.1, S. 312).
pub const EBD_GDA_STAMMDATEN_LF: &str = "E_0441";
const E_0441: Option<&'static str> = Some(EBD_GDA_STAMMDATEN_LF);

/// `E_0441` — **Ablehnungscodes only**: the positive exit is „Stammdaten
/// versenden", the UTILMD answer, which carries no code from this tree.
pub const E_0441_CODES: &[AntwortCode] = &[code!(
    "A01",
    E_0441,
    Ablehnung,
    "Keine Berechtigung (Prüfschritt 2)"
)];

/// `E_0443` — „Geschäftsdatenanfrage zu Stammdaten prüfen", the NB's check of
/// a Messstellenbetreiber's Anfrage (EBD 4.3 Kap. 6.26.1, S. 314, „AD:
/// Geschäftsdatenanfrage von MSB an NB", „entspricht NB der Sparte Strom").
pub const EBD_GDA_STAMMDATEN_MSB: &str = "E_0443";
const E_0443: Option<&'static str> = Some(EBD_GDA_STAMMDATEN_MSB);

/// `E_0443` — **Ablehnungscodes only**, for the same reason as
/// [`E_0441_CODES`]. `A02` and `A03` answer a MSB of the Sparte Gas
/// (Prüfschritt 10 → 40).
pub const E_0443_CODES: &[AntwortCode] = &[
    code!(
        "A01",
        E_0443,
        Ablehnung,
        "Keine Berechtigung (Prüfschritt 30)"
    ),
    code!(
        "A02",
        E_0443,
        Ablehnung,
        "Kein iMS verbaut (Prüfschritt 50)"
    ),
    code!(
        "A03",
        E_0443,
        Ablehnung,
        "An der genannten Adresse betreibt der NB keinen Stromanschluss (Prüfschritt 40)"
    ),
];

// ── E_3003 / E_3004 — Geschäftsdatenanfrage Gas (17101 / 17126 → ORDRSP 19101) ─

/// `G_0049` — „ORDRSP_Ablehnung der Anforderung von Stammdaten", the Codeliste
/// of `E_3003` „Geschäftsdatenanfrage zu Stammdaten prüfen" (AD:
/// Geschäftsdatenanfrage vom LF an NB, EBD 4.3 Kap. 13.19.1.1, S. 756). The
/// Gas NB's ORDRSP 19101 to a Lieferant names it in `SG2 AJT` DE 1082 (ORDRSP
/// AHB 1.1b, S. 7, `[4] ∧ [493]`).
pub const CODELISTE_GDA_STAMMDATEN_LF_GAS: &str = "G_0049";
const G_0049: Option<&'static str> = Some(CODELISTE_GDA_STAMMDATEN_LF_GAS);

/// `G_0049` — its one code.
pub const G_0049_CODES: &[AntwortCode] = &[code!(
    "Z15",
    G_0049,
    Ablehnung,
    "Ablehnung keine Berechtigung"
)];

/// `E_3004` — „Geschäftsdatenanfrage zu Stammdaten prüfen", the Gas NB's check
/// of a Messstellenbetreiber's Anfrage (EBD 4.3 Kap. 13.20.1, S. 757, „AD:
/// Geschäftsdatenanfrage vom MSB an NB", „entspricht NB der Sparte Gas").
pub const EBD_GDA_STAMMDATEN_MSB_GAS: &str = "E_3004";
const E_3004: Option<&'static str> = Some(EBD_GDA_STAMMDATEN_MSB_GAS);

/// `E_3004` — **Ablehnungscodes only**: the positive exits are „Stammdaten
/// versenden", the UTILMD 44060.
pub const E_3004_CODES: &[AntwortCode] = &[
    code!(
        "A01",
        E_3004,
        Ablehnung,
        "Keine Berechtigung (Prüfschritt 30)"
    ),
    code!(
        "A02",
        E_3004,
        Ablehnung,
        "An der genannten Adresse betreibt der NB keinen Gasanschluss (Prüfschritt 40)"
    ),
    code!(
        "A03",
        E_3004,
        Ablehnung,
        "Keine nME verbaut (Prüfschritt 50)"
    ),
];

// ── E_0488 / E_1001 — Anfrage Sperrung (17116 → ORDRSP 19118/19119) ─────────

/// `E_0488` — „Anfrage prüfen", the MSB's check of the NB's Anfrage Sperrung
/// Strom (EBD 4.3 Kap. 6.12.2, S. 242–243). The answer is ORDRSP 19118
/// (Zustimmung) or 19119 (Ablehnung), `SG2 AJT` DE 1082 „EBD Nr. E_0488"
/// (ORDRSP AHB 1.1b Kap. 4.3.1, S. 18).
pub const EBD_ANFRAGE_SPERRUNG_MSB: &str = "E_0488";
const E_0488: Option<&'static str> = Some(EBD_ANFRAGE_SPERRUNG_MSB);

/// `E_0488` — `A02`/`A03` carry „Das identifizierte Problem ist in der Antwort
/// zu beschreiben/benennen", and the 19119 column makes `SG2 FTX+AAP` Muss
/// beside them (`[33]`).
pub const E_0488_CODES: &[AntwortCode] = &[
    code!(
        "A01",
        E_0488,
        Zustimmung,
        "Generelle Zustimmung des MSB für die Sperrung/Entsperrung liegt vor (Prüfschritt 1)"
    ),
    code!(
        "A02",
        E_0488,
        Ablehnung,
        "Verhinderungsgrund liegt vor (Prüfschritt 2)",
        bemerkung
    ),
    code!(
        "A03",
        E_0488,
        Ablehnung,
        "Es liegt ein technischer Ablehnungsgrund vor (Prüfschritt 3)",
        bemerkung
    ),
    code!(
        "A04",
        E_0488,
        Zustimmung,
        "MSB hat Durchführung der Sperrung und Entsperrung unter Mitwirkung des MSB zugestimmt (Prüfschritt 4)"
    ),
    code!(
        "A05",
        E_0488,
        Zustimmung,
        "MSB hat Durchführung der Sperrung und Entsperrung durch NB zugestimmt (Prüfschritt 4)"
    ),
];

/// `E_1001` — „Anfrage prüfen (Basiert auf Strom EBD: E_0488_Anfrage
/// prüfen)", the gMSB's check of the GNB's Anfrage Sperrung Gas (EBD 4.3 Kap.
/// 18.2.2, S. 814–815); `SG2 AJT` DE 1082 „EBD Nr. E_1001" when the
/// recipient's MP-ID is of the Sparte Gas (ORDRSP AHB 1.1b Kap. 4.3.1, S. 18,
/// `[493]`).
pub const EBD_ANFRAGE_SPERRUNG_MSB_GAS: &str = "E_1001";
const E_1001: Option<&'static str> = Some(EBD_ANFRAGE_SPERRUNG_MSB_GAS);

/// `E_1001` — the Strom tree renumbered (Prüfschritte 10–40); `FTX+AAP` is
/// Muss beside `A02`/`A03` (`[43]`).
pub const E_1001_CODES: &[AntwortCode] = &[
    code!(
        "A01",
        E_1001,
        Zustimmung,
        "Generelle Zustimmung des MSB für die Sperrung/Entsperrung liegt vor (Prüfschritt 10)"
    ),
    code!(
        "A02",
        E_1001,
        Ablehnung,
        "Verhinderungsgrund liegt vor (Prüfschritt 20)",
        bemerkung
    ),
    code!(
        "A03",
        E_1001,
        Ablehnung,
        "Es liegt ein technischer Ablehnungsgrund vor (Prüfschritt 30)",
        bemerkung
    ),
    code!(
        "A04",
        E_1001,
        Zustimmung,
        "MSB hat Durchführung der Sperrung und Entsperrung unter Mitwirkung des MSB zugestimmt (Prüfschritt 40)"
    ),
    code!(
        "A05",
        E_1001,
        Zustimmung,
        "MSB hat Durchführung der Sperrung und Entsperrung durch NB zugestimmt (Prüfschritt 40)"
    ),
];

// ── E_0470 / E_0497 / E_0468 and Gas — the NB's Sperrprozess answers ─────────

/// `E_0470` — „Sperrauftrag prüfen", the NB's check of the LF's Sperrauftrag
/// 17115 (EBD 4.3 Kap. 6.12.1, S. 239–242). The answer is ORDRSP 19116
/// (Zustimmung) or 19117 (Ablehnung) under `BGM+Z51`, `SG2 AJT` DE 1082 „EBD
/// Nr. E_0470" (ORDRSP AHB 1.1b Kap. 4.3.1).
pub const EBD_SPERRAUFTRAG_NB: &str = "E_0470";
const E_0470: Option<&'static str> = Some(EBD_SPERRAUFTRAG_NB);

/// `E_0470` — `SG2 FTX+AAP` is Muss beside `A05` and `A99`; `A09` announces
/// the individual costs the same message carries.
pub const E_0470_CODES: &[AntwortCode] = &[
    code!(
        "A01",
        E_0470,
        Ablehnung,
        "Marktlokation ist bereits gesperrt (Prüfschritt 10)"
    ),
    code!(
        "A02",
        E_0470,
        Ablehnung,
        "An mindestens einer Messlokation ist ein anderer MSB zugeordnet als an der Marktlokation (Prüfschritt 40)"
    ),
    code!(
        "A03",
        E_0470,
        Ablehnung,
        "Marktlokation ist nicht in der Niederspannung (Prüfschritt 50)"
    ),
    code!(
        "A04",
        E_0470,
        Ablehnung,
        "Mindestens eine weitere verbrauchende Marktlokation ist von der Sperrung betroffen (Prüfschritt 65)"
    ),
    code!(
        "A05",
        E_0470,
        Ablehnung,
        "Verhinderungsgrund liegt vor (Prüfschritt 80)",
        bemerkung
    ),
    code!(
        "A06",
        E_0470,
        Ablehnung,
        "Fristverletzung bei einem termingebundenen Sperrauftrag (Prüfschritt 100)"
    ),
    code!(
        "A07",
        E_0470,
        Ablehnung,
        "Fristverletzung bei einem nicht termingebundenen Sperrauftrag (Prüfschritt 110)"
    ),
    code!(
        "A08",
        E_0470,
        Zustimmung,
        "Sperrung wird über das elektronische Preisblatt abgebildet (Prüfschritt 130)"
    ),
    code!(
        "A09",
        E_0470,
        Zustimmung,
        "Die individuellen Sperrkosten werden in der Nachricht ausgetauscht (Prüfschritt 130)"
    ),
    code!(
        "A10",
        E_0470,
        Ablehnung,
        "Sperrauftrag für Marktlokation liegt bereits vor (Prüfschritt 20)"
    ),
    code!(
        "A11",
        E_0470,
        Ablehnung,
        "Zukünftiger bestätigter Lieferbeginn liegt gegenüber anderem Lieferanten bereits vor (Prüfschritt 30)"
    ),
    code!(
        "A12",
        E_0470,
        Ablehnung,
        "Im Ausführungszeitraum liegt bereits ein bestätigter Lieferbeginn gegenüber dem beauftragenden LF vor (Prüfschritt 70)"
    ),
    code!(
        "A99",
        E_0470,
        Ablehnung,
        "Sonstiges (Prüfschritt 120)",
        bemerkung
    ),
];

/// `E_1000` — the Gas counterpart of [`EBD_SPERRAUFTRAG_NB`] (EBD 4.3 Kap.
/// 18.2.1, S. 810–813).
pub const EBD_SPERRAUFTRAG_NB_GAS: &str = "E_1000";
const E_1000: Option<&'static str> = Some(EBD_SPERRAUFTRAG_NB_GAS);

/// `E_1000` — the codes of `E_0470` with the Gas wording of `A02`–`A04`.
pub const E_1000_CODES: &[AntwortCode] = &[
    code!(
        "A01",
        E_1000,
        Ablehnung,
        "Marktlokation ist bereits gesperrt (Prüfschritt 10)"
    ),
    code!(
        "A02",
        E_1000,
        Ablehnung,
        "Keine 1:1-Beziehung zwischen Marktlokation und Messlokation (Prüfschritt 40)"
    ),
    code!(
        "A03",
        E_1000,
        Ablehnung,
        "Marktlokation wird nicht auf Basis von Grund- und Arbeitspreis abgerechnet (Prüfschritt 50)"
    ),
    code!(
        "A04",
        E_1000,
        Ablehnung,
        "Mindestens eine weitere Marktlokation ist von der Sperrung betroffen (Prüfschritt 60)"
    ),
    code!(
        "A05",
        E_1000,
        Ablehnung,
        "Verhinderungsgrund liegt vor (Prüfschritt 80)",
        bemerkung
    ),
    code!(
        "A06",
        E_1000,
        Ablehnung,
        "Fristverletzung bei einem termingebundenen Sperrauftrag (Prüfschritt 100)"
    ),
    code!(
        "A07",
        E_1000,
        Ablehnung,
        "Fristverletzung bei einem nicht termingebundenen Sperrauftrag (Prüfschritt 110)"
    ),
    code!(
        "A08",
        E_1000,
        Zustimmung,
        "Sperrung wird über das elektronische Preisblatt abgebildet (Prüfschritt 130)"
    ),
    code!(
        "A09",
        E_1000,
        Zustimmung,
        "Die individuellen Sperrkosten werden in der Nachricht ausgetauscht (Prüfschritt 130)"
    ),
    code!(
        "A10",
        E_1000,
        Ablehnung,
        "Sperrauftrag für Marktlokation liegt bereits vor (Prüfschritt 20)"
    ),
    code!(
        "A11",
        E_1000,
        Ablehnung,
        "Zukünftiger bestätigter Lieferbeginn liegt gegenüber anderem Lieferanten bereits vor (Prüfschritt 30)"
    ),
    code!(
        "A12",
        E_1000,
        Ablehnung,
        "Im Ausführungszeitraum liegt bereits ein bestätigter Lieferbeginn gegenüber dem beauftragenden LF vor (Prüfschritt 70)"
    ),
    code!(
        "A99",
        E_1000,
        Ablehnung,
        "Sonstiges (Prüfschritt 120)",
        bemerkung
    ),
];

/// `E_0497` — „Entsperrauftrag prüfen", the NB's check of the LF's
/// Entsperrauftrag 17117 (EBD 4.3 Kap. 6.13.1, S. 247–248), answered under
/// `BGM+Z52`.
pub const EBD_ENTSPERRAUFTRAG_NB: &str = "E_0497";
const E_0497: Option<&'static str> = Some(EBD_ENTSPERRAUFTRAG_NB);

/// `E_0497` — `A03` is the tree's one Zustimmung.
pub const E_0497_CODES: &[AntwortCode] = &[
    code!(
        "A01",
        E_0497,
        Ablehnung,
        "Marktlokation ist nicht gesperrt (Prüfschritt 3)"
    ),
    code!("A03", E_0497, Zustimmung, "Zustimmung (Prüfschritt 5)"),
    code!(
        "A04",
        E_0497,
        Ablehnung,
        "Entsperrauftrag für die Marktlokation liegt bereits vor (Prüfschritt 4)"
    ),
    code!(
        "A05",
        E_0497,
        Ablehnung,
        "Marktlokation wurde nicht über den UC (Unterbrechung der Anschlussnutzung (Sperren) auf Anweisung des LF) gesperrt (Prüfschritt 1)"
    ),
    code!(
        "A06",
        E_0497,
        Ablehnung,
        "Wiederinbetriebnahme wäre technisch nicht möglich (Prüfschritt 2)"
    ),
    code!(
        "A99",
        E_0497,
        Ablehnung,
        "Sonstiges (Prüfschritt 5)",
        bemerkung
    ),
];

/// `E_1004` — the Gas counterpart of [`EBD_ENTSPERRAUFTRAG_NB`] (EBD 4.3 Kap.
/// 18.3.1, S. 818–819).
pub const EBD_ENTSPERRAUFTRAG_NB_GAS: &str = "E_1004";
const E_1004: Option<&'static str> = Some(EBD_ENTSPERRAUFTRAG_NB_GAS);

/// `E_1004` — the Strom tree renumbered (Prüfschritte 10–50).
pub const E_1004_CODES: &[AntwortCode] = &[
    code!(
        "A01",
        E_1004,
        Ablehnung,
        "Marktlokation ist nicht gesperrt (Prüfschritt 30)"
    ),
    code!("A03", E_1004, Zustimmung, "Zustimmung (Prüfschritt 50)"),
    code!(
        "A04",
        E_1004,
        Ablehnung,
        "Entsperrauftrag für die Marktlokation liegt bereits vor (Prüfschritt 40)"
    ),
    code!(
        "A05",
        E_1004,
        Ablehnung,
        "Marktlokation wurde nicht über den UC (Unterbrechung der Anschlussnutzung (Sperren) auf Anweisung des LF) gesperrt (Prüfschritt 10)"
    ),
    code!(
        "A06",
        E_1004,
        Ablehnung,
        "Wiederinbetriebnahme wäre technisch nicht möglich (Prüfschritt 20)"
    ),
    code!(
        "A99",
        E_1004,
        Ablehnung,
        "Sonstiges (Prüfschritt 50)",
        bemerkung
    ),
];

/// `E_0468` — „Stornierung prüfen", the NB's check of the LF's Stornierung
/// 39000 (EBD 4.3 Kap. 6.14.1, S. 250–251). The answer is ORDRSP 19128
/// (Zustimmung) or 19129 (Ablehnung) — ORDRSP AHB 1.1b Kap. 4.3.2.
pub const EBD_STORNIERUNG_SPERRAUFTRAG_NB: &str = "E_0468";
const E_0468: Option<&'static str> = Some(EBD_STORNIERUNG_SPERRAUFTRAG_NB);

/// `E_0468` — `A01`/`A02` answer the Stornierung of an Entsperrauftrag,
/// `A03`–`A05` that of a Sperrauftrag, `A06` either one.
pub const E_0468_CODES: &[AntwortCode] = &[
    code!(
        "A01",
        E_0468,
        Zustimmung,
        "Entsperrauftrag ist storniert (Prüfschritt 3)"
    ),
    code!(
        "A02",
        E_0468,
        Ablehnung,
        "Stornierung des Entsperrauftrags nicht mehr möglich (Prüfschritt 3)"
    ),
    code!(
        "A03",
        E_0468,
        Zustimmung,
        "Sperrauftrag ist bis zum Vortag der Sperrung storniert (Prüfschritt 4)"
    ),
    code!(
        "A04",
        E_0468,
        Zustimmung,
        "Sperrauftrag ist am Tag der Sperrung storniert (Prüfschritt 5)"
    ),
    code!(
        "A05",
        E_0468,
        Ablehnung,
        "Stornierung des Sperrauftrags nicht mehr möglich (Prüfschritt 5)"
    ),
    code!(
        "A06",
        E_0468,
        Ablehnung,
        "Auftrag wurde bereits abgelehnt und kann nicht mehr storniert werden (Prüfschritt 1)"
    ),
];

/// `E_1006` — the Gas counterpart of [`EBD_STORNIERUNG_SPERRAUFTRAG_NB`]
/// (EBD 4.3 Kap. 18.4.1, S. 821–822).
pub const EBD_STORNIERUNG_SPERRAUFTRAG_NB_GAS: &str = "E_1006";
const E_1006: Option<&'static str> = Some(EBD_STORNIERUNG_SPERRAUFTRAG_NB_GAS);

/// `E_1006` — the Strom tree renumbered (Prüfschritte 10–50).
pub const E_1006_CODES: &[AntwortCode] = &[
    code!(
        "A01",
        E_1006,
        Zustimmung,
        "Entsperrauftrag ist storniert (Prüfschritt 30)"
    ),
    code!(
        "A02",
        E_1006,
        Ablehnung,
        "Stornierung des Entsperrauftrags nicht mehr möglich (Prüfschritt 30)"
    ),
    code!(
        "A03",
        E_1006,
        Zustimmung,
        "Sperrauftrag ist bis zum Vortag der Sperrung storniert (Prüfschritt 40)"
    ),
    code!(
        "A04",
        E_1006,
        Zustimmung,
        "Sperrauftrag ist am Tag der Sperrung storniert (Prüfschritt 50)"
    ),
    code!(
        "A05",
        E_1006,
        Ablehnung,
        "Stornierung des Sperrauftrags nicht mehr möglich (Prüfschritt 50)"
    ),
    code!(
        "A06",
        E_1006,
        Ablehnung,
        "Auftrag wurde bereits abgelehnt und kann nicht mehr storniert werden (Prüfschritt 10)"
    ),
];

// ── E_0472 / E_0499 / E_0501 and Gas — the outcome the NB reports (IFTSTA 21039) ──

/// `E_0472` — „Prüfen, ob Sperrauftrag erfolgreich", the NB's outcome of a
/// Sperrung (EBD 4.3 Kap. 6.12.4, S. 244–246), `SG15 STS` DE 9013 of the IFTSTA
/// 21039 (IFTSTA AHB 2.1 Kap. 7.2, S. 46–47).
pub const EBD_SPERRUNG_ERFOLGREICH_NB: &str = "E_0472";
const E_0472: Option<&'static str> = Some(EBD_SPERRUNG_ERFOLGREICH_NB);

/// `E_0472` — `SG25 FTX+ACB` is Muss beside `A04`–`A06`.
pub const E_0472_CODES: &[AntwortCode] = &[
    code!(
        "A01",
        E_0472,
        Gescheitert,
        "Marktlokation wurde nicht gesperrt, da ein rechtlicher Grund vor Ort erkannt wurde (Prüfschritt 1)"
    ),
    code!(
        "A08",
        E_0472,
        Gescheitert,
        "Der Anschlussnutzer wurde nicht angetroffen. Es gab keine Anzeichen dafür, dass dieser anwesend war (Prüfschritt 2)"
    ),
    code!(
        "A02",
        E_0472,
        Gescheitert,
        "Marktlokation wurde nicht gesperrt, da eine aktive Zutrittsverweigerung vorlag (Prüfschritt 3)"
    ),
    code!(
        "A03",
        E_0472,
        Gescheitert,
        "Marktlokation wurde nicht gesperrt, da eine passive Zutrittsverweigerung vorlag (Prüfschritt 4)"
    ),
    code!(
        "A04",
        E_0472,
        Gescheitert,
        "Marktlokation wurde nicht gesperrt, da ein Verhinderungsgrund vorlag (Prüfschritt 5)",
        bemerkung
    ),
    code!(
        "A05",
        E_0472,
        Gescheitert,
        "Marktlokation wurde nicht gesperrt, da ein tatsächlicher Grund vorlag (Prüfschritt 6)",
        bemerkung
    ),
    code!(
        "A06",
        E_0472,
        Gescheitert,
        "Marktlokation wurde nicht gesperrt, da ein technischer Grund vorlag (Prüfschritt 7)",
        bemerkung
    ),
    code!(
        "A07",
        E_0472,
        Erfolgreich,
        "Marktlokation wurde gesperrt (Prüfschritt 7)"
    ),
];

/// `E_1003` — the Gas counterpart of [`EBD_SPERRUNG_ERFOLGREICH_NB`] (EBD 4.3
/// Kap. 18.2.4, S. 815–817).
pub const EBD_SPERRUNG_ERFOLGREICH_NB_GAS: &str = "E_1003";
const E_1003: Option<&'static str> = Some(EBD_SPERRUNG_ERFOLGREICH_NB_GAS);

/// `E_1003` — the codes of `E_0472`.
pub const E_1003_CODES: &[AntwortCode] = &[
    code!(
        "A01",
        E_1003,
        Gescheitert,
        "Marktlokation wurde nicht gesperrt, da ein rechtlicher Grund vor Ort erkannt wurde (Prüfschritt 10)"
    ),
    code!(
        "A08",
        E_1003,
        Gescheitert,
        "Der Anschlussnutzer wurde nicht angetroffen. Es gab keine Anzeichen dafür, dass dieser anwesend war (Prüfschritt 20)"
    ),
    code!(
        "A02",
        E_1003,
        Gescheitert,
        "Marktlokation wurde nicht gesperrt, da eine aktive Zutrittsverweigerung vorlag (Prüfschritt 30)"
    ),
    code!(
        "A03",
        E_1003,
        Gescheitert,
        "Marktlokation wurde nicht gesperrt, da eine passive Zutrittsverweigerung vorlag (Prüfschritt 40)"
    ),
    code!(
        "A04",
        E_1003,
        Gescheitert,
        "Marktlokation wurde nicht gesperrt, da ein Verhinderungsgrund vorlag (Prüfschritt 50)",
        bemerkung
    ),
    code!(
        "A05",
        E_1003,
        Gescheitert,
        "Marktlokation wurde nicht gesperrt, da ein tatsächlicher Grund vorlag (Prüfschritt 60)",
        bemerkung
    ),
    code!(
        "A06",
        E_1003,
        Gescheitert,
        "Marktlokation wurde nicht gesperrt, da ein technischer Grund vorlag (Prüfschritt 70)",
        bemerkung
    ),
    code!(
        "A07",
        E_1003,
        Erfolgreich,
        "Marktlokation wurde gesperrt (Prüfschritt 70)"
    ),
];

/// `E_0499` — „Prüfen, ob Entsperrauftrag erfolgreich", the NB's outcome of an
/// Entsperrung (EBD 4.3 Kap. 6.13.2, S. 249).
pub const EBD_ENTSPERRUNG_ERFOLGREICH_NB: &str = "E_0499";
const E_0499: Option<&'static str> = Some(EBD_ENTSPERRUNG_ERFOLGREICH_NB);

/// `E_0499` — `A02` names why: „Die Gründe des Scheiterns sind zu
/// übermitteln."
pub const E_0499_CODES: &[AntwortCode] = &[
    code!(
        "A01",
        E_0499,
        Erfolgreich,
        "Marktlokation ist entsperrt (Prüfschritt 1)"
    ),
    code!(
        "A02",
        E_0499,
        Gescheitert,
        "Marktlokation ist weiterhin gesperrt (Prüfschritt 1)",
        bemerkung
    ),
];

/// `E_1005` — the Gas counterpart of [`EBD_ENTSPERRUNG_ERFOLGREICH_NB`] (EBD
/// 4.3 Kap. 18.3.2, S. 820).
pub const EBD_ENTSPERRUNG_ERFOLGREICH_NB_GAS: &str = "E_1005";
const E_1005: Option<&'static str> = Some(EBD_ENTSPERRUNG_ERFOLGREICH_NB_GAS);

/// `E_1005` — the codes of `E_0499`.
pub const E_1005_CODES: &[AntwortCode] = &[
    code!(
        "A01",
        E_1005,
        Erfolgreich,
        "Marktlokation ist entsperrt (Prüfschritt 10)"
    ),
    code!(
        "A02",
        E_1005,
        Gescheitert,
        "Marktlokation ist weiterhin gesperrt (Prüfschritt 10)",
        bemerkung
    ),
];

/// `E_0501` — „Ablehnung prüfen, ggf. Clearing durchführen": the NB shares the
/// MSB's view that no Sperrung may take place (EBD 4.3 Kap. 6.12.3, S. 244).
pub const EBD_ABLEHNUNG_DES_MSB_NB: &str = "E_0501";
const E_0501: Option<&'static str> = Some(EBD_ABLEHNUNG_DES_MSB_NB);

/// `E_0501` — the tree prints no wording of its own beside `A01`, only that
/// the MSB's reason goes to the LF.
pub const E_0501_CODES: &[AntwortCode] = &[code!(
    "A01",
    E_0501,
    Ablehnung,
    "Keine Sperrung nach Ansicht des MSB, der Antwortgrund des MSB wird mitgeteilt (Prüfschritt 10)",
    bemerkung
)];

/// `E_1002` — the Gas counterpart of [`EBD_ABLEHNUNG_DES_MSB_NB`] (EBD 4.3 Kap.
/// 18.2.3, S. 815).
pub const EBD_ABLEHNUNG_DES_MSB_NB_GAS: &str = "E_1002";
const E_1002: Option<&'static str> = Some(EBD_ABLEHNUNG_DES_MSB_NB_GAS);

/// `E_1002` — the code of `E_0501`.
pub const E_1002_CODES: &[AntwortCode] = &[code!(
    "A01",
    E_1002,
    Ablehnung,
    "Keine Sperrung nach Ansicht des MSB, der Antwortgrund des MSB wird mitgeteilt (Prüfschritt 10)",
    bemerkung
)];

// ── E_0442 — Geschäftsdatenanfrage zu Werten (17102 → ORDRSP 19102) ─────────

/// `E_0442` — „Geschäftsdatenanfrage zu Werten prüfen", the MSB's check of a
/// Lieferant's Anfrage von Werten 17102 (EBD 4.3 Kap. 6.25.2, S. 313). The
/// positive exit is „Werte versenden" — MSCONS, no code — so every code is a
/// refusal on ORDRSP 19102, `SG2 AJT` DE 1082 „EBD Nr. E_0442" (ORDRSP AHB 1.1b
/// Kap. 4.1.3, S. 10, `[492]`).
pub const EBD_GDA_WERTE_MSB: &str = "E_0442";
const E_0442: Option<&'static str> = Some(EBD_GDA_WERTE_MSB);

/// `E_0442` — the tree prints no „Cluster:" line; each code ends the Anfrage
/// unanswered by values.
pub const E_0442_CODES: &[AntwortCode] = &[
    code!(
        "A01",
        E_0442,
        Ablehnung,
        "Falscher Prozess — der WiM Geschäftsprozess „Reklamation von Werten beim MSB“ ist zu verwenden (Prüfschritt 1)"
    ),
    code!(
        "A02",
        E_0442,
        Ablehnung,
        "Keine Berechtigung (Prüfschritt 2)"
    ),
    code!(
        "A03",
        E_0442,
        Ablehnung,
        "Es wurden Werte angefragt, die es auf der genannten Marktlokation, Messlokation oder Tranche nicht geben kann (Prüfschritt 3)"
    ),
    code!(
        "A04",
        E_0442,
        Ablehnung,
        "Die angefragten Werte sind nicht vorhanden (Prüfschritt 4)"
    ),
];

// ── E_0219–E_0225 — Anforderung Wert (17004 → ORDRSP 19007) ─────────────────
//
// EBD 4.3 Kap. 8.18–8.20 (S. 611–612): each tree publishes one Codeliste with
// the one code `Z19`. The 19007 column names the Codeliste by the recipient's
// Marktrolle — `S_0073` NB, `S_0074` MSB, `S_0075` LF (ORDRSP AHB 1.1b Kap.
// 4.13, S. 56–57, `[15]`/`[14]`/`[4]`).

/// `E_0219` — Anforderung Wert vom NB, Codeliste `S_0073`.
pub const EBD_ANFORDERUNG_WERT_NB: &str = "E_0219";
const E_0219: Option<&'static str> = Some(EBD_ANFORDERUNG_WERT_NB);
/// `E_0220` — Anforderung Wert vom NB, Codeliste `S_0074`.
pub const EBD_ANFORDERUNG_WERT_NB_MSB: &str = "E_0220";
const E_0220: Option<&'static str> = Some(EBD_ANFORDERUNG_WERT_NB_MSB);
/// `E_0221` — Anforderung Wert vom LF, Codeliste `S_0075`.
pub const EBD_ANFORDERUNG_WERT_LF: &str = "E_0221";
const E_0221: Option<&'static str> = Some(EBD_ANFORDERUNG_WERT_LF);
/// `E_0222` — Anforderung Wert vom LF, Codeliste `S_0074`.
pub const EBD_ANFORDERUNG_WERT_LF_MSB: &str = "E_0222";
const E_0222: Option<&'static str> = Some(EBD_ANFORDERUNG_WERT_LF_MSB);
/// `E_0225` — Anforderung vom MSB der Marktlokation, Codeliste `S_0074`.
pub const EBD_ANFORDERUNG_WERT_MSB: &str = "E_0225";
const E_0225: Option<&'static str> = Some(EBD_ANFORDERUNG_WERT_MSB);

/// `E_0219` — `S_0073`.
pub const E_0219_CODES: &[AntwortCode] = &[code!(
    "Z19",
    E_0219,
    Ablehnung,
    "Ablehnung – Unzulässiger Sollablesezeitpunkt"
)];
/// `E_0220` — `S_0074`.
pub const E_0220_CODES: &[AntwortCode] = &[code!(
    "Z19",
    E_0220,
    Ablehnung,
    "Ablehnung – Unzulässiger Sollablesezeitpunkt"
)];
/// `E_0221` — `S_0075`.
pub const E_0221_CODES: &[AntwortCode] = &[code!(
    "Z19",
    E_0221,
    Ablehnung,
    "Ablehnung – Unzulässiger Sollablesezeitpunkt"
)];
/// `E_0222` — `S_0074`.
pub const E_0222_CODES: &[AntwortCode] = &[code!(
    "Z19",
    E_0222,
    Ablehnung,
    "Ablehnung – Unzulässiger Sollablesezeitpunkt"
)];
/// `E_0225` — `S_0074`.
pub const E_0225_CODES: &[AntwortCode] = &[code!(
    "Z19",
    E_0225,
    Ablehnung,
    "Ablehnung – Unzulässiger Sollablesezeitpunkt"
)];

// ── E_0226–E_0230 — Reklamation von Werten (17113 → ORDRSP 19114) ───────────
//
// EBD 4.3 Kap. 8.21–8.23 (S. 612–613): `Z54`/`Z55` each. The 19114 column
// names the Codeliste by the recipient's Marktrolle — `S_0076` NB, `S_0077`
// MSB, `S_0078` LF, `S_0079` ÜNB (ORDRSP AHB 1.1b Kap. 4.8, S. 40).

/// `E_0226` — Reklamation vom NB, Codeliste `S_0076`.
pub const EBD_REKLAMATION_WERTE_NB: &str = "E_0226";
const E_0226: Option<&'static str> = Some(EBD_REKLAMATION_WERTE_NB);
/// `E_0227` — Reklamation vom NB, Codeliste `S_0077`.
pub const EBD_REKLAMATION_WERTE_NB_MSB: &str = "E_0227";
const E_0227: Option<&'static str> = Some(EBD_REKLAMATION_WERTE_NB_MSB);
/// `E_0228` — Reklamation vom LF, Codeliste `S_0078`.
pub const EBD_REKLAMATION_WERTE_LF: &str = "E_0228";
const E_0228: Option<&'static str> = Some(EBD_REKLAMATION_WERTE_LF);
/// `E_0229` — Reklamation vom LF, Codeliste `S_0077`.
pub const EBD_REKLAMATION_WERTE_LF_MSB: &str = "E_0229";
const E_0229: Option<&'static str> = Some(EBD_REKLAMATION_WERTE_LF_MSB);
/// `E_0230` — Reklamation vom ÜNB, Codeliste `S_0079`.
pub const EBD_REKLAMATION_WERTE_UENB: &str = "E_0230";
const E_0230: Option<&'static str> = Some(EBD_REKLAMATION_WERTE_UENB);

macro_rules! reklamation_werte {
    ($tree:expr) => {
        &[
            code!(
                "Z54",
                $tree,
                Ablehnung,
                "Ablehnung – Keine Messwertänderung durchgeführt."
            ),
            code!(
                "Z55",
                $tree,
                Ablehnung,
                "Ablehnung – Prüfung zur Klärung des Sachverhalts veranlasst."
            ),
        ]
    };
}
/// `E_0226` — `S_0076`.
pub const E_0226_CODES: &[AntwortCode] = reklamation_werte!(E_0226);
/// `E_0227` — `S_0077`.
pub const E_0227_CODES: &[AntwortCode] = reklamation_werte!(E_0227);
/// `E_0228` — `S_0078`.
pub const E_0228_CODES: &[AntwortCode] = reklamation_werte!(E_0228);
/// `E_0229` — `S_0077`.
pub const E_0229_CODES: &[AntwortCode] = reklamation_werte!(E_0229);
/// `E_0230` — `S_0079`.
pub const E_0230_CODES: &[AntwortCode] = reklamation_werte!(E_0230);

/// Configuration request from the NB, EBD 4.3 ch. 6.29.1, pp. 321–322.
pub const EBD_KONFIGURATION_ANFRAGE_NB: &str = "E_0524";
/// Configuration request from the LF, EBD 4.3 ch. 6.30.1, pp. 330–331.
pub const EBD_KONFIGURATION_ANFRAGE_LF: &str = "E_0531";

/// First Berlin date excluding A99 for configuration and technology requests (EBD 4.3, pp. 322, 331, 644, 649).
pub const PRICE_REQUEST_A99_END: time::Date = time::macros::date!(2027 - 04 - 01);

// Each tree assigns the same eight reasons. The wire must name the requester’s tree.
const fn configuration_request_codes(tree: &'static str) -> [AntwortCode; 8] {
    let tree = Some(tree);
    [
        code!(
            "A01",
            tree,
            Ablehnung,
            "Die bestellte Konfiguration liegt bereits vor"
        ),
        code!(
            "A02",
            tree,
            Ablehnung,
            "Nicht kostenpflichtige Konfiguration"
        ),
        code!(
            "A03",
            tree,
            Ablehnung,
            "Bestellnummer der bestehenden Konfiguration fehlt"
        ),
        code!(
            "A04",
            tree,
            Ablehnung,
            "Mindestens ein angefragter Artikel wird nicht angeboten"
        ),
        code!(
            "A05",
            tree,
            Ablehnung,
            "MSB ist nicht allen betroffenen Lokationen zugeordnet"
        ),
        code!(
            "A06",
            tree,
            Ablehnung,
            "Konfiguration ist an der betroffenen Lokation nicht möglich"
        ),
        code!(
            "A07",
            tree,
            Ablehnung,
            "Die Vorlauffrist wurde nicht eingehalten"
        ),
        code!(
            "A99",
            tree,
            Ablehnung,
            "Sonstiges — Nutzungsmöglichkeit endet 01.04.2027 00:00 Uhr",
            bemerkung
        ),
    ]
}

// ── E_0526 / E_0527 / E_0539 — GPKE Teil 3 Konfiguration ─────────────────────

/// `E_0526` — „Bestellung prüfen", the MSB der direkt betroffenen Lokation
/// (EBD 4.3 Kap. 6.29.3, S. 323–325). ORDRSP 19132 (to a NB, `[15]`) and 19120
/// name it (ORDRSP AHB 1.1b Kap. 4.4.2 / 4.4.4).
pub const EBD_KONFIGURATION_BESTELLUNG: &str = "E_0526";
const E_0526: Option<&'static str> = Some(EBD_KONFIGURATION_BESTELLUNG);

/// `E_0526` — `A99` needs the problem named (`FTX+AAP`, `[28]`).
pub const E_0526_CODES: &[AntwortCode] = &[
    code!(
        "A07",
        E_0526,
        Zustimmung,
        "Die Einrichtung der Konfiguration ist grundsätzlich möglich (Prüfschritt 90)"
    ),
    code!(
        "A01",
        E_0526,
        Ablehnung,
        "Die bestellte Konfiguration liegt bereits vor (Prüfschritt 10)"
    ),
    code!(
        "A08",
        E_0526,
        Ablehnung,
        "Die Vorlauffrist wurde nicht eingehalten (Prüfschritt 25)"
    ),
    code!(
        "A02",
        E_0526,
        Ablehnung,
        "Es besteht an der Lokation bereits eine Konfiguration; die Bestellnummer zur bestehenden Konfiguration ist nicht enthalten (Prüfschritt 40)"
    ),
    code!(
        "A04",
        E_0526,
        Ablehnung,
        "Angebot ist nicht mehr gültig (Prüfschritt 60)"
    ),
    code!(
        "A05",
        E_0526,
        Ablehnung,
        "Die vorhandene Gerätetechnik erlaubt die Konfiguration zum bestellten Zeitpunkt nicht (Prüfschritt 70)"
    ),
    code!(
        "A06",
        E_0526,
        Ablehnung,
        "Bestellte Konfiguration ist dem MSB nicht bekannt (Prüfschritt 80)"
    ),
    code!(
        "A99",
        E_0526,
        Ablehnung,
        "Sonstiges — das identifizierte Problem ist in der Antwort zu benennen (Prüfschritt 90)",
        bemerkung
    ),
];

/// `E_0527` — „Bestellung", the weiterer MSB (EBD 4.3 Kap. 6.29.4, S.
/// 326–327). ORDRSP 19132 (to a MSB, `[14]`) and 19127 name it.
pub const EBD_KONFIGURATION_BESTELLUNG_WEITERER_MSB: &str = "E_0527";
const E_0527: Option<&'static str> = Some(EBD_KONFIGURATION_BESTELLUNG_WEITERER_MSB);

/// `E_0527`.
pub const E_0527_CODES: &[AntwortCode] = &[
    code!(
        "A03",
        E_0527,
        Zustimmung,
        "Die Einrichtung der Konfiguration ist grundsätzlich möglich (Prüfschritt 30)"
    ),
    code!(
        "A01",
        E_0527,
        Ablehnung,
        "Die bestellte Konfiguration liegt bereits vor (Prüfschritt 10)"
    ),
    code!(
        "A02",
        E_0527,
        Ablehnung,
        "Die vorhandene Gerätetechnik erlaubt die Konfiguration zum bestellten Zeitpunkt nicht (Prüfschritt 20)"
    ),
    code!(
        "A99",
        E_0527,
        Ablehnung,
        "Sonstiges — das identifizierte Problem ist in der Antwort zu benennen (Prüfschritt 30)",
        bemerkung
    ),
];

/// `E_0539` — „Beendigung prüfen", the weiterer MSB (EBD 4.3 Kap. 6.31.2, S.
/// 337); `E_0541`–`E_0543` and `E_0571` say „Es ist das EBD E_0539 zu nutzen"
/// (S. 338). ORDRSP 19131 (to a MSB, `[14]`) and 19127 name it.
pub const EBD_KONFIGURATION_BEENDIGUNG_WEITERER_MSB: &str = "E_0539";
const E_0539: Option<&'static str> = Some(EBD_KONFIGURATION_BEENDIGUNG_WEITERER_MSB);

/// `E_0539`.
pub const E_0539_CODES: &[AntwortCode] = &[
    code!(
        "A03",
        E_0539,
        Zustimmung,
        "Bestätigung der Beendigung (Prüfschritt 40)"
    ),
    code!(
        "A04",
        E_0539,
        Ablehnung,
        "Die Vorlauffrist wurde nicht eingehalten (Prüfschritt 15)"
    ),
    code!(
        "A02",
        E_0539,
        Ablehnung,
        "Es handelt sich um eine Bestellung, die nicht beendet werden kann (Prüfschritt 30)"
    ),
    code!(
        "A99",
        E_0539,
        Ablehnung,
        "Sonstiges — das identifizierte Problem ist in der Antwort zu benennen (Prüfschritt 40)",
        bemerkung
    ),
];

// ── GPKE Teil 3 — the remaining Konfiguration and Definition trees ─────────
/// `E_0523` „Bestellung prüfen" — the NB's check of a Bestellung einer
/// Konfiguration vom LF (EBD 4.3 Kap. 6.28.1, S. 316–320). ORDRSP 19121 (to
/// the LF, Änderung Prognosegrundlage) and 19124 (sent by a NB, `[3]`) name it
/// (ORDRSP AHB 1.1b Kap. 4.4.6 / 4.4.3). `A17` is the Zustimmung: the NB
/// forwards the Bestellung to the MSB der Marktlokation.
pub const EBD_KONFIGURATION_BESTELLUNG_NB: &str = "E_0523";
const E_0523: Option<&'static str> = Some(EBD_KONFIGURATION_BESTELLUNG_NB);

/// `E_0523`.
pub const E_0523_CODES: &[AntwortCode] = &[
    code!(
        "A01",
        E_0523,
        Ablehnung,
        "Kostenpflichtige Konfiguration (Prüfschritt 10)"
    ),
    code!(
        "A02",
        E_0523,
        Ablehnung,
        "Marktlokation nicht in der Messtechnischen Einordnung „iMS“ und nicht vollständig mit Lastgangzählern ausgestattet (Prüfschritt 40)"
    ),
    code!(
        "A03",
        E_0523,
        Ablehnung,
        "Fristüberschreitung (Prüfschritt 50)"
    ),
    code!(
        "A04",
        E_0523,
        Ablehnung,
        "Erzeugende Marktlokationen mit iMS oder kME/RLM werden immer auf der Prognosegrundlage auf Basis von Werten bilanziert (Prüfschritt 60)"
    ),
    code!(
        "A05",
        E_0523,
        Ablehnung,
        "Zuordnungsermächtigung liegt nicht vor (Prüfschritt 70)"
    ),
    code!(
        "A06",
        E_0523,
        Ablehnung,
        "Keine Volleinspeisung, keine Prognosegrundlage auf Basis von Profilen möglich (Prüfschritt 100)"
    ),
    code!(
        "A18",
        E_0523,
        Ablehnung,
        "Die Änderung der Prognosegrundlage bei einer Marktlokation mit der Messtechnischen Einordnung „iMS“ ist nicht möglich (Prüfschritt 110)"
    ),
    code!(
        "A08",
        E_0523,
        Ablehnung,
        "Änderung zum gewünschten Termin bereits umgesetzt (Prüfschritt 130)"
    ),
    code!(
        "A10",
        E_0523,
        Ablehnung,
        "Bestellungen sind nur für verbrauchende Marktlokationen möglich (Prüfschritt 140)"
    ),
    code!(
        "A11",
        E_0523,
        Ablehnung,
        "Zählzeitdefinition zum Anwendungszeitpunkt nicht bekannt (Prüfschritt 160)"
    ),
    code!(
        "A12",
        E_0523,
        Ablehnung,
        "Zählzeit ist nicht bestellbar (Prüfschritt 170)"
    ),
    code!(
        "A13",
        E_0523,
        Ablehnung,
        "Ausgerollte Zählzeit zur Zählzeitdefinition liegt zum Anwendungszeitpunkt nicht vor (Prüfschritt 180)"
    ),
    code!(
        "A14",
        E_0523,
        Ablehnung,
        "Bestellter Zustand bereits vorhanden (Prüfschritt 190)"
    ),
    code!(
        "A15",
        E_0523,
        Ablehnung,
        "Konfiguration technisch nicht möglich (Prüfschritt 200)"
    ),
    code!(
        "A16",
        E_0523,
        Ablehnung,
        "Fristüberschreitung (Prüfschritt 210)"
    ),
    code!(
        "A99",
        E_0523,
        Ablehnung,
        "Sonstiges — das identifizierte Problem ist in der Antwort zu benennen (Prüfschritt 220)",
        bemerkung
    ),
    code!(
        "A17",
        E_0523,
        Zustimmung,
        "Bestellung wird an den MSB der Marktlokation weitergeleitet (Prüfschritt 220)"
    ),
];

/// `E_0533` „Bestellung prüfen" — the MSB am Objekt Marktlokation checks a
/// Bestellung einer Konfiguration vom LF (EBD 4.3 Kap. 6.30.3, S. 332–334).
/// ORDRSP 19132 to a LF (`[4]`) and 19124 sent by a MSB (`[10]`) name it
/// (ORDRSP AHB 1.1b Kap. 4.4.2 / 4.4.3).
pub const EBD_KONFIGURATION_BESTELLUNG_LF_MSB: &str = "E_0533";
const E_0533: Option<&'static str> = Some(EBD_KONFIGURATION_BESTELLUNG_LF_MSB);

/// `E_0533`.
pub const E_0533_CODES: &[AntwortCode] = &[
    code!(
        "A07",
        E_0533,
        Zustimmung,
        "Die Einrichtung der Konfiguration ist grundsätzlich möglich (Prüfschritt 90)"
    ),
    code!(
        "A01",
        E_0533,
        Ablehnung,
        "Die bestellte Konfiguration liegt bereits vor (Prüfschritt 10)"
    ),
    code!(
        "A08",
        E_0533,
        Ablehnung,
        "Die Vorlauffrist wurde nicht eingehalten (Prüfschritt 25)"
    ),
    code!(
        "A02",
        E_0533,
        Ablehnung,
        "Es besteht an der Lokation bereits eine Konfiguration; die Referenz der bestehenden Konfiguration ist nicht enthalten (Prüfschritt 40)"
    ),
    code!(
        "A04",
        E_0533,
        Ablehnung,
        "Angebot ist nicht mehr gültig (Prüfschritt 60)"
    ),
    code!(
        "A05",
        E_0533,
        Ablehnung,
        "Die vorhandene Gerätetechnik erlaubt die Konfiguration zum bestellten Zeitpunkt nicht (Prüfschritt 70)"
    ),
    code!(
        "A06",
        E_0533,
        Ablehnung,
        "Bestellte Konfiguration ist dem MSB nicht bekannt (Prüfschritt 80)"
    ),
    code!(
        "A99",
        E_0533,
        Ablehnung,
        "Sonstiges — das identifizierte Problem ist in der Antwort zu benennen (Prüfschritt 90)",
        bemerkung
    ),
];

/// `E_0538` „Bestellung Beendigung prüfen" — Bestellung Beendigung einer
/// Konfiguration vom NB an MSB (EBD 4.3 Kap. 6.31.1, S. 336). ORDRSP
/// 19131 to a NB (`[15]`) names it (ORDRSP AHB 1.1b Kap. 4.6).
pub const EBD_KONFIGURATION_BEENDIGUNG_NB: &str = "E_0538";
const E_0538: Option<&'static str> = Some(EBD_KONFIGURATION_BEENDIGUNG_NB);

/// `E_0538`.
pub const E_0538_CODES: &[AntwortCode] = &[
    code!(
        "A03",
        E_0538,
        Zustimmung,
        "Bestätigung der Beendigung (Prüfschritt 40)"
    ),
    code!(
        "A04",
        E_0538,
        Ablehnung,
        "Die Vorlauffrist wurde nicht eingehalten (Prüfschritt 15)"
    ),
    code!(
        "A02",
        E_0538,
        Ablehnung,
        "Es handelt sich um eine Bestellung, die nicht beendet werden kann (Prüfschritt 30)"
    ),
    code!(
        "A99",
        E_0538,
        Ablehnung,
        "Sonstiges — das identifizierte Problem ist in der Antwort zu benennen (Prüfschritt 40)",
        bemerkung
    ),
];

/// `E_0540` „Bestellung Beendigung prüfen" — Bestellung Beendigung einer
/// Konfiguration vom LF an MSB (EBD 4.3 Kap. 6.32.1, S. 338). ORDRSP
/// 19131 to a LF (`[4]`) names it (ORDRSP AHB 1.1b Kap. 4.6).
pub const EBD_KONFIGURATION_BEENDIGUNG_LF: &str = "E_0540";
const E_0540: Option<&'static str> = Some(EBD_KONFIGURATION_BEENDIGUNG_LF);

/// `E_0540`.
pub const E_0540_CODES: &[AntwortCode] = &[
    code!(
        "A03",
        E_0540,
        Zustimmung,
        "Bestätigung der Beendigung (Prüfschritt 40)"
    ),
    code!(
        "A04",
        E_0540,
        Ablehnung,
        "Die Vorlauffrist wurde nicht eingehalten (Prüfschritt 15)"
    ),
    code!(
        "A02",
        E_0540,
        Ablehnung,
        "Es handelt sich um eine Bestellung, die nicht beendet werden kann (Prüfschritt 30)"
    ),
    code!(
        "A99",
        E_0540,
        Ablehnung,
        "Sonstiges — das identifizierte Problem ist in der Antwort zu benennen (Prüfschritt 40)",
        bemerkung
    ),
];

/// `E_0552` „Reklamation prüfen" — Reklamation einer Konfiguration vom NB an MSB
/// (EBD 4.3 Kap. 6.35.1, S. 340–341). ORDRSP 19130 to a NB (`[15]`) names it (ORDRSP AHB 1.1b
/// Kap. 4.7, S. 38–39); `A04` needs `SG2 FTX+AAP` and `A06` the geplanter
/// Behebungszeitpunkt `DTM+292`.
pub const EBD_KONFIGURATION_REKLAMATION_NB: &str = "E_0552";
const E_0552: Option<&'static str> = Some(EBD_KONFIGURATION_REKLAMATION_NB);

/// `E_0552`.
pub const E_0552_CODES: &[AntwortCode] = &[
    code!(
        "A05",
        E_0552,
        Zustimmung,
        "Konfiguration wurde sofort angepasst (Prüfschritt 50)"
    ),
    code!(
        "A06",
        E_0552,
        Zustimmung,
        "Konfiguration konnte nicht sofort korrigiert werden — der geplante Behebungszeitpunkt ist anzugeben (Prüfschritt 50)"
    ),
    code!(
        "A02",
        E_0552,
        Ablehnung,
        "Wirkungszeitraum noch nicht eingetreten (Prüfschritt 20)"
    ),
    code!(
        "A03",
        E_0552,
        Ablehnung,
        "Reklamation unbegründet — bestellte Konfiguration ist eingerichtet (Prüfschritt 30)"
    ),
    code!(
        "A04",
        E_0552,
        Ablehnung,
        "Konfiguration kann trotz Bestellung nicht vorgenommen werden — das identifizierte Problem ist in der Antwort zu benennen (Prüfschritt 40)",
        bemerkung
    ),
];

/// `E_0553` „Reklamation prüfen" — Reklamation einer Konfiguration vom LF an MSB
/// (EBD 4.3 Kap. 6.36.1, S. 342–343). ORDRSP 19130 to a LF (`[4]`) names it (ORDRSP AHB 1.1b
/// Kap. 4.7, S. 38–39); `A04` needs `SG2 FTX+AAP` and `A06` the geplanter
/// Behebungszeitpunkt `DTM+292`.
pub const EBD_KONFIGURATION_REKLAMATION_LF: &str = "E_0553";
const E_0553: Option<&'static str> = Some(EBD_KONFIGURATION_REKLAMATION_LF);

/// `E_0553`.
pub const E_0553_CODES: &[AntwortCode] = &[
    code!(
        "A05",
        E_0553,
        Zustimmung,
        "Konfiguration wurde sofort angepasst (Prüfschritt 50)"
    ),
    code!(
        "A06",
        E_0553,
        Zustimmung,
        "Konfiguration konnte nicht sofort korrigiert werden — der geplante Behebungszeitpunkt ist anzugeben (Prüfschritt 50)"
    ),
    code!(
        "A02",
        E_0553,
        Ablehnung,
        "Wirkungszeitraum noch nicht eingetreten (Prüfschritt 20)"
    ),
    code!(
        "A03",
        E_0553,
        Ablehnung,
        "Reklamation unbegründet — bestellte Konfiguration ist eingerichtet (Prüfschritt 30)"
    ),
    code!(
        "A04",
        E_0553,
        Ablehnung,
        "Konfiguration kann trotz Bestellung nicht vorgenommen werden — das identifizierte Problem ist in der Antwort zu benennen (Prüfschritt 40)",
        bemerkung
    ),
];

/// `E_0554` „Reklamation prüfen" — Reklamation einer Konfiguration vom MSB
/// (EBD 4.3 Kap. 6.37.1, S. 344–345). ORDRSP 19130 to a MSB (`[14]`) names it (ORDRSP AHB 1.1b
/// Kap. 4.7, S. 38–39); `A04` needs `SG2 FTX+AAP` and `A06` the geplanter
/// Behebungszeitpunkt `DTM+292`.
pub const EBD_KONFIGURATION_REKLAMATION_MSB: &str = "E_0554";
const E_0554: Option<&'static str> = Some(EBD_KONFIGURATION_REKLAMATION_MSB);

/// `E_0554`.
pub const E_0554_CODES: &[AntwortCode] = &[
    code!(
        "A05",
        E_0554,
        Zustimmung,
        "Konfiguration wurde sofort angepasst (Prüfschritt 50)"
    ),
    code!(
        "A06",
        E_0554,
        Zustimmung,
        "Konfiguration konnte nicht sofort korrigiert werden — der geplante Behebungszeitpunkt ist anzugeben (Prüfschritt 50)"
    ),
    code!(
        "A02",
        E_0554,
        Ablehnung,
        "Wirkungszeitraum noch nicht eingetreten (Prüfschritt 20)"
    ),
    code!(
        "A03",
        E_0554,
        Ablehnung,
        "Reklamation unbegründet — bestellte Konfiguration ist eingerichtet (Prüfschritt 30)"
    ),
    code!(
        "A04",
        E_0554,
        Ablehnung,
        "Konfiguration kann trotz Bestellung nicht vorgenommen werden — das identifizierte Problem ist in der Antwort zu benennen (Prüfschritt 40)",
        bemerkung
    ),
];

/// `E_0544` „Reklamation prüfen" — Reklamation der Übersicht der Definitionen des NB vom LF an NB (EBD 4.3
/// Kap. 6.38.1, S. 346–347). The tree prints no Cluster: every code refuses the Reklamation on
/// ORDRSP 19123 (ORDRSP AHB 1.1b Kap. 4.5, S. 33–35).
pub const EBD_REKLAMATION_UEBERSICHT_NB_VOM_LF: &str = "E_0544";
const E_0544: Option<&'static str> = Some(EBD_REKLAMATION_UEBERSICHT_NB_VOM_LF);

/// `E_0544`.
pub const E_0544_CODES: &[AntwortCode] = &[
    code!(
        "A01",
        E_0544,
        Ablehnung,
        "Übersicht der Zählzeitdefinition wurde versendet (Prüfschritt 20)"
    ),
    code!(
        "A02",
        E_0544,
        Ablehnung,
        "Übersicht der Schaltzeitdefinitionen wurde versendet (Prüfschritt 40)"
    ),
    code!(
        "A03",
        E_0544,
        Ablehnung,
        "Übersicht der Leistungskurvendefinitionen wurde versendet (Prüfschritt 60)"
    ),
    code!(
        "A04",
        E_0544,
        Ablehnung,
        "Übersicht der Zählzeitdefinition ist plausibel (Prüfschritt 80)"
    ),
    code!(
        "A05",
        E_0544,
        Ablehnung,
        "Übersicht der Schaltzeitdefinitionen ist plausibel (Prüfschritt 100)"
    ),
    code!(
        "A06",
        E_0544,
        Ablehnung,
        "Übersicht der Leistungskurvendefinitionen ist plausibel (Prüfschritt 110)"
    ),
];

/// `E_0545` „Reklamation prüfen" — Reklamation der Übersicht der Definitionen des NB vom MSB an NB (EBD 4.3
/// Kap. 6.39.1, S. 348–350). The tree prints no Cluster: every code refuses the Reklamation on
/// ORDRSP 19123 (ORDRSP AHB 1.1b Kap. 4.5, S. 33–35).
pub const EBD_REKLAMATION_UEBERSICHT_NB_VOM_MSB: &str = "E_0545";
const E_0545: Option<&'static str> = Some(EBD_REKLAMATION_UEBERSICHT_NB_VOM_MSB);

/// `E_0545`.
pub const E_0545_CODES: &[AntwortCode] = &[
    code!(
        "A01",
        E_0545,
        Ablehnung,
        "Übersicht der Zählzeitdefinition wurde versendet (Prüfschritt 20)"
    ),
    code!(
        "A02",
        E_0545,
        Ablehnung,
        "Übersicht der Schaltzeitdefinitionen wurde versendet (Prüfschritt 40)"
    ),
    code!(
        "A03",
        E_0545,
        Ablehnung,
        "Übersicht der Leistungskurvendefinitionen wurde versendet (Prüfschritt 60)"
    ),
    code!(
        "A04",
        E_0545,
        Ablehnung,
        "Übersicht der Zählzeitdefinition ist plausibel (Prüfschritt 80)"
    ),
    code!(
        "A05",
        E_0545,
        Ablehnung,
        "Übersicht der Schaltzeitdefinitionen ist plausibel (Prüfschritt 100)"
    ),
    code!(
        "A06",
        E_0545,
        Ablehnung,
        "Übersicht der Leistungskurvendefinitionen ist plausibel (Prüfschritt 110)"
    ),
];

/// `E_0546` „Reklamation prüfen" — Reklamation der Übersicht der Definitionen des LF vom NB an LF (EBD 4.3
/// Kap. 6.40.1, S. 351–352). The tree prints no Cluster: every code refuses the Reklamation on
/// ORDRSP 19123 (ORDRSP AHB 1.1b Kap. 4.5, S. 33–35).
pub const EBD_REKLAMATION_UEBERSICHT_LF_VOM_NB: &str = "E_0546";
const E_0546: Option<&'static str> = Some(EBD_REKLAMATION_UEBERSICHT_LF_VOM_NB);

/// `E_0546`.
pub const E_0546_CODES: &[AntwortCode] = &[
    code!(
        "A02",
        E_0546,
        Ablehnung,
        "Übersicht der Schaltzeitdefinitionen wurde versendet (Prüfschritt 40)"
    ),
    code!(
        "A03",
        E_0546,
        Ablehnung,
        "Übersicht der Leistungskurvendefinitionen wurde versendet (Prüfschritt 60)"
    ),
    code!(
        "A05",
        E_0546,
        Ablehnung,
        "Übersicht der Schaltzeitdefinitionen ist plausibel (Prüfschritt 100)"
    ),
    code!(
        "A06",
        E_0546,
        Ablehnung,
        "Übersicht der Leistungskurvendefinitionen ist plausibel (Prüfschritt 110)"
    ),
];

/// `E_0547` „Reklamation prüfen" — Reklamation der Übersicht der Definitionen des LF vom MSB an LF (EBD 4.3
/// Kap. 6.41.1, S. 353–354). The tree prints no Cluster: every code refuses the Reklamation on
/// ORDRSP 19123 (ORDRSP AHB 1.1b Kap. 4.5, S. 33–35).
pub const EBD_REKLAMATION_UEBERSICHT_LF_VOM_MSB: &str = "E_0547";
const E_0547: Option<&'static str> = Some(EBD_REKLAMATION_UEBERSICHT_LF_VOM_MSB);

/// `E_0547`.
pub const E_0547_CODES: &[AntwortCode] = &[
    code!(
        "A01",
        E_0547,
        Ablehnung,
        "Übersicht der Zählzeitdefinition wurde versendet (Prüfschritt 20)"
    ),
    code!(
        "A02",
        E_0547,
        Ablehnung,
        "Übersicht der Schaltzeitdefinitionen wurde versendet (Prüfschritt 40)"
    ),
    code!(
        "A03",
        E_0547,
        Ablehnung,
        "Übersicht der Leistungskurvendefinitionen wurde versendet (Prüfschritt 60)"
    ),
    code!(
        "A04",
        E_0547,
        Ablehnung,
        "Übersicht der Zählzeitdefinition ist plausibel (Prüfschritt 80)"
    ),
    code!(
        "A05",
        E_0547,
        Ablehnung,
        "Übersicht der Schaltzeitdefinitionen ist plausibel (Prüfschritt 100)"
    ),
    code!(
        "A06",
        E_0547,
        Ablehnung,
        "Übersicht der Leistungskurvendefinitionen ist plausibel (Prüfschritt 110)"
    ),
];

/// `E_0548` „Reklamation prüfen" — Reklamation einer Definition des NB vom LF an NB (EBD 4.3
/// Kap. 6.42.1, S. 355–358). The tree prints no Cluster: every code refuses the Reklamation on
/// ORDRSP 19123 (ORDRSP AHB 1.1b Kap. 4.5, S. 33–35).
pub const EBD_REKLAMATION_DEFINITION_NB_VOM_LF: &str = "E_0548";
const E_0548: Option<&'static str> = Some(EBD_REKLAMATION_DEFINITION_NB_VOM_LF);

/// `E_0548`.
pub const E_0548_CODES: &[AntwortCode] = &[
    code!(
        "A01",
        E_0548,
        Ablehnung,
        "Code der Zählzeitdefinition wird nicht verwendet (Prüfschritt 20)"
    ),
    code!(
        "A02",
        E_0548,
        Ablehnung,
        "Ausgerollte Zählzeitdefinition wurde versendet (Prüfschritt 30)"
    ),
    code!(
        "A03",
        E_0548,
        Ablehnung,
        "Es wurde bereits eine ausgerollte Zählzeitdefinition mit einer höheren Version versendet (Prüfschritt 50)"
    ),
    code!(
        "A04",
        E_0548,
        Ablehnung,
        "Ausgerollte Zählzeitdefinition ist plausibel (Prüfschritt 60)"
    ),
    code!(
        "A05",
        E_0548,
        Ablehnung,
        "Code der Schaltzeitdefinition wird nicht verwendet (Prüfschritt 80)"
    ),
    code!(
        "A06",
        E_0548,
        Ablehnung,
        "Ausgerollte Schaltzeitdefinition wurde versendet (Prüfschritt 90)"
    ),
    code!(
        "A07",
        E_0548,
        Ablehnung,
        "Es wurde bereits eine ausgerollte Schaltzeitdefinition mit einer höheren Version versendet (Prüfschritt 110)"
    ),
    code!(
        "A08",
        E_0548,
        Ablehnung,
        "Ausgerollte Schaltzeitdefinition ist plausibel (Prüfschritt 120)"
    ),
    code!(
        "A09",
        E_0548,
        Ablehnung,
        "Code der Leistungskurvendefinition wird nicht verwendet (Prüfschritt 140)"
    ),
    code!(
        "A10",
        E_0548,
        Ablehnung,
        "Ausgerollte Leistungskurvendefinition wurde versendet (Prüfschritt 150)"
    ),
    code!(
        "A11",
        E_0548,
        Ablehnung,
        "Es wurde bereits eine ausgerollte Leistungskurvendefinition mit einer höheren Version versendet (Prüfschritt 170)"
    ),
    code!(
        "A12",
        E_0548,
        Ablehnung,
        "Ausgerollte Leistungskurvendefinition ist plausibel (Prüfschritt 180)"
    ),
    code!(
        "A99",
        E_0548,
        Ablehnung,
        "Sonstiges — das identifizierte Problem ist in der Antwort zu benennen (Prüfschritt 200)",
        bemerkung
    ),
];

/// `E_0549` „Reklamation prüfen" — Reklamation einer Definition des NB vom MSB an NB (EBD 4.3
/// Kap. 6.43.1, S. 359–362). The tree prints no Cluster: every code refuses the Reklamation on
/// ORDRSP 19123 (ORDRSP AHB 1.1b Kap. 4.5, S. 33–35).
pub const EBD_REKLAMATION_DEFINITION_NB_VOM_MSB: &str = "E_0549";
const E_0549: Option<&'static str> = Some(EBD_REKLAMATION_DEFINITION_NB_VOM_MSB);

/// `E_0549`.
pub const E_0549_CODES: &[AntwortCode] = &[
    code!(
        "A01",
        E_0549,
        Ablehnung,
        "Code der Zählzeitdefinition wird nicht verwendet (Prüfschritt 20)"
    ),
    code!(
        "A02",
        E_0549,
        Ablehnung,
        "Ausgerollte Zählzeitdefinition wurde versendet (Prüfschritt 30)"
    ),
    code!(
        "A03",
        E_0549,
        Ablehnung,
        "Es wurde bereits eine ausgerollte Zählzeitdefinition mit einer höheren Version versendet (Prüfschritt 50)"
    ),
    code!(
        "A04",
        E_0549,
        Ablehnung,
        "Ausgerollte Zählzeitdefinition ist plausibel (Prüfschritt 60)"
    ),
    code!(
        "A05",
        E_0549,
        Ablehnung,
        "Code der Schaltzeitdefinition wird nicht verwendet (Prüfschritt 80)"
    ),
    code!(
        "A06",
        E_0549,
        Ablehnung,
        "Ausgerollte Schaltzeitdefinition wurde versendet (Prüfschritt 90)"
    ),
    code!(
        "A07",
        E_0549,
        Ablehnung,
        "Es wurde bereits eine ausgerollte Schaltzeitdefinition mit einer höheren Version versendet (Prüfschritt 110)"
    ),
    code!(
        "A08",
        E_0549,
        Ablehnung,
        "Ausgerollte Schaltzeitdefinition ist plausibel (Prüfschritt 120)"
    ),
    code!(
        "A09",
        E_0549,
        Ablehnung,
        "Code der Leistungskurvendefinition wird nicht verwendet (Prüfschritt 140)"
    ),
    code!(
        "A10",
        E_0549,
        Ablehnung,
        "Ausgerollte Leistungskurvendefinition wurde versendet (Prüfschritt 150)"
    ),
    code!(
        "A11",
        E_0549,
        Ablehnung,
        "Es wurde bereits eine ausgerollte Leistungskurvendefinition mit einer höheren Version versendet (Prüfschritt 170)"
    ),
    code!(
        "A12",
        E_0549,
        Ablehnung,
        "Ausgerollte Leistungskurvendefinition ist plausibel (Prüfschritt 180)"
    ),
    code!(
        "A99",
        E_0549,
        Ablehnung,
        "Sonstiges — das identifizierte Problem ist in der Antwort zu benennen (Prüfschritt 200)",
        bemerkung
    ),
];

/// `E_0550` „Reklamation prüfen" — Reklamation einer Definition des LF vom NB an LF (EBD 4.3
/// Kap. 6.44.1, S. 363–365). The tree prints no Cluster: every code refuses the Reklamation on
/// ORDRSP 19123 (ORDRSP AHB 1.1b Kap. 4.5, S. 33–35).
pub const EBD_REKLAMATION_DEFINITION_LF_VOM_NB: &str = "E_0550";
const E_0550: Option<&'static str> = Some(EBD_REKLAMATION_DEFINITION_LF_VOM_NB);

/// `E_0550`.
pub const E_0550_CODES: &[AntwortCode] = &[
    code!(
        "A01",
        E_0550,
        Ablehnung,
        "Code der Schaltzeitdefinition wird nicht verwendet (Prüfschritt 30)"
    ),
    code!(
        "A02",
        E_0550,
        Ablehnung,
        "Ausgerollte Schaltzeitdefinition wurde versendet (Prüfschritt 40)"
    ),
    code!(
        "A03",
        E_0550,
        Ablehnung,
        "Es wurde bereits eine ausgerollte Schaltzeitdefinition mit einer höheren Version versendet (Prüfschritt 60)"
    ),
    code!(
        "A04",
        E_0550,
        Ablehnung,
        "Ausgerollte Schaltzeitdefinition ist plausibel (Prüfschritt 70)"
    ),
    code!(
        "A05",
        E_0550,
        Ablehnung,
        "Code der Leistungskurvendefinition wird nicht verwendet (Prüfschritt 120)"
    ),
    code!(
        "A06",
        E_0550,
        Ablehnung,
        "Ausgerollte Leistungskurvendefinition wurde versendet (Prüfschritt 130)"
    ),
    code!(
        "A07",
        E_0550,
        Ablehnung,
        "Es wurde bereits eine ausgerollte Leistungskurvendefinition mit einer höheren Version versendet (Prüfschritt 150)"
    ),
    code!(
        "A08",
        E_0550,
        Ablehnung,
        "Ausgerollte Leistungskurvendefinition ist plausibel (Prüfschritt 160)"
    ),
    code!(
        "A99",
        E_0550,
        Ablehnung,
        "Sonstiges — das identifizierte Problem ist in der Antwort zu benennen (Prüfschritt 200)",
        bemerkung
    ),
];

/// `E_0551` „Reklamation prüfen" — Reklamation einer Definition des LF vom MSB an LF (EBD 4.3
/// Kap. 6.45.1, S. 366–369). The tree prints no Cluster: every code refuses the Reklamation on
/// ORDRSP 19123 (ORDRSP AHB 1.1b Kap. 4.5, S. 33–35).
pub const EBD_REKLAMATION_DEFINITION_LF_VOM_MSB: &str = "E_0551";
const E_0551: Option<&'static str> = Some(EBD_REKLAMATION_DEFINITION_LF_VOM_MSB);

/// `E_0551`.
pub const E_0551_CODES: &[AntwortCode] = &[
    code!(
        "A01",
        E_0551,
        Ablehnung,
        "Code der Zählzeitdefinition wird nicht verwendet (Prüfschritt 20)"
    ),
    code!(
        "A02",
        E_0551,
        Ablehnung,
        "Ausgerollte Zählzeitdefinition wurde versendet (Prüfschritt 30)"
    ),
    code!(
        "A03",
        E_0551,
        Ablehnung,
        "Es wurde bereits eine ausgerollte Zählzeitdefinition mit einer höheren Version versendet (Prüfschritt 50)"
    ),
    code!(
        "A04",
        E_0551,
        Ablehnung,
        "Ausgerollte Zählzeitdefinition ist plausibel (Prüfschritt 60)"
    ),
    code!(
        "A05",
        E_0551,
        Ablehnung,
        "Code der Schaltzeitdefinition wird nicht verwendet (Prüfschritt 80)"
    ),
    code!(
        "A06",
        E_0551,
        Ablehnung,
        "Ausgerollte Schaltzeitdefinition wurde versendet (Prüfschritt 90)"
    ),
    code!(
        "A07",
        E_0551,
        Ablehnung,
        "Es wurde bereits eine ausgerollte Schaltzeitdefinition mit einer höheren Version versendet (Prüfschritt 110)"
    ),
    code!(
        "A08",
        E_0551,
        Ablehnung,
        "Ausgerollte Schaltzeitdefinition ist plausibel (Prüfschritt 120)"
    ),
    code!(
        "A09",
        E_0551,
        Ablehnung,
        "Code der Leistungskurvendefinition wird nicht verwendet (Prüfschritt 140)"
    ),
    code!(
        "A10",
        E_0551,
        Ablehnung,
        "Ausgerollte Leistungskurvendefinition wurde versendet (Prüfschritt 150)"
    ),
    code!(
        "A11",
        E_0551,
        Ablehnung,
        "Es wurde bereits eine ausgerollte Leistungskurvendefinition mit einer höheren Version versendet (Prüfschritt 170)"
    ),
    code!(
        "A12",
        E_0551,
        Ablehnung,
        "Ausgerollte Leistungskurvendefinition ist plausibel (Prüfschritt 180)"
    ),
    code!(
        "A99",
        E_0551,
        Ablehnung,
        "Sonstiges — das identifizierte Problem ist in der Antwort zu benennen (Prüfschritt 200)",
        bemerkung
    ),
];

// ── E_0803 / G_0001 — Abonnement der Allokationsliste Gas (17110 → 19110) ───

/// `E_0803` — „Abonnement prüfen", the GNB's check of an Anforderung der
/// marktlokationsscharfen Allokationsliste Gas, published through Codeliste
/// `G_0001` „ORDRSP Abl. der Anforderung" (EBD 4.3 Kap. 11.1.1, S. 696); ORDRSP
/// 19110 names `G_0001` (ORDRSP AHB 1.1b Kap. 4.2, S. 15).
pub const EBD_ABONNEMENT_ALLOKATIONSLISTE: &str = "E_0803";
const E_0803: Option<&'static str> = Some(EBD_ABONNEMENT_ALLOKATIONSLISTE);

/// `E_0803` / `G_0001`.
pub const E_0803_CODES: &[AntwortCode] = &[code!(
    "Z34",
    E_0803,
    Ablehnung,
    "Ablehnung wg. Fristüberschreitung"
)];

// ── Lookup ───────────────────────────────────────────────────────────────────

// ── WiM Strom (Messstellenbetrieb) ────────────────────────────────────────────
//
// Source: Entscheidungsbaum-Diagramme und Codelisten 4.3, Kap. 8 „WiM Strom".
//
// None of these alphabets overlaps the GPKE ones, and two of them reuse GPKE
// spellings for unrelated meanings: `A01`/`A02` are „Frist nicht eingehalten"
// and „Änderung kann durchgeführt werden" in the Messlokationsänderung trees,
// where in `E_0607` they are „Marktlokation nicht identifizierbar" and
// „Vorlauffrist nicht eingehalten". Resolve through [`lookup`], never by code.

/// `E_0200` — Kündigung Messstellenbetrieb prüfen. Prüfende Rolle: **MSBA**.
pub const EBD_KUENDIGUNG_MSB: &str = "E_0200";
const E_0200: Option<&'static str> = Some(EBD_KUENDIGUNG_MSB);

/// `E_0200` — the MSBA's answer to a Kündigung des Messstellenbetriebsvertrags.
///
/// `Z34` and `Z29` are the two outcomes WiM Teil 1 Kap. 2.2.3 („Antwort MSBA
/// bei Kündigung eines bereits wirksam gekündigten Vertrages") resolves to, and
/// `Z12` is the answer to a fixed Kündigungstermin the contract cannot honour —
/// it must carry the nächstmöglicher Kündigungszeitpunkt in `SG4 DTM`.
pub const E_0200_CODES: &[AntwortCode] = &[
    code!("E15", E_0200, Zustimmung, "Zustimmung ohne Korrekturen"),
    code!(
        "Z01",
        E_0200,
        Zustimmung,
        "Zustimmung mit Terminänderung (nur wenn SG4 DTM+471 „Ende zum nächstmöglichen Termin\" vorhanden)"
    ),
    code!(
        "Z44",
        E_0200,
        Zustimmung,
        "Zustimmung mit Korrektur von nicht bilanzierungsrelevanten Daten"
    ),
    code!("E11", E_0200, Ablehnung, "Ablehnung (Messproblem)"),
    code!(
        "Z12",
        E_0200,
        Ablehnung,
        "Ablehnung Vertragsbindung — der nächstmögliche Kündigungszeitpunkt ist in SG4 DTM mitzugeben"
    ),
    code!(
        "Z29",
        E_0200,
        Ablehnung,
        "Ablehnung (kein Vertragsverhältnis mehr vorhanden)"
    ),
    code!("Z34", E_0200, Ablehnung, "Ablehnung (Mehrfachkündigung)"),
    code!(
        "ZC9",
        E_0200,
        Ablehnung,
        "Ablehnung (keine Zuordnung möglich)"
    ),
];

/// `E_0201` — Anmeldung Messstellenbetrieb prüfen. Prüfende Rolle: **NB**.
pub const EBD_ANMELDUNG_MSB: &str = "E_0201";
const E_0201: Option<&'static str> = Some(EBD_ANMELDUNG_MSB);

/// `E_0201` — the NB's answer to an Anmeldung des Messstellenbetriebs.
///
/// `E17` is the Mindestvorlaufzeit of WiM Teil 1 Kap. 2.3.2 Nr. 1 (15 Werktage,
/// 7 bei erstmaliger Einrichtung) — the check Prozessschritt 2 requires and
/// [`mako_fristen::vorlauf`] computes. `ZB6` is the missing Versicherung über
/// die Beauftragung durch den Anschlussnutzer.
///
/// The tree publishes **no code for an unknown Marktpartner**. An MSB missing
/// from the Verzeichnisdienst is not an Ablehnungsgrund here, so that case must
/// escalate rather than resolve to a rejection.
pub const E_0201_CODES: &[AntwortCode] = &[
    code!("E15", E_0201, Zustimmung, "Zustimmung ohne Korrekturen"),
    code!(
        "Z01",
        E_0201,
        Zustimmung,
        "Zustimmung mit Terminänderung (nur wenn SG4 STS+7++E02 „Einzug in eine Neuanlage\" vorhanden)"
    ),
    code!(
        "Z44",
        E_0201,
        Zustimmung,
        "Zustimmung mit Korrektur von nicht bilanzierungsrelevanten Daten"
    ),
    code!("E11", E_0201, Ablehnung, "Ablehnung (Messproblem)"),
    code!(
        "E17",
        E_0201,
        Ablehnung,
        "Ablehnung wg. Fristüberschreitung — die Mindestvorlaufzeit ist nicht eingehalten"
    ),
    code!(
        "Z09",
        E_0201,
        Ablehnung,
        "Ablehnung (Transaktionsgrund unplausibel)"
    ),
    code!(
        "Z29",
        E_0201,
        Ablehnung,
        "Ablehnung (kein Vertragsverhältnis mehr vorhanden)"
    ),
    code!("ZB6", E_0201, Ablehnung, "Erforderliche Versicherung fehlt"),
    code!(
        "ZC9",
        E_0201,
        Ablehnung,
        "Ablehnung (keine Zuordnung möglich)"
    ),
];

/// `E_0202` — Abmeldung Messstellenbetrieb prüfen. Prüfende Rolle: **NB**.
pub const EBD_ABMELDUNG_MSB: &str = "E_0202";
const E_0202: Option<&'static str> = Some(EBD_ABMELDUNG_MSB);

/// `E_0202` — the NB's answer to an Ende Messstellenbetrieb.
///
/// The narrowest tree of the four, and deliberately so: it has **no `ZC9`**, so
/// the NB may not refuse an Abmeldung for „keine Zuordnung möglich", and no
/// `E11`. A Zuordnungsende that undershoots the 20-Werktage Mindestvorlauffrist
/// is not refused either — Kap. 2.4.2 Nr. 2 has the NB *move* it to the
/// nächstmögliches Zuordnungsende and confirm with `Z01`.
pub const E_0202_CODES: &[AntwortCode] = &[
    code!("E15", E_0202, Zustimmung, "Zustimmung ohne Korrekturen"),
    code!(
        "Z01",
        E_0202,
        Zustimmung,
        "Zustimmung mit Terminänderung — das vom NB festgesetzte nächstmögliche Zuordnungsende"
    ),
    code!(
        "E17",
        E_0202,
        Ablehnung,
        "Ablehnung wg. Fristüberschreitung (nur bei Transaktionsgrund ZG9/ZH1/ZH2, Aufhebung einer zukünftigen Zuordnung)"
    ),
    code!(
        "Z09",
        E_0202,
        Ablehnung,
        "Ablehnung (Transaktionsgrund unplausibel)"
    ),
];

/// `E_0240` — Verpflichtungsanfrage prüfen. Prüfende Rolle: **gMSB**.
pub const EBD_VERPFLICHTUNGSANFRAGE: &str = "E_0240";
const E_0240: Option<&'static str> = Some(EBD_VERPFLICHTUNGSANFRAGE);

/// `E_0240` — the grundzuständiger MSB's answer to the NB's Verpflichtungsanfrage.
///
/// `Z07` „Keine Berechtigung" is published here and in no other MSB-Wechsel
/// tree: only this one lets the answering party say the sender was not entitled
/// to ask at all.
pub const E_0240_CODES: &[AntwortCode] = &[
    code!("E15", E_0240, Zustimmung, "Zustimmung ohne Korrekturen"),
    code!(
        "Z01",
        E_0240,
        Zustimmung,
        "Zustimmung mit Terminänderung (nur wenn SG4 STS+7++E02 „Einzug in eine Neuanlage\" vorhanden)"
    ),
    code!(
        "Z44",
        E_0240,
        Zustimmung,
        "Zustimmung mit Korrektur von nicht bilanzierungsrelevanten Daten"
    ),
    code!(
        "E17",
        E_0240,
        Ablehnung,
        "Ablehnung wg. Fristüberschreitung"
    ),
    code!("Z07", E_0240, Ablehnung, "Ablehnung (Keine Berechtigung)"),
    code!(
        "Z09",
        E_0240,
        Ablehnung,
        "Ablehnung (Transaktionsgrund unplausibel)"
    ),
    code!("ZB6", E_0240, Ablehnung, "Erforderliche Versicherung fehlt"),
];

/// `E_0203` — Weiterverpflichtung prüfen. Prüfende Rolle: **MSBA** (ORDRSP).
pub const EBD_WEITERVERPFLICHTUNG: &str = "E_0203";
const E_0203: Option<&'static str> = Some(EBD_WEITERVERPFLICHTUNG);

/// `E_0203` — the outgoing MSB's answer to the NB's Weiterverpflichtung.
///
/// The NB may keep the abmeldender MSB on the Messlokation for at most three
/// months on an Anschlussnutzerwechsel and one month otherwise (WiM Teil 1
/// Kap. 2.4.2 Nr. 4). `Z14` is how the MSBA answers a demand that overshoots
/// that window on the *first* ORDERS — it confirms and states the corrected
/// Abmeldetermin in `DTM` DE 2380. `Z22` refuses, and only on a *further*
/// ORDERS after the maximum has already been reached.
pub const E_0203_CODES: &[AntwortCode] = &[
    code!("Z13", E_0203, Zustimmung, "Zustimmung ohne Korrekturen"),
    code!(
        "Z14",
        E_0203,
        Zustimmung,
        "Zustimmung mit Terminänderung — der korrigierte Abmeldetermin ist im DTM DE 2380 anzugeben"
    ),
    code!(
        "Z22",
        E_0203,
        Ablehnung,
        "Ablehnung wegen Überschreiten des Weiterverpflichtungszeitraums"
    ),
];

/// `E_0204` — Anzeige Gerätewechselabsicht prüfen. Prüfende Rolle: **MSBA**.
pub const EBD_GERAETEWECHSELABSICHT: &str = "E_0204";
const E_0204: Option<&'static str> = Some(EBD_GERAETEWECHSELABSICHT);

/// `E_0204` — the outgoing MSB's answer to the incoming MSB's
/// Gerätewechselabsicht.
///
/// **The cluster is the Codeliste axis, not the refusal axis.** `ZB4`
/// „Eigenausbau wird erfolgen" (`S_0065`) — the MSBA removes its own devices —
/// and `ZB5` „Kein Eigenausbau des MSBA" (`S_0066`), where the MSBN does, both
/// let the Gerätewechsel go ahead and both ride the Bestätigung 19015 (ORDRSP
/// AHB 1.1b Kap. 4.10, S. 46, Bedingung `[38]`). Reading `ZB5` as a refusal
/// aborts a Gerätewechsel the counterparty has just agreed to carry out.
///
/// `E17` and `Z07` are the genuine refusals: they ride the Ablehnung 19016
/// (Bedingung `[39]`), and the Codeliste marks both Kann.
pub const E_0204_CODES: &[AntwortCode] = &[
    code!("ZB4", E_0204, Zustimmung, "Eigenausbau wird erfolgen"),
    code!("ZB5", E_0204, Ablehnung, "Kein Eigenausbau des MSBA"),
    code!(
        "E17",
        E_0204,
        Ablehnung,
        "Ablehnung wg. Fristüberschreitung — die Antwort ist spätestens am 2. WT vor dem Gerätewechseltermin fällig"
    ),
    code!("Z07", E_0204, Ablehnung, "Ablehnung (Keine Berechtigung)"),
];

/// `E_0247` — Bestellung (Geräteübernahme) prüfen. Prüfende Rolle: **MSBA**.
pub const EBD_BESTELLUNG_GERAETEUEBERNAHME: &str = "E_0247";
const E_0247: Option<&'static str> = Some(EBD_BESTELLUNG_GERAETEUEBERNAHME);

/// `E_0247` — the outgoing MSB's answer to a Geräteübernahme Bestellung.
///
/// `5` is a bare numeric code, not a truncation: the ORDRSP Codeliste uses the
/// plain EDIFACT DE 4465 value for „Preis / Rechenregel falsch".
pub const E_0247_CODES: &[AntwortCode] = &[
    code!("Z13", E_0247, Zustimmung, "Zustimmung ohne Korrekturen"),
    code!("5", E_0247, Ablehnung, "Preis / Rechenregel falsch"),
    code!(
        "Z32",
        E_0247,
        Ablehnung,
        "Ablehnung Bestellumfang übersteigt Angebotsumfang"
    ),
];

/// `E_0218` — Berechnungsformel prüfen; prüfende Rolle MSB (EBD 4.3 Kap.
/// 8.17.1, S. 608–610).
pub const EBD_BERECHNUNGSFORMEL: &str = "E_0218";
const E_0218: Option<&'static str> = Some(EBD_BERECHNUNGSFORMEL);

/// `E_0218` — the MSB's Antwort auf Berechnungsformel (UTILTS 25010), one code
/// per Verwendungszeitraum: „Alle in den Zeiträumen gefundene Fehler sind,
/// unter Nennung der jeweiligen Zeitraum-ID, zu nennen."
pub const E_0218_CODES: &[AntwortCode] = &[
    code!(
        "A13",
        E_0218,
        Ablehnung,
        "Für den Verwendungszeitraum mit dem Status „keine Daten“ werden Daten erwartet. (Prüfschritt 18)"
    ),
    code!(
        "A09",
        E_0218,
        Zustimmung,
        "Berechnungsformel muss bilateral ausgetauscht werden. (Prüfschritt 20)"
    ),
    code!(
        "A10",
        E_0218,
        Ablehnung,
        "Der Lokation ist nicht genau eine Messlokation zugeordnet (Prüfschritt 40)"
    ),
    code!(
        "A11",
        E_0218,
        Zustimmung,
        "Energiemenge der Lokation ist mit der Energiemenge der Messlokation identisch (Prüfschritt 40)"
    ),
    code!(
        "A02",
        E_0218,
        Ablehnung,
        "Zeitraum der Berechnungsformel unplausibel. (Prüfschritt 60)"
    ),
    code!(
        "A04",
        E_0218,
        Ablehnung,
        "Es sind zu viele Messlokationen in der Berechnungsformel für diesen Zeitraum vorhanden. (Prüfschritt 70)"
    ),
    code!(
        "A05",
        E_0218,
        Ablehnung,
        "Es fehlen Messlokationen in der Berechnungsformel. (Prüfschritt 80)"
    ),
    code!(
        "A06",
        E_0218,
        Ablehnung,
        "ID der Messlokationen stimmen für den Zeitraum nicht überein (Prüfschritt 90)"
    ),
    code!(
        "A07",
        E_0218,
        Ablehnung,
        "Die Flussrichtung mindestens einer Messlokation ist nicht korrekt angegeben. (Prüfschritt 100)"
    ),
    code!("A12", E_0218, Zustimmung, "Zustimmung (Prüfschritt 110)"),
    code!("A99", E_0218, Ablehnung, "Sonstiges (Prüfschritt 110)"),
];

/// `E_0249` — Beauftragung zur Messlokationsänderung prüfen, **vom NB**.
pub const EBD_MESSLOKATIONSAENDERUNG_NB: &str = "E_0249";
const E_0249: Option<&'static str> = Some(EBD_MESSLOKATIONSAENDERUNG_NB);

/// `E_0249` — the MSB's answer to an NB-initiated Messlokationsänderung.
///
/// One Prüfschritt: „Liegt das gewünschte Änderungsdatum mindestens 20 WT nach
/// dem Nachrichteneingangsdatum?" `A01` is that Frist and `A02` the Zustimmung,
/// and neither means what the same spelling means in any GPKE tree.
pub const E_0249_CODES: &[AntwortCode] = &[
    code!(
        "A02",
        E_0249,
        Zustimmung,
        "Änderung kann durchgeführt werden (Prüfschritt 1)"
    ),
    code!(
        "A01",
        E_0249,
        Ablehnung,
        "Frist nicht eingehalten — das Änderungsdatum liegt weniger als 20 WT nach dem Nachrichteneingang (Prüfschritt 1)"
    ),
];

/// `E_0250` — Beauftragung zur Messlokationsänderung prüfen, **vom LF**.
pub const EBD_MESSLOKATIONSAENDERUNG_LF: &str = "E_0250";
const E_0250: Option<&'static str> = Some(EBD_MESSLOKATIONSAENDERUNG_LF);

/// `E_0250` — the MSB's answer to an LF-initiated Messlokationsänderung.
///
/// The LF variant adds the Vollmacht Prüfschritte (20, 30) the NB variant has
/// no need for, on the **same answer PIDs** 19005/19006. Two trees, one PID
/// pair — which is why a code must be resolved against the tree the *sender's*
/// Marktrolle selects and never against the answer PID.
pub const E_0250_CODES: &[AntwortCode] = &[
    code!(
        "A02",
        E_0250,
        Zustimmung,
        "Änderung kann durchgeführt werden (Prüfschritt 40)"
    ),
    code!(
        "A03",
        E_0250,
        Ablehnung,
        "Vollmacht des Letztverbrauchers bzw. Erzeugers liegt nicht vor (Prüfschritt 20)"
    ),
    code!(
        "A04",
        E_0250,
        Ablehnung,
        "Vollmacht ist nicht plausibel und gültig (Prüfschritt 30)"
    ),
    code!(
        "A01",
        E_0250,
        Ablehnung,
        "Frist nicht eingehalten — das Änderungsdatum liegt weniger als 20 WT nach dem Nachrichteneingang (Prüfschritt 40)"
    ),
];

// ── Abrechnung der Leistungen des Preisblatts B des MSB ──────────────────────
//
// BDEW *AWH Prozesse zur Änderung der Technik an Lokationen*, EBD 4.3 Kap. 9.3
// (MSB ↔ LF) and 9.4 (MSB ↔ NB). What the MSB bills here is not the
// Messstellenbetrieb but the one-off Leistung the counterparty ordered through
// the REQOTE 35005 / ORDERS 17011 round — and it rides the **same**
// Prüfidentifikator 31009 as the Messstellenbetriebsrechnung.
//
// Both chapters publish the identical tree under different numbers, because a
// code is resolved against the tree the answer names and the two answers come
// from different Marktrollen. `E_0270`/`E_0273` are the first round,
// `E_0276`/`E_0277` the round after a COMDIS 29001, `E_0271`/`E_0274` the MSB's
// check of the refusal, and `E_0272`/`E_0275` the Storno.
//
// The alphabet is the ESA invoice tree's (`E_0264`/`E_0266`) plus **`A08`** —
// „Es liegt kein gültiges Preisblatt vor". That is the whole difference in
// substance: an ESA has no Preisblatt (its prices come from the accepted QUOTES
// 15003), while a Preisblatt-B invoice is checked against the PRICAT 27002 the
// MSB transmitted, where the sheet is called „Preisblatt Technik".

/// The Artikel-ID an MSB bills when it could **not** perform the ordered
/// Leistung — `E_0270`/`E_0273` Prüfschritte 300/310.
///
/// A position carrying it is not a defect: the AWH bills the failed attempt.
/// Any other Artikel-ID must come from the confirmed Bestellung.
pub const ARTIKEL_ID_SCHEITERN: &str = "9991000003030-01";

/// `E_0270` — Rechnung einer Leistung des Preisblatts B prüfen, MSB → **LF**.
/// Prüfende Rolle: **LF**.
pub const EBD_PREISBLATT_B_RECHNUNG_LF: &str = "E_0270";
const E_0270: Option<&'static str> = Some(EBD_PREISBLATT_B_RECHNUNG_LF);

/// `E_0273` — dieselbe Prüfung, MSB → **NB**. Prüfende Rolle: **NB**.
pub const EBD_PREISBLATT_B_RECHNUNG_NB: &str = "E_0273";
const E_0273: Option<&'static str> = Some(EBD_PREISBLATT_B_RECHNUNG_NB);

/// `E_0276` — erneute Prüfung nach einem COMDIS 29001, MSB → **LF**.
pub const EBD_PREISBLATT_B_RECHNUNG_ERNEUT_LF: &str = "E_0276";
const E_0276: Option<&'static str> = Some(EBD_PREISBLATT_B_RECHNUNG_ERNEUT_LF);

/// `E_0277` — erneute Prüfung nach einem COMDIS 29001, MSB → **NB**.
pub const EBD_PREISBLATT_B_RECHNUNG_ERNEUT_NB: &str = "E_0277";
const E_0277: Option<&'static str> = Some(EBD_PREISBLATT_B_RECHNUNG_ERNEUT_NB);

/// `E_0271` — Nicht-Zahlungsavis prüfen, MSB ↔ LF. Prüfende Rolle: **MSB**.
pub const EBD_PREISBLATT_B_NICHT_ZAHLUNGSAVIS_LF: &str = "E_0271";
const E_0271: Option<&'static str> = Some(EBD_PREISBLATT_B_NICHT_ZAHLUNGSAVIS_LF);

/// `E_0274` — Nicht-Zahlungsavis prüfen, MSB ↔ NB. Prüfende Rolle: **MSB**.
pub const EBD_PREISBLATT_B_NICHT_ZAHLUNGSAVIS_NB: &str = "E_0274";
const E_0274: Option<&'static str> = Some(EBD_PREISBLATT_B_NICHT_ZAHLUNGSAVIS_NB);

/// `E_0272` — prüfen, ob eine Antwort auf die Stornierung nötig ist, MSB ↔ LF.
pub const EBD_PREISBLATT_B_STORNO_LF: &str = "E_0272";
const E_0272: Option<&'static str> = Some(EBD_PREISBLATT_B_STORNO_LF);

/// `E_0275` — prüfen, ob eine Antwort auf die Stornierung nötig ist, MSB ↔ NB.
pub const EBD_PREISBLATT_B_STORNO_NB: &str = "E_0275";
const E_0275: Option<&'static str> = Some(EBD_PREISBLATT_B_STORNO_NB);

/// `E_0270` — the LF's 24 grounds for refusing a Preisblatt-B invoice.
///
/// Kopf (10–100), Position (300–430) and Summe (500–550), exactly as
/// [`E_0264_CODES`] — plus `A08` for the Preisblatt version. The Zustimmung at
/// Prüfschritt 560 is the Zahlungsavis 33001 and carries no code.
pub const E_0270_CODES: &[AntwortCode] = &[
    code!(
        "A01",
        E_0270,
        Ablehnung,
        "Rechnung entspricht nicht §14 Abs. 4 UStG (Kopf, Prüfschritt 10)",
        bemerkung
    ),
    code!(
        "A02",
        E_0270,
        Ablehnung,
        "Rechnungsdatum liegt in der Zukunft (Kopf, Prüfschritt 20)"
    ),
    code!(
        "A03",
        E_0270,
        Ablehnung,
        "Das Rechnungsdatum liegt vor dem Ausführungsdatum/Leistungszeitraum (Kopf, Prüfschritt 30)"
    ),
    code!(
        "A04",
        E_0270,
        Ablehnung,
        "Die Rechnung basiert auf keiner Bestellung des Rechnungsempfängers (Kopf, Prüfschritt 40)"
    ),
    code!(
        "A05",
        E_0270,
        Ablehnung,
        "Rechnungsnummer wurde bereits verwendet (Kopf, Prüfschritt 50)"
    ),
    code!(
        "A06",
        E_0270,
        Ablehnung,
        "Bei der Abrechnung des MSB kann es nicht zu einer Rückerstattung kommen (Kopf, Prüfschritt 60)"
    ),
    code!(
        "A07",
        E_0270,
        Ablehnung,
        "Das Zahlungsziel ist unterschritten — weniger als 10 WT ab Rechnungseingang (Kopf, Prüfschritt 70)"
    ),
    code!(
        "A08",
        E_0270,
        Ablehnung,
        "Es liegt kein gültiges Preisblatt in der angegebenen Version vor — Preisblatt B heißt in der PRICAT „Preisblatt Technik\u{201c} (Kopf, Prüfschritt 80)"
    ),
    code!(
        "A25",
        E_0270,
        Ablehnung,
        "Abrechnungszeitraum wird doppelt abgerechnet — die Nummer der früheren Rechnung ist zu nennen (Kopf, Prüfschritt 90)",
        bemerkung
    ),
    code!(
        "A90",
        E_0270,
        Ablehnung,
        "Sonstiger Fehler auf Kopfebene (Prüfschritt 100) — Nutzungsmöglichkeit endet 01.10.2027 00:00 Uhr",
        bemerkung
    ),
    code!(
        "A09",
        E_0270,
        Ablehnung,
        "In der Rechnungsposition wurde weder eine Artikel-ID aus der bestätigten Bestellung noch die für das Scheitern (9991000003030-01) verwendet (Position, Prüfschritt 300)"
    ),
    code!(
        "A10",
        E_0270,
        Ablehnung,
        "Die abzurechnende Leistung wurde nicht vom MSB durchgeführt (Position, Prüfschritt 310)"
    ),
    code!(
        "A11",
        E_0270,
        Ablehnung,
        "Der Preis in der Rechnungsposition entspricht nicht dem Preis aus der Version des Preisblatts der bestätigten Bestellung (Position, Prüfschritt 320)"
    ),
    code!(
        "A12",
        E_0270,
        Ablehnung,
        "Der gültige Umsatzsteuersatz für die Rechnungsposition wurde für diesen Zeitpunkt/Zeitraum nicht korrekt angegeben (Position, Prüfschritt 330)"
    ),
    code!(
        "A13",
        E_0270,
        Ablehnung,
        "Der Leistungszeitraum bzw. das Ausführungsdatum der Rechnungsposition liegt nicht innerhalb des Leistungszeitraums der Kopfebene (Position, Prüfschritt 350)"
    ),
    code!(
        "A14",
        E_0270,
        Ablehnung,
        "Es existiert in dieser Rechnung eine weitere Rechnungsposition mit identischer Artikel-ID und identischem oder überschneidendem Leistungszeitraum (Position, Prüfschritt 360)"
    ),
    code!(
        "A15",
        E_0270,
        Ablehnung,
        "Die Artikel-ID wurde in einer vorherigen, nicht stornierten Rechnung für denselben Leistungszeitraum bereits abgerechnet — die Rechnungsnummer ist anzugeben (Position, Prüfschritt 370)",
        bemerkung
    ),
    code!(
        "A20",
        E_0270,
        Ablehnung,
        "Rechenfehler in der Rechnungsposition (Position, Prüfschritt 420)"
    ),
    code!(
        "A99",
        E_0270,
        Ablehnung,
        "Sonstiger Fehler auf Positionsebene (Prüfschritt 430) — Nutzungsmöglichkeit endet 01.10.2027 00:00 Uhr",
        bemerkung
    ),
    code!(
        "A21",
        E_0270,
        Ablehnung,
        "Erwartete Position nicht vorhanden — die fehlenden Positionen aus dem bestätigten Angebot sind unter Angabe ihrer Positionsnummer zu nennen (Summe, Prüfschritt 500)",
        bemerkung
    ),
    code!(
        "A22",
        E_0270,
        Ablehnung,
        "Die genannte Besteuerungsgrundlage passt nicht zur Summe der Einzelpositionen dieses Steuersatzes (Summe, Prüfschritt 510)",
        bemerkung
    ),
    code!(
        "A23",
        E_0270,
        Ablehnung,
        "Die Summe aller Netto-Rechnungspositionen dieses Steuersatzes, multipliziert mit dem Steuersatz, entspricht nicht dem angegebenen Steuerbetrag (Summe, Prüfschritt 520)",
        bemerkung
    ),
    code!(
        "A24",
        E_0270,
        Ablehnung,
        "Rechnungsbetrag (Besteuerungsgrundlage inklusive Steuerbetrag) der Summe ist nicht korrekt (Summe, Prüfschritt 540)"
    ),
    code!(
        "A96",
        E_0270,
        Ablehnung,
        "Sonstiger Fehler auf Summenebene (Prüfschritt 550) — Nutzungsmöglichkeit endet 01.10.2027 00:00 Uhr",
        bemerkung
    ),
];

/// `E_0273` — the NB's grounds, code for code [`E_0270_CODES`].
///
/// Kept as its own list rather than aliased: a code is resolved against the
/// tree the REMADV names, and an `E_0270` code on an answer that names
/// `E_0273` is undefined at the counterparty.
pub const E_0273_CODES: &[AntwortCode] = &[
    code!(
        "A01",
        E_0273,
        Ablehnung,
        "Rechnung entspricht nicht §14 Abs. 4 UStG (Kopf, Prüfschritt 10)",
        bemerkung
    ),
    code!(
        "A02",
        E_0273,
        Ablehnung,
        "Rechnungsdatum liegt in der Zukunft (Kopf, Prüfschritt 20)"
    ),
    code!(
        "A03",
        E_0273,
        Ablehnung,
        "Das Rechnungsdatum liegt vor dem Ausführungsdatum/Leistungszeitraum (Kopf, Prüfschritt 30)"
    ),
    code!(
        "A04",
        E_0273,
        Ablehnung,
        "Die Rechnung basiert auf keiner Bestellung des Rechnungsempfängers (Kopf, Prüfschritt 40)"
    ),
    code!(
        "A05",
        E_0273,
        Ablehnung,
        "Rechnungsnummer wurde bereits verwendet (Kopf, Prüfschritt 50)"
    ),
    code!(
        "A06",
        E_0273,
        Ablehnung,
        "Bei der Abrechnung des MSB kann es nicht zu einer Rückerstattung kommen (Kopf, Prüfschritt 60)"
    ),
    code!(
        "A07",
        E_0273,
        Ablehnung,
        "Das Zahlungsziel ist unterschritten — weniger als 10 WT ab Rechnungseingang (Kopf, Prüfschritt 70)"
    ),
    code!(
        "A08",
        E_0273,
        Ablehnung,
        "Es liegt kein gültiges Preisblatt in der angegebenen Version vor — Preisblatt B heißt in der PRICAT „Preisblatt Technik\u{201c} (Kopf, Prüfschritt 80)"
    ),
    code!(
        "A25",
        E_0273,
        Ablehnung,
        "Abrechnungszeitraum wird doppelt abgerechnet — die Nummer der früheren Rechnung ist zu nennen (Kopf, Prüfschritt 90)",
        bemerkung
    ),
    code!(
        "A90",
        E_0273,
        Ablehnung,
        "Sonstiger Fehler auf Kopfebene (Prüfschritt 100) — Nutzungsmöglichkeit endet 01.10.2027 00:00 Uhr",
        bemerkung
    ),
    code!(
        "A09",
        E_0273,
        Ablehnung,
        "In der Rechnungsposition wurde weder eine Artikel-ID aus der bestätigten Bestellung noch die für das Scheitern (9991000003030-01) verwendet (Position, Prüfschritt 300)"
    ),
    code!(
        "A10",
        E_0273,
        Ablehnung,
        "Die abzurechnende Leistung wurde nicht vom MSB durchgeführt (Position, Prüfschritt 310)"
    ),
    code!(
        "A11",
        E_0273,
        Ablehnung,
        "Der Preis in der Rechnungsposition entspricht nicht dem Preis aus der Version des Preisblatts der bestätigten Bestellung (Position, Prüfschritt 320)"
    ),
    code!(
        "A12",
        E_0273,
        Ablehnung,
        "Der gültige Umsatzsteuersatz für die Rechnungsposition wurde für diesen Zeitpunkt/Zeitraum nicht korrekt angegeben (Position, Prüfschritt 330)"
    ),
    code!(
        "A13",
        E_0273,
        Ablehnung,
        "Der Leistungszeitraum bzw. das Ausführungsdatum der Rechnungsposition liegt nicht innerhalb des Leistungszeitraums der Kopfebene (Position, Prüfschritt 350)"
    ),
    code!(
        "A14",
        E_0273,
        Ablehnung,
        "Es existiert in dieser Rechnung eine weitere Rechnungsposition mit identischer Artikel-ID und identischem oder überschneidendem Leistungszeitraum (Position, Prüfschritt 360)"
    ),
    code!(
        "A15",
        E_0273,
        Ablehnung,
        "Die Artikel-ID wurde in einer vorherigen, nicht stornierten Rechnung für denselben Leistungszeitraum bereits abgerechnet — die Rechnungsnummer ist anzugeben (Position, Prüfschritt 370)",
        bemerkung
    ),
    code!(
        "A20",
        E_0273,
        Ablehnung,
        "Rechenfehler in der Rechnungsposition (Position, Prüfschritt 420)"
    ),
    code!(
        "A99",
        E_0273,
        Ablehnung,
        "Sonstiger Fehler auf Positionsebene (Prüfschritt 430) — Nutzungsmöglichkeit endet 01.10.2027 00:00 Uhr",
        bemerkung
    ),
    code!(
        "A21",
        E_0273,
        Ablehnung,
        "Erwartete Position nicht vorhanden — die fehlenden Positionen aus dem bestätigten Angebot sind unter Angabe ihrer Positionsnummer zu nennen (Summe, Prüfschritt 500)",
        bemerkung
    ),
    code!(
        "A22",
        E_0273,
        Ablehnung,
        "Die genannte Besteuerungsgrundlage passt nicht zur Summe der Einzelpositionen dieses Steuersatzes (Summe, Prüfschritt 510)",
        bemerkung
    ),
    code!(
        "A23",
        E_0273,
        Ablehnung,
        "Die Summe aller Netto-Rechnungspositionen dieses Steuersatzes, multipliziert mit dem Steuersatz, entspricht nicht dem angegebenen Steuerbetrag (Summe, Prüfschritt 520)",
        bemerkung
    ),
    code!(
        "A24",
        E_0273,
        Ablehnung,
        "Rechnungsbetrag (Besteuerungsgrundlage inklusive Steuerbetrag) der Summe ist nicht korrekt (Summe, Prüfschritt 540)"
    ),
    code!(
        "A96",
        E_0273,
        Ablehnung,
        "Sonstiger Fehler auf Summenebene (Prüfschritt 550) — Nutzungsmöglichkeit endet 01.10.2027 00:00 Uhr",
        bemerkung
    ),
];

/// `E_0276` — the LF's grounds on the **second** round, after the MSB stated
/// with a COMDIS 29001 that its invoice was correct.
///
/// [`E_0270_CODES`] plus **`AC1`** at Prüfschritt 1, „Konnte der MSB alle
/// Einwände des Rechnungsempfängers entkräften?". The ESA family asks the same
/// question at the same Prüfschritt and answers it with **`A25`**
/// ([`E_0266_CODES`]) — and `A25` is already taken here, for the doppelter
/// Abrechnungszeitraum at Prüfschritt 90. One spelling, two meanings, two
/// families; [`crate::rechnung::RechnungsFamilie::erneut_einwand_code`] is what
/// keeps them apart.
pub const E_0276_CODES: &[AntwortCode] = &[
    code!(
        "AC1",
        E_0276,
        Ablehnung,
        "Der MSB konnte nicht alle Einwände des Rechnungsempfängers entkräften — der Einwand ist in der Antwort zu beschreiben (Kopf, Prüfschritt 1)",
        bemerkung
    ),
    code!(
        "A01",
        E_0276,
        Ablehnung,
        "Rechnung entspricht nicht §14 Abs. 4 UStG (Kopf, Prüfschritt 10)",
        bemerkung
    ),
    code!(
        "A02",
        E_0276,
        Ablehnung,
        "Rechnungsdatum liegt in der Zukunft (Kopf, Prüfschritt 20)"
    ),
    code!(
        "A03",
        E_0276,
        Ablehnung,
        "Das Rechnungsdatum liegt vor dem Ausführungsdatum/Leistungszeitraum (Kopf, Prüfschritt 30)"
    ),
    code!(
        "A04",
        E_0276,
        Ablehnung,
        "Die Rechnung basiert auf keiner Bestellung des Rechnungsempfängers (Kopf, Prüfschritt 40)"
    ),
    code!(
        "A05",
        E_0276,
        Ablehnung,
        "Rechnungsnummer wurde bereits verwendet (Kopf, Prüfschritt 50)"
    ),
    code!(
        "A06",
        E_0276,
        Ablehnung,
        "Bei der Abrechnung des MSB kann es nicht zu einer Rückerstattung kommen (Kopf, Prüfschritt 60)"
    ),
    code!(
        "A07",
        E_0276,
        Ablehnung,
        "Das Zahlungsziel ist unterschritten — weniger als 10 WT ab Rechnungseingang (Kopf, Prüfschritt 70)"
    ),
    code!(
        "A08",
        E_0276,
        Ablehnung,
        "Es liegt kein gültiges Preisblatt in der angegebenen Version vor — Preisblatt B heißt in der PRICAT „Preisblatt Technik\u{201c} (Kopf, Prüfschritt 80)"
    ),
    code!(
        "A25",
        E_0276,
        Ablehnung,
        "Abrechnungszeitraum wird doppelt abgerechnet — die Nummer der früheren Rechnung ist zu nennen (Kopf, Prüfschritt 90)",
        bemerkung
    ),
    code!(
        "A90",
        E_0276,
        Ablehnung,
        "Sonstiger Fehler auf Kopfebene (Prüfschritt 100) — Nutzungsmöglichkeit endet 01.10.2027 00:00 Uhr",
        bemerkung
    ),
    code!(
        "A09",
        E_0276,
        Ablehnung,
        "In der Rechnungsposition wurde weder eine Artikel-ID aus der bestätigten Bestellung noch die für das Scheitern (9991000003030-01) verwendet (Position, Prüfschritt 300)"
    ),
    code!(
        "A10",
        E_0276,
        Ablehnung,
        "Die abzurechnende Leistung wurde nicht vom MSB durchgeführt (Position, Prüfschritt 310)"
    ),
    code!(
        "A11",
        E_0276,
        Ablehnung,
        "Der Preis in der Rechnungsposition entspricht nicht dem Preis aus der Version des Preisblatts der bestätigten Bestellung (Position, Prüfschritt 320)"
    ),
    code!(
        "A12",
        E_0276,
        Ablehnung,
        "Der gültige Umsatzsteuersatz für die Rechnungsposition wurde für diesen Zeitpunkt/Zeitraum nicht korrekt angegeben (Position, Prüfschritt 330)"
    ),
    code!(
        "A13",
        E_0276,
        Ablehnung,
        "Der Leistungszeitraum bzw. das Ausführungsdatum der Rechnungsposition liegt nicht innerhalb des Leistungszeitraums der Kopfebene (Position, Prüfschritt 350)"
    ),
    code!(
        "A14",
        E_0276,
        Ablehnung,
        "Es existiert in dieser Rechnung eine weitere Rechnungsposition mit identischer Artikel-ID und identischem oder überschneidendem Leistungszeitraum (Position, Prüfschritt 360)"
    ),
    code!(
        "A15",
        E_0276,
        Ablehnung,
        "Die Artikel-ID wurde in einer vorherigen, nicht stornierten Rechnung für denselben Leistungszeitraum bereits abgerechnet — die Rechnungsnummer ist anzugeben (Position, Prüfschritt 370)",
        bemerkung
    ),
    code!(
        "A20",
        E_0276,
        Ablehnung,
        "Rechenfehler in der Rechnungsposition (Position, Prüfschritt 420)"
    ),
    code!(
        "A99",
        E_0276,
        Ablehnung,
        "Sonstiger Fehler auf Positionsebene (Prüfschritt 430) — Nutzungsmöglichkeit endet 01.10.2027 00:00 Uhr",
        bemerkung
    ),
    code!(
        "A21",
        E_0276,
        Ablehnung,
        "Erwartete Position nicht vorhanden — die fehlenden Positionen aus dem bestätigten Angebot sind unter Angabe ihrer Positionsnummer zu nennen (Summe, Prüfschritt 500)",
        bemerkung
    ),
    code!(
        "A22",
        E_0276,
        Ablehnung,
        "Die genannte Besteuerungsgrundlage passt nicht zur Summe der Einzelpositionen dieses Steuersatzes (Summe, Prüfschritt 510)",
        bemerkung
    ),
    code!(
        "A23",
        E_0276,
        Ablehnung,
        "Die Summe aller Netto-Rechnungspositionen dieses Steuersatzes, multipliziert mit dem Steuersatz, entspricht nicht dem angegebenen Steuerbetrag (Summe, Prüfschritt 520)",
        bemerkung
    ),
    code!(
        "A24",
        E_0276,
        Ablehnung,
        "Rechnungsbetrag (Besteuerungsgrundlage inklusive Steuerbetrag) der Summe ist nicht korrekt (Summe, Prüfschritt 540)"
    ),
    code!(
        "A96",
        E_0276,
        Ablehnung,
        "Sonstiger Fehler auf Summenebene (Prüfschritt 550) — Nutzungsmöglichkeit endet 01.10.2027 00:00 Uhr",
        bemerkung
    ),
];

/// `E_0277` — the NB's grounds on the second round. `AC1` as in [`E_0276_CODES`].
pub const E_0277_CODES: &[AntwortCode] = &[
    code!(
        "AC1",
        E_0277,
        Ablehnung,
        "Der MSB konnte nicht alle Einwände des Rechnungsempfängers entkräften — der Einwand ist in der Antwort zu beschreiben (Kopf, Prüfschritt 1)",
        bemerkung
    ),
    code!(
        "A01",
        E_0277,
        Ablehnung,
        "Rechnung entspricht nicht §14 Abs. 4 UStG (Kopf, Prüfschritt 10)",
        bemerkung
    ),
    code!(
        "A02",
        E_0277,
        Ablehnung,
        "Rechnungsdatum liegt in der Zukunft (Kopf, Prüfschritt 20)"
    ),
    code!(
        "A03",
        E_0277,
        Ablehnung,
        "Das Rechnungsdatum liegt vor dem Ausführungsdatum/Leistungszeitraum (Kopf, Prüfschritt 30)"
    ),
    code!(
        "A04",
        E_0277,
        Ablehnung,
        "Die Rechnung basiert auf keiner Bestellung des Rechnungsempfängers (Kopf, Prüfschritt 40)"
    ),
    code!(
        "A05",
        E_0277,
        Ablehnung,
        "Rechnungsnummer wurde bereits verwendet (Kopf, Prüfschritt 50)"
    ),
    code!(
        "A06",
        E_0277,
        Ablehnung,
        "Bei der Abrechnung des MSB kann es nicht zu einer Rückerstattung kommen (Kopf, Prüfschritt 60)"
    ),
    code!(
        "A07",
        E_0277,
        Ablehnung,
        "Das Zahlungsziel ist unterschritten — weniger als 10 WT ab Rechnungseingang (Kopf, Prüfschritt 70)"
    ),
    code!(
        "A08",
        E_0277,
        Ablehnung,
        "Es liegt kein gültiges Preisblatt in der angegebenen Version vor — Preisblatt B heißt in der PRICAT „Preisblatt Technik\u{201c} (Kopf, Prüfschritt 80)"
    ),
    code!(
        "A25",
        E_0277,
        Ablehnung,
        "Abrechnungszeitraum wird doppelt abgerechnet — die Nummer der früheren Rechnung ist zu nennen (Kopf, Prüfschritt 90)",
        bemerkung
    ),
    code!(
        "A90",
        E_0277,
        Ablehnung,
        "Sonstiger Fehler auf Kopfebene (Prüfschritt 100) — Nutzungsmöglichkeit endet 01.10.2027 00:00 Uhr",
        bemerkung
    ),
    code!(
        "A09",
        E_0277,
        Ablehnung,
        "In der Rechnungsposition wurde weder eine Artikel-ID aus der bestätigten Bestellung noch die für das Scheitern (9991000003030-01) verwendet (Position, Prüfschritt 300)"
    ),
    code!(
        "A10",
        E_0277,
        Ablehnung,
        "Die abzurechnende Leistung wurde nicht vom MSB durchgeführt (Position, Prüfschritt 310)"
    ),
    code!(
        "A11",
        E_0277,
        Ablehnung,
        "Der Preis in der Rechnungsposition entspricht nicht dem Preis aus der Version des Preisblatts der bestätigten Bestellung (Position, Prüfschritt 320)"
    ),
    code!(
        "A12",
        E_0277,
        Ablehnung,
        "Der gültige Umsatzsteuersatz für die Rechnungsposition wurde für diesen Zeitpunkt/Zeitraum nicht korrekt angegeben (Position, Prüfschritt 330)"
    ),
    code!(
        "A13",
        E_0277,
        Ablehnung,
        "Der Leistungszeitraum bzw. das Ausführungsdatum der Rechnungsposition liegt nicht innerhalb des Leistungszeitraums der Kopfebene (Position, Prüfschritt 350)"
    ),
    code!(
        "A14",
        E_0277,
        Ablehnung,
        "Es existiert in dieser Rechnung eine weitere Rechnungsposition mit identischer Artikel-ID und identischem oder überschneidendem Leistungszeitraum (Position, Prüfschritt 360)"
    ),
    code!(
        "A15",
        E_0277,
        Ablehnung,
        "Die Artikel-ID wurde in einer vorherigen, nicht stornierten Rechnung für denselben Leistungszeitraum bereits abgerechnet — die Rechnungsnummer ist anzugeben (Position, Prüfschritt 370)",
        bemerkung
    ),
    code!(
        "A20",
        E_0277,
        Ablehnung,
        "Rechenfehler in der Rechnungsposition (Position, Prüfschritt 420)"
    ),
    code!(
        "A99",
        E_0277,
        Ablehnung,
        "Sonstiger Fehler auf Positionsebene (Prüfschritt 430) — Nutzungsmöglichkeit endet 01.10.2027 00:00 Uhr",
        bemerkung
    ),
    code!(
        "A21",
        E_0277,
        Ablehnung,
        "Erwartete Position nicht vorhanden — die fehlenden Positionen aus dem bestätigten Angebot sind unter Angabe ihrer Positionsnummer zu nennen (Summe, Prüfschritt 500)",
        bemerkung
    ),
    code!(
        "A22",
        E_0277,
        Ablehnung,
        "Die genannte Besteuerungsgrundlage passt nicht zur Summe der Einzelpositionen dieses Steuersatzes (Summe, Prüfschritt 510)",
        bemerkung
    ),
    code!(
        "A23",
        E_0277,
        Ablehnung,
        "Die Summe aller Netto-Rechnungspositionen dieses Steuersatzes, multipliziert mit dem Steuersatz, entspricht nicht dem angegebenen Steuerbetrag (Summe, Prüfschritt 520)",
        bemerkung
    ),
    code!(
        "A24",
        E_0277,
        Ablehnung,
        "Rechnungsbetrag (Besteuerungsgrundlage inklusive Steuerbetrag) der Summe ist nicht korrekt (Summe, Prüfschritt 540)"
    ),
    code!(
        "A96",
        E_0277,
        Ablehnung,
        "Sonstiger Fehler auf Summenebene (Prüfschritt 550) — Nutzungsmöglichkeit endet 01.10.2027 00:00 Uhr",
        bemerkung
    ),
];

/// `E_0271` — the MSB's check of a Nicht-Zahlungsavis, MSB ↔ LF.
///
/// One Prüfschritt with one code: `A99` states that the refusal was **not**
/// justified and the invoice stands, and it rides the COMDIS 29001. „Ja"
/// publishes no code — the MSB sends the Stornorechnung 31004 instead.
pub const E_0271_CODES: &[AntwortCode] = &[code!(
    "A99",
    E_0271,
    Ablehnung,
    "Die Rechnung wird als korrekt angesehen — es ist zu begründen, warum (Prüfschritt 10)",
    bemerkung
)];

/// `E_0274` — the MSB's check of a Nicht-Zahlungsavis, MSB ↔ NB.
pub const E_0274_CODES: &[AntwortCode] = &[code!(
    "A99",
    E_0274,
    Ablehnung,
    "Die Rechnung wird als korrekt angesehen — es ist zu begründen, warum (Prüfschritt 10)",
    bemerkung
)];

/// `E_0272` — whether the Stornorechnung needs an answer at all, MSB ↔ LF.
///
/// Two things make this tree different from every other invoice tree here.
///
/// Its **Zustimmung carries no code**: Prüfschritt 70 „Wurde der ursprünglichen
/// Rechnung zugestimmt?" ends with „Stornorechnung zustimmen und im
/// Zahlungslauf berücksichtigen" — a REMADV 33001.
///
/// And its Prüfschritte 70/80 decide whether to answer **at all**. A Storno of
/// an invoice that was refused with a Nicht-Zahlungsavis draws no answer, and
/// neither does a Storno of an invoice that was never answered. Only the
/// avisierte invoice's Storno is confirmed. [`storno_antwort_erforderlich`] is
/// that rule; sending a REMADV where the tree says none is due is traffic the
/// counterparty cannot correlate.
pub const E_0272_CODES: &[AntwortCode] = &[
    code!(
        "A01",
        E_0272,
        Ablehnung,
        "Die zu stornierende Rechnung ist beim Empfänger nicht vorhanden (Prüfschritt 10)"
    ),
    code!(
        "A06",
        E_0272,
        Ablehnung,
        "Die in der Stornorechnung verwendete Rechnungsnummer wurde bereits verwendet (Prüfschritt 15)"
    ),
    code!(
        "A07",
        E_0272,
        Ablehnung,
        "Die Stornorechnung entspricht nicht §14 Abs. 4 UStG (Prüfschritt 17)",
        bemerkung
    ),
    code!(
        "A02",
        E_0272,
        Ablehnung,
        "Die zu stornierende Rechnung wurde bereits storniert (Prüfschritt 20)"
    ),
    code!(
        "A03",
        E_0272,
        Ablehnung,
        "Der Rechnungstyp der Stornorechnung ist nicht identisch mit dem der ursprünglichen Rechnung (Prüfschritt 30)"
    ),
    code!(
        "A04",
        E_0272,
        Ablehnung,
        "Abrechnungszeitraum bzw. Ausführungsdatum der Stornorechnung sind nicht identisch mit denen der ursprünglichen Rechnung (Prüfschritt 40)"
    ),
    code!(
        "A05",
        E_0272,
        Ablehnung,
        "Mindestens ein mit (-1) multiplizierter Betrag der Stornorechnung passt nicht zum Betrag der ursprünglichen Rechnung (Prüfschritt 50)"
    ),
    code!(
        "A99",
        E_0272,
        Ablehnung,
        "Sonstiges (Prüfschritt 60) — Nutzungsmöglichkeit endet 01.04.2027 00:00 Uhr",
        bemerkung
    ),
];

/// `E_0275` — whether the Stornorechnung needs an answer at all, MSB ↔ NB.
///
/// Code for code [`E_0272_CODES`], under the number the NB's REMADV names.
pub const E_0275_CODES: &[AntwortCode] = &[
    code!(
        "A01",
        E_0275,
        Ablehnung,
        "Die zu stornierende Rechnung ist beim Empfänger nicht vorhanden (Prüfschritt 10)"
    ),
    code!(
        "A06",
        E_0275,
        Ablehnung,
        "Die in der Stornorechnung verwendete Rechnungsnummer wurde bereits verwendet (Prüfschritt 15)"
    ),
    code!(
        "A07",
        E_0275,
        Ablehnung,
        "Die Stornorechnung entspricht nicht §14 Abs. 4 UStG (Prüfschritt 17)",
        bemerkung
    ),
    code!(
        "A02",
        E_0275,
        Ablehnung,
        "Die zu stornierende Rechnung wurde bereits storniert (Prüfschritt 20)"
    ),
    code!(
        "A03",
        E_0275,
        Ablehnung,
        "Der Rechnungstyp der Stornorechnung ist nicht identisch mit dem der ursprünglichen Rechnung (Prüfschritt 30)"
    ),
    code!(
        "A04",
        E_0275,
        Ablehnung,
        "Abrechnungszeitraum bzw. Ausführungsdatum der Stornorechnung sind nicht identisch mit denen der ursprünglichen Rechnung (Prüfschritt 40)"
    ),
    code!(
        "A05",
        E_0275,
        Ablehnung,
        "Mindestens ein mit (-1) multiplizierter Betrag der Stornorechnung passt nicht zum Betrag der ursprünglichen Rechnung (Prüfschritt 50)"
    ),
    code!(
        "A99",
        E_0275,
        Ablehnung,
        "Sonstiges (Prüfschritt 60) — Nutzungsmöglichkeit endet 01.04.2027 00:00 Uhr",
        bemerkung
    ),
];

/// Whether a Stornorechnung 31004 is answered at all — `E_0272`/`E_0275`
/// Prüfschritte 70 and 80, and `E_0267` Prüfschritt 80 for the ESA.
///
/// The three published outcomes:
///
/// | Was the original invoice answered? | Answer to the Storno |
/// |---|---|
/// | Zahlungsavis (33001) | **yes** — confirm the Storno |
/// | Nicht-Zahlungsavis (33003/33004) | **no** |
/// | not yet answered | **no** — and the original is not answered either |
///
/// Only reached once the Prüfschritte above found no defect; a defect is
/// refused whatever the original's fate.
#[must_use]
pub const fn storno_antwort_erforderlich(ursprung: UrsprungsRechnungStatus) -> bool {
    matches!(ursprung, UrsprungsRechnungStatus::Avisiert)
}

/// How the recipient answered the invoice a Storno cancels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum UrsprungsRechnungStatus {
    /// A Zahlungsavis 33001 went out — the Storno is confirmed in turn.
    Avisiert,
    /// A Nicht-Zahlungsavis 33003/33004 went out — the Storno is not answered.
    Abgelehnt,
    /// Neither. Nothing is answered, in either direction.
    Unbeantwortet,
}

// ── Rechnungsabwicklung des Messstellenbetriebs über den LF ──────────────────
//
// WiM Strom Teil 1 Kap. 3.6.3. The LF collects the MSB's Messentgelt from the
// Letztverbraucher in the MSB's name and for its account (§ 10 Abs. 1 Satz 4
// UStG — a durchlaufender Posten). Five trees over two mirrored sequences:
//
// ```text
// Angebot durch den MSB   QUOTES 15002 ─▶ ORDERS 17005 Bestellung   (Zustimmung)
//                                      └▶ IFTSTA 21032              E_0205
// Anfrage durch den LF    REQOTE 35002 ─▶ QUOTES 15002 / IFTSTA 21033   E_0207
//                                      ─▶ ORDERS 17005 Bestellung   (Zustimmung)
//                                      └▶ IFTSTA 21032              E_0208
// Beendigung              ORDERS 17006 ─▶ ORDRSP 19009/19010        E_0206 · E_0209
// ```
//
// **The acceptance and the refusal ride different message types.** The
// Prozessschritt „Antwort auf das Angebot" is answered either by ORDERS 17005
// — which carries no code, because sending it *is* the agreement — or by
// IFTSTA 21032, which carries the `E_0205`/`E_0208` refusal. A deployment that
// routes only 17005 can never receive the LF's „nein" (PID-Übersicht 4.0
// lfd. Nr. 30920/30930 and 31010/31020).
//
// Source: *Entscheidungsbaum-Diagramme und Codelisten* 4.3 Kap. 8.9–8.12.

/// `E_0205` — Angebot zur Rechnungsabwicklung prüfen. Prüfende Rolle: **LF**.
///
/// Ablehnungen only: the agreement is the ORDERS 17005 Bestellung
/// („Bestellung versenden" at Prüfschritt 80), which carries no code.
pub const EBD_RECHNUNGSABWICKLUNG_ANGEBOT: &str = "E_0205";
const E_0205: Option<&'static str> = Some(EBD_RECHNUNGSABWICKLUNG_ANGEBOT);

/// `E_0205` — the LF's six grounds for refusing an MSB's Angebot.
pub const E_0205_CODES: &[AntwortCode] = &[
    code!(
        "A01",
        E_0205,
        Ablehnung,
        "Kein gültiger Vertrag zwischen MSB und LF über die Rechnungsabwicklung (Prüfschritt 10)"
    ),
    code!(
        "A02",
        E_0205,
        Ablehnung,
        "Alle Messlokationen der angefragten Marktlokationen sind ausschließlich mit kME ausgestattet (Prüfschritt 20)"
    ),
    code!(
        "A03",
        E_0205,
        Ablehnung,
        "Das Vertragsverhältnis mit dem Dritten lässt die Abrechnung des Messstellenbetriebs nicht zu (Prüfschritt 30)"
    ),
    code!(
        "A04",
        E_0205,
        Ablehnung,
        "Das Vertragsverhältnis mit dem Dritten lässt das im Angebot benannte Beginndatum nicht zu (Prüfschritt 40)"
    ),
    code!(
        "A05",
        E_0205,
        Ablehnung,
        "Kein gültiges Preisblatt mit allen im Angebot angegebenen Artikel-IDs vorhanden (Prüfschritt 70)"
    ),
    code!(
        "A06",
        E_0205,
        Ablehnung,
        "Angebotspositionen weichen vom Vertragsverhältnis mit dem Kunden ab (Prüfschritt 80)"
    ),
];

/// `E_0208` — Angebot bzw. Ablehnung der Anfrage verarbeiten. Prüfende Rolle: **LF**.
///
/// The LF-initiated sequence's answer. Three codes against `E_0205`'s six: the
/// Vertragslage and the kME question were already settled by the MSB at
/// `E_0207`, so the LF only re-checks what the Angebot itself introduced. The
/// numbers therefore mean different things in the two trees — `A02` is
/// „ausschließlich kME" in `E_0205` and „kein Preisblatt" here.
pub const EBD_RECHNUNGSABWICKLUNG_ANFRAGE_ANTWORT: &str = "E_0208";
const E_0208: Option<&'static str> = Some(EBD_RECHNUNGSABWICKLUNG_ANFRAGE_ANTWORT);

/// `E_0208` — the LF's three grounds for refusing the Angebot it asked for.
pub const E_0208_CODES: &[AntwortCode] = &[
    code!(
        "A01",
        E_0208,
        Ablehnung,
        "Das Vertragsverhältnis mit dem Dritten lässt das im Angebot benannte Beginndatum nicht zu (Prüfschritt 10)"
    ),
    code!(
        "A02",
        E_0208,
        Ablehnung,
        "Kein gültiges Preisblatt mit allen im Angebot angegebenen Artikel-IDs vorhanden (Prüfschritt 40)"
    ),
    code!(
        "A03",
        E_0208,
        Ablehnung,
        "Angebotspositionen weichen vom Vertragsverhältnis ab (Prüfschritt 50)"
    ),
];

/// `E_0207` — Anfrage zur Rechnungsabwicklung prüfen. Prüfende Rolle: **MSB**.
///
/// The MSB's answer to REQOTE 35002. Ablehnungen only: agreeing means sending
/// the QUOTES 15002 Angebot, which carries no code; the refusals ride
/// IFTSTA 21033.
pub const EBD_RECHNUNGSABWICKLUNG_ANFRAGE: &str = "E_0207";
const E_0207: Option<&'static str> = Some(EBD_RECHNUNGSABWICKLUNG_ANFRAGE);

/// `E_0207` — the MSB's grounds for refusing an LF's Anfrage.
///
/// `A08` sits at Prüfschritt 2, out of numeric order, because it was inserted
/// after the rest: an Anfrage whose Beginn falls inside an arrangement the MSB
/// already confirmed with this LF is a duplicate, not a contract problem.
pub const E_0207_CODES: &[AntwortCode] = &[
    code!(
        "A01",
        E_0207,
        Ablehnung,
        "Kein gültiger Vertrag zwischen MSB und LF über die Rechnungsabwicklung (Prüfschritt 1)"
    ),
    code!(
        "A08",
        E_0207,
        Ablehnung,
        "Die Abwicklung des Messentgelts ist für diesen Zeitraum bereits vollzogen (Prüfschritt 2)"
    ),
    code!(
        "A02",
        E_0207,
        Ablehnung,
        "Alle Messlokationen der angefragten Marktlokation sind ausschließlich mit kME ausgestattet (Prüfschritt 3)"
    ),
    code!(
        "A03",
        E_0207,
        Ablehnung,
        "Das Vertragsverhältnis mit dem Anschlussnehmer nach MsbG lässt das nicht zu (Prüfschritt 4)"
    ),
    code!(
        "A04",
        E_0207,
        Ablehnung,
        "Das Vertragsverhältnis mit dem Dritten schließt eine Abrechnung über den LF aus (Prüfschritt 6)"
    ),
    code!(
        "A05",
        E_0207,
        Ablehnung,
        "Das Entgelt wird bereits über die erzeugende Marktlokation abgerechnet (Prüfschritt 7)"
    ),
    code!(
        "A06",
        E_0207,
        Ablehnung,
        "Das Entgelt wird über eine andere Marktlokation abgerechnet (Prüfschritt 8)"
    ),
    code!(
        "A09",
        E_0207,
        Ablehnung,
        "Die vereinbarte Rechnungsabwicklung für diese Marktlokation bleibt erhalten; für das Zeitintervall zwischen angefragtem Termin und vereinbarter Rechnungsabwicklung wird kein Messentgelt in Rechnung gestellt (Prüfschritt 10)"
    ),
    code!(
        "A10",
        E_0207,
        Ablehnung,
        "Der MSB erstellt zum angefragten Termin kein Angebot (Prüfschritt 10)"
    ),
    code!(
        "A07",
        E_0207,
        Ablehnung,
        "Das Beginndatum liegt in einem bereits abgerechneten Zeitraum und der LF hat nicht zum nächstmöglichen Termin angefragt (Prüfschritt 12)"
    ),
];

/// `E_0206` — Beendigung prüfen, **vom MSB** angestoßen. Prüfende Rolle: **LF**.
pub const EBD_RECHNUNGSABWICKLUNG_BEENDIGUNG_MSB: &str = "E_0206";
const E_0206: Option<&'static str> = Some(EBD_RECHNUNGSABWICKLUNG_BEENDIGUNG_MSB);

/// `E_0206` — the LF's answer to an MSB-initiated Beendigung (ORDRSP 19009/19010).
pub const E_0206_CODES: &[AntwortCode] = &[
    code!("A02", E_0206, Zustimmung, "Zustimmung (Prüfschritt 1)"),
    code!(
        "A01",
        E_0206,
        Ablehnung,
        "Keine Vereinbarung über die Abrechnung des Messstellenbetriebs über den LF (Prüfschritt 1)"
    ),
];

/// `E_0209` — Beendigung prüfen, **vom LF** angestoßen. Prüfende Rolle: **MSB**.
///
/// The mirror of `E_0206` with one extra Prüfschritt, and it is a Frist the LF
/// cannot see coming: the Beendigungsdatum must lie after
/// „Eingangsdatum − (6 Wochen + 5 WT)", so a Beendigung reaching too far back
/// is refused with `A04` rather than moved.
pub const EBD_RECHNUNGSABWICKLUNG_BEENDIGUNG_LF: &str = "E_0209";
const E_0209: Option<&'static str> = Some(EBD_RECHNUNGSABWICKLUNG_BEENDIGUNG_LF);

/// `E_0209` — the MSB's answer to an LF-initiated Beendigung (ORDRSP 19009/19010).
pub const E_0209_CODES: &[AntwortCode] = &[
    code!("A02", E_0209, Zustimmung, "Zustimmung (Prüfschritt 2)"),
    code!(
        "A01",
        E_0209,
        Ablehnung,
        "Der LF ist nicht Zahler des Messstellenbetriebs (Prüfschritt 1)"
    ),
    code!(
        "A04",
        E_0209,
        Ablehnung,
        "Frist nicht eingehalten — das Beendigungsdatum liegt am oder vor dem Stichtag Eingangsdatum − (6 Wochen + 5 WT) (Prüfschritt 2)"
    ),
];

// ── AWH „Änderung der Technik an Lokationen" — E_0278 … E_0287 ───────────────
//
// A second, longer road to the same ORDRSP pair. WiM Strom Teil 1 Kap. 3.3 has
// the NB or the LF order a Messlokationsänderung directly (ORDERS 17011 →
// 19005/19006, `E_0249`/`E_0250`). The BDEW *AWH Prozesse zur Änderung der
// Technik an Lokationen* 1.1 puts a quotation round in front of it:
//
// ```text
// REQOTE 35005 Anfrage ─▶ QUOTES 15005 Angebot          (E_0278 / E_0281 decide
//                      └▶ IFTSTA 21033 Ablehnung          which of the two goes out)
// ORDERS 17011 Bestellung ─▶ ORDRSP 19005/19006          (E_0279 / E_0283)
// … Durchführung ──────────▶ IFTSTA 21027/21025          (E_0286)
// ```
//
// **19005/19006 therefore answer four trees, not two.** The Marktrolle of the
// besteller separates `E_0249` from `E_0250` and `E_0279` from `E_0283`, but it
// cannot separate `E_0249` from `E_0279`: both are NB → MSB → NB on the same
// PID pair. The discriminator is the *Zuordnung zu einem Objekt* the AHB gives
// the inbound 17011 (Anwendungsübersicht 4.0 rows 30660/30720 against
// 36030/36120): `ZO-T15` opens a new Vorgang and is the WiM Teil 1
// Beauftragung, `ZG-T24` answers an existing one and is the AWH Bestellung.
// [`aenderung_der_technik_baum`] is that resolution.
//
// Getting it wrong is not a nuance. `A02` is the **Zustimmung** of `E_0249`
// and the **Ablehnung** „MSB ist der Lokation nicht mehr zugeordnet" of
// `E_0279` — the same spelling, the same PID, opposite meanings.
//
// Source: *Entscheidungsbaum-Diagramme und Codelisten* 4.3 Kap. 9;
// BDEW *AWH Änderung der Technik an Lokationen* V1.1 (31.03.2025).

/// `E_0278` — Anfrage prüfen, Messlokationsänderung **vom NB**. Prüfende Rolle: **MSB**.
///
/// Answers the REQOTE 35005. A Zustimmung is „Angebot versenden" and carries no
/// code — it goes out as QUOTES 15005; every published code is an Ablehnung and
/// rides IFTSTA 21033.
pub const EBD_TECHNIK_ANFRAGE_NB: &str = "E_0278";
const E_0278: Option<&'static str> = Some(EBD_TECHNIK_ANFRAGE_NB);

/// `E_0278` — the four Ablehnungen of the NB-initiated Anfrage, plus `A99`.
pub const E_0278_CODES: &[AntwortCode] = &[
    code!(
        "A03",
        E_0278,
        Ablehnung,
        "Der MSB bietet die Leistung nicht an (Prüfschritt 10)"
    ),
    code!(
        "A04",
        E_0278,
        Ablehnung,
        "Der NB hat keine Berechtigung dieses Produkt anzufragen (Prüfschritt 20)"
    ),
    code!(
        "A01",
        E_0278,
        Ablehnung,
        "Bestellte Technik liegt bereits vor (Prüfschritt 30)"
    ),
    code!(
        "A02",
        E_0278,
        Ablehnung,
        "Gewünschte Technik ist an der betroffenen Lokation nicht möglich (Prüfschritt 40)"
    ),
    code!(
        "A99",
        E_0278,
        Ablehnung,
        "Sonstiges (Prüfschritt 50) — Nutzungsmöglichkeit endet 01.04.2027 00:00 Uhr",
        bemerkung
    ),
];

/// `E_0281` — Anfrage prüfen, Messlokationsänderung **vom LF**. Prüfende Rolle: **MSB**.
///
/// The LF twin of [`E_0278_CODES`], and **not** a renumbering of it: the LF
/// variant opens with the Vollmacht des Letztverbrauchers, so `A01`/`A02` mean
/// the Vollmacht here and the Technik there. Six codes against five.
pub const EBD_TECHNIK_ANFRAGE_LF: &str = "E_0281";
const E_0281: Option<&'static str> = Some(EBD_TECHNIK_ANFRAGE_LF);

/// `E_0281` — the six Ablehnungen of the LF-initiated Anfrage.
pub const E_0281_CODES: &[AntwortCode] = &[
    code!(
        "A01",
        E_0281,
        Ablehnung,
        "Vollmacht des Letztverbrauchers bzw. Erzeugers liegt nicht vor (Prüfschritt 20)"
    ),
    code!(
        "A02",
        E_0281,
        Ablehnung,
        "Vollmacht ist nicht plausibel und gültig (Prüfschritt 30)"
    ),
    code!(
        "A05",
        E_0281,
        Ablehnung,
        "Der MSB bietet die Leistung nicht an (Prüfschritt 40)"
    ),
    code!(
        "A06",
        E_0281,
        Ablehnung,
        "Der LF hat keine Berechtigung dieses Produkt anzufragen (Prüfschritt 50)"
    ),
    code!(
        "A03",
        E_0281,
        Ablehnung,
        "Bestellte Technik liegt bereits vor (Prüfschritt 60)"
    ),
    code!(
        "A04",
        E_0281,
        Ablehnung,
        "Gewünschte Technik ist an der betroffenen Lokation nicht möglich (Prüfschritt 70)"
    ),
    code!(
        "A99",
        E_0281,
        Ablehnung,
        "Sonstiges (Prüfschritt 80) — Nutzungsmöglichkeit endet 01.04.2027 00:00 Uhr",
        bemerkung
    ),
];

/// `E_0279` — Bestellung prüfen, Messlokationsänderung **vom NB**. Prüfende Rolle: **MSB**.
///
/// Answers ORDERS 17011 with ORDRSP 19005/19006 — the same pair `E_0249` uses,
/// with a different alphabet. `A06` is the sole Zustimmung; `A02` is an
/// Ablehnung where `E_0249`'s `A02` is the Zustimmung.
pub const EBD_TECHNIK_BESTELLUNG_NB: &str = "E_0279";
const E_0279: Option<&'static str> = Some(EBD_TECHNIK_BESTELLUNG_NB);

/// `E_0279` — the AWH Bestellung answer, NB → MSB.
pub const E_0279_CODES: &[AntwortCode] = &[
    code!(
        "A06",
        E_0279,
        Zustimmung,
        "Bestellbestätigung versenden (Prüfschritt 60)"
    ),
    code!(
        "A01",
        E_0279,
        Ablehnung,
        "Bestellte Technik liegt bereits vor (Prüfschritt 10)"
    ),
    code!(
        "A02",
        E_0279,
        Ablehnung,
        "MSB ist der betroffenen Lokation zum Beginn des Umsetzungszeitraums nicht mehr zugeordnet (Prüfschritt 20)"
    ),
    code!(
        "A03",
        E_0279,
        Ablehnung,
        "Gewünschte Technik ist an der betroffenen Lokation nicht möglich (Prüfschritt 30)"
    ),
    code!(
        "A04",
        E_0279,
        Ablehnung,
        "Realisierung ist im gewünschten Umsetzungszeitraum nicht möglich — ein alternativer Umsetzungszeitraum ist anzugeben (Prüfschritt 40)"
    ),
    code!(
        "A05",
        E_0279,
        Ablehnung,
        "Das angegebene Preisblatt kann in der angegebenen Version nicht akzeptiert werden (Prüfschritt 50)"
    ),
    code!(
        "A99",
        E_0279,
        Ablehnung,
        "Sonstiges (Prüfschritt 60) — Nutzungsmöglichkeit endet 01.04.2027 00:00 Uhr",
        bemerkung
    ),
];

/// `E_0283` — Bestellung prüfen, Messlokationsänderung **vom LF**. Prüfende Rolle: **MSB**.
///
/// Code for code identical to [`E_0279_CODES`]; the Vollmacht was already
/// settled in `E_0281` at the Anfrage. Kept as its own list because a code is
/// resolved against its tree and `E_0283` is the tree the LF's ORDRSP names.
pub const EBD_TECHNIK_BESTELLUNG_LF: &str = "E_0283";
const E_0283: Option<&'static str> = Some(EBD_TECHNIK_BESTELLUNG_LF);

/// `E_0283` — the AWH Bestellung answer, LF → MSB.
pub const E_0283_CODES: &[AntwortCode] = &[
    code!(
        "A06",
        E_0283,
        Zustimmung,
        "Bestellbestätigung versenden (Prüfschritt 60)"
    ),
    code!(
        "A01",
        E_0283,
        Ablehnung,
        "Bestellte Technik liegt bereits vor (Prüfschritt 10)"
    ),
    code!(
        "A02",
        E_0283,
        Ablehnung,
        "MSB ist der betroffenen Lokation zum Beginn des Umsetzungszeitraums nicht mehr zugeordnet (Prüfschritt 20)"
    ),
    code!(
        "A03",
        E_0283,
        Ablehnung,
        "Gewünschte Technik ist an der betroffenen Lokation nicht möglich (Prüfschritt 30)"
    ),
    code!(
        "A04",
        E_0283,
        Ablehnung,
        "Realisierung ist im gewünschten Umsetzungszeitraum nicht möglich — ein alternativer Umsetzungszeitraum ist anzugeben (Prüfschritt 40)"
    ),
    code!(
        "A05",
        E_0283,
        Ablehnung,
        "Das angegebene Preisblatt kann in der angegebenen Version nicht akzeptiert werden (Prüfschritt 50)"
    ),
    code!(
        "A99",
        E_0283,
        Ablehnung,
        "Sonstiges (Prüfschritt 60) — Nutzungsmöglichkeit endet 01.04.2027 00:00 Uhr",
        bemerkung
    ),
];

/// `E_0286` — Messlokationsänderung durchführen. Prüfende Rolle: **MSB**.
///
/// The leg mako had no tree for: after the Bestellung is confirmed the MSB goes
/// to the Lokation, and `E_0286` is how it reports that the visit failed —
/// IFTSTA **21027** to the NB, **21025** to the LF. Success publishes no code
/// („Stammdatenänderung vom MSB ausgehend versenden"), so every entry here is a
/// Gescheitert.
///
/// `E_0284`, `E_0285` and `E_0287` are the same tree under three more numbers:
/// EBD 4.3 Kap. 8.6.2, 8.7.2 and 9.2.3 each say „Es ist das EBD E_0286 zu
/// nutzen". [`EBD_TECHNIK_DURCHFUEHRUNG_ALIASES`] records that so a caller
/// holding one of the three resolves to a real Codeliste instead of an empty
/// one.
pub const EBD_TECHNIK_DURCHFUEHRUNG: &str = "E_0286";
const E_0286: Option<&'static str> = Some(EBD_TECHNIK_DURCHFUEHRUNG);

/// The EBD numbers that delegate to [`EBD_TECHNIK_DURCHFUEHRUNG`].
///
/// `E_0284` (WiM Teil 1 Messlokationsänderung vom NB), `E_0285` (… vom LF) and
/// `E_0287` (AWH, vom LF). All three print one sentence and no codes.
pub const EBD_TECHNIK_DURCHFUEHRUNG_ALIASES: &[&str] = &["E_0284", "E_0285", "E_0287"];

/// `E_0286` — why a Messlokationsänderung failed on site.
pub const E_0286_CODES: &[AntwortCode] = &[
    code!(
        "A01",
        E_0286,
        Ablehnung,
        "Der Monteur hat keinen Zugang zur Lokation (Prüfschritt 10)"
    ),
    code!(
        "A02",
        E_0286,
        Ablehnung,
        "Die Änderung der Technik ist aufgrund einer fehlenden oder mangelhaften Kommunikationsverbindung nicht möglich (Prüfschritt 30)"
    ),
    code!(
        "A03",
        E_0286,
        Ablehnung,
        "Die bestellte Zuordnung der genannten TR zur SR/NeLo lässt sich aufgrund der Situation vor Ort nicht realisieren (Prüfschritt 50)"
    ),
    code!(
        "A99",
        E_0286,
        Ablehnung,
        "Sonstiges (Prüfschritt 60) — Nutzungsmöglichkeit endet 01.04.2027 00:00 Uhr",
        bemerkung
    ),
];

/// Which Beauftragungs-Prozess an inbound `SG?` Zuordnung belongs to.
///
/// The one fact that separates the WiM Teil 1 Messlokationsänderung from the
/// AWH one on PID 17011 — see the module note above.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum TechnikBeauftragung {
    /// `ZO-T15` — the ORDERS opens the Vorgang. WiM Strom Teil 1 Kap. 3.3,
    /// answered from `E_0249` (NB) or `E_0250` (LF).
    DirekteBeauftragung,
    /// `ZG-T24` — the ORDERS answers an existing Vorgang, so a REQOTE 35005 and
    /// a QUOTES 15005 came first. AWH Änderung der Technik, answered from
    /// `E_0279` (NB) or `E_0283` (LF).
    BestellungNachAngebot,
}

/// Who ordered the Messlokationsänderung.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum TechnikBesteller {
    /// Netzbetreiber — `E_0249` resp. `E_0279`.
    Netzbetreiber,
    /// Lieferant — `E_0250` resp. `E_0283`.
    Lieferant,
}

/// The Entscheidungsbaum an ORDRSP 19005/19006 must resolve against.
///
/// Both inputs are required and neither is redundant: the Marktrolle alone
/// cannot tell `E_0249` from `E_0279`, and the Beauftragungsart alone cannot
/// tell `E_0249` from `E_0250`. Answering out of the wrong one puts `A02` on
/// the wire meaning „Änderung kann durchgeführt werden" while the counterparty
/// reads „MSB ist der Lokation nicht mehr zugeordnet".
#[must_use]
pub const fn aenderung_der_technik_baum(
    besteller: TechnikBesteller,
    art: TechnikBeauftragung,
) -> &'static str {
    match (besteller, art) {
        (TechnikBesteller::Netzbetreiber, TechnikBeauftragung::DirekteBeauftragung) => {
            EBD_MESSLOKATIONSAENDERUNG_NB
        }
        (TechnikBesteller::Lieferant, TechnikBeauftragung::DirekteBeauftragung) => {
            EBD_MESSLOKATIONSAENDERUNG_LF
        }
        (TechnikBesteller::Netzbetreiber, TechnikBeauftragung::BestellungNachAngebot) => {
            EBD_TECHNIK_BESTELLUNG_NB
        }
        (TechnikBesteller::Lieferant, TechnikBeauftragung::BestellungNachAngebot) => {
            EBD_TECHNIK_BESTELLUNG_LF
        }
    }
}

/// The Entscheidungsbaum a REQOTE 35005 Anfrage is answered from.
///
/// Only the AWH process has an Anfrage step, so the Beauftragungsart is not a
/// parameter here.
#[must_use]
pub const fn technik_anfrage_baum(besteller: TechnikBesteller) -> &'static str {
    match besteller {
        TechnikBesteller::Netzbetreiber => EBD_TECHNIK_ANFRAGE_NB,
        TechnikBesteller::Lieferant => EBD_TECHNIK_ANFRAGE_LF,
    }
}

// ── E_0233 — Ersteinbau eines iMS in eine bestehende Messlokation ────────────
//
// WiM Strom Teil 1 Kap. 3.5. The grundzuständiger MSB announces an iMS rollout
// at a Messlokation a *wettbewerblicher* MSB operates (IFTSTA 21029), and the
// wMSB answers whether the rollout may proceed. It is one of the few WiM
// answers where the counterparty is another Messstellenbetreiber rather than
// the NB, and the only one whose Ablehnungsgründe are statutory rather than
// procedural: § 19 Abs. 5 MsbG Bestandsschutz and the wMSB's own Selbsteinbau.
//
// The cluster picks the Prüfidentifikator, as everywhere: the one Zustimmung
// rides **21030** „iMS-Ersteinbauzustimmung" and all three Ablehnungen ride
// **21031** „Bestandsschutz / Eigenausbau iMS" (PID-Übersicht 4.0 rows
// 30800/30810, both naming `E_0233`).
//
// Source: *Entscheidungsbaum-Diagramme und Codelisten* 4.3 Kap. 8.8.2.

/// `E_0233` — Prüfung Selbsteinbau oder Bestandsschutz nach § 19 Abs. 5 MsbG.
/// Prüfende Rolle: **wMSB** am Objekt Messlokation.
pub const EBD_ERSTEINBAU_IMS: &str = "E_0233";
const E_0233: Option<&'static str> = Some(EBD_ERSTEINBAU_IMS);

/// `E_0233` — the wettbewerblicher MSB's answer to a Vorabinformation über den
/// Ersteinbau eines iMS.
///
/// `A04` is not a refusal on the merits — „Zum jetzigen Zeitpunkt noch keine
/// Aussage hinsichtlich Selbsteinbau möglich" says the wMSB has not decided.
/// The BDEW still clusters it as an Ablehnung, so it rides 21031 and the gMSB
/// may not roll out; treating it as a soft yes would install a device the wMSB
/// never consented to.
pub const E_0233_CODES: &[AntwortCode] = &[
    code!(
        "A03",
        E_0233,
        Zustimmung,
        "Auf den Selbsteinbau eines iMS oder einer mME wird verzichtet (Prüfschritt 4)"
    ),
    code!(
        "A01",
        E_0233,
        Ablehnung,
        "Bestandsschutz gemäß § 19 Abs. 5 MsbG für die Messlokation, auf den nicht verzichtet wird (Prüfschritt 2)"
    ),
    code!(
        "A02",
        E_0233,
        Ablehnung,
        "Selbsteinbau eines iMS oder einer mME geplant (Prüfschritt 3)"
    ),
    code!(
        "A04",
        E_0233,
        Ablehnung,
        "Zum jetzigen Zeitpunkt noch keine Aussage hinsichtlich Selbsteinbau möglich (Prüfschritt 4)"
    ),
];

// ── E_0232 / E_2003 — Mitteilung über Gesamtvorgang prüfen ───────────────────
//
// The leg that makes a Zuordnung constitutive. The NB answers the MSBN's
// IFTSTA 21010/21009 with 21012 (erfolgreich) or 21011 (Scheitermeldung liegt
// vor), and only the *negative* side publishes a code: the AHB names an EBD on
// 21011 and none on 21012. The Zustimmung is therefore the PID itself, and the
// tree carries a single Ablehnungscode.

/// `E_0232` — Mitteilung über Gesamtvorgang prüfen (Strom). Prüfende Rolle: **NB**.
pub const EBD_GESAMTVORGANG: &str = "E_0232";
const E_0232: Option<&'static str> = Some(EBD_GESAMTVORGANG);

/// `E_0232` — the NB's answer to the MSBN's Gesamtvorgang report.
///
/// `Z66` is the only published code and it rides **21011**; the positive answer
/// 21012 carries no `STS+E01` at all (PID-Übersicht 4.0 rows 30140/30150).
/// The Zustimmung entry below is a `mako` construct so the „cluster picks the
/// PID" rule still resolves 21012 — it is never rendered, because the answer
/// has no Status-der-Antwort segment to put it in.
pub const E_0232_CODES: &[AntwortCode] = &[code!(
    "Z66",
    E_0232,
    Ablehnung,
    "MSB-Scheitermeldung liegt vor — der MSBA bleibt der Messlokation zugeordnet"
)];

/// `E_2003` — Mitteilung über Gesamtvorgang prüfen (**Gas**). Prüfende Rolle: **NB**.
pub const EBD_GESAMTVORGANG_GAS: &str = "E_2003";
const E_2003: Option<&'static str> = Some(EBD_GESAMTVORGANG_GAS);

/// `E_2003` — the Gas twin of [`E_0232_CODES`], published as Codeliste `G_0055`.
pub const E_2003_CODES: &[AntwortCode] = &[code!(
    "Z66",
    E_2003,
    Ablehnung,
    "MSB-Scheitermeldung liegt vor — der MSBA bleibt der Messlokation zugeordnet"
)];

// ── WiM Gas — Messstellenbetrieb (EBD 4.3 Kap. 14) ───────────────────────────
//
// WiM Gas is a structural mirror of WiM Strom: the same Use-Cases, the same
// Fristen and the same Prüfschritte, on the 44xxx UTILMD namespace and the
// shared ORDERS/ORDRSP/IFTSTA/REQOTE/QUOTES PIDs. What is **not** shared is the
// alphabet: every Gas answer resolves against an `E_20xx` tree and rides a
// `G_00xx` Codeliste. `A02`/`A05`/`S_0054` are undefined on a 44041, and the
// Gas lists are not always the Strom ones — `S_0056` publishes `ZC9` where
// `G_0053` does not.
//
// Source: BDEW *Entscheidungsbaum-Diagramme und Codelisten* 4.3 Kap. 14,
// AWH WiM Gas 2.0 (gültig ab 01.10.2026), UTILMD AHB Gas 1.2 Kap. 6.

/// `E_2000` — Kündigung Messstellenbetrieb (Gas). Prüfende Rolle: **MSBA**.
pub const EBD_KUENDIGUNG_MSB_GAS: &str = "E_2000";
const E_2000: Option<&'static str> = Some(EBD_KUENDIGUNG_MSB_GAS);

/// `E_2000` — the MSBA's answer to a Kündigung des Messstellenbetriebsvertrags
/// (44039 → 44040 `G_0052` / 44041 `G_0051`).
///
/// Differs from the Strom twin `E_0200` in one code: Gas publishes no `ZC9`
/// („keine Zuordnung möglich"). An unidentifiable Messlokation therefore has no
/// Ablehnungscode in Gas and must escalate.
pub const E_2000_CODES: &[AntwortCode] = &[
    code!("E15", E_2000, Zustimmung, "Zustimmung ohne Korrekturen"),
    code!(
        "Z01",
        E_2000,
        Zustimmung,
        "Zustimmung mit Terminänderung — nur wenn SG4 DTM+471 (Ende zum nächstmöglichen Termin) vorhanden"
    ),
    code!(
        "Z44",
        E_2000,
        Zustimmung,
        "Zustimmung mit Korrektur von nicht bilanzierungsrelevanten Daten"
    ),
    code!("E11", E_2000, Ablehnung, "Ablehnung (Messproblem)"),
    code!(
        "Z12",
        E_2000,
        Ablehnung,
        "Ablehnung Vertragsbindung — der nächstmögliche Kündigungszeitpunkt gehört in SG4 DTM+157"
    ),
    code!(
        "Z29",
        E_2000,
        Ablehnung,
        "Ablehnung (kein Vertragsverhältnis mehr vorhanden)"
    ),
    code!("Z34", E_2000, Ablehnung, "Ablehnung (Mehrfachkündigung)"),
];

/// `E_2002` — Anmeldung Messstellenbetrieb prüfen (Gas). Prüfende Rolle: **NB**.
pub const EBD_ANMELDUNG_MSB_GAS: &str = "E_2002";
const E_2002: Option<&'static str> = Some(EBD_ANMELDUNG_MSB_GAS);

/// `E_2002` — the NB's answer to an Anmeldung des Messstellenbetriebs
/// (44042 → 44043 `G_0054` / 44044 `G_0053`).
///
/// The Bestätigung is *vorläufig*: the Zuordnung follows the Gesamtvorgang, at
/// **06:00 Uhr** on the reported day (AWH WiM Gas 2.0 Kap. 3.1.1) — the Gastag
/// boundary, where Strom assigns at 00:00.
pub const E_2002_CODES: &[AntwortCode] = &[
    code!("E15", E_2002, Zustimmung, "Zustimmung ohne Korrekturen"),
    code!(
        "Z01",
        E_2002,
        Zustimmung,
        "Zustimmung mit Terminänderung — nur wenn SG4 STS+7++E02 (Einzug in eine Neuanlage) vorhanden"
    ),
    code!(
        "Z44",
        E_2002,
        Zustimmung,
        "Zustimmung mit Korrektur von nicht bilanzierungsrelevanten Daten"
    ),
    code!("E11", E_2002, Ablehnung, "Ablehnung (Messproblem)"),
    code!(
        "E17",
        E_2002,
        Ablehnung,
        "Ablehnung wg. Fristüberschreitung"
    ),
    code!(
        "Z09",
        E_2002,
        Ablehnung,
        "Ablehnung (Transaktionsgrund unplausibel)"
    ),
    code!(
        "Z29",
        E_2002,
        Ablehnung,
        "Ablehnung (kein Vertragsverhältnis mehr vorhanden)"
    ),
    code!("ZB6", E_2002, Ablehnung, "Erforderliche Versicherung fehlt"),
];

/// `E_2005` — Abmeldung Messstellenbetrieb prüfen (Gas). Prüfende Rolle: **NB**.
pub const EBD_ABMELDUNG_MSB_GAS: &str = "E_2005";
const E_2005: Option<&'static str> = Some(EBD_ABMELDUNG_MSB_GAS);

/// `E_2005` — the NB's answer to an Ende Messstellenbetrieb
/// (44051 → 44052 `G_0058` / 44053 `G_0057`).
///
/// The 20-Werktage Mindestvorlauffrist is **not** an Ablehnungsgrund: AWH WiM
/// Gas 2.0 Kap. 3.6.2 Nr. 2 has the NB move the Zuordnungsende to the
/// nächstmögliches and confirm with `Z01`.
pub const E_2005_CODES: &[AntwortCode] = &[
    code!("E15", E_2005, Zustimmung, "Zustimmung ohne Korrekturen"),
    code!(
        "Z01",
        E_2005,
        Zustimmung,
        "Zustimmung mit Terminänderung — das vom NB festgesetzte nächstmögliche Zuordnungsende"
    ),
    code!(
        "E17",
        E_2005,
        Ablehnung,
        "Ablehnung wg. Fristüberschreitung — nur bei Transaktionsgrund ZG9/ZH1/ZH2 (Aufhebung einer zukünftigen Zuordnung)"
    ),
    code!(
        "Z09",
        E_2005,
        Ablehnung,
        "Ablehnung (Transaktionsgrund unplausibel)"
    ),
];

/// `E_2006` — Verpflichtungsanfrage prüfen (Gas). Prüfende Rolle: **gMSB**.
pub const EBD_VERPFLICHTUNGSANFRAGE_GAS: &str = "E_2006";
const E_2006: Option<&'static str> = Some(EBD_VERPFLICHTUNGSANFRAGE_GAS);

/// `E_2006` — the grundzuständiger MSB's answer to the NB's Verpflichtungsanfrage.
///
/// The Zustimmung rides 44169 with Codeliste `G_0070`, the Ablehnung 44170 with
/// `G_0071` (PID-Übersicht 4.0 Lesefassung Stand 12.08.2026, Tabelle 1 Lfd.
/// Nr. 39250 / 39260, S. 76).
pub const E_2006_CODES: &[AntwortCode] = &[
    code!("E15", E_2006, Zustimmung, "Zustimmung ohne Korrekturen"),
    code!(
        "Z01",
        E_2006,
        Zustimmung,
        "Zustimmung mit Terminänderung — nur wenn SG4 STS+7++E02 (Einzug in eine Neuanlage) vorhanden"
    ),
    code!(
        "Z44",
        E_2006,
        Zustimmung,
        "Zustimmung mit Korrektur von nicht bilanzierungsrelevanten Daten"
    ),
    code!(
        "E17",
        E_2006,
        Ablehnung,
        "Ablehnung wg. Fristüberschreitung"
    ),
    code!("Z07", E_2006, Ablehnung, "Ablehnung (Keine Berechtigung)"),
    code!(
        "Z09",
        E_2006,
        Ablehnung,
        "Ablehnung (Transaktionsgrund unplausibel)"
    ),
    code!("ZB6", E_2006, Ablehnung, "Erforderliche Versicherung fehlt"),
];

/// `E_2004` — Weiterverpflichtung prüfen (Gas). Prüfende Rolle: **MSBA** (ORDRSP).
pub const EBD_WEITERVERPFLICHTUNG_GAS: &str = "E_2004";
const E_2004: Option<&'static str> = Some(EBD_WEITERVERPFLICHTUNG_GAS);

/// `E_2004` — the outgoing MSB's answer to the NB's Weiterverpflichtung
/// (17002 → 19003 `G_0072` / 19004 `G_0073`).
pub const E_2004_CODES: &[AntwortCode] = &[
    code!("Z13", E_2004, Zustimmung, "Zustimmung ohne Korrekturen"),
    code!(
        "Z14",
        E_2004,
        Zustimmung,
        "Zustimmung mit Terminänderung — der Termin lag außerhalb des maximalen Weiterverpflichtungszeitraums; der korrigierte Abmeldetermin gehört in DTM DE 2380"
    ),
    code!(
        "Z22",
        E_2004,
        Ablehnung,
        "Ablehnung wegen Überschreiten des Weiterverpflichtungszeitraums"
    ),
];

/// `E_2007`/`E_2008` — Anzeige Gerätewechselabsicht prüfen (Gas). Rolle: **MSBA**.
///
/// The BDEW splits the decision in two („Anzeige prüfen" and „Prüfen, ob
/// Eigenausbau gewünscht") but publishes one pair of Codelisten for both, so
/// mako carries one tree. `E_2007` is the id the PID-Übersicht names on the
/// Ablehnung 19016 and `E_2008` the one it names on 19015 — the same tree.
pub const EBD_GERAETEWECHSELABSICHT_GAS: &str = "E_2007";
const E_2007: Option<&'static str> = Some(EBD_GERAETEWECHSELABSICHT_GAS);

/// `E_2007` — the Gas twin of [`E_0204_CODES`] (`G_0059` / `G_0060`).
///
/// As in Strom, **the cluster is the Codeliste axis**: `ZB4` says the MSBA
/// removes its own devices and `ZB5` that the MSBN does, and both ride 19015;
/// `E17` and `Z07` refuse and ride 19016.
pub const E_2007_CODES: &[AntwortCode] = &[
    code!("ZB4", E_2007, Zustimmung, "Eigenausbau wird erfolgen"),
    code!("ZB5", E_2007, Ablehnung, "Kein Eigenausbau des MSBA"),
    code!(
        "E17",
        E_2007,
        Ablehnung,
        "Ablehnung wg. Fristüberschreitung — die Antwort ist spätestens am 2. WT vor dem Gerätewechseltermin fällig"
    ),
    code!("Z07", E_2007, Ablehnung, "Ablehnung (Keine Berechtigung)"),
];

/// `E_2011` — Bestellung (Geräteübernahme) prüfen (Gas). Prüfende Rolle: **MSBA**.
pub const EBD_BESTELLUNG_GERAETEUEBERNAHME_GAS: &str = "E_2011";
const E_2011: Option<&'static str> = Some(EBD_BESTELLUNG_GERAETEUEBERNAHME_GAS);

/// `E_2011` — the Gas twin of [`E_0247_CODES`] (19001 `G_0061` / 19002 `G_0074`).
pub const E_2011_CODES: &[AntwortCode] = &[
    code!("Z13", E_2011, Zustimmung, "Zustimmung ohne Korrekturen"),
    code!("5", E_2011, Ablehnung, "Preis / Rechenregel falsch"),
    code!(
        "Z32",
        E_2011,
        Ablehnung,
        "Ablehnung Bestellumfang übersteigt Angebotsumfang"
    ),
];

// ── WiM Gas Abrechnung (EBD 4.3 Kap. 14.7) ───────────────────────────────────
//
// Five trees for one INVOIC family, separated by **who rejects whose invoice**
// rather than by which invoice it is. Their codes travel in REMADV `AJT`
// DE 4465 with the Gas Codeliste in DE 1082 — never the EBD id, so
// `wire_codeliste` carries the `G_00xx` name beside each.
//
// Like `E_0406`, all five publish Ablehnungscodes only: the Gas Zahlungsavis
// 33001 carries no `AJT`. `E_2017` („Nichtzahlungsavis prüfen") has no tree,
// „da keine Antwort gegeben wird", so it is absent here.

/// `E_2014` — Rechnung verarbeiten, NB → MSBA (Codeliste `G_0083`).
pub const EBD_WIM_RECHNUNG_NB_GAS: &str = "E_2014";
const E_2014: Option<&'static str> = Some(EBD_WIM_RECHNUNG_NB_GAS);

/// `E_2014` — Ablehnungsgründe für eine WiM-Rechnung Gas (NB → MSBA).
pub const E_2014_CODES: &[AntwortCode] = &[
    code!("5", E_2014, Ablehnung, "Preis / Rechenregel falsch"),
    code!(
        "9",
        E_2014,
        Ablehnung,
        "Falscher Abrechnungszeitraum (innerhalb gültiger Vertragsgrenzen)"
    ),
    code!(
        "14",
        E_2014,
        Ablehnung,
        "Unbekannte Marktlokation, Messlokation"
    ),
    code!("53", E_2014, Ablehnung, "Doppelte Rechnung"),
    code!(
        "Z01",
        E_2014,
        Ablehnung,
        "Abrechnungsbeginn ungleich Vertragsbeginn"
    ),
    code!(
        "Z02",
        E_2014,
        Ablehnung,
        "Abrechnungsende ungleich Vertragsende"
    ),
    code!("Z06", E_2014, Ablehnung, "Artikel nicht vereinbart"),
    code!(
        "Z08",
        E_2014,
        Ablehnung,
        "Rechnungsnummer bereits erhalten — zwei unterschiedliche Rechnungen tragen dieselbe \
         Rechnungsnummer"
    ),
    code!(
        "Z40",
        E_2014,
        Ablehnung,
        "Reverse Charge Anwendung fehlt oder unzulässig"
    ),
    code!(
        "Z43",
        E_2014,
        Ablehnung,
        "Ungültiges Rechnungsdatum — DTM+137 liegt bei Eingang in der Zukunft"
    ),
];

/// `E_2015` — Rechnung verarbeiten, MSBN → MSBA (Codeliste `G_0084`).
pub const EBD_WIM_RECHNUNG_MSBN_GAS: &str = "E_2015";
const E_2015: Option<&'static str> = Some(EBD_WIM_RECHNUNG_MSBN_GAS);

/// `E_2015` — Ablehnungsgründe für eine WiM-Rechnung Gas (MSBN → MSBA).
pub const E_2015_CODES: &[AntwortCode] = &[
    code!("5", E_2015, Ablehnung, "Preis / Rechenregel falsch"),
    code!(
        "9",
        E_2015,
        Ablehnung,
        "Falscher Abrechnungszeitraum (innerhalb gültiger Vertragsgrenzen)"
    ),
    code!(
        "14",
        E_2015,
        Ablehnung,
        "Unbekannte Marktlokation, Messlokation"
    ),
    code!("53", E_2015, Ablehnung, "Doppelte Rechnung"),
    code!(
        "Z01",
        E_2015,
        Ablehnung,
        "Abrechnungsbeginn ungleich Vertragsbeginn"
    ),
    code!(
        "Z02",
        E_2015,
        Ablehnung,
        "Abrechnungsende ungleich Vertragsende"
    ),
    code!("Z06", E_2015, Ablehnung, "Artikel nicht vereinbart"),
    code!(
        "Z08",
        E_2015,
        Ablehnung,
        "Rechnungsnummer bereits erhalten — zwei unterschiedliche Rechnungen tragen dieselbe \
         Rechnungsnummer"
    ),
    code!(
        "Z40",
        E_2015,
        Ablehnung,
        "Reverse Charge Anwendung fehlt oder unzulässig"
    ),
    code!(
        "Z43",
        E_2015,
        Ablehnung,
        "Ungültiges Rechnungsdatum — DTM+137 liegt bei Eingang in der Zukunft"
    ),
];

/// `E_2016` — Rechnung verarbeiten, NB → MSBA, Messlokations-Abrechnung
/// (Codeliste `G_0083`).
///
/// Publishes the same alphabet as [`EBD_WIM_RECHNUNG_NB_GAS`] with one word
/// changed: `14` names „Unbekannte Messlokation" alone, because this
/// Abrechnung has no Marktlokation to be unknown.
pub const EBD_WIM_RECHNUNG_MELO_GAS: &str = "E_2016";
const E_2016: Option<&'static str> = Some(EBD_WIM_RECHNUNG_MELO_GAS);

/// `E_2016` — Ablehnungsgründe für eine WiM-Rechnung Gas (NB → MSBA).
pub const E_2016_CODES: &[AntwortCode] = &[
    code!("5", E_2016, Ablehnung, "Preis / Rechenregel falsch"),
    code!(
        "9",
        E_2016,
        Ablehnung,
        "Falscher Abrechnungszeitraum (innerhalb gültiger Vertragsgrenzen)"
    ),
    code!("14", E_2016, Ablehnung, "Unbekannte Messlokation"),
    code!("53", E_2016, Ablehnung, "Doppelte Rechnung"),
    code!(
        "Z01",
        E_2016,
        Ablehnung,
        "Abrechnungsbeginn ungleich Vertragsbeginn"
    ),
    code!(
        "Z02",
        E_2016,
        Ablehnung,
        "Abrechnungsende ungleich Vertragsende"
    ),
    code!("Z06", E_2016, Ablehnung, "Artikel nicht vereinbart"),
    code!(
        "Z08",
        E_2016,
        Ablehnung,
        "Rechnungsnummer bereits erhalten — zwei unterschiedliche Rechnungen tragen dieselbe \
         Rechnungsnummer"
    ),
    code!(
        "Z40",
        E_2016,
        Ablehnung,
        "Reverse Charge Anwendung fehlt oder unzulässig"
    ),
    code!(
        "Z43",
        E_2016,
        Ablehnung,
        "Ungültiges Rechnungsdatum — DTM+137 liegt bei Eingang in der Zukunft"
    ),
];

/// `E_2018` — Storno verarbeiten (Codeliste `G_0085`).
pub const EBD_WIM_STORNO_GAS: &str = "E_2018";
const E_2018: Option<&'static str> = Some(EBD_WIM_STORNO_GAS);

/// `E_2018` — Ablehnungsgründe für eine Stornorechnung Gas (G_0085).
pub const E_2018_CODES: &[AntwortCode] = &[
    code!(
        "28",
        E_2018,
        Ablehnung,
        "Sonstiges — etwa: Originalrechnungsnummer nicht gefunden",
        bemerkung
    ),
    code!("Z08", E_2018, Ablehnung, "Rechnungsnummer bereits erhalten"),
    code!(
        "Z43",
        E_2018,
        Ablehnung,
        "Ungültiges Rechnungsdatum — DTM+137 liegt bei Eingang in der Zukunft"
    ),
];

/// `E_2019` — Storno verarbeiten (Codeliste `G_0086`).
pub const EBD_WIM_STORNO_MSBN_GAS: &str = "E_2019";
const E_2019: Option<&'static str> = Some(EBD_WIM_STORNO_MSBN_GAS);

/// `E_2019` — Ablehnungsgründe für eine Stornorechnung Gas (G_0086).
pub const E_2019_CODES: &[AntwortCode] = &[
    code!(
        "28",
        E_2019,
        Ablehnung,
        "Sonstiges — etwa: Originalrechnungsnummer nicht gefunden",
        bemerkung
    ),
    code!("Z08", E_2019, Ablehnung, "Rechnungsnummer bereits erhalten"),
    code!(
        "Z43",
        E_2019,
        Ablehnung,
        "Ungültiges Rechnungsdatum — DTM+137 liegt bei Eingang in der Zukunft"
    ),
];

// ── ESA Wertebestellung (WiM Strom Teil 2 Kap. 4) ────────────────────────────
//
// The three trees whose prüfende Rolle is the **MSB serving an ESA**. All
// three answer with an ORDRSP, so the code rides `SG2 AJT` DE 4465 and the
// tree id DE 1082 — not `STS+E01`. ORDRSP AHB 1.1b Kap. 4.15 conditions [17]/[18]
// say the code „muss im EBD dem Cluster Zustimmung / Ablehnung zugeordnet
// sein", which is precisely what [`Cluster`] decides here.
//
// E_0253 and E_0258 examine a received answer without sending another.
// A 35003 refusal carries E_0252 on IFTSTA 21033 (IFTSTA AHB 2.1 ch. 6.8, pp. 36–38).

/// `E_0256` — Bestellung prüfen (ORDERS 17007 → ORDRSP 19011/19012).
pub const EBD_ESA_BESTELLUNG: &str = "E_0256";
const E_0256: Option<&'static str> = Some(EBD_ESA_BESTELLUNG);

/// `E_0256` — the MSB's answer to an ESA Bestellung von Werten.
///
/// Prüfschritte 1–11. `A11` is the sole Zustimmung and is reached from two
/// places: directly at Prüfschritt 10 for a Messlokation order, or at
/// Prüfschritt 11 for a Marktlokation/Tranche/Netzlokation order once the MSB
/// has confirmed it also operates every underlying Messlokation — the UC 4.1.1
/// Vorbedingung, checked here rather than assumed.
pub const E_0256_CODES: &[AntwortCode] = &[
    code!("A11", E_0256, Zustimmung, "Bestellung ist angenommen"),
    code!(
        "A01",
        E_0256,
        Ablehnung,
        "Die Bindungsfrist des Angebots ist abgelaufen"
    ),
    code!(
        "A04",
        E_0256,
        Ablehnung,
        "Der MSB sieht für das gewünschte Messprodukt keine Übermittlung als Abo vor"
    ),
    code!(
        "A05",
        E_0256,
        Ablehnung,
        "Der MSB sieht für das gewünschte Messprodukt keine einmalige Übermittlung vor"
    ),
    code!(
        "A06",
        E_0256,
        Ablehnung,
        "Die vertragliche Grundlage zwischen dem MSB und dem ESA ist nicht mehr gültig"
    ),
    code!(
        "A07",
        E_0256,
        Ablehnung,
        "Der MSB ist der Lokation für den im Angebot spezifizierten Zeitraum / Zeitpunkt der Messwertermittlung nicht zugeordnet"
    ),
    code!(
        "A08",
        E_0256,
        Ablehnung,
        "Der Anschlussnutzer hat gegenüber dem ESA seine Einwilligung widerrufen oder ihre Gültigkeit ist abgelaufen"
    ),
    code!(
        "A09",
        E_0256,
        Ablehnung,
        "Die Gerätetechnik misst die angeforderten Messwerte nicht"
    ),
    code!(
        "A10",
        E_0256,
        Ablehnung,
        "Der MSB der Marktlokation / Netzlokation ist nicht zeitgleich der allen Messlokationen zugeordnete MSB"
    ),
];

/// `E_0252` — Anfrage prüfen (REQOTE 35003 → QUOTES 15003 or IFTSTA 21033).
pub const EBD_ESA_ANFRAGE: &str = "E_0252";
const E_0252: Option<&'static str> = Some(EBD_ESA_ANFRAGE);

/// `E_0252` — the MSB's check of an ESA Werteanfrage.
///
/// **Ablehnungscodes only.** The tree's two positive exits both read „Angebot
/// zur Anfrage erstellen", and the QUOTES AHB 1.1a publishes exactly one 15003
/// use case — an Angebot with no `AJT` segment anywhere in it. So the offer
/// itself is the agreement and there is no Zustimmungscode to draw; it is
/// registered in [`ABLEHNUNG_ONLY_TREES`] for that reason.
///
/// Note the deliberate divergence from [`E_0256_CODES`], which asks six of the
/// same questions again at Bestellung time under **different letters** (`A02`
/// here is `A04`/`A05` there, `A03` is `A06`, `A07` is `A10`). The two are
/// asked at different moments — the Anfrage is checked against today, the
/// Bestellung against the Zeitraum der Messwertermittlung — and a code has no
/// meaning without its tree.
pub const E_0252_CODES: &[AntwortCode] = &[
    code!(
        "A02",
        E_0252,
        Ablehnung,
        "Das vom ESA gewünschte Messprodukt wird vom MSB nicht angeboten"
    ),
    code!(
        "A03",
        E_0252,
        Ablehnung,
        "Vertragliche Grundlage des ESA liegt nicht vor"
    ),
    code!(
        "A04",
        E_0252,
        Ablehnung,
        "Die unterzeichnete Einwilligung für die Lokation liegt nicht vor"
    ),
    code!(
        "A05",
        E_0252,
        Ablehnung,
        "Vorliegende Einwilligung ist nicht plausibel oder vollständig"
    ),
    code!(
        "A06",
        E_0252,
        Ablehnung,
        "Die Gerätetechnik misst die angeforderten Messwerte nicht"
    ),
    code!(
        "A07",
        E_0252,
        Ablehnung,
        "Der MSB der Marktlokation / Netzlokation ist nicht zeitgleich der allen \
         Messlokation(en) zugeordnete MSB"
    ),
];

/// `E_0257` — Stornierung prüfen (ORDCHG 39002 → ORDRSP 19013/19014).
pub const EBD_ESA_STORNIERUNG: &str = "E_0257";
const E_0257: Option<&'static str> = Some(EBD_ESA_STORNIERUNG);

/// `E_0257` — the MSB's answer to an ESA Stornierung einer Bestellung.
///
/// The tree splits on the Abo mode (`IMD+7081`) and lands on different refusal
/// codes for the same fact: `A02` when a **subscription** has already started
/// delivering, `A03` when a **one-shot** has already been transmitted. Reading
/// „delivery has begun" as one condition would put the wrong code on the wire.
pub const E_0257_CODES: &[AntwortCode] = &[
    code!("A04", E_0257, Zustimmung, "Stornierung wird bestätigt"),
    code!(
        "A01",
        E_0257,
        Ablehnung,
        "Die Bestellung des ESA wurde durch den MSB nicht bestätigt"
    ),
    code!(
        "A02",
        E_0257,
        Ablehnung,
        "Mit der Übermittlung von Werten aus dem Abo wurde bereits begonnen"
    ),
    code!(
        "A03",
        E_0257,
        Ablehnung,
        "Die einmalige Übermittlung der Werte ist bereits erfolgt"
    ),
];

/// `E_0254` — Beendigung prüfen (ORDERS 17008 → ORDRSP 19011/19012).
pub const EBD_ESA_BEENDIGUNG: &str = "E_0254";
const E_0254: Option<&'static str> = Some(EBD_ESA_BEENDIGUNG);

/// `E_0254` — the MSB's answer to an ESA Abbestellung von Werten.
///
/// Prüfschritt 1 makes the UC 4.3 Vorbedingung executable: a one-shot order is
/// **stornierbar, nicht abbestellbar**, and `A01` says so. Prüfschritt 2 says
/// the same about a Beendigung dated before the Abo even starts (`A02` — „Die
/// Bestellung ist zu stornieren"), which is why the two termination paths are
/// not interchangeable.
pub const E_0254_CODES: &[AntwortCode] = &[
    code!("A05", E_0254, Zustimmung, "Beendigung wird bestätigt"),
    code!(
        "A01",
        E_0254,
        Ablehnung,
        "Es handelte sich bei der Bestellung um eine einmalige Übermittlung"
    ),
    code!("A02", E_0254, Ablehnung, "Die Bestellung ist zu stornieren"),
    code!(
        "A03",
        E_0254,
        Ablehnung,
        "Die Übermittlung wurde bereits zu einem früheren oder zu dem in der Beendigung genannten Zeitpunkt beendet"
    ),
    code!(
        "A04",
        E_0254,
        Ablehnung,
        "Es wurden bereits Daten nach dem gewünschten Beendigungsdatum übermittelt"
    ),
];

// ── UC 4.5 — Abrechnung einer für den ESA erbrachten Leistung ─────────────────
//
// EBD 4.3 Kap. 8.27 publishes **four** trees for the ESA billing round trip,
// and they are not variations of one another:
//
// | Tree | Prüfende Rolle | Inbound | Answer |
// |---|---|---|---|
// | `E_0264` | **ESA** | INVOIC 31009 | REMADV 33001 / 33003 / 33004 |
// | `E_0265` | MSB | REMADV 33003/33004 | COMDIS 29001 |
// | `E_0266` | **ESA** | INVOIC 31009 nach COMDIS | REMADV 33001 / 33003 / 33004 |
// | `E_0267` | **ESA** | INVOIC 31004 Storno | REMADV 33001 / 33002 |
//
// `E_0264` and `E_0266` answer with a **set** of (Ebene, Positionsnummer,
// code) triples rather than one code — which is exactly the shape REMADV
// 33003 („Abweisung Kopf und Summe") and 33004 („Abweisung Position") carry.
// `E_0267` answers with a single code and rides 33002, and it is the only one
// of the three that REMADV AHB 1.0a Kap. 3.1.1 admits in the `SG7 AJT` DE 1082 of
// the plain Abweisung; Kap. 3.1.2 admits `E_0264` and `E_0266` on 33003/33004.
// Sending an `E_0264` code on a 33002 is therefore a non-conformant answer,
// not merely a mislabelled one.

// ── WiM Teil 1 Kap. 6 / Kap. 3.6.3.8 — die MSB-Rechnung gegenüber NB und LF ───
//
// Two Use-Cases on Prüfidentifikator 31009, both distinct from the Preisblatt-B
// pair the AWH „Änderung der Technik an Lokationen" puts on the same PID:
// the MSB bills the **NB** for the Messstellenbetrieb mit iMS (Kap. 8.14,
// `E_0566`/`E_0567`/`E_0568`/`E_0569`) and the **LF** for the
// Messstellenbetrieb (Kap. 8.13, `E_0210`/`E_0211`/`E_0243`).
//
// The catalogue is carried; the **walks are not**, and these are not the
// ESA/Preisblatt-B walk under new names: `E_0210` has 37 Prüfschritte to
// `E_0264`'s 26, and of the twenty numbers they share only 10 and 20 ask the
// same question. Running one family's walk under another's tree name answers at
// a Prüfschritt that asks something else — non-conformant, not approximate.
//
// mako is the **MSB** on this PID, so these are the codes it *receives*:
// carrying them lets an inbound REMADV resolve to its Bedeutung and Cluster
// ([`lookup`]) rather than being stored as an opaque string.
// [`crate::rechnung::familie_fuer`] returns `None` for both, which is what says
// no walk decides them.

/// `E_0210` — Rechnung Messstellenbetrieb gegenüber dem **LF** prüfen
/// (EBD 4.3 Kap. 8.13.1). Prüfende Rolle: LF.
pub const EBD_MSB_RECHNUNG_LF: &str = "E_0210";
const E_0210: Option<&'static str> = Some(EBD_MSB_RECHNUNG_LF);

/// `E_0243` — Storno verarbeiten, LF-Seite (EBD 4.3 Kap. 8.13.3).
///
/// Its Codeliste prints no Cluster; every code is an Ablehnung by position in
/// the tree. There is deliberately no `E_0211`: Kap. 8.13.2 states
/// „Derzeit ist für diese Entscheidung kein Entscheidungsbaum notwendig, da
/// keine Antwort gegeben wird" — the LF sends nothing back on a
/// Nicht-Zahlungsavis, which is why this family cannot be expressed as a
/// [`crate::rechnung::RechnungsFamilie`], whose `nicht_zahlungsavis` field has
/// no value to take.
pub const EBD_MSB_STORNO_LF: &str = "E_0243";
const E_0243: Option<&'static str> = Some(EBD_MSB_STORNO_LF);

/// `E_0566` — Rechnung Messstellenbetrieb mit iMS gegenüber dem **NB** prüfen
/// (EBD 4.3 Kap. 8.14.1). Prüfende Rolle: NB.
pub const EBD_MSB_RECHNUNG_NB: &str = "E_0566";
const E_0566: Option<&'static str> = Some(EBD_MSB_RECHNUNG_NB);

/// `E_0567` — Nichtzahlungsavis prüfen, NB-Seite (EBD 4.3 Kap. 8.14.2).
///
/// One code. „ja" is not a code but an instruction: „Versand der Nachricht
/// ‚Storno der ursprünglichen Rechnung'".
pub const EBD_MSB_NICHT_ZAHLUNGSAVIS_NB: &str = "E_0567";
const E_0567: Option<&'static str> = Some(EBD_MSB_NICHT_ZAHLUNGSAVIS_NB);

/// `E_0568` — erneute Prüfung nach einem COMDIS 29001 (EBD 4.3 Kap. 8.14.3).
///
/// Prüfschritt **1** is the second round's own question („Konnte der MSB alle
/// Einwände entkräften?") and answers `AC1`, as the Preisblatt-B families do —
/// not the ESA family's `A25`.
pub const EBD_MSB_RECHNUNG_ERNEUT_NB: &str = "E_0568";
const E_0568: Option<&'static str> = Some(EBD_MSB_RECHNUNG_ERNEUT_NB);

/// `E_0569` — Prüfen, ob Antwort auf Stornierung erforderlich, NB-Seite
/// (EBD 4.3 Kap. 8.14.4). Its Codeliste prints no Cluster.
pub const EBD_MSB_STORNO_NB: &str = "E_0569";
const E_0569: Option<&'static str> = Some(EBD_MSB_STORNO_NB);

// ── E_0210 (31 codes) ──
/// 31 Antwortcodes of `E_0210` ([`EBD_MSB_RECHNUNG_LF`]), each tied to its Prüfschritt.
pub const E_0210_CODES: &[AntwortCode] = &[
    // Kopfebene
    code!(
        "A01",
        E_0210,
        Ablehnung,
        "Rechnung entspricht nicht §14 Abs. 4 UStG (Prüfschritt 10)",
        bemerkung
    ),
    code!(
        "A02",
        E_0210,
        Ablehnung,
        "Rechnungsdatum liegt in der Zukunft (Prüfschritt 20)"
    ),
    code!(
        "A03",
        E_0210,
        Ablehnung,
        "Das Rechnungsdatum liegt vor dem Ende des Abrechnungszeitraumes (Prüfschritt 30)"
    ),
    code!(
        "A04",
        E_0210,
        Ablehnung,
        "Der LF lehnt die Zahlung des Messstellenbetriebs ab. Der LF ist der Marktlokation nicht einen Tag des Abrechnungszeitraumes zugeordnet (Prüfschritt 40)"
    ),
    code!(
        "A05",
        E_0210,
        Ablehnung,
        "Der LF lehnt die Zahlung des Messstellenbetriebs ab. Eine Ablehnung der Zahlung wird durch den LF begründet (Prüfschritt 50)",
        bemerkung
    ),
    code!(
        "A06",
        E_0210,
        Ablehnung,
        "Rechnungsnummer wurde bereits verwendet (Prüfschritt 60)"
    ),
    code!(
        "A07",
        E_0210,
        Ablehnung,
        "Die Rechnung enthält einen bereits abgerechnetes Zeitintervall (Prüfschritt 70)"
    ),
    code!(
        "A08",
        E_0210,
        Ablehnung,
        "Bei der Abrechnung des MSB kann es nicht zu einer Rückerstattung kommen (Prüfschritt 80)"
    ),
    code!(
        "A09",
        E_0210,
        Ablehnung,
        "Das Zahlungsziel ist unterschritten (Prüfschritt 90)"
    ),
    code!(
        "A10",
        E_0210,
        Ablehnung,
        "Dem Lieferanten liegt kein gültiges Preisblatt MSB-Leistungen vor (Prüfschritt 100)"
    ),
    code!(
        "A11",
        E_0210,
        Ablehnung,
        "Die Abrechnung des Messstellenbetriebs ist nicht mit dem Lieferanten für diese Marktlokation vereinbart (Prüfschritt 110)"
    ),
    code!(
        "A12",
        E_0210,
        Ablehnung,
        "Die Referenz erfolgt nicht auf das jüngste Angebot zu diesem Zeitpunkt (Prüfschritt 120)"
    ),
    code!(
        "A13",
        E_0210,
        Ablehnung,
        "Die Abrechnung des Messstellenbetriebs ist nicht mit dem Lieferanten für diese Marktlokation für den abgerechneten Zeitraum vereinbart (Prüfschritt 130)"
    ),
    code!(
        "A26",
        E_0210,
        Ablehnung,
        "Es dürfen nicht mehrere bestätigte Angebote in einer Rechnung abgerechnet werden (Prüfschritt 135)"
    ),
    code!(
        "A90",
        E_0210,
        Ablehnung,
        "Sonstiger Fehler auf Kopfebene (Prüfschritt 140)",
        bemerkung
    ),
    // Positionsebene
    code!(
        "A30",
        E_0210,
        Ablehnung,
        "Die Artikelnummer bzw. Artikel-ID der Rechnungsposition ist nicht in dem bestätigten Angebot enthalten (Prüfschritt 301)"
    ),
    code!(
        "A31",
        E_0210,
        Ablehnung,
        "Die Artikelnummer bzw. Artikel-ID der Rechnungsposition ist nicht in dem bestätigten Angebot für den gesamten Positionszeitraum enthalten (Prüfschritt 302)",
        bemerkung
    ),
    code!(
        "A27",
        E_0210,
        Ablehnung,
        "Der Zeitraum der Rechnungsposition ist nicht vollständig im Gültigkeitszeitraum eines oder mehrerer Preisblätter enthalten (Prüfschritt 303)"
    ),
    code!(
        "A28",
        E_0210,
        Ablehnung,
        "Der Preis in der Rechnungsposition entspricht nicht dem Preis aus dem Preisblatt bzw. den Preisblättern des MSB (Prüfschritt 304)"
    ),
    code!(
        "A29",
        E_0210,
        Ablehnung,
        "Der Preis aus der Rechnungsposition entspricht nicht dem vereinbarten Preis aus dem individuellen Angebot (Prüfschritt 309)"
    ),
    code!(
        "A15",
        E_0210,
        Ablehnung,
        "Der gültige Umsatzsteuersatz für die Rechnungsposition für diesen Zeitraum wurde nicht korrekt angegeben (Prüfschritt 310)"
    ),
    code!(
        "A17",
        E_0210,
        Ablehnung,
        "Das Enddatum der Rechnungsposition liegt nach dem Enddatum des Abrechnungszeitraums (Prüfschritt 330)"
    ),
    code!(
        "A18",
        E_0210,
        Ablehnung,
        "Das Beginndatum der Rechnungsposition liegt vor dem Beginndatum des Abrechnungszeitraums (Prüfschritt 340)"
    ),
    code!(
        "A25",
        E_0210,
        Ablehnung,
        "Unerwarteter Abrechnungszeitraum wird abgerechnet (Prüfschritt 345)",
        bemerkung
    ),
    code!(
        "A20",
        E_0210,
        Ablehnung,
        "Rechenfehler liegt vor (Prüfschritt 360)"
    ),
    code!(
        "A99",
        E_0210,
        Ablehnung,
        "Sonstiger Fehler auf Positionsebene (Prüfschritt 370)",
        bemerkung
    ),
    // Summenebene
    code!(
        "A21",
        E_0210,
        Ablehnung,
        "Erwartete Position nicht vorhanden (Prüfschritt 500)"
    ),
    code!(
        "A22",
        E_0210,
        Ablehnung,
        "Genannte Besteuerungsgrundlage passt nicht zu der Summe der Einzelpositionen des Steuersatzes (Prüfschritt 510)",
        bemerkung
    ),
    code!(
        "A23",
        E_0210,
        Ablehnung,
        "Summe aller Rechnungspositionen (Netto) dieser Rechnung, denen dieser Steuersatz zugeordnet ist, multipliziert mit diesem Steuersatz entspricht nicht der Angabe des Steuerbetrages für diesen Steuersatz (Prüfschritt 520)"
    ),
    code!(
        "A24",
        E_0210,
        Ablehnung,
        "Rechnungsbetrag (Besteuerungsgrundlage inklusive Steuerbetrag) der Summe ist nicht korrekt (Prüfschritt 540)"
    ),
    code!(
        "A96",
        E_0210,
        Ablehnung,
        "Sonstiges (Prüfschritt 550)",
        bemerkung
    ),
];

/// Cancellation findings for the LF (EBD 4.3 ch. 8.13.3).
pub const E_0243_CODES: &[AntwortCode] = &msb_cancellation_codes(E_0243);

/// Cancellation findings for WiM metering services (EBD 4.3 ch. 8.15.3, pp. 604–606).
pub const E_0261_CODES: &[AntwortCode] =
    &msb_cancellation_codes(Some(EBD_WIM_SERVICE_CANCELLATION));

const fn msb_cancellation_codes(tree: Option<&'static str>) -> [AntwortCode; 8] {
    [
        // Kopfebene
        code!(
            "A01",
            tree,
            Ablehnung,
            "Die zu stornierende Rechnung ist nicht vorhanden (Prüfschritt 10)"
        ),
        code!(
            "A06",
            tree,
            Ablehnung,
            "Rechnungsnummer wurde bereits verwendet (Prüfschritt 15)"
        ),
        code!(
            "A07",
            tree,
            Ablehnung,
            "Rechnung entspricht nicht §14 Abs. 4 UStG (Prüfschritt 17)"
        ),
        code!(
            "A02",
            tree,
            Ablehnung,
            "Die zu stornierende Rechnung wurde bereits storniert (Prüfschritt 20)"
        ),
        code!(
            "A03",
            tree,
            Ablehnung,
            "Der Rechnungstyp der Stornorechnung ist nicht identisch mit dem Rechnungstyp der ursprünglichen Rechnung (Prüfschritt 30)"
        ),
        code!(
            "A04",
            tree,
            Ablehnung,
            "Der Abrechnungszeitraum bzw. das Ausführungsdatum der Stornorechnung ist nicht identisch mit dem Abrechnungszeitraum bzw. dem Ausführungsdatum der ursprünglichen Rechnung (Prüfschritt 40)"
        ),
        code!(
            "A05",
            tree,
            Ablehnung,
            "Mindestens ein Betrag der Stornorechnung passt nicht zu dem Betrag der ursprünglichen Rechnung (Prüfschritt 50)"
        ),
        code!(
            "A99",
            tree,
            Ablehnung,
            "Ablehnung Sonstiges (Prüfschritt 60)",
            bemerkung
        ),
    ]
}

/// WiM metering service invoice (EBD 4.3 ch. 8.15.1, pp. 594–603).
pub const EBD_WIM_SERVICE_INVOICE: &str = "E_0259";
/// WiM metering service cancellation (EBD 4.3 ch. 8.15.3, pp. 604–606).
pub const EBD_WIM_SERVICE_CANCELLATION: &str = "E_0261";
const E_0259: Option<&'static str> = Some(EBD_WIM_SERVICE_INVOICE);

/// Published rejection codes for a Strom 31003 metering service invoice.
pub const E_0259_CODES: &[AntwortCode] = &[
    code!(
        "A01",
        E_0259,
        Ablehnung,
        "Rechnung entspricht nicht §14 Abs. 4 UStG (Prüfschritt 10)",
        bemerkung
    ),
    code!(
        "A02",
        E_0259,
        Ablehnung,
        "Rechnungsdatum liegt in der Zukunft (Prüfschritt 20)"
    ),
    code!(
        "A03",
        E_0259,
        Ablehnung,
        "Das Rechnungsdatum liegt vor dem Ende des Abrechnungszeitraumes/Ausführungsdatums (Prüfschritt 30)"
    ),
    code!(
        "A04",
        E_0259,
        Ablehnung,
        "Der MSB ist der Messlokation nicht einen Tag des Abrechnungszeitraumes/Ausführungsdatums zugeordnet (Prüfschritt 40)"
    ),
    code!(
        "A05",
        E_0259,
        Ablehnung,
        "Der MSB lehnt die Zahlung ab. Eine Ablehnung der Zahlung wird durch den MSB begründet (Prüfschritt 50)",
        bemerkung
    ),
    code!(
        "A06",
        E_0259,
        Ablehnung,
        "Rechnungsnummer wurde bereits verwendet (Prüfschritt 60)"
    ),
    code!(
        "A07",
        E_0259,
        Ablehnung,
        "Die Rechnung enthält ein bereits abgerechnetes Zeitintervall/ einen bereits abgerechneten Zeitpunkt (Prüfschritt 70)"
    ),
    code!(
        "A08",
        E_0259,
        Ablehnung,
        "Bei der Abrechnung kann es nicht zu einer Rückerstattung kommen (Prüfschritt 80)"
    ),
    code!(
        "A09",
        E_0259,
        Ablehnung,
        "Das Zahlungsziel ist unterschritten (Prüfschritt 90)"
    ),
    code!(
        "A10",
        E_0259,
        Ablehnung,
        "Das Angebot des MSB in der Bestellbestätigung im Prozess Geräteübernahme für diese Messlokation wurde nicht bestätigt (Prüfschritt 110)"
    ),
    code!(
        "A11",
        E_0259,
        Ablehnung,
        "Die Referenz erfolgt nicht auf die jüngste Bestellung zu diesem Zeitpunkt (Prüfschritt 120)"
    ),
    code!(
        "A90",
        E_0259,
        Ablehnung,
        "Sonstiger Fehler auf Kopfebene (Prüfschritt 130)",
        bemerkung
    ),
    code!(
        "A12",
        E_0259,
        Ablehnung,
        "Die Rechnungsposition entspricht nicht dem bestätigten Angebot (Prüfschritt 310)"
    ),
    code!(
        "A13",
        E_0259,
        Ablehnung,
        "Der gültige Umsatzsteuersatz für die Rechnungsposition für diesen Zeitraum wurde nicht korrekt angegeben (Prüfschritt 320)"
    ),
    code!(
        "A14",
        E_0259,
        Ablehnung,
        "Das Enddatum der Rechnungsposition ist gleich oder nach dem Enddatum des Abrechnungszeitraums/ Ausführungsdatums (Prüfschritt 330)"
    ),
    code!(
        "A15",
        E_0259,
        Ablehnung,
        "Das Beginndatum der Rechnungsposition liegt vor dem Beginndatum des Abrechnungszeitraums (Prüfschritt 340)"
    ),
    code!(
        "A25",
        E_0259,
        Ablehnung,
        "Falscher Abrechnungszeitraum wird abgerechnet (Prüfschritt 345)",
        bemerkung
    ),
    code!(
        "A16",
        E_0259,
        Ablehnung,
        "Der Preis in der Rechnungsposition passt nicht zum vereinbarten Preis (Prüfschritt 350)"
    ),
    code!(
        "A17",
        E_0259,
        Ablehnung,
        "Rechenfehler liegt vor (Prüfschritt 360)"
    ),
    code!(
        "A99",
        E_0259,
        Ablehnung,
        "Sonstiger Fehler auf Positionsebene (Prüfschritt 370)",
        bemerkung
    ),
    code!(
        "A18",
        E_0259,
        Ablehnung,
        "Erwartete Position nicht vorhanden (Prüfschritt 500)",
        bemerkung
    ),
    code!(
        "A19",
        E_0259,
        Ablehnung,
        "Genannte Besteuerungsgrundlage passt nicht zu der Summe der Einzelpositionen des Steuersatzes (Prüfschritt 510)",
        bemerkung
    ),
    code!(
        "A20",
        E_0259,
        Ablehnung,
        "Summe aller Rechnungspositionen (Netto) dieser Rechnung, denen dieser Steuersatz zugeordnet ist, multipliziert mit diesem Steuersatz entspricht nicht der Angabe des Steuerbetrages für diesen Steuersatz (Prüfschritt 520)",
        bemerkung
    ),
    code!(
        "A21",
        E_0259,
        Ablehnung,
        "Rechnungsbetrag (Besteuerungsgrundlage inklusive Steuerbetrag) der Summe ist nicht korrekt (Prüfschritt 540)"
    ),
    code!(
        "A96",
        E_0259,
        Ablehnung,
        "Sonstiges (Prüfschritt 550)",
        bemerkung
    ),
];

// ── E_0566 (31 codes) ──
/// 31 Antwortcodes of `E_0566` ([`EBD_MSB_RECHNUNG_NB`]), each tied to its Prüfschritt.
pub const E_0566_CODES: &[AntwortCode] = &[
    // Kopfebene
    code!(
        "A01",
        E_0566,
        Ablehnung,
        "Rechnung entspricht nicht §14 Abs. 4 UStG (Prüfschritt 10)",
        bemerkung
    ),
    code!(
        "A02",
        E_0566,
        Ablehnung,
        "Rechnungsdatum liegt in der Zukunft (Prüfschritt 20)"
    ),
    code!(
        "A03",
        E_0566,
        Ablehnung,
        "Das Rechnungsdatum liegt vor dem Ende des Abrechnungszeitraumes (Prüfschritt 30)"
    ),
    code!(
        "A04",
        E_0566,
        Ablehnung,
        "Der NB lehnt die Zahlung des Messstellenbetriebs ab. Der NB ist der Marktlokation nicht einen Tag des Abrechnungszeitraumes zugeordnet (Prüfschritt 40)"
    ),
    code!(
        "A05",
        E_0566,
        Ablehnung,
        "Der NB lehnt die Zahlung des Messstellenbetriebs ab. Eine Ablehnung der Zahlung wird durch den NB begründet (Prüfschritt 50)",
        bemerkung
    ),
    code!(
        "A06",
        E_0566,
        Ablehnung,
        "Rechnungsnummer wurde bereits verwendet (Prüfschritt 60)"
    ),
    code!(
        "A07",
        E_0566,
        Ablehnung,
        "Die Rechnung enthält einen bereits abgerechnetes Zeitintervall (Prüfschritt 70)"
    ),
    code!(
        "AE6",
        E_0566,
        Ablehnung,
        "Der Beginn des Abrechnungszeitraums ist < 01.01.2024 00:00 Uhr (Prüfschritt 75)"
    ),
    code!(
        "AE8",
        E_0566,
        Ablehnung,
        "Im gesamten Abrechnungszeitraum ist an keiner Messlokation der Marktlokation ein iMS eingebaut (Prüfschritt 77)"
    ),
    code!(
        "A08",
        E_0566,
        Ablehnung,
        "Bei der Abrechnung des MSB kann es nicht zu einer Rückerstattung kommen (Prüfschritt 80)"
    ),
    code!(
        "A09",
        E_0566,
        Ablehnung,
        "Das Zahlungsziel ist unterschritten (Prüfschritt 90)"
    ),
    code!(
        "A10",
        E_0566,
        Ablehnung,
        "Dem NB liegt kein gültiges Preisblatt MSB-Leistungen vor (Prüfschritt 100)"
    ),
    code!(
        "AE9",
        E_0566,
        Ablehnung,
        "Der MSB ist der Marktlokation nicht einen Tag des Abrechnungszeitraumes zugeordnet (Prüfschritt 115)"
    ),
    code!(
        "AF0",
        E_0566,
        Ablehnung,
        "Der MSB ist im gesamten Abrechnungszeitraum nicht der Marktlokation zugeordnet (Prüfschritt 125)"
    ),
    code!(
        "A13",
        E_0566,
        Ablehnung,
        "Die Abrechnung des Messstellenbetriebs ist nicht mit dem NB für diese Marktlokation für den abgerechneten Zeitraum vorgegeben (Prüfschritt 130)"
    ),
    code!(
        "A90",
        E_0566,
        Ablehnung,
        "Sonstiger Fehler auf Kopfebene (Prüfschritt 140)",
        bemerkung
    ),
    // Positionsebene
    code!(
        "AF1",
        E_0566,
        Ablehnung,
        "Die in der angegebenen Position verwendete Artikel-ID hätte nicht für den gesamten Positionszeitraum aufgeführt werden dürfen (Prüfschritt 301)",
        bemerkung
    ),
    code!(
        "AF2",
        E_0566,
        Ablehnung,
        "Diese Artikel-ID ist für diesen Rechnungstyp in dem besagten Positionszeitraum nicht zulässig (Prüfschritt 302)"
    ),
    code!(
        "A27",
        E_0566,
        Ablehnung,
        "Der Zeitraum der Rechnungsposition ist nicht vollständig im Gültigkeitszeitraum eines oder mehrerer Preisblätter enthalten (Prüfschritt 303)"
    ),
    code!(
        "A28",
        E_0566,
        Ablehnung,
        "Der Preis in der Rechnungsposition entspricht nicht dem Preis aus dem Preisblatt bzw. den Preisblättern des MSB (Prüfschritt 304)"
    ),
    code!(
        "A15",
        E_0566,
        Ablehnung,
        "Der gültige Umsatzsteuersatz für die Rechnungsposition für diesen Zeitraum wurde nicht korrekt angegeben (Prüfschritt 310)"
    ),
    code!(
        "A17",
        E_0566,
        Ablehnung,
        "Das Enddatum der Rechnungsposition liegt nach dem Enddatum des Abrechnungszeitraums (Prüfschritt 330)"
    ),
    code!(
        "A18",
        E_0566,
        Ablehnung,
        "Das Beginndatum der Rechnungsposition liegt vor dem Beginndatum des Abrechnungszeitraums (Prüfschritt 340)"
    ),
    code!(
        "A25",
        E_0566,
        Ablehnung,
        "Unerwarteter Abrechnungszeitraum wird abgerechnet (Prüfschritt 345)",
        bemerkung
    ),
    code!(
        "A20",
        E_0566,
        Ablehnung,
        "Rechenfehler liegt vor (Prüfschritt 360)"
    ),
    code!(
        "A99",
        E_0566,
        Ablehnung,
        "Sonstiger Fehler auf Positionsebene (Prüfschritt 370)",
        bemerkung
    ),
    // Summenebene
    code!(
        "AE7",
        E_0566,
        Ablehnung,
        "Erwartete Position nicht vorhanden (Prüfschritt 501)",
        bemerkung
    ),
    code!(
        "A22",
        E_0566,
        Ablehnung,
        "Genannte Besteuerungsgrundlage passt nicht zu der Summe der Einzelpositionen des Steuersatzes (Prüfschritt 510)"
    ),
    code!(
        "A23",
        E_0566,
        Ablehnung,
        "Summe aller Rechnungspositionen (Netto) dieser Rechnung, denen dieser Steuersatz zugeordnet ist, multipliziert mit diesem Steuersatz entspricht nicht der Angabe des Steuerbetrages für diesen Steuersatz (Prüfschritt 520)",
        bemerkung
    ),
    code!(
        "A24",
        E_0566,
        Ablehnung,
        "Rechnungsbetrag (Besteuerungsgrundlage inklusive Steuerbetrag) der Summe ist nicht korrekt (Prüfschritt 540)"
    ),
    code!("A96", E_0566, Ablehnung, "Sonstiges (Prüfschritt 550)"),
];

// ── E_0567 (1 codes) ──
/// The one Antwortcode of `E_0567` ([`EBD_MSB_NICHT_ZAHLUNGSAVIS_NB`]): `A99` at Prüfschritt 10.
pub const E_0567_CODES: &[AntwortCode] = &[
    // Kopfebene
    code!(
        "A99",
        E_0567,
        Ablehnung,
        "Die Rechnung wird als korrekt angesehen (Prüfschritt 10)",
        bemerkung
    ),
];

// ── E_0568 (32 codes) ──
/// 32 Antwortcodes of `E_0568` ([`EBD_MSB_RECHNUNG_ERNEUT_NB`]), each tied to its Prüfschritt.
pub const E_0568_CODES: &[AntwortCode] = &[
    // Kopfebene
    code!(
        "AC1",
        E_0568,
        Ablehnung,
        "Der Rechnungsempfänger lehnt die Zahlung der Rechnung weiterhin ab, da der MSB nicht alle Einwände des Rechnungsempfängers entkräften konnte (Prüfschritt 1)",
        bemerkung
    ),
    code!(
        "A01",
        E_0568,
        Ablehnung,
        "Rechnung entspricht nicht §14 Abs. 4 UStG (Prüfschritt 10)",
        bemerkung
    ),
    code!(
        "A02",
        E_0568,
        Ablehnung,
        "Rechnungsdatum liegt in der Zukunft (Prüfschritt 20)"
    ),
    code!(
        "A03",
        E_0568,
        Ablehnung,
        "Das Rechnungsdatum liegt vor dem Ende des Abrechnungszeitraumes (Prüfschritt 30)"
    ),
    code!(
        "A04",
        E_0568,
        Ablehnung,
        "Der NB lehnt die Zahlung des Messstellenbetriebs ab. Der NB ist der Marktlokation nicht einen Tag des Abrechnungszeitraumes zugeordnet (Prüfschritt 40)"
    ),
    code!(
        "A05",
        E_0568,
        Ablehnung,
        "Der NB lehnt die Zahlung des Messstellenbetriebs ab. Eine Ablehnung der Zahlung wird durch den NB begründet (Prüfschritt 50)",
        bemerkung
    ),
    code!(
        "A06",
        E_0568,
        Ablehnung,
        "Rechnungsnummer wurde bereits verwendet (Prüfschritt 60)"
    ),
    code!(
        "A07",
        E_0568,
        Ablehnung,
        "Die Rechnung enthält einen bereits abgerechnetes Zeitintervall (Prüfschritt 70)"
    ),
    code!(
        "AE6",
        E_0568,
        Ablehnung,
        "Der Beginn des Abrechnungszeitraums ist < 01.01.2024 00:00 Uhr (Prüfschritt 75)"
    ),
    code!(
        "AE8",
        E_0568,
        Ablehnung,
        "Im gesamten Abrechnungszeitraum ist an keiner Messlokation der Marktlokation ein iMS eingebaut (Prüfschritt 77)"
    ),
    code!(
        "A08",
        E_0568,
        Ablehnung,
        "Bei der Abrechnung des MSB kann es nicht zu einer Rückerstattung kommen (Prüfschritt 80)"
    ),
    code!(
        "A09",
        E_0568,
        Ablehnung,
        "Das Zahlungsziel ist unterschritten (Prüfschritt 90)"
    ),
    code!(
        "A10",
        E_0568,
        Ablehnung,
        "Dem NB liegt kein gültiges Preisblatt MSB-Leistungen vor (Prüfschritt 100)"
    ),
    code!(
        "AE9",
        E_0568,
        Ablehnung,
        "Der MSB ist der Marktlokation nicht einen Tag des Abrechnungszeitraumes zugeordnet (Prüfschritt 115)"
    ),
    code!(
        "AF0",
        E_0568,
        Ablehnung,
        "Der MSB ist im gesamten Abrechnungszeitraum nicht der Marktlokation zugeordnet (Prüfschritt 125)"
    ),
    code!(
        "A13",
        E_0568,
        Ablehnung,
        "Die Abrechnung des Messstellenbetriebs ist nicht mit dem NB für diese Marktlokation für den abgerechneten Zeitraum vorgegeben (Prüfschritt 130)"
    ),
    code!(
        "A90",
        E_0568,
        Ablehnung,
        "Sonstiger Fehler auf Kopfebene (Prüfschritt 140)",
        bemerkung
    ),
    // Positionsebene
    code!(
        "AF1",
        E_0568,
        Ablehnung,
        "Die in der angegebenen Position verwendete Artikel-ID hätte nicht für den gesamten Positionszeitraum aufgeführt werden dürfen (Prüfschritt 301)",
        bemerkung
    ),
    code!(
        "AF2",
        E_0568,
        Ablehnung,
        "Diese Artikel-ID ist für diesen Rechnungstyp in dem besagten Positionszeitraum nicht zulässig (Prüfschritt 302)"
    ),
    code!(
        "A27",
        E_0568,
        Ablehnung,
        "Der Zeitraum der Rechnungsposition ist nicht vollständig im Gültigkeitszeitraum eines oder mehrerer Preisblätter enthalten (Prüfschritt 303)"
    ),
    code!(
        "A28",
        E_0568,
        Ablehnung,
        "Der Preis in der Rechnungsposition entspricht nicht dem Preis aus dem Preisblatt bzw. den Preisblättern des MSB (Prüfschritt 304)"
    ),
    code!(
        "A15",
        E_0568,
        Ablehnung,
        "Der gültige Umsatzsteuersatz für die Rechnungsposition für diesen Zeitraum wurde nicht korrekt angegeben (Prüfschritt 310)"
    ),
    code!(
        "A17",
        E_0568,
        Ablehnung,
        "Das Enddatum der Rechnungsposition liegt nach dem Enddatum des Abrechnungszeitraums (Prüfschritt 330)"
    ),
    code!(
        "A18",
        E_0568,
        Ablehnung,
        "Das Beginndatum der Rechnungsposition liegt vor dem Beginndatum des Abrechnungszeitraums (Prüfschritt 340)"
    ),
    code!(
        "A25",
        E_0568,
        Ablehnung,
        "Unerwarteter Abrechnungszeitraum wird abgerechnet (Prüfschritt 345)",
        bemerkung
    ),
    code!(
        "A20",
        E_0568,
        Ablehnung,
        "Rechenfehler liegt vor (Prüfschritt 360)"
    ),
    code!(
        "A99",
        E_0568,
        Ablehnung,
        "Sonstiger Fehler auf Positionsebene (Prüfschritt 370)",
        bemerkung
    ),
    // Summenebene
    code!(
        "AE7",
        E_0568,
        Ablehnung,
        "Erwartete Position nicht vorhanden (Prüfschritt 501)",
        bemerkung
    ),
    code!(
        "A22",
        E_0568,
        Ablehnung,
        "Genannte Besteuerungsgrundlage passt nicht zu der Summe der Einzelpositionen des Steuersatzes (Prüfschritt 510)",
        bemerkung
    ),
    code!(
        "A23",
        E_0568,
        Ablehnung,
        "Summe aller Rechnungspositionen (Netto) dieser Rechnung, denen dieser Steuersatz zugeordnet ist, multipliziert mit diesem Steuersatz entspricht nicht der Angabe des Steuerbetrages für diesen Steuersatz (Prüfschritt 520)",
        bemerkung
    ),
    code!(
        "A24",
        E_0568,
        Ablehnung,
        "Rechnungsbetrag (Besteuerungsgrundlage inklusive Steuerbetrag) der Summe ist nicht korrekt (Prüfschritt 540)"
    ),
    code!(
        "A96",
        E_0568,
        Ablehnung,
        "Sonstiges (Prüfschritt 550)",
        bemerkung
    ),
];

// ── E_0569 (8 codes) ──
/// 8 Antwortcodes of `E_0569` ([`EBD_MSB_STORNO_NB`]), each tied to its Prüfschritt.
pub const E_0569_CODES: &[AntwortCode] = &[
    // Kopfebene
    code!(
        "A01",
        E_0569,
        Ablehnung,
        "Die zu stornierende Rechnung ist nicht vorhanden (Prüfschritt 10)"
    ),
    code!(
        "A06",
        E_0569,
        Ablehnung,
        "Rechnungsnummer wurde bereits verwendet (Prüfschritt 15)"
    ),
    code!(
        "A07",
        E_0569,
        Ablehnung,
        "Rechnung entspricht nicht §14 Abs. 4 UStG (Prüfschritt 17)"
    ),
    code!(
        "A02",
        E_0569,
        Ablehnung,
        "Die zu stornierende Rechnung wurde bereits storniert (Prüfschritt 20)"
    ),
    code!(
        "A03",
        E_0569,
        Ablehnung,
        "Der Rechnungstyp der Stornorechnung ist nicht identisch mit dem Rechnungstyp der ursprünglichen Rechnung (Prüfschritt 30)"
    ),
    code!(
        "A04",
        E_0569,
        Ablehnung,
        "Der Abrechnungszeitraum bzw. das Ausführungsdatum der Stornorechnung ist nicht identisch mit dem Abrechnungszeitraum bzw. dem Ausführungsdatum der ursprünglichen Rechnung (Prüfschritt 40)"
    ),
    code!(
        "A05",
        E_0569,
        Ablehnung,
        "Mindestens ein Betrag der Stornorechnung passt nicht zu dem Betrag der ursprünglichen Rechnung (Prüfschritt 50)"
    ),
    code!(
        "A99",
        E_0569,
        Ablehnung,
        "Ablehnung Sonstiges (Prüfschritt 60)",
        bemerkung
    ),
];

/// `E_0264` — Rechnung einer für den ESA erbrachten Leistung prüfen
/// (INVOIC 31009 → REMADV 33001/33003/33004).
pub const EBD_ESA_RECHNUNG: &str = "E_0264";
const E_0264: Option<&'static str> = Some(EBD_ESA_RECHNUNG);

/// `E_0264` — the **ESA's** check of the MSB's Rechnung (EBD 4.3 Kap. 8.27.1).
///
/// Three levels with disjoint code ranges, which is what lets one flat list
/// serve them: Kopf 10–90 (`A01`–`A07`, `A90`), Position 300–430
/// (`A09`–`A15`, `A20`, `A99`), Summe 500–550 (`A21`–`A24`, `A96`).
///
/// **Ablehnungscodes only.** The tree's positive exit at Prüfschritt 560 reads
/// „Zahlung der Rechnung avisieren und im Zahlungslauf berücksichtigen" — a
/// REMADV 33001, which carries no `AJT` at all (REMADV AHB 1.0a Kap. 3.1.1). The
/// agreement is the Zahlungsavis itself.
pub const E_0264_CODES: &[AntwortCode] = &[
    // ── Kopfebene (Prüfschritte 10–90) ──
    code!(
        "A01",
        E_0264,
        Ablehnung,
        "Rechnung entspricht nicht §14 Abs. 4 UStG (Prüfschritt 10)",
        bemerkung
    ),
    code!(
        "A02",
        E_0264,
        Ablehnung,
        "Rechnungsdatum liegt in der Zukunft (Prüfschritt 20)"
    ),
    code!(
        "A03",
        E_0264,
        Ablehnung,
        "Das Rechnungsdatum liegt vor dem Ausführungsdatum/Leistungszeitraum (Prüfschritt 30)"
    ),
    code!(
        "A04",
        E_0264,
        Ablehnung,
        "Der Rechnungsempfänger lehnt die Zahlung ab, da die Rechnung auf keiner Bestellung basiert (Prüfschritt 40)"
    ),
    code!(
        "A05",
        E_0264,
        Ablehnung,
        "Rechnungsnummer wurde bereits verwendet (Prüfschritt 50)"
    ),
    code!(
        "A06",
        E_0264,
        Ablehnung,
        "Bei der Abrechnung des MSB kann es nicht zu einer Rückerstattung kommen (Prüfschritt 60)"
    ),
    code!(
        "A07",
        E_0264,
        Ablehnung,
        "Das Zahlungsziel ist unterschritten (Prüfschritt 70)"
    ),
    code!(
        "A90",
        E_0264,
        Ablehnung,
        "Sonstiger Fehler auf Kopfebene (Prüfschritt 90)",
        bemerkung
    ),
    // ── Positionsebene (Prüfschritte 300–430) ──
    code!(
        "A09",
        E_0264,
        Ablehnung,
        "Es wurde in der Rechnungsposition nicht die Artikel-ID aus der Bestellung verwendet (Prüfschritt 300)"
    ),
    code!(
        "A10",
        E_0264,
        Ablehnung,
        "Der Rechnungsempfänger lehnt die Zahlung ab, da die abzurechnende Leistung nicht erfolgreich vom MSB durchgeführt wurde (Prüfschritt 310)"
    ),
    code!(
        "A11",
        E_0264,
        Ablehnung,
        "Der Preis in der Rechnungsposition entspricht nicht dem Preis aus dem Angebot (Prüfschritt 320)"
    ),
    code!(
        "A12",
        E_0264,
        Ablehnung,
        "Der gültige Umsatzsteuersatz für die Rechnungsposition für diesen Zeitpunkt/Zeitraum wurde nicht korrekt angegeben (Prüfschritt 330)"
    ),
    code!(
        "A13",
        E_0264,
        Ablehnung,
        "Der Leistungszeitraum bzw. das Ausführungsdatum der Rechnungsposition ist nicht identisch mit dem Leistungszeitraum aus dem Kopfteil (Prüfschritt 350)"
    ),
    code!(
        "A14",
        E_0264,
        Ablehnung,
        "Es existiert in dieser Rechnung eine weitere Rechnungsposition mit identischer Artikel-ID und identischem oder überschneidendem Leistungszeitraum bzw. identischem Ausführungsdatum (Prüfschritt 360)"
    ),
    code!(
        "A15",
        E_0264,
        Ablehnung,
        "Die Artikel-ID wurde bereits in einer vorherigen nicht stornierten Rechnung für den identischen Leistungszeitraum bzw. identischem Ausführungsdatum bereits abgerechnet (Prüfschritt 370)",
        bemerkung
    ),
    code!(
        "A20",
        E_0264,
        Ablehnung,
        "Rechenfehler liegt vor (Prüfschritt 420)"
    ),
    code!(
        "A99",
        E_0264,
        Ablehnung,
        "Sonstiger Fehler auf Positionsebene (Prüfschritt 430)",
        bemerkung
    ),
    // ── Summenebene (Prüfschritte 500–550) ──
    code!(
        "A21",
        E_0264,
        Ablehnung,
        "Erwartete Position nicht vorhanden (Prüfschritt 500)",
        bemerkung
    ),
    code!(
        "A22",
        E_0264,
        Ablehnung,
        "Genannte Besteuerungsgrundlage passt nicht zu der Summe der Einzelpositionen des Steuersatzes (Prüfschritt 510)",
        bemerkung
    ),
    code!(
        "A23",
        E_0264,
        Ablehnung,
        "Summe aller Rechnungspositionen (Netto) dieser Rechnung, denen dieser Steuersatz zugeordnet ist, multipliziert mit diesem Steuersatz entspricht nicht der Angabe des Steuerbetrages für diesen Steuersatz (Prüfschritt 520)",
        bemerkung
    ),
    code!(
        "A24",
        E_0264,
        Ablehnung,
        "Rechnungsbetrag (Besteuerungsgrundlage inklusive Steuerbetrag) der Summe ist nicht korrekt (Prüfschritt 540)"
    ),
    code!(
        "A96",
        E_0264,
        Ablehnung,
        "Sonstiger Fehler auf Summenebene (Prüfschritt 550)",
        bemerkung
    ),
];

/// `E_0266` — erneut Rechnung einer für den ESA erbrachten Leistung prüfen
/// (INVOIC 31009 nach COMDIS 29001 → REMADV 33001/33003/33004).
pub const EBD_ESA_RECHNUNG_ERNEUT: &str = "E_0266";
const E_0266: Option<&'static str> = Some(EBD_ESA_RECHNUNG_ERNEUT);

/// `E_0266` — `E_0264` plus **Prüfschritt 1** (EBD 4.3 Kap. 8.27.3).
///
/// The MSB answered a Nicht-Zahlungsavis with a COMDIS 29001 saying its
/// invoice was correct. The ESA re-checks it, and the first question is
/// whether that answer actually held: „Konnte der MSB alle Einwände des
/// Rechnungsempfängers entkräften?" — `A25` when it did not. Everything after
/// it is `E_0264` verbatim, which is why the two must not be collapsed: `A25`
/// is undefined in `E_0264`, and sending an `E_0264` code on the second round
/// loses the fact that this is a second round.
pub const E_0266_CODES: &[AntwortCode] = &[
    code!(
        "A25",
        E_0266,
        Ablehnung,
        "Der Rechnungsempfänger lehnt die Zahlung der Rechnung weiterhin ab, da der MSB nicht alle Einwände des Rechnungsempfängers entkräften konnte (Prüfschritt 1)",
        bemerkung
    ),
    code!(
        "A01",
        E_0266,
        Ablehnung,
        "Rechnung entspricht nicht §14 Abs. 4 UStG (Prüfschritt 10)",
        bemerkung
    ),
    code!(
        "A02",
        E_0266,
        Ablehnung,
        "Rechnungsdatum liegt in der Zukunft (Prüfschritt 20)"
    ),
    code!(
        "A03",
        E_0266,
        Ablehnung,
        "Das Rechnungsdatum liegt vor dem Ausführungsdatum/Leistungszeitraum (Prüfschritt 30)"
    ),
    code!(
        "A04",
        E_0266,
        Ablehnung,
        "Der Rechnungsempfänger lehnt die Zahlung ab, da die Rechnung auf keiner Bestellung basiert (Prüfschritt 40)"
    ),
    code!(
        "A05",
        E_0266,
        Ablehnung,
        "Rechnungsnummer wurde bereits verwendet (Prüfschritt 50)"
    ),
    code!(
        "A06",
        E_0266,
        Ablehnung,
        "Bei der Abrechnung des MSB kann es nicht zu einer Rückerstattung kommen (Prüfschritt 60)"
    ),
    code!(
        "A07",
        E_0266,
        Ablehnung,
        "Das Zahlungsziel ist unterschritten (Prüfschritt 70)"
    ),
    code!(
        "A90",
        E_0266,
        Ablehnung,
        "Sonstiger Fehler auf Kopfebene (Prüfschritt 90)",
        bemerkung
    ),
    code!(
        "A09",
        E_0266,
        Ablehnung,
        "Es wurde in der Rechnungsposition nicht die Artikel-ID aus der Bestellung verwendet (Prüfschritt 300)"
    ),
    code!(
        "A10",
        E_0266,
        Ablehnung,
        "Der Rechnungsempfänger lehnt die Zahlung ab, da die abzurechnende Leistung nicht erfolgreich vom MSB durchgeführt wurde (Prüfschritt 310)"
    ),
    code!(
        "A11",
        E_0266,
        Ablehnung,
        "Der Preis in der Rechnungsposition entspricht nicht dem Preis aus dem Angebot (Prüfschritt 320)"
    ),
    code!(
        "A12",
        E_0266,
        Ablehnung,
        "Der gültige Umsatzsteuersatz für die Rechnungsposition für diesen Zeitpunkt/Zeitraum wurde nicht korrekt angegeben (Prüfschritt 330)"
    ),
    code!(
        "A13",
        E_0266,
        Ablehnung,
        "Der Leistungszeitraum bzw. das Ausführungsdatum der Rechnungsposition ist nicht identisch mit dem Leistungszeitraum aus dem Kopfteil (Prüfschritt 350)"
    ),
    code!(
        "A14",
        E_0266,
        Ablehnung,
        "Es existiert in dieser Rechnung eine weitere Rechnungsposition mit identischer Artikel-ID und identischem oder überschneidendem Leistungszeitraum bzw. identischem Ausführungsdatum (Prüfschritt 360)"
    ),
    code!(
        "A15",
        E_0266,
        Ablehnung,
        "Die Artikel-ID wurde bereits in einer vorherigen nicht stornierten Rechnung für den identischen Leistungszeitraum bzw. identischem Ausführungsdatum bereits abgerechnet (Prüfschritt 370)",
        bemerkung
    ),
    code!(
        "A20",
        E_0266,
        Ablehnung,
        "Rechenfehler liegt vor (Prüfschritt 420)"
    ),
    code!(
        "A99",
        E_0266,
        Ablehnung,
        "Sonstiger Fehler auf Positionsebene (Prüfschritt 430)",
        bemerkung
    ),
    code!(
        "A21",
        E_0266,
        Ablehnung,
        "Erwartete Position nicht vorhanden (Prüfschritt 500)",
        bemerkung
    ),
    code!(
        "A22",
        E_0266,
        Ablehnung,
        "Genannte Besteuerungsgrundlage passt nicht zu der Summe der Einzelpositionen des Steuersatzes (Prüfschritt 510)",
        bemerkung
    ),
    code!(
        "A23",
        E_0266,
        Ablehnung,
        "Summe aller Rechnungspositionen (Netto) dieser Rechnung, denen dieser Steuersatz zugeordnet ist, multipliziert mit diesem Steuersatz entspricht nicht der Angabe des Steuerbetrages für diesen Steuersatz (Prüfschritt 520)",
        bemerkung
    ),
    code!(
        "A24",
        E_0266,
        Ablehnung,
        "Rechnungsbetrag (Besteuerungsgrundlage inklusive Steuerbetrag) der Summe ist nicht korrekt (Prüfschritt 540)"
    ),
    code!(
        "A96",
        E_0266,
        Ablehnung,
        "Sonstiger Fehler auf Summenebene (Prüfschritt 550)",
        bemerkung
    ),
];

/// `E_0265` — Nicht-Zahlungsavis prüfen (REMADV 33003/33004 → COMDIS 29001).
pub const EBD_ESA_NICHT_ZAHLUNGSAVIS: &str = "E_0265";
const E_0265: Option<&'static str> = Some(EBD_ESA_NICHT_ZAHLUNGSAVIS);

/// `E_0265` — the **MSB's** look at the ESA's rejection (EBD 4.3 Kap. 8.27.2).
///
/// One Prüfschritt with two exits, and only one of them is a message with a
/// code: „Ergibt die Prüfung der abgelehnten Rechnung, dass die Ablehnung
/// durch den Rechnungsempfänger gerechtfertigt war?" — **nein** sends COMDIS
/// 29001 with `A99` („Die Rechnung wird als korrekt angesehen"), **ja** sends
/// the Stornorechnung 31004 and no answer code at all.
///
/// The `Nutzungsmöglichkeit Ende` on `A99` is **offen** — unlike the other
/// catch-alls of this family, which the EBD retires on 01.04.2027.
pub const E_0265_CODES: &[AntwortCode] = &[code!(
    "A99",
    E_0265,
    Ablehnung,
    "Die Rechnung wird als korrekt angesehen — die Ablehnung des Rechnungsempfängers war nicht gerechtfertigt (Prüfschritt 10)",
    bemerkung
)];

/// `E_0267` — Prüfen, ob Antwort auf Stornierung erforderlich
/// (INVOIC 31004 → REMADV 33001/33002, oder keine Antwort).
pub const EBD_ESA_STORNO_RECHNUNG: &str = "E_0267";
const E_0267: Option<&'static str> = Some(EBD_ESA_STORNO_RECHNUNG);

/// `E_0267` — the **ESA's** check of the MSB's Stornorechnung
/// (EBD 4.3 Kap. 8.27.4).
///
/// Its name is the point: the tree decides *whether an answer is owed at all*.
/// Prüfschritte 10–60 refuse the Storno; 70 confirms it (REMADV 33001, no
/// `AJT`); and 80 is the case where **nothing is sent** — the original invoice
/// was itself refused with a Nicht-Zahlungsavis, or was never answered, so the
/// Storno needs no answer either. `mako_pruefung::esa_rechnung::StornoAntwort`
/// is that three-way outcome; collapsing it into accept/reject sends a REMADV
/// the MSB does not expect.
///
/// This is the one tree of the family REMADV AHB 1.0a Kap. 3.1.1 admits in the
/// `SG7 AJT` DE 1082 of the plain Abweisung **33002** — `E_0264`/`E_0266`
/// belong to the itemised 33003/33004 of Kap. 3.1.2.
pub const E_0267_CODES: &[AntwortCode] = &[
    code!(
        "A01",
        E_0267,
        Ablehnung,
        "Die zu stornierende Rechnung ist nicht vorhanden (Prüfschritt 10)"
    ),
    code!(
        "A06",
        E_0267,
        Ablehnung,
        "Rechnungsnummer wurde bereits verwendet (Prüfschritt 15)"
    ),
    code!(
        "A07",
        E_0267,
        Ablehnung,
        "Rechnung entspricht nicht §14 Abs. 4 UStG (Prüfschritt 17)"
    ),
    code!(
        "A02",
        E_0267,
        Ablehnung,
        "Die zu stornierende Rechnung wurde bereits storniert (Prüfschritt 20)"
    ),
    code!(
        "A03",
        E_0267,
        Ablehnung,
        "Der Rechnungstyp der Stornorechnung ist nicht identisch mit dem Rechnungstyp der ursprünglichen Rechnung (Prüfschritt 30)"
    ),
    code!(
        "A04",
        E_0267,
        Ablehnung,
        "Der Abrechnungszeitraum bzw. das Ausführungsdatum der Stornorechnung ist nicht identisch mit dem der ursprünglichen Rechnung (Prüfschritt 40)"
    ),
    code!(
        "A05",
        E_0267,
        Ablehnung,
        "Mindestens ein Betrag der Stornorechnung passt nicht zu dem Betrag der ursprünglichen Rechnung (Prüfschritt 50)"
    ),
    code!(
        "A99",
        E_0267,
        Ablehnung,
        "Ablehnung Sonstiges (Prüfschritt 60)",
        bemerkung
    ),
];

// ── Nicht-Zahlungsavis prüfen — the Netzbetreiber's COMDIS 29001 ──────────────
//
// A Netzbetreiber whose invoice the Lieferant refused by REMADV either cancels
// it or answers with a COMDIS 29001 that says why it stands. Four lists carry
// that answer (COMDIS AHB 1.0h Kap. 9, S. 8, `SG3 AJT` DE 1082, each with
// `[27]` sender NB and `[25]` recipient LF):
//
// | Tree | DE 1082 | Invoice | Fundstelle (EBD 4.3) |
// |---|---|---|---|
// | `E_0452` | `S_0109` | Netznutzung Strom | Kap. 6.10.3–6.10.4, S. 157–159 |
// | `E_3035` | `G_0089` | Netznutzung Gas | Kap. 13.22.2–13.22.2.1, S. 760–762 |
// | `E_0504` | `E_0504` | sonstige Leistung Strom | Kap. 6.11.2, S. 229–235 |
// | `E_1008` | `E_1008` | sonstige Leistung, Sperrprozesse Gas | Kap. 18.1.2, S. 802–806 |
//
// `E_0452` and `E_3035` are headings without Prüfschritte: their codes are
// the Codelisten printed under them, and the Codeliste number is what DE 1082
// names ([`WIRE_CODELISTEN`]). The document prints no Cluster for any of the
// four; the codes are catalogued as `Ablehnung` because each one refuses the
// Lieferant's Nicht-Zahlungsavis, as `E_0567` does.
//
// The catalogue is carried so an inbound or outbound 29001 resolves to its
// wording; no walk in this crate decides one.

/// `E_0452` — Nicht-Zahlungsavis prüfen, Netznutzungsabrechnung Strom
/// (EBD 4.3 Kap. 6.10.3, S. 157). Its codes ride the wire as `S_0109`.
pub const EBD_NNA_NICHT_ZAHLUNGSAVIS: &str = "E_0452";
const E_0452: Option<&'static str> = Some(EBD_NNA_NICHT_ZAHLUNGSAVIS);

/// `S_0109` — the Codeliste DE 1082 names for an `E_0452` code
/// (EBD 4.3 Kap. 6.10.4, S. 157–159).
pub const NNA_NICHT_ZAHLUNGSAVIS_CODELISTE: &str = "S_0109";

/// `S_0103` — the Codeliste a Rechnungsposition of a Netznutzungsrechnung
/// Strom is refused from when its Leistungszeitraum ends by 01.01.2023
/// 00:00 Uhr, for which `E_0406` defines no Prüfschritte (EBD 4.3 Kap. 6.10.1,
/// S. 99; the list is Kap. 6.10.2, S. 156).
pub const NETZNUTZUNGSRECHNUNG_CODELISTE: &str = "S_0103";

/// `E_3035` — the Gas twin of `E_0452` (EBD 4.3 Kap. 13.22.2, S. 760). Its
/// codes ride the wire as `G_0089`.
pub const EBD_NNA_GAS_NICHT_ZAHLUNGSAVIS: &str = "E_3035";
const E_3035: Option<&'static str> = Some(EBD_NNA_GAS_NICHT_ZAHLUNGSAVIS);

/// `G_0089` — the Codeliste DE 1082 names for an `E_3035` code
/// (EBD 4.3 Kap. 13.22.2.1, S. 760–762).
pub const NNA_GAS_NICHT_ZAHLUNGSAVIS_CODELISTE: &str = "G_0089";

/// `G_0081` — the Codeliste a Netznutzungsrechnung Gas is refused from
/// (EBD 4.3 Kap. 13.22.1.1, S. 758–760).
pub const NETZNUTZUNGSRECHNUNG_GAS_CODELISTE: &str = "G_0081";

/// `E_0504` — Nicht-Zahlungsavis prüfen for a Rechnung einer sonstigen
/// Leistung Strom: Sperren, Verzugskosten or Blindarbeit (EBD 4.3 Kap. 6.11.2,
/// S. 229–235; PID-Übersicht 4.0 S. 36, Lfd. Nr. 21650). Prüfende Rolle: NB.
/// DE 1082 names the tree itself.
pub const EBD_SONSTIGE_LEISTUNG_NICHT_ZAHLUNGSAVIS: &str = "E_0504";
const E_0504: Option<&'static str> = Some(EBD_SONSTIGE_LEISTUNG_NICHT_ZAHLUNGSAVIS);

/// `E_1008` — Nicht-Zahlungsavis prüfen for a Rechnung einer sonstigen
/// Leistung in the Sperrprozesse Gas (EBD 4.3 Kap. 18.1.2, S. 802–806).
/// Prüfende Rolle: NB. DE 1082 names the tree itself.
pub const EBD_SONSTIGE_LEISTUNG_GAS_NICHT_ZAHLUNGSAVIS: &str = "E_1008";
const E_1008: Option<&'static str> = Some(EBD_SONSTIGE_LEISTUNG_GAS_NICHT_ZAHLUNGSAVIS);

/// The six codes of `S_0109`, catalogued under [`EBD_NNA_NICHT_ZAHLUNGSAVIS`].
///
/// `A99` obliges an `SG3 FTX+ACB` Freitext (COMDIS AHB 1.0h Kap. 9, S. 10,
/// Bedingung `[12]`). `Z58`–`Z62` oblige a Nachrichtenreferenz instead
/// (S. 8, Bedingung `[4]`), which is not a Bemerkung.
/// [`korrektheit_vorbedingung`] states which refusal each one answers.
pub const E_0452_CODES: &[AntwortCode] = &[
    code!("Z58", E_0452, Ablehnung, "Anmeldung wurde bestätigt"),
    code!(
        "Z59",
        E_0452,
        Ablehnung,
        "Abrechnungsbeginn entspricht bestätigtem Vertragsbeginn"
    ),
    code!(
        "Z60",
        E_0452,
        Ablehnung,
        "Abrechnungsende entspricht bestätigtem Vertragsende"
    ),
    code!("Z61", E_0452, Ablehnung, "NN-MSCONS wurde übersendet"),
    code!(
        "Z62",
        E_0452,
        Ablehnung,
        "Richtige Messwerte/Energiemengen wurden übersendet"
    ),
    code!(
        "A99",
        E_0452,
        Ablehnung,
        "Sonstiges (erfordert Erläuterung im Segment FTX)",
        bemerkung
    ),
];

/// The six codes of `G_0089`, catalogued under
/// [`EBD_NNA_GAS_NICHT_ZAHLUNGSAVIS`]. The names are `S_0109`'s; the
/// preconditions are not ([`korrektheit_vorbedingung`]).
///
/// `A99` obliges an `SG3 FTX+ACB` Freitext (COMDIS AHB 1.0h Kap. 9, S. 10,
/// Bedingung `[34]`).
pub const E_3035_CODES: &[AntwortCode] = &[
    code!("Z58", E_3035, Ablehnung, "Anmeldung wurde bestätigt"),
    code!(
        "Z59",
        E_3035,
        Ablehnung,
        "Abrechnungsbeginn entspricht bestätigtem Vertragsbeginn"
    ),
    code!(
        "Z60",
        E_3035,
        Ablehnung,
        "Abrechnungsende entspricht bestätigtem Vertragsende"
    ),
    code!("Z61", E_3035, Ablehnung, "NN-MSCONS wurde übersendet"),
    code!(
        "Z62",
        E_3035,
        Ablehnung,
        "Richtige Messwerte/Energiemengen wurden übersendet"
    ),
    code!(
        "A99",
        E_3035,
        Ablehnung,
        "Sonstiges (erfordert Erläuterung im Segment FTX)",
        bemerkung
    ),
];

/// The fifteen codes of `E_0504`, each tied to its Prüfschritt, in the
/// tree's order: Sperren (Prüfschritte 3–13), Verzugskosten (14–25) and
/// Blindarbeit (26–30).
///
/// `A05`, `A10`, `A11` and `A14` oblige an `SG3 FTX+ACB` Freitext — the tree's
/// „Hinweis: Es ist zu begründen, warum die Rechnung korrekt war." and COMDIS
/// AHB 1.0h Kap. 9, S. 10, Bedingung `[9]`. The AHB names a
/// Nachrichtenreferenz for `A01`–`A04`, `A06`, `A07`, `A09`, `A12` and `A15`
/// (S. 8, Bedingung `[5]`) and nothing for `A08` and `A13`.
pub const E_0504_CODES: &[AntwortCode] = &[
    code!(
        "A01",
        E_0504,
        Ablehnung,
        "Ein gültiges Preisblatt wurde versendet. (Prüfschritt 4)"
    ),
    code!(
        "A02",
        E_0504,
        Ablehnung,
        "Gültiger Sperrauftrag ist vorhanden (Prüfschritt 6)"
    ),
    code!(
        "A15",
        E_0504,
        Ablehnung,
        "Korrekte Artikel-ID für die Abrechnung eines stornierten Sperrauftrags wurde in der Rechnung angegeben (Prüfschritt 9)"
    ),
    code!(
        "A03",
        E_0504,
        Ablehnung,
        "Korrekte Artikel-ID wurde in der Rechnung angegeben (Prüfschritt 10)"
    ),
    code!(
        "A04",
        E_0504,
        Ablehnung,
        "Korrekter Preis zum gültigen Preisblatt wurde in der Rechnung angegeben (Prüfschritt 12)"
    ),
    code!(
        "A05",
        E_0504,
        Ablehnung,
        "Die Rechnung wird als korrekt angesehen (Prüfschritt 13)",
        bemerkung
    ),
    code!(
        "A06",
        E_0504,
        Ablehnung,
        "Gültiges Preisblatt wurde versendet. (Prüfschritt 15)"
    ),
    code!(
        "A07",
        E_0504,
        Ablehnung,
        "Gültige Rechnung ist vorhanden (Prüfschritt 18)"
    ),
    code!(
        "A08",
        E_0504,
        Ablehnung,
        "Es wurde für die Verzugskosten eine der beiden Artikel-ID verwendet (Prüfschritt 20)"
    ),
    code!(
        "A09",
        E_0504,
        Ablehnung,
        "Korrekter Preis wurde in der Rechnung abgerechnet (Prüfschritt 23)"
    ),
    code!(
        "A10",
        E_0504,
        Ablehnung,
        "Die Rechnung wird als korrekt angesehen (Prüfschritt 24)",
        bemerkung
    ),
    code!(
        "A11",
        E_0504,
        Ablehnung,
        "Die Rechnung wird als korrekt angesehen (Prüfschritt 25)",
        bemerkung
    ),
    code!(
        "A12",
        E_0504,
        Ablehnung,
        "Gültiges Preisblatt für Blindarbeit wurde versendet. (Prüfschritt 27)"
    ),
    code!(
        "A13",
        E_0504,
        Ablehnung,
        "Korrekte Artikel-ID wurde in der Rechnung angegeben (Prüfschritt 29)"
    ),
    code!(
        "A14",
        E_0504,
        Ablehnung,
        "Die Rechnung wird als korrekt angesehen (Prüfschritt 30)",
        bemerkung
    ),
];

/// The thirteen codes of `E_1008`, each tied to its Prüfschritt, in the
/// tree's order.
///
/// `A05`, `A10` and `A11` oblige an `SG3 FTX+ACB` Freitext — the tree's
/// „Hinweis: Es ist zu begründen, warum die Rechnung korrekt war." and COMDIS
/// AHB 1.0h Kap. 9, S. 10, Bedingung `[18]`. The AHB names a
/// Nachrichtenreferenz for `A01`–`A04`, `A06`, `A07`, `A09` and `A15`
/// (S. 8–9, Bedingung `[20]`) and nothing for `A08` and `A16`.
pub const E_1008_CODES: &[AntwortCode] = &[
    code!(
        "A16",
        E_1008,
        Ablehnung,
        "Abrechnung „Blindarbeit“ für Sparte Gas nicht relevant. (Prüfschritt 20)"
    ),
    code!(
        "A01",
        E_1008,
        Ablehnung,
        "Ein gültiges Preisblatt wurde versendet. (Prüfschritt 40)"
    ),
    code!(
        "A02",
        E_1008,
        Ablehnung,
        "Gültiger Sperrauftrag ist vorhanden (Prüfschritt 60)"
    ),
    code!(
        "A15",
        E_1008,
        Ablehnung,
        "Korrekte Artikel-ID für die Abrechnung eines stornierten Sperrauftrags wurde in der Rechnung angegeben (Prüfschritt 90)"
    ),
    code!(
        "A03",
        E_1008,
        Ablehnung,
        "Korrekte Artikel-ID wurde in der Rechnung angegeben (Prüfschritt 100)"
    ),
    code!(
        "A04",
        E_1008,
        Ablehnung,
        "Korrekter Preis zum gültigen Preisblatt wurde in der Rechnung angegeben (Prüfschritt 120)"
    ),
    code!(
        "A05",
        E_1008,
        Ablehnung,
        "Die Rechnung wird als korrekt angesehen (Prüfschritt 130)",
        bemerkung
    ),
    code!(
        "A06",
        E_1008,
        Ablehnung,
        "Gültiges Preisblatt wurde versendet. (Prüfschritt 150)"
    ),
    code!(
        "A07",
        E_1008,
        Ablehnung,
        "Gültige Rechnung ist vorhanden (Prüfschritt 180)"
    ),
    code!(
        "A08",
        E_1008,
        Ablehnung,
        "Es wurde für die Verzugskosten eine der beiden Artikel-ID verwendet (Prüfschritt 200)"
    ),
    code!(
        "A09",
        E_1008,
        Ablehnung,
        "Korrekter Preis wurde in der Rechnung abgerechnet (Prüfschritt 230)"
    ),
    code!(
        "A10",
        E_1008,
        Ablehnung,
        "Die Rechnung wird als korrekt angesehen (Prüfschritt 240)",
        bemerkung
    ),
    code!(
        "A11",
        E_1008,
        Ablehnung,
        "Die Rechnung wird als korrekt angesehen (Prüfschritt 250)",
        bemerkung
    ),
];

/// What a Codeliste's Bedingung column says about using one of its codes after
/// a refusal drawn from one particular list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KorrektheitVorbedingung {
    /// „Dieser Code ist nur zu verwenden, wenn in vorheriger REMADV zur
    /// Ablehnung der Zahlung" one of `codes` „verwendet wurde".
    NachAblehnung {
        /// The refusal codes of the previous REMADV this code answers.
        codes: &'static [&'static str],
        /// The subset after which the COMDIS names the Geschäftsvorfallnummer
        /// of the MSB's Energiemengen-MSCONS to the LF — „in der die
        /// Energiemengen übermittelt wurden, die der NB zur Erstellung des
        /// Lieferscheins verwendet hat" (`S_0109`, `Z61`, S. 158).
        energiemengen_mscons: &'static [&'static str],
    },
    /// The column prints „--" for this code: the document states no condition
    /// under which it answers a refusal from that list.
    NichtGenannt,
    /// „Dieser Code ist nur zu verwenden, wenn keiner der oben genannten Codes
    /// genutzt werden kann." (`A99`)
    KeinAndererCode,
}

impl KorrektheitVorbedingung {
    /// `true` when the column admits this code after `vorheriger_code`.
    ///
    /// [`Self::KeinAndererCode`] answers `false`: whether no other code fits is
    /// a judgement over the whole list, not over one previous code.
    #[must_use]
    pub fn beantwortet(self, vorheriger_code: &str) -> bool {
        match self {
            Self::NachAblehnung { codes, .. } => codes.contains(&vorheriger_code),
            Self::NichtGenannt | Self::KeinAndererCode => false,
        }
    }
}

const fn nach(codes: &'static [&'static str]) -> KorrektheitVorbedingung {
    KorrektheitVorbedingung::NachAblehnung {
        codes,
        energiemengen_mscons: &[],
    }
}

/// The Bedingung columns of `S_0109` and `G_0089`, as
/// `(tree, code, list the previous REMADV refused from, Bedingung)`.
///
/// `S_0109` prints two columns — „Bedingung bei Nutzung der Codes aus S_0103"
/// and „Bedingung bei Nutzung von Codes aus dem EBD E_0406" (EBD 4.3
/// Kap. 6.10.4, S. 157–159) — and `G_0089` one, „Bedingung bei Nutzung der
/// Codes aus G_0081" (Kap. 13.22.2.1, S. 760–762). `E_0504` and `E_1008` have no
/// such column: their Prüfschritte ask what the Lieferant refused for.
pub const KORREKTHEIT_VORBEDINGUNGEN: &[(&str, &str, &str, KorrektheitVorbedingung)] = &[
    // ── S_0109 after a refusal from S_0103 ───────────────────────────────────
    (
        EBD_NNA_NICHT_ZAHLUNGSAVIS,
        "Z58",
        NETZNUTZUNGSRECHNUNG_CODELISTE,
        KorrektheitVorbedingung::NichtGenannt,
    ),
    (
        EBD_NNA_NICHT_ZAHLUNGSAVIS,
        "Z59",
        NETZNUTZUNGSRECHNUNG_CODELISTE,
        nach(&["Z01"]),
    ),
    (
        EBD_NNA_NICHT_ZAHLUNGSAVIS,
        "Z60",
        NETZNUTZUNGSRECHNUNG_CODELISTE,
        nach(&["Z02"]),
    ),
    (
        EBD_NNA_NICHT_ZAHLUNGSAVIS,
        "Z61",
        NETZNUTZUNGSRECHNUNG_CODELISTE,
        nach(&["Z07"]),
    ),
    (
        EBD_NNA_NICHT_ZAHLUNGSAVIS,
        "Z62",
        NETZNUTZUNGSRECHNUNG_CODELISTE,
        nach(&["Z10"]),
    ),
    (
        EBD_NNA_NICHT_ZAHLUNGSAVIS,
        "A99",
        NETZNUTZUNGSRECHNUNG_CODELISTE,
        KorrektheitVorbedingung::KeinAndererCode,
    ),
    // ── S_0109 after a refusal from E_0406 ───────────────────────────────────
    (
        EBD_NNA_NICHT_ZAHLUNGSAVIS,
        "Z58",
        EBD_NETZNUTZUNGSRECHNUNG,
        nach(&["A01", "A02"]),
    ),
    (
        EBD_NNA_NICHT_ZAHLUNGSAVIS,
        "Z59",
        EBD_NETZNUTZUNGSRECHNUNG,
        KorrektheitVorbedingung::NichtGenannt,
    ),
    (
        EBD_NNA_NICHT_ZAHLUNGSAVIS,
        "Z60",
        EBD_NETZNUTZUNGSRECHNUNG,
        KorrektheitVorbedingung::NichtGenannt,
    ),
    (
        EBD_NNA_NICHT_ZAHLUNGSAVIS,
        "Z61",
        EBD_NETZNUTZUNGSRECHNUNG,
        KorrektheitVorbedingung::NachAblehnung {
            codes: &["A13", "A14", "A15", "A34"],
            energiemengen_mscons: &["A34"],
        },
    ),
    (
        EBD_NNA_NICHT_ZAHLUNGSAVIS,
        "Z62",
        EBD_NETZNUTZUNGSRECHNUNG,
        nach(&["A33", "A45", "A56"]),
    ),
    (
        EBD_NNA_NICHT_ZAHLUNGSAVIS,
        "A99",
        EBD_NETZNUTZUNGSRECHNUNG,
        KorrektheitVorbedingung::KeinAndererCode,
    ),
    // ── G_0089 after a refusal from G_0081 ───────────────────────────────────
    (
        EBD_NNA_GAS_NICHT_ZAHLUNGSAVIS,
        "Z58",
        NETZNUTZUNGSRECHNUNG_GAS_CODELISTE,
        nach(&["14"]),
    ),
    (
        EBD_NNA_GAS_NICHT_ZAHLUNGSAVIS,
        "Z59",
        NETZNUTZUNGSRECHNUNG_GAS_CODELISTE,
        nach(&["Z01"]),
    ),
    (
        EBD_NNA_GAS_NICHT_ZAHLUNGSAVIS,
        "Z60",
        NETZNUTZUNGSRECHNUNG_GAS_CODELISTE,
        nach(&["Z02"]),
    ),
    (
        EBD_NNA_GAS_NICHT_ZAHLUNGSAVIS,
        "Z61",
        NETZNUTZUNGSRECHNUNG_GAS_CODELISTE,
        nach(&["Z07"]),
    ),
    (
        EBD_NNA_GAS_NICHT_ZAHLUNGSAVIS,
        "Z62",
        NETZNUTZUNGSRECHNUNG_GAS_CODELISTE,
        nach(&["Z10"]),
    ),
    (
        EBD_NNA_GAS_NICHT_ZAHLUNGSAVIS,
        "A99",
        NETZNUTZUNGSRECHNUNG_GAS_CODELISTE,
        KorrektheitVorbedingung::KeinAndererCode,
    ),
];

/// What the Codeliste of `ebd` says about answering with `code` a REMADV that
/// refused from `ablehnung_aus` (`S_0103`, `E_0406` or `G_0081`).
///
/// `None` when the tree prints no Bedingung column (`E_0504`, `E_1008`), does not
/// publish the code, or names no column for that list — a Gas refusal is
/// never held against a Strom column.
#[must_use]
pub fn korrektheit_vorbedingung(
    ebd: &str,
    code: &str,
    ablehnung_aus: &str,
) -> Option<KorrektheitVorbedingung> {
    KORREKTHEIT_VORBEDINGUNGEN
        .iter()
        .find(|(tree, c, liste, _)| *tree == ebd && *c == code && *liste == ablehnung_aus)
        .map(|(_, _, _, bedingung)| *bedingung)
}

/// Every Codeliste this crate knows, keyed by its EBD id.
pub const CODELISTEN: &[(&str, &[AntwortCode])] = &[
    (EBD_ANMELDUNG_DIREKT_ABLEHNBAR, E_0622_CODES),
    (EBD_LIEFERBEGINN, E_0623_CODES),
    (EBD_ABMELDUNG_NB, E_0607_CODES),
    (EBD_NEUANLAGE, E_0608_CODES),
    (EBD_ANMELDUNG_DIREKT_ABLEHNBAR_GAS, E_3005_CODES),
    (EBD_LIEFERBEGINN_GAS, E_3007_CODES),
    (EBD_ABMELDUNG_GAS_NB, E_3019_CODES),
    (EBD_ABMELDUNG, E_0609_CODES),
    (EBD_BEENDIGUNG_ZUORDNUNG, E_0624_CODES),
    (EBD_KUENDIGUNG, E_0614_CODES),
    (EBD_KUENDIGUNG_GAS, E_3001_CODES),
    (EBD_ABMELDUNG_GAS, E_3002_CODES),
    (EBD_ABMELDUNGSANFRAGE_GAS, E_3020_CODES),
    (EBD_ANMELDUNG_EOG, E_0615_CODES),
    (EBD_ANMELDUNG_EOG_GAS, E_3008_CODES),
    (EBD_ANFRAGE_STAMMDATEN_LF_GAS, E_3013_CODES),
    (EBD_ANFRAGE_STAMMDATEN_MSB_GAS, E_3026_CODES),
    (CODELISTE_ANTWORT_ANFRAGE_BILA_NB_GAS, G_0034_CODES),
    (CODELISTE_ANTWORT_ANFRAGE_MALO_STRUKTUR_GAS, G_0035_CODES),
    (CODELISTE_ABLEHNUNG_ANFRAGE_MALO_STRUKTUR_GAS, G_0036_CODES),
    (CODELISTE_ANTWORT_ANFRAGE_BILA_LF_GAS, G_0038_CODES),
    (CODELISTE_ABLEHNUNG_ANFRAGE_BILA_LF_GAS, G_0039_CODES),
    (CODELISTE_ANTWORT_ANFRAGE_LF_GAS, G_0040_CODES),
    // GeLi Gas Antwort auf Änderung — keyed by the Codeliste the column names.
    (CODELISTE_ANTWORT_AENDERUNG_NB_GAS, G_0016_CODES),
    (CODELISTE_ANTWORT_BILA_AENDERUNG_NB_GAS, G_0019_CODES),
    (CODELISTE_ANTWORT_MALO_STRUKTUR_GAS, G_0022_CODES),
    (CODELISTE_ANTWORT_AENDERUNG_LF_GAS, G_0023_CODES),
    (CODELISTE_ANTWORT_BILA_AENDERUNG_LF_GAS, G_0025_CODES),
    (CODELISTE_ANTWORT_AENDERUNG_MSB_NB_GAS, G_0026_CODES),
    (CODELISTE_ANTWORT_AENDERUNG_MSB_LF_GAS, G_0027_CODES),
    (CODELISTE_ANTWORT_AENDERUNG_MSB_OHNE_LF_GAS, G_0030_CODES),
    ("E_0603", E_0603_CODES),
    ("E_0604", E_0604_CODES),
    ("E_0605", E_0605_CODES),
    ("E_0606", E_0606_CODES),
    (EBD_BESTELLUNG, E_0595_CODES),
    (EBD_RUECKMELDUNG_ABRECHNUNGSDATEN_UENB, E_0618_CODES),
    (EBD_BESTELLUNG_ABRECHNUNGSDATEN_UENB, E_0613_CODES),
    (EBD_GDA_STAMMDATEN_LF, E_0441_CODES),
    (EBD_GDA_STAMMDATEN_MSB, E_0443_CODES),
    (CODELISTE_GDA_STAMMDATEN_LF_GAS, G_0049_CODES),
    (EBD_GDA_STAMMDATEN_MSB_GAS, E_3004_CODES),
    (EBD_ANFRAGE_SPERRUNG_MSB, E_0488_CODES),
    (EBD_ANFRAGE_SPERRUNG_MSB_GAS, E_1001_CODES),
    (EBD_SPERRAUFTRAG_NB, E_0470_CODES),
    (EBD_SPERRAUFTRAG_NB_GAS, E_1000_CODES),
    (EBD_ENTSPERRAUFTRAG_NB, E_0497_CODES),
    (EBD_ENTSPERRAUFTRAG_NB_GAS, E_1004_CODES),
    (EBD_STORNIERUNG_SPERRAUFTRAG_NB, E_0468_CODES),
    (EBD_STORNIERUNG_SPERRAUFTRAG_NB_GAS, E_1006_CODES),
    (EBD_SPERRUNG_ERFOLGREICH_NB, E_0472_CODES),
    (EBD_SPERRUNG_ERFOLGREICH_NB_GAS, E_1003_CODES),
    (EBD_ENTSPERRUNG_ERFOLGREICH_NB, E_0499_CODES),
    (EBD_ENTSPERRUNG_ERFOLGREICH_NB_GAS, E_1005_CODES),
    (EBD_ABLEHNUNG_DES_MSB_NB, E_0501_CODES),
    (EBD_ABLEHNUNG_DES_MSB_NB_GAS, E_1002_CODES),
    (EBD_GDA_WERTE_MSB, E_0442_CODES),
    (EBD_ANFORDERUNG_WERT_NB, E_0219_CODES),
    (EBD_ANFORDERUNG_WERT_NB_MSB, E_0220_CODES),
    (EBD_ANFORDERUNG_WERT_LF, E_0221_CODES),
    (EBD_ANFORDERUNG_WERT_LF_MSB, E_0222_CODES),
    (EBD_ANFORDERUNG_WERT_MSB, E_0225_CODES),
    (EBD_REKLAMATION_WERTE_NB, E_0226_CODES),
    (EBD_REKLAMATION_WERTE_NB_MSB, E_0227_CODES),
    (EBD_REKLAMATION_WERTE_LF, E_0228_CODES),
    (EBD_REKLAMATION_WERTE_LF_MSB, E_0229_CODES),
    (EBD_REKLAMATION_WERTE_UENB, E_0230_CODES),
    (
        EBD_KONFIGURATION_ANFRAGE_NB,
        &configuration_request_codes(EBD_KONFIGURATION_ANFRAGE_NB),
    ),
    (
        EBD_KONFIGURATION_ANFRAGE_LF,
        &configuration_request_codes(EBD_KONFIGURATION_ANFRAGE_LF),
    ),
    (EBD_KONFIGURATION_BESTELLUNG, E_0526_CODES),
    (EBD_KONFIGURATION_BESTELLUNG_WEITERER_MSB, E_0527_CODES),
    (EBD_KONFIGURATION_BEENDIGUNG_WEITERER_MSB, E_0539_CODES),
    (EBD_KONFIGURATION_BESTELLUNG_NB, E_0523_CODES),
    (EBD_KONFIGURATION_BESTELLUNG_LF_MSB, E_0533_CODES),
    (EBD_KONFIGURATION_BEENDIGUNG_NB, E_0538_CODES),
    (EBD_KONFIGURATION_BEENDIGUNG_LF, E_0540_CODES),
    (EBD_KONFIGURATION_REKLAMATION_NB, E_0552_CODES),
    (EBD_KONFIGURATION_REKLAMATION_LF, E_0553_CODES),
    (EBD_KONFIGURATION_REKLAMATION_MSB, E_0554_CODES),
    (EBD_REKLAMATION_UEBERSICHT_NB_VOM_LF, E_0544_CODES),
    (EBD_REKLAMATION_UEBERSICHT_NB_VOM_MSB, E_0545_CODES),
    (EBD_REKLAMATION_UEBERSICHT_LF_VOM_NB, E_0546_CODES),
    (EBD_REKLAMATION_UEBERSICHT_LF_VOM_MSB, E_0547_CODES),
    (EBD_REKLAMATION_DEFINITION_NB_VOM_LF, E_0548_CODES),
    (EBD_REKLAMATION_DEFINITION_NB_VOM_MSB, E_0549_CODES),
    (EBD_REKLAMATION_DEFINITION_LF_VOM_NB, E_0550_CODES),
    (EBD_REKLAMATION_DEFINITION_LF_VOM_MSB, E_0551_CODES),
    (EBD_ABONNEMENT_ALLOKATIONSLISTE, E_0803_CODES),
    (EBD_NETZNUTZUNGSRECHNUNG, E_0406_CODES),
    // Nicht-Zahlungsavis prüfen — what the NB's COMDIS 29001 answers with.
    (EBD_NNA_NICHT_ZAHLUNGSAVIS, E_0452_CODES),
    (EBD_NNA_GAS_NICHT_ZAHLUNGSAVIS, E_3035_CODES),
    (EBD_SONSTIGE_LEISTUNG_NICHT_ZAHLUNGSAVIS, E_0504_CODES),
    (EBD_SONSTIGE_LEISTUNG_GAS_NICHT_ZAHLUNGSAVIS, E_1008_CODES),
    (EBD_MMM_RECHNUNG, E_0801_CODES),
    (EBD_AGGREGATE_MMM, E_0802_CODES),
    // WiM Strom — Messstellenbetrieb.
    (EBD_KUENDIGUNG_MSB, E_0200_CODES),
    (EBD_ANMELDUNG_MSB, E_0201_CODES),
    (EBD_ABMELDUNG_MSB, E_0202_CODES),
    (EBD_VERPFLICHTUNGSANFRAGE, E_0240_CODES),
    (EBD_WEITERVERPFLICHTUNG, E_0203_CODES),
    (EBD_GERAETEWECHSELABSICHT, E_0204_CODES),
    (EBD_BESTELLUNG_GERAETEUEBERNAHME, E_0247_CODES),
    (EBD_ERSTEINBAU_IMS, E_0233_CODES),
    (EBD_PREISBLATT_B_RECHNUNG_LF, E_0270_CODES),
    (EBD_PREISBLATT_B_RECHNUNG_NB, E_0273_CODES),
    (EBD_PREISBLATT_B_RECHNUNG_ERNEUT_LF, E_0276_CODES),
    (EBD_PREISBLATT_B_RECHNUNG_ERNEUT_NB, E_0277_CODES),
    (EBD_PREISBLATT_B_NICHT_ZAHLUNGSAVIS_LF, E_0271_CODES),
    (EBD_PREISBLATT_B_NICHT_ZAHLUNGSAVIS_NB, E_0274_CODES),
    (EBD_PREISBLATT_B_STORNO_LF, E_0272_CODES),
    (EBD_PREISBLATT_B_STORNO_NB, E_0275_CODES),
    (EBD_RECHNUNGSABWICKLUNG_ANGEBOT, E_0205_CODES),
    (EBD_RECHNUNGSABWICKLUNG_BEENDIGUNG_MSB, E_0206_CODES),
    (EBD_RECHNUNGSABWICKLUNG_ANFRAGE, E_0207_CODES),
    (EBD_RECHNUNGSABWICKLUNG_ANFRAGE_ANTWORT, E_0208_CODES),
    (EBD_RECHNUNGSABWICKLUNG_BEENDIGUNG_LF, E_0209_CODES),
    (EBD_TECHNIK_ANFRAGE_NB, E_0278_CODES),
    (EBD_TECHNIK_ANFRAGE_LF, E_0281_CODES),
    (EBD_TECHNIK_BESTELLUNG_NB, E_0279_CODES),
    (EBD_TECHNIK_BESTELLUNG_LF, E_0283_CODES),
    (EBD_TECHNIK_DURCHFUEHRUNG, E_0286_CODES),
    (EBD_BERECHNUNGSFORMEL, E_0218_CODES),
    (EBD_MESSLOKATIONSAENDERUNG_NB, E_0249_CODES),
    (EBD_MESSLOKATIONSAENDERUNG_LF, E_0250_CODES),
    (EBD_GESAMTVORGANG, E_0232_CODES),
    // WiM Gas — Messstellenbetrieb (EBD 4.3 Kap. 14).
    (EBD_KUENDIGUNG_MSB_GAS, E_2000_CODES),
    (EBD_ANMELDUNG_MSB_GAS, E_2002_CODES),
    (EBD_GESAMTVORGANG_GAS, E_2003_CODES),
    (EBD_WEITERVERPFLICHTUNG_GAS, E_2004_CODES),
    (EBD_ABMELDUNG_MSB_GAS, E_2005_CODES),
    (EBD_VERPFLICHTUNGSANFRAGE_GAS, E_2006_CODES),
    (EBD_GERAETEWECHSELABSICHT_GAS, E_2007_CODES),
    (EBD_BESTELLUNG_GERAETEUEBERNAHME_GAS, E_2011_CODES),
    // WiM Gas — Abrechnung (EBD 4.3 Kap. 14.7).
    (EBD_WIM_RECHNUNG_NB_GAS, E_2014_CODES),
    (EBD_WIM_RECHNUNG_MSBN_GAS, E_2015_CODES),
    (EBD_WIM_RECHNUNG_MELO_GAS, E_2016_CODES),
    (EBD_WIM_STORNO_GAS, E_2018_CODES),
    (EBD_WIM_STORNO_MSBN_GAS, E_2019_CODES),
    // WiM Strom Teil 2 — ESA Wertebestellung (Kap. 4.1–4.4).
    (EBD_ESA_ANFRAGE, E_0252_CODES),
    (EBD_ESA_BESTELLUNG, E_0256_CODES),
    (EBD_ESA_STORNIERUNG, E_0257_CODES),
    (EBD_ESA_BEENDIGUNG, E_0254_CODES),
    // WiM Strom Teil 2 — Abrechnung einer für den ESA erbrachten Leistung (Kap. 4.5).
    (EBD_ESA_RECHNUNG, E_0264_CODES),
    (EBD_ESA_NICHT_ZAHLUNGSAVIS, E_0265_CODES),
    (EBD_ESA_RECHNUNG_ERNEUT, E_0266_CODES),
    (EBD_ESA_STORNO_RECHNUNG, E_0267_CODES),
    // WiM Teil 1 — die MSB-Rechnung gegenüber dem NB (Kap. 8.14) und dem LF
    // (Kap. 8.13). Catalogued so an inbound REMADV resolves; no walk produces
    // them (see the section comment above).
    (EBD_MSB_RECHNUNG_LF, E_0210_CODES),
    (EBD_MSB_STORNO_LF, E_0243_CODES),
    (EBD_WIM_SERVICE_INVOICE, E_0259_CODES),
    (EBD_WIM_SERVICE_CANCELLATION, E_0261_CODES),
    (EBD_MSB_RECHNUNG_NB, E_0566_CODES),
    (EBD_MSB_NICHT_ZAHLUNGSAVIS_NB, E_0567_CODES),
    (EBD_MSB_RECHNUNG_ERNEUT_NB, E_0568_CODES),
    (EBD_MSB_STORNO_NB, E_0569_CODES),
];

/// The trees that publish **Ablehnungscodes only**, each paired with the tree
/// its Zustimmung comes from.
///
/// A „Prüfen, ob Anmeldung direkt ablehnbar" tree is a pre-check: it can refuse
/// a message but never agree to one. Surviving it means continuing into the
/// tree named here, which is where the Bestätigungscode is drawn from. Listing
/// the pairs makes the asymmetry a stated fact rather than a gap the
/// both-clusters invariant has to be silent about — and it is what a caller
/// needs to know to answer at all.
pub const VORPRUEFUNG_TREES: &[(&str, &str)] = &[
    (EBD_ANMELDUNG_DIREKT_ABLEHNBAR, EBD_LIEFERBEGINN),
    (EBD_ANMELDUNG_DIREKT_ABLEHNBAR_GAS, EBD_LIEFERBEGINN_GAS),
];

/// Trees that publish **Ablehnungscodes only**, because their positive answer
/// carries no code at all — paired with the reason.
///
/// This is a different shape from [`VORPRUEFUNG_TREES`]: there the Zustimmung
/// exists and lives in another tree; here the confirming Prüfidentifikator
/// simply has no Status-der-Antwort segment for a code to sit in, so the PID
/// alone is the agreement.
///
/// Adding a tree here is a claim about an AHB column. The test below holds it
/// to the consequence: such a tree must publish no Zustimmungscode.
pub const ABLEHNUNG_ONLY_TREES: &[(&str, &str)] = &[
    (
        EBD_NNA_NICHT_ZAHLUNGSAVIS,
        "COMDIS 29001: every S_0109 code upholds the refused invoice (COMDIS AHB 1.0h \
         Kap. 9, S. 8); an NB that accepts the refusal cancels the invoice instead",
    ),
    (
        EBD_NNA_GAS_NICHT_ZAHLUNGSAVIS,
        "COMDIS 29001: every G_0089 code upholds the refused invoice (COMDIS AHB 1.0h \
         Kap. 9, S. 8); an NB that accepts the refusal cancels the invoice instead",
    ),
    (
        EBD_SONSTIGE_LEISTUNG_NICHT_ZAHLUNGSAVIS,
        "COMDIS 29001: every code upholds the refused invoice; the other exit of each \
         deciding Prüfschritt sends the Storno der ursprünglichen Rechnung, which \
         carries no code (EBD 4.3 Kap. 6.11.2, S. 229–235)",
    ),
    (
        EBD_SONSTIGE_LEISTUNG_GAS_NICHT_ZAHLUNGSAVIS,
        "COMDIS 29001: every code upholds the refused invoice; the other exit of each \
         deciding Prüfschritt sends the Storno der ursprünglichen Rechnung, which \
         carries no code (EBD 4.3 Kap. 18.1.2, S. 802–806)",
    ),
    (
        EBD_WIM_SERVICE_INVOICE,
        "Approval uses an uncoded Zahlungsavis (EBD 4.3 ch. 8.15.1, p. 603).",
    ),
    (
        EBD_WIM_SERVICE_CANCELLATION,
        "Steps 70/80 end with approval or silence (EBD 4.3 ch. 8.15.3, pp. 605–606).",
    ),
    (
        EBD_AGGREGATE_MMM,
        "G_0080 belongs to REMADV 33002 (REMADV AHB 1.0a ch. 3.1.1, p. 10).",
    ),
    (
        EBD_MMM_RECHNUNG,
        "GS_002 belongs to REMADV 33002; 33001 carries no AJT (REMADV AHB 1.0a ch. 3.1.1, pp. 9–10).",
    ),
    (
        EBD_REKLAMATION_UEBERSICHT_NB_VOM_LF,
        "ORDRSP: every code refuses the Reklamation on 19123; a granted one is answered \
         by resending the Definition (EBD 4.3 Kap. 6.38.1)",
    ),
    (
        EBD_REKLAMATION_UEBERSICHT_NB_VOM_MSB,
        "ORDRSP: every code refuses the Reklamation on 19123; a granted one is answered \
         by resending the Definition (EBD 4.3 Kap. 6.39.1)",
    ),
    (
        EBD_REKLAMATION_UEBERSICHT_LF_VOM_NB,
        "ORDRSP: every code refuses the Reklamation on 19123; a granted one is answered \
         by resending the Definition (EBD 4.3 Kap. 6.40.1)",
    ),
    (
        EBD_REKLAMATION_UEBERSICHT_LF_VOM_MSB,
        "ORDRSP: every code refuses the Reklamation on 19123; a granted one is answered \
         by resending the Definition (EBD 4.3 Kap. 6.41.1)",
    ),
    (
        EBD_REKLAMATION_DEFINITION_NB_VOM_LF,
        "ORDRSP: every code refuses the Reklamation on 19123; a granted one is answered \
         by resending the Definition (EBD 4.3 Kap. 6.42.1)",
    ),
    (
        EBD_REKLAMATION_DEFINITION_NB_VOM_MSB,
        "ORDRSP: every code refuses the Reklamation on 19123; a granted one is answered \
         by resending the Definition (EBD 4.3 Kap. 6.43.1)",
    ),
    (
        EBD_REKLAMATION_DEFINITION_LF_VOM_NB,
        "ORDRSP: every code refuses the Reklamation on 19123; a granted one is answered \
         by resending the Definition (EBD 4.3 Kap. 6.44.1)",
    ),
    (
        EBD_REKLAMATION_DEFINITION_LF_VOM_MSB,
        "ORDRSP: every code refuses the Reklamation on 19123; a granted one is answered \
         by resending the Definition (EBD 4.3 Kap. 6.45.1)",
    ),
    (
        EBD_ABLEHNUNG_DES_MSB_NB,
        "IFTSTA 21039: the tree has one exit, the MSB's refusal passed on to the LF; an \
         MSB that agrees leads to the visit, which E_0472 reports (EBD 4.3 Kap. 6.12.3, \
         S. 244)",
    ),
    (
        EBD_ABLEHNUNG_DES_MSB_NB_GAS,
        "IFTSTA 21039: the tree has one exit, the MSB's refusal passed on to the LF; an \
         MSB that agrees leads to the visit, which E_1003 reports (EBD 4.3 Kap. 18.2.3, \
         S. 815)",
    ),
    (
        EBD_GDA_WERTE_MSB,
        "ORDRSP: the positive exit is „Werte versenden\u{201c} — MSCONS, no code; only \
         the Ablehnung rides ORDRSP 19102 (EBD 4.3 Kap. 6.25.2)",
    ),
    (
        EBD_ANFORDERUNG_WERT_NB,
        "ORDRSP: S_0073 lists only the Ablehnung of the 19007; the values ride MSCONS \
         (EBD 4.3 Kap. 8.18.1)",
    ),
    (
        EBD_ANFORDERUNG_WERT_NB_MSB,
        "ORDRSP: S_0074 lists only the Ablehnung of the 19007 (EBD 4.3 Kap. 8.18.2)",
    ),
    (
        EBD_ANFORDERUNG_WERT_LF,
        "ORDRSP: S_0075 lists only the Ablehnung of the 19007 (EBD 4.3 Kap. 8.19.1)",
    ),
    (
        EBD_ANFORDERUNG_WERT_LF_MSB,
        "ORDRSP: S_0074 lists only the Ablehnung of the 19007 (EBD 4.3 Kap. 8.19.2)",
    ),
    (
        EBD_ANFORDERUNG_WERT_MSB,
        "ORDRSP: S_0074 lists only the Ablehnung of the 19007 (EBD 4.3 Kap. 8.20.1)",
    ),
    (
        EBD_REKLAMATION_WERTE_NB,
        "ORDRSP: S_0076 lists only the Ablehnung der Reklamation 19114; a granted one \
         is answered with corrected values (EBD 4.3 Kap. 8.21.1)",
    ),
    (
        EBD_REKLAMATION_WERTE_NB_MSB,
        "ORDRSP: S_0077 lists only the Ablehnung der Reklamation 19114 (EBD 4.3 Kap. 8.21.2)",
    ),
    (
        EBD_REKLAMATION_WERTE_LF,
        "ORDRSP: S_0078 lists only the Ablehnung der Reklamation 19114 (EBD 4.3 Kap. 8.22.1)",
    ),
    (
        EBD_REKLAMATION_WERTE_LF_MSB,
        "ORDRSP: S_0077 lists only the Ablehnung der Reklamation 19114 (EBD 4.3 Kap. 8.22.2)",
    ),
    (
        EBD_REKLAMATION_WERTE_UENB,
        "ORDRSP: S_0079 lists only the Ablehnung der Reklamation 19114 (EBD 4.3 Kap. 8.23.1)",
    ),
    (
        EBD_ABONNEMENT_ALLOKATIONSLISTE,
        "ORDRSP: G_0001 lists only the Ablehnung 19110; the positive answer is the \
         MSCONS 13013 Allokationsliste (EBD 4.3 Kap. 11.1.1)",
    ),
    (
        CODELISTE_ABLEHNUNG_ANFRAGE_MALO_STRUKTUR_GAS,
        "UTILMD: G_0036 is the Ablehnung 44182's list; the Antwort 44181 draws its ZG2 \
         from G_0035 (UTILMD AHB Gas 1.2 Kap. 5.12.3, EBD 4.3 Kap. 13.13.1.1–2)",
    ),
    (
        CODELISTE_ABLEHNUNG_ANFRAGE_BILA_LF_GAS,
        "UTILMD: G_0039 is the Ablehnung 44152's list; the Antwort 44151 draws its ZG2 \
         from G_0038 (UTILMD AHB Gas 1.2 Kap. 5.12.5, EBD 4.3 Kap. 13.15.1.1–2)",
    ),
    (
        EBD_GDA_STAMMDATEN_LF,
        "UTILMD: the Zustimmung is „Stammdaten versenden\u{201c} — the UTILMD \
         55035/55095/55060, which carries no code from this tree; only the \
         Ablehnung rides ORDRSP 19101 (EBD 4.3 Kap. 6.25.1)",
    ),
    (
        EBD_GDA_STAMMDATEN_MSB,
        "UTILMD: the Zustimmung is „Stammdaten versenden\u{201c} — the UTILMD \
         55035/55095/55060, which carries no code from this tree; only the \
         Ablehnung rides ORDRSP 19101 (EBD 4.3 Kap. 6.26.1)",
    ),
    (
        CODELISTE_GDA_STAMMDATEN_LF_GAS,
        "UTILMD: G_0049 is the ORDRSP 19101's list; the positive exit of E_3003 is \
         the UTILMD 44035, which carries no code (EBD 4.3 Kap. 13.19.1.1)",
    ),
    (
        EBD_GDA_STAMMDATEN_MSB_GAS,
        "UTILMD: the Zustimmung is „Stammdaten versenden\u{201c} — the UTILMD 44060, \
         which carries no code from this tree; only the Ablehnung rides ORDRSP 19101 \
         (EBD 4.3 Kap. 13.20.1)",
    ),
    (
        EBD_ESA_ANFRAGE,
        "QUOTES: the 15003 Angebot carries no AJT at all — the priced offer is \
         the agreement (QUOTES AHB 1.1a Kap. 4.3)",
    ),
    (
        EBD_RECHNUNGSABWICKLUNG_ANGEBOT,
        "ORDERS: the Zustimmung is „Bestellung versenden\u{201c} — ORDERS 17005, which \
         carries no code; only the Ablehnung rides IFTSTA 21032 \
         (PID-Übersicht 4.0 rows 30920/30930)",
    ),
    (
        EBD_RECHNUNGSABWICKLUNG_ANFRAGE_ANTWORT,
        "ORDERS: the Zustimmung is „Bestellung versenden\u{201c} — ORDERS 17005, which \
         carries no code; only the Ablehnung rides IFTSTA 21032 \
         (PID-Übersicht 4.0 rows 31010/31020)",
    ),
    (
        EBD_RECHNUNGSABWICKLUNG_ANFRAGE,
        "QUOTES: the Zustimmung is the Angebot 15002, which carries no AJT; only \
         the Ablehnung rides IFTSTA 21033 (PID-Übersicht 4.0 rows 30990/31000)",
    ),
    (
        EBD_KONFIGURATION_ANFRAGE_NB,
        "QUOTES 15004 is the offer and IFTSTA 21033 carries the refusal (PID overview 4.0, pp. 39–40, rows 22530/22535).",
    ),
    (
        EBD_KONFIGURATION_ANFRAGE_LF,
        "QUOTES 15004 is the offer and IFTSTA 21033 carries the refusal (PID overview 4.0, p. 41, rows 22700/22710).",
    ),
    (
        EBD_TECHNIK_ANFRAGE_NB,
        "QUOTES: the Zustimmung is „Angebot versenden\u{201c} — QUOTES 15005, which \
         carries no AJT; only the Ablehnung rides IFTSTA 21033 \
         (PID-Übersicht 4.0 rows 36010/36020)",
    ),
    (
        EBD_TECHNIK_ANFRAGE_LF,
        "QUOTES: the Zustimmung is „Angebot versenden\u{201c} — QUOTES 15005, which \
         carries no AJT; only the Ablehnung rides IFTSTA 21033 \
         (PID-Übersicht 4.0 rows 36100/36110)",
    ),
    (
        EBD_TECHNIK_DURCHFUEHRUNG,
        "IFTSTA: success publishes no code („Stammdatenänderung vom MSB \
         ausgehend versenden\u{201c}); only the Gescheitert rides 21027 to the NB \
         resp. 21025 to the LF (PID-Übersicht 4.0 rows 30710/30770)",
    ),
    (
        EBD_NETZNUTZUNGSRECHNUNG,
        "REMADV: the Bestätigung 33001 carries no AJT at all (REMADV AHB 1.0a)",
    ),
    (
        EBD_GESAMTVORGANG,
        "IFTSTA: 21012 carries no STS+E01; only the Scheitermeldung 21011 names \
         E_0232 (PID-Übersicht 4.0 rows 30140/30150)",
    ),
    (
        EBD_GESAMTVORGANG_GAS,
        "IFTSTA: 21012 carries no STS+E01; only the Scheitermeldung 21011 names \
         E_2003 (PID-Übersicht 4.0 rows 39150/39160)",
    ),
    (
        EBD_WIM_RECHNUNG_NB_GAS,
        "REMADV: the Gas Zahlungsavis 33001 carries no AJT at all",
    ),
    (
        EBD_WIM_RECHNUNG_MSBN_GAS,
        "REMADV: the Gas Zahlungsavis 33001 carries no AJT at all",
    ),
    (
        EBD_WIM_RECHNUNG_MELO_GAS,
        "REMADV: the Gas Zahlungsavis 33001 carries no AJT at all",
    ),
    (
        EBD_WIM_STORNO_GAS,
        "REMADV: the Gas Zahlungsavis 33001 carries no AJT at all",
    ),
    (
        EBD_WIM_STORNO_MSBN_GAS,
        "REMADV: the Gas Zahlungsavis 33001 carries no AJT at all",
    ),
    (
        EBD_ESA_RECHNUNG,
        "REMADV: the Zustimmung at Prüfschritt 560 is the Zahlungsavis 33001, \
         which carries no AJT at all (REMADV AHB 1.0a Kap. 3.1.1)",
    ),
    (
        EBD_PREISBLATT_B_RECHNUNG_LF,
        "REMADV: the Zustimmung at Prüfschritt 560 is the Zahlungsavis 33001, \
         which carries no AJT at all (REMADV AHB 1.0a Kap. 3.1.1)",
    ),
    (
        EBD_PREISBLATT_B_RECHNUNG_NB,
        "REMADV: the Zustimmung at Prüfschritt 560 is the Zahlungsavis 33001, \
         which carries no AJT at all (REMADV AHB 1.0a Kap. 3.1.1)",
    ),
    (
        EBD_PREISBLATT_B_RECHNUNG_ERNEUT_LF,
        "REMADV: the Zustimmung at Prüfschritt 560 is the Zahlungsavis 33001, \
         which carries no AJT at all (REMADV AHB 1.0a Kap. 3.1.1)",
    ),
    (
        EBD_PREISBLATT_B_RECHNUNG_ERNEUT_NB,
        "REMADV: the Zustimmung at Prüfschritt 560 is the Zahlungsavis 33001, \
         which carries no AJT at all (REMADV AHB 1.0a Kap. 3.1.1)",
    ),
    (
        EBD_PREISBLATT_B_NICHT_ZAHLUNGSAVIS_LF,
        "COMDIS/INVOIC: „ja\u{201c} at Prüfschritt 10 publishes no code — the MSB \
         sends the Stornorechnung 31004 instead of an answer",
    ),
    (
        EBD_PREISBLATT_B_NICHT_ZAHLUNGSAVIS_NB,
        "COMDIS/INVOIC: „ja\u{201c} at Prüfschritt 10 publishes no code — the MSB \
         sends the Stornorechnung 31004 instead of an answer",
    ),
    (
        EBD_PREISBLATT_B_STORNO_LF,
        "REMADV: the Zustimmung at Prüfschritt 70 is the Zahlungsavis 33001, \
         which carries no AJT; Prüfschritte 70/80 also decide whether any \
         answer is due at all — see `storno_antwort_erforderlich`",
    ),
    (
        EBD_PREISBLATT_B_STORNO_NB,
        "REMADV: the Zustimmung at Prüfschritt 70 is the Zahlungsavis 33001, \
         which carries no AJT; Prüfschritte 70/80 also decide whether any \
         answer is due at all — see `storno_antwort_erforderlich`",
    ),
    (
        EBD_ESA_RECHNUNG_ERNEUT,
        "REMADV: the Zustimmung at Prüfschritt 560 is the Zahlungsavis 33001, \
         which carries no AJT at all (REMADV AHB 1.0a Kap. 3.1.1)",
    ),
    (
        EBD_MSB_RECHNUNG_LF,
        "REMADV: the Zustimmung at Prüfschritt 560 is the Zahlungsavis 33001, \
         which carries no AJT at all (REMADV AHB 1.0a Kap. 3.1.1)",
    ),
    (
        EBD_MSB_RECHNUNG_NB,
        "REMADV: the Zustimmung at Prüfschritt 560 is the Zahlungsavis 33001, \
         which carries no AJT at all (REMADV AHB 1.0a Kap. 3.1.1)",
    ),
    (
        EBD_MSB_RECHNUNG_ERNEUT_NB,
        "REMADV: the Zustimmung at Prüfschritt 560 is the Zahlungsavis 33001, \
         which carries no AJT at all (REMADV AHB 1.0a Kap. 3.1.1)",
    ),
    (
        EBD_MSB_NICHT_ZAHLUNGSAVIS_NB,
        "INVOIC: „ja\u{201c} at Prüfschritt 10 publishes no code — the MSB sends \
         the Storno der ursprünglichen Rechnung instead of an answer",
    ),
    (
        EBD_MSB_STORNO_LF,
        "REMADV: the Zustimmung at Prüfschritt 70 is the Zahlungsavis 33001, \
         which carries no AJT; Prüfschritte 70/80 also decide whether any \
         answer is due at all",
    ),
    (
        EBD_MSB_STORNO_NB,
        "REMADV: the Zustimmung at Prüfschritt 70 is the Zahlungsavis 33001, \
         which carries no AJT; Prüfschritte 70/80 also decide whether any \
         answer is due at all",
    ),
    (
        EBD_ESA_NICHT_ZAHLUNGSAVIS,
        "COMDIS: the positive exit sends the Stornorechnung 31004, not an \
         answer — only the refusal of the ESA's Ablehnung carries a code",
    ),
    (
        EBD_ESA_STORNO_RECHNUNG,
        "REMADV: Prüfschritt 70 confirms with the Zahlungsavis 33001, which \
         carries no AJT — and Prüfschritt 80 sends no answer at all",
    ),
];

/// Codelisten that publish **no Ablehnungscode**, with the reason: the column
/// that names one cannot refuse, or refuses under a sibling list and PID.
///
/// Adding a list here is a claim about an AHB column. The test below holds it
/// to the consequence: such a list must publish no Ablehnungscode.
pub const ZUSTIMMUNG_ONLY_CODELISTEN: &[(&str, &str)] = &[
    (
        CODELISTE_ANTWORT_ANFRAGE_MALO_STRUKTUR_GAS,
        "UTILMD: G_0035 is the Antwort 44181's list; the refusal is the Ablehnung 44182 \
         under G_0036 (UTILMD AHB Gas 1.2 Kap. 5.12.3, EBD 4.3 Kap. 13.13.1.1–2)",
    ),
    (
        CODELISTE_ANTWORT_AENDERUNG_NB_GAS,
        "UTILMD: the Antwort 44115 to a nicht bilanzierungsrelevante Änderung vom NB has \
         no Ablehnung — G_0016 publishes E15 alone (EBD 4.3 Kap. 13.10.1.1, 13.10.2.1)",
    ),
    (
        CODELISTE_ANTWORT_AENDERUNG_LF_GAS,
        "UTILMD: the Antwort 44111 to a nicht bilanzierungsrelevante Änderung vom LF — \
         G_0023 publishes E15 alone (EBD 4.3 Kap. 13.11.1.1)",
    ),
    (
        CODELISTE_ANTWORT_AENDERUNG_MSB_NB_GAS,
        "UTILMD: the NB's Antwort 44119/44161 to the MSB's Änderung — G_0026 publishes \
         E15 alone (EBD 4.3 Kap. 13.12.1.1)",
    ),
    (
        CODELISTE_ANTWORT_AENDERUNG_MSB_LF_GAS,
        "UTILMD: the LF's Antwort 44119 to the forwarded 44117 — G_0027 publishes E15 \
         alone (EBD 4.3 Kap. 13.12.2.1)",
    ),
    (
        CODELISTE_ANTWORT_AENDERUNG_MSB_OHNE_LF_GAS,
        "UTILMD: the LF's Antwort 44161 to the forwarded 44160 — G_0030 publishes E15 \
         alone (EBD 4.3 Kap. 13.12.2.2)",
    ),
];

/// `true` when `codeliste` is declared [`ZUSTIMMUNG_ONLY_CODELISTEN`].
#[must_use]
pub fn ist_zustimmung_only(codeliste: &str) -> bool {
    ZUSTIMMUNG_ONLY_CODELISTEN
        .iter()
        .any(|(id, _)| *id == codeliste)
}

// ── Which tree checks which invoice ──────────────────────────────────────────

/// The decisions published for one invoice Use-Case.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RechnungspruefungTrees {
    /// The recipient's check of the invoice (REMADV 33001 / 33003 / 33004).
    pub rechnung: &'static str,
    /// The issuer's check of the recipient's refusal (COMDIS 29001).
    pub nicht_zahlungsavis: Option<&'static str>,
    /// The recipient's second look, after that COMDIS. `None` where the
    /// Use-Case publishes no second round.
    pub erneut: Option<&'static str>,
    /// „Prüfen, ob Antwort auf Stornierung erforderlich" (REMADV 33001 / 33002
    /// / none at all).
    pub storno: &'static str,
}

/// What the MSB is billing on PID 31009.
///
/// The recipient's Marktrolle is **not enough** to pick the tree, and this is
/// the fact that completes it. WiM Strom Teil 1 gives the MSB two invoices to
/// the same counterparties, and the BDEW *AWH Prozesse zur Änderung der Technik
/// an Lokationen* adds a third pair on the very same Prüfidentifikator:
///
/// | Empfänger | Was abgerechnet wird | Rechnung | Fundstelle |
/// |---|---|---|---|
/// | NB | Messstellenbetrieb mit iMS | `E_0566` | WiM Teil 1 Kap. 6 |
/// | NB | Leistungen des **Preisblatts B** | `E_0273` | AWH Kap. 9.4 |
/// | LF | Messstellenbetrieb | `E_0210` | WiM Teil 1 Kap. 3.6.3.8 |
/// | LF | Leistungen des **Preisblatts B** | `E_0270` | AWH Kap. 9.3 |
/// | ESA | eine für den ESA erbrachte Leistung | `E_0264` | WiM Teil 2 Kap. 4.5 |
///
/// The wire does not label it: INVOIC AHB 1.0b carries only `SG1 RFF+Z13`
/// with the PID. What separates them is which Preisblatt the positions' Artikel-IDs
/// come from — `SG26 LIN` DE 7140, Bedingung `[520]` „Es sind nur die Artikel-IDs
/// aus dem Preisblatt erlaubt" — and the Preisblatt B is transmitted separately
/// as PRICAT 27002 („Preisblatt Technik", `E_0270` Prüfschritt 80). A recipient
/// that holds one Preisblatt per MSB per kind can decide it; one that cannot
/// must escalate rather than guess, because `A02` is a Kopf-Ablehnung in one
/// tree and a Positions-Ablehnung in the other.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum MsbRechnungsgegenstand {
    /// The Messstellenbetrieb itself — the ordinary WiM Teil 1 invoice.
    #[default]
    Messstellenbetrieb,
    /// A Leistung of the MSB's Preisblatt B, ordered through the AWH „Änderung
    /// der Technik an Lokationen" and billed against the confirmed Bestellung.
    PreisblattB,
}

/// The Entscheidungsbäume that check an inbound INVOIC, by Prüfidentifikator,
/// **recipient Marktrolle** and what is being billed.
///
/// PID 31009 alone carries **five** Use-Cases with five different quartets, and
/// the message body says which one nowhere. Two facts together identify it:
/// BDEW Allgemeine Festlegungen Kap. 2.13 gives every Marktrolle its own MP-ID, so
/// the recipient narrows it to at most two, and
/// [`MsbRechnungsgegenstand`] picks between those.
///
/// | PID | Empfänger | Gegenstand | Rechnung | Nicht-Zahlungsavis | erneut | Storno | Fundstelle |
/// |---|---|---|---|---|---|---|---|
/// | 31001/31002 (Strom) | LF | — | `E_0406` | `E_0452` | `E_0407` | `E_0459` | EBD 4.3 Kap. 6.10 |
/// | 31005/31006 (Strom/Gas) | LF | — | `E_0801` | — | — | `E_0804` | Kap. 11.2, S. 697–702 |
/// | 31009 | **ESA** | — | `E_0264` | `E_0265` | `E_0266` | `E_0267` | Kap. 8.27 |
/// | 31009 | NB | Messstellenbetrieb | `E_0566` | `E_0567` | `E_0568` | `E_0569` | Kap. 8.14 |
/// | 31009 | NB | **Preisblatt B** | `E_0273` | `E_0274` | `E_0277` | `E_0275` | Kap. 9.4 |
/// | 31009 | LF | Messstellenbetrieb | `E_0210` | `E_0211` | — | `E_0243` | Kap. 8.13 |
/// | 31009 | LF | **Preisblatt B** | `E_0270` | `E_0271` | `E_0276` | `E_0272` | Kap. 9.3 |
/// | 31003 Strom | NB / MSBN | — | `E_0259` | `E_0260` | — | `E_0261` | Kap. 8.15 |
///
/// The ESA row ignores the Gegenstand: an ESA has no Preisblatt B — its prices
/// come from the accepted QUOTES 15003, not from a PRICAT.
///
/// Returns `None` for a PID this catalogue does not cover — a Gas invoice
/// (whose trees `mako_wim::invoic::gas_ablehnungs_ebd` resolves by who refuses
/// whose invoice) or the Sparte-neutral Storno 31004, which belongs to
/// whichever Use-Case issued the invoice it cancels.
#[must_use]
pub const fn rechnungspruefung(
    sector: Option<mako_fristen::Sparte>,
    pid: u32,
    empfaenger: mako_fristen::vorlauf::RechnungEmpfaenger,
    gegenstand: MsbRechnungsgegenstand,
) -> Option<RechnungspruefungTrees> {
    use mako_fristen::vorlauf::RechnungEmpfaenger as R;
    if matches!(pid, 31_001..=31_003) && !matches!(sector, Some(mako_fristen::Sparte::Strom))
        || pid == 31_009 && matches!(sector, Some(mako_fristen::Sparte::Gas))
    {
        return None;
    }
    match (pid, empfaenger, gegenstand) {
        // Netznutzungsabrechnung — the only Strom quartet whose codes this
        // crate carries beyond the ESA one (see [`E_0406_CODES`]).
        (31_001 | 31_002, _, _) => Some(RechnungspruefungTrees {
            rechnung: EBD_NETZNUTZUNGSRECHNUNG,
            nicht_zahlungsavis: Some(EBD_NNA_NICHT_ZAHLUNGSAVIS),
            erneut: Some("E_0407"),
            storno: "E_0459",
        }),
        (31_005 | 31_006, R::LieferantOderMsb, _) => Some(RechnungspruefungTrees {
            rechnung: EBD_MMM_RECHNUNG,
            nicht_zahlungsavis: None,
            erneut: None,
            storno: "E_0804",
        }),
        // Abrechnung einer für den ESA erbrachten Leistung (WiM Teil 2 Kap. 4.5).
        (31_009, R::Esa, _) => Some(RechnungspruefungTrees {
            rechnung: EBD_ESA_RECHNUNG,
            nicht_zahlungsavis: Some(EBD_ESA_NICHT_ZAHLUNGSAVIS),
            erneut: Some(EBD_ESA_RECHNUNG_ERNEUT),
            storno: EBD_ESA_STORNO_RECHNUNG,
        }),
        // Rechnung Messstellenbetrieb mit iMS gegenüber dem NB (WiM Teil 1 Kap. 6).
        (31_009, R::Netzbetreiber, MsbRechnungsgegenstand::Messstellenbetrieb) => {
            Some(RechnungspruefungTrees {
                rechnung: EBD_MSB_RECHNUNG_NB,
                nicht_zahlungsavis: Some(EBD_MSB_NICHT_ZAHLUNGSAVIS_NB),
                erneut: Some(EBD_MSB_RECHNUNG_ERNEUT_NB),
                storno: EBD_MSB_STORNO_NB,
            })
        }
        // Abrechnung Leistungen des Preisblatts B zwischen MSB und NB
        // (AWH Änderung der Technik an Lokationen, EBD 4.3 Kap. 9.4).
        (31_009, R::Netzbetreiber, MsbRechnungsgegenstand::PreisblattB) => {
            Some(RechnungspruefungTrees {
                rechnung: EBD_PREISBLATT_B_RECHNUNG_NB,
                nicht_zahlungsavis: Some(EBD_PREISBLATT_B_NICHT_ZAHLUNGSAVIS_NB),
                erneut: Some(EBD_PREISBLATT_B_RECHNUNG_ERNEUT_NB),
                storno: EBD_PREISBLATT_B_STORNO_NB,
            })
        }
        // Abrechnung Messstellenbetrieb gegenüber dem LF (WiM Teil 1 Kap. 3.6.3.8).
        //
        // `E_0211` is a heading with no tree under it: Kap. 8.13.2 states
        // „Derzeit ist für diese Entscheidung kein Entscheidungsbaum notwendig,
        // da keine Antwort gegeben wird". It is named because the quartet has
        // that slot, not because anything is answered from it.
        (31_009, R::LieferantOderMsb, MsbRechnungsgegenstand::Messstellenbetrieb) => {
            Some(RechnungspruefungTrees {
                rechnung: EBD_MSB_RECHNUNG_LF,
                nicht_zahlungsavis: Some("E_0211"),
                erneut: None,
                storno: EBD_MSB_STORNO_LF,
            })
        }
        // Abrechnung Leistungen des Preisblatts B zwischen MSB und LF
        // (AWH Änderung der Technik an Lokationen, EBD 4.3 Kap. 9.3).
        (31_009, R::LieferantOderMsb, MsbRechnungsgegenstand::PreisblattB) => {
            Some(RechnungspruefungTrees {
                rechnung: EBD_PREISBLATT_B_RECHNUNG_LF,
                nicht_zahlungsavis: Some(EBD_PREISBLATT_B_NICHT_ZAHLUNGSAVIS_LF),
                erneut: Some(EBD_PREISBLATT_B_RECHNUNG_ERNEUT_LF),
                storno: EBD_PREISBLATT_B_STORNO_LF,
            })
        }
        // Abrechnung von Dienstleistungen im Messwesen (WiM Teil 1 Kap. 3.7).
        (31_003, _, _) => Some(RechnungspruefungTrees {
            rechnung: EBD_WIM_SERVICE_INVOICE,
            nicht_zahlungsavis: Some("E_0260"),
            erneut: None,
            storno: EBD_WIM_SERVICE_CANCELLATION,
        }),
        _ => None,
    }
}

/// `true` when `ebd` publishes Ablehnungscodes only — see [`ABLEHNUNG_ONLY_TREES`].
#[must_use]
pub fn ist_ablehnung_only(ebd: &str) -> bool {
    ABLEHNUNG_ONLY_TREES.iter().any(|(id, _)| *id == ebd)
}

/// The tree a Vorprüfung hands a surviving message to, if `ebd` is one.
#[must_use]
pub fn zustimmung_tree_of(ebd: &str) -> Option<&'static str> {
    VORPRUEFUNG_TREES
        .iter()
        .find(|(vor, _)| *vor == ebd)
        .map(|(_, ok)| *ok)
}

/// Look a code up inside the EBD that publishes it.
///
/// Returns `None` when the code is not in *that* tree — which is the check that
/// keeps an `E_0624` code off an `E_0609` answer.
#[must_use]
pub fn lookup(ebd: &str, code: &str) -> Option<&'static AntwortCode> {
    CODELISTEN
        .iter()
        .find(|(id, _)| *id == ebd)
        .and_then(|(_, codes)| codes.iter().find(|c| c.code == code))
}

/// Read a code off the wire: `codeliste` is what DE 1131 / DE 1082 carried.
///
/// An `E_` number is the tree itself, as for every GPKE and GeLi Gas answer —
/// the MaBiS trees included, where the `role-mabis` catalogue is built. An
/// `S_`/`G_` Codeliste is resolved back through [`WIRE_CODELISTEN`] to the tree
/// that publishes through it and the cluster it stands for — a WiM answer
/// carries `S_0090`, which no tree is named, so [`lookup`] alone finds nothing.
///
/// `None` when the list is unknown, when the code is not published in it, or
/// when one list serves two trees that word the code differently: a reader is
/// never handed another tree's meaning.
#[must_use]
pub fn lies(codeliste: &str, code: &str) -> Option<&'static AntwortCode> {
    if let Some(direct) = lookup(codeliste, code) {
        return Some(direct);
    }
    #[cfg(feature = "role-mabis")]
    if let Some(mabis) = crate::mabis::codes::lookup(codeliste, code) {
        return Some(mabis);
    }
    let mut found: Option<&'static AntwortCode> = None;
    for (ebd, zustimmung, ablehnung) in WIRE_CODELISTEN {
        let cluster = if *zustimmung == codeliste && *ablehnung == codeliste {
            None
        } else if *zustimmung == codeliste {
            Some(Cluster::Zustimmung)
        } else if *ablehnung == codeliste {
            Some(Cluster::Ablehnung)
        } else {
            continue;
        };
        let Some(hit) = lookup(ebd, code).filter(|c| cluster.is_none_or(|k| c.cluster == k)) else {
            continue;
        };
        match found {
            Some(earlier) if earlier.bedeutung != hit.bedeutung => return None,
            _ => found = Some(hit),
        }
    }
    found
}

/// Every code `ebd` publishes in `cluster`, in the catalogue's order.
///
/// What an operator may answer with: a refusal draws from the tree's
/// Ablehnungs-Cluster, a confirmation from its Zustimmungs-Cluster (the AHB
/// restricts each answer PID to one cluster — see the module docs). Empty when
/// the tree is not in [`CODELISTEN`] or publishes nothing in that cluster —
/// `E_0622` has no Zustimmung; ask [`zustimmung_tree_of`] for the tree that has.
pub fn codes_im_cluster(
    ebd: &str,
    cluster: Cluster,
) -> impl Iterator<Item = &'static AntwortCode> + use<> {
    codes_von(ebd).iter().filter(move |c| c.cluster == cluster)
}

/// Every code `ebd` publishes, in the catalogue's order; empty when the tree is
/// not in [`CODELISTEN`].
#[must_use]
pub fn codes_von(ebd: &str) -> &'static [AntwortCode] {
    CODELISTEN
        .iter()
        .find(|(id, _)| *id == ebd)
        .map_or(&[][..], |(_, codes)| *codes)
}

#[cfg(test)]
mod tests {
    #[test]
    fn shared_invoice_pids_require_a_known_strom_sector_for_the_strom_tree() {
        for pid in [31_001, 31_002, 31_003] {
            for sector in [Some(mako_fristen::Sparte::Gas), None] {
                assert!(
                    rechnungspruefung(
                        sector,
                        pid,
                        mako_fristen::vorlauf::RechnungEmpfaenger::Netzbetreiber,
                        MsbRechnungsgegenstand::Messstellenbetrieb
                    )
                    .is_none()
                );
            }
        }
    }

    #[test]
    fn configuration_refusals_name_the_requesters_tree() {
        for tree in [EBD_KONFIGURATION_ANFRAGE_NB, EBD_KONFIGURATION_ANFRAGE_LF] {
            for code in ["A01", "A02", "A03", "A04", "A05", "A06", "A07", "A99"] {
                let reason = lookup(tree, code).expect("configuration request refusal");
                assert_eq!(reason.ist_zustimmung(), Some(false));
                assert_eq!(reason.wire_codeliste(), Some(tree));
                assert_eq!(reason.braucht_bemerkung, code == "A99");
                assert_eq!(reason.bedeutung.contains("01.04.2027 00:00"), code == "A99");
            }
        }
    }

    #[test]
    fn gas_registration_and_ersatzversorgung_have_distinct_refusals() {
        for (tree, other, codes) in [
            (EBD_LIEFERBEGINN_GAS, EBD_ANMELDUNG_EOG_GAS, ["A03", "ZE2"]),
            (EBD_ANMELDUNG_EOG_GAS, EBD_LIEFERBEGINN_GAS, ["Z30", "ZI7"]),
        ] {
            for code in codes {
                assert_eq!(
                    lookup(tree, code).map(|entry| entry.cluster),
                    Some(Cluster::Ablehnung)
                );
                assert!(lookup(other, code).is_none());
            }
        }
    }

    #[test]
    fn a_wire_codeliste_reads_through_the_tree_that_publishes_it() {
        // An `E_` number is the tree.
        let a02 = lies(EBD_ANMELDUNG_DIREKT_ABLEHNBAR, "A02").expect("E_0622 publishes A02");
        assert_eq!(a02.ebd, Some(EBD_ANMELDUNG_DIREKT_ABLEHNBAR));
        // A WiM answer names the Codeliste, which no tree is called.
        let (ebd, _, ablehnung) = WIRE_CODELISTEN
            .iter()
            .find(|(e, _, _)| *e == EBD_KUENDIGUNG_MSB)
            .expect("the Kündigung MSB tree rides on S_ lists");
        let code = codes_im_cluster(ebd, Cluster::Ablehnung)
            .next()
            .expect("the tree publishes an Ablehnung")
            .code;
        let read = lies(ablehnung, code).expect("the Ablehnungs-Codeliste resolves");
        assert_eq!(read.ebd, Some(*ebd));
        assert_eq!(read.cluster, Cluster::Ablehnung);
        // The Zustimmungs-Codeliste does not lend the Ablehnung its wording.
        let (_, zustimmung, _) = WIRE_CODELISTEN
            .iter()
            .find(|(e, _, _)| *e == EBD_KUENDIGUNG_MSB)
            .expect("listed");
        assert!(lies(zustimmung, code).is_none_or(|c| c.cluster == Cluster::Zustimmung));
        // An unknown list and an unpublished code read nothing.
        assert!(lies("S_9999", "A01").is_none());
        assert!(lies(EBD_ANMELDUNG_DIREKT_ABLEHNBAR, "Z99").is_none());
    }
    use super::*;

    /// A COMDIS 29001 from a Netzbetreiber names `S_0109`, `G_0089`, `E_0504`
    /// or `E_1008` in `SG3 AJT` DE 1082 (COMDIS AHB 1.0h Kap. 9, S. 8). Each must
    /// resolve to its wording, or the reason an invoice stands is an opaque
    /// string to the Lieferant who has to decide whether to pay it.
    #[test]
    fn the_netznutzung_correctness_lists_are_catalogued() {
        for (tree, wire, codes) in [
            (
                EBD_NNA_NICHT_ZAHLUNGSAVIS,
                "S_0109",
                &["Z58", "Z59", "Z60", "Z61", "Z62", "A99"][..],
            ),
            (
                EBD_NNA_GAS_NICHT_ZAHLUNGSAVIS,
                "G_0089",
                &["Z58", "Z59", "Z60", "Z61", "Z62", "A99"][..],
            ),
            (
                EBD_SONSTIGE_LEISTUNG_NICHT_ZAHLUNGSAVIS,
                "E_0504",
                &[
                    "A01", "A02", "A15", "A03", "A04", "A05", "A06", "A07", "A08", "A09", "A10",
                    "A11", "A12", "A13", "A14",
                ][..],
            ),
            (
                EBD_SONSTIGE_LEISTUNG_GAS_NICHT_ZAHLUNGSAVIS,
                "E_1008",
                &[
                    "A16", "A01", "A02", "A15", "A03", "A04", "A05", "A06", "A07", "A08", "A09",
                    "A10", "A11",
                ][..],
            ),
        ] {
            let carried: Vec<&str> = codes_im_cluster(tree, Cluster::Ablehnung)
                .map(|c| c.code)
                .collect();
            assert_eq!(carried, codes, "{tree}");
            assert!(ist_ablehnung_only(tree), "{tree}");
            for code in codes {
                let entry = lookup(tree, code).expect("published code");
                assert_eq!(entry.ebd, Some(tree));
                // DE 1082 carries the Codeliste, never the heading `E_0452`.
                assert_eq!(entry.wire_codeliste(), Some(wire), "{tree} {code}");
                assert_eq!(lies(wire, code), Some(entry), "{wire} {code}");
            }
        }
        assert_eq!(
            lookup("E_0452", "Z61").map(|c| c.bedeutung),
            Some("NN-MSCONS wurde übersendet")
        );
        assert_eq!(
            lies("G_0089", "Z58").map(|c| c.bedeutung),
            Some("Anmeldung wurde bestätigt")
        );
        assert!(
            lookup("E_1008", "A15")
                .expect("published")
                .bedeutung
                .contains("stornierten Sperrauftrags")
        );
        assert_eq!(wire_codeliste("E_0452", Cluster::Ablehnung), Some("S_0109"));
        assert_eq!(wire_codeliste("E_1008", Cluster::Ablehnung), None);
        assert_eq!(wire_codeliste("E_0504", Cluster::Ablehnung), None);
        // Blindarbeit is a Strom category: `E_0504` answers it with `A12`–`A14`,
        // `E_1008` rules it out with `A16`.
        assert_eq!(
            lies("E_0504", "A12").map(|c| c.bedeutung),
            Some("Gültiges Preisblatt für Blindarbeit wurde versendet. (Prüfschritt 27)")
        );
        assert!(lies("E_0504", "A16").is_none());
        assert!(lies("E_1008", "A12").is_none());
        // `S_0109` has no `A01`: that is an `E_0406` code its Bedingung quotes.
        assert!(lies("S_0109", "A01").is_none());
        // The Freitext the AHB makes Muss: `[12]`, `[34]`, `[9]` and `[18]`.
        for (tree, code, freitext) in [
            ("E_0452", "A99", true),
            ("E_0452", "Z61", false),
            ("E_3035", "A99", true),
            ("E_0504", "A05", true),
            ("E_0504", "A10", true),
            ("E_0504", "A11", true),
            ("E_0504", "A14", true),
            ("E_0504", "A08", false),
            ("E_0504", "A13", false),
            ("E_0504", "A12", false),
            ("E_1008", "A05", true),
            ("E_1008", "A10", true),
            ("E_1008", "A11", true),
            ("E_1008", "A08", false),
            ("E_1008", "A16", false),
            ("E_1008", "A01", false),
        ] {
            assert_eq!(
                lookup(tree, code).map(|c| c.braucht_bemerkung),
                Some(freitext),
                "{tree} {code}"
            );
        }
    }

    /// A correctness code answers one particular refusal: `Z58` after an
    /// `E_0406` `A01` tells the Lieferant its Anmeldung was confirmed, and
    /// `Z61` after an `A13` — „Dem LF liegt zur Rechnung kein Lieferschein
    /// vor." (EBD 4.3 Kap. 6.10.1, S. 111, Prüfschritt 55) — that the
    /// NN-MSCONS was sent.
    #[test]
    fn a_correctness_code_names_the_refusal_it_answers() {
        use KorrektheitVorbedingung::{KeinAndererCode, NachAblehnung, NichtGenannt};
        let strom = |code, liste| korrektheit_vorbedingung("E_0452", code, liste);
        // „Bedingung bei Nutzung von Codes aus dem EBD E_0406".
        for (code, after) in [
            ("Z58", &["A01", "A02"][..]),
            ("Z61", &["A13", "A14", "A15", "A34"][..]),
            ("Z62", &["A33", "A45", "A56"][..]),
        ] {
            let Some(NachAblehnung { codes, .. }) = strom(code, "E_0406") else {
                panic!("{code} states its E_0406 refusals");
            };
            assert_eq!(codes, after, "{code}");
        }
        assert_eq!(strom("Z59", "E_0406"), Some(NichtGenannt));
        assert_eq!(strom("Z60", "E_0406"), Some(NichtGenannt));
        assert_eq!(strom("A99", "E_0406"), Some(KeinAndererCode));
        // Only `A34` obliges the Geschäftsvorfallnummer of the MSB's MSCONS.
        assert_eq!(
            strom("Z61", "E_0406"),
            Some(NachAblehnung {
                codes: &["A13", "A14", "A15", "A34"],
                energiemengen_mscons: &["A34"],
            })
        );
        // „Bedingung bei Nutzung der Codes aus S_0103".
        assert_eq!(strom("Z58", "S_0103"), Some(NichtGenannt));
        for (code, after) in [
            ("Z59", "Z01"),
            ("Z60", "Z02"),
            ("Z61", "Z07"),
            ("Z62", "Z10"),
        ] {
            let bedingung = strom(code, "S_0103").expect("column printed");
            assert!(bedingung.beantwortet(after), "{code} after {after}");
            assert!(!bedingung.beantwortet("A01"), "{code}");
        }
        // G_0089 keys `Z58` on G_0081's `14`, where S_0109 prints „--".
        let gas = |code| korrektheit_vorbedingung("E_3035", code, "G_0081").expect("column");
        assert!(gas("Z58").beantwortet("14"));
        assert!(gas("Z61").beantwortet("Z07"));
        assert_eq!(gas("A99"), KeinAndererCode);
        assert!(!strom("Z58", "E_0406").expect("column").beantwortet("A13"));
        assert!(!KeinAndererCode.beantwortet("A01"));
        assert!(!NichtGenannt.beantwortet("Z01"));
        // No column crosses the Sparte, and `E_0504` and `E_1008` print none.
        assert_eq!(strom("Z58", "G_0081"), None);
        assert_eq!(korrektheit_vorbedingung("E_3035", "Z58", "E_0406"), None);
        assert_eq!(korrektheit_vorbedingung("E_1008", "A01", "E_1007"), None);
        assert_eq!(korrektheit_vorbedingung("E_0504", "A01", "E_0503"), None);
        // Every row names a code its tree publishes, and every code of the two
        // lists has a row for each column the list prints.
        for (tree, code, _, _) in KORREKTHEIT_VORBEDINGUNGEN {
            assert!(lookup(tree, code).is_some(), "{tree} {code}");
        }
        for (tree, listen) in [
            ("E_0452", &["S_0103", "E_0406"][..]),
            ("E_3035", &["G_0081"][..]),
        ] {
            for entry in codes_im_cluster(tree, Cluster::Ablehnung) {
                for liste in listen {
                    assert!(
                        korrektheit_vorbedingung(tree, entry.code, liste).is_some(),
                        "{tree} {} after {liste}",
                        entry.code
                    );
                }
            }
        }
    }

    /// `codes_im_cluster` answers exactly the tree's codes of that cluster,
    /// and nothing from a tree that shares a spelling.
    #[test]
    fn codes_im_cluster_is_the_trees_own_partition() {
        for (ebd, codes) in CODELISTEN {
            for cluster in [Cluster::Zustimmung, Cluster::Ablehnung] {
                let got: Vec<&str> = codes_im_cluster(ebd, cluster).map(|c| c.code).collect();
                let want: Vec<&str> = codes
                    .iter()
                    .filter(|c| c.cluster == cluster)
                    .map(|c| c.code)
                    .collect();
                assert_eq!(got, want, "{ebd} / {cluster:?}");
                for code in &got {
                    assert_eq!(lookup(ebd, code).map(|c| c.cluster), Some(cluster));
                }
            }
        }
        // `E_0622` is a Vorprüfung: Ablehnungen only, the Zustimmung lives in
        // `E_0623` (`VORPRUEFUNG_TREES`; EBD 4.3 Kap. 6.6.1).
        assert_eq!(
            codes_im_cluster(EBD_ANMELDUNG_DIREKT_ABLEHNBAR, Cluster::Zustimmung).count(),
            0
        );
        assert!(codes_im_cluster(EBD_ANMELDUNG_DIREKT_ABLEHNBAR, Cluster::Ablehnung).count() > 0);
        assert_eq!(codes_im_cluster("E_9999", Cluster::Ablehnung).count(), 0);
    }

    /// Every invoice tree a Use-Case names has its codes in [`CODELISTEN`]: an
    /// answer under a tree without them cannot be resolved, and a code of
    /// another tree is a non-conformant answer.
    #[test]
    fn every_invoice_tree_carries_its_codes() {
        use mako_fristen::vorlauf::RechnungEmpfaenger as R;
        let carried = |tree: &str| {
            CODELISTEN
                .iter()
                .any(|(t, codes)| *t == tree && !codes.is_empty())
        };

        for pid in [31_001_u32, 31_002, 31_003, 31_005, 31_006, 31_009] {
            for empfaenger in [R::Esa, R::Netzbetreiber, R::LieferantOderMsb] {
                for gegenstand in [
                    MsbRechnungsgegenstand::Messstellenbetrieb,
                    MsbRechnungsgegenstand::PreisblattB,
                ] {
                    let Some(trees) = rechnungspruefung(
                        Some(mako_fristen::Sparte::Strom),
                        pid,
                        empfaenger,
                        gegenstand,
                    ) else {
                        continue;
                    };
                    assert!(
                        carried(trees.rechnung),
                        "{pid}/{empfaenger:?}/{gegenstand:?}: {} has no codes",
                        trees.rechnung
                    );
                }
            }
        }
    }

    /// Every code the UTILMD AHB makes `FTX` Pflicht for must say so here.
    ///
    /// Two BDEW documents describe the same obligation from different sides:
    /// the Entscheidungsbaum-Codeliste marks a code whose answer needs a
    /// written Erläuterung, and the AHB states it as a conditional-Muss on the
    /// `SG4 FTX` „Bemerkung" segment. They are imported separately, so they can
    /// drift — and the drift is silent in the direction that matters: a caller
    /// trusting `braucht_bemerkung` sends the code bare and the receiver's AHB
    /// layer rejects it.
    ///
    /// The UTILMD AHB attaches that condition to **one** code: `E14`
    /// („Ablehnung Sonstiges", Gas Bedingung `[48]`). The catch-all codes of a
    /// tree are the other carriers, marked from the EBD document's own rule
    /// that „bei Nutzung dieses Antwortgrundes muss im Freitextfeld eine
    /// Begründung angegeben werden".
    ///
    /// `Z35` is deliberately **not** here. Gas Bedingung `[84]` names it, but it
    /// governs the `SG4 STS` „Status der Antwort des dritten Marktbeteiligten"
    /// segment, not the FTX — the Gas twin of Strom's `[356]` on `A50`. A code
    /// that obliges a second STS is not a code that obliges a Bemerkung.
    #[test]
    fn every_ahb_ftx_condition_has_a_bemerkung_marker() {
        let carriers: Vec<_> = CODELISTEN
            .iter()
            .flat_map(|(tree, list)| list.iter().map(move |c| (*tree, c)))
            .filter(|(_, c)| c.code == "E14")
            .collect();
        assert!(!carriers.is_empty(), "E14 is published by no tree");
        for (tree, entry) in carriers {
            assert!(
                entry.braucht_bemerkung,
                "{tree}/E14: the AHB makes FTX Pflicht for it (Gas Bedingung [48])"
            );
        }

        // `Z35` obliges the third-party STS, never an FTX.
        for (tree, list) in CODELISTEN {
            for entry in *list {
                if entry.code == "Z35" {
                    assert!(
                        !entry.braucht_bemerkung,
                        "{tree}/Z35 obliges SG4 STS „Status der Antwort des dritten \
                         Marktbeteiligten\" (Gas Bedingung [84]), not a Bemerkung"
                    );
                }
            }
        }
    }

    /// The **five** Use-Cases of PID 31009 resolve to five different quartets,
    /// and the recipient's Marktrolle narrows it only to two. Answering an ESA
    /// invoice under `E_0406` names a tree whose codes mean something else
    /// entirely — `A70` is the Netznutzungs-Summenprüfung, and `E_0264`'s own
    /// total check is `A24`.
    #[test]
    fn one_invoice_pid_resolves_to_five_different_tree_quartets() {
        use MsbRechnungsgegenstand::{Messstellenbetrieb, PreisblattB};
        use mako_fristen::vorlauf::RechnungEmpfaenger as R;
        let q = |empf, geg| {
            rechnungspruefung(Some(mako_fristen::Sparte::Strom), 31_009, empf, geg)
                .unwrap_or_else(|| panic!("{empf:?}/{geg:?} is published"))
                .rechnung
        };
        assert_eq!(q(R::Esa, Messstellenbetrieb), EBD_ESA_RECHNUNG);
        assert_eq!(q(R::Netzbetreiber, Messstellenbetrieb), "E_0566");
        assert_eq!(q(R::Netzbetreiber, PreisblattB), "E_0273");
        assert_eq!(q(R::LieferantOderMsb, Messstellenbetrieb), "E_0210");
        assert_eq!(q(R::LieferantOderMsb, PreisblattB), "E_0270");

        // Five distinct trees on one Prüfidentifikator.
        let mut all = [
            q(R::Esa, Messstellenbetrieb),
            q(R::Netzbetreiber, Messstellenbetrieb),
            q(R::Netzbetreiber, PreisblattB),
            q(R::LieferantOderMsb, Messstellenbetrieb),
            q(R::LieferantOderMsb, PreisblattB),
        ];
        all.sort_unstable();
        let distinct = {
            let mut v = all.to_vec();
            v.dedup();
            v.len()
        };
        assert_eq!(distinct, 5, "31009 carries five Use-Cases, not three");

        // The ESA has no Preisblatt B — its prices come from the accepted
        // QUOTES 15003 — so the Gegenstand does not move its tree.
        assert_eq!(q(R::Esa, PreisblattB), EBD_ESA_RECHNUNG);

        // Netznutzung does not branch on either axis — one Use-Case.
        for pid in [31_001u32, 31_002] {
            for empf in [R::Esa, R::Netzbetreiber, R::LieferantOderMsb] {
                for geg in [Messstellenbetrieb, PreisblattB] {
                    assert_eq!(
                        rechnungspruefung(Some(mako_fristen::Sparte::Strom), pid, empf, geg)
                            .map(|t| t.rechnung),
                        Some(EBD_NETZNUTZUNGSRECHNUNG),
                    );
                }
            }
        }
        // The Sparte-neutral Storno belongs to the invoice it cancels, so it
        // has no quartet of its own.
        assert!(
            rechnungspruefung(
                Some(mako_fristen::Sparte::Strom),
                31_004,
                R::Esa,
                Messstellenbetrieb
            )
            .is_none()
        );
    }

    /// PID overview 4.0, pp. 26–27, rows 12100/12105 and 12110/12115 share the
    /// LF decision and 33002 codelist across Strom and Gas (EBD 4.3 ch. 11.2).
    #[test]
    fn individual_mmm_invoices_have_one_codelist_and_no_comdis_round() {
        use mako_fristen::vorlauf::RechnungEmpfaenger as R;
        for pid in [31_005, 31_006] {
            let tree = rechnungspruefung(
                Some(mako_fristen::Sparte::Strom),
                pid,
                R::LieferantOderMsb,
                MsbRechnungsgegenstand::default(),
            )
            .unwrap();
            assert_eq!(tree.rechnung, "E_0801");
            assert_eq!(MMM_RECHNUNG_CODELISTE, "GS_002");
            assert_eq!(tree.storno, "E_0804");
            assert_eq!((tree.nicht_zahlungsavis, tree.erneut), (None, None));
            assert!(
                rechnungspruefung(
                    Some(mako_fristen::Sparte::Strom),
                    pid,
                    R::Netzbetreiber,
                    MsbRechnungsgegenstand::default()
                )
                .is_none()
            );
        }
    }

    /// **Every tree name in the table, pinned to the EBD chapter it comes
    /// from.**
    ///
    /// The Preisblatt-B quartets are in [`CODELISTEN`]; the WiM Teil 1 ones are
    /// carried so an answer can *name* the right tree, and nothing resolves
    /// them — so a mistyped or invented name would reach the wire unchallenged.
    /// This test is the check: changing a name here means re-reading the cited
    /// chapter of *Entscheidungsbaum-Diagramme und Codelisten* 4.3.
    #[test]
    fn every_named_tree_is_pinned_to_its_ebd_chapter() {
        use MsbRechnungsgegenstand::{Messstellenbetrieb, PreisblattB};
        use mako_fristen::vorlauf::RechnungEmpfaenger as R;
        // (PID, Empfänger, Gegenstand, chapter, [Rechnung, Nicht-Zahlungsavis, erneut, Storno])
        let published: &[(u32, R, MsbRechnungsgegenstand, &str, [&str; 4])] = &[
            (
                31_002,
                R::LieferantOderMsb,
                Messstellenbetrieb,
                "6.10.1–6.10.7",
                ["E_0406", "E_0452", "E_0407", "E_0459"],
            ),
            (
                31_009,
                R::Esa,
                Messstellenbetrieb,
                "8.27.1–8.27.4",
                ["E_0264", "E_0265", "E_0266", "E_0267"],
            ),
            (
                31_009,
                R::Netzbetreiber,
                Messstellenbetrieb,
                "8.14.1–8.14.4",
                ["E_0566", "E_0567", "E_0568", "E_0569"],
            ),
            (
                31_009,
                R::Netzbetreiber,
                PreisblattB,
                "9.4.1–9.4.4",
                ["E_0273", "E_0274", "E_0277", "E_0275"],
            ),
            (
                31_009,
                R::LieferantOderMsb,
                Messstellenbetrieb,
                "8.13.1–8.13.3",
                ["E_0210", "E_0211", "—", "E_0243"],
            ),
            (
                31_009,
                R::LieferantOderMsb,
                PreisblattB,
                "9.3.1–9.3.4",
                ["E_0270", "E_0271", "E_0276", "E_0272"],
            ),
            (
                31_003,
                R::LieferantOderMsb,
                Messstellenbetrieb,
                "8.15.1–8.15.3",
                ["E_0259", "E_0260", "—", "E_0261"],
            ),
        ];
        for (pid, empf, geg, kapitel, [rechnung, nza, erneut, storno]) in published {
            let t = rechnungspruefung(Some(mako_fristen::Sparte::Strom), *pid, *empf, *geg)
                .unwrap_or_else(|| panic!("{pid}/{empf:?}/{geg:?} is in the table"));
            assert_eq!(&t.rechnung, rechnung, "EBD 4.3 Kap. {kapitel}");
            assert_eq!(t.nicht_zahlungsavis, Some(*nza), "EBD 4.3 Kap. {kapitel}");
            assert_eq!(&t.storno, storno, "EBD 4.3 Kap. {kapitel}");
            let erneut_erwartet = (*erneut != "—").then_some(*erneut);
            assert_eq!(t.erneut, erneut_erwartet, "EBD 4.3 Kap. {kapitel}");
        }
        // The Netznutzung row names a Nicht-Zahlungsavis tree whose codes are
        // carried: a 29001 answering a refused 31001/31002 resolves.
        let netznutzung = rechnungspruefung(
            Some(mako_fristen::Sparte::Strom),
            31_002,
            R::LieferantOderMsb,
            Messstellenbetrieb,
        )
        .and_then(|t| t.nicht_zahlungsavis)
        .expect("EBD 4.3 Kap. 6.10.3");
        assert!(
            CODELISTEN
                .iter()
                .any(|(id, codes)| *id == netznutzung && !codes.is_empty()),
            "{netznutzung} is named and not catalogued"
        );
    }

    /// A Storno is answered only where the original invoice was avisiert —
    /// `E_0272`/`E_0275` Prüfschritte 70/80.
    #[test]
    fn a_storno_is_answered_only_after_a_zahlungsavis() {
        use UrsprungsRechnungStatus as U;
        assert!(storno_antwort_erforderlich(U::Avisiert));
        assert!(!storno_antwort_erforderlich(U::Abgelehnt));
        assert!(!storno_antwort_erforderlich(U::Unbeantwortet));
    }

    /// REMADV AHB 1.0a ch. 3.1.1–2, pp. 10–11, 18–19 and 24–25: FTX depends on tree and code.
    #[test]
    fn wim_service_refusals_require_the_published_explanations() {
        for (tree, count) in [
            (EBD_WIM_SERVICE_INVOICE, 25),
            (EBD_WIM_SERVICE_CANCELLATION, 8),
        ] {
            assert_eq!(
                codes_im_cluster(tree, Cluster::Ablehnung).count(),
                count,
                "{tree}"
            );
        }
        let with_note = |codes: &[AntwortCode]| {
            codes
                .iter()
                .filter(|code| code.braucht_bemerkung)
                .map(|code| code.code)
                .collect::<std::collections::BTreeSet<_>>()
        };
        assert_eq!(
            with_note(E_0259_CODES),
            [
                "A01", "A05", "A18", "A19", "A20", "A25", "A90", "A96", "A99"
            ]
            .into_iter()
            .collect()
        );
        assert_eq!(with_note(E_0261_CODES), ["A99"].into_iter().collect());
    }

    /// Every Codeliste must offer **both sides of whichever axis it uses** — a
    /// tree with one cluster cannot answer its process.
    ///
    /// Two kinds of tree are exempt, and both say so out loud: `E_0406` answers
    /// a REMADV Abweisung, whose Bestätigung (33001) carries no `AJT` at all;
    /// and a Vorprüfung named in [`VORPRUEFUNG_TREES`] hands a surviving message
    /// to the tree that holds its Zustimmung.
    ///
    /// A tree may not mix axes: `E_0595` is „Änderung der Daten" throughout, the
    /// four outcome trees of the Sperrprozess report erfolgreich/gescheitert, and
    /// every other tree is Zustimmung/Ablehnung. One code from the wrong pair
    /// would make „which PID does this ride" unanswerable.
    #[test]
    fn every_codeliste_has_both_sides_of_its_axis() {
        for (ebd, codes) in CODELISTEN {
            let auf_zustimmungsachse = codes.iter().any(|c| c.ist_zustimmung().is_some());
            let auf_datenachse = codes
                .iter()
                .any(|c| c.sendet_stammdatenaenderung().is_some());
            let auf_ergebnisachse = codes
                .iter()
                .any(|c| matches!(c.cluster, Cluster::Erfolgreich | Cluster::Gescheitert));
            assert_eq!(
                [auf_zustimmungsachse, auf_datenachse, auf_ergebnisachse]
                    .into_iter()
                    .filter(|a| *a)
                    .count(),
                1,
                "{ebd} is on no axis or mixes two: agreement, Datenänderung, outcome"
            );

            if auf_ergebnisachse {
                for want in [Cluster::Erfolgreich, Cluster::Gescheitert] {
                    assert!(
                        codes.iter().any(|c| c.cluster == want),
                        "{ebd} has no code under „{}\u{201c}",
                        want.label()
                    );
                }
                continue;
            }

            if auf_datenachse {
                for want in [true, false] {
                    assert!(
                        codes
                            .iter()
                            .any(|c| c.sendet_stammdatenaenderung() == Some(want)),
                        "{ebd} has no '{}Änderung der Daten' code",
                        if want { "" } else { "keine " }
                    );
                }
                continue;
            }

            let ablehnung_only = ist_ablehnung_only(ebd) || zustimmung_tree_of(ebd).is_some();
            if ablehnung_only {
                assert!(
                    codes.iter().all(|c| c.ist_zustimmung() != Some(true)),
                    "{ebd} is declared Ablehnung-only but publishes a Zustimmungscode"
                );
                continue;
            }
            assert!(
                codes.iter().any(|c| c.ist_zustimmung() == Some(true)),
                "{ebd} has no Zustimmungscode"
            );
            if ist_zustimmung_only(ebd) {
                assert!(
                    codes.iter().all(|c| c.ist_zustimmung() != Some(false)),
                    "{ebd} is declared Zustimmung-only but publishes an Ablehnungscode"
                );
                continue;
            }
            assert!(
                codes.iter().any(|c| c.ist_zustimmung() == Some(false)),
                "{ebd} has no Ablehnungscode"
            );
        }
    }

    /// `E_0595`'s cluster is not agreement. `A06` says „Änderungen werden nicht
    /// vorgenommen" and still sits in „Änderung der Daten", because the
    /// Verantwortliche sends its own data back — reading that as a Zustimmung,
    /// or `A03` as an Ablehnung, inverts the meaning.
    #[test]
    fn the_bestellung_tree_is_not_on_the_agreement_axis() {
        for (code, sendet) in [
            ("A01", false),
            ("A02", true),
            ("A03", false),
            ("A04", true),
            ("A05", true),
            ("A06", true),
            ("A20", true),
            ("A21", false),
            ("A99", false),
        ] {
            let e = lookup(EBD_BESTELLUNG, code).unwrap_or_else(|| panic!("{code}"));
            assert_eq!(e.sendet_stammdatenaenderung(), Some(sendet), "{code}");
            assert_eq!(
                e.ist_zustimmung(),
                None,
                "{code} must not answer the agreement question"
            );
        }
    }

    /// The Clearing branch is a subset of the tree, and every member resolves.
    #[test]
    fn the_clearing_branch_is_part_of_its_tree() {
        for code in E_0595_CLEARING_CODES {
            assert!(lookup(EBD_BESTELLUNG, code).is_some(), "{code}");
        }
        // The ORDERS branch answers PID 55555, not the Abrechnungsdaten pair.
        assert!(!E_0595_CLEARING_CODES.contains(&"A20"));
    }

    /// The tree a Vorprüfung defers to must itself be a Codeliste this crate
    /// knows, and must carry a Zustimmung — otherwise a message that passes
    /// every check still has no code to be confirmed with.
    #[test]
    fn a_vorpruefung_defers_to_a_tree_that_can_agree() {
        for (vor, ok) in VORPRUEFUNG_TREES {
            let codes = CODELISTEN
                .iter()
                .find(|(id, _)| id == ok)
                .unwrap_or_else(|| panic!("{vor} defers to unknown tree {ok}"))
                .1;
            assert!(
                codes.iter().any(|c| c.ist_zustimmung() == Some(true)),
                "{vor} defers to {ok}, which has no Zustimmungscode"
            );
        }
    }

    /// `A06` is „andere Anmeldung in Bearbeitung" for a verbrauchende
    /// Marktlokation. The erzeugende branch of the same tree answers the same
    /// condition with `A45`, and Gas answers it with `ZC5` — three codes, one
    /// question, and no tree publishes another's.
    #[test]
    fn the_same_condition_has_a_different_code_per_branch_and_sparte() {
        assert!(lookup(EBD_ANMELDUNG_DIREKT_ABLEHNBAR, "A06").is_some());
        assert!(lookup(EBD_ANMELDUNG_DIREKT_ABLEHNBAR, "A45").is_some());
        assert!(lookup(EBD_ANMELDUNG_DIREKT_ABLEHNBAR_GAS, "ZC5").is_some());
        // The Strom codes are not Gas codes.
        assert!(lookup(EBD_ANMELDUNG_DIREKT_ABLEHNBAR_GAS, "A06").is_none());
        assert!(lookup(EBD_ANMELDUNG_DIREKT_ABLEHNBAR_GAS, "A07").is_none());
        assert!(lookup(EBD_ANMELDUNG_DIREKT_ABLEHNBAR_GAS, "A05").is_none());
        // …and the Gas codes are not Strom codes.
        assert!(lookup(EBD_ANMELDUNG_DIREKT_ABLEHNBAR, "E17").is_none());
        assert!(lookup(EBD_ANMELDUNG_DIREKT_ABLEHNBAR, "ZC5").is_none());
    }

    /// The Gas Abmeldung tree has no `A02` / `A09` / `A10`: the Strom Abmeldung
    /// codes are undefined on a 44006.
    #[test]
    fn the_gas_abmeldung_tree_has_no_strom_codes() {
        for code in ["A02", "A09", "A10"] {
            assert!(lookup(EBD_ABMELDUNG_NB, code).is_some(), "Strom {code}");
            assert!(lookup(EBD_ABMELDUNG_GAS_NB, code).is_none(), "Gas {code}");
        }
        assert!(lookup(EBD_ABMELDUNG_GAS_NB, "E17").is_some());
        assert!(lookup(EBD_ABMELDUNG_GAS_NB, "Z08").is_some());
    }

    /// A code is looked up *within* its tree: `A32` is an `E_0624` code and
    /// nothing else. `E_0609` governs `55007` and does not define it.
    #[test]
    fn a32_belongs_to_e0624_only() {
        assert!(lookup(EBD_BEENDIGUNG_ZUORDNUNG, "A32").is_some());
        assert!(lookup(EBD_ABMELDUNG, "A32").is_none());
    }

    /// `A35` „Vertragsbindung" likewise: `E_0624`, not `E_0609`.
    #[test]
    fn a35_belongs_to_e0624_only() {
        assert!(lookup(EBD_BEENDIGUNG_ZUORDNUNG, "A35").is_some());
        assert!(lookup(EBD_ABMELDUNG, "A35").is_none());
    }

    /// The Zustimmung to a `55007` is `A10` (or `A29` for a Tranche) — the code
    /// that decides which PID the answer rides on.
    #[test]
    fn the_e0609_zustimmung_is_a10() {
        let c = lookup(EBD_ABMELDUNG, "A10").expect("A10 is published");
        assert_eq!(c.ist_zustimmung(), Some(true));
        assert_eq!(
            lookup(EBD_ABMELDUNG, "A29").expect("A29").ist_zustimmung(),
            Some(true)
        );
    }

    /// No Codeliste may declare the same code twice — a duplicate would make
    /// the cluster, and therefore the answer PID, ambiguous.
    #[test]
    fn codes_are_unique_within_a_codeliste() {
        for (ebd, codes) in CODELISTEN {
            for (i, c) in codes.iter().enumerate() {
                assert!(
                    !codes[..i].iter().any(|prev| prev.code == c.code),
                    "{ebd} declares {} twice",
                    c.code
                );
            }
        }
    }

    /// The catch-all codes require a written Erläuterung; forgetting it is how
    /// an Ablehnung arrives with no stated reason.
    #[test]
    fn the_catch_all_codes_require_a_bemerkung() {
        assert!(lookup(EBD_ABMELDUNG, "A99").expect("A99").braucht_bemerkung);
        assert!(
            lookup(EBD_KUENDIGUNG_GAS, "E14")
                .expect("E14")
                .braucht_bemerkung
        );
    }
}
