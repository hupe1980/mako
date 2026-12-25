//! The Lokationsbündel of a Marktlokation on a Stichtag, as `marktd` holds it
//! — the read model behind `GET /api/v1/malos/{malo_id}/lokationsbuendel`.
//!
//! The NB's answer to a Geschäftsdatenanfrage Stammdaten Strom (UTILMD 55035 /
//! 55095 / 55060, UTILMD AHB Strom 2.2, konsolidierte Lesefassung 29.06.2026,
//! Kap. 9.5, S. 599–665) transmits the
//! Lokationsbündel the Marktlokation belongs to: every Netz-, Markt- and
//! Messlokation, Technische and Steuerbare Ressource in `SG5 LOC`, the
//! Lokationsbündelstruktur in `SG8 SEQ+ZD5` and each object's position in it
//! in `SEQ+ZD6`, then the „Informative Daten" of each object. This module is
//! that bündel as facts, not as segments.
//!
//! - **Objects and their validity** come from the Lokationszuordnung graph:
//!   every edge valid on the Stichtag (half-open `[valid_from, valid_to)`,
//!   `valid_from` absent = since the beginning), followed in both directions
//!   from the Marktlokation, so a bündel whose Messlokation PUT wrote `MELO → MALO`
//!   and whose graph API wrote `MALO → NELO` is one bündel.
//! - **The Lokationsbündelstruktur** is the `lokationsbuendelcode` its edges
//!   carry, **each object's position** the BO4E `lokationsbuendelObjektcode`
//!   of that object (Codeliste der Lokationsbündelstrukturen 1.0, Kap. 2.3).
//! - **The NB's Angaben** — what the answer states and no BO4E object holds:
//!   the ÜNB, the Netznutzungsabrechnungspositionen, the Verwendungszwecke and
//!   Wertegranularität of each OBIS-Kennzahl, the technische Einrichtungen and
//!   the normierte Profil — are one dated row per Marktlokation.
//!
//! **A fact marktd does not hold is `None` (or an empty list), never a
//! default.** The answer builder refuses the command and names it.

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use time::Date;

use crate::domain::Lokationstyp;

/// The Lokationsbündel of one Marktlokation on [`Self::stichtag`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MaloLokationsbuendel {
    /// The Marktlokation the bündel is read from.
    pub malo_id: String,
    /// The date every edge and the Angaben row are resolved for.
    pub stichtag: Date,
    /// BO4E `Marktlokation.energierichtung` — `AUSSP` a verbrauchende,
    /// `EINSP` an erzeugende Marktlokation.
    pub energierichtung: Option<rubo4e::current::Energierichtung>,
    /// Every distinct `lokationsbuendelcode` the bündel's edges carry. One
    /// entry is a bündel with a Lokationsbündelstruktur; none is one that
    /// names none, and more than one is a graph that disagrees with itself.
    pub lokationsbuendelcodes: Vec<String>,
    /// Every object reached, the Marktlokation itself first.
    pub objekte: Vec<BuendelObjekt>,
    /// Every edge valid on the Stichtag that reached them.
    pub zuordnungen: Vec<BuendelZuordnung>,
    /// The NB's Angaben row covering the Stichtag.
    pub angaben: Option<BuendelAngaben>,
    /// The Zähler of the bündel's Messlokationen, with what the UTILMD
    /// Zähleinrichtungsdaten state of them beyond the Zählertyp.
    pub zaehler: Vec<BuendelZaehler>,
}

/// One object of the bündel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct BuendelObjekt {
    /// Which kind of object.
    pub typ: Lokationstyp,
    /// Its ID — MaLo-ID, Zählpunktbezeichnung, or the ID of the
    /// Netzlokation, Technische or Steuerbare Ressource.
    pub id: String,
    /// BO4E `lokationsbuendelObjektcode` — its position in the structure.
    pub objektcode: Option<String>,
}

