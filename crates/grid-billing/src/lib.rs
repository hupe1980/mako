//! Role-neutral **German grid settlement calculation** engine.
//!
//! Covers all DSO/TSO-side INVOIC documents:
//! - **NNE** (Netznutzungsentgelt) — PID 31002 (NN-Rechnung, Strom + Gas)
//! - **MMM** (Mehr-/Mindermengensaldo) — PIDs 31005/31006 (aggregiert Gas 31007/31008)
//! - **MSB** (Messstellenbetrieb) — PID 31009
//!
//! ## Calculation flow
//!
//! ```text
//! Input → validation → Settlement Engine → SettlementResult → into_rechnung() (service layer)
//! ```
//!
//! [`SettlementResult`] is the canonical output. The service layer (`netzbilanzd`,
//! `invoicd`) converts it to BO4E `Rechnung`. This keeps `grid-billing`
//! publishable to crates.io without pulling in the internal `rubo4e` crate.
//!
//! ## Explainability
//!
//! Every [`SettlementPosition`] carries a [`CalculationTrace`] with:
//! - input values (quantity, unit price)
//! - gross intermediate result before rounding
//! - applicable [`LegalReference`]s (e.g. `StromNEV §17`, `KAV §2`)
//! - the [`TariffSource`] justifying each rate
//!
//! ## No float money
//!
//! Quantities, rates, and factors are `rust_decimal::Decimal`; every EUR
//! result is range-checked through the `crate::EuroAmount` newtype
//! (`Amount<5>`) before it leaves the crate.
//!
//! ## Example
//!
//! ```rust,no_run
//! use grid_billing::{
//!     ArbeitspreisModell, InvoiceDocument, KaKundengruppe, Konzessionsabgabe, MengePreis,
//!     NneInput, SettlementPeriod, settle_nne,
//! };
//! use rust_decimal::Decimal;
//! use time::macros::date;
//!
//! fn d(s: &str) -> Decimal { Decimal::from_str_exact(s).unwrap() }
//!
//! // The engine is given what was supplied and at what rates — no invoice
//! // number, no issue date, no Prüfidentifikator.
//! let settlement = settle_nne(&NneInput {
//!     blindarbeit: None,
//!     malo_id: "51238696012".into(),
//!     nb_mp_id: "9900357000004".into(),
//!     lf_mp_id: "9900012345678".into(),
//!     period: SettlementPeriod::new(date!(2026-01-01), date!(2026-01-31))?,
//!     // One value, not twelve loose fields: flat rate and the three §14a
//!     // modules are mutually exclusive by construction.
//!     arbeitspreis: ArbeitspreisModell::Einheitlich(MengePreis {
//!         menge_kwh: d("1500"),
//!         preis_ct_per_kwh: d("3.5"),
//!     }),
//!     leistungspreis: None,
//!     letztverbrauchergruppe: Default::default(),
//!     // A′ has no EnFG 1-GWh boundary, so the year to date does not place it.
//!     enfg_jahresvorverbrauch_kwh: None,
//!     sect19_umlage_ct_per_kwh: None,
//!     offshore_umlage_ct_per_kwh: None,
//!     kwkg_umlage_ct_per_kwh: None,
//!     grundpreis: None,
//!     // Recorded so an auditor can check the rate came from the right sheet.
//!     netzebene: Some(grid_billing::netzebene::Netzebene::Niederspannung),
//!     sect19: None,
//!     gas_kapazitaet: None,
//!     jahreshoechstleistung_kw: None,
//!     jahresarbeit_kwh: Some(d("18000")),
//!     // Rate and customer group travel together, so the KAV §2 Höchstbetrag is
//!     // always checked.
//!     konzessionsabgabe: Some(Konzessionsabgabe {
//!         satz_ct_per_kwh: d("0.11"),
//!         klasse: KaKundengruppe::Sondervertragskunde,
//!         // § 2 Abs. 7 classification facts, where the settlement holds them,
//!         // and the Abs. 4 Grenzpreisvergleich a Sondervertragskunde requires.
//!         niederspannung: None,
//!         grenzpreis: Some(grid_billing::Grenzpreisvergleich {
//!             durchschnittspreis_ct_per_kwh: d("24.80"),
//!             grenzpreis_ct_per_kwh: d("18.20"),
//!         }),
//!     }),
//!     tariff_sheet_id: Some("Preisblatt-NNE-2025-Q1".into()),
//!     sparte: grid_billing::Sparte::Strom,
//! })?;
//!
//! // Every position explains itself:
//! for pos in &settlement.positions {
//!     println!("{}: {}", pos.text, pos.trace.explanation);
//! }
//! for r in settlement.all_legal_refs() {
//!     println!("  → {r}");
//! }
//!
//! // Presenting it as an invoice is a separate step, and the only place
//! // document identity enters.
//! let document = InvoiceDocument {
//!     settlement,
//!     pid: 31002,
//!     rechnungsnummer: "NNE-2025-001".into(),
//!     correction_of: None,
//!     invoice_date: date!(2025-02-15),
//!     due_date: date!(2025-03-15),
//!     // Cadence is a document fact (`IMD+7081`), and Abschläge are deducted
//!     // from what is owed rather than from what was supplied.
//!     cadence: Some(grid_billing::Rechnungscharakter::Monatsrechnung),
//!     abschlaege: Vec::new(),
//! };
//! for (number, pos) in document.numbered_positions() {
//!     println!("{number}. {}", pos.text);
//! }
//! # Ok::<(), grid_billing::BillingError>(())
//! ```
#![forbid(unsafe_code)]

