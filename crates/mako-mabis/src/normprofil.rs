//! Normierte Profile and the energy a profile Marktlokation is balanced with.
//!
//! The Netzbetreiber balances a Marktlokation without a Lastgang on its
//! normiertes Profil times the quantity agreed for it, divided by what the
//! profile is normalised to (BK6-24-174 Anlage 3 Kap. 6.1.1, S. 60–65):
//!
//! ```text
//! E(t) = Bezugsmenge × E_norm(t) / Divisor
//! ```

use rust_decimal::{Decimal, dec};
use time::Date;

use crate::MaloZeitreihentyp;

/// How a profile is normalised, which fixes the divisor and the quantity of the
/// Marktlokation it is multiplied with (Kap. 6.1.1).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Normierung {
    /// SLP/SEP, synthetic: divided by the sum of the profile's calendar year.
    Synthetisch,
    /// SLP, analytic: divided by 1 000 000 kWh.
    Analytisch,
    /// TLP/TEP from a Profilschar, Standardverfahren: divided by 300 kWh/K.
    Profilschar,
    /// TLP/TEP from a Profilschar, „Anhang D“: divided by 1 000 000 kWh.
    AnhangD,
    /// TEP with Referenzmessung, normalised to 1 000 000 kW.
    ReferenzLeistung,
    /// TEP with Referenzmessung, normalised to 1 000 000 kWh/a.
    ReferenzArbeit,
}

/// The unit a Marktlokation's quantity is stated in (UTILMD MIG Strom S2.2
/// `SG9 QTY` DE 6411, S. 146).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum Bezugseinheit {
    /// kWh.
    Kwh,
    /// kWh/K, BO4E `KWHK`.
    Kwhk,
    /// kW.
    Kw,
}

impl Bezugseinheit {
    /// The BO4E `Mengeneinheit`.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Kwh => "KWH",
            Self::Kwhk => "KWHK",
            Self::Kw => "KW",
        }
    }
}

impl Normierung {
    /// Every variant.
    pub const ALL: [Self; 6] = [
        Self::Synthetisch,
        Self::Analytisch,
        Self::Profilschar,
        Self::AnhangD,
        Self::ReferenzLeistung,
        Self::ReferenzArbeit,
    ];

    /// The stored and served name.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Synthetisch => "SYNTHETISCH",
            Self::Analytisch => "ANALYTISCH",
            Self::Profilschar => "PROFILSCHAR",
            Self::AnhangD => "ANHANG_D",
            Self::ReferenzLeistung => "REFERENZ_LEISTUNG",
            Self::ReferenzArbeit => "REFERENZ_ARBEIT",
        }
    }

    /// The variant `name` names.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|n| n.as_str() == name)
    }

    /// Whether a profile of the Zeitreihentyp can be normalised this way.
    /// SEP and TEP are balanced synthetically „auch im analytischen Verfahren“
    /// (Kap. 6.1, S. 58).
    #[must_use]
    pub fn gilt_fuer(self, zrt: MaloZeitreihentyp) -> bool {
        use MaloZeitreihentyp::{Ses, Sls, Tes, Tls};
        match self {
            Self::Synthetisch => matches!(zrt, Sls | Ses),
            Self::Analytisch => zrt == Sls,
            Self::Profilschar | Self::AnhangD => matches!(zrt, Tls | Tes),
            Self::ReferenzLeistung | Self::ReferenzArbeit => zrt == Tes,
        }
    }

    /// The unit of the Marktlokation's quantity.
    #[must_use]
    pub fn einheit(self) -> Bezugseinheit {
        match self {
            Self::Profilschar => Bezugseinheit::Kwhk,
            Self::ReferenzLeistung => Bezugseinheit::Kw,
            Self::Synthetisch | Self::Analytisch | Self::AnhangD | Self::ReferenzArbeit => {
                Bezugseinheit::Kwh
            }
        }
    }

    /// What the profile's values are divided by. `jahressumme` is the sum over
    /// the whole calendar year, which only the synthetic procedure reads.
    ///
    /// # Errors
    ///
    /// The synthetic procedure without a complete year, or with one that is not
    /// normalised.
    pub fn divisor(self, jahressumme: Option<Decimal>) -> Result<Decimal, NormierungError> {
        match self {
            Self::Synthetisch => {
                let summe = jahressumme.ok_or(NormierungError::JahrUnvollstaendig)?;
                if JAHRESSUMME.contains(&summe) {
                    Ok(summe)
                } else {
                    Err(NormierungError::NichtNormiert { summe })
                }
            }
            Self::Profilschar => Ok(dec!(300)),
            Self::Analytisch | Self::AnhangD | Self::ReferenzLeistung | Self::ReferenzArbeit => {
                Ok(dec!(1_000_000))
            }
        }
    }
}

/// „Somit muss die Jahresmenge der normierten ¼ h- SLP/SEPZeitreihe zwischen
/// 990.000 kWh und 1.010.000 kWh liegen“ (Kap. 6.1, S. 59).
const JAHRESSUMME: std::ops::RangeInclusive<Decimal> = dec!(990_000)..=dec!(1_010_000);