/// One edge of the Lokationszuordnung graph, valid on the Stichtag.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BuendelZuordnung {
    /// Source object.
    pub von_id: String,
    /// Its type.
    pub von_typ: Lokationstyp,
    /// Target object.
    pub nach_id: String,
    /// Its type.
    pub nach_typ: Lokationstyp,
    /// First day the edge holds; `None` = since the beginning.
    pub valid_from: Option<Date>,
    /// First day it no longer holds; `None` = open.
    pub valid_to: Option<Date>,
}

/// One Zähler of a Messlokation of the bündel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BuendelZaehler {
    /// The Messlokation it measures.
    pub melo_id: String,
    /// marktd's Zähler ID.
    pub zaehler_id: String,
    /// BO4E `Zaehler.zaehlertypSpezifikation` — EDL40 / EDL21 / sonstiger
    /// EHZ for an elektronischer Haushaltszähler, `MME_STANDARD` / `MME_MEDA` for a
    /// moderne Messeinrichtung.
    pub zaehlertyp_spezifikation: Option<rubo4e::current::ZaehlertypSpezifikation>,
}

/// The NB's Angaben of a Marktlokation's bündel — one dated row, half-open
/// `[valid_from, valid_to)`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BuendelAngaben {
    /// First day the row applies.
    pub valid_from: Date,
    /// First day it no longer applies; `None` = open.
    #[serde(default)]
    pub valid_to: Option<Date>,
    /// MP-ID of the Übertragungsnetzbetreiber of the Marktlokation —
    /// `SG10 CAV+Z90` in „Daten der Marktlokation".
    #[serde(default)]
    pub uenb_mp_id: Option<String>,
    /// Whether technische Einrichtungen are present at the Marktlokation —
    /// `SG10 CCI+Z63` `CAV+ZH7` / `ZH8`.
    #[serde(default)]
    pub technische_einrichtungen: Option<bool>,
    /// Code des normierten Profils — `SG10 CAV` under `CCI+Z02`
    /// Standardlastprofil.
    #[serde(default)]
    pub standardlastprofil: Option<String>,
    /// The Verfahren of the normierte Profil — `CCI+Z02` DE 7037.
    #[serde(default)]
    pub profilverfahren: Option<Profilverfahren>,
    /// The Netznutzungsabrechnungspositionen — one `SG8 SEQ+ZE1` each.
    #[serde(default)]
    pub nna_positionen: Vec<NnaPosition>,
    /// The OBIS-Kennzahlen of the Marktlokation with their Verwendungszwecke
    /// — one `SG8 SEQ+ZE3` each.
    #[serde(default)]
    pub obis: Vec<ObisAngabe>,
    /// The Wertegranularität of each Zähler register — `SG8 SEQ+ZF6`
    /// `CCI+++ZE4`.
    #[serde(default)]
    pub register: Vec<RegisterAngabe>,
}

/// The Verfahren of a normiertes Profil.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Profilverfahren {
    /// Synthetisches Verfahren — `E01`.
    Synthetisch,
    /// Analytisches Verfahren — `Z10`.
    Analytisch,
}

impl Profilverfahren {
    /// Every wire value.
    pub const VARIANTS: &'static [&'static str] = &["SYNTHETISCH", "ANALYTISCH"];

    /// The wire value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Synthetisch => "SYNTHETISCH",
            Self::Analytisch => "ANALYTISCH",
        }
    }

    /// Parse a wire value.
    #[must_use]
    pub fn from_wire(s: &str) -> Option<Self> {
        match s {
            "SYNTHETISCH" => Some(Self::Synthetisch),
            "ANALYTISCH" => Some(Self::Analytisch),
            _ => None,
        }
    }
}

/// One Netznutzungsabrechnungsposition of the Marktlokation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NnaPosition {
    /// Gruppenartikel-ID or Artikel-ID (Codeliste der Artikelnummern und
    /// Artikel-ID) — `SG8 PIA+Z02`.
    pub artikel_id: String,
    /// Zuschlag (> 0) or Abschlag (< 0) in Prozent; `0` is „Kein Zu-/
    /// Abschlag" — `SG9 QTY+Z34` / `Z35` / `Z37`.
    pub zu_abschlag_prozent: Decimal,
}

