//! Preisgleitklausel: a work price that follows named indices.
//!
//! ```text
//! P = P0 × (a + w₁ · I₁/B₁ + w₂ · I₂/B₂ + …)        a + w₁ + w₂ + … = 1
//! ```
//!
//! `P0` is the agreed base price, `a` the fixed share, `w` an index's weight,
//! `B` its base value and `I` the value published for the reference month. The
//! price changes only on the clause's adjustment dates; the reference month is
//! the adjustment month minus the index lag. The one rounding is of `P`, in
//! ct/kWh, kaufmännisch to [`PriceClause::price_decimals`].
//!
//! A district heating clause additionally meets § 24 Abs. 4 AVBFernwärmeV,
//! which [`PriceClause::validate_district_heating`] checks by form: whether the
//! weights reflect the supplier's costs *angemessen* is not decidable from the
//! clause and is not claimed.

use billing::Rounding::HalfAwayFromZero;
use rust_decimal::{Decimal, dec};
use serde::{Deserialize, Serialize};
use time::{Date, Month};

/// A work price tied to weighted index ratios.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PriceClause {
    /// Agreed base price `P0` in ct/kWh, billed until the first adjustment.
    pub base_price_ct_per_kwh: Decimal,
    /// First day `P0` applies (`YYYY-MM-DD`); an earlier period has no price.
    #[serde(with = "iso_date")]
    pub base_date: Date,
    /// Share of `P0` that follows no index, as a fraction.
    pub fixed_share: Decimal,
    /// Decimal places of the resulting ct/kWh price, as the contract states them.
    pub price_decimals: u32,
    /// Days of the year on which the price is formed anew.
    pub adjustment_dates: Vec<AdjustmentDate>,
    /// Months between an adjustment and the index month it reads; `0` reads the
    /// adjustment's own month.
    pub index_lag_months: u32,
    /// The indices and their weights.
    pub indices: Vec<ClauseIndex>,
}

/// A yearly adjustment day.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AdjustmentDate {
    /// Month, 1–12.
    pub month: u8,
    /// Day of the month; one that exists in every year.
    pub day: u8,
}

/// One index of a [`PriceClause`].
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ClauseIndex {
    /// The index as its publisher names it; printed on the bill.
    pub name: String,
    /// Weight `w` as a fraction.
    pub weight: Decimal,
    /// Base value `B`, in the index's own unit.
    pub base_value: Decimal,
    /// Which § 24 Abs. 4 AVBFernwärmeV element the index covers. Required for
    /// district heating.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub element: Option<PriceElement>,
    /// Whether the index covers the fuel cost. Required for district heating,
    /// where every price change states the fuel factor's share of it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fuel_cost: Option<bool>,
    /// Published values by month.
    #[serde(default)]
    pub values: Vec<IndexValue>,
}

/// The two elements § 24 Abs. 4 Satz 1 AVBFernwärmeV requires.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PriceElement {
    /// Cost of generating and supplying the heat.
    Cost,
    /// Conditions on the heat market.
    Market,
}

/// The value published for one month.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct IndexValue {
    /// Calendar year.
    pub year: i32,
    /// Month, 1–12.
    pub month: u8,
    /// The index value, in the index's own unit.
    pub value: Decimal,
}

/// Why a clause yields no price.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PriceClauseError {
    /// The clause itself is malformed.
    #[error("invalid price clause: {0}")]
    Invalid(String),
    /// A district heating clause lacks an element § 24 Abs. 4 AVBFernwärmeV requires.
    #[error("§ 24 Abs. 4 AVBFernwärmeV: {0}")]
    DistrictHeating(String),
    /// The billed period starts before the base price applies.
    #[error("the price clause applies from {base_date}, the billed period starts {from}")]
    BeforeBaseDate {
        /// First day of the base price.
        base_date: Date,
        /// First billed day.
        from: Date,
    },
    /// The price changes inside the billed period.
    #[error(
        "the price clause changes the price inside the billed period; bill it in parts split at: {}",
        dates.iter().map(ToString::to_string).collect::<Vec<_>>().join(", ")
    )]
    AdjustmentInsidePeriod {
        /// The first day of each new price.
        dates: Vec<Date>,
    },
    /// No value is recorded for a month the clause reads.
    #[error(
        "index '{index}' has no value for {year}-{month:02}, so the agreed price cannot be formed"
    )]
    MissingIndexValue {
        /// The index's name.
        index: String,
        /// Year of the missing value.
        year: i32,
        /// Month of the missing value.
        month: u8,
    },
    /// A figure exceeds decimal range.
    #[error("the price clause exceeds the supported decimal range")]
    OutOfRange,
}

