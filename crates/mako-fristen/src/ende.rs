//! The two spellings of the day something ends.
//!
//! A supply to 31.12. ends at 01.01. 0 Uhr (Gas: the Gastag's 06:00). A market
//! message names the **day that instant begins**: Allgemeine Festlegungen V6.1d
//! Kap. 3 (S. 28–29) admits only the Tagesbeginn as a prozessuale Zeitangabe,
//! so a `DTM+93` „Ende zum" for that supply is 01.01. A contract, an invoice
//! and a validity column name the **last day it holds**, 31.12.
//!
//! Both are a `Date`, and passing one for the other is off by one day: read as
//! a last day, the wire date supplies a day too long; sent as it stands, the
//! last day ends supply a day early. [`EndeZum`] and [`LetzterTag`] are the two
//! meanings, and each converts into the other in one place.

use core::fmt;

use time::Date;

/// The day an end takes effect — the first day it no longer holds. What a
/// `DTM+93`, a makod command and a makod event carry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct EndeZum(Date);

/// The last day something holds. What a contract and a validity column carry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LetzterTag(Date);

impl EndeZum {
    /// Reads a date a market message, a makod command or a makod event stated.
    #[must_use]
    pub const fn new(tag: Date) -> Self {
        Self(tag)
    }

    /// The day it names.
    #[must_use]
    pub const fn tag(self) -> Date {
        self.0
    }

    /// The last day before it; `None` before the calendar's first day.
    #[must_use]
    pub const fn letzter_tag(self) -> Option<LetzterTag> {
        match self.0.previous_day() {
            Some(tag) => Some(LetzterTag(tag)),
            None => None,
        }
    }
}

impl LetzterTag {
    /// Reads a date a contract or a validity column stated.
    #[must_use]
    pub const fn new(tag: Date) -> Self {
        Self(tag)
    }

    /// The day it names.
    #[must_use]
    pub const fn tag(self) -> Date {
        self.0
    }

    /// The day the end takes effect; `None` past the calendar's last day.
    #[must_use]
    pub const fn ende_zum(self) -> Option<EndeZum> {
        match self.0.next_day() {
            Some(tag) => Some(EndeZum(tag)),
            None => None,
        }
    }
}

impl fmt::Display for EndeZum {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl fmt::Display for LetzterTag {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

#[cfg(test)]
mod tests {
    use time::macros::date;

    use super::*;

    /// A supply to 31.12. ends „zum" 01.01.; read back, it is 31.12. again.
    #[test]
    fn a_year_end_supply_ends_zum_new_year() {
        let letzter = LetzterTag::new(date!(2026 - 12 - 31));
        let zum = letzter.ende_zum().expect("in range");
        assert_eq!(zum.tag(), date!(2027 - 01 - 01));
        assert_eq!(zum.letzter_tag(), Some(letzter));
    }

    #[test]
    fn the_calendar_edges_have_no_other_spelling() {
        assert_eq!(LetzterTag::new(Date::MAX).ende_zum(), None);
        assert_eq!(EndeZum::new(Date::MIN).letzter_tag(), None);
    }
}
