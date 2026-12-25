//! Pure EEG/KWKG feed-in settlement calculation for German energy markets.
//!
//! Calculates feed-in tariffs, market premiums and CHP surcharges synchronously.
//! Amounts use decimal arithmetic and are range-checked through [`crate::EuroAmount`].
//!
//! # Settlement schemes (10)
//!
//! | `SettlementScheme` | Formula | Legal basis |
//! |---|---|---|
//! | `FeedInTariff` | `kwh × verguetungssatz_ct / 100` | §21 EEG |
//! | `TenantElectricity` | Vergütung + `kwh × mieter_zuschlag_ct / 100` | §21 Abs. 3 EEG 2023 |
//! | `MarketPremium` | `max(0, AW − Marktwert) × kwh / 100` | §23a EEG + Anlage 1 |
//! | `MarketPremium` + `TariffSource::Auction` | same formula, AW from BNetzA tender | §§22a,28 EEG 2023 |
//! | `PostEeg` | `kwh × (min(Jahresmarktwert, 10 ct) − published deduction) / 100` | § 23b, § 53 Abs. 4 EEG 2023 |
//! | `Eigenverbrauch` | EUR 0 (no feed-in remuneration) | — |
//! | `KwkSurcharge` | `eligible_kwh × rate / 100` (Vollbenutzungsstunden-Grenze) | §§7, 8 KWKG |
//! | `FlexibilityPremium` | Vergütung + `kwh × flex_praemie_ct / 100` | §50b EEG 2023 (bestehende Anlagen) |
//! | `FlexibilitySurcharge` | `kw × rate / 12` (monthly capacity payment) | §50a EEG 2023 (neue Anlagen) |
//! | `TemporaryFeedInTariff` | `kwh × verguetungssatz_ct / 100` (reduced Ausfallvergütung) | §21 Abs. 1 Satz 1 Nr. 3 EEG 2023 |
//! | `SonstigeDirektvermarktung` | EUR 0 — revenue on the open market, no NB payment | §21a EEG |
//!
//! # Settlement inputs
//!
//! Supply the applicable tariff or award, feed-in and payment period. For § 51,
//! [`SettleInput::negativpreis_regime`] uses commissioning and the awarded
//! bid round (§ 100 Abs. 1 and 46 EEG 2023). For § 51b, supply metered kWh at
//! spot prices of 2 ct/kWh or less. [`ust::ust_vat`] reads the operator's VAT
//! status for the purchase document built by [`bridge::settlement_document`].
//!
//! # §24 EEG Anlagenerweiterung
//!
//! Plants extended with additional capacity blocks use [`CapacityBlock`].
//! Settlement is proportionally allocated across all blocks by installed kWp.
//!
//! # Quick start
//!
//! ```rust
//! use eeg_billing::{SettleInput, SettlementScheme, calculate_settlement, SettlementStatus};
//! use rust_decimal::Decimal;
//! use std::str::FromStr;
//!
//! fn d(s: &str) -> Decimal { Decimal::from_str(s).unwrap() }
//!
//! // §21 EEG 2023 — 100 kWh × 8.51 ct/kWh (Solarpaket I, ≤10 kWp Überschuss) = 8.51 EUR
//! let out = calculate_settlement(&SettleInput {
//!     scheme: eeg_billing::SettlementScheme::FeedInTariff { verguetungssatz_ct: d("8.51") },
//!     einspeisemenge_kwh: Some(d("100")),
//!     ..SettleInput::default()
//! });
//! assert_eq!(out.status, SettlementStatus::Calculated);
//! assert_eq!(out.settlement_eur, Some(d("8.51")));
//! ```
#![forbid(unsafe_code)]

pub mod ausgefoerdert;
pub mod aw_reductions;
pub mod biomasse;
pub mod bridge;
pub mod degression;
pub mod direktverm;
pub mod enfg;
mod error;
pub mod foerderdauer;
pub mod foerderungsende;
mod formula;
#[cfg(feature = "bo4e")]
pub mod gutschrift;
pub mod kwkg;
mod model;
pub mod negativpreis;
pub mod rates;
pub mod reductions;
pub mod scheme;
pub mod seed;
pub mod settlement_state;
pub mod technology;
pub mod ust;
pub mod version;
pub mod wind;
pub mod zusammenfassung;

/// A monetary amount in euro at 10⁻⁵-EUR resolution.
///
/// `billing` is currency-agnostic and names no currency in its own types.
/// EEG/KWKG Vergütung is euro-denominated by statute, so the alias is correct
/// here; it just belongs to the domain crate rather than the engine.
pub type EuroAmount = billing::Amount<5>;

