//! The answers a Netzbetreiber owes on a **Netzanschlussbegehren**, and by when.
//!
//! No market message is involved: the Begehren reaches the Netzbetreiber
//! through its web portal, and the windows are statutory ones in weeks and
//! months rather than in Werktage.
//!
//! # Sources
//!
//! - § 17d EnWG (BGBl. 2026 I Nr. 425, S. 5–6), in force from 01.01.2027:
//!   Abs. 1 the Statusinformation, Abs. 3 the Eingangsbestätigung and the
//!   Nachforderung of missing documents. Abs. 4 leaves the EEG and the KWKG
//!   untouched, so both clocks run side by side.
//! - § 8 Abs. 5, 6, 6a and 7 EEG: the Zeitplan and the result of the
//!   Netzverträglichkeitsprüfung. § 3 Abs. 1 Satz 2 KWKG applies § 8 EEG to a
//!   hocheffiziente KWK-Anlage.
//! - § 8b EEG: the Mitteilung des Einspeiseortes.
//! - §§ 187 Abs. 1, 188 Abs. 2 and 3 BGB: the day of the event does not count,
//!   and a window in weeks or months ends on the day that matches it.
//!
//! A due date falling on a Saturday, Sunday or holiday is returned as it is.
//! § 193 BGB would allow the next Werktag; the earlier date is never late.

use time::{Date, Duration};

use crate::add_months;

/// The first Eingang § 17d EnWG governs.
pub const ENWG_17D_AB: Date = time::macros::date!(2027 - 01 - 01);

/// The first Eingang § 8 Abs. 7 EEG governs. An earlier Begehren falls under
/// one of the § 100 EEG transitional Fassungen, which [`pflichten`] refuses.
pub const EEG_8_ABS_7_AB: Date = time::macros::date!(2025 - 01 - 01);

/// Which rules a Begehren falls under.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Klasse {
    /// § 8 Abs. 1 Satz 2 EEG: at most 30 kW in total on a Grundstück that
    /// already has a Netzanschluss.
    KleineAnlage,
    /// § 8 Abs. 6a EEG: solar above 30 kW and up to 100 kW in total on such a
    /// Grundstück, within the capacity of the existing connection.
    SolarBis100Kw,
    /// Any other Anlage § 8 EEG governs.
    Anlage,
    /// A connection § 8 EEG does not govern: a Letztverbraucher, a
    /// Ladeeinrichtung, a storage system.
    OhneEeg,
}

impl Klasse {
    /// The wire and storage spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::KleineAnlage => "kleine_anlage",
            Self::SolarBis100Kw => "solar_bis_100_kw",
            Self::Anlage => "anlage",
            Self::OhneEeg => "ohne_eeg",
        }
    }
}

/// One answer the Netzbetreiber owes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum PflichtArt {
    /// The confirmation that the Begehren arrived.
    Eingangsbestaetigung,
    /// The request for documents still missing.
    Nachforderung,
    /// The genaue Zeitplan for working on the Begehren.
    Zeitplan,
    /// The information on status and further processing, repeated until the
    /// result is sent.
    Statusinformation,
    /// The result: for an EEG Anlage that of the Netzverträglichkeitsprüfung.
    Ergebnis,
    /// The Bezeichnungen of the place of Messung, Entnahme and Einspeisung.
    Einspeiseort,
}

impl PflichtArt {
    /// Every variant.
    pub const ALL: [Self; 6] = [
        Self::Eingangsbestaetigung,
        Self::Nachforderung,
        Self::Zeitplan,
        Self::Statusinformation,
        Self::Ergebnis,
        Self::Einspeiseort,
    ];

