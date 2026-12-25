//! The **business answer Frist** per inbound Prüfidentifikator.
//!
//! Four services need this number and must agree on it: `makod` registers the
//! deadline on the process, `processd` sizes its operator queue by it and its
//! process read model raises the breach alert and reports the KPI, and
//! `agentd`'s deadline specialist classifies what that read model returns. One
//! table, so they cannot disagree.
//!
//! Two plausible misreadings are recorded as constants because both are easy to
//! re-introduce: [`GPKE_IS_NOT_TWENTY_FOUR_HOURS`] and
//! [`TEN_WERKTAGE_IS_THE_SUPPLIERS_VORLAUFFRIST`].
//!
//! ## The rule
//!
//! [`antwortfrist`] returns `None` for a PID whose window the Festlegungen do
//! not quantify. That is **unknown** — never *unbounded*, never *no deadline*.
//! A caller that needs an instant regardless asks [`operator_window`], which
//! says out loud (`is_regulatory: false`) that its answer is an operating
//! convention rather than a citation.
//!
//! ## Why the tables live here rather than in the domain crates
//!
//! They are data: a PID, a window shape and a Fundstelle. Beside the workflows
//! they would sit above `mako-engine`, so no crate could hold all four families
//! and each service would aggregate them itself. What *does* belong beside a
//! workflow is the cross-check that the table agrees with it — every trigger is
//! a PID the workflow spawns from, and the answer PIDs match its own derivation.
//! Those tests live in `mako-gpke` and `mako-geli-gas`.
//!
//! # Sources
//!
//! - BK6-24-174 GPKE Teil 2 — the SD Fristen per Prozessschritt
//! - BK7-24-01-009 GeLi Gas 3.0, Kap. 2.6 / 3.1 / 3.2.2 / 3.2.3 / 3.3.2
//! - BK6-24-174 Anlage 2a — WiM Strom Teil 1, Kap. 2.2.2 / 2.3.2 / 2.4.2 / 2.5.2
//! - BK6-24-174 Anlage 3 (MaBiS), Kap. 17.3.3.1.2 / 17.3.3.2.2 / 17.3.5.1.2 /
//!   17.3.5.2.2
//! - BK7-24-01-009 / AWH WiM Gas V2.0
//! - EDI@Energy Anwendungsübersicht der Prüfidentifikatoren 4.0 — roles, EBDs

use time::{Duration, OffsetDateTime, Time};
use time_tz::{OffsetDateTimeExt, timezones};

use crate::HolidayCalendar;

/// Why a flat 24-hour GPKE window is wrong, kept where the mistake was made.
///
/// GPKE Teil 2 states every answer window as a wall-clock instant in German
/// local time on the first Werktag *after* the Übertragungstag — 11:00 for a
/// Lieferbeginn, 06:00 for an Abmeldung, 05:00 for the NB-seitiges Lieferende,
/// 09:00 for the Anfrage zur Beendigung der Zuordnung. It is not a duration.
///
/// A message arriving Friday afternoon is answerable until Monday morning; one
/// arriving Tuesday evening has under sixteen hours. A flat 24 h is therefore
/// both too tight and too loose, and the loose direction is the silent one: it
/// reports a lapsed Frist as still running, while the tight direction raises a
/// breach against a counterparty still inside its window.
pub const GPKE_IS_NOT_TWENTY_FOUR_HOURS: &str = "GPKE Strom answer windows are clock times on the 1. Werktag after the ÜT \
     (11:00 / 06:00 / 05:00 / 09:00), never a 24-hour duration — GPKE Teil 2";

/// Why a flat 10-Werktage GeLi Gas window is wrong.
///
/// The familiar „10 Werktage" is the **supplier's** minimum lead time
/// („mindestens 10 Werktage vor Aufnahme der Belieferung", GeLi Gas 3.0
/// Kap. 3.2.3) — how far ahead the LF must send. The Netzbetreiber's *answer*
/// window for the same message is 4 Werktage; the Abmeldung pairs a 7-Werktage
/// lead time with a 3-Werktage answer window.
pub const TEN_WERKTAGE_IS_THE_SUPPLIERS_VORLAUFFRIST: &str = "GeLi Gas 10 Werktage is the LF's Vorlauffrist, not the NB's Antwortfrist \
     (4 / 3 / 2 / 3 Werktage) — BK7-24-01-009 Kap. 3.1–3.3";

/// Which Festlegung family a window comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Family {
    /// GPKE Strom — BK6-24-174 Teil 2.
    Gpke,
    /// GeLi Gas — BK7-24-01-009.
    GeliGas,
    /// WiM Strom (Messstellenbetrieb) — BK6-24-174 Anlage 2a/2b.
    Wim,
    /// WiM Gas (Messstellenbetrieb Gas) — BK7-24-01-009 / AWH WiM Gas V2.0.
    WimGas,
    /// NZR-EMob / Modell 2 — Anlage 6 zum Beschluss BK6-20-160, as the BDEW
    /// Anwendungshilfe „Zum Modell 2" V1.3 states the Prozessschritte.
    ///
    /// Its own family rather than a corner of GPKE: the Modellwechsel runs
    /// between two Netzbetreiber (the LPB communicates in the role NB), it is
    /// not a Lieferantenwechsel, and its windows are day-granular Werktage
    /// rather than the GPKE wall-clock instants.
    Emob,
    /// MaBiS — BK6-24-174 Anlage 3.
    ///
    /// The Bilanzkreisabrechnung windows, which answer to a different clock
    /// from the Lieferantenwechsel ones: most of MaBiS is anchored on the
    /// Bilanzierungsmonat rather than on an arrival instant, and only the
    /// Prozessschritte that *are* answers to an inbound message appear here.
    Mabis,
}

impl Family {
    /// The wire spelling every consumer groups by.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Gpke => "gpke",
            Self::GeliGas => "geli-gas",
            Self::Wim => "wim",
            Self::WimGas => "wim-gas",
            Self::Emob => "emob",
            Self::Mabis => "mabis",
        }
    }
}

/// The shape of an answer Frist.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FristShape {
    /// „Unverzüglich, jedoch spätester ÜZ ist `HH:MM` Uhr des `werktage`. WT
    /// nach dem ÜT."
    ///
    /// A wall-clock instant in German local time on the `werktage`-th Werktag
    /// strictly after the arrival day. `werktage = 1` is the ordinary GPKE
    /// Teil 2 shape (11:00 / 06:00 / 05:00 / 09:00); the Neuanlage answer is
    /// the same shape at `00:00 Uhr des 61. WT`.
    WerktagAt {
        /// How many Werktage after the ÜT the deadline falls on.
        werktage: u32,
        /// The wall-clock time on that Werktag, in German local time.
        at: Time,
    },
    /// „…bis zum **Ablauf** des `n`. Werktags nach Eingang", and its equivalent
    /// wording „spätester **ÜT** ist der `n`. WT nach dem ÜT".
    ///
    /// Day-granular: the Frist runs to the end of that Werktag. The arrival day
    /// does not count (§ 187 Abs. 1 BGB).
    ///
    /// The two wordings are one rule. „Ablauf des n. WT" names the end of a day
    /// and „spätester Übertragungs**tag** ist der n. WT" names the last day on
    /// which the message may be transmitted, which is the same instant. No BDEW
    /// or BNetzA document in this domain attaches an end-of-business hour to
    /// either, so neither is cut short of the day it names.
    EndOfWerktag(u32),
    /// „Spätester ÜZ ist `HH:MM` Uhr **am ÜT**" — a wall-clock instant on the
    /// arrival day itself, not on a Werktag after it.
    ///
    /// GPKE Teil 2 uses it where the answer has to be back before the NB's own
    /// same-day cut-off; the Beginn der Ersatz-/Grundversorgung is the case
    /// that matters to a supplier.
    ///
    /// The literal reading breaks down in two cases the Festlegung does not
    /// contemplate, because both presuppose a Nr. 1 transmitted on a Werktag in
    /// time to be answered: a message that arrives **after** the cut-off, and one
    /// that arrives on a Saturday, a Sunday or a Feiertag. Read literally, each
    /// yields a deadline already in the past at the instant of arrival — which
    /// `operator_window` turns into a queue entry that has already expired, so
    /// nobody is shown the work and the process is reported breached against a
    /// party that never had the chance to answer.
    ///
    /// Both therefore roll to the same clock time on the next Werktag. That is
    /// not an invented window: it is the second window GPKE Teil 2 publishes for
    /// these very Prüfidentifikatoren („15:00 Uhr des 1. WT nach dem ÜT"), and
    /// it is the only one of the two that is reachable at all. Inside the
    /// cut-off on a Werktag the tighter same-day instant still applies.
    SameDayAt(Time),
    /// „Am selben Tag wie …" — the end of the anchor's own day, with no
    /// wall-clock time attached.
    ///
    /// The AWH GeLi Gas states the Lieferbeginn notifications this way (Kap.
    /// 2.5.2 Nr. 6 / Nr. 7). Resolving them to 23:59:59 Europe/Berlin is the
    /// latest instant that still satisfies „am selben Tag"; picking any earlier
    /// clock time would invent a cut-off the document does not state.
    SameDay,
}

impl FristShape {
    /// The Frist as a German phrase — „bis 11:00 Uhr des 1. Werktags nach dem
    /// Übertragungstag", „bis zum Ablauf des 4. Werktags" — for a sentence an
    /// operator or an agent reads. Rendering from the shape is what keeps such a
    /// sentence from stating a window the engine does not apply.
    #[must_use]
    pub fn beschreibung(self) -> String {
        match self {
            Self::WerktagAt { werktage, at } => format!(
                "bis {:02}:{:02} Uhr des {werktage}. Werktags nach dem Übertragungstag",
                at.hour(),
                at.minute()
            ),
            Self::EndOfWerktag(n) => format!("bis zum Ablauf des {n}. Werktags nach Eingang"),
            Self::SameDayAt(at) => {
                format!(
                    "bis {:02}:{:02} Uhr am Übertragungstag",
                    at.hour(),
                    at.minute()
                )
            }
            Self::SameDay => "bis zum Ablauf des Übertragungstags".to_owned(),
        }
    }

    /// Resolve this Frist against the instant the message arrived.
    ///
    /// # Panics
    ///
    /// On a date at the very end of the representable range, where the day after
    /// the arrival day does not exist. Unreachable for any Übertragungstag.
    #[must_use]
    pub fn due_at(self, received: OffsetDateTime, cal: HolidayCalendar) -> OffsetDateTime {
        match self {
            Self::WerktagAt { werktage, at } => crate::nth_werktag_at(received, werktage, at, cal),
            Self::EndOfWerktag(n) => crate::end_of_werktag_after(received, n, cal),
            Self::SameDayAt(at) => {
                let berlin = received.to_timezone(timezones::db::europe::BERLIN);
                let same_day = crate::berlin_at(berlin.date(), at);
                if crate::is_werktag(berlin.date(), cal) && same_day > received {
                    same_day
                } else {
                    crate::berlin_at(
                        crate::next_werktag(
                            berlin
                                .date()
                                .next_day()
                                .expect("date overflow — unreachable for any practical date"),
                            cal,
                        ),
                        at,
                    )
                }
            }
            Self::SameDay => {
                let berlin = received.to_timezone(timezones::db::europe::BERLIN);
                crate::end_of_day_berlin(berlin.date())
            }
        }
    }
}

/// One inbound PID's answer obligation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AntwortObligation {
    /// The **inbound** Prüfidentifikator that starts the clock. Never an answer
    /// PID — a process is only ever spawned from an inbound message, and an
    /// answer discharges a Frist rather than starting one.
    pub trigger_pid: u32,
    /// Human-readable process name, for operator-facing queue reasons and logs.
    pub name: &'static str,
    /// The Marktrolle that owes the answer, as the Anwendungsübersicht names it.
    pub answered_by: &'static str,
    /// Outbound PIDs carrying the positive and negative answer.
    pub antwort_pids: (u32, u32),
    /// The Entscheidungsbaum that decides the answer, where one is published.
    pub ebd: Option<&'static str>,
    /// The window shape.
    pub frist: FristShape,
    /// Which Festlegung family states it.
    pub family: Family,
    /// Citation, for the audit trail.
    pub source: &'static str,
}

/// NB replies to registration of a consuming Marktlokation, in confirmation/refusal order.
pub const CONSUMPTION_REGISTRATION_ANSWER_PIDS: (u32, u32) = (55_002, 55_003);
/// NB replies to registration of a generating Marktlokation or Tranche, in confirmation/refusal order.
pub const GENERATION_REGISTRATION_ANSWER_PIDS: (u32, u32) = (55_078, 55_080);
/// NB replies to supplier-initiated deregistration, in confirmation/refusal order.
pub const DEREGISTRATION_ANSWER_PIDS: (u32, u32) = (55_005, 55_006);
/// Incumbent supplier replies to a Kündigung from the incoming supplier, in confirmation/refusal order.
pub const SUPPLIER_TERMINATION_ANSWER_PIDS: (u32, u32) = (55_017, 55_018);

/// LF confirmation and refusal of the NB's announced end of supply (GPKE Teil 2, ch. 2.5.2.2).
pub const END_OF_SUPPLY_ANSWER_PIDS: (u32, u32) = (55_008, 55_009);

/// Incumbent supplier confirmation and refusal of the NB's assignment termination inquiry.
pub const ASSIGNMENT_TERMINATION_ANSWER_PIDS: (u32, u32) = (55_011, 55_012);
/// Ersatz-/Grundversorger confirmation and refusal of the NB's registration.
pub const EOG_REGISTRATION_ANSWER_PIDS: (u32, u32) = (55_014, 55_015);

/// NB confirmation and refusal for registration of a new consuming Marktlokation.
pub const NEW_CONSUMPTION_ANSWER_PIDS: (u32, u32) = (55_602, 55_604);
/// NB confirmation and refusal for registration of a new generating Marktlokation.
pub const NEW_GENERATION_ANSWER_PIDS: (u32, u32) = (55_603, 55_605);

/// UTILMD confirmation of the LF assignment to a generating MaLo or Tranche.
pub const GENERATION_ASSIGNMENT_CONFIRMATION_PID: u32 = 55_608;
/// UTILMD refusal of the LF assignment to a generating MaLo or Tranche.
pub const GENERATION_ASSIGNMENT_REFUSAL_PID: u32 = 55_609;

/// IFTSTA refusal of a price request (IFTSTA AHB 2.1, ch. 6.8, pp. 36–38).
pub const PRICE_REQUEST_REFUSAL_PID: u32 = 21_033;

/// IFTSTA 21029 — the gMSB's Vorabinformation zum Ersteinbau eines iMS.
///
/// One Prüfidentifikator, four Prozessschritte, three recipients: the wMSB
/// (WiM Teil 1 Kap. 3.5.2 Nr. 1), the LF (Nr. 3) and the NB (Nr. 4). Only the
/// wMSB owes an answer, which is why this is a trigger here and the other three
/// legs are Vorlauffristen on the *sender* — see
/// [`vorlauf`](crate::vorlauf)'s `wim.vorabinformation-ersteinbau-ims` entries.
pub const ERSTEINBAU_VORABINFORMATION_PID: u32 = 21_029;

/// The wettbewerblicher MSB's window to answer a Vorabinformation zum
/// Ersteinbau eines iMS, in Werktage (WiM Teil 1 Kap. 3.5.2 Nr. 2).
///
/// The same three Werktage the Vorlauffrist table states from the sender's
/// side, and deliberately one number: the wMSB's answer is what the gMSB's
/// „3 Monate und 3 WT" lead time buys, so the two must not drift.
///
/// `vorlauf`'s `wim.information-bestandsschutz-eigenausbau` row reads this
/// constant, so they cannot. A second literal `3` there under a comment saying
/// the two must agree is the shape that lets them stop agreeing.
pub const ERSTEINBAU_ANTWORT_WERKTAGE: u32 = 3;

/// MSB replies to 17116 (ORDRSP AHB 1.1a ch. 4.3.1 p. 21 and 1.1b ch. 4.3.1 p. 18).
pub const MSB_SUSPENSION_ANSWER_PIDS: (u32, u32) = (19_118, 19_119);

/// Confirmation and refusal of a Beendigung der Rechnungsabwicklung.
pub const RECHNUNGSABWICKLUNG_ANSWER_PIDS: (u32, u32) = (19_009, 19_010);
/// Refusal of a Stammdatenanfrage in either sector.
pub const STAMMDATEN_REFUSAL_PID: u32 = 19_101;
/// Refusal of an Anfrage Werte.
pub const WERTE_REFUSAL_PID: u32 = 19_102;

/// ORDRSP confirmation and refusal for a change of metering technology (ORDERS 17011).
pub const TECHNOLOGY_CHANGE_ANSWER_PIDS: (u32, u32) = (19_005, 19_006);

/// The MSB's window to answer an Anfrage einer Konfiguration with a QUOTES
/// Angebot or an IFTSTA Ablehnung, in Werktage (GPKE Teil 3 SD Prozessschritt 2).
///
/// REQOTE 35004 opens the GPKE Teil 3 Konfigurationsprozess. Applying the
/// five-Werktag WiM window would postpone its deadline by three Werktage.
pub const KONFIGURATIONSANGEBOT_WERKTAGE: u32 = 2;

