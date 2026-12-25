//! [`EegGesetz`] — typed EEG law version for a plant.
//!
//! Every plant that receives EEG/KWKG payments is governed by exactly one law version,
//! determined at commissioning and frozen for the plant's entire Förderdauer
//! (§100 EEG 2023 Übergangsbestimmungen, §100 EEG 2017 Übergangsbestimmungen).
//!
//! ## Bestandsschutz (grandfather clause)
//!
//! A plant keeps the rules of the EEG in force when it was commissioned. This
//! type carries that vintage for the rules that are **keyed on the law version**:
//!
//! | Commissioned | Governing law | §52 Pflichtverstoß regime |
//! |---|---|---|
//! | before 2016-01-01 | EEG 2012 (or earlier) | Vergütung → 0 |
//! | 2016-01-01 – 2020-12-31 | EEG 2017 | Vergütung → 0 |
//! | 2021-01-01 – 2022-12-31 | EEG 2021 | Vergütung → 0 |
//! | 2023-01-01 + | EEG 2023 | separate Pflichtzahlung, Vergütung intact |
//!
//! The § 51 cohort depends on commissioning and the awarded bid round, including
//! the 25 February 2025 cutoff within EEG 2023. See [`crate::SettleInput::negativpreis_regime`].
//!
//! ### Sources
//! - §100 Abs. 1 Satz 4 EEG 2017, §100 Abs. 2 Nr. 13 EEG 2021, §100 Abs. 1 EEG 2023
//! - §52 EEG 2023 (Pflichtzahlung) vs. §52 EEG ≤2021 (Vergütungskürzung)

// ── EegGesetz ─────────────────────────────────────────────────────────────────

/// The EEG law version governing a plant.
///
/// Determines the version-specific rules that are genuinely keyed on the law
/// year: §52 Pflichtverstöße (Vergütung suspension vs. €10/kW Pflichtzahlung)
/// and the §100 Übergangsbestimmungen. **§51 is not one of them** — use
/// [`crate::SettleInput::negativpreis_regime`].
///
/// ## Setting `eeg_gesetz` correctly
///
/// Store the EEG version in force when the plant was commissioned.
/// Use [`EegGesetz::from_inbetriebnahme_year`] as a fallback when not explicitly known.
///
/// ## DB mapping
///
/// | `EegGesetz` | DB `eeg_gesetz` SMALLINT |
/// |---|---|
/// | `Kwkg` | `0` |
/// | `Eeg2000` | `2000` |
/// | `Eeg2004` | `2004` |
/// | `Eeg2009` | `2009` |
/// | `Eeg2012` | `2012` or `2014` (EEG 2014 was an amendment to EEG 2012) |
/// | `Eeg2017` | `2017` |
/// | `Eeg2021` | `2021` |
/// | `Eeg2023` | `2023` |
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "SCREAMING_SNAKE_CASE"))]
pub enum EegGesetz {
    /// KWKG — Kraft-Wärme-Kopplungsgesetz. No EEG §51/§52 rules.
    Kwkg,
    /// EEG 2000 (BGBl I 2000 S. 305).
    Eeg2000,
    /// EEG 2004 (BGBl I 2004 S. 1918).
    Eeg2004,
    /// EEG 2009 (BGBl I 2009 S. 2633).
    Eeg2009,
    /// EEG 2012 + 2014 amendment (BGBl I 2012 S. 1754; BGBl I 2014 S. 1066).
    Eeg2012,
    /// EEG 2017 (BGBl I 2017 S. 2532).
    ///
    /// Applies to plants commissioned 2016-01-01 through 2020-12-31
    /// (§100 Abs. 1 Satz 4 EEG 2017, §100 EEG 2021 Abs. 2 Nr. 13, §100 EEG 2023 Abs. 1).
    Eeg2017,
    /// EEG 2021 (BGBl I 2021 S. 3642).
    ///
    /// Applies to plants commissioned 2021-01-01 through 2022-12-31
    /// (§100 EEG 2023 Abs. 1).
    Eeg2021,
    /// EEG 2023 (BGBl I 2023 Nr. 1 vom 10.01.2023, last amended 23.12.2025).
    ///
    /// Applies to plants commissioned from 2023-01-01. §51 splits again inside
    /// this range at the Solarspitzengesetz cut-over (25.02.2025), which is why
    /// settlement uses the dated §51 cohort.
    Eeg2023,
}

impl EegGesetz {
    // ── §52 Pflichtverstöße ───────────────────────────────────────────────────

