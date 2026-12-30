//! `BillingPosition` — the atomic unit of every energy invoice.
//!
//! Every charge, credit, levy, and tax on an invoice is one `BillingPosition`.
//! The `category` and `tags` fields enable downstream routing (accounting, ERP,
//! MwSt base computation, regulatory reporting).
//!
//! ## Explainability: `PositionTrace`
//!
//! Every `BillingPosition` carries a `trace: PositionTrace` that answers
//! *"why does this amount appear on the invoice?"* — matching the audit depth of
//! `grid-billing::CalculationTrace`. Each trace records:
//! - the input quantity and unit price before rounding
//! - the formula used (human-readable)
//! - all applicable §-citations
//! - the tariff source (which product sheet supplied the rate)
//!
//! This makes every invoice amount reproducible and auditable without re-running
//! the calculation, satisfying BNetzA §20 EnWG audit requirements.

use billing::Rounding::HalfAwayFromZero;
use rust_decimal::Decimal;
use rust_decimal::dec;

// ── PositionTrace ─────────────────────────────────────────────────────────────

/// Full audit record for how one [`BillingPosition`] was computed.
///
/// Answers: *"Why does this charge/credit appear, and how was it calculated?"*
///
/// Every `BillingPosition` carries a `PositionTrace` so invoice auditors can
/// reconstruct any amount without re-running the billing engine.
///
/// ## Design note
///
/// Mirrors `grid_billing::CalculationTrace` — both billing engines should provide
/// the same depth of explainability.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct PositionTrace {
    /// Human-readable formula, e.g.:
    /// `"500.000 kWh × 0.30000 EUR/kWh = 150.00000 EUR"`
    pub formula: String,

    /// Input quantity before rounding (same as `BillingPosition.quantity` for most positions;
    /// may differ when pro-rata fractions are applied).
    pub input_quantity: Decimal,

    /// Input unit price in EUR before rounding (converted from ct/kWh or EUR/month).
    pub input_unit_price_eur: Decimal,

    /// Gross amount before rounding (input_quantity × input_unit_price_eur).
    pub gross_eur: Decimal,

    /// Applicable regulatory citations (§-references).
    ///
    /// Examples: `["§40 EnWG"]` (invoice content), `["§3 StromStG"]`
    /// (Stromsteuer), `["§19 Abs. 2 StromNEV"]`, `["§12 Abs. 1 UStG"]`
    /// (standard VAT rate).
    ///
    /// Two citations do **not** belong here and are easy to reach for:
    /// **§40a EnWG** is Verbrauchsermittlung (estimation), not invoice content —
    /// that is §40. **§12 Abs. 3 UStG** zero-rates the supply of a PV *system*,
    /// never electricity or feed-in; a small operator's 0 % feed-in comes from
    /// the Kleinunternehmerregelung (§19 UStG), which is an election rather than
    /// a function of plant size.
    pub regulatory_basis: Vec<String>,

    /// Tariff source reference (product sheet or contract).
    ///
    /// `None` for statutory positions (Stromsteuer, BEHG, MwSt).
    /// Set to tariff sheet ID for commodity positions from `productd`.
    pub tariff_source: Option<String>,

    /// Any pro-rata fraction applied (0.0–1.0).
    ///
    /// `None` when billing covers the full period.
    /// `Some(0.5)` means only half the billing period is charged
    /// (e.g. contract start mid-month).
    pub pro_rata_fraction: Option<Decimal>,

    /// Human-readable note on rounding, if applicable.
    pub rounding_note: Option<String>,

    /// How the metered quantity was obtained (§ 40 Abs. 2 Nr. 6 EnWG) — the
    /// [`Ablesungsart`](crate::Ablesungsart) label. `None` on a line that bills
    /// no metered quantity, or where the reading's origin was not stated.
    #[serde(default)]
    pub quantity_source: Option<String>,

    /// The metered quantity is an estimate or an Ersatzwert, not a reading
    /// (§ 40a EnWG). The engine's input carries one flag for both, so the
    /// trace does not say which of the two it is.
    #[serde(default)]
    pub estimated: bool,
}

impl PositionTrace {
    /// Build a simple commodity trace (quantity × price = net).
    #[must_use = "the product must fit without rounding"]
    pub fn commodity(
        quantity: Decimal,
        unit: &str,
        unit_price_eur: Decimal,
        regulatory_basis: impl Into<String>,
    ) -> Result<Self, crate::EngineError> {
        let gross = exact_line_amount(quantity, unit_price_eur)?;
        Ok(Self {
            formula: format!(
                "{quantity:.3} {unit} × {unit_price_eur:.5} EUR/{unit} = {:.5} EUR",
                HalfAwayFromZero.round(gross, 5)
            ),
            input_quantity: quantity,
            input_unit_price_eur: unit_price_eur,
            gross_eur: gross,
            regulatory_basis: vec![regulatory_basis.into()],
            tariff_source: None,
            pro_rata_fraction: None,
            rounding_note: None,
            quantity_source: None,
            estimated: false,
        })
    }