/// The Neuanlage answer window, in Werktage after the ÜT.
///
/// `E_0608` Prüfschritte 110 / 590 give the NB **60 Werktage** of daily
/// re-identification before it may refuse a newly commissioned Marktlokation,
/// and GPKE Teil 2 Kap. 2.2.2 states the answer window as 00:00 Uhr des 61. WT.
pub const NEUANLAGE_WERKTAGE: u32 = 61;

/// Bearbeitungsstand / Rückmeldung on Abrechnungsdaten, in Werktage
/// (GPKE Teil 2 Kap. 3.1.1.2 / 3.1.2.2 / 3.1.3.2).
pub const ABRECHNUNGSDATEN_WERKTAGE: u32 = 2;

/// Rückmeldung auf eine Stammdatenänderung, in Werktage
/// (GPKE Teil 4 Kap. 1.4.2–1.4.5 Prozessschritte 2 / 5).
///
/// The **Bestellung** einer Stammdatenänderung is a different window — GPKE
/// Teil 4 Kap. 1.5.2 gives the NB 10 Werktage for the Bearbeitungsstand — and the
/// two must not be conflated.
pub const STAMMDATEN_RUECKMELDUNG_WERKTAGE: u32 = 2;

/// Bearbeitungsstand zur **Bestellung** einer Stammdatenänderung, in Werktage
/// (GPKE Teil 4 Kap. 1.5.2 Prozessschritte 2 / 4 / 6).
pub const STAMMDATEN_BESTELLUNG_WERKTAGE: u32 = 10;

/// Antwort auf eine **Gas** Stammdatenänderung, in Werktage.
///
/// „Unverzüglich, spätestens jedoch bis zum Ablauf des 10. WT nach Eingang der
/// Änderung" — AWH GeLi Gas Kap. 4.3.2 Nr. 2 / Nr. 4, and likewise for the LF- and
/// MSB-initiated directions. Five times the Strom window
/// ([`STAMMDATEN_RUECKMELDUNG_WERKTAGE`]), and genuinely so: GeLi Gas gives the
/// Berechtigter a real Zustimmung/Ablehnung rather than Strom's asynchronous
/// quality feedback.
pub const STAMMDATEN_ANTWORT_WERKTAGE_GAS: u32 = 10;

const fn at(hour: u8) -> Time {
    match Time::from_hms(hour, 0, 0) {
        Ok(t) => t,
        Err(_) => panic!("whole hour is a valid Time"),
    }
}

/// GPKE Strom — every inbound PID whose answer Frist Teil 2 states.
///
/// | PID | Process | Answerer | Frist |
/// |---|---|---|---|
/// | 55001 | Anmeldung verb. MaLo | NB | 11:00 des 1. WT nach dem ÜT |
/// | 55077 | Anmeldung erz. MaLo | NB | 11:00 des 1. WT nach dem ÜT |
/// | 55004 | Abmeldung (Lieferende von LF an NB) | NB | 06:00 des 1. WT nach dem ÜT |
/// | 55007 | Ankündigung der Beendigung der Zuordnung | LF | 05:00 des 1. WT nach dem ÜT |
/// | 55010 | Anfrage zur Beendigung der Zuordnung | LFA | 09:00 des 1. WT nach dem ÜT |
/// | 55016 | Kündigung | LFA | Ablauf des 1. WT nach dem ÜT |
/// | 55607 | Ankündigung Zuordnung LF (erz. MaLo / Tranche) | LFN | 15:00 Uhr am ÜT |
/// | 55600 | Anmeldung neuer verb. MaLo (Neuanlage) | NB | 00:00 des 61. WT nach dem ÜT |
/// | 55601 | Anmeldung neuer erz. MaLo (Neuanlage) | NB | 00:00 des 61. WT nach dem ÜT |
/// | 17115 | Sperrauftrag | NB | spätester ÜT ist der 1. WT nach dem ÜT |
/// | 17117 | Entsperrauftrag | NB | spätester ÜT ist der 1. WT nach dem ÜT |
/// | 39000 | Stornierung Sperr-/Entsperrauftrag | NB | spätester ÜT ist der 1. WT nach dem ÜT |
/// | 17116 | Anfrage Sperrung (NB → MSB) | MSB | spätester ÜT ist der 3. WT nach dem ÜT |
/// | 17102 | Anfrage von Werten (LF → MSB, GPKE Teil 4) | MSB | spätester ÜZ ist 1 WT nach dem ÜZ |
/// | 55156 | Rückmeldung/Bestellung Abr.-Daten BK-Abr. verb. MaLo | NB | 2. WT nach dem ÜT |
/// | 55673 | Rückmeldung/Bestellung Abr.-Daten BK-Abr. erz. MaLo | NB | 2. WT nach dem ÜT |
/// | 55220 | Rückmeldung/Bestellung Abr.-Daten NN-Abr. | NB | 2. WT nach dem ÜT |
/// | 55614 | Rückmeldung/Bestellung Abr.-Daten BK-Abr. verb. MaLo (ÜNB → NB) | NB | 2. WT nach dem ÜT |
/// | 55675 | Rückmeldung/Bestellung Abr.-Daten BK-Abr. erz. MaLo (ÜNB → NB) | NB | 2. WT nach dem ÜT |
/// | 55109 | Stammdatenänderung vom LF (Änderung der MaLo) | NB | 2. WT nach dem ÜT |
/// | 55230 | Änderung Blindabr.-Daten der NeLo (LF → NB) | NB | 2. WT nach dem ÜT |
/// | 55693 | Änderung Daten der TR (LF → NB) | NB | 2. WT nach dem ÜT |
/// | 55557 | Änderung MSB-Abrechnungsdaten der MaLo (MSB → NB) | NB | 2. WT nach dem ÜT |
/// | 55639–55643 | Stammdatenänderung vom MSB (NeLo/MaLo/SR/Tranche/MeLo) | NB | 2. WT nach dem ÜT |
/// | 55173 / 55175 | Änderung der Lokationsbündelstruktur (NB → MSB / LF) | MSB / LF | 2. WT nach dem ÜT |
///
/// **17102 is keyed for Strom.** The Sparte Gas files the same PID as the
/// Geschäftsdatenanfrage vom LF an den NB, answered „spätestens bis zum Ablauf
/// des 10. Werktags nach Eingang" (GeLi Gas 3.0 Kap. 4.4, S. 14). No Gas
/// receiver of 17102 exists; one that is built resolves its window from the
/// Sparte rather than from this row.
///
/// **The Neuanlage window is not a mistake.** `E_0608` Prüfschritte 110 and 590
/// make the identification of a newly commissioned Marktlokation a *daily*
/// re-check for up to 60 Werktage before the NB may answer `A07` / `A16`, so
/// GPKE Teil 2 Kap. 2.2.2 states the answer window as „spätester ÜZ ist 00:00 Uhr
/// des 61. WT nach dem ÜT". A 24-hour deadline on that process manufactures a
/// rejection roughly three months early.
pub const GPKE: &[AntwortObligation] = &[
    AntwortObligation {
        trigger_pid: 55_173,
        name: "Änderung der Lokationsbündelstruktur (NB → MSB)",
        answered_by: "MSB",
        antwort_pids: (55_177, 55_177),
        ebd: None,
        frist: FristShape::EndOfWerktag(STAMMDATEN_RUECKMELDUNG_WERKTAGE),
        family: Family::Gpke,
        source: "BK6-22-024 Anlage 1d (GPKE Teil 4) Kap. 1.4.2 Prozessschritt 5 — spätester ÜT ist \
                 der 2. WT nach dem ÜT von Nr. 4",
    },
    AntwortObligation {
        trigger_pid: 55_175,
        name: "Änderung der Lokationsbündelstruktur (NB → LF)",
        answered_by: "LF",
        antwort_pids: (55_180, 55_180),
        ebd: None,
        frist: FristShape::EndOfWerktag(STAMMDATEN_RUECKMELDUNG_WERKTAGE),
        family: Family::Gpke,
        source: "BK6-22-024 Anlage 1d (GPKE Teil 4) Kap. 1.4.2 Prozessschritt 2 — spätester ÜT ist \
                 der 2. WT nach dem ÜT von Nr. 1",
    },
    AntwortObligation {
        trigger_pid: 55_001,
        name: "Anmeldung verb. Marktlokation (Lieferbeginn)",
        answered_by: "NB",
        antwort_pids: CONSUMPTION_REGISTRATION_ANSWER_PIDS,
        ebd: Some("E_0622"),
        frist: FristShape::WerktagAt {
            werktage: 1,
            at: at(11),
        },
        family: Family::Gpke,
        source: "BK6-24-174 GPKE Teil 2, SD Lieferbeginn Prozessschritte 5/6",
    },
    AntwortObligation {
        trigger_pid: 55_077,
        name: "Anmeldung erz. Marktlokation (Lieferbeginn)",
        answered_by: "NB",
        antwort_pids: GENERATION_REGISTRATION_ANSWER_PIDS,
        ebd: Some("E_0622"),
        frist: FristShape::WerktagAt {
            werktage: 1,
            at: at(11),
        },
        family: Family::Gpke,
        source: "BK6-24-174 GPKE Teil 2, SD Lieferbeginn Prozessschritte 5/6",
    },
    AntwortObligation {
        trigger_pid: 55_004,
        name: "Abmeldung (Lieferende von LF an NB)",
        answered_by: "NB",
        antwort_pids: DEREGISTRATION_ANSWER_PIDS,
        ebd: Some("E_0607"),
        frist: FristShape::WerktagAt {
            werktage: 1,
            at: at(6),
        },
        family: Family::Gpke,
        source: "BK6-24-174 GPKE Teil 2, SD Lieferende von LF an NB Prozessschritte 2/3",
    },
    AntwortObligation {
        trigger_pid: 55_007,
        name: "Ankündigung der Beendigung der Zuordnung (Lieferende von NB an LF)",
        answered_by: "LF",
        antwort_pids: END_OF_SUPPLY_ANSWER_PIDS,
        ebd: Some("E_0609"),
        frist: FristShape::WerktagAt {
            werktage: 1,
            at: at(5),
        },
        family: Family::Gpke,
        source: "BK6-24-174 GPKE Teil 2, SD Lieferende von NB an LF Prozessschritt 2",
    },
    AntwortObligation {
        trigger_pid: 55_010,
        name: "Anfrage zur Beendigung der Zuordnung",
        answered_by: "LFA",
        antwort_pids: ASSIGNMENT_TERMINATION_ANSWER_PIDS,
        ebd: Some("E_0624"),
        frist: FristShape::WerktagAt {
            werktage: 1,
            at: at(9),
        },
        family: Family::Gpke,
        source: "BK6-24-174 GPKE Teil 2, SD Lieferbeginn Prozessschritt 4",
    },
    AntwortObligation {
        trigger_pid: 55_013,
        name: "Zuordnung Ersatz-/Grundversorgung",
        answered_by: "E/G",
        antwort_pids: EOG_REGISTRATION_ANSWER_PIDS,
        ebd: Some("E_0615"),
        // GPKE Teil 2 states two windows for this step, selected by a date in
        // the payload: „spätester ÜZ ist 15:00 Uhr **am ÜT**" when the
        // Zuordnungsbeginn is in the future, and 15:00 Uhr des 1. WT nach dem
        // ÜT when it is not. Only the tighter one is safe to publish from a
        // table keyed on the PID alone — a queue sized by the looser window
        // reports a lapsed Frist as still running, which is the failure mode
        // this module exists to prevent. The Gas twin (44013) is a plain
        // 2-Werktage window and is listed separately.
        frist: FristShape::SameDayAt(at(15)),
        family: Family::Gpke,
        source: "BK6-24-174 GPKE Teil 2 Kap. 2.3.2.2 SD „Beginn der Ersatz-/Grundversorgung\" \
                 Nr. 2 Fall I — „Unverzüglich, jedoch spätester ÜZ ist 15:00 Uhr am ÜT von \
                 Nr. 1\" (Fall II, Zuordnungsbeginn nicht in der Zukunft: 15:00 Uhr des \
                 1. WT nach dem ÜT)",
    },
    AntwortObligation {
        trigger_pid: 55_607,
        name: "Ankündigung der Zuordnung des LF zur Marktlokation bzw. Tranche",
        answered_by: "LFN",
        antwort_pids: (
            GENERATION_ASSIGNMENT_CONFIRMATION_PID,
            GENERATION_ASSIGNMENT_REFUSAL_PID,
        ),
        // Four Anwendungsfälle, four EBDs (`E_0603`–`E_0606`), one window. The
        // table names the first; `mako_pruefung::codes::EBD_ZUORDNUNG_LF` holds
        // all four, and the inbound message names the one it wants answered.
        ebd: Some("E_0603"),
        // Same two-window shape as the Ersatz-/Grundversorgung above, and the
        // same reason to publish the tighter one: keyed on the PID alone this
        // table cannot see whether the Zuordnungsbeginn is in the future.
        //
        // Missing it is not a lapsed obligation but a **balancing-circle
        // assignment**: Prozessschritt 3 has the NB assign the LFN to the
        // Marktlokation „aufgrund fehlender Antwort" anyway, using whatever BK
        // the LFN once communicated. Silence is consent here.
        frist: FristShape::SameDayAt(at(15)),
        family: Family::Gpke,
        source: "BK6-24-174 GPKE Teil 2 Kap. 2.4.2.2–2.4.2.5 SD „Herstellung einer 100% \
                 LF-Zuordnung zu einer erzeugenden Marktlokation\" Nr. 2 — „Unverzüglich, \
                 jedoch spätester ÜZ ist 15:00 Uhr am ÜT von Nr. 1\" (Fall II, \
                 Zuordnungsbeginn nicht in der Zukunft: 15:00 Uhr des 1. WT nach dem ÜT); \
                 Nr. 3 ordnet den LFN bei fehlender Antwort ohne weitere Rückfrage zu",
    },
    AntwortObligation {
        trigger_pid: 55_016,
        name: "Kündigung",
        answered_by: "LFA",
        antwort_pids: SUPPLIER_TERMINATION_ANSWER_PIDS,
        ebd: Some("E_0614"),
        frist: FristShape::EndOfWerktag(1),
        family: Family::Gpke,
        source: "BK6-24-174 GPKE Teil 2, SD Kündigung Prozessschritt 2",
    },
    AntwortObligation {
        trigger_pid: 55_600,
        name: "Anmeldung neuer verbrauchender Marktlokation (Neuanlage)",
        answered_by: "NB",
        antwort_pids: NEW_CONSUMPTION_ANSWER_PIDS,
        ebd: Some("E_0608"),
        frist: FristShape::WerktagAt {
            werktage: NEUANLAGE_WERKTAGE,
            at: at(0),
        },
        family: Family::Gpke,
        source: "BK6-24-174 GPKE Teil 2 Kap. 2.2.2, SD Neuanlage Prozessschritte 2/3 — \
                 „spätester ÜZ ist 00:00 Uhr des 61. WT nach dem ÜT von Nr. 1\"",
    },
    AntwortObligation {
        trigger_pid: 55_601,
        name: "Anmeldung neuer erzeugender Marktlokation (Neuanlage)",
        answered_by: "NB",
        antwort_pids: NEW_GENERATION_ANSWER_PIDS,
        ebd: Some("E_0608"),
        frist: FristShape::WerktagAt {
            werktage: NEUANLAGE_WERKTAGE,
            at: at(0),
        },
        family: Family::Gpke,
        source: "BK6-24-174 GPKE Teil 2 Kap. 2.2.2, SD Neuanlage Prozessschritte 2/3",
    },
    AntwortObligation {
        trigger_pid: 17_115,
        name: "Sperrauftrag (Unterbrechung der Anschlussnutzung)",
        answered_by: "NB",
        antwort_pids: (19_116, 19_117),
        ebd: Some("E_0470"),
        frist: FristShape::EndOfWerktag(1),
        family: Family::Gpke,
        source: "BK6-24-174 GPKE Teil 2 Kap. 3.5.1.2 Prozessschritt 2 — „spätester ÜT ist der \
                 1. WT nach dem ÜT von Nr. 1\"; Gas: BDEW-AWH Sperrprozesse Gas V1.0 \
                 Kap. 3.2.2 Nr. 2 (S. 9)",
    },
    AntwortObligation {
        trigger_pid: 17_117,
        name: "Entsperrauftrag (Wiederherstellung der Anschlussnutzung)",
        answered_by: "NB",
        antwort_pids: (19_116, 19_117),
        ebd: Some("E_0497"),
        frist: FristShape::EndOfWerktag(1),
        family: Family::Gpke,
        source: "BK6-24-174 GPKE Teil 2 Kap. 3.5.2.2 Prozessschritt 2 — „spätester ÜT ist der \
                 1. WT nach dem ÜT von Nr. 1\"; Gas: BDEW-AWH Sperrprozesse Gas V1.0 \
                 Kap. 3.3.2 Nr. 2 (S. 17)",
    },
    AntwortObligation {
        trigger_pid: 39_000,
        name: "Stornierung eines Sperr-/Entsperrauftrags",
        answered_by: "NB",
        antwort_pids: (19_128, 19_129),
        ebd: Some("E_0468"),
        frist: FristShape::EndOfWerktag(1),
        family: Family::Gpke,
        source: "BK6-24-174 GPKE Teil 2 Kap. 3.5.3.2 Prozessschritt 2 — „spätester ÜT ist der \
                 1. WT nach dem ÜT\"; Gas: BDEW-AWH Sperrprozesse Gas V1.0 Kap. 3.4.2 \
                 Nr. 2 (S. 23)",
    },
    AntwortObligation {
        trigger_pid: 17_116,
        name: "Anfrage Sperrung an den MSB",
        answered_by: "MSB",
        antwort_pids: MSB_SUSPENSION_ANSWER_PIDS,
        ebd: None,
        frist: FristShape::EndOfWerktag(3),
        family: Family::Gpke,
        source: "BK6-24-174 GPKE Teil 2 Kap. 3.5.1.2 Prozessschritt 4 — „spätester ÜT ist der \
                 3. WT nach dem ÜT von Nr. 3\"; Fristverstreichen gilt als Zustimmung. Gas: \
                 BDEW-AWH Sperrprozesse Gas V1.0 Kap. 3.2.2 Nr. 4 (S. 11), dieselbe Frist \
                 und dieselbe Folge",
    },
    AntwortObligation {
        trigger_pid: 17_102,
        name: "Anfrage von Werten (Geschäftsdatenanfrage an den MSB)",
        answered_by: "MSB",
        // The values ride MSCONS under several PIDs; 19102 is the Ablehnung.
        antwort_pids: (WERTE_REFUSAL_PID, WERTE_REFUSAL_PID),
        ebd: None,
        frist: FristShape::EndOfWerktag(GESCHAEFTSDATENANFRAGE_WERKTAGE),
        family: Family::Gpke,
        source: "BK6-22-024 GPKE Teil 4 Kap. 3.2 Nr. 4 (S. 30) — „Unverzüglich, jedoch \
                 spätester ÜZ ist 1 WT nach dem ÜZ von Nr. 3\"",
    },
    AntwortObligation {
        trigger_pid: 55_156,
        name: "Rückmeldung / Bestellung Abrechnungsdaten Bilanzkreisabrechnung (verb. MaLo)",
        answered_by: "NB",
        antwort_pids: (21_047, 21_047),
        ebd: Some("E_0595"),
        frist: FristShape::EndOfWerktag(ABRECHNUNGSDATEN_WERKTAGE),
        family: Family::Gpke,
        source: "BK6-24-174 GPKE Teil 2 Kap. 3.1.2.2 / 3.1.3.2 — Bearbeitungsstand \
                 „spätester ÜT ist der 2. WT nach dem ÜT\"",
    },
    AntwortObligation {
        trigger_pid: 55_673,
        name: "Rückmeldung / Bestellung Abrechnungsdaten Bilanzkreisabrechnung (erz. MaLo)",
        answered_by: "NB",
        antwort_pids: (21_047, 21_047),
        ebd: Some("E_0595"),
        frist: FristShape::EndOfWerktag(ABRECHNUNGSDATEN_WERKTAGE),
        family: Family::Gpke,
        source: "BK6-24-174 GPKE Teil 2 Kap. 3.1.2.2 / 3.1.3.2",
    },
    AntwortObligation {
        trigger_pid: 55_220,
        name: "Rückmeldung / Bestellung Abrechnungsdaten Netznutzungsabrechnung",
        answered_by: "NB",
        antwort_pids: (21_047, 21_047),
        ebd: Some("E_0595"),
        frist: FristShape::EndOfWerktag(ABRECHNUNGSDATEN_WERKTAGE),
        family: Family::Gpke,
        source: "BK6-24-174 GPKE Teil 2 Kap. 3.1.1.2 / 3.1.3.2",
    },
    AntwortObligation {
        trigger_pid: 55_614,
        name: "Rückmeldung / Bestellung Abrechnungsdaten Bilanzkreisabrechnung vom ÜNB (verb. MaLo)",
        answered_by: "NB",
        antwort_pids: (21_047, 21_047),
        // Two trees: `E_0618` on a Qualitätsrückmeldung, `E_0613` on a
        // Bestellung (IFTSTA AHB 2.1 Kap. 7.7, S. 62).
        ebd: None,
        frist: FristShape::EndOfWerktag(ABRECHNUNGSDATEN_WERKTAGE),
        family: Family::Gpke,
        source: "BK6-24-174 GPKE Teil 2 Kap. 3.1.2.2 Nr. 6 (S. 76) / 3.1.3.3 Nr. 2 (S. 82) — \
                 Bearbeitungsstand „spätester ÜT ist der 2. WT nach dem ÜT\"",
    },
    AntwortObligation {
        trigger_pid: 55_675,
        name: "Rückmeldung / Bestellung Abrechnungsdaten Bilanzkreisabrechnung vom ÜNB (erz. MaLo)",
        answered_by: "NB",
        antwort_pids: (21_047, 21_047),
        ebd: None,
        frist: FristShape::EndOfWerktag(ABRECHNUNGSDATEN_WERKTAGE),
        family: Family::Gpke,
        source: "BK6-24-174 GPKE Teil 2 Kap. 3.1.2.2 Nr. 6 (S. 76) / 3.1.3.3 Nr. 2 (S. 82)",
    },
    AntwortObligation {
        trigger_pid: 55_109,
        name: "Stammdatenänderung vom LF — Daten der Marktlokation",
        answered_by: "NB",
        antwort_pids: (55_137, 55_137),
        ebd: Some("E_0410"),
        frist: FristShape::EndOfWerktag(STAMMDATEN_RUECKMELDUNG_WERKTAGE),
        family: Family::Gpke,
        source: "BK6-22-024 Anlage 1d (GPKE Teil 4) Kap. 1.4.3 Prozessschritt 2 — „spätester ÜT ist der \
                 2. WT nach dem ÜT von Nr. 1\"",
    },
    AntwortObligation {
        trigger_pid: 55_230,
        name: "Stammdatenänderung vom LF — Blindarbeits-Abrechnungsdaten der Netzlokation",
        answered_by: "NB",
        antwort_pids: (55_232, 55_232),
        ebd: Some("E_0410"),
        frist: FristShape::EndOfWerktag(STAMMDATEN_RUECKMELDUNG_WERKTAGE),
        family: Family::Gpke,
        source: "BK6-22-024 Anlage 1d (GPKE Teil 4) Kap. 1.4.3 Prozessschritt 2",
    },
    AntwortObligation {
        trigger_pid: 55_693,
        name: "Stammdatenänderung vom LF — Daten der Technischen Ressource",
        answered_by: "NB",
        antwort_pids: (55_694, 55_694),
        ebd: Some("E_0410"),
        frist: FristShape::EndOfWerktag(STAMMDATEN_RUECKMELDUNG_WERKTAGE),
        family: Family::Gpke,
        source: "BK6-22-024 Anlage 1d (GPKE Teil 4) Kap. 1.4.3 Prozessschritt 2",
    },
    AntwortObligation {
        trigger_pid: 55_557,
        name: "Stammdatenänderung vom MSB — MSB-Abrechnungsdaten der Marktlokation",
        answered_by: "NB",
        antwort_pids: (55_559, 55_559),
        ebd: Some("E_0415"),
        frist: FristShape::EndOfWerktag(STAMMDATEN_RUECKMELDUNG_WERKTAGE),
        family: Family::Gpke,
        source: "BK6-22-024 Anlage 1d (GPKE Teil 4) Kap. 1.4.4 Prozessschritt 2",
    },
    // 55555 carries two Use-Cases of GPKE Teil 4 under one Prüfidentifikator —
    // the Rückmeldung auf eine Änderung 55553 (Kap. 1.4.4 Prozessschritte 2/5/8,
    // answered in 2 WT) and the Bestellung einer Änderung (Kap. 1.5.4
    // Prozessschritte 1/3/5, answered in 10 WT). Nothing in the message says
    // which: only a preceding 55553 distinguishes them. A PID-keyed table has
    // to pick one, and only the tighter one is safe — publishing 10 WT would
    // report a lapsed 2-WT Frist as still running for eight Werktage.
    //
    // Both are answered by the IFTSTA 21047 Bearbeitungsstand, so the pair is
    // the same PID twice, as it is for every Bearbeitungsstand row above.
    AntwortObligation {
        trigger_pid: 55_555,
        name: "Anfrage Daten der individuellen Bestellung",
        answered_by: "MSB",
        antwort_pids: (21_047, 21_047),
        ebd: Some("E_0632"),
        frist: FristShape::EndOfWerktag(STAMMDATEN_RUECKMELDUNG_WERKTAGE),
        family: Family::Gpke,
        source: "BK6-22-024 Anlage 1d (GPKE Teil 4) Kap. 1.4.4 Prozessschritt 3 — „spätester ÜT ist der 2. WT \
                 nach dem ÜT von Nr. 2\" (the Bestellung variant, Kap. 1.5.4 Prozessschritt 2, \
                 has 10 WT; the tighter window is the one a PID-keyed table may publish)",
    },
    AntwortObligation {
        trigger_pid: 55_639,
        name: "Stammdatenänderung vom MSB — Daten der Netzlokation",
        answered_by: "NB",
        antwort_pids: (55_644, 55_644),
        ebd: Some("E_0415"),
        frist: FristShape::EndOfWerktag(STAMMDATEN_RUECKMELDUNG_WERKTAGE),
        family: Family::Gpke,
        source: "BK6-22-024 Anlage 1d (GPKE Teil 4) Kap. 1.4.4 Prozessschritt 2",
    },
    AntwortObligation {
        trigger_pid: 55_640,
        name: "Stammdatenänderung vom MSB — Daten der Marktlokation",
        answered_by: "NB",
        antwort_pids: (55_645, 55_645),
        ebd: Some("E_0415"),
        frist: FristShape::EndOfWerktag(STAMMDATEN_RUECKMELDUNG_WERKTAGE),
        family: Family::Gpke,
        source: "BK6-22-024 Anlage 1d (GPKE Teil 4) Kap. 1.4.4 Prozessschritt 2",
    },
    AntwortObligation {
        trigger_pid: 55_641,
        name: "Stammdatenänderung vom MSB — Daten der Steuerbaren Ressource",
        answered_by: "NB",
        antwort_pids: (55_646, 55_646),
        ebd: Some("E_0415"),
        frist: FristShape::EndOfWerktag(STAMMDATEN_RUECKMELDUNG_WERKTAGE),
        family: Family::Gpke,
        source: "BK6-22-024 Anlage 1d (GPKE Teil 4) Kap. 1.4.4 Prozessschritt 2",
    },
    AntwortObligation {
        trigger_pid: 55_642,
        name: "Stammdatenänderung vom MSB — Daten der Tranche",
        answered_by: "NB",
        antwort_pids: (55_647, 55_647),
        ebd: Some("E_0415"),
        frist: FristShape::EndOfWerktag(STAMMDATEN_RUECKMELDUNG_WERKTAGE),
        family: Family::Gpke,
        source: "BK6-22-024 Anlage 1d (GPKE Teil 4) Kap. 1.4.4 Prozessschritt 2",
    },
    AntwortObligation {
        trigger_pid: 55_643,
        name: "Stammdatenänderung vom MSB — Daten der Messlokation",
        answered_by: "NB",
        antwort_pids: (55_648, 55_648),
        ebd: Some("E_0415"),
        frist: FristShape::EndOfWerktag(STAMMDATEN_RUECKMELDUNG_WERKTAGE),
        family: Family::Gpke,
        source: "BK6-22-024 Anlage 1d (GPKE Teil 4) Kap. 1.4.4 Prozessschritt 2",
    },
    AntwortObligation {
        trigger_pid: 35_004,
        name: "Anfrage einer Konfiguration (REQOTE)",
        answered_by: "MSB",
        antwort_pids: (15_004, PRICE_REQUEST_REFUSAL_PID),
        // Two trees on one PID: `E_0524` when the NB asked, `E_0531` when the
        // LF did. The PID cannot pick between them, so none is named here.
        ebd: None,
        frist: FristShape::EndOfWerktag(KONFIGURATIONSANGEBOT_WERKTAGE),
        family: Family::Gpke,
        source: "BK6-24-174 Anlage 1c (GPKE Teil 3) Kap. 1.3.3.2 / 1.3.3.3 Prozessschritt 2 — 2 Werktage",
    },
];