    /// Whether MaStR non-registration **suspends Vergütung to EUR 0** for this EEG version.
    ///
    /// - `true` → old §52 regime (EEG ≤2021 via §100 Übergangsregelung): Vergütung = 0
    ///   until the plant is registered. Use `SettleInput.is_sanctioned = true`.
    /// - `false` → new §52 EEG 2023 regime: the operator pays a **separate penalty**
    ///   of €10/kW/month (§52 Abs. 2 EEG 2023); Vergütung is NOT suspended.
    ///   Use `SettleInput.pflichtverstoss` instead.
    pub fn mastr_nichtregistrierung_suspendiert_verguetung(self) -> bool {
        match self {
            Self::Eeg2023 => false, // §52 EEG 2023: €10/kW penalty, Vergütung intact
            // EEG ≤2021 and KWKG: old §52 regime (Vergütung → 0)
            _ => true,
        }
    }

    // ── Inbetriebnahme-based inference ───────────────────────────────────────

    /// Infer the governing EEG version from the **commissioning year**.
    ///
    /// Use this only as a fallback when the operator has not explicitly stored
    /// `eeg_gesetz` in the plant registry. Operators should set `eeg_gesetz`
    /// explicitly to `EegGesetz::from_db_year(anlage.eeg_gesetz)`.
    ///
    /// ## Key boundary: §100 Abs. 1 Satz 4 EEG 2017
    ///
    /// Plants commissioned **before 2016-01-01** → `Eeg2012`.
    /// Plants commissioned from **2016-01-01** → `Eeg2017`.
    ///
    /// `None` for a commissioning year after
    /// [`LETZTE_TABELLIERTE_INBETRIEBNAHME`]: no Fassung is tabled for it.
    #[must_use]
    pub fn from_inbetriebnahme_year(year: i32) -> Option<Self> {
        Some(match year {
            ..=2004 => Self::Eeg2000,
            2005..=2008 => Self::Eeg2004,
            2009..=2011 => Self::Eeg2009,
            2012..=2015 => Self::Eeg2012, // §100 Abs. 1 Satz 4 EEG 2017
            2016..=2020 => Self::Eeg2017,
            2021..=2022 => Self::Eeg2021,
            y if y <= LETZTE_TABELLIERTE_INBETRIEBNAHME.year() => Self::Eeg2023,
            _ => return None,
        })
    }

    // ── DB round-trip ─────────────────────────────────────────────────────────

    /// Parse from the `eeg_gesetz` DB column (SMALLINT).
    ///
    /// Accepts **both canonical values** (0, 2000, 2004, 2009, 2012, 2017, 2021, 2023)
    /// and **non-canonical years** by mapping commissioning year ranges to the governing law:
    ///
    /// | DB value | Maps to | Reason |
    /// |---|---|---|
    /// | `0` | `Kwkg` | KWKG, no EEG rules |
    /// | 1–2003 | `Eeg2000` | EEG 2000 era |
    /// | 2004–2008 | `Eeg2004` | EEG 2004 era |
    /// | 2009–2011 | `Eeg2009` | EEG 2009 era |
    /// | 2012–2015 | `Eeg2012` | EEG 2012 + 2014 amendment |
    /// | 2016–2020 | `Eeg2017` | §100 Abs. 1 Satz 4 EEG 2017 |
    /// | 2021–2022 | `Eeg2021` | §100 EEG 2023: old plants use EEG 2021 |
    /// | 2023–2026 | `Eeg2023` | Current law |
    ///
    /// Returns `Err` for a non-positive year (`<= 0`), and for a year after
    /// [`LETZTE_TABELLIERTE_INBETRIEBNAHME`], for which no Fassung is tabled.
    ///
    /// # Example
    ///
    /// ```rust
    /// use eeg_billing::EegGesetz;
    ///
    /// // Canonical values
    /// assert_eq!(EegGesetz::from_db_year(2017).unwrap(), EegGesetz::Eeg2017);
    /// assert_eq!(EegGesetz::from_db_year(2023).unwrap(), EegGesetz::Eeg2023);
    /// assert_eq!(EegGesetz::from_db_year(0).unwrap(),    EegGesetz::Kwkg);
    ///
    /// // Non-canonical years map to the governing law (defensive correctness)
    /// assert_eq!(EegGesetz::from_db_year(2018).unwrap(), EegGesetz::Eeg2017);
    /// assert_eq!(EegGesetz::from_db_year(2020).unwrap(), EegGesetz::Eeg2017);
    /// assert_eq!(EegGesetz::from_db_year(2022).unwrap(), EegGesetz::Eeg2021);
    /// assert_eq!(EegGesetz::from_db_year(2024).unwrap(), EegGesetz::Eeg2023);
    ///
    /// // Bestandsschutz boundary (§100 Abs. 1 Satz 4 EEG 2017)
    /// assert_eq!(EegGesetz::from_db_year(2016).unwrap(), EegGesetz::Eeg2017);
    /// assert_eq!(EegGesetz::from_db_year(2015).unwrap(), EegGesetz::Eeg2012);
    ///
    /// // 2014 = EEG 2014 amendment to EEG 2012 base law
    /// assert_eq!(EegGesetz::from_db_year(2014).unwrap(), EegGesetz::Eeg2012);
    /// ```
    pub fn from_db_year(y: i16) -> Result<Self, InvalidEegGesetz> {
        match y {
            0 => Ok(Self::Kwkg),
            1..=2003 => Ok(Self::Eeg2000),
            2004..=2008 => Ok(Self::Eeg2004),
            2009..=2011 => Ok(Self::Eeg2009),
            2012..=2015 => Ok(Self::Eeg2012),
            2016..=2020 => Ok(Self::Eeg2017),
            2021..=2022 => Ok(Self::Eeg2021),
            2023..=2026 => Ok(Self::Eeg2023),
            _ => Err(InvalidEegGesetz(y)), // negative values, untabled vintages
        }
    }