/// One OBIS-Kennzahl of the Marktlokation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObisAngabe {
    /// The OBIS-Kennzahl.
    pub obis_kennzahl: String,
    /// Code der Codeliste der Verwendungszwecke for the NB.
    pub verwendungszweck_nb: Option<String>,
    /// Code for the LF.
    pub verwendungszweck_lf: Option<String>,
    /// Code for the ÜNB.
    pub verwendungszweck_uenb: Option<String>,
    /// Wertegranularität, where the OBIS-Kennzahl takes one.
    #[serde(default)]
    pub wertegranularitaet: Option<Wertegranularitaet>,
}

/// The Wertegranularität of one register of a Zähler.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegisterAngabe {
    /// marktd's Zähler ID.
    pub zaehler_id: String,
    /// The register's OBIS-Kennzahl.
    pub obis_kennzahl: String,
    /// Its Wertegranularität.
    pub wertegranularitaet: Wertegranularitaet,
}

/// Wertegranularität — `SG10 CCI+++ZE4` `CAV`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Wertegranularitaet {
    /// Jährlich — `ZD9`.
    Jaehrlich,
    /// Halbjährlich — `ZE8`.
    Halbjaehrlich,
    /// Quartalsweise — `ZE9`.
    Quartalsweise,
    /// Monatlich — `ZB7`.
    Monatlich,
}

impl Wertegranularitaet {
    /// The UTILMD `CAV` DE 7111 code.
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::Jaehrlich => "ZD9",
            Self::Halbjaehrlich => "ZE8",
            Self::Quartalsweise => "ZE9",
            Self::Monatlich => "ZB7",
        }
    }
}

/// One row of the Codeliste der Verwendungszwecke 1.0 (Kap. 2, S. 5–7) that
/// a Marktlokation's register may carry: the code, and for which Marktrolle
/// („Verwendbar für Marktrolle" NB / LF / ÜNB) it is admitted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Verwendungszweck {
    /// The code — DE 7143 with DE 1131 `Z16`.
    pub code: &'static str,
    /// Verwendbar für Marktrolle NB.
    pub nb: bool,
    /// Verwendbar für Marktrolle LF.
    pub lf: bool,
    /// Verwendbar für Marktrolle ÜNB.
    pub uenb: bool,
    /// The Erläuterung „Nur möglich, wenn Lieferrichtung …": `Some(true)`
    /// Verbrauch, `Some(false)` Erzeugung, `None` no such restriction.
    pub nur_verbrauch: Option<bool>,
}

/// The codes of the Codeliste der Verwendungszwecke 1.0 whose „Lokation"
/// column marks `MALO` (Kap. 2, S. 5–7). `V12` and `V17` are Netzlokation
/// codes and absent.
pub const VERWENDUNGSZWECKE_MALO: &[Verwendungszweck] = &[
    vz("V01", true, true, false, Some(true)),
    vz("V02", false, true, false, Some(true)),
    vz("V03", true, true, false, Some(true)),
    vz("V04", false, true, false, Some(true)),
    vz("V05", true, true, false, Some(true)),
    vz("V06", false, true, false, Some(true)),
    vz("V07", false, true, false, None),
    vz("V08", true, false, false, Some(false)),
    vz("V09", true, false, false, Some(false)),
    vz("V10", false, true, false, None),
    vz("V11", false, false, true, None),
    vz("V13", false, true, false, Some(false)),
    vz("V14", true, true, false, None),
    vz("V15", true, true, true, None),
    vz("V16", false, false, true, None),
    vz("V18", true, true, false, None),
    vz("V33", false, true, false, None),
];

const fn vz(
    code: &'static str,
    nb: bool,
    lf: bool,
    uenb: bool,
    nur_verbrauch: Option<bool>,
) -> Verwendungszweck {
    Verwendungszweck {
        code,
        nb,
        lf,
        uenb,
        nur_verbrauch,
    }
}