pub mod bilanzausgleich;
pub mod billing;
/// BO4E bridge (feature `bo4e`): [`crate::InvoiceDocument`] → `rubo4e` Rechnung.
#[cfg(feature = "bo4e")]
pub mod bo4e;
pub mod error;
pub mod gas;
pub mod msbg;
pub mod netzebene;
pub mod redispatch;
pub mod regulatory;
pub mod sect18;
pub mod sect19;
pub mod stromsteuer;
pub mod types;
pub mod umlagen;
pub mod umsatzsteuer;

/// A monetary amount in euro at 10⁻⁵-EUR resolution.
///
/// `billing` is currency-agnostic and names no currency in its own types.
/// Netznutzungsentgelte are euro-denominated by statute, so the alias is correct
/// here; it just belongs to the domain crate rather than the engine.
pub type EuroAmount = ::billing::Amount<5>;

pub use bilanzausgleich::{
    Anpassung, Anwendungsbereich, Aufwendungsersatz, IntradayIndex, IntradayPreis,
    Kostenanerkennung, Quartal, Quartalswerte, Viertelstunde, aufwendungsersatz, kostenanerkennung,
    quartalswerte,
};
pub use billing::{
    correct, reverse, settle_abschlag, settle_gas_awh, settle_mmm, settle_msb, settle_nne,
};
pub use error::BillingError;
pub use gas::GasKapazitaet;
pub use redispatch::{
    AusfallarbeitBasis, RedispatchVerguetung, RedispatchVerguetungInput, RedispatchVerguetungsart,
    bilarem_finanzielle_korrektur, eeg_entgangene_einnahmen, redispatch_verguetung,
};
pub use regulatory::{
    // Which rules were in force for the delivery period — resolved once, at
    // the edge, and recorded on every SettlementResult.
    EntgeltAchse,
    EntgeltRegime,
    GASNEV_LETZTER_TAG,
    GasEntgeltRegime,
    NetzzugangRegime,
    RegulatoryRegime,
    SECT19_ABS3_LETZTER_TAG,
    SECT19_ABS3_UEBERGANG_ENDE,
};
pub use stromsteuer::{stromsteuer_for_year, stromsteuer_rechtsgrundlage};
pub use types::{
    // Abschlagsrechnung — a payment on account, and its later deduction.
    AbschlagGrundlage,
    AbschlagInput,
    Abschlagsverrechnung,
    // The settlement — what is owed and why.
    ArbeitspreisModell,
    // AWH positions
    AwhPositionInput,
    // BDEW Artikelnummer bridge — maps SettlementPosition.kind → BdewArtikelnummer in service layer
    BillingPositionKind,
    // Reactive energy and the terms its excess is charged on.
    Blindarbeit,
    // Domain types for explainability + audit
    CalculationTrace,
    // Input types
    GasAwhInput,
    GemeindeGroesse,
    // § 2 Abs. 4 / Abs. 5 Nr. 2 KAV — whether a Konzessionsabgabe may be charged at all.
    Grenzpreisvergleich,
    Grundpreis,
    // Presenting a settlement as an invoice: numbers, dates, Prüfidentifikator.
    InvoiceDocument,
    KaKundengruppe,
    Konzessionsabgabe,
    KorrekturGrund,
    LegalReference,
    Leistungspreis,
    // Which of the two §17 StromNEV Leistungspreissysteme a price sheet states.
    LeistungspreisSystem,
    MengePreis,
    MmmInput,
    MsbEmpfaengerRolle,
    MsbInput,
    MsbRechnungsempfaenger,
    MsbTagespreise,
    NneInput,
    // The pricing formula behind a rate, as a value rather than a document.
    PriceReference,
    PriceStep,
    QuantityUnit,
    Rechnungscharakter,
    Reduktionsfaktor,
    // §14a module type (replaces module: u8 for type safety)
    Sect14aModule,
    SettlementPeriod,
    SettlementPosition,
    SettlementResult,
    SettlementStatus,
    SettlementType,
    SettlementWarning,
    Sparte,
    SpotPriceFormula,
    SpotpreisInterval,
    TariffCalculationMethod,
    TariffSource,
    ValidationResult,
    WarningSeverity,
    bdew_artikelnummer_code,
    // Validation functions
    validate_gas_awh_input,
    validate_mmm_input,
    validate_msb_input,
};
pub use umsatzsteuer::{
    Leistungsart, Steuerausweis, TaxCategory, Wiederverkaeuferstatus, regelsatz_prozent,
    steuerausweis,
};