    /// The canonical DB column value for this variant.
    pub fn to_db_year(self) -> i16 {
        match self {
            Self::Kwkg => 0,
            Self::Eeg2000 => 2000,
            Self::Eeg2004 => 2004,
            Self::Eeg2009 => 2009,
            Self::Eeg2012 => 2012,
            Self::Eeg2017 => 2017,
            Self::Eeg2021 => 2021,
            Self::Eeg2023 => 2023,
        }
    }
}

impl Default for EegGesetz {
    /// Default to EEG 2023 (current law) — safe for new plants.
    fn default() -> Self {
        Self::Eeg2023
    }
}

/// The last commissioning day a tabled EEG Fassung governs: **31 December 2026**.
///
/// A plant keeps the EEG in force at its commissioning. The EEG 2027
/// (BGBl. 2026 I Nr. 426) is not tabled, so [`EegGesetz::from_inbetriebnahme_year`]
/// answers `None` for a later year, and [`crate::calculate_settlement`] refuses
/// the settlement as [`crate::SettlementStatus::FassungNichtTabelliert`] — unless
/// an award from an earlier Gebotstermin keeps the plant on the EEG 2023
/// ([`Anspruch`]).
pub const LETZTE_TABELLIERTE_INBETRIEBNAHME: time::Date = time::macros::date!(2026 - 12 - 31);

// ── § 101 Abs. 1 EEG 2023 — § 100 Abs. 47 under the Genehmigungsvorbehalt ────

/// The day the European Commission's state-aid approval made **§ 100 Abs. 47
/// EEG 2023** applicable — `None` until it is given.
///
/// § 101 Abs. 1 Satz 1 EEG 2023 reserves „§ 100 Absatz 35 und 47" until „der
/// beihilferechtlichen Genehmigung durch die Europäische Kommission"
/// (Arbeitsausgabe 23.12.2025, p. 218). Abs. 47 is the opt-in of a
/// Bestandsanlage into §§ 51 and 51a with the 0,6 ct/kWh uplift
/// ([`crate::negativpreis::SECT51_OPTIN_ZUSCHLAG_CT_KWH`]); without the
/// approval a declaration neither earns the uplift nor moves the plant off its
/// own Fassung's negative-price rule.
pub const SECT100_ABS47_GENEHMIGT_AB: Option<time::Date> = None;

/// Whether § 100 Abs. 47 EEG 2023 may be applied to the period starting
/// `periodenbeginn`, given the approval date `genehmigt_ab`.
///
/// Keyed on the supply period like [`sect51b_im_zeitraum`]; an unknown period or
/// an absent approval is `false`.
#[must_use]
pub fn sect100_abs47_anwendbar_ab(
    genehmigt_ab: Option<time::Date>,
    periodenbeginn: Option<time::Date>,
) -> bool {
    matches!((genehmigt_ab, periodenbeginn), (Some(ab), Some(d)) if d >= ab)
}

/// Whether § 100 Abs. 47 EEG 2023 may be applied to the period starting
/// `periodenbeginn` — [`sect100_abs47_anwendbar_ab`] at
/// [`SECT100_ABS47_GENEHMIGT_AB`].
#[must_use]
pub fn sect100_abs47_anwendbar(periodenbeginn: Option<time::Date>) -> bool {
    sect100_abs47_anwendbar_ab(SECT100_ABS47_GENEHMIGT_AB, periodenbeginn)
}

// ── Error type ────────────────────────────────────────────────────────────────

/// Returned by [`EegGesetz::from_db_year`] when the value is not a known EEG year.
#[derive(Debug, thiserror::Error)]
#[error("unknown eeg_gesetz year: {0}")]
pub struct InvalidEegGesetz(pub i16);

// ── § 101 EEG 2023 — beihilferechtlicher Genehmigungsvorbehalt ───────────────