    /// Build a tax trace (rate × base = tax amount).
    #[must_use = "the product must fit without rounding"]
    pub fn tax(
        rate: Decimal,
        netto_base_eur: Decimal,
        regulatory_basis: impl Into<String>,
    ) -> Result<Self, crate::EngineError> {
        let gross = exact_line_amount(netto_base_eur, rate)?;
        Ok(Self {
            formula: format!(
                "{rate:.4} × {netto_base_eur:.5} EUR = {:.5} EUR",
                HalfAwayFromZero.round(gross, 5)
            ),
            input_quantity: netto_base_eur,
            input_unit_price_eur: rate,
            gross_eur: gross,
            regulatory_basis: vec![regulatory_basis.into()],
            tariff_source: None,
            pro_rata_fraction: None,
            rounding_note: None,
            quantity_source: None,
            estimated: false,
        })
    }

    /// Attach a tariff source reference (product sheet ID).
    #[must_use]
    pub fn with_tariff_source(mut self, source: impl Into<String>) -> Self {
        self.tariff_source = Some(source.into());
        self
    }

    /// Attach a pro-rata fraction.
    #[must_use]
    pub fn with_pro_rata(mut self, fraction: Decimal) -> Self {
        self.pro_rata_fraction = Some(fraction);
        self
    }

    /// Add an additional regulatory citation.
    #[must_use]
    pub fn with_basis(mut self, basis: impl Into<String>) -> Self {
        self.regulatory_basis.push(basis.into());
        self
    }
}

// ── BillingWarning ────────────────────────────────────────────────────────────

/// A non-fatal warning produced during billing calculation.
///
/// Warnings do not prevent invoice generation — they flag conditions that
/// the operator should review before dispatch. Examples:
/// - Estimated meter reading (§ 40a Abs. 2 EnWG) — labeled on invoice
/// - Preisgarantie expiring in ≤ 30 days — §41 Abs. 1 Nr. 4 EnWG notice
/// - §41a dynamic tariff offered but meter is not iMSys — §41a Abs. 1 EnWG risk
/// - Consumption deviates > 50% from Vorjahresverbrauch — review reading
///
/// The service layer (`billingd`) should surface `Error`-severity warnings
/// to the operator and may block dispatch for high-severity issues.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct BillingWarning {
    /// Machine-readable warning code for programmatic handling.
    pub code: &'static str,
    /// Severity level.
    pub severity: WarningSeverity,
    /// Human-readable description (shown in operator dashboard).
    pub message: String,
}

/// Severity level for [`BillingWarning`].
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub enum WarningSeverity {
    /// Informational — no action required.
    Info,
    /// Potential issue — review recommended before dispatch.
    Warning,
    /// Definite issue — operator must review before dispatch.
    Error,
}

// ── PositionCategory ──────────────────────────────────────────────────────────

/// High-level category for an invoice position.
///
/// Used by accounting systems and the MwSt engine to classify positions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PositionCategory {
    /// Energy commodity charge (Arbeitspreis, Grundpreis).
    Commodity,
    /// Grid infrastructure charge (NNE, Konzessionsabgabe).
    GridCharge,
    /// Statutory per-unit levy (Stromsteuer, Energiesteuer, BEHG).
    Levy,
    /// Tax (MwSt / Umsatzsteuer).
    Tax,
    /// Credit note position (EEG Gutschrift, PV credit, §14a reduction).
    Credit,
    /// Commercial discount or reduction (rabatt, AufAbschlag).
    Discount,
    /// Non-commodity service fee (MSB, HEMS subscription, e-mobility roaming).
    Fee,
    /// Informational position (Brennwertkorrektur, §51 suspension info, Zählerstand).
    Info,
    /// Advance payment deduction on final invoice (Jahresabrechnung §41 EnWG).
    ///
    /// Does NOT affect `netto_eur` or `mwst_eur` — deducted separately in
    /// `Invoice::zahlbetrag_eur = brutto_eur - abschlag_total_eur`.
    Abschlag,

    /// Customer bonus (Willkommensbonus, Treuebonus, Wechselprämie).
    ///
    /// Semantically distinct from `Discount` (contractual price reduction) and
    /// from `Credit` (product-level credit note). Bonuses are one-time or
    /// conditional rewards that the customer earned by:
    /// - Switching to this supplier (Wechselprämie)
    /// - Staying with the supplier for N years (Treuebonus)
    /// - Signing up for a specific product (Willkommensbonus)
    ///
    /// MwSt treatment: same as `Discount` (reduces the MwSt base).
    Bonus,

    /// §42c EnWG Energy Sharing credit position.
    ///
    /// Community energy sharing (Energiegemeinschaft) allocation credit:
    /// the tenant's share of locally produced shared electricity.
    /// Reduces the grid consumption billed under `Commodity`.
    ///
    /// ## Legal basis
    ///
    /// §42c EnWG (Energy Sharing, EnWG-Novelle BGBl. 2025 I Nr. 347; phased from
    /// 01.06.2026 within one Bilanzkreis to 01.06.2028 across adjacent Bilanzkreise
    /// of the same Regelzone): sharing communities may distribute locally generated
    /// electricity to participants. The LF bills the full consumption and credits
    /// the sharing allocation separately.
    EnergyShare,
}

