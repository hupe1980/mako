//! Unrounded energy rating results and invoice settlement.

use rust_decimal::Decimal;
use serde::Serialize;
use sha2::{Digest as _, Sha256};

use crate::{
    BillingContext, BillingPosition, BillingWarning, EngineError, GridInput, Invoice,
    PositionCategory, Product, Quantities,
};

/// One unrounded line produced by a tariff or a priced settlement source.
#[derive(Debug)]
pub struct RatedCharge {
    /// Stable identifier within the issuer and tenant.
    pub reference: String,
    /// Contract, supply point or dispatch that supplied the line.
    pub source: String,
    /// Product code or digest of an inline tariff.
    pub product: String,
    /// Inclusive supply period.
    pub period: crate::BillingPeriod,
    /// VAT classification and fractional rate used for settlement.
    pub tax_category: crate::VatCategory,
    /// Fractional VAT rate.
    pub tax_rate: Decimal,
    /// Digest of the original pricing facts.
    pub evidence_digest: String,
    /// Exact position before invoice rounding.
    pub position: BillingPosition,
}

enum RatedLine {
    Charge(RatedCharge),
    Note(BillingPosition),
}

/// Rated lines and the document context for one settlement period.
pub struct RatedPeriod {
    ctx: BillingContext,
    warnings: Vec<BillingWarning>,
    lines: Vec<RatedLine>,
    tax_rate: Decimal,
}

fn digest(value: &impl Serialize) -> Result<String, EngineError> {
    let bytes = serde_json::to_vec(value).map_err(|e| EngineError::RatingInput(e.to_string()))?;
    Ok(format!("sha256:{}", hex::encode(Sha256::digest(bytes))))
}

impl Product {
    /// Rate the product's measured quantities for settlement in the given tenant.
    #[must_use = "rating can refuse incomplete inputs"]
    pub fn rate(
        &self,
        tenant: &str,
        ctx: BillingContext,
        grid: &GridInput,
        quantities: &Quantities,
    ) -> Result<RatedPeriod, EngineError> {
        let engine = self.build_engine(grid, &ctx.regulatory_rates);
        let (positions, warnings) = engine.rate_positions(&ctx, quantities)?;
        let product = match self.product_code().filter(|s| !s.trim().is_empty()) {
            Some(code) => code.to_owned(),
            None => format!("inline:{}", digest(self)?),
        };
        let source = ctx
            .contract_id
            .as_deref()
            .unwrap_or(&ctx.malo_id)
            .to_owned();
        let tax_rate = engine
            .charged_rate()
            .ok_or_else(|| EngineError::RatingInput("product has no VAT policy".into()))?;
        let positions = positions
            .into_iter()
            .enumerate()
            .map(|(i, p)| (source.clone(), i + 1, p));
        RatedPeriod::from_lines(tenant, &product, ctx, positions, warnings, tax_rate)
    }
}

impl RatedPeriod {
    /// Accept energy charges already priced by a settlement source, such as a VPP dispatch.
    #[must_use = "rated lines must have distinct settlement sources"]
    pub fn from_priced_positions(
        tenant: &str,
        product: &str,
        ctx: BillingContext,
        positions: Vec<(String, BillingPosition)>,
    ) -> Result<Self, EngineError> {
        let rate = ctx.regulatory_rates.mwst_rate;
        let mut sources = std::collections::HashSet::new();
        if positions.iter().any(|(source, _)| !sources.insert(source)) {
            return Err(EngineError::RatingInput(
                "duplicate settlement source".into(),
            ));
        }
        let positions = positions.into_iter().map(|(source, p)| (source, 1, p));
        Self::from_lines(tenant, product, ctx, positions, Vec::new(), rate)
    }