/// The day the European Commission's state-aid approval made **§ 51b EEG 2023**
/// applicable: **18 September 2025**.
///
/// § 101 Abs. 2 Satz 1 lists § 51b among the provisions that may be applied
/// "erst nach der beihilferechtlichen Genehmigung durch die Europäische
/// Kommission". Unlike the provisions in Satz 2 it names no fallback version, so
/// there is nothing to apply to an earlier period — and § 51b zeroes a tendered
/// biogas plant's anzulegender Wert whenever the spot price is at or below
/// 2 ct/kWh, which was common well before September 2025.
pub const SECT51B_GENEHMIGT_AB: time::Date = BIOMASSEPAKET_GENEHMIGT_AB;

/// Whether § 51b EEG 2023 applies to the whole settlement period `[von, bis]`.
///
/// Keyed on the **supply period**, not on when the invoice is written: a
/// Gutschrift issued in 2026 for August 2025 settles a supply § 51b did not
/// reach.
///
/// `Ok(false)` before the approval and, for good, for a § 100 Abs. 37 plant
/// (Satz 2, [`sect100_abs37_kohorte`]); `Ok(true)` from it. A period the
/// approval falls inside is refused like § 44b and § 50a
/// ([`sect101_abs2_fassung`]): § 51b reaches the days from 18.09.2025 and not
/// those before, and one settlement cannot state both, so the two parts are
/// billed as separate periods.
///
/// # Errors
///
/// [`GenehmigungImZeitraum`] for a period containing the approval day.
pub fn sect51b_im_zeitraum(
    von: time::Date,
    bis: time::Date,
    gebotstermin: Option<time::Date>,
) -> Result<bool, GenehmigungImZeitraum> {
    if sect100_abs37_kohorte(gebotstermin) {
        return Ok(false);
    }
    if von >= SECT51B_GENEHMIGT_AB {
        Ok(true)
    } else if bis >= SECT51B_GENEHMIGT_AB {
        Err(GenehmigungImZeitraum {
            genehmigt_ab: SECT51B_GENEHMIGT_AB,
            von,
            bis,
        })
    } else {
        Ok(false)
    }
}

// ── § 101 Abs. 2 Satz 2 / § 100 Abs. 37 EEG 2023 — the Fassung of 24.02.2025 ──

/// The day the European Commission approved the Biomassepaket: **18 September
/// 2025**.
///
/// BGBl. 2025 I Nr. 52, „Gesetz zur Änderung des Erneuerbare-Energien-Gesetzes
/// zur Flexibilisierung von Biogasanlagen und Sicherung der
/// Anschlussförderung" (21.02.2025), rewrites § 44b Abs. 1 Satz 3 (Art. 1
/// Nr. 9) and § 50a (Art. 1 Nr. 10) and puts both under § 101 Abs. 2. The
/// Bundesnetzagentur's Bekanntmachung of the Gebotstermin 1. Oktober 2025
/// (Ausschreibung Biomasse) states: „Die Europäische Kommission hat die im
/// „Gesetz zur Änderung des Erneuerbare-Energien-Gesetzes zur
/// Flexibilisierung von Biogasanlagen und Sicherung der Anschlussförderung“
/// enthaltenen Regelungen mit Entscheidung vom 18.09.2025 beihilferechtlich
/// genehmigt." (mirrored in `regulatories/bnetza/`). State aid case
/// SA.118542; the non-confidential decision is not yet published in the
/// Commission's register. The same approval dates [`SECT51B_GENEHMIGT_AB`].
pub const BIOMASSEPAKET_GENEHMIGT_AB: time::Date = time::macros::date!(2025 - 09 - 18);

/// The day **§ 44b Abs. 1 Satz 3 EEG 2023** became applicable in its current
/// Fassung ([`BIOMASSEPAKET_GENEHMIGT_AB`]).
///
/// § 101 Abs. 2 Satz 1 reserves it until „der beihilferechtlichen Genehmigung
/// durch die Europäische Kommission", and Satz 2 applies it „in der am 24.
/// Februar 2025 geltenden Fassung" until then (Arbeitsausgabe 23.12.2025,
/// p. 218). That Fassung exempts only § 44 plants from the 45 %-Quote; the
/// current one also exempts „Biogasanlagen, die einen Zuschlag nach § 39
/// erhalten haben" (Nr. 2).
pub const SECT44B_ABS1_S3_GENEHMIGT_AB: Option<time::Date> = Some(BIOMASSEPAKET_GENEHMIGT_AB);