/// Why a profile cannot be divided.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum NormierungError {
    /// Months of the calendar year are missing.
    #[error(
        "a synthetic profile is divided by the sum of its whole calendar year, of which months \
         are missing"
    )]
    JahrUnvollstaendig,
    /// The year is outside the tolerance.
    #[error(
        "the profile's year sums to {summe} kWh, outside 990 000 to 1 010 000 kWh (BK6-24-174 \
         Anlage 3 Kap. 6.1)"
    )]
    NichtNormiert {
        /// The sum.
        summe: Decimal,
    },
}

/// Quarter-hours of the calendar month `monat` lies in, on the German calendar.
#[must_use]
pub fn viertelstunden(monat: Date) -> usize {
    let (von, bis) = monatsgrenzen(monat);
    usize::try_from((bis - von).whole_minutes() / 15).unwrap_or(0)
}

/// Split `werte`, which begin with the month of `ab`, into whole months.
///
/// # Errors
///
/// The number of values if they do not end with a month: „Die normierten
/// Profile sind immer für vollständige Kalendermonate zu bilden“ (Kap. 6.1,
/// S. 58).
pub fn in_monate(ab: Date, werte: &[Decimal]) -> Result<Vec<(Date, &[Decimal])>, usize> {
    let mut monat = ab.replace_day(1).unwrap_or(ab);
    let mut rest = werte;
    let mut out = Vec::new();
    while !rest.is_empty() {
        let n = viertelstunden(monat);
        let Some((kopf, uebrig)) = rest.split_at_checked(n).filter(|_| n > 0) else {
            return Err(werte.len());
        };
        out.push((monat, kopf));
        rest = uebrig;
        monat = naechster_monat(monat);
    }
    if out.is_empty() { Err(0) } else { Ok(out) }
}

fn naechster_monat(erster: Date) -> Date {
    let ende = time::util::days_in_month(erster.month(), erster.year());
    erster
        .replace_day(ende)
        .ok()
        .and_then(Date::next_day)
        .unwrap_or(erster)
}

fn monatsgrenzen(monat: Date) -> (time::OffsetDateTime, time::OffsetDateTime) {
    let erster = monat.replace_day(1).unwrap_or(monat);
    (
        mako_fristen::berlin_midnight(erster),
        mako_fristen::berlin_midnight(naechster_monat(erster)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::date;

    /// The divisor of the wrong procedure scales a customer group's whole
    /// balance by a constant the BKV cannot tell from consumption.
    #[test]
    fn each_procedure_has_its_own_divisor_and_unit() {
        let summe = Some(dec!(1_002_000));
        for (n, divisor, einheit) in [
            (Normierung::Synthetisch, dec!(1_002_000), "KWH"),
            (Normierung::Analytisch, dec!(1_000_000), "KWH"),
            (Normierung::Profilschar, dec!(300), "KWHK"),
            (Normierung::AnhangD, dec!(1_000_000), "KWH"),
            (Normierung::ReferenzLeistung, dec!(1_000_000), "KW"),
            (Normierung::ReferenzArbeit, dec!(1_000_000), "KWH"),
        ] {
            assert_eq!(n.divisor(summe), Ok(divisor), "{n:?}");
            assert_eq!(n.einheit().as_str(), einheit, "{n:?}");
            assert_eq!(Normierung::from_name(n.as_str()), Some(n));
            assert_eq!(serde_json::to_value(n).unwrap(), n.as_str());
        }
    }

    /// A year that is short or not normalised yields no divisor: any
    /// substitute over- or understates every Marktlokation of the profile.
    #[test]
    fn a_synthetic_profile_needs_its_normalised_year() {
        let d = |s| Normierung::Synthetisch.divisor(s);
        assert_eq!(d(None), Err(NormierungError::JahrUnvollstaendig));
        assert!(d(Some(dec!(990_000))).is_ok() && d(Some(dec!(1_010_000))).is_ok());
        assert!(d(Some(dec!(989_999.999))).is_err());
        assert!(d(Some(dec!(1_010_000.001))).is_err());
        assert!(Normierung::Analytisch.divisor(None).is_ok());
    }

    #[test]
    fn a_metered_series_has_no_profile() {
        for zrt in MaloZeitreihentyp::ALL {
            assert_eq!(
                Normierung::ALL.into_iter().any(|n| n.gilt_fuer(zrt)),
                zrt.ist_profilbasiert(),
                "{zrt}"
            );
        }
        // „SEP und TEP werden auch im analytischen Verfahren immer synthetisch“.
        assert!(!Normierung::Analytisch.gilt_fuer(MaloZeitreihentyp::Ses));
    }

    /// March and October carry the clock change, so a year splits at the
    /// right quarter-hour only on the German calendar.
    #[test]
    fn a_year_splits_into_its_months() {
        assert_eq!(viertelstunden(date!(2027 - 03 - 01)), 31 * 96 - 4);
        assert_eq!(viertelstunden(date!(2027 - 10 - 01)), 31 * 96 + 4);
        let jahr = vec![Decimal::ONE; 365 * 96];
        let monate = in_monate(date!(2027 - 01 - 01), &jahr).unwrap();
        assert_eq!(monate.len(), 12);
        assert_eq!(monate[11].0, date!(2027 - 12 - 01));
        assert_eq!(
            in_monate(date!(2027 - 01 - 01), &jahr[1..]),
            Err(365 * 96 - 1)
        );
        assert_eq!(in_monate(date!(2027 - 01 - 01), &[]), Err(0));
    }
}
