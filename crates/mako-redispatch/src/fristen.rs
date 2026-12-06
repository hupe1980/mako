//! EDI@Energy acknowledgement and master-data deadlines, and operator-configured windows.

use time::Duration;

// ── Sourced ──────────────────────────────────────────────────────────────────

/// **Sourced.** „unverzüglich, jedoch spätestens 3 Minuten nach Erhalt der
/// Übertragungsdatei" — `AcknowledgementDocument` FB 1.0g, Abschnitt „Fristen zur
/// Übermittlung der `AcknowledgementDocument`-Nachricht".
///
/// The clock runs from receipt of the **Übertragungsdatei**, and exactly one
/// `AcknowledgementDocument` answers each one.
pub const ACK_FRIST: Duration = Duration::minutes(3);

/// **Sourced.** A Stammdatum's `gueltig_ab` must lie at least this many
/// Werktage in the future, counted from receipt — `Stammdaten` AWT 1.4b Fußnote 27.
pub const STAMMDATEN_GUELTIG_AB_MIN_WERKTAGE: u32 = 5;

/// **Sourced.** The longer variant of the same rule, for the `Stammdaten` the AWT
/// marks with Fußnote 33.
pub const STAMMDATEN_GUELTIG_AB_MIN_WERKTAGE_LANG: u32 = 10;

/// **Sourced.** „Das `Gueltig_ab` darf maximal zwei Jahre nach dem Wert aus
/// Erstellungszeitpunkt liegen" — `Stammdaten` AWT 1.4b Fußnoten 31 und 32.
pub const STAMMDATEN_GUELTIG_AB_MAX_JAHRE: i32 = 2;
// ── Acknowledgement protocol ────────────────────────────────────────────────

/// The four protocol rules that come with the `AcknowledgementDocument`, all from
/// the FB 1.0g section „Grundsätze bei der Syntaxprüfung und der Rückmeldung des
/// Ergebnisses über das `AcknowledgementDocument`".
///
/// They are stated as constants rather than prose because each one is a branch
/// an implementation either has or silently does not:
///
/// 1. **Exactly one ACK per Übertragungsdatei** — „Auf jede eingegangene
///    Übertragungsdatei ist immer genau eine `AcknowledgementDocument`-Nachricht
///    … zu senden", and it either confirms or rejects the file **as a whole**.
/// 2. **No ACK means not processed** — „Eine nicht empfangene
///    `AcknowledgementDocument`-Nachricht bedeutet, dass die Ursprungsnachricht
///    beim Empfänger nicht bearbeitet wird." Silence is a negative answer, so a
///    sender that treats a missing ACK as success loses the message.
/// 3. **Never acknowledge an acknowledgement** — „Auf eine erhaltene
///    `AcknowledgementDocument`-Nachricht ist keine
///    `AcknowledgementDocument`-Nachricht zu senden."
/// 4. **A late ACK does not breach the business Frist** — „Syntaxfehler-
///    meldungen, welche außerhalb der Frist beim Absender der Übertragungsdatei
///    eingehen, dürfen nicht zu einer Fristverletzung des eigentlichen
///    Geschäftsvorfalles führen." The transport clock and the process clock are
///    separate; a slow ACK must not fail the Geschäftsvorfall it carried.
pub mod ack_regeln {
    /// Exactly one `AcknowledgementDocument` answers each Übertragungsdatei.
    pub const EINE_ACK_JE_UEBERTRAGUNGSDATEI: bool = true;

    /// A missing `AcknowledgementDocument` means the message was **not**
    /// processed by the receiver.
    pub const FEHLENDE_ACK_BEDEUTET_NICHT_BEARBEITET: bool = true;

    /// An `AcknowledgementDocument` is never itself acknowledged.
    pub const ACK_WIRD_NICHT_QUITTIERT: bool = true;

    /// A late `AcknowledgementDocument` must not cause a Fristverletzung of the
    /// Geschäftsvorfall it carried.
    pub const VERSPAETETE_ACK_BRICHT_KEINE_GESCHAEFTSFRIST: bool = true;
}

/// Outcome the `AcknowledgementDocument` reports (FB 1.0g, „ACK / Aussage /
/// Bedeutung").
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AckErgebnis {
    /// `A01` — Anerkennungsmeldung; the receiver will process the message.
    Positiv,
    /// `A02` + `Z12` — the XSD did not validate: a syntax error. Not processed.
    SyntaxfehlerXsd,
    /// `A02` + one of `Z13`–`Z18` — syntactically valid but not processable
    /// (wrong format version, Meldezeitraum out of range, missing element per a
    /// dependency, …). Not processed.
    NichtVerarbeitbar,
}

impl AckErgebnis {
    /// Whether the receiver will process the message.
    #[must_use]
    pub fn wird_verarbeitet(self) -> bool {
        self == Self::Positiv
    }

    /// The `ReasonCode` the `AcknowledgementDocument` carries.
    ///
    /// Both negative outcomes ride `A02 Message fully rejected`; they differ in
    /// the accompanying code, which the caller supplies from the AWT.
    #[must_use]
    pub fn reason_code(self) -> &'static str {
        match self {
            Self::Positiv => "A01",
            Self::SyntaxfehlerXsd | Self::NichtVerarbeitbar => "A02",
        }
    }
}

// ── Betreiberfristen ────────────────────────────────────────────────────────