/// The Marktlokation row of the Codeliste der Verwendungszwecke for `code`.
#[must_use]
pub fn verwendungszweck(code: &str) -> Option<&'static Verwendungszweck> {
    VERWENDUNGSZWECKE_MALO.iter().find(|v| v.code == code)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The table holds every Marktlokation code of the Codeliste once.
    #[test]
    fn every_marktlokation_code_appears_once() {
        let mut codes: Vec<_> = VERWENDUNGSZWECKE_MALO.iter().map(|v| v.code).collect();
        let n = codes.len();
        codes.sort_unstable();
        codes.dedup();
        assert_eq!(codes.len(), n);
        assert!(
            verwendungszweck("V12").is_none(),
            "V12 is a Netzlokation code"
        );
        assert!(verwendungszweck("V15").is_some_and(|v| v.nb && v.lf && v.uenb));
    }
}

/// An Änderung der Lokationsbündelstruktur (UTILMD 55173 NB → MSB, 55175 NB →
/// LF; UTILMD AHB Strom 2.2, konsolidierte Lesefassung 29.06.2026, Kap. 9.1.10,
/// S. 370 ff.): one entry per Verwendungszeitraum, ordered by its begin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct BuendelAenderung {
    /// Each `SG6 RFF+Z49` „Gültige Daten" with what holds from its begin on.
    pub zeitraeume: Vec<BuendelZeitraum>,
}

/// The structure of the bündel from one day on: the structure in `SG8
/// SEQ+Z78`, and each object's position in it in one `SEQ+Z58`. A Steuerbare
/// Ressource has no place in it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct BuendelZeitraum {
    /// `DTM+Z25` „Verwendung der Daten ab" as the German day it begins.
    #[cfg_attr(feature = "json-schema", schemars(with = "String"))]
    pub ab: Date,
    /// `RFF+Z31` — the code of the Lokationsbündelstruktur; `None` for
    /// `RFF+Z39` „Keine standardisierte Lokationsbündelstruktur vorhanden".
    pub struktur: Option<String>,
    /// The bündel's objects. Under a structure, each `SEQ+Z58`: the object
    /// (`RFF+Z18` Marktlokation, `Z19` Messlokation, `Z32` Netzlokation, `Z37`
    /// Technische Ressource) and its `RFF+Z33` „Objektcode der Lokation in der
    /// Lokationsbündelstruktur". Without one, each `SG5 LOC` of the Zeitraum
    /// with no Objektcode, since a position exists only inside a structure.
    pub objekte: Vec<BuendelObjekt>,
}

/// Why a 55173 / 55175 yields no [`BuendelAenderung`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum BuendelFehler {
    /// The message breaks the AHB: the sender is answered for it.
    #[error("the Lokationsbündelstruktur {0}")]
    Verstoss(String),
    /// A shape the AHB admits that marktd has no record for: it is held for
    /// the operator, never refused to the sender.
    #[error("the Lokationsbündelstruktur {0}, which marktd does not record")]
    NichtAbgebildet(String),
}

/// One `SG6 RFF+Z49` / `Z53` Verwendungszeitraum of a 55173 / 55175.
#[cfg(feature = "utilmd-input")]
struct Zeitraum<'a> {
    daten: bool,
    ab: Date,
    /// Its `SEQ+Z78`, once read.
    struktur: Option<Struktur<'a>>,
}

/// What a `SEQ+Z78` states.
#[cfg(feature = "utilmd-input")]
#[derive(Clone, Copy)]
enum Struktur<'a> {
    /// `RFF+Z31` and the structure's code.
    Code(&'a str),
    /// `RFF+Z39` „Keine standardisierte Lokationsbündelstruktur vorhanden".
    Keine,
}

/// An object as its `SG5 LOC` names it: the Zeitraum-ID in DE3224, its type
/// and its ID.
#[cfg(feature = "utilmd-input")]
type Lokation<'a> = (Option<&'a str>, Lokationstyp, &'a str);

/// One `SEQ+Z58`: the Zeitraum-ID its DE1050 names, and the qualifier and
/// value of each `RFF` in it.
#[cfg(feature = "utilmd-input")]
type Gruppe<'a> = (Option<&'a str>, Vec<(&'a str, Option<&'a str>)>);