    /// The wire and storage spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Eingangsbestaetigung => "eingangsbestaetigung",
            Self::Nachforderung => "nachforderung",
            Self::Zeitplan => "zeitplan",
            Self::Statusinformation => "statusinformation",
            Self::Ergebnis => "ergebnis",
            Self::Einspeiseort => "einspeiseort",
        }
    }

    /// Where the duty is written.
    #[must_use]
    pub const fn grundlage(self, klasse: Klasse) -> &'static str {
        match self {
            Self::Eingangsbestaetigung => "§ 17d Abs. 3 Satz 1 EnWG",
            Self::Nachforderung => "§ 17d Abs. 3 Satz 2 EnWG",
            Self::Zeitplan => "§ 8 Abs. 5 Satz 1 EEG",
            Self::Statusinformation => "§ 17d Abs. 1 EnWG",
            Self::Ergebnis => match klasse {
                Klasse::KleineAnlage => "§ 8 Abs. 7 Satz 4 EEG",
                Klasse::SolarBis100Kw | Klasse::Anlage => "§ 8 Abs. 6 Satz 1 EEG",
                Klasse::OhneEeg => "§ 17 Abs. 1, § 18 Abs. 1 EnWG",
            },
            Self::Einspeiseort => "§ 8b EEG",
        }
    }

    /// What the Anschlussbegehrende may do once this answer is late.
    ///
    /// § 8 Abs. 7 Satz 6 with Abs. 6 Sätze 2 and 3 EEG for a small Anlage;
    /// Abs. 6a refers to Abs. 6 Satz 3 alone.
    #[must_use]
    pub const fn folge_bei_versaeumnis(self, klasse: Klasse) -> &'static [&'static str] {
        match (self, klasse) {
            (Self::Ergebnis, Klasse::KleineAnlage) => &[
                "anschluss_ohne_anwesenheit_des_nb",
                "anschluss_am_bestehenden_verknuepfungspunkt",
            ],
            (Self::Ergebnis, Klasse::SolarBis100Kw) => {
                &["anschluss_am_bestehenden_verknuepfungspunkt"]
            }
            _ => &[],
        }
    }
}

/// When an answer is due.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Faelligkeit {
    /// By the end of this day.
    Am(Date),
    /// „unverzüglich": the statute names no last day.
    Unverzueglich,
    /// The window starts when the required information has arrived.
    WartetAufInformationen,
    /// The statute quantifies nothing.
    OhneFrist,
}

/// One owed answer with its due date.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pflicht {
    /// Which answer.
    pub art: PflichtArt,
    /// When it is due.
    pub faelligkeit: Faelligkeit,
}

/// The dates of a Begehren that start a window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stand {
    /// Which rules apply.
    pub klasse: Klasse,
    /// The day the Begehren arrived.
    pub eingang_am: Date,
    /// The day the required information was complete.
    pub informationen_vollstaendig_am: Option<Date>,
    /// The day documents were found missing.
    pub unterlagen_fehlen_seit: Option<Date>,
    /// The day the Verknüpfungspunkt was fixed.
    pub verknuepfungspunkt_am: Option<Date>,
}

/// Why no window can be stated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unberechenbar {
    /// The Eingang selects a transitional Fassung of § 8 EEG (§ 100 Abs. 14,
    /// 22 and 31 EEG) this table does not hold.
    Uebergangsfassung,
    /// The date arithmetic leaves the calendar.
    AusserhalbDesKalenders,
}

impl std::fmt::Display for Unberechenbar {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Uebergangsfassung => {
                "an Anlage requested before 01.01.2025 falls under a transitional \
                 version of § 8 EEG (§ 100 Abs. 14, 22, 31 EEG)"
            }
            Self::AusserhalbDesKalenders => "the date is outside the calendar",
        })
    }
}

impl std::error::Error for Unberechenbar {}

fn wochen_nach(tag: Date, wochen: i64) -> Result<Faelligkeit, Unberechenbar> {
    tag.checked_add(Duration::weeks(wochen))
        .map(Faelligkeit::Am)
        .ok_or(Unberechenbar::AusserhalbDesKalenders)
}

fn monate_nach(tag: Date, monate: u32) -> Result<Faelligkeit, Unberechenbar> {
    add_months(tag, monate)
        .map(Faelligkeit::Am)
        .ok_or(Unberechenbar::AusserhalbDesKalenders)
}

