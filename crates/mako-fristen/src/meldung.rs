//! **Meldepflichten** — messages a Festlegung obliges a party to *send*, with
//! no answer of their own.
//!
//! [`antwort`](crate::antwort) covers the other shape: an inbound message
//! arrives and a Bestätigung or Ablehnung closes the step. A Meldepflicht has no
//! pair, which is what makes it easy to omit — nobody waits for a reply, so a
//! missed one surfaces only as a counterparty's stale view of who supplies a
//! Marktlokation.
//!
//! The Lieferbeginn carries three per Sparte, all owed by the NB to a *third*
//! party:
//!
//! | Sparte | PID | Message | NB → | Prozessschritt |
//! |---|---|---|---|---|
//! | Strom | 55036 | Information über existierende Zuordnung | LFN | Nr. 2 |
//! | Strom | 55037 | Beendigung der Zuordnung | LFA | Nr. 10 |
//! | Strom | 55038 | Aufhebung einer zukünftigen Zuordnung | LFZ | Nr. 13 |
//! | Gas | 44036 | Informationsmeldung über existierende Zuordnung | LFN | Nr. 2 |
//! | Gas | 44037 | Informationsmeldung zur Beendigung der Zuordnung | LFA | Nr. 6 |
//! | Gas | 44038 | Informationsmeldung zur Aufhebung einer zuk. Zuordnung | LFZ | Nr. 7 |
//!
//! 55036 / 44036 is what tells the new supplier **who the old supplier is** —
//! „Hierbei teilt der NB dem LFN insbesondere die Identität des LFA … mit".
//!
//! # A window belongs to its Sequenzdiagramm, not to the PID
//!
//! The same Prüfidentifikator recurs in other Sequenzdiagramme with a
//! *different* window, so a caller keys on the message that opened the process
//! it is running — [`meldepflichten_for`] — and never on the message it is about
//! to send. The Anwendungsübersicht der Prüfidentifikatoren 4.0 lists, beside
//! the six rows above:
//!
//! | PID | Sequenzdiagramm | Nr. | Spätester ÜZ |
//! |---|---|---|---|
//! | 55037 | Fall 2 / 3 / 4: LF-Zuordnung bei EEG-/KWKG-Anlagen (opened by 55607) | 8 | I.) **17:00 Uhr am ÜT** von Nr. 1; II.) 17:00 Uhr des 1. WT nach dem ÜT von Nr. 1 |
//! | 55038 | Lieferende von NB an LF (opened by 55007) | 8 | **07:00 Uhr** des 1. WT nach dem ÜT von Nr. 1 |
//!
//! Both run from the NB's **own** initiating message rather than from an
//! inbound one ([`MeldungAnchor::EigeneAnkuendigung`]), and both are catalogued
//! as a second entry under their PID — [`GPKE_EEG_KWKG`] and
//! [`GPKE_LIEFERENDE`], beside 55611, which the same „Lieferende von NB an LF"
//! owes the MSB.
//!
//! `services/makod/tests/it/meldepflicht_coverage.rs` pins the catalogue against
//! what the PID router actually handles, so a new entry here is either routed
//! or declared missing with a reason. No deadline is registered for a message
//! that cannot be rendered.
//!
//! # Steps owed on silence
//!
//! [`AusbleibendeAntwort`] is the third shape: a message owed only because an
//! answer did not arrive, inside a window with an earliest **and** a latest
//! bound. [`GPKE_LIEFERENDE_OHNE_ANTWORT`] is the NB's Beendigung after an
//! unanswered 55007 (GPKE Teil 2 Kap. 2.5.2.2 Nr. 3); [`bei_ausbleibender_antwort`]
//! finds it by the unanswered PID.
//!
//! # Anchors
//!
//! The clock does not always start where the process does. The Strom windows run
//! from the **Eingang der Anmeldung**; the Gas Beendigung and Aufhebung run from
//! the **Antwort** („am selben Tag wie in Prozessschritt 5"). [`MeldungAnchor`]
//! names which, so a caller cannot resolve one against the other.

use time::{Date, OffsetDateTime};

use crate::HolidayCalendar;
use crate::antwort::{Family, FristShape};