// ── BillingPosition ───────────────────────────────────────────────────────────

/// One line item on an energy invoice.
///
/// All monetary amounts are in **EUR** (not ct/kWh), stored as [`Decimal`].
/// A provider states `net_eur` exactly; [`Invoice::from_positions`](crate::Invoice::from_positions)
/// rounds it once, kaufmännisch, to the cent.
///
/// ## Sign convention
///
/// - `net_eur > 0` → debit (customer owes Lieferant)
/// - `net_eur < 0` → credit (Lieferant owes customer)
///
/// Credits (EEG feed-in, §14a reduction, rabatt) use negative `net_eur`.
///
/// ## Explainability via `PositionTrace`
///
/// Every position carries a `trace: PositionTrace` that records the formula,
/// inputs, regulatory citations, and tariff source. This enables full audit
/// reconstruction without re-running the billing engine — matching the depth
/// of `grid_billing::CalculationTrace`.
///
/// ## Tags
///
/// Tags are lower-case strings used for position filtering and routing:
/// - `"commodity"` — energy commodity (Stromsteuer base)
/// - `"nne"` — grid charge umbrella
/// - `"levy"` — statutory per-unit levy
/// - `"mwst"` — Umsatzsteuer position
/// - `"eeg"`, `"§14a"`, `"solar"` — product-specific
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct BillingPosition {
    /// Human-readable description for the invoice.
    pub description: String,

    /// Legal basis (§-reference), shown on invoice if set.
    ///
    /// Short form for invoice display; the full citation tree is in `trace.regulatory_basis`.
    pub legal_basis: Option<String>,

    /// Quantity (kWh, m³, Tage, kW, or "1" for lump-sum).
    pub quantity: Decimal,

    /// Unit of measure (e.g. `"kWh"`, `"m³"`, `"Tage"`, `"kW"`, `"%"`).
    pub unit: String,

    /// Price per unit in EUR.
    ///
    /// For commodity: ct/kWh ÷ 100.
    /// For Grundpreis: EUR/year ÷ 365.
    /// For tax: the tax rate (fraction, e.g. 0.19).
    pub unit_price_eur: Decimal,

    /// Net charge before settlement. A prorated annual fee uses the calendar-day share of its annual tariff.
    ///
    /// Negative for credits, positive for charges.
    pub net_eur: Decimal,

    /// Semantic category for accounting routing.
    pub category: PositionCategory,

    /// Free-form tags for downstream filtering.
    pub tags: Vec<String>,

    /// MwSt rate applicable to this position (fraction, e.g. `0.19`, `0.07`, `0.0`).
    ///
    /// When `Some`, the `MwStProvider` uses this rate for this position instead of the
    /// engine-wide default. Enables multi-rate VAT on a single invoice:
    /// - Standard electricity/gas: `None` (uses engine default, typically `0.19`)
    /// - Trinkwasser: `Some(dec!(0.07))` (§12 Abs. 2 Nr. 1 UStG, Anlage 2)
    /// - Solar PV ≤30 kWp since 01.01.2023: `Some(dec!(0.0))` (§12 Abs. 3 UStG Solarpaket I)
    ///
    /// Positions with category `Tax`, `Abschlag`, or `Info` are excluded from MwSt computation.
    #[serde(default)]
    pub applicable_tax_rate: Option<Decimal>,

    /// Full calculation audit trail for this position.
    ///
    /// Answers: *"Why does this amount appear, and how was it computed?"*
    /// Every position should have a non-default trace with at least one
    /// `regulatory_basis` citation.
    #[serde(default)]
    pub trace: PositionTrace,
}

/// Tag marking a position as a §13b UStG reverse-charge supply
/// (Steuerschuldnerschaft des Leistungsempfängers). Set by
/// [`BillingPosition::with_reverse_charge`]; read by the VAT-subtotal grouping in
/// [`crate::invoice::tax_subtotals_of`], which then categorises the position as
/// `ReverseCharge` (EN 16931 `AE` / BO4E `Rcv`) rather than zero-rated — the
/// supplier's invoice shows no VAT, and the recipient owes it.
pub const REVERSE_CHARGE_TAG: &str = "reverse-charge";
pub(crate) const SMALL_ENTERPRISE_TAG: &str = "kleinunternehmer-19-ustg";

/// EN 16931 category O, independent of the issuing authority.
pub const OUT_OF_SCOPE_TAG: &str = "nicht-steuerbar";
const PUBLIC_LAW_FEE_TAG: &str = "public-law-fee";

pub(crate) fn exact_line_amount(
    quantity: Decimal,
    unit_price: Decimal,
) -> Result<Decimal, crate::EngineError> {
    billing::ExactDecimal::new(quantity)
        .checked_mul(unit_price.into())
        .map(billing::ExactDecimal::value)
        .map_err(|_| crate::EngineError::UnrepresentableCharge)
}