/// The day **§ 50a Abs. 1 Satz 1 and Abs. 2 EEG 2023** became applicable in
/// their current Fassung ([`BIOMASSEPAKET_GENEHMIGT_AB`]). Before it the
/// Fassung of 24.02.2025 applies (§ 101 Abs. 2 Satz 2): a Flexibilitätszuschlag
/// of 65 instead of 100 Euro pro Kilowatt installierter Leistung und Jahr
/// ([`sect50a_zuschlag_eur_kw_jahr`]).
pub const SECT50A_GENEHMIGT_AB: Option<time::Date> = Some(BIOMASSEPAKET_GENEHMIGT_AB);

/// Which Fassung of a § 101 Abs. 2 Satz 2 provision governs a settlement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Sect101Abs2Fassung {
    /// „in der am 24. Februar 2025 geltenden Fassung" — before the approval,
    /// and for good for a § 100 Abs. 37 plant.
    Vom24Februar2025,
    /// The Fassung in force, from the approval on.
    Geltend,
}

/// A settlement period an approval date falls inside: the days before it
/// settle under one Fassung, the days from it under the other.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error(
    "die beihilferechtliche Genehmigung vom {genehmigt_ab} fällt in den Abrechnungszeitraum \
     {von}–{bis}: § 101 Abs. 2 EEG 2023 trennt ihn in zwei Fassungen"
)]
pub struct GenehmigungImZeitraum {
    /// The approval day.
    pub genehmigt_ab: time::Date,
    /// First day of the period.
    pub von: time::Date,
    /// Last day of the period.
    pub bis: time::Date,
}

/// § 100 Abs. 37 Satz 1 EEG 2023 — whether a plant's anzulegender Wert was set
/// „in einem Zuschlagsverfahren eines Gebotstermins nach dem Ablauf des 31.
/// Dezember 2022 und vor dem 24. Februar 2025" (Arbeitsausgabe 23.12.2025,
/// p. 214).
///
/// Such a plant keeps the Fassung of 24.02.2025 of the listed provisions for
/// good, and Satz 2 never applies § 39i Abs. 2a or § 51b to it. The test is
/// the **Gebotstermin**, not the day the Zuschlag was notified: a Gebotstermin
/// of 01.02.2025 is awarded weeks after 24.02.2025 and is still in the cohort.
#[must_use]
pub fn sect100_abs37_kohorte(gebotstermin: Option<time::Date>) -> bool {
    gebotstermin.is_some_and(|g| {
        g > time::macros::date!(2022 - 12 - 31) && g < time::macros::date!(2025 - 02 - 24)
    })
}

/// The Fassung of a § 101 Abs. 2 Satz 2 provision for the period `[von, bis]`.
///
/// A § 100 Abs. 37 plant takes the Fassung of 24.02.2025 whatever the date;
/// any other plant takes it until `genehmigt_ab`, and the current one from it.
///
/// # Errors
///
/// [`GenehmigungImZeitraum`] for a period the approval falls inside — it is
/// settled in two parts, never under one Fassung.
pub fn sect101_abs2_fassung(
    genehmigt_ab: Option<time::Date>,
    von: time::Date,
    bis: time::Date,
    gebotstermin: Option<time::Date>,
) -> Result<Sect101Abs2Fassung, GenehmigungImZeitraum> {
    if sect100_abs37_kohorte(gebotstermin) {
        return Ok(Sect101Abs2Fassung::Vom24Februar2025);
    }
    match genehmigt_ab {
        Some(ab) if von >= ab => Ok(Sect101Abs2Fassung::Geltend),
        Some(ab) if bis >= ab => Err(GenehmigungImZeitraum {
            genehmigt_ab: ab,
            von,
            bis,
        }),
        _ => Ok(Sect101Abs2Fassung::Vom24Februar2025),
    }
}

/// § 50a Abs. 1 Satz 1 EEG 2023 — the Flexibilitätszuschlag in Euro pro
/// Kilowatt installierter Leistung und Jahr, by Fassung.
///
/// Fassung of 24.02.2025 (as amended by BGBl. 2024 I Nr. 327,
/// gesetze-im-internet.de print, p. 81):
/// „65 Euro pro Kilowatt installierter Leistung und Jahr"; current Fassung
/// (Arbeitsausgabe 23.12.2025, p. 133): „100 Euro pro Kilowatt installierter
/// Leistung und Jahr". Satz 2's 50 Euro for the Leistungsteil a
/// Flexibilitätsprämie was drawn on is the same in both.
#[must_use]
pub const fn sect50a_zuschlag_eur_kw_jahr(fassung: Sect101Abs2Fassung) -> rust_decimal::Decimal {
    match fassung {
        Sect101Abs2Fassung::Vom24Februar2025 => {
            rust_decimal::Decimal::from_parts(65, 0, 0, false, 0)
        }
        Sect101Abs2Fassung::Geltend => rust_decimal::Decimal::from_parts(100, 0, 0, false, 0),
    }
}