/// Which instant a Meldepflicht's window runs from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MeldungAnchor {
    /// The arrival of the message that opened the process — for the Lieferbeginn,
    /// the ÜT der Anmeldung.
    Eingang,
    /// The instant the process's own Antwort went out. Used where the
    /// Sequenzdiagramm says „am selben Tag wie in Prozessschritt N" rather than
    /// counting from the Eingang.
    Antwort,
    /// The instant **this party's own initiating message** went out.
    ///
    /// Not every Meldepflicht hangs off something that arrived. The SD
    /// „Lieferende von NB an LF" is opened by the NB itself (55007, Nr. 1), and
    /// the notifications it owes downstream count „nach dem ÜT von Nr. 1" —
    /// which is the NB's own dispatch. Resolving those against an arrival
    /// resolves them against nothing.
    EigeneAnkuendigung,
}

/// A Meldepflicht's window — one shape, or two the Sequenzdiagramm chooses
/// between by where the Zuordnungsbeginn lies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MeldeFrist {
    /// One window whatever the Zuordnungsbeginn.
    Fest(FristShape),
    /// „I.) Sofern der Zuordnungsbeginn des LFN in der Zukunft liegt, gilt: …
    /// II.) Sofern der Zuordnungsbeginn des LFN nicht in der Zukunft liegt,
    /// gilt: …" — the LF-Zuordnung bei EEG-/KWKG-Anlagen (GPKE Teil 2 Kap.
    /// 2.4.2.3–2.4.2.5).
    NachZuordnungsbeginn {
        /// I.) — the Zuordnungsbeginn lies after the ÜT of the anchor.
        in_der_zukunft: FristShape,
        /// II.) — it does not.
        sonst: FristShape,
    },
}

impl MeldeFrist {
    /// The shape that binds for a Zuordnungsbeginn on `zuordnungsbeginn`,
    /// judged against the German date of `anchor_at`: a Zuordnungsbeginn lies
    /// „in der Zukunft" when its day begins after the ÜT of the anchor.
    #[must_use]
    pub fn shape(self, anchor_at: OffsetDateTime, zuordnungsbeginn: Date) -> FristShape {
        match self {
            Self::Fest(shape) => shape,
            Self::NachZuordnungsbeginn {
                in_der_zukunft,
                sonst,
            } => {
                if zuordnungsbeginn > crate::berlin_date(anchor_at) {
                    in_der_zukunft
                } else {
                    sonst
                }
            }
        }
    }
}

/// One message a party is obliged to send, with no answer expected back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Meldepflicht {
    /// The Prüfidentifikator of the message that must go out.
    pub pid: u32,
    /// Human-readable name, as the Anwendungsübersicht spells it.
    pub name: &'static str,
    /// The Marktrolle that owes the message.
    pub sent_by: &'static str,
    /// The Marktrolle that receives it.
    pub sent_to: &'static str,
    /// The Prüfidentifikatoren of the messages that open this obligation.
    ///
    /// Usually an arrival; under [`MeldungAnchor::EigeneAnkuendigung`] it is
    /// this party's own outbound message, which is what opens that
    /// Sequenzdiagramm.
    ///
    /// More than one because the Lieferbeginn runs the same Sequenzdiagramm for
    /// a verbrauchende Marktlokation, a Tranche and an erzeugende Marktlokation.
    pub triggered_by: &'static [u32],
    /// Which instant [`Meldepflicht::frist`] is resolved against.
    pub anchor: MeldungAnchor,
    /// The window.
    pub frist: MeldeFrist,
    /// Which Festlegung family states it.
    pub family: Family,
    /// Citation, for the audit trail.
    pub source: &'static str,
}

impl Meldepflicht {
    /// The notification deadline. For a latest GPKE ÜZ, the recipient must receive the file
    /// by this instant (GPKE Teil 1, ch. 7, p. 27).
    ///
    /// `anchor_at` must be the instant [`Meldepflicht::anchor`] names — the
    /// arrival of the Anmeldung for [`MeldungAnchor::Eingang`], the dispatch of
    /// the Antwort for [`MeldungAnchor::Antwort`], the dispatch of this party's
    /// own initiating message for [`MeldungAnchor::EigeneAnkuendigung`]. Passing
    /// the wrong one resolves a real window against a fictional start.
    ///
    /// `zuordnungsbeginn` is the Zuordnungsbeginn the process concerns; it
    /// chooses between the two windows of a [`MeldeFrist::NachZuordnungsbeginn`]
    /// and leaves a [`MeldeFrist::Fest`] window unchanged.
    #[must_use]
    pub fn due_at(
        &self,
        anchor_at: OffsetDateTime,
        zuordnungsbeginn: Date,
        cal: HolidayCalendar,
    ) -> OffsetDateTime {
        self.frist
            .shape(anchor_at, zuordnungsbeginn)
            .due_at(anchor_at, cal)
    }
}

const fn at(hour: u8) -> time::Time {
    match time::Time::from_hms(hour, 0, 0) {
        Ok(t) => t,
        Err(_) => panic!("whole hour is a valid Time"),
    }
}