#[must_use = "a total may exceed decimal precision"]
pub(crate) fn exact_total(
    values: impl IntoIterator<Item = Decimal>,
) -> Result<Decimal, crate::EngineError> {
    values
        .into_iter()
        .try_fold(billing::ExactDecimal::ZERO, |sum, value| {
            sum.checked_add(value.into())
        })
        .map(billing::ExactDecimal::value)
        .map_err(|_| crate::EngineError::UnrepresentableTotal)
}

impl BillingPosition {
    /// Does this position belong in a BO4E document's `rechnungspositionen`?
    ///
    /// A BO4E `Rechnungsposition` is a **net supply line**: `gesamtnetto` is
    /// „Die Summe der Nettobeträge der Rechnungsteile", with tax in
    /// `steuerbetraege` and advances in `vorauszahlungen`. So [`Tax`] and
    /// [`Abschlag`] — which this engine keeps in one flat vector — are not
    /// positions on the wire; emitting them states each amount twice and leaves
    /// the totals irreconcilable.
    ///
    /// [`Info`] positions do belong: `net_eur == 0`, so they change no sum, and
    /// § 40 EnWG wants the Zählerstand and Brennwert lines on the document.
    ///
    /// Shared with the `en16931_map` line filter and `billingd`'s aggregate
    /// position index, which must agree on what gets emitted.
    ///
    /// [`Tax`]: PositionCategory::Tax
    /// [`Abschlag`]: PositionCategory::Abschlag
    /// [`Info`]: PositionCategory::Info
    #[must_use]
    pub const fn is_rechnungsposition(&self) -> bool {
        !matches!(
            self.category,
            PositionCategory::Tax | PositionCategory::Abschlag
        )
    }

    /// This position with `net_eur` rounded to the cent (kaufmännisch).
    ///
    /// The line amount an invoice states. [`Invoice::from_positions`] applies
    /// it to every position, once; `quantity` and `unit_price_eur` keep their
    /// full precision, because they are the calculation the line is the result
    /// of.
    ///
    /// [`Invoice::from_positions`]: crate::Invoice::from_positions
    #[must_use]
    pub fn rounded_to_cents(mut self) -> Self {
        self.net_eur = HalfAwayFromZero.round(self.net_eur, 2);
        self
    }

    /// Construct a debit position (customer owes the amount).
    ///
    /// `net_eur` is automatically computed as `quantity × unit_price_eur`.
    #[must_use = "a priced line can exceed decimal precision"]
    pub fn debit(
        description: impl Into<String>,
        quantity: Decimal,
        unit: impl Into<String>,
        unit_price_eur: Decimal,
        category: PositionCategory,
    ) -> Result<Self, crate::EngineError> {
        let net_eur = exact_line_amount(quantity, unit_price_eur)?;
        let unit_str = unit.into();
        Ok(Self {
            description: description.into(),
            legal_basis: None,
            quantity,
            unit: unit_str,
            unit_price_eur,
            net_eur,
            category,
            tags: Vec::new(),
            applicable_tax_rate: None,
            trace: PositionTrace::default(),
        })
    }

    /// Construct a credit position (Lieferant owes the customer).
    ///
    /// `net_eur` is automatically negated from the absolute rate.
    #[must_use = "a priced line can exceed decimal precision"]
    pub fn credit(
        description: impl Into<String>,
        quantity: Decimal,
        unit: impl Into<String>,
        abs_rate_eur: Decimal,
        category: PositionCategory,
    ) -> Result<Self, crate::EngineError> {
        let net_eur = -exact_line_amount(quantity, abs_rate_eur)?;
        Ok(Self {
            description: description.into(),
            legal_basis: None,
            quantity,
            unit: unit.into(),
            unit_price_eur: -abs_rate_eur,
            net_eur,
            category,
            tags: Vec::new(),
            applicable_tax_rate: None,
            trace: PositionTrace::default(),
        })
    }

    /// Attach a legal basis reference (e.g. `"§3 StromStG"`).
    #[must_use]
    pub fn with_legal_basis(mut self, basis: impl Into<String>) -> Self {
        self.legal_basis = Some(basis.into());
        self
    }

    /// Add a routing tag.
    #[must_use]
    pub fn with_tag(mut self, tag: impl Into<String>) -> Self {
        self.tags.push(tag.into());
        self
    }

    /// Set the MwSt rate for this position (§ UStG).
    ///
    /// Override the engine-wide default for this specific position.
    /// Use `dec!(0.07)` for Trinkwasser (§12 Abs. 2 Nr. 1 UStG, Anlage 2),
    /// `dec!(0.0)` for a zero-rated position — never for electricity or a
    /// feed-in Gutschrift on the strength of plant size: §12 Abs. 3 UStG
    /// zero-rates the supply of the PV system, and a small operator's
    /// Gutschrift is 0 % only through the Kleinunternehmerregelung (§19 UStG) —
    /// or omit to use the engine default (19%).
    #[must_use]
    pub fn with_tax_rate(mut self, rate: Decimal) -> Self {
        self.applicable_tax_rate = Some(rate);
        self
    }

