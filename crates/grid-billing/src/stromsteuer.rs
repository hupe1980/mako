//! The Stromsteuer of a calendar year, from `abgaben`.
//!
//! It is read here, in the lowest crate of the billing stack, because two
//! crates need it: `energy-billing` bills it on a retail invoice, and
//! `eeg-billing` caps a § 53c EEG 2023 reduction at it.

use rust_decimal::Decimal;

/// The ordinary Stromsteuer (ct/kWh) of a calendar year.
///
/// The rate is not constant: 2,05 ct/kWh under § 3 StromStG, 0,1 ct/kWh in 2027
/// under § 16 Abs. 2 StromStG. `None` before 2003, when the rate still climbed
/// through the Ökosteuer stages, and for a year whose law has not been read;
/// the caller refuses the period rather than use another year's rate.
///
/// ```rust
/// use grid_billing::stromsteuer::stromsteuer_for_year;
/// use rust_decimal::dec;
/// assert_eq!(stromsteuer_for_year(2002), None);
/// assert_eq!(stromsteuer_for_year(2020), Some(dec!(2.05)));
/// assert_eq!(stromsteuer_for_year(2026), Some(dec!(2.05)));
/// assert_eq!(stromsteuer_for_year(2027), Some(dec!(0.1)));
/// assert_eq!(stromsteuer_for_year(2028), None);
/// ```
#[must_use]
pub fn stromsteuer_for_year(year: i32) -> Option<Decimal> {
    if VOR_ABGABEN.contains(&year) {
        return Some(REGELSATZ_SEIT_2003);
    }
    satz(year).map(|rate| rate.value)
}

/// The years before `abgaben`'s series begins (2021) on the § 3 StromStG rate
/// of 20,50 EUR/MWh, in force since 01.01.2003 (BGBl. I 2002 S. 4602).
const VOR_ABGABEN: std::ops::RangeInclusive<i32> = 2003..=2020;
const REGELSATZ_SEIT_2003: Decimal = rust_decimal::dec!(2.05);

/// The provision the ordinary rate of a calendar year rests on, as an invoice
/// line cites it.
#[must_use]
pub fn stromsteuer_rechtsgrundlage(year: i32) -> &'static str {
    if VOR_ABGABEN.contains(&year) {
        return "§ 3 StromStG";
    }
    satz(year).map_or("§ 3 StromStG", |rate| rate.law)
}

fn satz(year: i32) -> Option<abgaben::Rate> {
    abgaben::electricity_tax(year, abgaben::ElectricityUse::Ordinary).ok()
}