/// § 44b Abs. 1 EEG 2023 — whether the 45 %-Quote of Sätze 1 and 2 reaches a
/// plant's Strom aus Biogas, in the Fassung `fassung` of Satz 3.
///
/// Satz 1 reaches Strom aus Biogas from plants „mit einer installierten
/// Leistung von mehr als 100 Kilowatt". Satz 3 exempts
/// - in both Fassungen, Strom „aus Anlagen im Sinn des § 44, in denen Biogas
///   eingesetzt wird, das durch anaerobe Vergärung von Biomasse … gewonnen
///   worden ist" (`sect44_anlage`), and
/// - in the current Fassung only, Nr. 2: Strom „aus Biogasanlagen, die einen
///   Zuschlag nach § 39 erhalten haben" (`sect39_zuschlag`).
///
/// The Fassung of 24.02.2025 (as amended by BGBl. 2024 I Nr. 327,
/// gesetze-im-internet.de print, p. 74) reads: „Die Sätze 1 und 2
/// sind nicht für Strom aus Anlagen im Sinn von § 44 anzuwenden, in denen
/// Biogas eingesetzt wird, das durch anaerobe Vergärung von Biomasse im Sinn
/// der Biomasseverordnung gewonnen worden ist."
#[must_use]
pub fn sect44b_quote_anwendbar(
    biogas: bool,
    leistung_kw: rust_decimal::Decimal,
    sect44_anlage: bool,
    sect39_zuschlag: bool,
    fassung: Sect101Abs2Fassung,
) -> bool {
    let ausgenommen = sect44_anlage || (fassung == Sect101Abs2Fassung::Geltend && sect39_zuschlag);
    biogas && leistung_kw > rust_decimal::Decimal::ONE_HUNDRED && !ausgenommen
}

// ── § 104 Abs. 1 EEG 2027 — claims held until the state-aid approval ─────────

/// The first day a claim founded on it arises under the EEG 2027.
const EEG2027_AB: time::Date = time::macros::date!(2027 - 01 - 01);

/// First supply day of the EEG 2023.
const EEG2023_AB: time::Date = time::macros::date!(2023 - 01 - 01);

/// What an EEG payment claim rests on.
///
/// § 100 Abs. 1 EEG 2027 (BGBl. 2026 I Nr. 426 S. 44) keeps the EEG in the version
/// of 31.12.2026 for a plant commissioned before 01.01.2027 **or** whose
/// anzulegender Wert a tender with an earlier Gebotstermin set; the earlier of
/// the two dates therefore decides.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Anspruch {
    /// The plant's commissioning day.
    pub inbetriebnahme: Option<time::Date>,
    /// The Gebotstermin of the award the anzulegender Wert comes from.
    pub gebotstermin: Option<time::Date>,
    /// Last day of the support, set only for the payment that follows it: that
    /// claim arises the day after, whatever the plant's age.
    pub foerderende: Option<time::Date>,
}

impl Anspruch {
    /// The day the claim is founded on; `None` where nothing recorded says.
    #[must_use]
    pub fn begruendet_am(&self) -> Option<time::Date> {
        if let Some(ende) = self.foerderende {
            return ende.next_day();
        }
        match (self.inbetriebnahme, self.gebotstermin) {
            (Some(i), Some(g)) => Some(i.min(g)),
            (i, _) => i,
        }
    }

    /// Whether the claim for the supply period starting `periodenbeginn` is
    /// one the EEG 2027 founds. A period before 2027 cannot be; an unknown
    /// founding day in a later one counts as one, because a claim is not paid
    /// on the strength of not knowing what it rests on.
    #[must_use]
    pub fn nach_eeg2027(&self, periodenbeginn: time::Date) -> bool {
        periodenbeginn >= EEG2027_AB && self.begruendet_am().is_none_or(|d| d >= EEG2027_AB)
    }
}

/// The recorded state-aid approval of the EEG 2027.
///
/// § 104 Abs. 1 (BGBl. 2026 I Nr. 426 S. 46) lets the reserved provisions be
/// applied „erst nach der beihilferechtlichen Genehmigung durch die
/// Europäische Kommission und nur nach Maßgabe dieser Genehmigung"; Abs. 2 has
/// it announced in the Bundesanzeiger. Whether a rule lies inside the
/// approval's conditions is read off that notice by the operator.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(try_from = "BeihilfegenehmigungEintrag"))]
pub struct Beihilfegenehmigung {
    /// When the decision reached the Bundesregierung.
    pub eingang: time::Date,
    /// First supply day the decision covers.
    pub gilt_ab: time::Date,
    /// Last supply day the decision covers; `None` for an open end.
    pub gilt_bis: Option<time::Date>,
    /// The Bundesanzeiger notice (§ 104 Abs. 2 EEG 2027).
    pub bundesanzeiger: String,
}