    /// The reason for a small enterprise’s VAT exemption under UStG § 19 Abs. 1.
    #[must_use]
    pub fn vat_exemption(&self) -> Option<&'static str> {
        self.has_tag(SMALL_ENTERPRISE_TAG)
            .then_some("Steuerbefreiung für Kleinunternehmer (§ 19 Abs. 1 UStG)")
    }

    /// Apply the recipient's VAT liability to an eligible supply (EN 16931 category AE).
    #[must_use]
    pub fn with_reverse_charge(mut self) -> Self {
        if !self.has_tag(REVERSE_CHARGE_TAG) {
            self.tags.push(REVERSE_CHARGE_TAG.to_owned());
        }
        self.applicable_tax_rate = Some(Decimal::ZERO);
        self
    }

    /// `true` when this position is a §13b UStG reverse-charge supply.
    #[must_use]
    pub fn is_reverse_charge(&self) -> bool {
        self.has_tag(REVERSE_CHARGE_TAG)
    }

    /// Classify the position outside the scope of VAT (EN 16931 category O).
    #[must_use]
    pub fn with_out_of_scope(mut self) -> Self {
        if !self.has_tag(OUT_OF_SCOPE_TAG) {
            self.tags.push(OUT_OF_SCOPE_TAG.to_owned());
        }
        self.applicable_tax_rate = Some(Decimal::ZERO);
        self
    }

    /// Assign a charge or its supporting note to the public-law Gebührenbescheid.
    #[must_use]
    pub fn with_public_law_fee(mut self) -> Self {
        if !self.has_tag(PUBLIC_LAW_FEE_TAG) {
            self.tags.push(PUBLIC_LAW_FEE_TAG.to_owned());
        }
        self.with_out_of_scope()
    }

    /// Whether this position belongs on a public-law Gebührenbescheid.
    #[must_use]
    pub fn is_public_law_fee(&self) -> bool {
        self.has_tag(PUBLIC_LAW_FEE_TAG)
    }

    /// `true` when this position is outside the scope of the UStG.
    #[must_use]
    pub fn is_out_of_scope(&self) -> bool {
        self.has_tag(OUT_OF_SCOPE_TAG)
    }

    /// `true` when this position carries the given tag.
    #[must_use]
    pub fn has_tag(&self, tag: &str) -> bool {
        self.tags.iter().any(|t| t == tag)
    }

    /// Exact sum of all position nets.
    #[must_use = "a total may exceed decimal precision"]
    pub fn net_total(positions: &[BillingPosition]) -> Result<Decimal, crate::EngineError> {
        exact_total(positions.iter().map(|p| p.net_eur))
    }

    /// Exact sum of the positions carrying the given tag.
    #[must_use = "a total may exceed decimal precision"]
    pub fn total_by_tag(
        positions: &[BillingPosition],
        tag: &str,
    ) -> Result<Decimal, crate::EngineError> {
        exact_total(
            positions
                .iter()
                .filter(|p| p.has_tag(tag))
                .map(|p| p.net_eur),
        )
    }
}

// ── Convenience constructors ──────────────────────────────────────────────────