/// GPKE Strom — the three notifications the NB owes around a Lieferbeginn.
///
/// All three run from the **Eingang der Anmeldung** (Nr. 1), so all three are
/// resolvable the moment it arrives. Nr. 2's **07:00 Uhr** closes four hours
/// before the 11:00 answer to the same message: the LFN is meant to learn the
/// LFA's identity with a Werktag left to act on it.
pub const GPKE: &[Meldepflicht] = &[
    Meldepflicht {
        pid: 55_036,
        name: "Information über existierende Zuordnung",
        sent_by: "NB",
        sent_to: "LFN",
        triggered_by: &[55_001, 55_077],
        anchor: MeldungAnchor::Eingang,
        frist: MeldeFrist::Fest(FristShape::WerktagAt {
            werktage: 1,
            at: at(7),
        }),
        family: Family::Gpke,
        source: "BK6-24-174 GPKE Teil 2 Kap. 2.1.2 SD Lieferbeginn Nr. 2 — „Unverzüglich, jedoch \
                 spätester ÜZ ist 07:00 Uhr des 1. WT nach dem ÜT von Nr. 1\"; „Hierbei teilt \
                 der NB dem LFN insbesondere die Identität des LFA an der Marktlokation bzw. \
                 Tranche … mit\". Die Information ist auch dann zu versenden, sofern LFA und \
                 LFN identisch sind.",
    },
    Meldepflicht {
        pid: 55_037,
        name: "Beendigung der Zuordnung",
        sent_by: "NB",
        sent_to: "LFA",
        triggered_by: &[55_001, 55_077],
        anchor: MeldungAnchor::Eingang,
        frist: MeldeFrist::Fest(FristShape::WerktagAt {
            werktage: 1,
            at: at(12),
        }),
        family: Family::Gpke,
        source: "BK6-24-174 GPKE Teil 2 Kap. 2.1.2 SD Lieferbeginn Nr. 10 — „Unverzüglich nach dem \
                 ÜZ von Nr. 5, jedoch spätester ÜZ ist 12:00 Uhr des 1. WT nach dem ÜT von \
                 Nr. 1\"",
    },
    Meldepflicht {
        pid: 55_038,
        name: "Aufhebung einer zukünftigen Zuordnung",
        sent_by: "NB",
        sent_to: "LFZ",
        triggered_by: &[55_001, 55_077],
        anchor: MeldungAnchor::Eingang,
        frist: MeldeFrist::Fest(FristShape::WerktagAt {
            werktage: 1,
            at: at(12),
        }),
        family: Family::Gpke,
        source: "BK6-24-174 GPKE Teil 2 Kap. 2.1.2 SD Lieferbeginn Nr. 13 — „Unverzüglich nach dem \
                 ÜZ von Nr. 5, jedoch spätester ÜZ ist 12:00 Uhr des 1. WT nach dem ÜT von \
                 Nr. 1\". Enthält die Anmeldung des LFN ein Zuordnungsende, ist die Zuordnung \
                 des LFZ nur aufzuheben, wenn der Zuordnungsbeginn des LFZ kleiner dem \
                 Zuordnungsende des LFN ist.",
    },
];

/// GeLi Gas — the same three notifications, on Gas's day-granular windows.
///
/// Nr. 2 counts from the Eingang der Anmeldung like its Strom twin; Nr. 6 and
/// Nr. 7 are „am selben Tag wie in Prozessschritt 5, wenn die Anmeldung
/// bestätigt wurde" — anchored on the **Antwort**, and owed only on a
/// confirmation.
pub const GELI_GAS: &[Meldepflicht] = &[
    Meldepflicht {
        pid: 44_036,
        name: "Informationsmeldung über existierende Zuordnung",
        sent_by: "NB",
        sent_to: "LFN",
        triggered_by: &[44_001],
        anchor: MeldungAnchor::Eingang,
        frist: MeldeFrist::Fest(FristShape::EndOfWerktag(4)),
        family: Family::GeliGas,
        source: "AWH GeLi Gas V1.2 Kap. 2.5.2 SD Lieferbeginn Nr. 2 — „Unverzüglich, jedoch \
                 spätestens bis zum Ablauf des 4. WT nach Eingang der Anmeldung\"; „Hierbei \
                 teilt der NB dem LFN insbesondere die Identität des LFA mit\". Die \
                 Informationsmeldung kann nicht als Antwortnachricht in Bezug auf mögliche \
                 Stornierungen interpretiert werden.",
    },
    Meldepflicht {
        pid: 44_037,
        name: "Informationsmeldung zur Beendigung der Zuordnung",
        sent_by: "NB",
        sent_to: "LFA",
        triggered_by: &[44_001],
        anchor: MeldungAnchor::Antwort,
        frist: MeldeFrist::Fest(FristShape::SameDay),
        family: Family::GeliGas,
        source: "AWH GeLi Gas V1.2 Kap. 2.5.2 SD Lieferbeginn Nr. 6 — „Am selben Tag wie in \
                 Prozessschritt 5, wenn die Anmeldung bestätigt wurde\"",
    },
    Meldepflicht {
        pid: 44_038,
        name: "Informationsmeldung zur Aufhebung einer zukünftigen Zuordnung",
        sent_by: "NB",
        sent_to: "LFZ",
        triggered_by: &[44_001],
        anchor: MeldungAnchor::Antwort,
        frist: MeldeFrist::Fest(FristShape::SameDay),
        family: Family::GeliGas,
        source: "AWH GeLi Gas V1.2 Kap. 2.5.2 SD Lieferbeginn Nr. 7 — „Am selben Tag wie in \
                 Prozessschritt 5, wenn die Anmeldung bestätigt wurde\"",
    },
];