/// GeLi Gas — every inbound PID whose answer Frist the Festlegung quantifies.
///
/// | PID | Process | Answerer | Frist |
/// |---|---|---|---|
/// | PID | Process | Answerer | Frist |
/// |---|---|---|---|
/// | 44001 | Anmeldung NN (Lieferbeginn) | NB | Ablauf des 4. WT |
/// | 44004 | Abmeldung NN (Lieferende) | NB | Ablauf des 3. WT |
/// | 44007 | Abmeldung NN vom NB (Lieferende von NB an LF) | LF | Ablauf des 3. WT |
/// | 44010 | Abmeldeanfrage des NB | LFA | Ablauf des 3. WT |
/// | 44013 | Zuordnung Ersatz-/Grundversorgung | E/G | Ablauf des 2. WT |
/// | 44016 | Kündigung beim Altlieferanten | LFA | Ablauf des 3. WT |
///
/// The Änderungsmeldung zur Bestandsliste (44020) has no quantified Frist — it
/// is set per Netzbetreiber under Kap. 2.6 — so it is absent here: *unknown*,
/// never *unbounded*.
pub const GELI_GAS: &[AntwortObligation] = &[
    AntwortObligation {
        trigger_pid: 44_001,
        name: "Anmeldung NN (Lieferbeginn)",
        answered_by: "NB",
        antwort_pids: (44_002, 44_003),
        ebd: Some("E_3005"),
        frist: FristShape::EndOfWerktag(4),
        family: Family::GeliGas,
        source: "GeLi Gas 3.0 Kap. 3.2.3 — „spätestens bis zum Ablauf des 4. Werktages nach \
                 Eingang der Anmeldung\". The AWH GeLi Gas V1.2 Kap. 2.5.2 Nr. 5 refines this \
                 into two branches; see `gas_lieferbeginn_antwort_nach_abmeldeanfrage` for the \
                 sub-window that usually binds first.",
    },
    AntwortObligation {
        trigger_pid: 44_004,
        name: "Abmeldung NN (Lieferende)",
        answered_by: "NB",
        antwort_pids: (44_005, 44_006),
        ebd: Some("E_3019"),
        frist: FristShape::EndOfWerktag(3),
        family: Family::GeliGas,
        source: "GeLi Gas 3.0 Kap. 3.2.2 — „spätestens jedoch bis zum Ablauf des 3. Werktags \
                 nach Eingang der Abmeldung\"",
    },
    AntwortObligation {
        trigger_pid: 44_007,
        name: "Abmeldung NN vom NB (Lieferende von NB an LF)",
        answered_by: "LF",
        antwort_pids: (44_008, 44_009),
        ebd: Some("E_3002"),
        frist: FristShape::EndOfWerktag(3),
        family: Family::GeliGas,
        source: "AWH GeLi Gas 2.0 Kap. 2.3.2 SD „Lieferende von NB an LF\" Nr. 2 — \
                 „Unverzüglich, jedoch spätestens bis zum Ablauf des 3. WT nach Eingang \
                 der Abmeldung\"",
    },
    AntwortObligation {
        trigger_pid: 44_010,
        name: "Abmeldeanfrage des NB",
        answered_by: "LFA",
        antwort_pids: (44_011, 44_012),
        ebd: Some("E_3020"),
        frist: FristShape::EndOfWerktag(3),
        family: Family::GeliGas,
        source: "AWH GeLi Gas 2.0 Kap. 2.5.2 SD „Lieferbeginn\" Nr. 4 — „Beantwortung der \
                 Abmeldeanfrage: Unverzüglich, jedoch Ablauf des 3. WT\"",
    },
    AntwortObligation {
        trigger_pid: 44_013,
        name: "Zuordnung Ersatz-/Grundversorgung",
        answered_by: "E/G",
        antwort_pids: (44_014, 44_015),
        ebd: Some("E_3008"),
        frist: FristShape::EndOfWerktag(2),
        family: Family::GeliGas,
        source: "GeLi Gas 3.0 Kap. 3.3.2 — „spätestens bis zum Ablauf des 2. Werktages\"",
    },
    AntwortObligation {
        trigger_pid: 44_016,
        name: "Kündigung beim Altlieferanten",
        answered_by: "LFA",
        antwort_pids: (44_017, 44_018),
        ebd: Some("E_3001"),
        frist: FristShape::EndOfWerktag(3),
        family: Family::GeliGas,
        source: "GeLi Gas 3.0 Kap. 3.1 — „spätestens jedoch bis zum Ablauf des 3. Werktages \
                 nach Eingang der Kündigung\"",
    },
    AntwortObligation {
        trigger_pid: 17_101,
        name: "Geschäftsdatenanfrage Gas vom LF (Anfrage Stammdaten Marktlokation)",
        answered_by: "NB",
        // UTILMD 44035 or the ORDRSP 19101 — Anwendungsübersicht 4.0 lfd. Nr.
        // 38500 / 38510.
        antwort_pids: (44_035, STAMMDATEN_REFUSAL_PID),
        ebd: None,
        frist: FristShape::EndOfWerktag(GESCHAEFTSDATENANFRAGE_GAS_WERKTAGE),
        family: Family::GeliGas,
        source: "GeLi Gas 3.0 Kap. 4.4 (S. 14) — „spätestens bis zum Ablauf des 10. Werktags \
                 nach Eingang der Geschäftsdatenanfrage\"",
    },
    AntwortObligation {
        trigger_pid: 17_126,
        name: "Geschäftsdatenanfrage Gas vom MSB (Anfrage Stammdaten Messlokation)",
        answered_by: "NB",
        // UTILMD 44060 or the ORDRSP 19101 — Anwendungsübersicht 4.0 lfd. Nr.
        // 38580 / 38570.
        antwort_pids: (44_060, STAMMDATEN_REFUSAL_PID),
        ebd: None,
        frist: FristShape::EndOfWerktag(GESCHAEFTSDATENANFRAGE_GAS_WERKTAGE),
        family: Family::GeliGas,
        source: "GeLi Gas 3.0 Kap. 4.4 (S. 14) — „spätestens bis zum Ablauf des 10. Werktags \
                 nach Eingang der Geschäftsdatenanfrage\"",
    },
];