/// Read the [`BuendelAenderung`] of a 55173 / 55175.
///
/// Each `SG6 RFF+Z49` / `Z53` carries its Zeitraum-ID in DE1156 and its begin
/// in `DTM+Z25` (format `303`, the UTC instant the German day begins). An
/// `SG8 SEQ+Z78` refers to a `RFF+Z49` Zeitraum by DE1050 (condition `[22]`);
/// `SEQ+Z58` is Muss for every object when `RFF+Z31` names the structure
/// (conditions `[335]`, `[2359]`), refers to that Zeitraum and carries one
/// `RFF+Z33` — repeated only for the Netzlokation's code (condition `[2312]`).
/// Under `RFF+Z39` the objects are the `SG5 LOC` whose DE3224 names the
/// Zeitraum.
///
/// # Errors
///
/// [`BuendelFehler::Verstoss`] for a message the AHB refuses: not one Vorgang,
/// a Zeitraum without its ID or a begin that starts no German day, a `SEQ+Z78`
/// naming no `RFF+Z49` Zeitraum or neither or both of `RFF+Z31` and `Z39`, a
/// Zeitraum with no `SEQ+Z78`, a `SEQ+Z58` outside a structure's Zeitraum, a
/// group naming no or two objects or two Objektcodes, or a Zeitraum that
/// places nothing. [`BuendelFehler::NichtAbgebildet`] for a `RFF+Z53` „Keine
/// Daten" Zeitraum or several structures in one Zeitraum (condition `[242]`).
#[cfg(feature = "utilmd-input")]
#[must_use = "an unreadable Lokationsbündelstruktur must be refused"]
pub fn decode_buendel_aenderung(
    message: &edi_energy::messages::utilmd::UtilmdMessage,
) -> Result<BuendelAenderung, BuendelFehler> {
    use std::collections::BTreeMap;
    let verstoss = |why: &str| BuendelFehler::Verstoss(why.to_owned());
    if message.transactions().len() != 1 {
        return Err(verstoss("needs exactly one Vorgang"));
    }
    let segments = message.segments();
    let mut zeitraeume: BTreeMap<&str, Zeitraum<'_>> = BTreeMap::new();
    let mut gruppen = Vec::new();
    let mut lokationen: Vec<Lokation<'_>> = Vec::new();
    let mut sg8 = false;
    let mut i = 0;
    while i < segments.len() {
        let seg = &segments[i];
        i += 1;
        match seg.tag.as_ref() {
            "LOC" => {
                let typ = match seg.element_str(0) {
                    Some("Z16" | "Z22") => Lokationstyp::Malo,
                    Some("Z17") => Lokationstyp::Melo,
                    Some("Z18") => Lokationstyp::Nelo,
                    Some("Z20") => Lokationstyp::Tr,
                    _ => continue,
                };
                if let Some(id) = seg.component_str(1, 0).filter(|id| !id.trim().is_empty()) {
                    lokationen.push((seg.component_str(1, 3), typ, id));
                }
            }
            "RFF" if !sg8 => {
                let mut ende = i;
                while ende < segments.len() && segments[ende].tag == "DTM" {
                    ende += 1;
                }
                let dtms: Vec<_> = segments[i..ende]
                    .iter()
                    .map(|d| {
                        (
                            d.component_str(0, 0),
                            d.component_str(0, 1),
                            d.component_str(0, 2),
                        )
                    })
                    .collect();
                zeitraum(
                    &mut zeitraeume,
                    seg.component_str(0, 0),
                    seg.component_str(0, 2),
                    &dtms,
                )?;
            }
            "SEQ" => {
                sg8 = true;
                let start = i;
                while i < segments.len()
                    && !matches!(segments[i].tag.as_ref(), "SEQ" | "NAD" | "UNT")
                {
                    i += 1;
                }
                let rffs: Vec<_> = segments[start..i]
                    .iter()
                    .filter(|s| s.tag == "RFF")
                    .filter_map(|s| Some((s.component_str(0, 0)?, s.component_str(0, 1))))
                    .collect();
                match seg.element_str(0) {
                    Some("Z78") => struktur(&mut zeitraeume, seg.element_str(1), &rffs)?,
                    Some("Z58") => gruppen.push((seg.element_str(1), rffs)),
                    _ => {}
                }
            }
            _ => {}
        }
    }
    Ok(BuendelAenderung {
        zeitraeume: zusammensetzen(zeitraeume, gruppen, &lokationen)?,
    })
}