/// Latest first 55607 and eligible sending day for a future Zuordnung
/// (GPKE Teil 2 chapters 2.4.2.3–5, step 1, pp. 44, 48, 51).
#[must_use]
pub fn future_generation_announcement(start: Date, cal: HolidayCalendar) -> OffsetDateTime {
    crate::berlin_at(crate::sub_werktage(start, 1, cal), at(13))
}

/// GPKE Teil 2 chapters 2.4.2.2–5 steps 2–3, pp. 42–52: 15:00 closes the answer window,
/// 16:00 closes the subsequent assignment window on that same German day.
#[must_use]
pub fn generation_assignment_window(
    received: OffsetDateTime,
    start: Date,
    cal: HolidayCalendar,
) -> (OffsetDateTime, OffsetDateTime) {
    let transmission_day = crate::berlin_date(received);
    let day = if start > transmission_day {
        transmission_day
    } else {
        crate::add_werktage(transmission_day, 1, cal)
    };
    (crate::berlin_at(day, at(15)), crate::berlin_at(day, at(16)))
}

/// GPKE Strom — the notification the NB owes the **LFA** when it assigns a
/// LF of its own accord in the LF-Zuordnung bei EEG-/KWKG-Anlagen.
///
/// Fall 2, 3 and 4 (GPKE Teil 2 Kap. 2.4.2.3–2.4.2.5) are opened by the NB's
/// own Ankündigung der Zuordnung (55607, Nr. 1), so the window runs from
/// [`MeldungAnchor::EigeneAnkuendigung`]; Nr. 8 is the Beendigung der Zuordnung
/// des LFA zur Tranche on 55037. Its latest ÜZ depends on where the
/// Zuordnungsbeginn of the LFN lies ([`MeldeFrist::NachZuordnungsbeginn`]).
pub const GPKE_EEG_KWKG: &[Meldepflicht] = &[Meldepflicht {
    pid: 55_037,
    name: "Beendigung der Zuordnung",
    sent_by: "NB",
    sent_to: "LFA",
    triggered_by: &[55_607],
    anchor: MeldungAnchor::EigeneAnkuendigung,
    frist: MeldeFrist::NachZuordnungsbeginn {
        in_der_zukunft: FristShape::SameDayAt(at(17)),
        sonst: FristShape::WerktagAt {
            werktage: 1,
            at: at(17),
        },
    },
    family: Family::Gpke,
    source: "BK6-24-174 GPKE Teil 2 Kap. 2.4.2.3 (S. 46), 2.4.2.4 (S. 49) und 2.4.2.5 (S. 52 f.) \
             SD Fall 2 / 3 / 4: LF-Zuordnung bei EEG-/KWKG-Marktlokationen Nr. 8 — I.) „Sofern \
             der Zuordnungsbeginn des LFN in der Zukunft liegt, gilt: Unverzüglich nach dem ÜZ \
             von Nr. 2, sofern es sich um eine Zustimmung handelt, bzw. nach dem ÜZ von Nr. 3, \
             jedoch spätester ÜZ ist 17:00 Uhr am ÜT von Nr. 1.\"; II.) „… jedoch spätester ÜZ \
             ist 17:00 Uhr des 1. WT nach dem ÜT von Nr. 1.\" Anwendungsübersicht der \
             Prüfidentifikatoren 4.0 Lfd. Nr. 20630, 20720, 20810.",
}];