/// The Gas Lieferbeginn answer window that runs from the **LFA's answer**, not
/// from the Anmeldung.
///
/// [`GELI_GAS`] publishes 44001 as „Ablauf des 4. Werktags nach Eingang der
/// Anmeldung", which is what GeLi Gas 3.0 Kap. 3.2.3 says and what a table keyed
/// on the Prüfidentifikator alone can state. The AWH GeLi Gas V1.2 Kap. 2.5.2
/// Nr. 5 splits that into two branches, and in the branch that actually occurs
/// on a Lieferantenwechsel the binding window is far tighter:
///
/// | Branch | Window | Cap |
/// |---|---|---|
/// | An Abmeldeanfrage was sent | **24 h nach Eingang der „Beantwortung der Abmeldeanfrage"** (Nr. 4) | Ablauf des 4. WT nach Prozessschritt 2 |
/// | No Abmeldeanfrage was sent | 24 h nach der Prüfung | Ablauf des 4. WT nach Eingang der Anmeldung |
/// | The LFA never answers | der WT nach dem 3. WT nach Versand von Prozessschritt 2 | — |
///
/// An LFA that answers on the first Werktag therefore leaves the GNB one day,
/// not four. Nothing in the 44001 message says which branch it is in — that
/// depends on whether the MaLo was still assigned — so the table cannot publish
/// this window, and a caller that *knows* it sent an Abmeldeanfrage must ask for
/// it here.
///
/// „Ist der Folgetag kein WT, so bezieht sich die Frist auf den nächstfolgenden
/// WT": the 24 hours are wall-clock, but a due instant that lands on a Saturday
/// moves to the same clock time on the next Werktag rather than being
/// unreachable.
///
/// # Example
///
/// ```rust
/// use mako_fristen::{HolidayCalendar, antwort};
/// use time::macros::datetime;
///
/// // LFA answers Friday 14:00 → 24 h is Saturday, which is not a Werktag,
/// // so the GNB has until Monday 14:00.
/// let lfa_antwort = datetime!(2026-03-06 14:00 UTC);
/// let due = antwort::gas_lieferbeginn_antwort_nach_abmeldeanfrage(
///     lfa_antwort,
///     HolidayCalendar::BdewMaKo,
/// );
/// assert_eq!(due.date(), time::macros::date!(2026 - 03 - 09));
/// ```
#[must_use]
pub fn gas_lieferbeginn_antwort_nach_abmeldeanfrage(
    lfa_antwort_eingang: OffsetDateTime,
    cal: HolidayCalendar,
) -> OffsetDateTime {
    let berlin =
        (lfa_antwort_eingang + Duration::hours(24)).to_timezone(timezones::db::europe::BERLIN);
    if crate::is_werktag(berlin.date(), cal) {
        return lfa_antwort_eingang + Duration::hours(24);
    }
    let werktag = crate::next_werktag(berlin.date(), cal);
    crate::berlin_at(werktag, berlin.time())
}

/// The Gas Lieferbeginn answer window when the LFA lets its own window lapse.
///
/// „Bei Ausbleiben der ‚Beantwortung der Abmeldeanfrage' am WT nach dem 3. WT
/// nach Versand von Prozessschritt 2" (AWH GeLi Gas V1.2 Kap. 2.5.2 Nr. 5) —
/// so the GNB does not wait indefinitely for a silent Altlieferant. `versand_2`
/// is the instant the „Information über existierende Zuordnung" (44036) went
/// out, which is also when the Abmeldeanfrage was sent („zeitgleich zu
/// Prozessschritt 2", Nr. 3).
#[must_use]
pub fn gas_lieferbeginn_antwort_bei_ausbleiben(
    versand_2: OffsetDateTime,
    cal: HolidayCalendar,
) -> OffsetDateTime {
    crate::end_of_werktag_after(versand_2, 4, cal)
}

/// WiM Strom — every inbound Prüfidentifikator whose answer window Teil 1
/// states.
///
/// | Trigger | Process | Answerer | Frist | EBD |
/// |---|---|---|---|---|
/// | 55039 | Kündigung MSB | MSBA | 3 WT | `E_0200` |
/// | 55042 | Anmeldung MSB | NB | 5 WT | `E_0201` |
/// | 55051 | Abmeldung (Ende MSB) | NB | 7 WT | `E_0202` |
/// | 55168 | Verpflichtungsanfrage | gMSB | 1 WT | `E_0240` |
/// | 17002 | Weiterverpflichtung des MSB | MSBA | 1 WT | `E_0203` |
/// | 21010 / 21009 | Mitteilung über Gesamtvorgang (erfolgreich / gescheitert) | NB | 1 WT | `E_0232` |
/// | 35001 | Anforderung Geräteübernahmeangebot | MSBA | **4 WT** | — |
/// | 17001 | Bestellung Geräteübernahmeangebot | MSBA | 2 WT | `E_0247` |
/// | 17009 | Anzeige Gerätewechselabsicht | MSBA | *2 WT vor dem Termin* | `E_0204` |
/// | 35002 | Anfrage Rechnungsabwicklung über LF | MSB | 5 WT | — |
/// | 15002 | Angebot Rechnungsabwicklung über LF | LF | 8 WT | `E_0205`/`E_0208` |
/// | 17006 | Beendigung Rechnungsabwicklung über LF | Gegenseite | 8 WT | `E_0206`/`E_0209` |
/// | 35005 | Anfrage Angebot Änderung Technik | MSB | **5 WT** | — |
/// | 25001 | Berechnungsformel (UTILTS, WiM Teil 2) | MSB | 5 WT, Zustimmung on lapse | `E_0218` |
/// | 17011 | Beauftragung Änderung Technik | MSB | 10 WT | `E_0249`/`E_0250`/`E_0279`/`E_0283` ¹ |
/// | 21029 | Vorabinformation Ersteinbau iMS | **wMSB** | 3 WT | `E_0233` |
/// | 17004 | Anforderung von Werten — Ablehnung (WiM Teil 2) | MSB | 2 WT | ¹ |
/// | 17113 | Reklamation von Werten — Ablehnung (WiM Teil 2) | MSB | 3 WT | ¹ |
///
/// **The MSB-Wechsel windows are not one flat number** — 3 / 5 / 7 / 1
/// Werktage („Unverzüglich, jedoch spätester ÜT ist der *n*. WT nach dem ÜT von
/// Nr. 1"). A flat window fires early for the Kündigung and late for the
/// Abmeldung.
///
/// **Nor is the REQOTE family one window.** The four REQOTE PIDs open four
/// different Use-Cases: 35001 is the Anforderung eines Geräteübernahmeangebots
/// (Kap. 3.2.2 Nr. 2 — **4 WT**), 35002 the Rechnungsabwicklung über den LF
/// (**5 WT**), and 35005 the Angebot for a Messlokationsänderung — **5 WT**,
/// from the BDEW-AWH „Prozesse zur Änderung der Technik an Lokationen" V1.1,
/// which replaces WiM Teil 1 Kap. 3.3 from 01.10.2025 (Kap. 1, S. 3). The
/// 10 WT of that chapter answer the *Beauftragung* 17011, not the Anfrage.
///
/// 17009 is in the table for completeness but its Frist is a
/// [`Vorlauffrist`](crate::vorlauf) in disguise: „spätester ÜT ist der 2. WT
/// **vor dem Gerätewechseltermin**" (Kap. 3.1.2 Nr. 2) is anchored on a date
/// the *request* carries, not on the arrival instant, so
/// [`antwortfrist`] deliberately reports it as unknown rather than as a
/// forward window it is not. Size it with
/// [`vorlauf::vorlauf("wim.antwort-geraetewechselabsicht")`](crate::vorlauf::vorlauf).
///
/// ¹ A PID answered by several trees names none: `ebd` is `None` for 17011 and
/// 35004. 35004 is resolved by the sender's Marktrolle alone (`E_0524` NB /
/// `E_0531` LF); 17011 needs the Marktrolle **and** the ORDERS' Zuordnung zu
/// einem Objekt, because WiM Teil 1's direct Beauftragung and the AWH's
/// Bestellung nach Angebot share both the request and the answer PIDs. See
/// `mako_pruefung::msb::technik`.
///
/// **23001 has no row.** WiM Teil 2 Kap. 1.2 Nr. 2 states two windows for the
/// Störungsmeldung — 3 Werktage for a kME ohne RLM or an mME, 1 for a kME mit
/// RLM or an iMS — and the message does not say which applies. A PID-keyed
/// lookup would have to pick one; [`stoerungsmeldung_werktage`] takes the
/// Messtechnik instead.
///
/// 35003 is the ESA „Anfrage von Werten", **not** a Preisanfrage: it carries
/// its own 5-Werktage window here, and must never be routed into the
/// Preisanfrage auto-quote path — see [`ESA_WERTEANFRAGE_PID`].
pub const WIM: &[AntwortObligation] = &[
    AntwortObligation {
        trigger_pid: 25_001,
        name: "Berechnungsformel (UTILTS)",
        answered_by: "MSB",
        antwort_pids: (25_010, 25_010),
        ebd: Some("E_0218"),
        frist: FristShape::EndOfWerktag(BERECHNUNGSFORMEL_ANTWORT_WERKTAGE),
        family: Family::Wim,
        source: "WiM Strom Teil 2 Kap. 2.3.2 Nr. 2 — spätester ÜT ist der 5. WT nach dem ÜT von \
                 Nr. 1; „Verstreicht die Frist, ohne dass eine Antwort eingeht, gilt dies als \
                 Zustimmung“",
    },
    AntwortObligation {
        trigger_pid: 55_039,
        name: "Kündigung MSB",
        answered_by: "MSBA",
        antwort_pids: (55_040, 55_041),
        ebd: Some("E_0200"),
        frist: FristShape::EndOfWerktag(3),
        family: Family::Wim,
        source: "WiM Strom Teil 1 Kap. 2.2.2 Nr. 2 — 3 Werktage",
    },
    AntwortObligation {
        trigger_pid: 55_042,
        name: "Anmeldung MSB",
        answered_by: "NB",
        antwort_pids: (55_043, 55_044),
        ebd: Some("E_0201"),
        frist: FristShape::EndOfWerktag(5),
        family: Family::Wim,
        source: "WiM Strom Teil 1 Kap. 2.3.2 Nr. 2 — 5 Werktage",
    },
    AntwortObligation {
        trigger_pid: 55_051,
        name: "Abmeldung MSB (Ende Messstellenbetrieb)",
        answered_by: "NB",
        antwort_pids: (55_052, 55_053),
        ebd: Some("E_0202"),
        frist: FristShape::EndOfWerktag(7),
        family: Family::Wim,
        source: "WiM Strom Teil 1 Kap. 2.4.2 Nr. 2 — 7 Werktage",
    },
    AntwortObligation {
        trigger_pid: 55_168,
        name: "Verpflichtungsanfrage an den gMSB",
        answered_by: "gMSB",
        antwort_pids: (55_169, 55_170),
        ebd: Some("E_0240"),
        frist: FristShape::EndOfWerktag(1),
        family: Family::Wim,
        // Not Kap. 2.5: the Verpflichtungsanfrage is Prozessschritt 3 of the
        // *Ende Messstellenbetrieb*, and Kap. 2.5 („Verpflichtung gMSB") is the
        // separate Use-Case it can lead into.
        source: "WiM Strom Teil 1 Kap. 2.4.2 Nr. 4 — 1 Werktag",
    },
    AntwortObligation {
        trigger_pid: 17_002,
        name: "Weiterverpflichtung des MSB",
        answered_by: "MSBA",
        antwort_pids: (19_003, 19_004),
        ebd: Some("E_0203"),
        frist: FristShape::EndOfWerktag(1),
        family: Family::Wim,
        source: "WiM Strom Teil 1 Kap. 2.4.2 Nr. 6 — 1 Werktag",
    },
    AntwortObligation {
        trigger_pid: 21_010,
        name: "Mitteilung über Gesamtvorgang (erfolgreich)",
        answered_by: "NB",
        antwort_pids: (21_012, 21_011),
        ebd: Some("E_0232"),
        frist: FristShape::EndOfWerktag(1),
        family: Family::Wim,
        source: "WiM Strom Teil 1 Kap. 2.3.2 Nr. 8 — 1 Werktag",
    },
    AntwortObligation {
        trigger_pid: 21_009,
        name: "Mitteilung über Gesamtvorgang (gescheitert)",
        answered_by: "NB",
        // A Scheitermeldung has no positive answer: `E_0232` publishes only
        // `Z66` „MSB-Scheitermeldung liegt vor", carried by 21011.
        antwort_pids: (21_011, 21_011),
        ebd: Some("E_0232"),
        frist: FristShape::EndOfWerktag(1),
        family: Family::Wim,
        source: "WiM Strom Teil 1 Kap. 2.3.2 Nr. 8 — 1 Werktag",
    },
    AntwortObligation {
        trigger_pid: 35_001,
        name: "Anforderung Geräteübernahmeangebot (REQOTE)",
        answered_by: "MSBA",
        antwort_pids: (15_001, 15_001),
        ebd: None,
        frist: FristShape::EndOfWerktag(GERAETEUEBERNAHME_ANGEBOT_WERKTAGE),
        family: Family::Wim,
        source: "WiM Strom Teil 1 Kap. 3.2.2 Nr. 2 — 4 Werktage",
    },
    AntwortObligation {
        trigger_pid: 17_001,
        name: "Bestellung Geräteübernahmeangebot",
        answered_by: "MSBA",
        antwort_pids: (19_001, 19_002),
        ebd: Some("E_0247"),
        frist: FristShape::EndOfWerktag(2),
        family: Family::Wim,
        source: "WiM Strom Teil 1 Kap. 3.2.2 Nr. 4 — 2 Werktage",
    },
    AntwortObligation {
        trigger_pid: 35_002,
        name: "Anfrage Rechnungsabwicklung MSB über LF (REQOTE)",
        answered_by: "MSB",
        antwort_pids: (15_002, PRICE_REQUEST_REFUSAL_PID),
        ebd: Some("E_0207"),
        frist: FristShape::EndOfWerktag(RECHNUNGSABWICKLUNG_ANFRAGE_WERKTAGE),
        family: Family::Wim,
        source: "WiM Strom Teil 1 Kap. 3.6.3.6.2 Nr. 2 — 5 Werktage",
    },
    AntwortObligation {
        trigger_pid: 15_002,
        name: "Angebot zur Rechnungsabwicklung des Messstellenbetriebes über den LF",
        answered_by: "LF",
        antwort_pids: (17_005, 21_032),
        ebd: Some("E_0205"),
        frist: FristShape::EndOfWerktag(RECHNUNGSABWICKLUNG_WERKTAGE),
        family: Family::Wim,
        source: "WiM Strom Teil 1 Kap. 3.6.3.4.2 Nr. 2 — 8 Werktage",
    },
    AntwortObligation {
        trigger_pid: 17_006,
        name: "Beendigung Rechnungsabwicklung des Messstellenbetriebes über den LF",
        answered_by: "Gegenseite (LF oder MSB)",
        antwort_pids: RECHNUNGSABWICKLUNG_ANSWER_PIDS,
        ebd: Some("E_0206"),
        frist: FristShape::EndOfWerktag(RECHNUNGSABWICKLUNG_WERKTAGE),
        family: Family::Wim,
        source: "WiM Strom Teil 1 Kap. 3.6.3.5.2 Nr. 2 — 8 Werktage",
    },
    AntwortObligation {
        trigger_pid: 17_132,
        name: "Geschäftsdatenanfrage (Anfrage Stammdaten Strom)",
        answered_by: "NB",
        // UTILMD 55035 to a LF (55095 for an erz. MaLo, 55060 to a MSB) or the
        // ORDRSP 19101 — Anwendungsübersicht 4.0 lfd. Nr. 25590–25640 (S. 55).
        antwort_pids: (55_035, STAMMDATEN_REFUSAL_PID),
        ebd: None,
        frist: FristShape::EndOfWerktag(GESCHAEFTSDATENANFRAGE_WERKTAGE),
        family: Family::Gpke,
        source: "GPKE Teil 4 Kap. 3.2 Nr. 2 — spätester ÜZ ist 1 WT nach dem ÜZ der Anfrage",
    },
    AntwortObligation {
        trigger_pid: 35_005,
        name: "Anfrage Angebot Änderung Technik (REQOTE)",
        answered_by: "MSB",
        // IFTSTA AHB 2.1 ch. 6.8 pp. 36–38, E_0278 (NB) or E_0281 (LF).
        antwort_pids: (15_005, PRICE_REQUEST_REFUSAL_PID),
        ebd: None,
        frist: FristShape::EndOfWerktag(TECHNIKAENDERUNG_ANGEBOT_WERKTAGE),
        family: Family::Wim,
        source: "BDEW-AWH Änderung der Technik an Lokationen V1.1 Kap. 2.1.2 / 2.2.2 Nr. 2 (S. 8 / S. 15) — Angebot oder Ablehnung, spätester ÜT ist der 5. WT",
    },
    AntwortObligation {
        trigger_pid: 17_011,
        name: "Beauftragung Änderung der Technik an der Messlokation",
        answered_by: "MSB",
        antwort_pids: TECHNOLOGY_CHANGE_ANSWER_PIDS,
        // **Four** trees on one PID pair, and the PID picks none of them.
        // WiM Teil 1 Kap. 3.3 answers a direct Beauftragung from `E_0249` (NB)
        // or `E_0250` (LF); the AWH „Änderung der Technik an Lokationen" puts a
        // REQOTE 35005 / QUOTES 15005 round in front and answers the resulting
        // Bestellung from `E_0279` (NB) or `E_0283` (LF). The Marktrolle alone
        // separates only the columns — the rows are told apart by the ORDERS'
        // Zuordnung zu einem Objekt (`ZO-T15` against `ZG-T24`).
        // `mako_pruefung::codes::aenderung_der_technik_baum` takes both.
        ebd: None,
        frist: FristShape::EndOfWerktag(TECHNIKAENDERUNG_WERKTAGE),
        family: Family::Wim,
        source: "BDEW-AWH Änderung der Technik an Lokationen V1.1 Kap. 2.1.2 / 2.2.2 Nr. 4 (S. 9) — Antwort auf Bestellung; WiM Strom Teil 1 Kap. 3.3.1.2 Nr. 2 — 10 Werktage",
    },
    AntwortObligation {
        trigger_pid: ERSTEINBAU_VORABINFORMATION_PID,
        name: "Vorabinformation zum Ersteinbau eines iMS in eine bestehende Messlokation",
        answered_by: "wMSB",
        antwort_pids: (21_030, 21_031),
        ebd: Some("E_0233"),
        frist: FristShape::EndOfWerktag(ERSTEINBAU_ANTWORT_WERKTAGE),
        family: Family::Wim,
        source: "WiM Strom Teil 1 Kap. 3.5.2 Nr. 2 — spätester ÜT ist der 3. WT nach dem ÜT \
                 der Vorabinformation",
    },
    // ── ESA Wertebestellung (WiM Strom Teil 2 Kap. 4) ───────────────────────
    //
    // All four are answered by the MSB serving the ESA. Only the Werteanfrage
    // has its own window (5 WT); the three order-level steps share the 2-WT
    // answer window of UC 4.1 Nr. 4 / Nr. 6 and UC 4.3 Nr. 2.
    AntwortObligation {
        trigger_pid: ESA_WERTEANFRAGE_PID,
        name: "Anfrage von Werten (ESA)",
        answered_by: "MSB",
        // QUOTES AHB 1.1a ch. 4.3 pp. 15–19; IFTSTA AHB 2.1 ch. 6.8 pp. 36–38.
        antwort_pids: (15_003, PRICE_REQUEST_REFUSAL_PID),
        ebd: Some("E_0252"),
        frist: FristShape::EndOfWerktag(ESA_ANGEBOT_WERKTAGE),
        family: Family::Wim,
        source: "WiM Strom Teil 2 Kap. 4.1.2 Nr. 2 — 5 Werktage",
    },
    AntwortObligation {
        trigger_pid: 17_007,
        name: "Bestellung von Werten (ESA)",
        answered_by: "MSB",
        antwort_pids: (19_011, 19_012),
        ebd: Some("E_0256"),
        frist: FristShape::EndOfWerktag(ESA_ANTWORT_WERKTAGE),
        family: Family::Wim,
        source: "WiM Strom Teil 2 Kap. 4.1.2 Nr. 4 — 2 Werktage",
    },
    AntwortObligation {
        trigger_pid: 17_008,
        name: "Abbestellung von Werten (ESA)",
        answered_by: "MSB",
        // Same answer PIDs as the Bestellung; the `IMD+7081` on the answer is
        // what says which of the two it answers, and therefore which tree.
        antwort_pids: (19_011, 19_012),
        ebd: Some("E_0254"),
        frist: FristShape::EndOfWerktag(ESA_ANTWORT_WERKTAGE),
        family: Family::Wim,
        source: "WiM Strom Teil 2 Kap. 4.3.2 Nr. 2 — 2 Werktage",
    },
    AntwortObligation {
        trigger_pid: 39_002,
        name: "Stornierung der Bestellung von Werten (ESA)",
        answered_by: "MSB",
        antwort_pids: (19_013, 19_014),
        ebd: Some("E_0257"),
        frist: FristShape::EndOfWerktag(ESA_ANTWORT_WERKTAGE),
        family: Family::Wim,
        source: "WiM Strom Teil 2 Kap. 4.1.2 Nr. 6 — 2 Werktage",
    },
    AntwortObligation {
        trigger_pid: 17_004,
        name: "Anforderung von Werten",
        answered_by: "MSB",
        // The window binds the **Ablehnung** alone: the values themselves
        // follow the table „Darstellung der zu übermittelnden Werte", so a
        // positive answer has no PID of its own here.
        antwort_pids: (19_007, 19_007),
        // One tree per requesting role (`E_0219`–`E_0225`), so no single one.
        ebd: None,
        frist: FristShape::EndOfWerktag(WERTE_ANFORDERUNG_ABLEHNUNG_WERKTAGE),
        family: Family::Wim,
        source: "WiM Strom Teil 2 Kap. 2.6.3 / 2.6.4 Nr. 2 (S. 40 / 42) — Bearbeitungsstand \
                 bei Beendigung des Prozesses, „Unverzüglich, jedoch spätester ÜT ist der 2. WT \
                 nach dem ÜT von Nr. 1\"",
    },
    AntwortObligation {
        trigger_pid: 17_113,
        name: "Reklamation von Werten",
        answered_by: "MSB",
        // As 17004: the Frist binds the Ablehnung der Reklamation.
        antwort_pids: (19_114, 19_114),
        ebd: None,
        frist: FristShape::EndOfWerktag(WERTE_REKLAMATION_ABLEHNUNG_WERKTAGE),
        family: Family::Wim,
        source: "WiM Strom Teil 2 Kap. 2.7.3 / 2.7.4 Nr. 2 (S. 47 / 49) — Bearbeitungsstand \
                 bei Beendigung des Prozesses, „Unverzüglich, jedoch spätester ÜT ist der 3. WT \
                 nach dem ÜT von Nr. 1\"",
    },
];