/// Record one `SG6 RFF` that opens a Verwendungszeitraum, with the qualifier,
/// value and format of the `DTM`s after it.
#[cfg(feature = "utilmd-input")]
fn zeitraum<'a>(
    zeitraeume: &mut std::collections::BTreeMap<&'a str, Zeitraum<'a>>,
    qualifier: Option<&str>,
    id: Option<&'a str>,
    dtms: &[(Option<&str>, Option<&str>, Option<&str>)],
) -> Result<(), BuendelFehler> {
    let verstoss = |why: &str| BuendelFehler::Verstoss(why.to_owned());
    if !matches!(qualifier, Some("Z49" | "Z53")) {
        return Ok(());
    }
    let id = id
        .filter(|id| !id.trim().is_empty())
        .ok_or_else(|| verstoss("names a Zeitraum without its ID (DE1156)"))?;
    let ab = beginn(dtms).map_err(|why| verstoss(&format!("gives Zeitraum {id} {why}")))?;
    let zeitraum = Zeitraum {
        daten: qualifier == Some("Z49"),
        ab,
        struktur: None,
    };
    if zeitraeume.values().any(|z| z.ab == ab) || zeitraeume.insert(id, zeitraum).is_some() {
        return Err(verstoss("states a Zeitraum or its begin twice"));
    }
    Ok(())
}

/// Each Zeitraum with its objects: those its `SEQ+Z58` groups place under a
/// structure, its `SG5 LOC` under none. Ordered by begin.
#[cfg(feature = "utilmd-input")]
fn zusammensetzen<'a>(
    zeitraeume: std::collections::BTreeMap<&'a str, Zeitraum<'a>>,
    gruppen: Vec<Gruppe<'a>>,
    lokationen: &[Lokation<'a>],
) -> Result<Vec<BuendelZeitraum>, BuendelFehler> {
    use std::collections::BTreeMap;
    let verstoss = |why: &str| BuendelFehler::Verstoss(why.to_owned());
    if zeitraeume.is_empty() {
        return Err(verstoss("states no Zeitraum (SG6 RFF+Z49)"));
    }
    if let Some(id) = zeitraeume
        .iter()
        .find_map(|(id, z)| (!z.daten).then_some(*id))
    {
        return Err(BuendelFehler::NichtAbgebildet(format!(
            "has Zeitraum {id} with „Keine Daten“ (RFF+Z53)"
        )));
    }
    let mut platziert: BTreeMap<&str, Vec<BuendelObjekt>> = BTreeMap::new();
    for (bezug, rffs) in gruppen {
        let id = bezug
            .filter(
                |id| matches!(zeitraeume.get(id), Some(z) if matches!(z.struktur, Some(Struktur::Code(_)))),
            )
            .ok_or_else(|| verstoss("places an object outside a structure's Zeitraum"))?;
        platziert
            .entry(id)
            .or_default()
            .push(platz(&rffs).map_err(|why| verstoss(&why))?);
    }
    let mut out = Vec::new();
    for (id, z) in zeitraeume {
        let Some(struktur) = z.struktur else {
            return Err(verstoss(&format!(
                "is missing for Zeitraum {id} (SG8 SEQ+Z78)"
            )));
        };
        let objekte = match struktur {
            Struktur::Code(_) => platziert.remove(id).unwrap_or_default(),
            Struktur::Keine => lokationen
                .iter()
                .filter(|(bezug, ..)| *bezug == Some(id))
                .map(|&(_, typ, lok)| BuendelObjekt {
                    typ,
                    id: lok.to_owned(),
                    objektcode: None,
                })
                .collect(),
        };
        if objekte.is_empty() {
            return Err(verstoss(&format!("places no object in Zeitraum {id}")));
        }
        out.push(BuendelZeitraum {
            ab: z.ab,
            struktur: match struktur {
                Struktur::Code(code) => Some(code.to_owned()),
                Struktur::Keine => None,
            },
            objekte,
        });
    }
    out.sort_by_key(|z| z.ab);
    Ok(out)
}