/// A recorded approval that ends before it starts.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("Genehmigung gilt_bis {gilt_bis} liegt vor gilt_ab {gilt_ab}")]
pub struct BeihilfegenehmigungUngueltig {
    /// The record's first supply day.
    pub gilt_ab: time::Date,
    /// The record's last supply day.
    pub gilt_bis: time::Date,
}

impl Beihilfegenehmigung {
    /// Whether the record covers the supply day `d`.
    #[must_use]
    pub fn deckt(&self, d: time::Date) -> bool {
        self.gilt_ab <= d && self.gilt_bis.is_none_or(|bis| d <= bis)
    }
}

/// The serialized form of a [`Beihilfegenehmigung`], checked on the way in.
#[cfg(feature = "serde")]
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct BeihilfegenehmigungEintrag {
    eingang: time::Date,
    gilt_ab: time::Date,
    #[serde(default)]
    gilt_bis: Option<time::Date>,
    bundesanzeiger: String,
}

#[cfg(feature = "serde")]
impl TryFrom<BeihilfegenehmigungEintrag> for Beihilfegenehmigung {
    type Error = BeihilfegenehmigungUngueltig;

    fn try_from(e: BeihilfegenehmigungEintrag) -> Result<Self, Self::Error> {
        if let Some(gilt_bis) = e.gilt_bis.filter(|bis| *bis < e.gilt_ab) {
            return Err(BeihilfegenehmigungUngueltig {
                gilt_ab: e.gilt_ab,
                gilt_bis,
            });
        }
        Ok(Self {
            eingang: e.eingang,
            gilt_ab: e.gilt_ab,
            gilt_bis: e.gilt_bis,
            bundesanzeiger: e.bundesanzeiger,
        })
    }
}

/// Whether a payment may be made before the Commission has decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Beihilfevorbehalt<'a> {
    /// The claim is not founded under the EEG 2027: § 104 Abs. 1 leaves it alone.
    Frei,
    /// Founded under the EEG 2027, and a recorded approval covers the period.
    Genehmigt(&'a Beihilfegenehmigung),
    /// Founded under the EEG 2027 without a recorded approval for the period.
    Offen,
}

impl Beihilfevorbehalt<'_> {
    /// `true` unless the payment is held.
    #[must_use]
    pub const fn zahlbar(&self) -> bool {
        !matches!(self, Self::Offen)
    }
}

/// The reservation of § 104 Abs. 1 EEG 2027 for one claim and supply period.
///
/// It holds the listed provisions only „soweit sie Strom aus Anlagen betreffen,
/// für den nach diesem Gesetz nach dem 31. Dezember 2026 ein Anspruch
/// begründet wird" (BGBl. 2026 I Nr. 426 S. 46). A plant already supported keeps
/// being paid in 2027 without any approval. An unknown period is held.
#[must_use]
pub fn beihilfevorbehalt<'a>(
    anspruch: &Anspruch,
    periodenbeginn: Option<time::Date>,
    genehmigungen: &'a [Beihilfegenehmigung],
) -> Beihilfevorbehalt<'a> {
    let Some(d) = periodenbeginn else {
        return Beihilfevorbehalt::Offen;
    };
    if !anspruch.nach_eeg2027(d) {
        return Beihilfevorbehalt::Frei;
    }
    genehmigungen
        .iter()
        .find(|g| g.deckt(d))
        .map_or(Beihilfevorbehalt::Offen, Beihilfevorbehalt::Genehmigt)
}

// ── The Fassung of a payment period ──────────────────────────────────────────

/// The EEG Fassung that governs a **payment period** — distinct from
/// [`EegGesetz`], the plant's vintage.
///
/// The vintage still decides § 52 and the § 100 Übergangsbestimmungen; the
/// Fassung decides which statute a reduction of the anzulegender Wert is
/// read from, because the same § number carries a different rule in another
/// Fassung. Only Fassungen read from their text are tabled; a period outside
/// them has none, and a settlement that needs one is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Fassung {
    /// EEG 2023: every period from 01.01.2023 of a claim founded before 2027
    /// (§ 100 Abs. 1 EEG 2027).
    Eeg2023,
}

impl Fassung {
    /// The Fassung governing the payment period starting `periodenbeginn` of
    /// `anspruch`, or `None` where none is tabled: before 2023, and for a claim
    /// the EEG 2027 founds.
    #[must_use]
    pub fn fuer_periode(anspruch: &Anspruch, periodenbeginn: Option<time::Date>) -> Option<Self> {
        let d = periodenbeginn?;
        (d >= EEG2023_AB && !anspruch.nach_eeg2027(d)).then_some(Self::Eeg2023)
    }

