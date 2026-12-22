//! Aufbewahrungsfristen: how long a business record is kept, and from which
//! Berlin date on a record is past it.
//!
//! § 147 Abs. 3 Satz 1 AO keeps the Bücher and Aufzeichnungen of Abs. 1 Nr. 1
//! and Nr. 4a ten years, the Buchungsbelege of Nr. 4 eight years, and the rest —
//! the received and sent Handels- oder Geschäftsbriefe of Nr. 2 and Nr. 3, the
//! sonstigen Unterlagen of Nr. 5 — six years. § 257 Abs. 1, 4 HGB makes the same
//! split, and § 14b Abs. 1 UStG keeps an invoice copy eight years. The period
//! „beginnt mit dem Schluss des Kalenderjahrs", in which the record was
//! entered, created, received or sent (§ 147 Abs. 4 AO, § 257 Abs. 5 HGB), so it
//! ends on a 31.12. and a record started on 01.01. and one started on 31.12. of
//! the same year expire together.
//!
//! The operator may keep a record longer, never shorter: the extra years are
//! unsigned and are added to the class's floor.

use time::{Date, Month};

/// The § 147 Abs. 3 Satz 1 AO class of a record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Klasse {
    /// Bücher und Aufzeichnungen (§ 147 Abs. 1 Nr. 1, Nr. 4a AO) — ten years.
    Buch,
    /// Buchungsbelege (§ 147 Abs. 1 Nr. 4 AO), an invoice copy (§ 14b Abs. 1
    /// UStG) — eight years.
    Buchungsbeleg,
    /// Handels- oder Geschäftsbriefe (§ 147 Abs. 1 Nr. 2, 3 AO) and sonstige
    /// Unterlagen (Nr. 5) — six years.
    Geschaeftsbrief,
}

impl Klasse {
    /// The statutory floor in years.
    #[must_use]
    pub const fn jahre(self) -> u16 {
        match self {
            Self::Buch => 10,
            Self::Buchungsbeleg => 8,
            Self::Geschaeftsbrief => 6,
        }
    }

    /// The primary source of the floor.
    #[must_use]
    pub const fn quelle(self) -> &'static str {
        match self {
            Self::Buch => "§ 147 Abs. 1 Nr. 1, Abs. 3 Satz 1 AO; § 257 Abs. 1 Nr. 1, Abs. 4 HGB",
            Self::Buchungsbeleg => {
                "§ 147 Abs. 1 Nr. 4, Abs. 3 Satz 1 AO; § 14b Abs. 1 UStG; § 257 Abs. 1 Nr. 4, Abs. 4 HGB"
            }
            Self::Geschaeftsbrief => {
                "§ 147 Abs. 1 Nr. 2, 3, 5, Abs. 3 Satz 1 AO; § 257 Abs. 1 Nr. 2, 3, Abs. 4 HGB"
            }
        }
    }
}

/// The last day a record started on `beginn` is kept: 31.12. of the year
/// `jahre(klasse) + zusatz_jahre` after the year of `beginn`.
///
/// `beginn` is the Berlin calendar date of the entry, creation, receipt or
/// dispatch — [`crate::berlin_date`] of the stored instant.
///
/// # Panics
///
/// Never for a `beginn` this platform stores; a year past `time`'s range
/// (9999) saturates to its last day.
#[must_use]
pub fn ablauf(beginn: Date, klasse: Klasse, zusatz_jahre: u16) -> Date {
    let jahr = beginn.year() + i32::from(klasse.jahre()) + i32::from(zusatz_jahre);
    Date::from_calendar_date(jahr, Month::December, 31).unwrap_or(Date::MAX)
}

/// The earliest start date still kept on `heute`: a record started before it
/// is past [`ablauf`], a record started on or after it is not.
///
/// A sweep deletes the rows whose start instant lies before
/// [`crate::berlin_midnight`] of this date.
#[must_use]
pub fn behalten_ab(heute: Date, klasse: Klasse, zusatz_jahre: u16) -> Date {
    let jahr = heute.year() - i32::from(klasse.jahre()) - i32::from(zusatz_jahre);
    Date::from_calendar_date(jahr, Month::January, 1).unwrap_or(Date::MIN)
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::date;

    #[test]
    fn the_period_ends_on_the_31_12_of_the_last_year() {
        assert_eq!(
            ablauf(date!(2018 - 03 - 15), Klasse::Buchungsbeleg, 0),
            date!(2026 - 12 - 31)
        );
        assert_eq!(
            ablauf(date!(2018 - 01 - 01), Klasse::Buch, 0),
            date!(2028 - 12 - 31)
        );
        assert_eq!(
            ablauf(date!(2018 - 12 - 31), Klasse::Geschaeftsbrief, 2),
            date!(2026 - 12 - 31)
        );
    }

    /// A record from 2020 in a six-year class is kept through 31.12.2026 and is
    /// past its period on 01.01.2027 — and one from 31.12.2020 with it.
    #[test]
    fn a_record_is_kept_through_the_year_end_and_expires_on_the_first_of_january() {
        let k = Klasse::Geschaeftsbrief;
        for beginn in [date!(2020 - 01 - 01), date!(2020 - 12 - 31)] {
            let silvester = date!(2026 - 12 - 31);
            let neujahr = date!(2027 - 01 - 01);
            assert!(
                beginn >= behalten_ab(silvester, k, 0),
                "kept on {silvester}"
            );
            assert!(beginn < behalten_ab(neujahr, k, 0), "expired on {neujahr}");
            assert!(ablauf(beginn, k, 0) >= silvester && ablauf(beginn, k, 0) < neujahr);
        }
        assert!(date!(2021 - 01 - 01) >= behalten_ab(date!(2027 - 01 - 01), k, 0));
    }

    /// `behalten_ab` and `ablauf` are one rule: a start date is before
    /// `behalten_ab(heute)` exactly when its `ablauf` is before `heute`.
    #[test]
    fn behalten_ab_agrees_with_ablauf() {
        let heute = [
            date!(2026 - 12 - 31),
            date!(2027 - 01 - 01),
            date!(2027 - 06 - 30),
        ];
        let beginn = [
            date!(2016 - 12 - 31),
            date!(2017 - 01 - 01),
            date!(2018 - 12 - 31),
            date!(2019 - 01 - 01),
            date!(2020 - 12 - 31),
            date!(2021 - 01 - 01),
        ];
        for k in [Klasse::Buch, Klasse::Buchungsbeleg, Klasse::Geschaeftsbrief] {
            for zusatz in [0, 1, 3] {
                for h in heute {
                    for b in beginn {
                        assert_eq!(
                            b < behalten_ab(h, k, zusatz),
                            ablauf(b, k, zusatz) < h,
                            "{k:?} +{zusatz} beginn {b} heute {h}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn extra_years_only_lengthen() {
        let b = date!(2019 - 05 - 05);
        for k in [Klasse::Buch, Klasse::Buchungsbeleg, Klasse::Geschaeftsbrief] {
            assert!(ablauf(b, k, 1) > ablauf(b, k, 0));
        }
    }
}
