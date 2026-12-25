//! The renderer's sender-role check: a message whose PID no row of the
//! Anwendungsübersicht lets our sending role send
//! ([`edi_energy::kommunikation`]) is one the counterparty's
//! Entscheidungsbaum cannot place, so it is refused before it reaches the wire.

pub(crate) use edi_energy::kommunikation::darf_senden;

/// The Prüfidentifikator of a rendered interchange, from its `RFF+Z13`.
pub(crate) fn pid_of(wire: &[u8]) -> Option<u32> {
    let text = std::str::from_utf8(wire).ok()?;
    let rest = &text[text.find("RFF+Z13:")? + "RFF+Z13:".len()..];
    let digits = rest.get(..5)?;
    digits
        .bytes()
        .all(|b| b.is_ascii_digit())
        .then(|| digits.parse().ok())
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pid_is_read_from_rff_z13() {
        assert_eq!(pid_of(b"UNH+1'BGM+E01'RFF+Z13:55001'UNT+3+1'"), Some(55001));
        assert_eq!(pid_of(b"UNH+1'BGM+E01'UNT+2+1'"), None);
        assert_eq!(pid_of(b"RFF+Z13:5500'"), None);
    }
}
