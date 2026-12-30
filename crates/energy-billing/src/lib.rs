//! Pure multi-product retail energy billing for German markets.
//!
//! ## Architecture
//!
//! This crate is the **commercial billing engine for the Lieferant (LF)**. It
//! answers: *"What does the customer's invoice look like?"*
//!
//! ```text
//! metering       — "What quantities are billable?"
//!     ↓
//! energy-billing — "What does the customer's invoice look like?" (LF-side)
//!     ↓
//! accountingd    — Payments, Ledger, Dunning
//! ```
//!
//! ## Rate and settle a product
//!
//! ```rust
//! use energy_billing::{BillingContext, BillingPeriod, GridInput, InvoiceType, MeterInput, Product, Quantities, RegulatoryRates};
//! use rust_decimal::dec;
//! use time::macros::date;
//!
//! let json = r#"{"category":"STROM","arbeitspreis_ct_per_kwh":"30.0","grundpreis_ct_per_day":"8.0"}"#;
//! let product: Product = serde_json::from_str(json).unwrap();
//! let ctx = BillingContext {
//!     malo_id:         "51238696012".to_owned(),
//!     lf_mp_id:        "9900000000001".to_owned(),
//!     rechnungsnummer: "R2026-001".to_owned(),
//!     period: BillingPeriod::new(date!(2026-01-01), date!(2026-01-31)).unwrap(),
//!     invoice_type:     InvoiceType::Initial,
//!     contract_id:      None,
//!     regulatory_rates: RegulatoryRates::default(),
//!     ..Default::default()
//! };
//! let quantities = Quantities {
//!     electricity: Some(MeterInput { arbeitsmenge_kwh: dec!(500), ..Default::default() }),
//!     ..Default::default()
//! };
//! let rated = product.rate("stadtwerk", ctx, &GridInput::default(), &quantities).unwrap();
//! let invoice = rated.into_invoice().unwrap();
//! assert!(invoice.brutto_eur > invoice.netto_eur);
//! ```
//!
//! ## Product categories
//!
//! | Category | Provider | Legal basis |
//! |---|---|---|
//! | `STROM` | `ElectricityProvider` | §41 EnWG |
//! | `WAERMEPUMPE` | `ControllableLoadProvider` (§14a) | §14a EnWG |
//! | `WALLBOX` | `ControllableLoadProvider` (§14a) | §14a EnWG |
//! | `GAS` | `GasProvider` | §41 EnWG |
//! | `WAERME` | `HeatProvider` | §41 EnWG; AVBFernwärmeV §24; FFVAV §5; CO2KostAufG §3 |
//! | `WASSER` | `WaterProvider` | AVBWasserV; §12 Abs. 2 Nr. 1 UStG (7 %); gesplittete Abwassergebühr |
//! | `SOLAR` | `SolarProvider` | §42a Abs. 4 EnWG (Mieterstrom-Preisdeckel) / §42b EnWG (GGV) |
//! | `EEG` | `EegProvider` (configured supplier rate) | §§20–21 EEG 2023 |
//! | `EINSPEISUNG` | `EinspeisungProvider` | §20 EEG 2023 |
//! | `HEMS` | `HemsProvider` | — |
//! | `EMOBILITY` | `EmobilityProvider` | §41a EnWG |
//! | `ENERGIEDIENSTLEISTUNG` | `ServiceProvider` | — |
//! | `STROM` + `dynamic_epex=true` | `DynamicElectricityProvider` | §41a EnWG |
//! | `SHARING` | `ElectricityProvider` + `EnergyShareProvider` | §42c EnWG |

#![forbid(unsafe_code)]

// ── Modules ───────────────────────────────────────────────────────────────────

pub mod context;
/// EN 16931 semantic-model bridge (`Invoice::to_en16931`), behind `en16931`.
#[cfg(feature = "en16931")]
pub mod en16931_map;
pub mod engine;
pub mod error;
pub mod invoice;
pub mod position;
/// Preisgleitklausel: a work price tied to weighted index ratios.
pub mod price_clause;
pub mod provider;
pub mod providers;
pub mod quantities;
pub mod rates;
/// Rechnung nachrechnen: every line and total of a stored invoice, recomputed.
#[cfg(feature = "bo4e")]
pub mod recompute;
/// Verbrauchsteuerliche Begünstigungen — Befreiung, Ermäßigung, Entlastung.
///
/// Only the first two change what a supplier invoices; the third is the
/// customer's own claim at the Hauptzollamt. Keeping them apart is what stops a
/// § 9b StromStG relief from being billed as a § 9 Abs. 1 exemption.
pub mod steuer;
pub mod tariff;