/// Every answer owed on a Begehren in this state, with the first
/// Statusinformation; [`naechste_statusinformation`] dates the later ones.
///
/// # Errors
///
/// [`Unberechenbar`] when the Eingang selects rules this table does not hold.
#[must_use = "an unread window is a missed one"]
pub fn pflichten(stand: &Stand) -> Result<Vec<Pflicht>, Unberechenbar> {
    let eeg = stand.klasse != Klasse::OhneEeg;
    if eeg && stand.eingang_am < EEG_8_ABS_7_AB {
        return Err(Unberechenbar::Uebergangsfassung);
    }
    let mut owed = Vec::with_capacity(PflichtArt::ALL.len());
    let mut push = |art, faelligkeit| owed.push(Pflicht { art, faelligkeit });

    if stand.eingang_am >= ENWG_17D_AB {
        push(PflichtArt::Eingangsbestaetigung, Faelligkeit::Unverzueglich);
        push(
            PflichtArt::Statusinformation,
            monate_nach(stand.eingang_am, 2)?,
        );
        if stand.unterlagen_fehlen_seit.is_some() && stand.informationen_vollstaendig_am.is_none() {
            push(PflichtArt::Nachforderung, wochen_nach(stand.eingang_am, 8)?);
        }
    }
    // § 8 Abs. 7 replaces Abs. 5 for a small Anlage: its Zeitplan is Nr. 1 of
    // the result.
    if matches!(stand.klasse, Klasse::SolarBis100Kw | Klasse::Anlage) {
        push(PflichtArt::Zeitplan, Faelligkeit::Unverzueglich);
    }
    push(
        PflichtArt::Ergebnis,
        match stand.klasse {
            Klasse::KleineAnlage => monate_nach(stand.eingang_am, 1)?,
            Klasse::SolarBis100Kw | Klasse::Anlage => match stand.informationen_vollstaendig_am {
                Some(tag) => wochen_nach(tag, 8)?,
                None => Faelligkeit::WartetAufInformationen,
            },
            Klasse::OhneEeg => Faelligkeit::OhneFrist,
        },
    );
    if let (true, Some(tag)) = (eeg, stand.verknuepfungspunkt_am) {
        push(PflichtArt::Einspeiseort, wochen_nach(tag, 4)?);
    }
    Ok(owed)
}

/// The next Statusinformation after one sent on `uebermittelt_am`: „alle drei
/// Monate in aktualisierter Form" (§ 17d Abs. 1 Satz 2 EnWG).
#[must_use]
pub fn naechste_statusinformation(uebermittelt_am: Date) -> Option<Date> {
    add_months(uebermittelt_am, 3)
}