/// REQOTE „Anfrage von Werten" — the ESA Werteanfrage (WiM Teil 2 Kap. 4).
///
/// Named because it must never be routed into the Preisanfrage auto-quote
/// path: it asks for a Messprodukt from Codeliste der Konfigurationen Kap. 4.6,
/// not for a `PreisblattMessung`. `mako_wim::preisanfrage::REQOTE_PIDS` holds
/// the four that are Preisanfragen, and 35003 is not among them.
pub const ESA_WERTEANFRAGE_PID: u32 = 35_003;

/// Angebot window on an ESA Werteanfrage, in Werktage
/// (WiM Strom Teil 2 Kap. 4.1.2 Nr. 2).
pub const ESA_ANGEBOT_WERKTAGE: u32 = 5;

/// Answer window on an ESA Bestellung, Stornierung or Abbestellung, in
/// Werktage (WiM Strom Teil 2 Kap. 4.1.2 Nr. 4/6, Kap. 4.3.2 Nr. 2).
pub const ESA_ANTWORT_WERKTAGE: u32 = 2;

/// The Geräteübernahmeangebot window, in Werktage
/// (WiM Strom Teil 1 Kap. 3.2.2 Nr. 2).
pub const GERAETEUEBERNAHME_ANGEBOT_WERKTAGE: u32 = 4;

/// Answer window on an Anfrage zur Rechnungsabwicklung *durch den LF*, in
/// Werktage (WiM Strom Teil 1 Kap. 3.6.3.6.2 Nr. 2).
pub const RECHNUNGSABWICKLUNG_ANFRAGE_WERKTAGE: u32 = 5;

/// Answer window on an Angebot or a Beendigung of the Rechnungsabwicklung des
/// Messstellenbetriebes über den LF, in Werktage
/// (WiM Strom Teil 1 Kap. 3.6.3.4.2 / 3.6.3.5.2 Nr. 2).
pub const RECHNUNGSABWICKLUNG_WERKTAGE: u32 = 8;

/// Answer window on a Bestellung or Beauftragung of a Messlokationsänderung
/// (Änderung der Technik), in Werktage (BDEW-AWH Änderung der Technik an
/// Lokationen V1.1 Kap. 2.1.2 / 2.2.2 Nr. 4; WiM Strom Teil 1 Kap. 3.3.1.2 Nr. 2).
pub const TECHNIKAENDERUNG_WERKTAGE: u32 = 10;

/// Answer window on a Berechnungsformel (UTILTS 25001 → 25010), in Werktage; a
/// lapse counts as Zustimmung (WiM Strom Teil 2 Kap. 2.3.2 Nr. 2).
pub const BERECHNUNGSFORMEL_ANTWORT_WERKTAGE: u32 = 5;

/// Answer window on an Anfrage for an Angebot of a Messlokationsänderung
/// (REQOTE 35005), in Werktage (BDEW-AWH Änderung der Technik an Lokationen V1.1
/// Kap. 2.1.2 / 2.2.2 Nr. 2, S. 8 / S. 15).
pub const TECHNIKAENDERUNG_ANGEBOT_WERKTAGE: u32 = 5;

/// Answer window on a Geschäftsdatenanfrage, in Werktage
/// (GPKE Teil 4 Kap. 3.2 Nr. 2/4).
///
/// One window for both legs: the Stammdaten anfrage an den NB and the Werte
/// anfrage an den MSB are stated identically.
pub const GESCHAEFTSDATENANFRAGE_WERKTAGE: u32 = 1;

/// Answer window on a Geschäftsdatenanfrage Gas (ORDERS 17101 / 17126), in
/// Werktage: „unverzüglich, jedoch spätestens bis zum Ablauf des 10. Werktags
/// nach Eingang der Geschäftsdatenanfrage" (BK7-24-01-009 Anlage Kap. 4.4,
/// S. 14).
pub const GESCHAEFTSDATENANFRAGE_GAS_WERKTAGE: u32 = 10;

/// Werktage the MSB has to **refuse** an Anforderung von Werten (ORDERS 17004)
/// — the Bearbeitungsstand bei Beendigung des Prozesses (ORDRSP 19007) of WiM
/// Strom Teil 2 Kap. 2.6.3 / 2.6.4 / 2.6.5 Nr. 2, whichever role asks.
///
/// The values themselves are not bound by it: their window is the table
/// „Darstellung der zu übermittelnden Werte". The Sparte Gas states the same
/// two Werktage for its 17004 (AWH GeLi Gas V1.2 Kap. 4.2.2.2 Nr. 2, S. 62).
pub const WERTE_ANFORDERUNG_ABLEHNUNG_WERKTAGE: u32 = 2;

/// Werktage the MSB has to **refuse** a Reklamation von Werten (ORDERS 17113)
/// — the Bearbeitungsstand bei Beendigung des Prozesses (ORDRSP 19114) of WiM
/// Strom Teil 2 Kap. 2.7.3 / 2.7.4 / 2.7.5 Nr. 2, whichever role reclaims.
pub const WERTE_REKLAMATION_ABLEHNUNG_WERKTAGE: u32 = 3;

/// Werktage the NB has to transmit Abrechnungsbrennwert and Zustandszahl after
/// the LF's Anfrage (ORDERS 17103) arrives — GeLi Gas 3.0 Kap. 4.2, AWH GeLi
/// Gas 2.0 Kap. 4.2.5 Nr. 2. See [`brennwert_zustandszahl_due`] for the second
/// bound.
pub const BRENNWERT_WERKTAGE: u32 = 10;

/// When the NB must have transmitted Abrechnungsbrennwert and Zustandszahl for
/// an Anfrage that arrived at `eingang` and asks for a Zeitspanne ending on
/// `zeitspanne_bis`.
///
/// „Die Übermittlung erfolgt spätestens 10 Werktage nach Eingang der Anfrage
/// des Lieferanten, aber nicht vor dem 10. Werktag des Monats der auf den Monat
/// folgt, in den das Ende der durch den Lieferanten zuvor mitgeteilten
/// Zeitspanne fällt" (BK7-24-01-009 GeLi Gas 3.0 Kap. 4.2). The Abrechnungs­
/// brennwert of a month exists only from that 10. Werktag on, so where it lies
/// beyond the ten Werktage after Eingang, it is the day the answer is due. A
/// flat ten Werktage therefore reports the answer late for every Anfrage about
/// the running or the previous month.
#[must_use]
pub fn brennwert_zustandszahl_due(
    eingang: OffsetDateTime,
    zeitspanne_bis: time::Date,
    cal: HolidayCalendar,
) -> OffsetDateTime {
    let nach_eingang = crate::end_of_werktag_after(eingang, BRENNWERT_WERKTAGE, cal);
    let monatsende = time::Date::from_calendar_date(
        zeitspanne_bis.year(),
        zeitspanne_bis.month(),
        zeitspanne_bis.month().length(zeitspanne_bis.year()),
    )
    .unwrap_or(zeitspanne_bis);
    let fruehester =
        crate::end_of_day_berlin(crate::add_werktage(monatsende, BRENNWERT_WERKTAGE, cal));
    nach_eingang.max(fruehester)
}

/// The NB's „Mitteilung zum weiteren Vorgehen zur Bestellung" on a Bestellung
/// einer Konfiguration vom LF, in Werktage — „Unverzüglich, jedoch spätester
/// ÜT ist der 1. WT nach dem ÜT von Nr. 1" (BK6-24-174 GPKE Teil 3 Kap. 1.3.2.2
/// Nr. 2). The Änderung des Bilanzierungsverfahrens (ORDERS 17120, Prognose­
/// grundlage) is ordered through this Use-Case (Kap. 1.1.2).
pub const KONFIGURATION_MITTEILUNG_WERKTAGE: u32 = 1;

/// Answer window on an INSRPT Störungsmeldung for a **kME ohne RLM or an mME**,
/// in Werktage (WiM Strom Teil 2 Kap. 1.2 Nr. 2).
pub const STOERUNGSMELDUNG_KME_WERKTAGE: u32 = 3;

/// Answer window on an INSRPT Störungsmeldung for a **kME mit RLM or an iMS**,
/// in Werktage (WiM Strom Teil 2 Kap. 1.2 Nr. 2).
pub const STOERUNGSMELDUNG_IMS_WERKTAGE: u32 = 1;

/// The INSRPT Störungsmeldung answer window for the Messtechnik at the
/// Messlokation.
///
/// WiM Strom Teil 2 Kap. 1.2 Nr. 2 states two numbers and the message does not
/// carry which applies — the MSB's own device registry decides it. That is why
/// 23001 has no row in [`WIM`]: a PID-keyed lookup would have to pick one, and
/// picking the longer one lets an iMS Störung run two Werktage past its window.
#[must_use]
pub const fn stoerungsmeldung_werktage(rlm_oder_ims: bool) -> u32 {
    if rlm_oder_ims {
        STOERUNGSMELDUNG_IMS_WERKTAGE
    } else {
        STOERUNGSMELDUNG_KME_WERKTAGE
    }
}

/// How a Messlokation is metered — the discriminator both INSRPT windows branch
/// on, and the only thing that decides them.
///
/// Neither the Störungsmeldung nor the Bestätigung carries it: WiM Strom Teil 2
/// states the Frist per Messtechnik and the message says nothing about the
/// device. The MSB's own registry is the source, which is why these are
/// functions of a caller-supplied classification and not a PID lookup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Messtechnik {
    /// kME ohne RLM, or an mME in Niederspannung — the slow branch.
    KmeOhneRlm,
    /// kME mit RLM, or an iMS bilanziert auf Basis von Viertelstundenwerten, in
    /// **Niederspannung**.
    RlmOderImsNs,
    /// kME mit RLM or iMS in **Mittel- oder Hochspannung** — the fast branch.
    RlmOderImsMsHs,
}