pub use ausgefoerdert::{AusgefoerderteAnlage, KeineWeitergabe, Weitergabe};
pub use aw_reductions::{AwReductionApplied, AwReductionContext, Sect54SolarReduction};
pub use biomasse::{
    Zuschlag39, bemessungsleistung_stunden, sect39i_hoechstanteil, sect39i_mehrdeutig,
    sect44b_jahreskontingent_kwh,
};
pub use error::SettlementError;
pub use foerderdauer::{
    SECT51A_SOLAR_FACTOR_DENOMINATOR, calculate_pflichtzahlung, compute_billing_days_fraction,
    foerderendedatum_eeg, foerderendedatum_eeg_ausschreibung, foerderendedatum_repowering,
    foerderendedatum_wind_ausschreibung, kwk_eligible_kwh, kwk_max_kwh,
    pflichtzahlung_verjaehrt_am, sect52a_netztrennung_erforderlich,
    verguetungszeitraum_verlaengerung_qh, wind_onshore_korrekturfaktor_corrected_aw,
};
pub use formula::calculate_settlement;
pub use kwkg::{
    KwkAnlagenart, KwkAnspruchError, KwkAnspruchsgrundlage, KwkFoerderdauerInput,
    KwkLeistungsanteil, KwkVerwendung, KwkZuschlagInput, foerderdauer_vollbenutzungsstunden,
    jahreshoechstbetrag_vollbenutzungsstunden, jahreskontingent_kwh, zuschlag_anspruch,
    zuschlag_ct_kwh, zuschlag_leistungsanteile,
};
pub use model::{
    CapacityBlock, Pflichtverstoss, SanktionAlt, SanktionsTyp, SettleInput, SettleOutput,
    SettlePosition, SettlementStatus,
};
pub use negativpreis::{
    NegativpreisInterval, NegativpreisRegime, NegativpreisResult, PilotWindBasis,
    derive_negativpreis, derive_negativpreis_with_context,
};
pub use scheme::{
    ANLAGE1_NR2_STICHTAG, AusschreibungMetadata, CorrectionReason, MarktpreisKategorie,
    Marktwertserie, Monatsmarktwertart, Paragraph100Rule, SettlementScheme, SettlementType,
    TariffSource, marktwertserie,
};
pub use seed::{VerguetungssatzRow, verguetungssatz_rows};
pub use technology::{
    ErzeugungsArt, InbetriebnahmeTyp, InvalidErzeugungsArt, InvalidInbetriebnahmeTyp,
    RepoweringScope,
};
pub use version::{
    Anspruch, BIOMASSEPAKET_GENEHMIGT_AB, Beihilfegenehmigung, BeihilfegenehmigungUngueltig,
    Beihilfevorbehalt, EegGesetz, Fassung, GenehmigungImZeitraum, InvalidEegGesetz,
    LETZTE_TABELLIERTE_INBETRIEBNAHME, SECT44B_ABS1_S3_GENEHMIGT_AB, SECT50A_GENEHMIGT_AB,
    SECT100_ABS47_GENEHMIGT_AB, Sect101Abs2Fassung, beihilfevorbehalt, sect44b_quote_anwendbar,
    sect50a_zuschlag_eur_kw_jahr, sect51b_im_zeitraum, sect100_abs37_kohorte,
    sect100_abs47_anwendbar, sect100_abs47_anwendbar_ab, sect101_abs2_fassung,
};
pub use zusammenfassung::{
    AnlageFuerZusammenfassung, SolarMontage, Steckersolar, ZusammenfassungErgebnis,
    ZusammenfassungGrund, sind_eine_anlage, zusammenlegung_within_12_months,
};

// Domain module guide:
// degression: §49 semi-annual solar AW degression — degressionsstufen, abgesenkter_wert
// direktverm: §§20–22 Veräußerungsformen — Direktvermarktungspflicht (§21 Abs.1 S.1 Nr.1),
//   Ausschreibungspflicht (§22 Abs.2–5), Zuordnung und Wechsel (§21b/§21c)
// (The Eigenverbrauch/Überschuss split and the §42b EnWG GGV allocation live in the external
//  `metering` crate — allocation::formula::Formula, allocation::community::allocate — evaluated by edmd.)
// reductions: §52 Pflichtzahlungen — apply_sect52_netting, ReductionPipeline (euro level)
// aw_reductions: §§53b–54 — cuts to the anzulegender Wert, applied before the formula
// zusammenfassung: §24 Abs. 1 — sind_eine_anlage, the full Sätze 1–5 decision
// settlement_state: Monthly lifecycle state machine — SettlementPeriodState, derive_settlement_state
// wind:  §36h Korrekturfaktor, Standortklasse, reference yield model
// biomasse: §§42–44 fuel classes, Güllekleinanlage (≤75 kW, ≥80 % Gülle), §39i Abs. 1
// kwkg: §§7–9 KWKG — Zuschlag je Leistungsanteil, Vollbenutzungsstunden, Jahreshöchstbetrag
// seed: the §§40–49 net Einspeisevergütung series as flat rows, for a service's reference table
// foerderungsende: FoerderendeGrund enum, SanktionStatus lifecycle
// scheme: SettlementScheme, TariffSource, Paragraph100Rule, SettlementType