impl PriceClauseError {
    /// The stable warning code of this refusal.
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::MissingIndexValue { .. } => "INDEXWERT_FEHLT",
            Self::AdjustmentInsidePeriod { .. } => "PREISANPASSUNG_IM_ZEITRAUM",
            Self::BeforeBaseDate { .. } => "PREISKLAUSEL_VOR_BASISDATUM",
            Self::Invalid(_) | Self::DistrictHeating(_) | Self::OutOfRange => {
                "PREISKLAUSEL_UNGUELTIG"
            }
        }
    }
}

/// A clause applied to one billing period: the price and how it came about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClausePrice {
    /// The rounded price in ct/kWh.
    pub ct_per_kwh: Decimal,
    /// First day of this price: the last adjustment, or the base date.
    pub valid_from: Date,
    /// The calculation in German, one bill line per step.
    pub steps: Vec<String>,
}

fn invalid(message: impl Into<String>) -> PriceClauseError {
    PriceClauseError::Invalid(message.into())
}

/// A decimal as a German bill prints it, without trailing zeros.
fn de(value: Decimal) -> String {
    value.normalize().to_string().replace('.', ",")
}

fn de_date(date: Date) -> String {
    format!(
        "{:02}.{:02}.{}",
        date.day(),
        u8::from(date.month()),
        date.year()
    )
}

impl AdjustmentDate {
    fn in_year(self, year: i32) -> Option<Date> {
        Date::from_calendar_date(year, Month::try_from(self.month).ok()?, self.day).ok()
    }
}

/// The index values one adjustment reads, in the order of the clause's indices.
type Reading = Vec<(IndexValue, Decimal)>;

impl PriceClause {
    /// Check the clause by form, for any commodity.
    ///
    /// # Errors
    ///
    /// [`PriceClauseError::Invalid`] naming the first rule the clause fails.
    #[must_use = "an unchecked clause reaches the first invoice"]
    pub fn validate(&self) -> Result<(), PriceClauseError> {
        if self.base_price_ct_per_kwh <= Decimal::ZERO {
            return Err(invalid("base_price_ct_per_kwh must be positive"));
        }
        if self.price_decimals > 6 {
            return Err(invalid("price_decimals must be 0 to 6"));
        }
        if self.indices.is_empty() {
            return Err(invalid("a price clause names at least one index"));
        }
        if self.fixed_share < Decimal::ZERO {
            return Err(invalid("fixed_share must not be negative"));
        }
        let mut total = self.fixed_share;
        for (i, index) in self.indices.iter().enumerate() {
            let name = index.name.trim();
            if name.is_empty() {
                return Err(invalid(format!("index {} has no name", i + 1)));
            }
            if index.weight <= Decimal::ZERO {
                return Err(invalid(format!("the weight of '{name}' must be positive")));
            }
            if index.base_value <= Decimal::ZERO {
                return Err(invalid(format!(
                    "the base value of '{name}' must be positive"
                )));
            }
            if self.indices[..i]
                .iter()
                .any(|other| other.name.trim() == name && other.element == index.element)
            {
                return Err(invalid(format!("index '{name}' is listed twice")));
            }
            for (k, v) in index.values.iter().enumerate() {
                if !(1..=12).contains(&v.month) {
                    return Err(invalid(format!(
                        "'{name}' has a value for month {}",
                        v.month
                    )));
                }
                if index.values[..k]
                    .iter()
                    .any(|o| (o.year, o.month) == (v.year, v.month))
                {
                    return Err(invalid(format!(
                        "'{name}' has two values for {}-{:02}",
                        v.year, v.month
                    )));
                }
            }
            total = total
                .checked_add(index.weight)
                .ok_or(PriceClauseError::OutOfRange)?;
        }
        if total != Decimal::ONE {
            return Err(invalid(format!(
                "fixed_share and the index weights sum to {}, not 1",
                total.normalize()
            )));
        }
        if self.adjustment_dates.is_empty() {
            return Err(invalid("a price clause names at least one adjustment date"));
        }
        for (i, d) in self.adjustment_dates.iter().enumerate() {
            // 2027 is no leap year: 29 February does not exist in every year.
            if d.in_year(2027).is_none() {
                return Err(invalid(format!(
                    "adjustment date {:02}-{:02} does not exist in every year",
                    d.month, d.day
                )));
            }
            if self.adjustment_dates[..i].contains(d) {
                return Err(invalid(format!(
                    "adjustment date {:02}-{:02} is listed twice",
                    d.month, d.day
                )));
            }
        }
        if self.index_lag_months > 24 {
            return Err(invalid("index_lag_months must be 0 to 24"));
        }
        Ok(())
    }