/// The numbered items a result sent on `uebermittelt_am` must carry.
///
/// § 8 Abs. 6 Satz 1 EEG lists Nr. 1–5 and, from 01.01.2027, Nr. 6: the
/// Hinweis on a kapazitätslimitiertes Netzgebiet (BGBl. 2026 I Nr. 425, S. 9).
/// § 8 Abs. 7 Satz 4 lists five of its own, with Nr. 2 owed only „auf
/// Verlangen".
#[must_use]
pub fn ergebnis_nummern(
    klasse: Klasse,
    uebermittelt_am: Date,
    netzdaten_verlangt: bool,
) -> &'static [u8] {
    match klasse {
        Klasse::KleineAnlage if netzdaten_verlangt => &[1, 2, 3, 4, 5],
        Klasse::KleineAnlage => &[1, 3, 4, 5],
        Klasse::SolarBis100Kw | Klasse::Anlage if uebermittelt_am >= ENWG_17D_AB => {
            &[1, 2, 3, 4, 5, 6]
        }
        Klasse::SolarBis100Kw | Klasse::Anlage => &[1, 2, 3, 4, 5],
        Klasse::OhneEeg => &[],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::date;

    fn stand(klasse: Klasse, eingang_am: Date) -> Stand {
        Stand {
            klasse,
            eingang_am,
            informationen_vollstaendig_am: None,
            unterlagen_fehlen_seit: None,
            verknuepfungspunkt_am: None,
        }
    }

    fn due(stand: &Stand, art: PflichtArt) -> Option<Faelligkeit> {
        pflichten(stand)
            .unwrap()
            .into_iter()
            .find(|p| p.art == art)
            .map(|p| p.faelligkeit)
    }

    #[test]
    fn a_small_anlage_is_answered_within_a_month_of_its_eingang() {
        for (eingang, faellig) in [
            (date!(2026 - 10 - 15), date!(2026 - 11 - 15)),
            // § 188 Abs. 3 BGB: a day the month lacks ends it on its last.
            (date!(2027 - 01 - 31), date!(2027 - 02 - 28)),
            (date!(2028 - 01 - 31), date!(2028 - 02 - 29)),
        ] {
            let s = stand(Klasse::KleineAnlage, eingang);
            assert_eq!(
                due(&s, PflichtArt::Ergebnis),
                Some(Faelligkeit::Am(faellig))
            );
            assert_eq!(due(&s, PflichtArt::Zeitplan), None, "Nr. 1 of the result");
        }
    }

    #[test]
    fn the_eight_weeks_start_with_the_complete_information() {
        for klasse in [Klasse::Anlage, Klasse::SolarBis100Kw] {
            let mut s = stand(klasse, date!(2026 - 09 - 01));
            assert_eq!(
                due(&s, PflichtArt::Ergebnis),
                Some(Faelligkeit::WartetAufInformationen)
            );
            assert_eq!(
                due(&s, PflichtArt::Zeitplan),
                Some(Faelligkeit::Unverzueglich)
            );
            s.informationen_vollstaendig_am = Some(date!(2026 - 10 - 15));
            assert_eq!(
                due(&s, PflichtArt::Ergebnis),
                Some(Faelligkeit::Am(date!(2026 - 12 - 10)))
            );
        }
    }

    #[test]
    fn section_17d_starts_with_an_eingang_in_2027_and_covers_every_connection() {
        for klasse in [
            Klasse::KleineAnlage,
            Klasse::SolarBis100Kw,
            Klasse::Anlage,
            Klasse::OhneEeg,
        ] {
            let before = stand(klasse, date!(2026 - 12 - 31));
            assert_eq!(due(&before, PflichtArt::Statusinformation), None);
            assert_eq!(due(&before, PflichtArt::Eingangsbestaetigung), None);

            let mut after = stand(klasse, date!(2027 - 01 - 04));
            assert_eq!(
                due(&after, PflichtArt::Statusinformation),
                Some(Faelligkeit::Am(date!(2027 - 03 - 04)))
            );
            assert_eq!(
                due(&after, PflichtArt::Eingangsbestaetigung),
                Some(Faelligkeit::Unverzueglich)
            );
            assert_eq!(due(&after, PflichtArt::Nachforderung), None);
            after.unterlagen_fehlen_seit = Some(date!(2027 - 01 - 10));
            // From the Eingang, not from the day the gap was noticed.
            assert_eq!(
                due(&after, PflichtArt::Nachforderung),
                Some(Faelligkeit::Am(date!(2027 - 03 - 01)))
            );
            after.informationen_vollstaendig_am = Some(date!(2027 - 01 - 20));
            assert_eq!(due(&after, PflichtArt::Nachforderung), None);
        }
        assert_eq!(
            naechste_statusinformation(date!(2027 - 11 - 30)),
            Some(date!(2028 - 02 - 29))
        );
    }

    #[test]
    fn the_einspeiseort_follows_the_verknuepfungspunkt_of_an_eeg_anlage_only() {
        let mut s = stand(Klasse::Anlage, date!(2027 - 01 - 04));
        assert_eq!(due(&s, PflichtArt::Einspeiseort), None);
        s.verknuepfungspunkt_am = Some(date!(2027 - 03 - 01));
        assert_eq!(
            due(&s, PflichtArt::Einspeiseort),
            Some(Faelligkeit::Am(date!(2027 - 03 - 29)))
        );
        s.klasse = Klasse::OhneEeg;
        assert_eq!(due(&s, PflichtArt::Einspeiseort), None);
    }

    #[test]
    fn a_transitional_eingang_is_refused_rather_than_dated_from_todays_text() {
        assert_eq!(
            pflichten(&stand(Klasse::KleineAnlage, date!(2024 - 12 - 31))),
            Err(Unberechenbar::Uebergangsfassung)
        );
        assert!(pflichten(&stand(Klasse::OhneEeg, date!(2024 - 12 - 31))).is_ok());
    }

    #[test]
    fn the_sixth_item_belongs_to_abs_6_from_2027() {
        let nrs = |k, d| ergebnis_nummern(k, d, false);
        assert_eq!(nrs(Klasse::Anlage, date!(2026 - 12 - 31)), &[1, 2, 3, 4, 5]);
        assert_eq!(
            nrs(Klasse::Anlage, date!(2027 - 01 - 01)),
            &[1, 2, 3, 4, 5, 6]
        );
        assert_eq!(
            nrs(Klasse::KleineAnlage, date!(2027 - 01 - 01)),
            &[1, 3, 4, 5]
        );
        assert_eq!(
            ergebnis_nummern(Klasse::KleineAnlage, date!(2027 - 01 - 01), true),
            &[1, 2, 3, 4, 5]
        );
    }
}