/// GPKE Strom — the notifications the NB owes the **LFZ** and the **MSB** when
/// it ends a Zuordnung of its own accord.
///
/// A different Sequenzdiagramm from the Lieferbeginn: „Lieferende von NB an
/// LF" is opened by the NB (55007, Nr. 1), not by an inbound Anmeldung, so these
/// run from [`MeldungAnchor::EigeneAnkuendigung`]. Nr. 8 cancels a future
/// Zuordnung of the **LFZ** on 55038; on 55611, Nr. 11 tells the **MSB** its
/// Zuordnung ends (`ZC8`) and Nr. 13 tells the **MSBZ** a future one is
/// cancelled (`ZH1`) — all three on the same window.
///
/// 55611 is the one message in the Zuordnungs-Meldung family that may name a
/// **Messlokation**: „Der MSB ist ausschließlich dem Objekt Messlokation
/// zugeordnet" (WiM Strom Teil 1 Kap. 2.1.2 d), so `SG5 LOC` carries `Z16` or
/// `Z17` where the other three carry `Z16` or `Z21`.
pub const GPKE_LIEFERENDE: &[Meldepflicht] = &[
    Meldepflicht {
        pid: 55_038,
        name: "Aufhebung einer zukünftigen Zuordnung",
        sent_by: "NB",
        sent_to: "LFZ",
        triggered_by: &[55_007],
        anchor: MeldungAnchor::EigeneAnkuendigung,
        frist: MeldeFrist::Fest(FristShape::WerktagAt {
            werktage: 1,
            at: at(7),
        }),
        family: Family::Gpke,
        source: "BK6-24-174 GPKE Teil 2 Kap. 2.5.2.2 SD Lieferende von NB an LF Nr. 8 (S. 63) — \
                 „Unverzüglich nach dem ÜZ von Nr. 2, sofern es sich um eine Zustimmung \
                 handelt, bzw. nach dem ÜZ von Nr. 3, jedoch spätester ÜZ ist 07:00 Uhr des 1. \
                 WT nach dem ÜT von Nr. 1.\" Anwendungsübersicht der Prüfidentifikatoren 4.0 \
                 Lfd. Nr. 20990.",
    },
    Meldepflicht {
        pid: 55_611,
        name: "Beendigung der Zuordnung des MSB zur MaLo / MeLo",
        sent_by: "NB",
        sent_to: "MSB / MSBZ",
        triggered_by: &[55_007],
        anchor: MeldungAnchor::EigeneAnkuendigung,
        frist: MeldeFrist::Fest(FristShape::WerktagAt {
            werktage: 1,
            at: at(7),
        }),
        family: Family::Gpke,
        source: "BK6-24-174 GPKE Teil 2 Kap. 2.5.2 SD Lieferende von NB an LF Nr. 11 und Nr. 13 — \
                 \"Unverzüglich nach dem ÜZ von Nr. 2, sofern es sich um eine Zustimmung handelt, \
                 bzw. nach dem ÜZ von Nr. 3, jedoch spätester ÜZ ist 07:00 Uhr des 1. WT nach dem \
                 ÜT von Nr. 1\". Nr. 11 beendet die Zuordnung des MSB (STS+7++ZC8), Nr. 13 hebt \
                 die des MSBZ auf (ZH1).",
    },
];

const TABLES: &[&[Meldepflicht]] = &[GPKE, GPKE_EEG_KWKG, GPKE_LIEFERENDE, GELI_GAS];

/// A window with **both** bounds: „frühester ÜZ ist … und spätester …".
///
/// Where a Festlegung names an earliest instant, sending before it is as wrong
/// as sending after the latest: the earliest bound is where another party's
/// own window closes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sendefenster {
    /// The earliest instant the message may go out.
    pub fruehestens: FristShape,
    /// The latest instant the message may go out.
    pub spaetestens: FristShape,
}

/// A step a party performs because an answer it was owed **did not arrive**.
///
/// Not a [`Meldepflicht`]: it is owed only on the counterparty's silence, and
/// it carries the same Prüfidentifikator as the message that went unanswered,
/// so it is neither in [`all`] nor reachable through [`meldepflichten_for`] — a
/// lookup by PID would hand it to every caller asking about the original
/// message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AusbleibendeAntwort {
    /// The Prüfidentifikator of the message this step sends.
    pub pid: u32,
    /// Human-readable name, as the Anwendungsübersicht spells it.
    pub name: &'static str,
    /// The Marktrolle that owes the step.
    pub sent_by: &'static str,
    /// The Marktrolle that receives it.
    pub sent_to: &'static str,
    /// The Prüfidentifikator of this party's own message whose answer is missing.
    pub unanswered: u32,
    /// Which instant [`AusbleibendeAntwort::fenster`] is resolved against.
    pub anchor: MeldungAnchor,
    /// Both bounds of the window.
    pub fenster: Sendefenster,
    /// Which Festlegung family states it.
    pub family: Family,
    /// Citation, for the audit trail.
    pub source: &'static str,
}