/// Deadlines that have **no published source** under the current regime.
///
/// BK6-20-059 Tenorziffer 1, BK6-20-060 and BK6-20-061 are repealed
/// (BK6-23-241 Tenorziffern 1, 3, 4), and their replacements — the bundesweit
/// einheitliche Prozessbeschreibungen of Tenorziffer 7 — are not published yet.
/// These windows are therefore the operator's own, and a deployment must be
/// able to state them rather than inherit a number from a decision that no
/// longer exists.
///
/// [`Betreiberfristen::historisch`] returns the BK6-20-05x figures as a
/// starting point, clearly labelled as historical rather than binding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Betreiberfristen {
    /// Window in which the anweisende Netzbetreiber expects an ACR/AAR to an
    /// `ActivationDocument` (ACO).
    ///
    /// Historically five minutes (BK6-20-060, repealed). Whatever the value, it
    /// is a real-time constraint: the scheduler that watches it must tick well
    /// inside the window.
    pub aktivierung_antwort: Duration,

    /// The point before a Maßnahme's validity at which the Planwertmodell
    /// Vorab-Information goes out.
    ///
    /// `BilAReM` Kap. 6.3.1 requires the Abrufprozesse to *define* one but names
    /// no figure — unlike the Prognosemodell, where
    /// [`bilarem::deadlines::FORECAST_PRE_INFORMATION`] is stated.
    pub vorabinformation_planwertmodell: Duration,

    /// Day of the following month by which the `Kostenblatt` is submitted.
    ///
    /// Historically the 15th (BK6-20-061, repealed).
    pub kostenblatt_stichtag: u8,

    /// Werktage in which a VNB forwards received `Stammdaten` to the upstream ÜNB.
    ///
    /// Historically one Werktag (BK6-20-060, repealed). `BilAReM` Kap. 6.2.1.1
    /// keeps the *obligation* — the responsible party sends a changed value
    /// „unverzüglich nach Bekanntwerden" — but attaches no countable window.
    pub stammdaten_weiterleitung_werktage: u32,
}

impl Betreiberfristen {
    /// The BK6-20-05x figures, as a documented starting point.
    ///
    /// These are **not** binding: the decisions that set them are repealed. They
    /// are what the market ran on until 30.06.2026 and are therefore the least
    /// surprising default, but a deployment should replace them with the values
    /// from its own Prozessbeschreibung.
    #[must_use]
    pub const fn historisch() -> Self {
        Self {
            aktivierung_antwort: Duration::minutes(5),
            vorabinformation_planwertmodell: Duration::minutes(30),
            kostenblatt_stichtag: 15,
            stammdaten_weiterleitung_werktage: 1,
        }
    }

    /// Whether every window is positive and the `Kostenblatt` day is a real day
    /// of the month.
    ///
    /// # Errors
    ///
    /// A message naming the field that is out of range.
    pub fn validate(self) -> Result<(), String> {
        if !self.aktivierung_antwort.is_positive() {
            return Err("aktivierung_antwort muss positiv sein".to_owned());
        }
        if !self.vorabinformation_planwertmodell.is_positive() {
            return Err("vorabinformation_planwertmodell muss positiv sein".to_owned());
        }
        if !(1..=28).contains(&self.kostenblatt_stichtag) {
            return Err(format!(
                "kostenblatt_stichtag {} liegt außerhalb von 1..=28 — ein späterer Tag \
                 existiert im Februar nicht",
                self.kostenblatt_stichtag
            ));
        }
        if self.stammdaten_weiterleitung_werktage == 0 {
            return Err("stammdaten_weiterleitung_werktage muss mindestens 1 sein".to_owned());
        }
        Ok(())
    }
}

impl Default for Betreiberfristen {
    fn default() -> Self {
        Self::historisch()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ack_frist_is_three_minutes() {
        // AcknowledgementDocument FB 1.0g. Six hours was never published; it
        // came from a section of BK6-20-059 that no longer applies.
        assert_eq!(ACK_FRIST, Duration::minutes(3));
        assert!(ACK_FRIST < Duration::hours(6));
    }

    #[test]
    fn a_positive_ack_is_the_only_one_that_processes() {
        assert!(AckErgebnis::Positiv.wird_verarbeitet());
        assert_eq!(AckErgebnis::Positiv.reason_code(), "A01");
        for e in [AckErgebnis::SyntaxfehlerXsd, AckErgebnis::NichtVerarbeitbar] {
            assert!(!e.wird_verarbeitet());
            assert_eq!(e.reason_code(), "A02", "both negatives ride A02");
        }
    }

    #[test]
    fn the_historical_defaults_are_the_bk6_20_05x_figures() {
        let f = Betreiberfristen::historisch();
        assert_eq!(f.aktivierung_antwort, Duration::minutes(5));
        assert_eq!(f.kostenblatt_stichtag, 15);
        assert_eq!(f.stammdaten_weiterleitung_werktage, 1);
        f.validate().expect("the historical figures are in range");
    }

    #[test]
    fn a_kostenblatt_stichtag_that_february_does_not_have_is_refused() {
        let mut f = Betreiberfristen::historisch();
        f.kostenblatt_stichtag = 30;
        assert!(f.validate().is_err());
        f.kostenblatt_stichtag = 0;
        assert!(f.validate().is_err());
        f.kostenblatt_stichtag = 28;
        assert!(f.validate().is_ok());
    }

    #[test]
    fn a_non_positive_window_is_refused() {
        let mut f = Betreiberfristen::historisch();
        f.aktivierung_antwort = Duration::ZERO;
        assert!(f.validate().is_err());
        let mut f = Betreiberfristen::historisch();
        f.stammdaten_weiterleitung_werktage = 0;
        assert!(f.validate().is_err());
    }
}