/// Build a commodity Grundpreis position (daily rate × billing period days).
pub(crate) fn grundpreis_position(
    label: impl Into<String>,
    daily_rate_eur: Decimal,
    days: i64,
    legal_basis: &'static str,
    tags: &[&'static str],
) -> Result<BillingPosition, crate::EngineError> {
    let mut p = BillingPosition::debit(
        label,
        Decimal::from(days),
        "Tage",
        daily_rate_eur,
        PositionCategory::Commodity,
    )?
    .with_legal_basis(legal_basis)
    .with_tag("commodity")
    .with_tag("grundpreis");
    // The trace is built here, where the inputs are, so every position going
    // through this helper explains itself without each caller remembering to.
    p.trace = PositionTrace::commodity(Decimal::from(days), "Tage", daily_rate_eur, legal_basis)?;
    for tag in tags {
        p = p.with_tag(*tag);
    }
    Ok(p)
}

/// A cent rate must survive conversion before any tariff rounding.
#[must_use = "a cent rate may exceed decimal precision in euros"]
pub(crate) fn cents_to_euros(ct: Decimal) -> Result<Decimal, crate::EngineError> {
    exact_line_amount(ct, dec!(0.01)).map(|eur| eur.normalize())
}

/// Build a commodity Arbeitspreis position (kWh × rate in ct/kWh).
pub(crate) fn arbeitspreis_position(
    label: impl Into<String>,
    kwh: Decimal,
    rate_ct_kwh: Decimal,
    unit: &'static str,
    legal_basis: &'static str,
    tags: &[&'static str],
) -> Result<BillingPosition, crate::EngineError> {
    let rate_eur = cents_to_euros(rate_ct_kwh)?;
    let mut p = BillingPosition::debit(label, kwh, unit, rate_eur, PositionCategory::Commodity)?
        .with_legal_basis(legal_basis)
        .with_tag("commodity")
        .with_tag("arbeitspreis");
    p.trace = PositionTrace::commodity(kwh, unit, rate_eur, legal_basis)?;
    for tag in tags {
        p = p.with_tag(*tag);
    }
    Ok(p)
}

/// The tag of the § 3 Abs. 3 CO2KostAufG Preisbestandteil disclosure, whose
/// Umsatzsteuer the engine states once the rate charged on the supply is known.
pub(crate) const CO2KOSTAUFG_PREISBESTANDTEIL_TAG: &str = "co2kostaufg_preisbestandteil";

/// The § 3 CO2KostAufG disclosures that accompany a CO₂ cost position.
///
/// The statute lists six items a Brennstoff- or Wärmelieferant must show
/// „in allgemeinverständlicher Form". This builds the informational ones:
///
/// | Nr. | What | Unit |
/// |---|---|---|
/// | 1 | Brennstoffemissionen der Lieferung | kg CO₂ |
/// | 2 | Preisbestandteil (§ 3 Abs. 3): Nr. 1 emissions × the § 4 Abs. 1 price, plus Umsatzsteuer | EUR |
/// | 3 | heizwertbezogener Emissionsfaktor | kg CO₂/kWh |
/// | 4 | Energiegehalt der Brennstoffmenge | kWh |
/// | 5 | Hinweis auf die Erstattungsansprüche | — |
///
/// beside the § 4 Abs. 1 price itself ([`crate::co2kostaufg_preis_eur_per_t`]).
/// The price is the delivery year's figure, never the auction point that
/// priced the supplier's own CO₂ line: that line bills the supplier's cost,
/// the Nr. 2 statement is the figure § 3 Abs. 3 defines. The statement is
/// `Info` and moves no money; its Umsatzsteuer is added by the engine from the
/// rate the supply is charged at
/// ([`state_co2kostaufg_umsatzsteuer`]).
///
/// Nr. 6 is conditional on the building being a vermietetes Wohngebäude with a
/// § 43 Abs. 1 GModG Heizungsanlage. That is a fact about the Vermieter's building, not
/// about the supply, and no party to a Liefervertrag reports it here — so it is
/// not emitted and the Vermieter's own Abrechnung carries it.
///
/// `ets_anteil_pct` is the share of a Wärmelieferung from plants in the EU ETS 1
/// and zero for a fuel supply. § 3 Abs. 4 Nr. 4 b prices it at the auction
/// average of the calendar year before the invoice is issued. The share is one
/// of the **heat**, and the network has one Emissionsfaktor (Nr. 3), so it
/// divides the emissions as it divides the heat. Each priced part has its own
/// price and Preisbestandteil line.
///
/// `emissionsfaktor_kg_per_kwh` is the ordinance's Standardwert (§ 3 Abs. 2
/// permits no other), and the emissions follow from it and the billed quantity
/// rather than being supplied separately — one figure cannot then contradict
/// the other.
///
/// # Errors
///
/// [`EngineError::RateRefused`](crate::EngineError::RateRefused) with
/// `satz = "CO2KostAufG"` when the delivery year has no recorded § 4 Abs. 1
/// price (from 2027 until the UBA publication is recorded), or when the period
/// runs from one year into another whose price differs — the price is the one
/// at the time of delivery, so no single figure is correct for such a period.
/// Also when `ets_anteil_pct` is outside 0–100, and when an EU ETS 1 share
/// meets no issue date or a year of issue without a published average.
pub(crate) fn co2kostaufg_disclosures(
    menge_kwh: Decimal,
    unit: &'static str,
    emissionsfaktor_kg_per_kwh: Decimal,
    ets_anteil_pct: Decimal,
    tag: &'static str,
    ctx: &crate::BillingContext,
) -> Result<Vec<BillingPosition>, crate::EngineError> {
    if !(Decimal::ZERO..=dec!(100)).contains(&ets_anteil_pct) {
        return Err(crate::EngineError::RateRefused(
            crate::rates::RateRefusal::new(
                "CO2KostAufG",
                ctx.period_from().year(),
                format!("waerme_ets_anteil_pct {ets_anteil_pct} liegt nicht zwischen 0 und 100"),
            ),
        ));
    }
    let emissionen_kg =
        HalfAwayFromZero.round(exact_line_amount(menge_kwh, emissionsfaktor_kg_per_kwh)?, 2);
    // The rest is the difference, so the two parts add up to Nr. 1 exactly.
    let ets_kg = HalfAwayFromZero.round(
        exact_line_amount(emissionen_kg, ets_anteil_pct / dec!(100))?,
        2,
    );
    let info = |description: String, legal: &str| BillingPosition {
        description,
        legal_basis: Some(legal.to_owned()),
        quantity: menge_kwh,
        unit: unit.to_owned(),
        unit_price_eur: Decimal::ZERO,
        net_eur: Decimal::ZERO,
        category: PositionCategory::Info,
        tags: vec!["co2kostaufg".to_owned(), tag.to_owned()],
        applicable_tax_rate: None,
        trace: PositionTrace::default(),
    };
    let mut positions = vec![info(
        format!("Brennstoffemissionen der Lieferung: {emissionen_kg} kg CO₂"),
        "CO2KostAufG § 3 Abs. 1 Nr. 1",
    )];
    let mut bewerten = |teil_kg: Decimal,
                        anteil: &str,
                        (preis_eur_per_t, preis_quelle): (Decimal, String),
                        basis: &'static str|
     -> Result<(), crate::EngineError> {
        let teil_t = (teil_kg / dec!(1000)).normalize();
        let netto_eur = HalfAwayFromZero.round(exact_line_amount(teil_t, preis_eur_per_t)?, 2);
        positions.push(info(
            format!("Maßgeblicher CO₂-Preis{anteil}: {preis_eur_per_t} EUR/t CO₂"),
            &preis_quelle,
        ));
        let mut bestandteil = info(
            format!(
                "Preisbestandteil CO₂-Kosten{anteil}: {teil_t} t CO₂ × {preis_eur_per_t} EUR/t \
                 = {netto_eur} EUR netto"
            ),
            basis,
        );
        bestandteil
            .tags
            .push(CO2KOSTAUFG_PREISBESTANDTEIL_TAG.to_owned());
        // The figures the engine needs to add the Umsatzsteuer, carried as data
        // rather than re-parsed from the text.
        bestandteil.trace =
            PositionTrace::commodity(teil_t, "t CO₂", preis_eur_per_t, "CO2KostAufG § 3 Abs. 3")?;
        positions.push(bestandteil);
        Ok(())
    };
    if ets_anteil_pct < dec!(100) {
        let anteil = if ets_anteil_pct.is_zero() {
            String::new()
        } else {
            format!(
                " (übrige Wärme, {} %)",
                (dec!(100) - ets_anteil_pct).normalize()
            )
        };
        bewerten(
            emissionen_kg - ets_kg,
            &anteil,
            co2kostaufg_preis_fuer(ctx)?,
            "CO2KostAufG § 3 Abs. 1 Nr. 2, Abs. 3",
        )?;
    }
    if !ets_anteil_pct.is_zero() {
        bewerten(
            ets_kg,
            &format!(
                " (Wärme aus EU-ETS-Anlagen, {} %)",
                ets_anteil_pct.normalize()
            ),
            co2kostaufg_ets_preis_fuer(ctx)?,
            "CO2KostAufG § 3 Abs. 1 Nr. 2, Abs. 3, Abs. 4 Nr. 4 b",
        )?;
    }
    positions.extend([
        info(
            format!("Heizwertbezogener Emissionsfaktor: {emissionsfaktor_kg_per_kwh} kg CO₂/kWh"),
            "CO2KostAufG § 3 Abs. 1 Nr. 3",
        ),
        info(
            format!("Energiegehalt der Lieferung: {menge_kwh} {unit}"),
            "CO2KostAufG § 3 Abs. 1 Nr. 4",
        ),
        info(
            "Erstattungsansprüche nach § 6 Absatz 2 und § 8 Absatz 2 CO2KostAufG \
             können gegenüber dem Vermieter bzw. Verpächter geltend gemacht werden."
                .to_owned(),
            "CO2KostAufG § 3 Abs. 1 Nr. 5",
        ),
    ]);
    Ok(positions)
}

/// The § 3 Abs. 4 Nr. 4 b CO2KostAufG price for the year the invoice is issued.
///
/// The period end does not stand in for a missing issue date: heat delivered in
/// December and billed in January takes the later year's figure.
fn co2kostaufg_ets_preis_fuer(
    ctx: &crate::BillingContext,
) -> Result<(Decimal, String), crate::EngineError> {
    let refuse = |jahr: i32, grund: String| {
        crate::EngineError::RateRefused(crate::rates::RateRefusal::new("CO2KostAufG", jahr, grund))
    };
    let jahr = ctx
        .issue_date
        .ok_or_else(|| {
            refuse(
                ctx.period_to().year(),
                "ohne Rechnungsdatum steht der Preis nach § 3 Abs. 4 Nr. 4 b CO2KostAufG nicht \
                 fest; er folgt dem Jahr der Rechnungsstellung"
                    .to_owned(),
            )
        })?
        .year();
    crate::rates::co2kostaufg_ets_preis_eur_per_t(jahr)
        .map(|(preis, quelle)| (preis, quelle.to_owned()))
        .ok_or_else(|| {
            refuse(
                jahr,
                format!(
                    "kein Durchschnittspreis der Versteigerungen {} für die Rechnungsstellung in \
                     {jahr} hinterlegt (§ 3 Abs. 4 Nr. 4 b, § 4 Abs. 3 CO2KostAufG)",
                    jahr - 1
                ),
            )
        })
}

/// The § 4 Abs. 1 CO2KostAufG price for a period, or its refusal.
///
/// Both ends of the period must name the same figure: § 3 Abs. 3 prices the
/// emissions at the § 4 price at the time of delivery, so a period running
/// into a year with another price is split at 31.12., never billed at one
/// year's figure.
fn co2kostaufg_preis_fuer(
    ctx: &crate::BillingContext,
) -> Result<(Decimal, String), crate::EngineError> {
    let (period_from, period_to) = (ctx.period_from(), ctx.period_to());
    let refuse = |jahr: i32, grund: String| {
        crate::EngineError::RateRefused(crate::rates::RateRefusal::new("CO2KostAufG", jahr, grund))
    };
    let preis = |jahr: i32| {
        if let Some(row) = ctx
            .regulatory_rates
            .published_carbon_price
            .as_ref()
            .filter(|row| row.year == jahr)
        {
            row.validate().map_err(crate::EngineError::RateRefused)?;
            return Ok((
                row.eur_per_t,
                format!("§ 4 Abs. 1 Nr. 3, Abs. 2 CO2KostAufG ({})", row.publication),
            ));
        }
        crate::rates::co2kostaufg_preis_eur_per_t(jahr).map(|(price, basis)| (price, basis.to_owned())).ok_or_else(|| {
            refuse(
                jahr,
                format!(
                    "kein maßgeblicher Preis nach § 4 Abs. 1 CO2KostAufG für {jahr} hinterlegt; \
                     ab 2027 ist es der vom Umweltbundesamt nach § 4 Abs. 2 CO2KostAufG \
                     veröffentlichte Preis"
                ),
            )
        })
    };
    let (von, bis) = (period_from.year(), period_to.year());
    let erster = preis(von)?;
    for jahr in von + 1..=bis {
        if preis(jahr)?.0 != erster.0 {
            return Err(refuse(
                jahr,
                format!(
                    "der Abrechnungszeitraum {period_from}..{period_to} überschreitet eine \
                     Jahresgrenze, an der sich der Preis nach § 4 Abs. 1 CO2KostAufG ändert; \
                     am 31.12. splitten"
                ),
            ));
        }
    }
    Ok(erster)
}

/// Add the Umsatzsteuer to each § 3 Abs. 3 CO2KostAufG Preisbestandteil.
///
/// § 3 Abs. 3 states the Preisbestandteil plus Umsatzsteuer, and the rate is
/// the one the supply is actually charged at — known only once the engine has
/// stamped it: the CO₂ line's own rate (a product override, a § 13b reverse
/// charge) or, without one, `charged`. No rate leaves the net figure alone:
/// a run with no tax pass states no tax.
pub(crate) fn state_co2kostaufg_umsatzsteuer(
    positions: &mut [BillingPosition],
    charged: Option<Decimal>,
) -> Result<(), crate::EngineError> {
    let levy_rate = |tag: &str, positions: &[BillingPosition]| {
        positions
            .iter()
            .find(|p| p.category == PositionCategory::Levy && p.has_tag("behg") && p.has_tag(tag))
            .and_then(|p| p.applicable_tax_rate)
    };
    let pending: Vec<(usize, Option<Decimal>)> = positions
        .iter()
        .enumerate()
        .filter(|(_, p)| p.has_tag(CO2KOSTAUFG_PREISBESTANDTEIL_TAG))
        .map(|(i, p)| {
            let commodity = p
                .tags
                .iter()
                .find(|t| {
                    t.as_str() != "co2kostaufg" && t.as_str() != CO2KOSTAUFG_PREISBESTANDTEIL_TAG
                })
                .map_or("", String::as_str);
            (i, levy_rate(commodity, positions).or(charged))
        })
        .collect();
    for (i, rate) in pending {
        let Some(rate) = rate else { continue };
        let p = &mut positions[i];
        let netto = HalfAwayFromZero.round(
            exact_line_amount(p.trace.input_quantity, p.trace.input_unit_price_eur)?,
            2,
        );
        let brutto = HalfAwayFromZero.round(
            exact_line_amount(netto, exact_total([Decimal::ONE, rate])?)?,
            2,
        );
        let prozent = exact_line_amount(rate, dec!(100))?.normalize();
        p.description = format!(
            "{}, {brutto} EUR mit Umsatzsteuer ({prozent} %)",
            p.description
        );
    }
    Ok(())
}

/// Build a per-unit levy position (quantity × rate in ct/unit).
pub(crate) fn levy_position(
    label: impl Into<String>,
    quantity: Decimal,
    unit: &'static str,
    rate_ct: Decimal,
    legal_basis: &'static str,
    tag: &'static str,
) -> Result<BillingPosition, crate::EngineError> {
    let rate_eur = cents_to_euros(rate_ct)?;
    let mut p = BillingPosition::debit(label, quantity, unit, rate_eur, PositionCategory::Levy)?
        .with_legal_basis(legal_basis)
        .with_tag("levy")
        .with_tag(tag);
    p.trace = PositionTrace::commodity(quantity, unit, rate_eur, legal_basis)?;
    Ok(p)
}

#[test]
fn cent_rates_must_survive_conversion_to_euros() {
    let smallest = Decimal::new(1, 28);
    assert_eq!(cents_to_euros(Decimal::new(1, 26)).unwrap(), smallest);
    assert!(matches!(
        arbeitspreis_position("Energy", Decimal::ONE, smallest, "kWh", "", &[]),
        Err(crate::EngineError::UnrepresentableCharge)
    ));
    assert!(matches!(
        levy_position("Levy", Decimal::ONE, "kWh", smallest, "", "levy"),
        Err(crate::EngineError::UnrepresentableCharge)
    ));
}
