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
    satz(year).map(|rate| rate.value)
}

/// The provision the ordinary rate of a calendar year rests on, as an invoice
/// line cites it.
#[must_use]
pub fn stromsteuer_rechtsgrundlage(year: i32) -> &'static str {
    satz(year).map_or("§ 3 StromStG", |rate| rate.law)
}

fn satz(year: i32) -> Option<abgaben::Rate> {
    abgaben::electricity_tax(year, abgaben::ElectricityUse::Ordinary).ok()
}