    fn from_lines(
        tenant: &str,
        product: &str,
        ctx: BillingContext,
        positions: impl ExactSizeIterator<Item = (String, usize, BillingPosition)>,
        warnings: Vec<BillingWarning>,
        tax_rate: Decimal,
    ) -> Result<Self, EngineError> {
        if [tenant, product, &ctx.lf_mp_id, &ctx.malo_id]
            .iter()
            .any(|s| s.trim().is_empty())
        {
            return Err(EngineError::RatingInput(
                "missing tenant, issuer, supply point, product or source".into(),
            ));
        }
        if !(Decimal::ZERO..=Decimal::ONE).contains(&tax_rate) {
            return Err(EngineError::RatingInput(
                "VAT rate must be a fraction between zero and one".into(),
            ));
        }
        if [ctx.period.from(), ctx.period.to()]
            .iter()
            .any(|d| !(1..=9999).contains(&d.year()))
        {
            return Err(EngineError::RatingInput(
                "service dates require a four-digit calendar year".into(),
            ));
        }
        let from = ctx.period.from().to_string();
        let to = ctx.period.to().to_string();
        let mut lines = Vec::with_capacity(positions.len());
        for (source, ordinal, p) in positions {
            if source.trim().is_empty() {
                return Err(EngineError::RatingInput("empty settlement source".into()));
            }
            match p.category {
                PositionCategory::Info => {
                    lines.push(RatedLine::Note(p));
                    continue;
                }
                PositionCategory::Tax | PositionCategory::Abschlag => {
                    return Err(EngineError::RatingInput(
                        "VAT and advances belong to invoice settlement".into(),
                    ));
                }
                _ => {}
            }

            let p = if ctx.reverse_charge && !p.is_out_of_scope() && p.vat_exemption().is_none() {
                p.with_reverse_charge()
            } else {
                p
            };
            let rate = p.applicable_tax_rate.unwrap_or(tax_rate);
            if p.description.trim().is_empty()
                || !(Decimal::ZERO..=Decimal::ONE).contains(&rate)
                || ((p.is_out_of_scope() || p.is_reverse_charge() || p.vat_exemption().is_some())
                    && !rate.is_zero())
                || (p.is_out_of_scope() && p.is_reverse_charge())
                || (p.vat_exemption().is_some() && (p.is_reverse_charge() || p.is_out_of_scope()))
            {
                return Err(EngineError::RatingInput(
                    "invalid rated line description or VAT classification".into(),
                ));
            }
            let category = crate::invoice::vat_category_of(&p, rate);
            // Preview and issuance can have different document numbers for the same source.
            let client_reference = digest(&(
                tenant,
                &ctx.lf_mp_id,
                &ctx.malo_id,
                &source,
                product,
                &from,
                &to,
                ordinal,
            ))?;
            let rating_evidence_digest = digest(&(&client_reference, rate, &p))?;
            let mut position = p;
            position.applicable_tax_rate = Some(rate);
            lines.push(RatedLine::Charge(RatedCharge {
                reference: client_reference,
                source,
                product: product.into(),
                period: ctx.period,
                tax_category: category,
                tax_rate: rate,
                evidence_digest: rating_evidence_digest,
                position,
            }));
        }
        Ok(Self {
            ctx,
            warnings,
            lines,
            tax_rate,
        })
    }

    /// Restore accepted standard VAT rates for a revised reading before settling the invoice.
    #[must_use = "invalid accepted rates refuse settlement"]
    pub fn with_booked_tax_rates(
        mut self,
        rates: &std::collections::BTreeMap<String, Decimal>,
    ) -> Result<Self, EngineError> {
        for line in &mut self.lines {
            let RatedLine::Charge(charge) = line else {
                continue;
            };
            let Some(&rate) = rates.get(&charge.reference) else {
                continue;
            };
            if charge.tax_category != crate::VatCategory::Standard || rate == charge.tax_rate {
                continue;
            }
            if rate <= Decimal::ZERO || rate > Decimal::ONE {
                return Err(EngineError::RatingInput(
                    "invalid booked standard VAT rate".into(),
                ));
            }
            charge.tax_rate = rate;
            charge.position.applicable_tax_rate = Some(rate);
            charge.evidence_digest = digest(&(&charge.reference, rate, &charge.position))?;
        }
        Ok(self)
    }

    /// Contract under which the period was rated, when the source identifies one.
    #[must_use]
    pub fn contract_id(&self) -> Option<&str> {
        self.ctx.contract_id.as_deref()
    }

    /// Iterate over billable charges in source order.
    pub fn charges(&self) -> impl Iterator<Item = &RatedCharge> {
        self.lines.iter().filter_map(|line| match line {
            RatedLine::Charge(c) => Some(c),
            RatedLine::Note(_) => None,
        })
    }

    /// Settle rated charges without access to tariffs, meter readings or rating providers.
    #[must_use = "invoice settlement can fail"]
    pub fn into_invoice(self) -> Result<Invoice, EngineError> {
        let positions = self
            .lines
            .into_iter()
            .map(|line| match line {
                RatedLine::Charge(c) => c.position,
                RatedLine::Note(p) => p,
            })
            .collect();
        crate::engine::finish_invoice(
            self.ctx,
            positions,
            self.warnings,
            Some(self.tax_rate),
            |_, base| Ok(crate::providers::mwst_positions(base, Some(self.tax_rate))),
        )
    }
}