/// Record one `SEQ+Z78` on the Zeitraum its DE1050 names.
#[cfg(feature = "utilmd-input")]
fn struktur<'a>(
    zeitraeume: &mut std::collections::BTreeMap<&str, Zeitraum<'a>>,
    bezug: Option<&str>,
    rffs: &[(&'a str, Option<&'a str>)],
) -> Result<(), BuendelFehler> {
    let verstoss = |why: &str| BuendelFehler::Verstoss(why.to_owned());
    let zeitraum = bezug
        .and_then(|id| zeitraeume.get_mut(id))
        .filter(|z| z.daten)
        .ok_or_else(|| verstoss("refers to no RFF+Z49 Zeitraum (SEQ+Z78 DE1050)"))?;
    let mut codes = rffs.iter().filter(|(q, _)| matches!(*q, "Z31" | "Z39"));
    let code = match codes.next() {
        Some(("Z31", Some(code))) if !code.trim().is_empty() => Struktur::Code(code),
        Some(("Z39", _)) => Struktur::Keine,
        _ => return Err(verstoss("needs RFF+Z31 with its code or RFF+Z39")),
    };
    if codes.next().is_some() {
        return Err(verstoss("is stated twice in one SEQ+Z78"));
    }
    if zeitraum.struktur.replace(code).is_some() {
        return Err(BuendelFehler::NichtAbgebildet(
            "names several structures in one Zeitraum".to_owned(),
        ));
    }
    Ok(())
}

/// The German day a Zeitraum's `DTM+Z25` begins, from the qualifier, value and
/// format of each `DTM` after its RFF.
#[cfg(feature = "utilmd-input")]
fn beginn(dtms: &[(Option<&str>, Option<&str>, Option<&str>)]) -> Result<Date, String> {
    let mut z25 = dtms.iter().filter(|(q, ..)| *q == Some("Z25"));
    let (Some(&(_, wert, format)), None) = (z25.next(), z25.next()) else {
        return Err("no or more than one begin (DTM+Z25)".to_owned());
    };
    let wert = wert
        .filter(|_| format == Some("303"))
        .ok_or_else(|| "a begin that is not a 303 instant".to_owned())?;
    let fmt = time::macros::format_description!(
        "[year][month][day][hour][minute][offset_hour sign:mandatory]"
    );
    let instant = time::OffsetDateTime::parse(wert, fmt)
        .map_err(|_| format!("a begin {wert:?} that is not CCYYMMDDHHMMZZZ"))?;
    mako_fristen::tag_des_beginns(instant, mako_fristen::Sparte::Strom).map_err(|e| e.to_string())
}

/// The object one `SEQ+Z58` places, from its `RFF` qualifiers and values.
#[cfg(feature = "utilmd-input")]
fn platz(rffs: &[(&str, Option<&str>)]) -> Result<BuendelObjekt, String> {
    let mut orte = rffs.iter().filter_map(|&(q, id)| {
        let typ = match q {
            "Z18" => Lokationstyp::Malo,
            "Z19" => Lokationstyp::Melo,
            "Z32" => Lokationstyp::Nelo,
            "Z37" => Lokationstyp::Tr,
            _ => return None,
        };
        Some((typ, id))
    });
    let (typ, id) = match (orte.next(), orte.next()) {
        (Some((typ, Some(id))), None) if !id.trim().is_empty() => (typ, id.to_owned()),
        _ => return Err("names one object per SEQ+Z58".to_owned()),
    };
    let mut codes: Vec<&str> = rffs
        .iter()
        .filter(|(q, _)| *q == "Z33")
        .filter_map(|&(_, code)| code.filter(|c| !c.trim().is_empty()))
        .collect();
    codes.dedup();
    let [objektcode] = codes[..] else {
        return Err(format!(
            "gives {id} no or more than one Objektcode (RFF+Z33)"
        ));
    };
    Ok(BuendelObjekt {
        typ,
        id,
        objektcode: Some(objektcode.to_owned()),
    })
}