impl Messtechnik {
    /// Werktage the MSB has to answer an INSRPT Störungsmeldung (23001 →
    /// 23003/23004).
    ///
    /// WiM Strom Teil 2 Kap. 1.2 Nr. 2 splits only two ways here: everything
    /// with RLM or an iMS answers in 1 WT regardless of Spannungsebene.
    #[must_use]
    pub const fn stoerungsmeldung_werktage(self) -> u32 {
        match self {
            Self::KmeOhneRlm => STOERUNGSMELDUNG_KME_WERKTAGE,
            Self::RlmOderImsNs | Self::RlmOderImsMsHs => STOERUNGSMELDUNG_IMS_WERKTAGE,
        }
    }

    /// Werktage the MSB has to send the Ergebnisbericht (INSRPT 23008), counted
    /// from the ÜT of its own Bestätigung — **not** from the Störungsmeldung.
    ///
    /// WiM Strom Teil 2 Kap. 1.2 Nr. 7 splits three ways, and this is the one
    /// WiM window whose branch is the Spannungsebene:
    ///
    /// | Messtechnik | Frist |
    /// |---|---|
    /// | kME ohne RLM, mME (NS), iMS ohne ¼-h-Bilanzierung (NS) | **7 WT** |
    /// | kME mit RLM (NS), iMS mit ¼-h-Bilanzierung (NS) | **4 WT** |
    /// | kME mit RLM (MS/HS), iMS (MS/HS) | **2 WT** |
    #[must_use]
    pub const fn ergebnisbericht_werktage(self) -> u32 {
        match self {
            Self::KmeOhneRlm => ERGEBNISBERICHT_KME_WERKTAGE,
            Self::RlmOderImsNs => ERGEBNISBERICHT_RLM_NS_WERKTAGE,
            Self::RlmOderImsMsHs => ERGEBNISBERICHT_RLM_MSHS_WERKTAGE,
        }
    }
}

/// Ergebnisbericht window for a kME ohne RLM, an mME (NS) or an iMS ohne
/// ¼-h-Bilanzierung (NS), in Werktage (WiM Strom Teil 2 Kap. 1.2 Nr. 7).
pub const ERGEBNISBERICHT_KME_WERKTAGE: u32 = 7;

/// Ergebnisbericht window for a kME mit RLM or an iMS mit ¼-h-Bilanzierung, in
/// **Niederspannung**, in Werktage (WiM Strom Teil 2 Kap. 1.2 Nr. 7).
pub const ERGEBNISBERICHT_RLM_NS_WERKTAGE: u32 = 4;

/// Ergebnisbericht window for a kME mit RLM or an iMS in **Mittel- oder
/// Hochspannung**, in Werktage (WiM Strom Teil 2 Kap. 1.2 Nr. 7).
pub const ERGEBNISBERICHT_RLM_MSHS_WERKTAGE: u32 = 2;

/// Werktage the MSB has to send the Gas Ergebnisbericht, flat
/// (AWH WiM Gas 2.0 Kap. 4.3.2 Nr. 4).
pub const ERGEBNISBERICHT_GAS_WERKTAGE: u32 = 7;

/// Werktage within which the Störungsinformation must reach every affected
/// Marktlokation, counted from the ÜT of the Information an die Messlokation
/// (WiM Strom Teil 2 Kap. 1.2 Nr. 4–6 and 9–11).
pub const STOERUNG_WEITERLEITUNG_WERKTAGE: u32 = 1;

/// The PIDs that are an answer in one Use-Case and a trigger in another, with
/// the Fundstelle that makes them one.
///
/// `trigger_pid` is documented as never being an answer, and for all but these
/// it holds. The Rechnungsabwicklung des Messstellenbetriebes über den LF is
/// specified twice with the roles swapped — the MSB may offer unprompted
/// (Kap. 3.6.3.4, where QUOTES 15002 is Prozessschritt 1 and the LF owes the
/// answer in 8 Werktage) and the LF may ask first (Kap. 3.6.3.6, where the same
/// 15002 is Prozessschritt 2 answering REQOTE 35002). Both are real, so the
/// table carries both and this list records why the invariant bends.
///
/// Adding a PID here is a claim about a Festlegung; the test enforces that it
/// is one that both starts a window and answers one.
pub const CHAINED_TRIGGERS: &[(u32, &str)] = &[(
    15_002,
    "WiM Strom Teil 1 Kap. 3.6.3.4.2 Nr. 1 (MSB-initiiert, Angebot) vs. Kap. 3.6.3.6.2 Nr. 2 \
     (LF-initiiert, Antwort auf die Anfrage)",
)];

/// WiM Gas — the Antwortfristen of the Wechselprozesse im Messwesen, Sparte Gas.
///
/// **WiM Gas is a structural mirror of WiM Strom, Frist for Frist.** AWH WiM Gas
/// 2.0 (gültig ab 01.10.2026) repeats the Strom Use-Cases on the 44xxx UTILMD
/// namespace with the identical windows — 3 / 5 / 7 / 1 Werktage — and the
/// identical Vorlauffristen (15 / 7 / 20 WT, Realisierungskorridor ±9 WT,
/// Gesamtvorgang 10./11. WT). What differs is the Zuordnungszeitpunkt (**06:00
/// Uhr**, the Gastag boundary, against 00:00 in Strom), the Codeliste namespace
/// (`G_00xx` against `S_00xx`) and the APERAK regime.
///
/// The ORDERS/ORDRSP/REQOTE/QUOTES/IFTSTA/INSRPT legs of the Gas Use-Cases run
/// on the **same Prüfidentifikatoren as Strom** (17001/17002/17009,
/// 19001–19004/19015/19016, 35001/15001, 21007–21013/21036, 23001–23008), so
/// they cannot be keyed by PID here — [`WIM`] carries them and the Sparte is
/// decided at the interchange, from the recipient MP-ID. The two Fristen that
/// genuinely differ are recorded in [`WIM_GAS_SPARTE_ABWEICHUNGEN`].
///
/// BK7-24-01-009 itself states no Antwortfrist; the AWH does, and it is the
/// only source for these four.
pub const WIM_GAS: &[AntwortObligation] = &[
    AntwortObligation {
        trigger_pid: 44_039,
        name: "Kündigung MSB Gas",
        // MSBN → MSBA. The Kündigung runs on the contract layer between the two
        // MSB and never reaches the NB (AWH WiM Gas 2.0 Kap. 3.1.2 c).
        answered_by: "MSBA",
        antwort_pids: (44_040, 44_041),
        ebd: Some("E_2000"),
        frist: FristShape::EndOfWerktag(3),
        family: Family::WimGas,
        source: "AWH WiM Gas 2.0 Kap. 3.3.2 Nr. 2 — 3 Werktage",
    },
    AntwortObligation {
        trigger_pid: 44_042,
        name: "Anmeldung MSB Gas (Beginn Messstellenbetrieb)",
        answered_by: "NB",
        antwort_pids: (44_043, 44_044),
        ebd: Some("E_2002"),
        frist: FristShape::EndOfWerktag(5),
        family: Family::WimGas,
        source: "AWH WiM Gas 2.0 Kap. 3.5.2 Nr. 2 — 5 Werktage",
    },
    AntwortObligation {
        trigger_pid: 44_051,
        name: "Ende MSB Gas (Abmeldung vom MSB an NB)",
        answered_by: "NB",
        antwort_pids: (44_052, 44_053),
        ebd: Some("E_2005"),
        frist: FristShape::EndOfWerktag(7),
        family: Family::WimGas,
        source: "AWH WiM Gas 2.0 Kap. 3.6.2 Nr. 2 — 7 Werktage",
    },
    AntwortObligation {
        trigger_pid: 44_168,
        name: "Verpflichtungsanfrage an den gMSB (Gas)",
        answered_by: "gMSB",
        // 44170 „Ablehnung Verpflichtungsanfrage": PID-Übersicht 4.0
        // Lesefassung Stand 12.08.2026, Tabelle 1 Lfd. Nr. 39260 (S. 76).
        antwort_pids: (44_169, 44_170),
        ebd: Some("E_2006"),
        frist: FristShape::EndOfWerktag(1),
        family: Family::WimGas,
        source: "AWH WiM Gas 2.0 Kap. 3.6.2 Nr. 4 — 1 Werktag",
    },
];

/// The Fristen where WiM Gas genuinely departs from WiM Strom, on a
/// Prüfidentifikator the two Sparten share.
///
/// Everything else in the two families is the same number, so only the
/// departures are listed: a full Gas mirror of [`WIM`] would be a second copy of
/// the same table, with two places to keep right.
///
/// | PID | Strom | Gas | Fundstelle |
/// |---|---|---|---|
/// | 23001 Störungsmeldung | 3 WT (kME ohne RLM, mME) / 1 WT (kME mit RLM, iMS) | **3 WT**, flat | AWH WiM Gas 2.0 Kap. 4.3.2 Nr. 2 |
/// | 23008 Mitteilung Ergebnis | 7 / 4 / 2 WT nach Messtechnik | **7 WT**, flat | AWH WiM Gas 2.0 Kap. 4.3.2 Nr. 4 |
/// | 17001 Bestellung Geräteübernahme | 2 WT | 2 WT | WiM Teil 1 Kap. 3.2.2 Nr. 4 / AWH WiM Gas 2.0 Kap. 4.2.2 Nr. 4 |
///
/// Gas has no iMS rollout obligation, which is why its Störungs-Fristen carry
/// no Messtechnik branch.
pub const WIM_GAS_SPARTE_ABWEICHUNGEN: &[(u32, u32, &str)] = &[
    (
        23_001,
        3,
        "AWH WiM Gas 2.0 Kap. 4.3.2 Nr. 2 — 3 Werktage, ohne Messtechnik-Verzweigung",
    ),
    (
        23_008,
        7,
        "AWH WiM Gas 2.0 Kap. 4.3.2 Nr. 4 — 7 Werktage, ohne Messtechnik-Verzweigung",
    ),
];

/// The WiM Gas answer window for a Prüfidentifikator the two Sparten share, in
/// Werktagen — `None` when Gas states the same number as Strom.
#[must_use]
pub fn wim_gas_abweichung(trigger_pid: u32) -> Option<(u32, &'static str)> {
    WIM_GAS_SPARTE_ABWEICHUNGEN
        .iter()
        .find(|(pid, _, _)| *pid == trigger_pid)
        .map(|(_, wt, src)| (*wt, *src))
}

/// The VNB's window to answer an **Anmeldung in Modell 2** (55238 → 55239), in
/// Werktagen (AWH „Zum Modell 2" V1.3 Kap. 2.1.2 Nr. 4).
///
/// **Seven, not three.** Kap. 2.1.2 numbers four actions and three of them
/// carry a Frist, all „nach Eingang" of their own trigger: Nr. 2 the Beendigung
/// der Zuordnung to the LF (3 WT), Nr. 3 the LF's answer to it (3 WT), Nr. 4
/// this one (7 WT). Reading Nr. 2's three Werktage as the answer window is
/// arithmetically impossible as well as wrong — the VNB may spend 3 WT sending
/// the 55240 and the LF has 3 WT of its own, so `E_0510` Prüfschritt 1 („Ging
/// innerhalb der Antwortfrist eine Ablehnung des Lieferanten ein?") cannot be
/// decided before the 6th Werktag. Three would report a breach against a VNB
/// still inside its window on every Anmeldung that reaches the LF leg.
pub const MODELL_2_ANMELDUNG_ANTWORT_WT: u32 = 7;

/// The window for both 3-Werktage legs of the Modellwechsel: the LF's answer to
/// the Beendigung der Zuordnung (55240 → 55241, Kap. 2.1.2 Nr. 3) and the VNB's
/// answer to an **Abmeldung** aus dem Modell 2 (55242 → 55243, Kap. 2.2.2
/// Nr. 2).
///
/// The Abmeldung really is three: it has no LF leg to wait for.
pub const MODELL_2_DREI_WERKTAGE: u32 = 3;

// The VNB's answer window must strictly outlast the two legs it waits for: up
// to 3 WT to send the 55240 and 3 WT for the LF to answer it. A build in which
// it does not is a build where `E_0510` Prüfschritt 1 can never be decided in
// time, so this is a compile error rather than a test.
const _: () = assert!(
    MODELL_2_ANMELDUNG_ANTWORT_WT > MODELL_2_DREI_WERKTAGE * 2,
    "the Anmeldung answer window must survive a 3 WT Beendigung plus a 3 WT LF answer"
);

/// NZR-EMob / Modell 2 — the Modellwechsel answers (EBD 4.3 Kap. 17).
///
/// Both answers ride **one** Prüfidentifikator per direction rather than a
/// Bestätigungs-/Ablehnungs-pair, so [`AntwortObligation::antwort_pids`] names
/// the same PID twice: 55239 carries `E_0513` *and* `E_0510`, 55243 carries
/// `E_0512`, and the agreement is in `SG4 STS+E01` DE 9013 with the tree in
/// DE 1131.
pub const EMOB: &[AntwortObligation] = &[
    AntwortObligation {
        trigger_pid: 55_238,
        name: "Anmeldung einer Marktlokation in das Modell 2",
        answered_by: "NB (VNB)",
        antwort_pids: (55_239, 55_239),
        ebd: Some("E_0510"),
        frist: FristShape::EndOfWerktag(MODELL_2_ANMELDUNG_ANTWORT_WT),
        family: Family::Emob,
        source: "AWH \u{201e}Zum Modell 2\u{201c} V1.3 Kap. 2.1.2 Nr. 4 — unverzüglich, jedoch spätestens bis \
                 zum Ablauf des 7. WT nach Eingang der Anmeldung in Modell 2",
    },
    AntwortObligation {
        trigger_pid: 55_240,
        name: "Beendigung der Zuordnung zur Marktlokation",
        answered_by: "LF",
        antwort_pids: (55_241, 55_241),
        ebd: Some("E_0511"),
        frist: FristShape::EndOfWerktag(MODELL_2_DREI_WERKTAGE),
        family: Family::Emob,
        source: "AWH \u{201e}Zum Modell 2\u{201c} V1.3 Kap. 2.1.2 Nr. 3 — unverzüglich, jedoch spätestens bis \
                 zum Ablauf des 3. WT nach Eingang der Beendigung der Zuordnung zur MaLo",
    },
    AntwortObligation {
        trigger_pid: 55_242,
        name: "Abmeldung einer Marktlokation aus dem Modell 2",
        answered_by: "NB (VNB)",
        antwort_pids: (55_243, 55_243),
        ebd: Some("E_0512"),
        frist: FristShape::EndOfWerktag(MODELL_2_DREI_WERKTAGE),
        family: Family::Emob,
        source: "AWH \u{201e}Zum Modell 2\u{201c} V1.3 Kap. 2.2.2 Nr. 2 — unverzüglich, jedoch spätestens bis \
                 zum Ablauf des 3. WT nach Eingang der Abmeldung aus Modell 2",
    },
];

/// The BIKO's window to answer a MaBiS-ZP Aktivierung/Deaktivierung, in
/// Werktage.
///
/// „Unverzüglich, spätestens jedoch 1 WT nach Erhalt der Aktivierung"
/// resp. „… der Deaktivierung" — BK6-24-174 Anlage 3 (MaBiS), SD Nr. 2 of every
/// Use-Case in the family.
pub const MABIS_ZP_ANTWORT_WERKTAGE: u32 = 1;