impl AusbleibendeAntwort {
    /// The earliest and the latest instant the step may be sent, resolved
    /// against `anchor_at` — the instant [`AusbleibendeAntwort::anchor`] names.
    #[must_use]
    pub fn window(
        &self,
        anchor_at: OffsetDateTime,
        cal: HolidayCalendar,
    ) -> (OffsetDateTime, OffsetDateTime) {
        (
            self.fenster.fruehestens.due_at(anchor_at, cal),
            self.fenster.spaetestens.due_at(anchor_at, cal),
        )
    }
}

/// GPKE Strom, SD „Lieferende von NB an LF" Nr. 3 — the NB ends the Zuordnung
/// when the LF has not answered its Ankündigung.
///
/// The window opens at **05:00**, which is where the LF's own answer window to
/// the same 55007 closes (Nr. 2, „spätester ÜZ ist 05:00 Uhr des 1. WT nach dem
/// ÜT von Nr. 1"): sending it earlier ends a Zuordnung while the LF may still
/// answer. It closes at **06:00**. The Anwendungsübersicht der
/// Prüfidentifikatoren 4.0 carries Nr. 3 on **55007** (Lfd. Nr. 20940,
/// „Beendigung der Zuordnung aufgrund fehlender Antwort", NB → LF, S. 34) — the
/// PID of Nr. 1 itself.
pub const GPKE_LIEFERENDE_OHNE_ANTWORT: AusbleibendeAntwort = AusbleibendeAntwort {
    pid: 55_007,
    name: "Beendigung der Zuordnung aufgrund fehlender Antwort",
    sent_by: "NB",
    sent_to: "LF",
    unanswered: 55_007,
    anchor: MeldungAnchor::EigeneAnkuendigung,
    fenster: Sendefenster {
        fruehestens: FristShape::WerktagAt {
            werktage: 1,
            at: at(5),
        },
        spaetestens: FristShape::WerktagAt {
            werktage: 1,
            at: at(6),
        },
    },
    family: Family::Gpke,
    source: "BK6-24-174 GPKE Teil 2 Kap. 2.5.2.2 SD Lieferende von NB an LF Nr. 3 (S. 62) — \
             „Unverzüglich, jedoch frühester ÜZ ist 05:00 Uhr und spätester 06:00 Uhr des 1. \
             WT nach dem ÜT von Nr. 1.\"; „Antwortet der LF in Prozessschritt 2 nicht \
             fristgerecht, beendet der NB die Zuordnung des LF zur Marktlokation bzw. Tranche \
             unverzüglich zum Zuordnungsende.\"",
};

/// Every catalogued step owed on a missing answer.
pub const AUSBLEIBENDE_ANTWORTEN: &[AusbleibendeAntwort] = &[GPKE_LIEFERENDE_OHNE_ANTWORT];

/// The step this party owes when the answer to its own `unanswered_pid` does
/// not arrive, if one is catalogued.
#[must_use]
pub fn bei_ausbleibender_antwort(unanswered_pid: u32) -> Option<&'static AusbleibendeAntwort> {
    AUSBLEIBENDE_ANTWORTEN
        .iter()
        .find(|a| a.unanswered == unanswered_pid)
}

/// The notice owed by this originating transaction.
#[must_use]
pub fn meldepflicht(trigger: u32, notice: u32) -> Option<&'static Meldepflicht> {
    meldepflichten_for(trigger).find(|row| row.pid == notice)
}

/// Every catalogued Meldepflicht, across all families.
pub fn all() -> impl Iterator<Item = &'static Meldepflicht> {
    TABLES.iter().copied().flatten()
}