    /// [`Self::validate`], plus what § 24 Abs. 4 AVBFernwärmeV requires of a
    /// district heating clause: a cost element, a market element, and for every
    /// index whether it covers the fuel cost, whose share of each price change
    /// is stated separately (Satz 3).
    ///
    /// # Errors
    ///
    /// [`PriceClauseError`] naming the missing element.
    #[must_use = "an unchecked clause reaches the first invoice"]
    pub fn validate_district_heating(&self) -> Result<(), PriceClauseError> {
        self.validate()?;
        let missing = PriceClauseError::DistrictHeating;
        for index in &self.indices {
            let name = index.name.trim();
            if index.element.is_none() {
                return Err(missing(format!(
                    "index '{name}' states no element (cost or market)"
                )));
            }
            match index.fuel_cost {
                None => {
                    return Err(missing(format!(
                        "index '{name}' does not state whether it covers the fuel cost"
                    )));
                }
                Some(true) if index.element != Some(PriceElement::Cost) => {
                    return Err(missing(format!(
                        "index '{name}' covers the fuel cost, so its element is cost"
                    )));
                }
                Some(_) => {}
            }
        }
        for (element, name) in [
            (PriceElement::Cost, "cost"),
            (PriceElement::Market, "market"),
        ] {
            if !self.indices.iter().any(|i| i.element == Some(element)) {
                return Err(missing(format!("the clause has no {name} element")));
            }
        }
        Ok(())
    }

    /// The adjustment dates after the base date, up to and including `to`.
    fn adjustments_until(&self, to: Date) -> Vec<Date> {
        let mut dates: Vec<Date> = (self.base_date.year()..=to.year())
            .flat_map(|year| {
                self.adjustment_dates
                    .iter()
                    .filter_map(move |d| d.in_year(year))
            })
            .filter(|d| *d > self.base_date && *d <= to)
            .collect();
        dates.sort_unstable();
        dates
    }

    /// The first day of each new price inside a period, where a caller splits it.
    #[must_use]
    pub fn adjustments_inside(&self, from: Date, to: Date) -> Vec<Date> {
        let mut dates = self.adjustments_until(to);
        dates.retain(|d| *d > from);
        dates
    }

    /// The month an adjustment reads.
    fn reference_month(&self, adjusted: Date) -> Result<(i32, u8), PriceClauseError> {
        let lag = i32::try_from(self.index_lag_months).map_err(|_| PriceClauseError::OutOfRange)?;
        let months = adjusted.year() * 12 + i32::from(u8::from(adjusted.month())) - 1 - lag;
        let month =
            u8::try_from(months.rem_euclid(12) + 1).map_err(|_| PriceClauseError::OutOfRange)?;
        Ok((months.div_euclid(12), month))
    }

    /// Each index's value and its unrounded part of the price for one adjustment.
    fn read(&self, adjusted: Date) -> Result<Reading, PriceClauseError> {
        let (year, month) = self.reference_month(adjusted)?;
        self.indices
            .iter()
            .map(|index| {
                let value = index
                    .values
                    .iter()
                    .find(|v| (v.year, v.month) == (year, month))
                    .copied()
                    .ok_or_else(|| PriceClauseError::MissingIndexValue {
                        index: index.name.trim().to_owned(),
                        year,
                        month,
                    })?;
                // Multiply before dividing: a quotient that terminates stays exact.
                let part = self
                    .base_price_ct_per_kwh
                    .checked_mul(index.weight)
                    .and_then(|p| p.checked_mul(value.value))
                    .and_then(|p| p.checked_div(index.base_value))
                    .ok_or(PriceClauseError::OutOfRange)?;
                Ok((value, part))
            })
            .collect()
    }

    /// The price of a period inside one price regime.
    ///
    /// # Errors
    ///
    /// Every case in which the clause gives no single price: it is malformed,
    /// an index value is missing, or the price changes inside the period.
    #[must_use = "a refusal must stop the invoice"]
    pub fn price(&self, from: Date, to: Date) -> Result<ClausePrice, PriceClauseError> {
        self.validate()?;
        self.apply(from, to, false)
    }

    /// [`Self::price`] for district heating: the clause meets
    /// [`Self::validate_district_heating`], and the steps state the fuel
    /// factor's share of the price change.
    ///
    /// # Errors
    ///
    /// As [`Self::price`]; the index values of the preceding adjustment must be
    /// recorded too, because the share is one of the *change*.
    #[must_use = "a refusal must stop the invoice"]
    pub fn district_heating_price(
        &self,
        from: Date,
        to: Date,
    ) -> Result<ClausePrice, PriceClauseError> {
        self.validate_district_heating()?;
        self.apply(from, to, true)
    }

