//! Numbers on the wire, read under the interchange's decimal mark.
//!
//! Allgemeine Festlegungen V6.1d Kap. 2.18 (S. 22) binds the decimal mark of
//! every EDIFACT number to the one the interchange's `UNA` defines. ISO 9735
//! lets a receiver accept either mark per value; a BDEW receiver reads the
//! declared one and refuses the other, because a sender who writes `1,5` under
//! `UNA:+.? '` has written something its own interchange says is no number.

use std::borrow::Cow;

/// The decimal mark the `UNA` at the head of `input` declares: `,` when its
/// position 3 is a comma, `.` otherwise — and `.` when there is no `UNA`.
///
/// A byte order mark and leading whitespace are skipped, as the tokenizer
/// skips them.
///
/// ```
/// use edi_energy::una_decimal_mark;
///
/// assert_eq!(una_decimal_mark(b"UNA:+,? 'UNB+UNOC:3'"), ',');
/// assert_eq!(una_decimal_mark(b"UNA:+.? 'UNB+UNOC:3'"), '.');
/// assert_eq!(una_decimal_mark(b"UNB+UNOC:3'"), '.');
/// ```
#[must_use]
pub fn una_decimal_mark(input: &[u8]) -> char {
    let input = input.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(input);
    let start = input
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .unwrap_or(input.len());
    match &input[start..] {
        [b'U', b'N', b'A', _, _, b',', ..] => ',',
        _ => '.',
    }
}

/// BDEW Allgemeine Festlegungen 6.1d, ch. 2.18, pp. 22–23, and UN/EDIFACT syntax rule 10.1.
pub(crate) fn is_wire_decimal(value: &str, mark: char) -> bool {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let unsigned = value.strip_prefix('-').unwrap_or(value);
    matches!(mark, '.' | ',')
        && match unsigned.split_once(mark) {
            Some((integer, fraction)) => digits(integer) && digits(fraction),
            None => digits(unsigned),
        }
}

/// Normalize a signed or unsigned EDIFACT decimal to point notation.
///
/// Returns `None` for invalid syntax or a mark other than point or comma.
///
/// ```
/// use edi_energy::wire_decimal;
///
/// assert_eq!(wire_decimal("1.5", '.').as_deref(), Some("1.5"));
/// assert_eq!(wire_decimal("1,5", ',').as_deref(), Some("1.5"));
/// assert_eq!(wire_decimal("1,5", '.'), None);
/// assert_eq!(wire_decimal("1.5", ','), None);
/// ```
#[must_use]
pub fn wire_decimal(value: &str, mark: char) -> Option<Cow<'_, str>> {
    if !is_wire_decimal(value, mark) {
        return None;
    }
    Some(if mark == ',' && value.contains(',') {
        Cow::Owned(value.replace(',', "."))
    } else {
        Cow::Borrowed(value)
    })
}