/// Every Meldepflicht that `trigger_pid` — the message that opened the process,
/// inbound or this party's own — puts on its NB.
///
/// The one lookup: a Prüfidentifikator recurs in several Sequenzdiagramme with
/// a different window each (55037, 55038), so a Meldepflicht is found by the
/// process it belongs to, never by its own PID. Returns the obligations in
/// Prozessschritt order, which is also the order their windows close.
pub fn meldepflichten_for(trigger_pid: u32) -> impl Iterator<Item = &'static Meldepflicht> {
    all().filter(move |m| m.triggered_by.contains(&trigger_pid))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::antwort;
    use time::{Date, Month, Time};

    fn utc(y: i32, m: Month, d: u8, h: u8) -> OffsetDateTime {
        OffsetDateTime::new_utc(
            Date::from_calendar_date(y, m, d).expect("valid date"),
            Time::from_hms(h, 0, 0).expect("valid time"),
        )
    }

    fn day(y: i32, m: Month, d: u8) -> Date {
        Date::from_calendar_date(y, m, d).expect("valid date")
    }

    /// The Meldepflicht `pid` the process opened by `trigger` owes.
    fn row(trigger: u32, pid: u32) -> &'static Meldepflicht {
        meldepflichten_for(trigger)
            .find(|m| m.pid == pid)
            .unwrap_or_else(|| panic!("{trigger} owes {pid}"))
    }

    /// A Zuordnungsbeginn well after every anchor below — the Lieferbeginn
    /// windows do not depend on it.
    const BEGINN: Date = match Date::from_calendar_date(2026, Month::April, 1) {
        Ok(d) => d,
        Err(_) => panic!("valid date"),
    };

    /// A Meldepflicht is never also an Antwort: the two tables describe
    /// different obligations, and a PID in both would be counted twice by every
    /// consumer that walks them.
    #[test]
    fn no_meldepflicht_is_also_an_antwort_pid() {
        for m in all() {
            assert!(
                antwort::antwort_obligation(m.pid).is_none(),
                "{} ({}) is in both tables",
                m.pid,
                m.name
            );
            for &trigger in m.triggered_by {
                assert!(
                    antwort::antwort_obligation(trigger).is_some(),
                    "{} is triggered by {trigger}, which has no published Antwortfrist — \
                     the process it hangs off does not exist",
                    m.pid
                );
            }
        }
    }

    /// The Strom Information über existierende Zuordnung closes **before** the
    /// answer to the same Anmeldung — 07:00 against 11:00.
    #[test]
    fn the_existierende_zuordnung_closes_before_the_anmeldung_is_answered() {
        let received = utc(2026, Month::March, 2, 9); // Monday
        let info = row(55_001, 55_036);
        let info_due = info.due_at(received, BEGINN, HolidayCalendar::BdewMaKo);
        let antwort_due =
            antwort::antwort_deadline(55_001, received).expect("55001 has a published Frist");
        assert!(
            info_due < antwort_due,
            "55036 is due 07:00 and 55001's answer 11:00 on the same Werktag: {info_due} vs {antwort_due}"
        );
    }

    /// A Friday Anmeldung puts the Monday-morning obligations on Monday, not on
    /// the weekend.
    #[test]
    fn a_friday_anmeldung_is_notified_on_monday() {
        let friday = utc(2026, Month::March, 6, 14);
        for pid in [55_036_u32, 55_037, 55_038] {
            let due = row(55_001, pid).due_at(friday, BEGINN, HolidayCalendar::BdewMaKo);
            assert_eq!(
                due.date(),
                Date::from_calendar_date(2026, Month::March, 9).expect("valid date"),
                "PID {pid}"
            );
        }
    }

    /// The Gas Beendigung and Aufhebung are anchored on the **Antwort**, and
    /// resolving them against the Eingang would give them a different day
    /// whenever the GNB uses more than a few hours of its four Werktage.
    #[test]
    fn the_gas_beendigung_is_anchored_on_the_answer_not_the_arrival() {
        for pid in [44_037_u32, 44_038] {
            assert_eq!(row(44_001, pid).anchor, MeldungAnchor::Antwort, "PID {pid}");
        }
        assert_eq!(row(44_001, 44_036).anchor, MeldungAnchor::Eingang);

        // Anmeldung Monday, answered on the 3rd Werktag: „am selben Tag" is
        // Wednesday, not Monday.
        let antwort_sent = utc(2026, Month::March, 4, 15);
        let due = row(44_001, 44_037).due_at(antwort_sent, BEGINN, HolidayCalendar::BdewMaKo);
        assert_eq!(
            due.date(),
            Date::from_calendar_date(2026, Month::March, 4).expect("valid date")
        );
    }

    /// Each Sparte's three notifications address three different parties —
    /// LFN, LFA and LFZ.
    #[test]
    fn each_family_notifies_three_distinct_parties() {
        for table in [GPKE, GELI_GAS] {
            let mut to: Vec<&str> = table.iter().map(|m| m.sent_to).collect();
            to.sort_unstable();
            to.dedup();
            assert_eq!(to.len(), 3, "expected LFN, LFA and LFZ, got {to:?}");
        }
    }

    /// GPKE Teil 2 Kap. 2.5.2.2 Nr. 3: a silent LF lets the NB end the
    /// Zuordnung between 05:00 and 06:00 of the 1. WT after the ÜT of its own
    /// 55007 — opening exactly where the LF's answer window closes.
    #[test]
    fn a_silent_lf_is_ended_between_five_and_six() {
        let a = bei_ausbleibender_antwort(55_007).expect("Nr. 3 is catalogued");
        assert_eq!(a.anchor, MeldungAnchor::EigeneAnkuendigung);
        // Friday 2026-03-06 14:00 UTC: the 1. WT after it is Monday 03-09 (CET).
        let sent = utc(2026, Month::March, 6, 14);
        let (fruehestens, spaetestens) = a.window(sent, HolidayCalendar::BdewMaKo);
        assert_eq!(fruehestens, utc(2026, Month::March, 9, 4), "05:00 CET");
        assert_eq!(spaetestens, utc(2026, Month::March, 9, 5), "06:00 CET");
        assert_eq!(
            Some(fruehestens),
            antwort::antwort_deadline(55_007, sent),
            "the window opens where the LF's answer window to the same 55007 closes"
        );
        assert!(
            all().all(|m| m.pid != 55_007),
            "a step owed on silence is not a Meldepflicht of the PID it re-sends"
        );
    }

    /// 55037 and 55038 recur outside the Lieferbeginn with windows of their
    /// own (PID overview 4.0 Lfd. Nr. 20630/20720/20810 and 20990): each is
    /// catalogued twice, and the process that opened it finds the right one.
    #[test]
    fn the_lieferbeginn_pids_carry_their_second_instance() {
        for pid in [55_037_u32, 55_038] {
            assert_eq!(all().filter(|m| m.pid == pid).count(), 2, "PID {pid}");
        }
        assert_eq!(
            row(55_001, 55_037).anchor,
            MeldungAnchor::Eingang,
            "the Lieferbeginn instance runs from the Anmeldung"
        );
        for (trigger, pid) in [(55_607_u32, 55_037_u32), (55_007, 55_038)] {
            assert_eq!(
                row(trigger, pid).anchor,
                MeldungAnchor::EigeneAnkuendigung,
                "{trigger} → {pid} runs from the NB's own Nr. 1"
            );
        }
        let pids: Vec<u32> = meldepflichten_for(55_007).map(|m| m.pid).collect();
        assert_eq!(pids, [55_038, 55_611], "Nr. 8 before Nr. 11 / 13");
    }

    /// Fall 2 / 3 / 4 Nr. 8: the Beendigung goes to the LFA by 17:00 on the ÜT
    /// of the Ankündigung when the Zuordnungsbeginn lies in the future (I.),
    /// else by 17:00 of the 1. WT after it (II.) — here across the start of
    /// summer time (29.03.2026).
    #[test]
    fn the_eeg_beendigung_resolves_both_branches() {
        let m = row(55_607, 55_037);
        // Friday 27.03.2026, 10:00 MEZ.
        let sent = utc(2026, Month::March, 27, 9);
        assert_eq!(
            m.due_at(sent, day(2026, Month::April, 1), HolidayCalendar::BdewMaKo),
            utc(2026, Month::March, 27, 16),
            "I.) 17:00 MEZ on the ÜT"
        );
        assert_eq!(
            m.due_at(sent, day(2026, Month::March, 27), HolidayCalendar::BdewMaKo),
            utc(2026, Month::March, 30, 15),
            "II.) 17:00 MESZ on Monday, the 1. WT after the ÜT"
        );
    }

    /// Lieferende von NB an LF Nr. 8: the LFZ hears by 07:00 of the 1. WT after
    /// the NB's own 55007.
    #[test]
    fn the_aufhebung_after_an_own_lieferende_is_due_at_seven() {
        let sent = utc(2026, Month::March, 6, 14); // Friday
        assert_eq!(
            row(55_007, 55_038).due_at(sent, BEGINN, HolidayCalendar::BdewMaKo),
            utc(2026, Month::March, 9, 6),
            "07:00 MEZ on Monday"
        );
    }

    /// Every entry carries a Fundstelle naming a document and a Prozessschritt.
    #[test]
    fn every_entry_cites_a_prozessschritt() {
        for m in all() {
            assert!(
                m.source.contains("Nr.") && m.source.len() > 40,
                "{} has no Prozessschritt citation: {}",
                m.pid,
                m.source
            );
        }
    }
}