/// MaBiS — the answer windows of the MaBiS-Zählpunkt lifecycle.
///
/// | Anfrage | Process | Answerer | Antwort | Frist |
/// |---|---|---|---|---|
/// | 55203 | Aktivierung MaBiS-ZP mtl. AAÜZ, BKV (des LF) | BIKO | 55204 | Ablauf des 1. WT |
/// | 55206 | Deaktivierung MaBiS-ZP mtl. AAÜZ, BKV (des LF) | BIKO | 55207 | Ablauf des 1. WT |
/// | 55209 | Aktivierung MaBiS-ZP mtl. AAÜZ, BKV (anfNB) | BIKO | 55210 | Ablauf des 1. WT |
/// | 55212 | Deaktivierung MaBiS-ZP mtl. AAÜZ, BKV (anfNB) | BIKO | 55213 | Ablauf des 1. WT |
///
/// Each Antwort code answers **both** clusters — MaBiS pairs one PID with one
/// Entscheidungsbaum instead of splitting Bestätigung and Ablehnung across two
/// codes the way GPKE does — so `antwort_pids` carries the same value twice.
///
/// # Why 55062 / 55063 are absent
///
/// Not because the Festlegung is silent: Kap. 5.2.2, 9.2.2, 10.4.2, 11.2.2 and
/// 12.2.2 each state the same „spätestens jedoch 1 WT nach Erhalt der
/// Aktivierung" at SD Nr. 2. It is because **55062/55063 are shared by eleven
/// Summenzeitreihen and five of them have no Antwort step at all** — the
/// Lieferantensummenzeitreihe on both axes, the Abrechnungssummenzeitreihe, and
/// the two täglichen Summenzeitreihen. A PID-keyed row would put a 1-Werktag
/// obligation on those five, and the SDs of exactly those five *do* print „1
/// WT" — as a Vorlauffrist „1 WT **vor** dem Versand", a lead time on the
/// sender running the other way. Publishing the window here would read that
/// number as a response deadline for five processes that owe no response.
///
/// The series is what resolves it, and only the message body carries the series
/// (`SG10 CCI+++ZB4 / CAV` DE 7111 with `CCI+6` DE 7037). That is a lookup this
/// table cannot do, so the obligation stays with
/// `mako_mabis::zp_lifecycle`, which knows the family.
pub const MABIS: &[AntwortObligation] = &[
    AntwortObligation {
        trigger_pid: 55_203,
        name: "Aktivierung eines MaBiS-ZP für die monatliche AAÜZ (BKV des LF)",
        answered_by: "BIKO",
        antwort_pids: (55_204, 55_204),
        ebd: Some("E_0071"),
        frist: FristShape::EndOfWerktag(MABIS_ZP_ANTWORT_WERKTAGE),
        family: Family::Mabis,
        source: "BK6-24-174 Anlage 3 (MaBiS) Kap. 17.3.3.1.2 SD Nr. 2 — „Unverzüglich, \
                 spätestens jedoch 1 WT nach Erhalt der Aktivierung\"; die Ablehnung \
                 „erfolgt … mit einer Begründung\"",
    },
    AntwortObligation {
        trigger_pid: 55_206,
        name: "Deaktivierung eines MaBiS-ZP für die monatliche AAÜZ (BKV des LF)",
        answered_by: "BIKO",
        antwort_pids: (55_207, 55_207),
        ebd: Some("E_0072"),
        frist: FristShape::EndOfWerktag(MABIS_ZP_ANTWORT_WERKTAGE),
        family: Family::Mabis,
        source: "BK6-24-174 Anlage 3 (MaBiS) Kap. 17.3.3.2.2 SD Nr. 2 — „Unverzüglich, \
                 spätestens jedoch 1 WT nach Erhalt der Deaktivierung\"",
    },
    AntwortObligation {
        trigger_pid: 55_209,
        name: "Aktivierung eines MaBiS-ZP für die monatliche AAÜZ (BKV des anfNB)",
        answered_by: "BIKO",
        antwort_pids: (55_210, 55_210),
        ebd: Some("E_0078"),
        frist: FristShape::EndOfWerktag(MABIS_ZP_ANTWORT_WERKTAGE),
        family: Family::Mabis,
        source: "BK6-24-174 Anlage 3 (MaBiS) Kap. 17.3.5.1.2 SD Nr. 2 — „Unverzüglich, \
                 spätestens jedoch 1 WT nach Erhalt der Aktivierung\"",
    },
    AntwortObligation {
        trigger_pid: 55_212,
        name: "Deaktivierung eines MaBiS-ZP für die monatliche AAÜZ (BKV des anfNB)",
        answered_by: "BIKO",
        antwort_pids: (55_213, 55_213),
        ebd: Some("E_0079"),
        frist: FristShape::EndOfWerktag(MABIS_ZP_ANTWORT_WERKTAGE),
        family: Family::Mabis,
        source: "BK6-24-174 Anlage 3 (MaBiS) Kap. 17.3.5.2.2 SD Nr. 2 — „Unverzüglich, \
                 spätestens jedoch 1 WT nach Erhalt der Deaktivierung\"",
    },
];

/// Every published obligation, in consult order.
const TABLES: &[&[AntwortObligation]] = &[GPKE, GELI_GAS, WIM, WIM_GAS, EMOB, MABIS];

/// Every published obligation across all families.
pub fn all() -> impl Iterator<Item = &'static AntwortObligation> {
    TABLES.iter().copied().flatten()
}

/// The published answer obligation for an inbound Prüfidentifikator.
///
/// `None` when no Festlegung this codebase has read quantifies the window. That
/// is **unknown**, not unbounded: a caller that must produce an instant anyway
/// should use [`operator_window`], which marks its fallback as a convention.
#[must_use]
pub fn antwort_obligation(trigger_pid: u32) -> Option<&'static AntwortObligation> {
    all().find(|o| o.trigger_pid == trigger_pid)
}

/// A published obligation, resolved against an arrival instant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Antwortfrist {
    /// The instant by which the answer must have been sent.
    pub due_at: OffsetDateTime,
    /// Which Festlegung family states it.
    pub family: Family,
    /// Citation, for the operator-facing reason and the audit trail.
    pub source: &'static str,
}

/// Resolve the answer Frist for `trigger_pid` against its arrival instant.
#[must_use]
pub fn antwortfrist(trigger_pid: u32, received: OffsetDateTime) -> Option<Antwortfrist> {
    antwort_obligation(trigger_pid).map(|o| Antwortfrist {
        due_at: o.frist.due_at(received, HolidayCalendar::BdewMaKo),
        family: o.family,
        source: o.source,
    })
}

/// The instant alone, for callers with nowhere to put the citation.
#[must_use]
pub fn antwort_deadline(trigger_pid: u32, received: OffsetDateTime) -> Option<OffsetDateTime> {
    antwortfrist(trigger_pid, received).map(|f| f.due_at)
}

// ── Operator windows ─────────────────────────────────────────────────────────

/// Headroom subtracted from the regulatory Frist to give the answer time to
/// reach the counterparty after an operator acts.
///
/// An operator approving at the deadline itself produces a market message that
/// arrives late; expiring the entry an hour early is the difference between a
/// tight decision and a missed obligation.
pub const OPERATOR_HEADROOM: Duration = Duration::hours(1);

/// Fallback window for a process whose Frist is in no table.
///
/// Deliberately short. An entry that never expires is invisible in the overdue
/// queue, which is the one signal an operator has that a market message is
/// going unanswered.
const UNKNOWN_FRIST_FALLBACK: Duration = Duration::hours(24);

/// When an operator must have decided a queued process, and where the instant
/// came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OperatorWindow {
    /// The answer deadline itself.
    pub deadline: OffsetDateTime,
    /// When the queue entry expires — `deadline` less [`OPERATOR_HEADROOM`].
    pub expires_at: OffsetDateTime,
    /// `true` when `deadline` came from a Festlegung table, `false` when it is
    /// the 24-hour operating convention.
    pub is_regulatory: bool,
    /// Citation for `deadline`, for the queue reason and the audit log.
    pub source: &'static str,
}

impl OperatorWindow {
    /// The fallback for a PID no table quantifies.
    #[must_use]
    pub fn unknown(received: OffsetDateTime) -> Self {
        let deadline = received + UNKNOWN_FRIST_FALLBACK;
        Self {
            deadline,
            expires_at: deadline - OPERATOR_HEADROOM,
            is_regulatory: false,
            source: "no Frist published for this Prüfidentifikator — 24 h operating \
                     convention, not a regulatory deadline",
        }
    }
}

/// The operator window for an inbound PID received at `received`.
#[must_use]
pub fn operator_window(trigger_pid: u32, received: OffsetDateTime) -> OperatorWindow {
    antwortfrist(trigger_pid, received).map_or_else(
        || OperatorWindow::unknown(received),
        |f| OperatorWindow {
            deadline: f.due_at,
            expires_at: f.due_at - OPERATOR_HEADROOM,
            is_regulatory: true,
            source: f.source,
        },
    )
}

#[cfg(test)]
mod tests {
    /// The phrase carries the shape's own numbers.
    #[test]
    fn the_beschreibung_renders_the_shape() {
        assert_eq!(
            FristShape::WerktagAt {
                werktage: 1,
                at: Time::from_hms(11, 0, 0).unwrap()
            }
            .beschreibung(),
            "bis 11:00 Uhr des 1. Werktags nach dem Übertragungstag"
        );
        assert_eq!(
            FristShape::EndOfWerktag(4).beschreibung(),
            "bis zum Ablauf des 4. Werktags nach Eingang"
        );
    }

    use super::*;
    use std::collections::BTreeSet;
    use time::{Date, Month};

    /// Ten Werktage after Eingang, unless the Brennwert of the month after the
    /// Zeitspanne is not yet due by then (GeLi Gas 3.0 Kap. 4.2).
    #[test]
    fn the_brennwert_answer_waits_for_the_tenth_werktag_of_the_following_month() {
        let eingang = time::macros::datetime!(2026-10-07 08:00 UTC);
        // Zeitspanne ends in September: the 10. WT of October (14.10.) is
        // earlier than ten Werktage after Eingang (21.10.).
        assert_eq!(
            brennwert_zustandszahl_due(
                eingang,
                time::macros::date!(2026 - 09 - 30),
                HolidayCalendar::BdewMaKo
            ),
            crate::end_of_day_berlin(time::macros::date!(2026 - 10 - 21))
        );
        // Zeitspanne ends in October: the November Brennwert exists from the
        // 10. WT of November (13.11.) on, and that is when the answer is due.
        assert_eq!(
            brennwert_zustandszahl_due(
                eingang,
                time::macros::date!(2026 - 10 - 15),
                HolidayCalendar::BdewMaKo
            ),
            crate::end_of_day_berlin(time::macros::date!(2026 - 11 - 13))
        );
    }

    fn utc(y: i32, m: Month, d: u8, h: u8) -> OffsetDateTime {
        OffsetDateTime::new_utc(
            Date::from_calendar_date(y, m, d).expect("valid date"),
            Time::from_hms(h, 0, 0).expect("valid time"),
        )
    }

    /// PID 55555 publishes the tighter of its two windows, and the looser one
    /// is a constant rather than a comment.
    ///
    /// GPKE Teil 4 gives the same Prüfidentifikator 2 Werktage as a Rückmeldung
    /// (Kap. 1.4.4) and 10 as a Bestellung (Kap. 1.5.4), and the message alone does
    /// not say which — only a preceding 55553 does. A PID-keyed table has to
    /// publish one, and it must be the tighter: sizing a queue by the looser
    /// window reports a lapsed Frist as still running.
    ///
    /// This holds both numbers against the table so
    /// [`STAMMDATEN_BESTELLUNG_WERKTAGE`] stays a checked alternative rather
    /// than a constant nothing reads.
    #[test]
    fn the_shared_pid_publishes_the_tighter_of_its_two_windows() {
        let tighter = STAMMDATEN_RUECKMELDUNG_WERKTAGE.min(STAMMDATEN_BESTELLUNG_WERKTAGE);
        assert_eq!(
            tighter, STAMMDATEN_RUECKMELDUNG_WERKTAGE,
            "the Rückmeldung window is the tighter one"
        );
        let anfrage = antwort_obligation(55_555).expect("55555 is catalogued");
        assert_eq!(anfrage.frist, FristShape::EndOfWerktag(tighter));
        assert!(
            anfrage.source.contains("10 WT"),
            "the source names the window the table does not publish"
        );
    }

    /// „15:00 Uhr am ÜT" must never resolve to an instant that has already
    /// passed.
    ///
    /// Read literally it does exactly that for a 55013 that arrives after the
    /// cut-off or on a non-Werktag, and `operator_window` then hands the
    /// operator a queue entry whose `expires_at` is already behind it — the work
    /// is invisible and the answering party is reported in breach of a window it
    /// never had. Both cases roll to 15:00 on the next Werktag, which is the
    /// Festlegung's own second window for this Prüfidentifikator.
    #[test]
    fn a_same_day_cutoff_never_resolves_into_the_past() {
        let eog = antwort_obligation(55_013).expect("55013 is catalogued");
        assert_eq!(eog.frist, FristShape::SameDayAt(at(15)));

        // Thu 2026-06-11 at 09:00 Berlin (07:00 UTC) — inside the window, so the
        // tighter same-day instant stands.
        let morning = utc(2026, Month::June, 11, 7);
        let due = eog.frist.due_at(morning, HolidayCalendar::BdewMaKo);
        assert_eq!(
            due.to_timezone(timezones::db::europe::BERLIN).date(),
            Date::from_calendar_date(2026, Month::June, 11).unwrap()
        );
        assert!(due > morning);

        // The same Thursday at 18:00 Berlin — 15:00 is gone, so Friday 15:00.
        let evening = utc(2026, Month::June, 11, 16);
        let due = eog.frist.due_at(evening, HolidayCalendar::BdewMaKo);
        assert!(due > evening, "a deadline in the past cannot be answered");
        assert_eq!(
            due.to_timezone(timezones::db::europe::BERLIN).date(),
            Date::from_calendar_date(2026, Month::June, 12).unwrap()
        );

        // Saturday 2026-06-13 morning — not a Werktag, so Monday 15:00.
        let saturday = utc(2026, Month::June, 13, 7);
        let due = eog.frist.due_at(saturday, HolidayCalendar::BdewMaKo);
        assert_eq!(
            due.to_timezone(timezones::db::europe::BERLIN).date(),
            Date::from_calendar_date(2026, Month::June, 15).unwrap()
        );

        // The operator window is then reachable, which is the point.
        for received in [morning, evening, saturday] {
            let window = operator_window(55_013, received);
            assert!(
                window.expires_at > received,
                "the queue entry must not expire before it is created"
            );
        }
    }

    /// The Modell-2 windows are 7 WT for the Anmeldung and 3 WT for the other
    /// two, and the difference is load-bearing.
    ///
    /// AWH Kap. 2.1.2 states three Fristen — Nr. 2 (Beendigung an den LF) 3 WT,
    /// Nr. 3 (Antwort des LF) 3 WT, Nr. 4 (Antwort auf die Anmeldung) 7 WT.
    /// Taking Nr. 2's three Werktage for the VNB's answer window is the easy
    /// misreading and it cannot be right: the VNB may spend 3 WT sending the
    /// 55240 and the LF then has 3 WT of its own, so `E_0510` Prüfschritt 1
    /// („Ging innerhalb der Antwortfrist eine Ablehnung des Lieferanten ein?")
    /// is undecidable before the 6th Werktag. Three would raise a breach
    /// against every VNB still lawfully inside its window.
    #[test]
    fn modell_2_anmeldung_has_seven_werktage_and_the_others_three() {
        assert_eq!(MODELL_2_ANMELDUNG_ANTWORT_WT, 7);
        assert_eq!(MODELL_2_DREI_WERKTAGE, 3);

        let anmeldung = antwort_obligation(55_238).expect("55238 is catalogued");
        assert_eq!(anmeldung.frist, FristShape::EndOfWerktag(7));

        for pid in [55_240, 55_242] {
            let o = antwort_obligation(pid).expect("catalogued");
            assert_eq!(o.frist, FristShape::EndOfWerktag(3), "PID {pid}");
        }
    }

    /// Both Modell-2 answers ride one Prüfidentifikator, not a pair.
    #[test]
    fn modell_2_answers_carry_the_same_pid_in_both_clusters() {
        for (trigger, answer) in [(55_238, 55_239), (55_240, 55_241), (55_242, 55_243)] {
            let o = antwort_obligation(trigger).expect("catalogued");
            assert_eq!(o.antwort_pids, (answer, answer), "PID {trigger}");
            assert_eq!(o.family, Family::Emob);
        }
    }

    /// The LF — not the VNB — owes the answer to the Beendigung der Zuordnung.
    #[test]
    fn the_beendigung_is_answered_by_the_lieferant() {
        assert_eq!(antwort_obligation(55_240).unwrap().answered_by, "LF");
        assert_eq!(antwort_obligation(55_238).unwrap().answered_by, "NB (VNB)");
        assert_eq!(antwort_obligation(55_242).unwrap().answered_by, "NB (VNB)");
    }

    /// The Abmeldeanfrage branch is what actually binds on a
    /// Lieferantenwechsel, and it is far tighter than the published 4 Werktage.
    ///
    /// An Altlieferant that answers on the first Werktag leaves the GNB one day.
    /// Sizing that queue with the table's 4 WT — which is the *cap*, and the
    /// only thing a PID-keyed lookup can state — reports a Frist that lapsed on
    /// Tuesday as still running on Friday.
    #[test]
    fn the_abmeldeanfrage_branch_binds_before_the_published_cap() {
        let anmeldung = utc(2026, Month::March, 2, 9); // Monday
        let lfa_antwort = utc(2026, Month::March, 3, 10); // Tuesday
        let sub =
            gas_lieferbeginn_antwort_nach_abmeldeanfrage(lfa_antwort, HolidayCalendar::BdewMaKo);
        let cap = antwort_deadline(44_001, anmeldung).expect("published");
        assert!(
            sub < cap,
            "24 h after the LFA's Tuesday answer is Wednesday; the cap is Friday: \
             {sub} vs {cap}"
        );
    }

    /// A silent Altlieferant does not stall the Lieferbeginn: the GNB answers on
    /// the Werktag after the 3rd Werktag following Prozessschritt 2.
    #[test]
    fn a_silent_altlieferant_still_closes_the_window() {
        let versand_2 = utc(2026, Month::March, 2, 9); // Monday
        let due = gas_lieferbeginn_antwort_bei_ausbleiben(versand_2, HolidayCalendar::BdewMaKo);
        assert_eq!(
            due.to_timezone(timezones::db::europe::BERLIN).date(),
            Date::from_calendar_date(2026, Month::March, 6).expect("valid date"),
            "Mon + 4 Werktage = Friday"
        );
    }

    /// A GPKE Anmeldung is due 11:00 on the next Werktag — **not** 24 hours on.
    ///
    /// A flat 24 hours breaches a Friday-afternoon Anmeldung on Saturday and
    /// reports a Tuesday-evening one healthy nine hours after its Frist lapsed.
    #[test]
    fn a_gpke_anmeldung_is_a_clock_time_not_a_duration() {
        let received = utc(2026, Month::March, 6, 14); // Friday
        let f = antwortfrist(55_001, received).expect("published");
        assert_eq!(f.family, Family::Gpke);
        assert_eq!(
            f.due_at.date(),
            Date::from_calendar_date(2026, Month::March, 9).expect("valid date"),
            "Friday's Anmeldung is answerable until Monday"
        );
        assert_ne!(
            f.due_at,
            received + Duration::hours(24),
            "{GPKE_IS_NOT_TWENTY_FOUR_HOURS}"
        );
    }

