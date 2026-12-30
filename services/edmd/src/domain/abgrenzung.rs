//! Rechnerische Abgrenzung: dividing one metered interval at a date no reading
//! was taken on.
//!
//! § 12 Abs. 2 StromGVV and GasGVV: „so wird der für die neuen Preise
//! maßgebliche Verbrauch zeitanteilig berechnet; jahreszeitliche
//! Verbrauchsschwankungen sind auf der Grundlage der für Haushaltskunden
//! maßgeblichen Erfahrungswerte angemessen zu berücksichtigen“. The
//! Erfahrungswerte are the operator's, one weight per day and Sparte.

use std::collections::BTreeMap;

use rust_decimal::{Decimal, RoundingStrategy};
use time::{Date, OffsetDateTime};

/// The weight of each day, relative to the others.
#[derive(Debug, Clone, Default)]
pub struct Tagesgewichte(pub BTreeMap<Date, Decimal>);

impl Tagesgewichte {
    /// The share of `[von, bis)` lying before `kante`, 0 to 1. `tag` gives the
    /// bounds of a day: calendar days for Strom, Gastage for Gas.
    ///
    /// `None` when a day of the span has no weight, or all of them weigh
    /// nothing: a share over the days that happen to be stored credits the rest
    /// of the energy to them.
    #[must_use]
    pub fn anteil_vor(
        &self,
        kante: OffsetDateTime,
        (von, bis): (OffsetDateTime, OffsetDateTime),
        tag: impl Fn(Date) -> Option<(OffsetDateTime, OffsetDateTime)>,
    ) -> Option<Decimal> {
        let (mut vor, mut ganz) = (Decimal::ZERO, Decimal::ZERO);
        // A Gastag begins at 06:00, so a span may start in the one before.
        let mut d = mako_fristen::berlin_date(von).previous_day()?;
        loop {
            let (beginn, ende) = tag(d)?;
            if beginn >= bis {
                break;
            }
            let sekunden = |a: OffsetDateTime, b: OffsetDateTime| {
                Decimal::from((b - a).whole_seconds().max(0))
            };
            let gedeckt = sekunden(beginn.max(von), ende.min(bis));
            if !gedeckt.is_zero() {
                let (gewicht, laenge) = (self.0.get(&d)?, sekunden(beginn, ende));
                ganz += gewicht * gedeckt / laenge;
                vor += gewicht * sekunden(beginn.max(von), ende.min(bis).min(kante)) / laenge;
            }
            d = d.next_day()?;
        }
        (!ganz.is_zero()).then(|| (vor / ganz).clamp(Decimal::ZERO, Decimal::ONE))
    }
}

/// `menge` up to the edge that lies `anteil` into it.
///
/// Every part is the difference of two such figures, so the parts of an
/// interval sum to it whatever the rounding.
#[must_use]
pub fn bis_kante(menge: Decimal, anteil: Decimal) -> Decimal {
    if anteil == Decimal::ONE {
        menge
    } else {
        (menge * anteil).round_dp_with_strategy(3, RoundingStrategy::MidpointAwayFromZero)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use metering::dec;
    use time::macros::{date, datetime};

    fn strom(d: Date) -> Option<(OffsetDateTime, OffsetDateTime)> {
        Some((
            mako_fristen::berlin_midnight(d),
            mako_fristen::berlin_midnight(d.next_day()?),
        ))
    }

    /// Two days of weight 1, then two of weight 3.
    fn gewichte() -> Tagesgewichte {
        Tagesgewichte(
            [
                (date!(2026 - 12 - 30), dec!(1)),
                (date!(2026 - 12 - 31), dec!(1)),
                (date!(2027 - 01 - 01), dec!(3)),
                (date!(2027 - 01 - 02), dec!(3)),
            ]
            .into(),
        )
    }

    const VON: OffsetDateTime = datetime!(2026-12-29 23:00 UTC);
    const JAHR: OffsetDateTime = datetime!(2026-12-31 23:00 UTC);
    const BIS: OffsetDateTime = datetime!(2027-01-02 23:00 UTC);

    /// By days alone the share is a half; the season makes it a quarter.
    #[test]
    fn the_share_follows_the_weights_and_not_the_days() {
        let g = gewichte();
        assert_eq!(g.anteil_vor(JAHR, (VON, BIS), strom), Some(dec!(0.25)));
        assert_eq!(g.anteil_vor(VON, (VON, BIS), strom), Some(Decimal::ZERO));
        assert_eq!(g.anteil_vor(BIS, (VON, BIS), strom), Some(Decimal::ONE));
    }

    /// A reading taken at noon counts half of its day.
    #[test]
    fn a_day_the_interval_enters_late_counts_in_part() {
        let mittag = datetime!(2026-12-30 11:00 UTC);
        assert_eq!(
            gewichte().anteil_vor(JAHR, (mittag, BIS), strom),
            Some(dec!(1.5) / dec!(7.5))
        );
    }

    #[test]
    fn a_day_without_a_weight_yields_no_share() {
        let mut g = gewichte();
        g.0.remove(&date!(2027 - 01 - 02));
        assert_eq!(g.anteil_vor(JAHR, (VON, BIS), strom), None);
        let null = Tagesgewichte(
            gewichte()
                .0
                .into_keys()
                .map(|d| (d, Decimal::ZERO))
                .collect(),
        );
        assert_eq!(null.anteil_vor(JAHR, (VON, BIS), strom), None);
    }

    /// Rounded one by one, thirds of 100 sum to 99.999.
    #[test]
    fn the_parts_sum_to_the_whole() {
        let (a, b) = (Decimal::ONE / dec!(3), dec!(2) / dec!(3));
        let teile = [
            bis_kante(dec!(100), a),
            bis_kante(dec!(100), b) - bis_kante(dec!(100), a),
            bis_kante(dec!(100), Decimal::ONE) - bis_kante(dec!(100), b),
        ];
        assert_eq!(teile.iter().sum::<Decimal>(), dec!(100));
    }
}