    /// The suffix a § is cited with in this Fassung — `"EEG 2023"`.
    #[must_use]
    pub const fn zitat(self) -> &'static str {
        match self {
            Self::Eeg2023 => "EEG 2023",
        }
    }
}

#[cfg(test)]
mod beihilfe_tests {
    use super::*;
    use time::macros::date;

    const JANUAR: Option<time::Date> = Some(date!(2027 - 01 - 01));

    fn genehmigung() -> Beihilfegenehmigung {
        Beihilfegenehmigung {
            eingang: date!(2027 - 02 - 10),
            gilt_ab: date!(2027 - 01 - 01),
            gilt_bis: None,
            bundesanzeiger: "BAnz AT (Fixture)".to_owned(),
        }
    }

    fn anlage(inbetriebnahme: time::Date) -> Anspruch {
        Anspruch {
            inbetriebnahme: Some(inbetriebnahme),
            ..Anspruch::default()
        }
    }

    /// § 104 Abs. 1 reserves claims founded after 31.12.2026. A plant already
    /// running must be paid in January 2027 without any approval.
    #[test]
    fn an_existing_plant_is_paid_across_the_turn_of_the_year() {
        let bestand = anlage(date!(2026 - 12 - 31));
        assert_eq!(
            beihilfevorbehalt(&bestand, JANUAR, &[]),
            Beihilfevorbehalt::Frei
        );
        assert_eq!(
            Fassung::fuer_periode(&bestand, JANUAR),
            Some(Fassung::Eeg2023)
        );
    }

    #[test]
    fn a_new_plant_is_held_until_an_approval_covers_the_period() {
        let neu = anlage(date!(2027 - 01 - 01));
        assert!(!beihilfevorbehalt(&neu, JANUAR, &[]).zahlbar());
        let g = [Beihilfegenehmigung {
            gilt_bis: Some(date!(2027 - 06 - 30)),
            ..genehmigung()
        }];
        assert_eq!(
            beihilfevorbehalt(&neu, JANUAR, &g),
            Beihilfevorbehalt::Genehmigt(&g[0])
        );
        assert!(!beihilfevorbehalt(&neu, Some(date!(2027 - 07 - 01)), &g).zahlbar());
        assert!(!beihilfevorbehalt(&neu, None, &g).zahlbar());
        // The approval opens the payment; it does not table the EEG 2027.
        assert_eq!(Fassung::fuer_periode(&neu, JANUAR), None);
    }

    /// § 100 Abs. 1: an award from a Gebotstermin before 2027 keeps the plant
    /// on the EEG 2023, however late it is commissioned.
    #[test]
    fn a_2026_award_commissioned_later_stays_under_the_eeg_2023() {
        let a = Anspruch {
            gebotstermin: Some(date!(2026 - 12 - 01)),
            ..anlage(date!(2028 - 03 - 01))
        };
        assert_eq!(
            Fassung::fuer_periode(&a, Some(date!(2028 - 04 - 01))),
            Some(Fassung::Eeg2023)
        );
        let neu = Anspruch {
            gebotstermin: Some(date!(2027 - 02 - 01)),
            ..anlage(date!(2028 - 03 - 01))
        };
        assert!(!beihilfevorbehalt(&neu, Some(date!(2028 - 04 - 01)), &[]).zahlbar());
    }

    /// The payment after the support is its own claim: it arises on the day
    /// after the support ends, so 31.12.2026 is the first end that founds it
    /// under the EEG 2027.
    #[test]
    fn the_payment_after_support_is_founded_when_the_support_ends() {
        let ende = |foerderende| Anspruch {
            foerderende: Some(foerderende),
            ..anlage(date!(2006 - 05 - 01))
        };
        assert!(beihilfevorbehalt(&ende(date!(2025 - 12 - 31)), JANUAR, &[]).zahlbar());
        assert!(!beihilfevorbehalt(&ende(date!(2026 - 12 - 31)), JANUAR, &[]).zahlbar());
    }

    /// Before 2027 nothing can be founded under the EEG 2027; from 2027 an
    /// unrecorded founding day is held rather than assumed old.
    #[test]
    fn an_unknown_founding_day_is_held_from_2027_only() {
        let unbekannt = Anspruch::default();
        assert!(beihilfevorbehalt(&unbekannt, Some(date!(2026 - 12 - 01)), &[]).zahlbar());
        assert!(!beihilfevorbehalt(&unbekannt, JANUAR, &[]).zahlbar());
        assert_eq!(
            Fassung::fuer_periode(&unbekannt, Some(date!(2022 - 12 - 01))),
            None
        );
        assert_eq!(Fassung::fuer_periode(&unbekannt, None), None);
    }
}