    fn apply(&self, from: Date, to: Date, heat: bool) -> Result<ClausePrice, PriceClauseError> {
        if from < self.base_date {
            return Err(PriceClauseError::BeforeBaseDate {
                base_date: self.base_date,
                from,
            });
        }
        let inside = self.adjustments_inside(from, to);
        if !inside.is_empty() {
            return Err(PriceClauseError::AdjustmentInsidePeriod { dates: inside });
        }
        let past = self.adjustments_until(from);
        let Some((&adjusted, earlier)) = past.split_last() else {
            let ct_per_kwh = self.round(self.base_price_ct_per_kwh);
            return Ok(ClausePrice {
                ct_per_kwh,
                valid_from: self.base_date,
                steps: vec![format!(
                    "Preisgleitklausel: Basispreis {} ct/kWh seit {}, noch keine Preisanpassung",
                    de(ct_per_kwh),
                    de_date(self.base_date),
                )],
            });
        };

        let now = self.read(adjusted)?;
        let mut unrounded = self
            .base_price_ct_per_kwh
            .checked_mul(self.fixed_share)
            .ok_or(PriceClauseError::OutOfRange)?;
        let mut steps = Vec::with_capacity(now.len() + 2);
        let mut terms = vec![de(self.fixed_share)];
        for (index, (value, part)) in self.indices.iter().zip(&now) {
            unrounded = unrounded
                .checked_add(*part)
                .ok_or(PriceClauseError::OutOfRange)?;
            let role = match (index.element, index.fuel_cost) {
                (Some(PriceElement::Cost), Some(true)) => "Kostenelement, Brennstoffkosten; ",
                (Some(PriceElement::Cost), _) => "Kostenelement; ",
                (Some(PriceElement::Market), _) => "Marktelement; ",
                (None, _) => "",
            };
            steps.push(format!(
                "Index {} ({role}Gewicht {}): Wert {:02}/{} {}, Basiswert {}",
                index.name.trim(),
                de(index.weight),
                value.month,
                value.year,
                de(value.value),
                de(index.base_value),
            ));
            terms.push(format!(
                "{} × {} / {}",
                de(index.weight),
                de(value.value),
                de(index.base_value)
            ));
        }
        let ct_per_kwh = self.round(unrounded);
        steps.push(format!(
            "Arbeitspreis ab {}: {} ct/kWh × ({}) = {} ct/kWh, kaufmännisch gerundet auf {} Nachkommastellen",
            de_date(adjusted),
            de(self.base_price_ct_per_kwh),
            terms.join(" + "),
            de(ct_per_kwh),
            self.price_decimals,
        ));
        if heat {
            steps.push(self.fuel_share(earlier.last().copied(), &now)?);
        }
        Ok(ClausePrice {
            ct_per_kwh,
            valid_from: adjusted,
            steps,
        })
    }

    fn round(&self, ct: Decimal) -> Decimal {
        HalfAwayFromZero.round(ct, self.price_decimals)
    }

    /// § 24 Abs. 4 Satz 3 AVBFernwärmeV: the fuel factor's share of the change
    /// from the preceding price, on unrounded figures.
    fn fuel_share(
        &self,
        previous: Option<Date>,
        now: &Reading,
    ) -> Result<String, PriceClauseError> {
        let before: Vec<Decimal> = match previous {
            Some(date) => self.read(date)?.into_iter().map(|(_, part)| part).collect(),
            // Before the first adjustment every ratio is 1.
            None => self
                .indices
                .iter()
                .map(|i| self.base_price_ct_per_kwh * i.weight)
                .collect(),
        };
        let mut change = Decimal::ZERO;
        let mut fuel = Decimal::ZERO;
        for ((index, (_, part)), old) in self.indices.iter().zip(now).zip(&before) {
            let delta = part.checked_sub(*old).ok_or(PriceClauseError::OutOfRange)?;
            change = change
                .checked_add(delta)
                .ok_or(PriceClauseError::OutOfRange)?;
            if index.fuel_cost == Some(true) {
                fuel = fuel
                    .checked_add(delta)
                    .ok_or(PriceClauseError::OutOfRange)?;
            }
        }
        if change.is_zero() {
            return Ok(
                "Der Preis ändert sich mit dieser Anpassung nicht; ein Anteil der \
                 Brennstoffkosten an der Preisänderung entfällt"
                    .to_owned(),
            );
        }
        let share = fuel
            .checked_mul(dec!(100))
            .and_then(|f| f.checked_div(change))
            .ok_or(PriceClauseError::OutOfRange)?;
        Ok(format!(
            "Anteil des Brennstoffkostenfaktors an der Preisänderung: {} % ({} von {} ct/kWh)",
            de(HalfAwayFromZero.round(share, 2)),
            de(HalfAwayFromZero.round(fuel, 6)),
            de(HalfAwayFromZero.round(change, 6)),
        ))
    }
}

mod iso_date {
    use serde::{Deserialize as _, Deserializer, Serializer, de::Error as _};
    use time::{Date, format_description::well_known::Iso8601};

    pub fn serialize<S: Serializer>(d: &Date, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(d)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Date, D::Error> {
        let s = String::deserialize(d)?;
        Date::parse(&s, &Iso8601::DATE).map_err(D::Error::custom)
    }
}