// ── Primary API re-exports ────────────────────────────────────────────────────

// Core billing types
pub use context::{
    AbschlagDeduction, BillingContext, BillingPeriod, CustomerKategorie, InvoiceType,
    Rechnungsempfaenger, SettlementForm, Verbraucherinformationen, Verbrauchshistorie, Vertragsart,
    Vertragsinformationen,
};
mod rating;
pub use engine::BillingEngine;
pub use error::EngineError;
pub use invoice::{
    Invoice, TaxSubtotal, VatCategory, negate_rechnung_json_for_correction, tax_subtotals_of,
};
pub use position::{
    BillingPosition, BillingWarning, PositionCategory, PositionTrace, WarningSeverity,
};
pub use price_clause::{
    AdjustmentDate, ClauseIndex, ClausePrice, IndexValue, PriceClause, PriceClauseError,
    PriceElement,
};
pub use provider::{BillingProvider, MTU_MINUTES, mtu_start};
pub use quantities::{
    Ablesungsart, Abschlagsplan, AbschlagsplanEntry, Absetzung, AbsetzungsGrund, DayApportionment,
    DynamicInterval, EegMeterInput, EmobilityMeterInput, EnergyShareMeterInput, GasMeterInput,
    GgvNutzungsplan, GgvNutzungsplanEntry, GgvSolarInput, GridInput, HemsMeterInput, MeterInput,
    MeteringMode, ProsumerMeterInput, Quantities, Sect14aModul3Verbrauch, Sect41aAnnualComparison,
    ServiceMeterInput, SolarMeterInput, WaermeMeterInput, WasserMeterInput,
};
pub use rates::{
    BEHG_ERSTES_JAHR, RateRefusal, RegulatoryRates, ResolvedRate, behg_ct_per_kwh_for_year,
    behg_ct_per_kwh_from_price, behg_eur_per_t_for_year, behg_rechtsgrundlage_for_year,
    certificate_price_basis, co2kostaufg_ets_preis_eur_per_t, co2kostaufg_preis_eur_per_t,
    energiesteuer_gas_for_year, erdgas_emissionsfaktor_kg_per_kwh, missing_certificate_price,
    mwst_rate_for_gas_waerme_period, mwst_rate_for_period, steuer_stichtage_im_zeitraum,
    stromsteuer_for_year, stromsteuer_rechtsgrundlage,
};
pub use rating::{RatedCharge, RatedPeriod};
pub use steuer::{
    EnergiesteuerBefreiung, EnergiesteuerTarif, Kleinanlage, KleinanlageEnergietraeger,
    KleinanlageEntnahme, Steuerentlastung, StromsteuerBefreiung, StromsteuerErmaessigung,
    StromsteuerTarif,
};

// Typed Product enum + per-category product structs
pub use tariff::{
    AbwasserRegime, BlockTierInput, ControllableLoadProduct, EegProduct, EinspeisungProduct,
    ElectricityProduct, EmobilityProduct, EnergieQuellen, GasProduct, HeatProduct, HemsProduct,
    Product, SeasonalPriceOverride, ServiceProduct, SharingProduct, SolarProduct, SolarSupply,
    WaterProduct,
};

// Concrete providers
pub use providers::{
    ControllableLoadProvider, DynamicElectricityProvider, EegProvider, EinspeisungProvider,
    ElectricityProvider, EmobilityProvider, EnergyShareProvider, GasProvider, HeatProvider,
    HemsProvider, MwStProvider, NetzentgeltzuschussProvider, ServiceProvider, SolarProvider,
    WaterProvider,
};

// The arithmetic core — `Amount<P>` fixed-point money, the `Rounding` modes
// (kaufmännisch, `HalfAwayFromZero`, by convention in this workspace), and the
// error reachable through [`EngineError::Arithmetic`]. Use `Amount` directly
// where the precision is statutory (cents, 10⁻⁵-EUR unit prices).
pub use billing::{Amount, Rounding};

/// A monetary amount in euro at 10⁻⁵-EUR resolution.
///
/// `billing` is currency-agnostic and names no currency in its own types.
/// German retail energy billing *is* euro-denominated, so the alias is correct
/// here; it just belongs to the domain crate rather than the engine.
pub type EuroAmount = Amount<5>;