    /// 55001 is due 11:00 and 55004 06:00 of the same Werktag; a flat window
    /// collapses them and loses five hours on the Abmeldung.
    #[test]
    fn gpke_windows_are_per_pid() {
        let received = utc(2026, Month::March, 3, 8);
        assert!(
            antwort_deadline(55_004, received) < antwort_deadline(55_001, received),
            "06:00 must precede 11:00 on the same Werktag"
        );
    }

    /// A Gas Anmeldung is four Werktage, not ten.
    #[test]
    fn a_gas_anmeldung_is_four_werktage_not_ten() {
        let received = utc(2026, Month::March, 2, 9); // Monday
        let f = antwortfrist(44_001, received).expect("published");
        assert_eq!(f.family, Family::GeliGas);
        assert_eq!(
            f.due_at.date(),
            Date::from_calendar_date(2026, Month::March, 6).expect("valid date"),
            "{TEN_WERKTAGE_IS_THE_SUPPLIERS_VORLAUFFRIST}"
        );
    }

    /// The four WiM Strom MSB-Wechsel PIDs keep four different instants.
    #[test]
    fn wim_strom_stays_per_pid() {
        let received = utc(2026, Month::July, 14, 8);
        let all: BTreeSet<_> = [55_039_u32, 55_042, 55_051, 55_168]
            .into_iter()
            .map(|p| antwort_deadline(p, received).expect("published"))
            .collect();
        assert_eq!(all.len(), 4, "each WiM Strom PID carries its own Frist");
    }

    /// 35003 is the ESA Werteanfrage: it has its **own** 5-Werktage window
    /// (WiM Teil 2 Kap. 4.1.2 Nr. 2), answered with a QUOTES 15003 built from
    /// a Kapitel-4.6 Messprodukt — never from a `PreisblattMessung`.
    ///
    /// The distinction the routing depends on is that it is not one of the
    /// four Preisanfrage REQOTEs, not that it lacks a Frist: an ESA
    /// Werteanfrage left without a window is one no operator queue can size.
    #[test]
    fn the_esa_werteanfrage_has_its_own_window_and_is_not_a_preisanfrage() {
        let o = antwort_obligation(ESA_WERTEANFRAGE_PID).expect("published in WiM Teil 2");
        assert_eq!(o.frist, FristShape::EndOfWerktag(ESA_ANGEBOT_WERKTAGE));
        assert_eq!(o.antwort_pids, (15_003, 21_033));
        assert_eq!(o.ebd, Some("E_0252"));
        // Its window comes from Teil 2, not from the Teil 1 Preisanfrage
        // chapters — two processes may share a *length* (35002 is also 5 WT)
        // without sharing an obligation.
        assert!(
            o.source.contains("Teil 2"),
            "the ESA window is WiM Teil 2, got {:?}",
            o.source
        );
        for (preisanfrage, quelle) in [
            (35_001_u32, "Teil 1"),
            (35_002, "Teil 1"),
            (35_005, "Änderung der Technik"),
        ] {
            let p = antwort_obligation(preisanfrage).expect("published");
            assert!(
                p.source.contains(quelle) && !p.source.contains("Teil 2"),
                "{preisanfrage} is a Preisanfrage from {quelle}, got {:?}",
                p.source
            );
        }
    }

    /// The three order-level steps share the 2-Werktage answer window and each
    /// names the tree its Antwortcode must come from.
    #[test]
    fn the_esa_order_steps_carry_their_own_ebd() {
        for (pid, ebd, antwort_pids) in [
            (17_007_u32, "E_0256", (19_011_u32, 19_012_u32)),
            (17_008, "E_0254", (19_011, 19_012)),
            (39_002, "E_0257", (19_013, 19_014)),
        ] {
            let o = antwort_obligation(pid).unwrap_or_else(|| panic!("{pid} published"));
            assert_eq!(o.ebd, Some(ebd), "{pid}");
            assert_eq!(o.antwort_pids, antwort_pids, "{pid}");
            assert_eq!(
                o.frist,
                FristShape::EndOfWerktag(ESA_ANTWORT_WERKTAGE),
                "{pid}"
            );
        }
    }

    /// The four WiM REQOTE PIDs open four different Use-Cases, so one flat
    /// window is wrong for three of them. 35004 is the GPKE Teil 3 Anfrage
    /// einer Konfiguration and has no WiM window at all.
    #[test]
    fn the_reqote_family_is_not_one_window() {
        assert_eq!(
            antwort_obligation(35_001).map(|o| o.frist),
            Some(FristShape::EndOfWerktag(GERAETEUEBERNAHME_ANGEBOT_WERKTAGE)),
            "35001 is the Anforderung Geräteübernahmeangebot — 4 WT"
        );
        assert_eq!(
            antwort_obligation(35_002).map(|o| o.frist),
            Some(FristShape::EndOfWerktag(
                RECHNUNGSABWICKLUNG_ANFRAGE_WERKTAGE
            )),
        );
        assert_eq!(
            antwort_obligation(35_005).map(|o| o.frist),
            Some(FristShape::EndOfWerktag(5)),
            "35005 asks for an Angebot — 5 WT (AWH Änderung der Technik Kap. 2.1.2 Nr. 2), not the Beauftragung's 10"
        );
        for (request, offer) in [
            (35_002, 15_002),
            (35_003, 15_003),
            (35_004, 15_004),
            (35_005, 15_005),
        ] {
            assert_eq!(
                antwort_obligation(request).unwrap().antwort_pids,
                (offer, 21_033)
            );
        }
        // 35004 opens the GPKE Teil 3 Konfigurationsprozess, so it lives in
        // the GPKE table with **2** Werktage — not in the WiM family at five.
        let o = antwort_obligation(35_004).expect("published");
        assert_eq!(o.family, Family::Gpke);
        assert_eq!(
            o.frist,
            FristShape::EndOfWerktag(KONFIGURATIONSANGEBOT_WERKTAGE)
        );
    }

    /// The Antwort auf die Gerätewechselabsicht is anchored on the
    /// Gerätewechseltermin, not on the arrival instant, so it belongs to
    /// `vorlauf` and must not be reported as a forward window here.
    #[test]
    fn the_geraetewechselabsicht_answer_is_a_vorlauffrist() {
        assert!(antwort_obligation(17_009).is_none());
        assert!(crate::vorlauf::vorlauf("wim.antwort-geraetewechselabsicht").is_some());
    }

    /// Only WiM Gas *request* PIDs start a clock.
    #[test]
    fn wim_gas_answers_do_not_start_a_window() {
        let received = utc(2026, Month::March, 2, 9);
        for answer in [44_040_u32, 44_041, 44_043, 44_044, 44_052, 44_169, 44_170] {
            assert!(
                antwortfrist(answer, received).is_none(),
                "answer PID {answer} must not start a window"
            );
        }
    }

    /// The Gas Verpflichtungsanfrage has a Bestätigung and an Ablehnung, like
    /// Strom's 55168 → 55169 / 55170: 44170 is Tabelle 1 Lfd. Nr. 39260 of the
    /// PID-Übersicht 4.0 Lesefassung Stand 12.08.2026 (S. 76).
    #[test]
    fn the_gas_verpflichtungsanfrage_answers_on_44169_and_44170() {
        let gas = antwort_obligation(44_168).expect("published");
        assert_eq!(gas.antwort_pids, (44_169, 44_170));
        assert_eq!(
            gas.frist,
            antwort_obligation(55_168).expect("published").frist
        );
    }

    /// The four MaBiS-ZP lifecycle windows are one Werktag, and each answer
    /// rides a single Prüfidentifikator for both clusters.
    #[test]
    fn the_mabis_zp_answers_are_one_werktag_on_one_pid() {
        for (anfrage, antwort, ebd) in [
            (55_203_u32, 55_204_u32, "E_0071"),
            (55_206, 55_207, "E_0072"),
            (55_209, 55_210, "E_0078"),
            (55_212, 55_213, "E_0079"),
        ] {
            let o = antwort_obligation(anfrage).unwrap_or_else(|| panic!("{anfrage} published"));
            assert_eq!(o.family, Family::Mabis, "PID {anfrage}");
            assert_eq!(o.answered_by, "BIKO", "PID {anfrage}");
            assert_eq!(
                o.frist,
                FristShape::EndOfWerktag(MABIS_ZP_ANTWORT_WERKTAGE),
                "PID {anfrage}"
            );
            assert_eq!(
                o.antwort_pids,
                (antwort, antwort),
                "MaBiS answers both clusters on one code"
            );
            assert_eq!(o.ebd, Some(ebd), "PID {anfrage}");
            assert!(o.source.contains("Nr. 2"), "PID {anfrage}: {}", o.source);
        }
    }

    /// The generic MaBiS-ZP codes carry no row, and the reason is not silence.
    ///
    /// Kap. 5.2.2, 9.2.2, 10.4.2, 11.2.2 and 12.2.2 all state the same 1 WT at
    /// SD Nr. 2 — but 55062/55063 are shared by eleven Summenzeitreihen, five of
    /// which have no Antwort step, and those five print „1 WT" in their own SD
    /// as a Vorlauffrist **before** the Versand. A row keyed on the PID would
    /// turn a lead time into a response deadline for five processes that owe no
    /// response, which is why the window stays with the series in
    /// `mako_mabis::zp_lifecycle`.
    #[test]
    fn the_shared_mabis_zp_codes_carry_no_window() {
        let received = utc(2026, Month::March, 2, 9);
        for pid in [55_062_u32, 55_063, 55_064] {
            assert!(
                antwortfrist(pid, received).is_none(),
                "PID {pid} is shared by eleven Summenzeitreihen and cannot be keyed here"
            );
        }
    }

    /// A PID no Festlegung quantifies is unknown, never a guessed instant.
    #[test]
    fn an_unquantified_pid_is_unknown_rather_than_defaulted() {
        let received = utc(2026, Month::March, 2, 9);
        // 44020 Änderungsmeldung zur Bestandsliste — Frist set per
        // Netzbetreiber under GeLi Gas Kap. 2.6, so there is nothing to
        // compute. 44007 and 44010 *are* quantified (Ablauf des 3. WT), which
        // is why they are asserted present rather than absent.
        assert!(antwortfrist(44_020, received).is_none());
        assert!(antwortfrist(44_007, received).is_some());
        assert!(antwortfrist(44_010, received).is_some());
        for pid in [31_001_u32, 37_000, 23_001, 99_999, 0] {
            assert!(antwortfrist(pid, received).is_none(), "PID {pid}");
        }
    }

    /// The MSB-side Datenabruf: the Anfrage von Werten answers in one Werktag
    /// (GPKE Teil 4 Kap. 3.2 Nr. 4), the Anforderung and the Reklamation are
    /// refused within two and three (WiM Strom Teil 2 Kap. 2.6.3 / 2.7.3 Nr. 2).
    /// Received Friday 23.10.2026 15:00 MESZ, the count crosses the end of
    /// summer time: Monday 26.10., Tuesday 27.10., Wednesday 28.10., each at
    /// the end of the day MEZ.
    #[test]
    fn the_msb_datenabruf_windows_are_per_pid() {
        let received = time::macros::datetime!(2026-10-23 13:00 UTC);
        for (pid, due) in [
            (17_102, time::macros::date!(2026 - 10 - 26)),
            (17_004, time::macros::date!(2026 - 10 - 27)),
            (17_113, time::macros::date!(2026 - 10 - 28)),
        ] {
            assert_eq!(
                antwort_deadline(pid, received),
                Some(crate::end_of_day_berlin(due)),
                "PID {pid}"
            );
            assert_eq!(
                antwort_deadline(pid, received).map(|d| d.offset().whole_hours()),
                Some(1),
                "PID {pid} closes in MEZ"
            );
        }
        assert_eq!(
            antwort_obligation(17_004).map(|o| o.antwort_pids),
            Some((19_007, 19_007))
        );
        assert_eq!(
            antwort_obligation(17_113).map(|o| o.antwort_pids),
            Some((19_114, 19_114))
        );
    }

    /// No PID may appear in two tables, or the consult order silently decides
    /// which Festlegung applies.
    #[test]
    fn every_trigger_is_unique_across_the_tables() {
        let mut seen = BTreeSet::new();
        for o in all() {
            assert!(
                seen.insert(o.trigger_pid),
                "PID {} is claimed by two tables",
                o.trigger_pid
            );
        }
    }

    /// No trigger may also be an answer — that inversion is the recurring
    /// failure mode these tables exist to prevent.
    ///
    /// [`CHAINED_TRIGGERS`] is the one carve-out and it is enumerated, not
    /// inferred: a PID gets in only because a Festlegung gives it a
    /// Prozessschritt of its own in a second Use-Case.
    #[test]
    fn no_trigger_is_also_an_answer() {
        let answers: BTreeSet<u32> = all()
            .flat_map(|o| [o.antwort_pids.0, o.antwort_pids.1])
            .collect();
        for o in all() {
            if CHAINED_TRIGGERS
                .iter()
                .any(|(pid, _)| *pid == o.trigger_pid)
            {
                continue;
            }
            assert!(
                !answers.contains(&o.trigger_pid),
                "{} is listed both as a trigger and as an answer; if a Festlegung really \
                 gives it its own Prozessschritt, add it to CHAINED_TRIGGERS with the \
                 citation rather than deleting this assertion",
                o.trigger_pid
            );
        }
    }

    /// Every carve-out must actually be in the table and actually be an answer
    /// — otherwise the list quietly grows into a way of muting the check.
    #[test]
    fn chained_triggers_are_real() {
        let answers: BTreeSet<u32> = all()
            .flat_map(|o| [o.antwort_pids.0, o.antwort_pids.1])
            .collect();
        for (pid, source) in CHAINED_TRIGGERS {
            assert!(
                antwort_obligation(*pid).is_some(),
                "{pid} is exempted but starts no window"
            );
            assert!(
                answers.contains(pid),
                "{pid} is exempted but is not an answer anywhere — the exemption is dead"
            );
            assert!(source.contains("Kap."), "{pid} cites no chapter");
        }
    }

    /// The operator window is the regulatory instant less the headroom, and
    /// never inverts.
    #[test]
    fn the_operator_window_expires_before_the_deadline() {
        let received = utc(2026, Month::March, 2, 9);
        for o in all() {
            let w = operator_window(o.trigger_pid, received);
            assert!(w.is_regulatory, "PID {}", o.trigger_pid);
            assert_eq!(w.expires_at, w.deadline - OPERATOR_HEADROOM);
            assert!(
                w.expires_at > received,
                "PID {} expires before it arrives",
                o.trigger_pid
            );
        }
    }

    /// An unquantified PID still expires — on a window that says what it is.
    #[test]
    fn an_unknown_pid_still_expires_and_says_so() {
        let received = utc(2026, Month::March, 2, 9);
        let w = operator_window(99_999, received);
        assert!(!w.is_regulatory);
        assert!(w.expires_at > received);
        assert!(w.source.contains("operating convention"));
    }

    /// Every resolved instant lies strictly after arrival, on every day of a
    /// year — the property a holiday-table edit could break.
    #[test]
    fn every_window_is_in_the_future_all_year() {
        let mut day = utc(2026, Month::January, 1, 9);
        for _ in 0..365 {
            for o in all() {
                let due = antwort_deadline(o.trigger_pid, day).expect("published");
                assert!(
                    due > day,
                    "PID {} at {day} resolved to {due}",
                    o.trigger_pid
                );
            }
            day += Duration::days(1);
        }
    }
}

#[cfg(test)]
mod lokationsbuendel_tests {
    use super::*;

    /// The Berechnungsformel is answered in 5 Werktage out of `E_0218` (WiM
    /// Strom Teil 2 Kap. 2.3.2 Nr. 2), and a change of the Lokationsbündel-
    /// struktur in the 2 of the Stammdatenänderung vom NB (GPKE Teil 4 Kap.
    /// 1.4.2) — one row per recipient.
    #[test]
    fn the_berechnungsformel_and_the_bundle_change_have_their_windows() {
        let f = antwort_obligation(25_001).expect("catalogued");
        assert_eq!(f.frist, FristShape::EndOfWerktag(5));
        assert_eq!(
            (f.answered_by, f.antwort_pids, f.ebd),
            ("MSB", (25_010, 25_010), Some("E_0218"))
        );
        assert!(
            f.source.contains("Zustimmung"),
            "the lapse's meaning is in the source"
        );
        for (pid, wer, antwort) in [(55_173, "MSB", 55_177), (55_175, "LF", 55_180)] {
            let o = antwort_obligation(pid).expect("catalogued");
            assert_eq!(o.frist, FristShape::EndOfWerktag(2), "{pid}");
            assert_eq!(
                (o.answered_by, o.antwort_pids),
                (wer, (antwort, antwort)),
                "{pid}"
            );
        }
    }
}
