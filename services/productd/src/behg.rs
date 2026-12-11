//! Acquisition phase validation for the dated nEHS price series.

use rust_decimal::Decimal;
use time::Date;

/// Where a price point came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Quelle {
    /// EEX auction clearing price (2026: Wednesdays, 55–65 EUR/t corridor).
    Auktion,
    /// Introductory fixed price or surplus sale (§ 14 BEHV).
    Verkaufsphase,
    /// Subsequent purchase (§ 15 BEHV).
    Nachkauf,
    /// Operator entry with a lawful purchase price.
    Manual,
}

impl Quelle {
    /// Parse the wire value. `None` for anything the column does not allow.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "auktion" => Self::Auktion,
            "verkaufsphase" => Self::Verkaufsphase,
            "nachkauf" => Self::Nachkauf,
            "manual" => Self::Manual,
            _ => None?,
        })
    }

    #[must_use]
    pub const fn as_db(self) -> &'static str {
        match self {
            Self::Auktion => "auktion",
            Self::Verkaufsphase => "verkaufsphase",
            Self::Nachkauf => "nachkauf",
            Self::Manual => "manual",
        }
    }
}

/// Why a price point was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Beanstandung {
    pub grund: String,
    pub rechtsgrundlage: &'static str,
}

/// Validate the price and its reported acquisition phase for the certificate year.
#[must_use = "A price must be validated before import"]
pub fn pruefe(datum: Date, eur_per_t: Decimal, quelle: Quelle) -> Result<(), Beanstandung> {
    use energy_billing::rates::CertificatePhase as Phase;

    let (phase, basis) =
        energy_billing::certificate_price_basis(datum.year(), eur_per_t).map_err(|error| {
            Beanstandung {
                grund: error.grund,
                rechtsgrundlage: "§ 10 BEHG, §§ 14–15 BEHV",
            }
        })?;
    if matches!(
        (quelle, phase),
        (Quelle::Manual, _)
            | (Quelle::Verkaufsphase, Phase::Fixed | Phase::Surplus)
            | (Quelle::Auktion, Phase::Auction)
            | (Quelle::Nachkauf, Phase::LaterPurchase)
    ) {
        return Ok(());
    }
    Err(Beanstandung {
        grund: format!(
            "{eur_per_t} EUR/t gehört im Zertifikatejahr {} nicht zur Preisquelle {}",
            datum.year(),
            quelle.as_db()
        ),
        rechtsgrundlage: basis,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal::dec;
    use time::macros::date;

    #[test]
    fn acquisition_stages_bind_the_source_even_above_the_corridor() {
        let year = date!(2027 - 01 - 01);
        for (price, source) in [
            (dec!(55), Quelle::Auktion),
            (dec!(65), Quelle::Auktion),
            (dec!(71), Quelle::Verkaufsphase),
            (dec!(73), Quelle::Nachkauf),
        ] {
            assert!(pruefe(year, price, source).is_ok());
            assert!(pruefe(year, price, Quelle::Manual).is_ok());
        }
        let excessive_precision = dec!(55.000000000000000000000000001);
        assert!(
            pruefe(year, excessive_precision, Quelle::Auktion)
                .unwrap_err()
                .grund
                .contains("exakt")
        );
        assert!(pruefe(year, dec!(54), Quelle::Manual).is_err());
        assert!(pruefe(year, dec!(71), Quelle::Auktion).is_err());
        assert!(pruefe(year, dec!(71), Quelle::Nachkauf).is_err());
        assert!(pruefe(date!(2025 - 01 - 01), dec!(55), Quelle::Auktion).is_err());
    }
}
