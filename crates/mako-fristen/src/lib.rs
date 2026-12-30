//! **Every Frist in German market communication, in one leaf crate.**
//!
//! Deadlines are the regulatory asset this platform is built around, and this
//! crate is the one answer to "when is this due". It depends on nothing but
//! `time`, so every service can read it without pulling in a workflow engine —
//! which is what keeps the calendar, the per-Prüfidentifikator answer tables and
//! the alerting from each carrying a copy that disagrees with the others.
//!
//! | Question | Answer |
//! |---|---|
//! | *What is today's date, in the market's terms?* | [`heute`], [`berlin_date`], [`berlin_midnight`], [`berlin_now`] |
//! | *Which UTC instant does an EDIFACT process date carry for this German date, and back?* | [`tagesbeginn_utc`], [`tag_des_beginns`] — 00:00 in Strom, the Gastag's 06:00 in Gas |
//! | *When is the 4th Werktag after this instant?* | [`add_werktage`], [`deadline_at_werktage`], [`end_of_werktag_after`], [`next_werktag_at`] |
//! | *Which window does PID 55001 carry?* | [`antwort`] |
//! | *Which messages does receiving it oblige me to send?* | [`meldung`] |
//! | *What does a Netzbetreiber owe on a Netzanschlussbegehren, and by when?* | [`netzanschluss`] — § 17d EnWG, §§ 8 and 8b EEG |
//! | *When must the CONTRL / APERAK go out?* | [`contrl_due_at`], [`aperak_strom_due_at`], [`aperak_gas_folgeprozess_due_at`], [`aperak_gas_initialprozess_due_at`] |
//! | *By when is this invoice owed, and its credit paid out?* | [`vorlauf::abrechnung_faellig`], [`vorlauf::guthaben_faellig`] — § 40c Abs. 2 and 3 EnWG |
//! | *May this invoice still go out other than as an E-Rechnung?* | [`e_rechnung`] — § 27 Abs. 38 UStG for paper, another electronic format and EDI |
//! | *Is this invoice's Rechnungsempfänger one mako may tax as domestic?* | [`empfaengerland`] — `DE` only; another Member State or a third country is refused |
//! | *Until when is this business record kept, and which may a sweep delete?* | [`aufbewahrung`] — § 147 Abs. 3, 4 AO: 10/8/6 years from the end of the start year |
//!
//! `mako-engine` re-exports this crate as `mako_fristen`, so existing
//! call sites are unchanged.
//!
//! # Three clocks, never one number
//!
//! The mistake this crate is shaped to prevent is treating any of these as the
//! others. They differ by orders of magnitude and they fail for different
//! reasons.
//!
//! | Clock | Window | Meaning |
//! |---|---|---|
//! | **CONTRL** | 6 wall-clock hours; **15 min** for a Strom UTILMD/ORDERS Syntaxfehlermeldung (6 h on a Saturday), **45 min** for a GABi-Gas ALOCAT; deferred to the end of a Formatumstellung window (CONTRL AHB 1.0 Kap. 2.3.1, Kap. 2.4.1) | the syntax check of the Übertragungsdatei |
//! | **APERAK** | 45 min Strom on every day but Samstag (Samstag → Sonntag 12:00); Gas: next Werktag 12:00 (Folgeprozess) or 3 Werktage (Initialprozess) | the message was accepted for processing |
//! | **Antwortfrist** | per PID — 11:00 of the 1. Werktag for a GPKE Anmeldung, 4 Werktage for a Gas Anmeldung, 3/5/7/1 WT for WiM Strom | the *business* answer is owed |
//!
//! **There is no 24-hour GPKE window**, under BK6-24-174 or anything else.
//! The technical acknowledgement is 45 minutes
//! ([`aperak_strom_due_at`]) and the business answer is a wall-clock instant on
//! the first Werktag after the Übertragungstag (`mako-pruefung`). A flat 24 h is
//! neither, and it is wrong in the direction that does not announce itself: it
//! reports a lapsed Frist as still running.
//!
//! ## Werktage
//!
//! ```rust
//! use mako_fristen::{self as fristen, HolidayCalendar};
//! use time::{Date, Month};
//!
//! // 5 Werktage after Monday 2025-01-06:
//! let start = Date::from_calendar_date(2025, Month::January, 6).unwrap();
//! let due   = fristen::add_werktage(start, 5, HolidayCalendar::BdewMaKo);
//! // Tue 07, Wed 08, Thu 09, Fri 10, Mon 13 → 2025-01-13
//! // (Saturday and Sunday are not Werktage in market communication)
//! assert_eq!(due, Date::from_calendar_date(2025, Month::January, 13).unwrap());
//! ```
//!
//! ## Holiday calendar: BDEW-defined, Germany-wide
//!
//! [`HolidayCalendar::BdewMaKo`] is the single holiday calendar used in all
//! BNetzA MaKo processes. BDEW EDI@Energy specifies a conservative-inclusive
//! approach: every public holiday observed in *any* German state is treated as
//! a non-Werktag. This guarantees no Frist is ever shorter than the AHB
//! requires. Per-state calendars are **not** used in BDEW MaKo.
//!
//! ## CONTRL Übertragungsquittung
//!
//! ```rust
//! use mako_fristen::{self as fristen, ContrlAnlass};
//! use time::{Date, Month, OffsetDateTime, Time};
//!
//! let received = OffsetDateTime::new_utc(
//!     Date::from_calendar_date(2026, Month::September, 9).unwrap(),
//!     Time::from_hms(9, 0, 0).unwrap(),
//! );
//! let due = fristen::contrl_due_at(received, ContrlAnlass::Regelfall);
//! assert_eq!(due - received, time::Duration::hours(6));
//! ```

#![forbid(unsafe_code)]
#![warn(clippy::pedantic, clippy::must_use_candidate)]
#![expect(
    clippy::doc_markdown,
    reason = "German MaKo terms produce many false positives"
)]

pub mod abmeldung;
pub mod antwort;
pub mod aufbewahrung;
pub mod e_rechnung;
pub mod empfaengerland;
pub mod ende;
pub mod meldung;
pub mod netzanschluss;
mod tagesbeginn;
pub mod vorlauf;

pub use tagesbeginn::{KeinTagesbeginn, Sparte, tag_des_beginns, tagesbeginn_utc};

use time::{Date, Duration, Month, OffsetDateTime, PrimitiveDateTime, Time, Weekday};
use time_tz::{OffsetDateTimeExt, OffsetResult, PrimitiveDateTimeExt, timezones};

// ── CONTRL Übertragungsquittung ───────────────────────────────────────────────

/// The default wall-clock hours within which a CONTRL must be sent after
/// receiving an EDIFACT interchange or APERAK.
///
/// CONTRL AHB 1.0 Kap. 2.3.1 (Gas) and Kap. 2.4.1 (Strom) state it identically: „Der
/// Empfänger der Übertragungsdatei oder APERAK teilt dem Absender
/// **unverzüglich, jedoch spätestens 6 Stunden** nach Erhalt … das Ergebnis
/// seiner syntaktischen Prüfung mittels der Nachricht CONTRL mit."
pub const CONTRL_FRIST_HOURS: i64 = 6;

/// Minutes within which a Strom Syntaxfehlermeldung on a UTILMD or ORDERS must
/// go out on a day other than Saturday (CONTRL AHB 1.0 Kap. 2.4.1).
///
/// „Wird eine UTILMD oder ORDERS übertragen, so ist der Empfänger … verpflichtet,
/// dem Absender unverzüglich, jedoch **spätestens 15 Minuten** nach Eingang der
/// Übertragungsdatei eine Syntaxfehlermeldungen per CONTRL zu senden, falls die
/// Übertragungsdatei syntaktisch falsch ist." On a Saturday the same sentence
/// gives 6 hours instead.
pub const CONTRL_STROM_SCHNELL_MINUTEN: i64 = 15;

/// Minutes within which the CONTRL on a GABi-Gas ALOCAT must go out
/// (CONTRL AHB 1.0 Kap. 2.3.1).
///
/// „Beim Prozess der ALOCAT-Übermittlung vom NB an den MGV nach GABi Gas muss
/// binnen **45 Minuten** nach Erhalt einer ALOCAT-Nachricht die zugehörige
/// CONTRL versendet werden."
pub const CONTRL_ALOCAT_MINUTEN: i64 = 45;

/// Deadline label used in the `DeadlineStore` for CONTRL delivery obligations.
///
/// Register a `Deadline` with this label when enqueueing a CONTRL `PendingOutbox`
/// entry. The outbox worker clears the deadline after successful CONTRL delivery.
/// A deadline that fires before the CONTRL was delivered is a violated Frist
/// (CONTRL AHB 1.0 Kap. 2.3.1 / Kap. 2.4.1).
///
/// The label does not name a window, because the window is not one number:
/// [`contrl_due_at`] answers 6 hours, 45 minutes or 15 minutes depending on what
/// arrived and in which Sparte, and defers to the end of a Formatumstellung
/// window when the deadline falls inside one.
pub const CONTRL_FRIST_LABEL: &str = "contrl-delivery-window";

/// What the CONTRL is answering — the pair that decides its window.
///
/// CONTRL AHB 1.0 states three windows, and which applies follows the message
/// that arrived rather than the CONTRL itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ContrlAnlass {
    /// Any interchange or APERAK not named by a shorter window: 6 hours
    /// (Kap. 2.3.1, Kap. 2.4.1).
    Regelfall,
    /// A Strom UTILMD or ORDERS: 15 minutes, or 6 hours when it arrived on a
    /// Saturday (Kap. 2.4.1).
    StromUtilmdOderOrders,
    /// A GABi-Gas ALOCAT from the NB to the MGV: 45 minutes (Kap. 2.3.1).
    GasAlocat,
}

/// Compute the CONTRL delivery deadline for `anlass`.
///
/// Saturday is decided on the **Berlin** weekday, because the AHB dates the
/// exception in gesetzlicher deutscher Zeit — an interchange arriving 23:30 UTC
/// on a Friday is already Saturday in Germany.
///
/// # Example
///
/// ```rust
/// use mako_fristen::{self as fristen, ContrlAnlass};
/// use time::{Date, Month, OffsetDateTime, Time};
///
/// // A fixed Wednesday: neither the Saturday exception nor a Formatumstellung
/// // window applies, so both windows are the plain ones.
/// let received = OffsetDateTime::new_utc(
///     Date::from_calendar_date(2026, Month::September, 9).unwrap(),
///     Time::from_hms(9, 0, 0).unwrap(),
/// );
/// assert_eq!(
///     fristen::contrl_due_at(received, ContrlAnlass::Regelfall) - received,
///     time::Duration::hours(6)
/// );
/// assert_eq!(
///     fristen::contrl_due_at(received, ContrlAnlass::GasAlocat) - received,
///     time::Duration::minutes(45)
/// );
/// ```
#[must_use]
pub fn contrl_due_at(received: OffsetDateTime, anlass: ContrlAnlass) -> OffsetDateTime {
    let due = match anlass {
        ContrlAnlass::Regelfall => received + Duration::hours(CONTRL_FRIST_HOURS),
        ContrlAnlass::GasAlocat => received + Duration::minutes(CONTRL_ALOCAT_MINUTEN),
        ContrlAnlass::StromUtilmdOderOrders => {
            let berlin = timezones::db::europe::BERLIN;
            if received.to_timezone(berlin).weekday() == Weekday::Saturday {
                received + Duration::hours(CONTRL_FRIST_HOURS)
            } else {
                received + Duration::minutes(CONTRL_STROM_SCHNELL_MINUTEN)
            }
        }
    };
    match formatumstellung_toleranz_ende(due) {
        Some(ende) if ende > due => ende,
        _ => due,
    }
}

/// The end of the Formatumstellung window `at` falls in, if any.
///
/// CONTRL AHB 1.0 Kap. 2.3.1 and Kap. 2.4.1 close identically: „Abweichungen von diesen
/// Fristen sind von den Marktpartnern zu akzeptieren im Zeitraum der
/// Formatumstellung vom **31.3. 18.00 Uhr bis 2.4. 00:00 Uhr** gesetzlicher
/// deutscher Zeit (bei einer Formatumstellung zum 01.04.) bzw. vom **30.9.
/// 18.00 Uhr bis 2.10. 00:00 Uhr** (bei einer Formatumstellung zum 01.10.)."
///
/// A CONTRL owed inside that window is owed at its end instead: a deviation
/// happening in the window must be accepted, and one still outstanding when the
/// window closes is a deviation outside it. Without this a Formatumstellung
/// weekend reports every CONTRL as late — a violation the AHB says the
/// counterparty may not raise.
///
/// The AHB's third case — a Formatumstellung the BNetzA dates away from 01.04.
/// or 01.10., tolerated from six hours before that day until its end — is not
/// modelled: it needs the date the Festlegung names, and no such date stands.
/// The two regular windows are the ones the format calendar actually uses.
fn formatumstellung_toleranz_ende(at: OffsetDateTime) -> Option<OffsetDateTime> {
    let jahr = berlin_date(at).year();
    // Both bounds are Berlin wall-clock, so the window is 30 hours in winter
    // and in summer alike — neither edge crosses a DST transition.
    for (von_monat, von_tag, bis_monat, bis_tag) in [
        (Month::March, 31, Month::April, 2),
        (Month::September, 30, Month::October, 2),
    ] {
        let (Ok(von_datum), Ok(bis_datum)) = (
            Date::from_calendar_date(jahr, von_monat, von_tag),
            Date::from_calendar_date(jahr, bis_monat, bis_tag),
        ) else {
            continue;
        };
        let von = berlin_at(von_datum, Time::from_hms(18, 0, 0).expect("18:00 is valid"));
        let bis = berlin_midnight(bis_datum);
        if at >= von && at < bis {
            return Some(bis);
        }
    }
    None
}

// ── APERAK Strom 45-minute / Saturday-noon sending window ────────────────────

/// Minutes within which a Strom APERAK for a UTILMD or an ORDERS must be sent.
///
/// APERAK AHB 1.1 Kap. 2.4.1 states the 45 minutes **unqualified** and carves out
/// **Samstag** alone, so this applies on every other day — Sunday included.
/// There is no Montag–Freitag restriction in the document; a „weekday" reading
/// silently grants an extra day on Sundays, on a window measured in minutes.
///
/// Do not attach a verbatim quotation here that has not been grepped out of the
/// PDF: the Mo–Fr reading entered this file once before, carried by an invented
/// one.
pub const APERAK_STROM_UTILMD_ORDERS_MINUTES: i64 = 45;

/// Shared prefix of every APERAK delivery-window label.
///
/// The outbox worker discharges a window under this prefix when the APERAK it
/// was watching is delivered, so a window that *does* fire means the obligation
/// really was missed. Any new APERAK window label must keep the prefix, or it
/// will outlive its obligation and raise a false regulatory alert on every
/// process.
pub const APERAK_WINDOW_LABEL_PREFIX: &str = "aperak-";

/// Does delivering `message_type` discharge the delivery window `label`?
///
/// A **delivery window** is a deadline that exists to ask one question: *did
/// this message go out in time?* Once it has gone out the question is settled,
/// and the window has to be retired — a window that outlives its obligation
/// fires for every process, including every one that answered on time, and the
/// scheduler cannot tell those apart, because a deadline it hands out is late
/// by construction (`due_now` selects on `due_at <= now`).
///
/// Used by `mako_engine::builder::OutboxWorker::run` on
/// successful delivery. Adding a delivery window means adding it here too;
/// forgetting turns its miss counter into a count of *processes started*.
///
/// # Example
///
/// ```rust
/// use mako_fristen::{
///     discharges_delivery_window, APERAK_STROM_WINDOW_LABEL, CONTRL_FRIST_LABEL,
/// };
///
/// assert!(discharges_delivery_window("APERAK", APERAK_STROM_WINDOW_LABEL));
/// assert!(discharges_delivery_window("CONTRL", CONTRL_FRIST_LABEL));
/// // A message never discharges another message's window.
/// assert!(!discharges_delivery_window("CONTRL", APERAK_STROM_WINDOW_LABEL));
/// // Nor does it touch a process-response deadline that shares the stream.
/// assert!(!discharges_delivery_window("APERAK", "gpke-response-window"));
/// ```
#[must_use]
pub fn discharges_delivery_window(message_type: &str, label: &str) -> bool {
    match message_type {
        // Strom 45 min, Gas Folgeprozess and Gas Initialprozess all share the
        // prefix, and all are discharged by the same delivery.
        "APERAK" => label.starts_with(APERAK_WINDOW_LABEL_PREFIX),
        "CONTRL" => label == CONTRL_FRIST_LABEL,
        _ => false,
    }
}

/// Is `label` a delivery window rather than a business Frist?
///
/// The labels [`discharges_delivery_window`] retires on delivery. One that
/// fires is a regulatory alert about a message that did not go out — never a
/// step in the business process it rode beside, so no workflow decides it.
///
/// ```rust
/// use mako_fristen::{is_delivery_window, APERAK_GAS_INITIALPROZESS_LABEL, CONTRL_FRIST_LABEL};
///
/// assert!(is_delivery_window(APERAK_GAS_INITIALPROZESS_LABEL));
/// assert!(is_delivery_window(CONTRL_FRIST_LABEL));
/// assert!(!is_delivery_window("geli-gas-antwortfrist"));
/// ```
#[must_use]
pub fn is_delivery_window(label: &str) -> bool {
    ["APERAK", "CONTRL"]
        .iter()
        .any(|message_type| discharges_delivery_window(message_type, label))
}

/// Deadline label for Strom APERAK 45-minute sending obligations.
///
/// Register a `mako_engine::deadline::Deadline` with this label after
/// enqueuing an outbound Strom APERAK.  If this deadline fires before the APERAK
/// is delivered, the OutboxWorker has not completed delivery within the 45-minute
/// window required by APERAK AHB 1.1 Kap. 2.4.1.
pub const APERAK_STROM_WINDOW_LABEL: &str = "aperak-strom-45min-window";

/// Compute the Strom APERAK sending deadline after receiving a Strom UTILMD or
/// ORDERS message.
///
/// Returns the deadline by which the receiver **must dispatch its APERAK**:
///
/// | `received` Berlin weekday | Deadline |
/// |---|---|
/// | Saturday | next Sunday 12:00 Berlin local time |
/// | any other day | `received + 45 minutes` |
///
/// **Regulatory basis:** APERAK AHB 1.1 Kap. 2.4.1, which states the 45 minutes
/// **unqualified** and carves out Saturday alone:
///
/// *"Wird eine UTILMD oder ORDERS übertragen, so ist der Empfänger der
/// entsprechenden Übertragungsdatei verpflichtet dem Absender unverzüglich,
/// jedoch spätestens **45 Minuten** nach Eingang der Übertragungsdatei das
/// Ergebnis der Verarbeitbarkeitsprüfung per APERAK mitzuteilen … Wird an
/// **Samstagen** eine UTILMD oder ORDERS übertragen, so ist der Empfänger …
/// verpflichtet … spätestens bis zum **Sonntag, 12 Uhr** gesetzlicher deutscher
/// Zeit eine APERAK zu senden."*
///
/// So Sunday is not a special case in the document and is not one here: the
/// document names one exception and it is Saturday.
///
/// This is the UTILMD/ORDERS rule only. The general Strom window in the same
/// section — everything that is not a UTILMD or an ORDERS — is the **next
/// Werktag 12 Uhr**, which is twenty times looser; see
/// [`aperak_strom_allgemein_due_at`].
///
/// # Panics
///
/// Panics if the date arithmetic for the Sunday computation overflows the
/// calendar (unreachable for any date within the Gregorian calendar range).
/// Also panics if `12:00:00` cannot be constructed as a `time::Time`
/// (statically valid — not a reachable panic).
///
/// # Example
///
/// ```rust
/// use mako_fristen as fristen;
/// use time::{Date, Month, OffsetDateTime, Time, UtcOffset};
///
/// // Monday 2025-01-06 10:00 UTC (= 11:00 CET): deadline = 10:45 UTC
/// let received = OffsetDateTime::new_utc(
///     Date::from_calendar_date(2025, Month::January, 6).unwrap(),
///     Time::from_hms(10, 0, 0).unwrap(),
/// );
/// let due = fristen::aperak_strom_due_at(received);
/// assert_eq!(due - received, time::Duration::minutes(45));
/// ```
#[must_use]
pub fn aperak_strom_due_at(received: OffsetDateTime) -> OffsetDateTime {
    let berlin = timezones::db::europe::BERLIN;
    let berlin_dt = received.to_timezone(berlin);

    if berlin_dt.weekday() == Weekday::Saturday {
        // APERAK AHB 1.1 Kap. 2.4.1: received on Saturday → by next Sunday 12:00 Berlin.
        let sunday = berlin_dt
            .date()
            .next_day()
            .expect("date overflow — unreachable for any practical date");
        // 12:00 Berlin is never inside a DST gap (transitions happen at 02:00).
        let noon_primitive =
            PrimitiveDateTime::new(sunday, Time::from_hms(12, 0, 0).expect("12:00:00 is valid"));
        match noon_primitive.assume_timezone(berlin) {
            OffsetResult::Some(dt) => dt.to_offset(time::UtcOffset::UTC),
            OffsetResult::Ambiguous(earlier, _) => earlier.to_offset(time::UtcOffset::UTC),
            OffsetResult::None => {
                // 12:00 is never inside a DST gap for Europe/Berlin.  Should never happen.
                received + Duration::hours(26)
            }
        }
    } else {
        // Every other day: 45 wall-clock minutes. The AHB carves out Saturday
        // and nothing else.
        received + Duration::minutes(APERAK_STROM_UTILMD_ORDERS_MINUTES)
    }
}

/// Deadline label for the general Strom APERAK sending obligation — every Strom
/// message that is not a UTILMD or an ORDERS, owed by the next Werktag 12 Uhr
/// ([`aperak_strom_allgemein_due_at`], APERAK AHB 1.1 Kap. 2.4.1).
///
/// Carries [`APERAK_WINDOW_LABEL_PREFIX`], so the delivery of the APERAK
/// discharges it ([`discharges_delivery_window`]).
///
/// ```rust
/// use mako_fristen::{discharges_delivery_window, is_delivery_window, APERAK_STROM_ALLGEMEIN_LABEL};
///
/// assert!(is_delivery_window(APERAK_STROM_ALLGEMEIN_LABEL));
/// assert!(discharges_delivery_window("APERAK", APERAK_STROM_ALLGEMEIN_LABEL));
/// ```
pub const APERAK_STROM_ALLGEMEIN_LABEL: &str = "aperak-strom-naechster-wt-1200";

/// Compute the Strom APERAK sending deadline for a message that is **not** a
/// UTILMD or an ORDERS.
///
/// APERAK AHB 1.1 Kap. 2.4.1 opens with the general Strom rule and only then carves
/// out UTILMD/ORDERS:
///
/// *"Das Ergebnis der Verarbeitbarkeitsprüfung aller in einer Übertragungsdatei
/// enthaltenen Geschäftsvorfälle hat der Empfänger der Übertragungsdatei dem
/// Absender unverzüglich, jedoch spätestens **bis zum nächsten Werktag 12 Uhr**
/// gesetzlicher deutscher Zeit nach Eingang der Übertragungsdatei, per APERAK
/// mitzuteilen."*
///
/// So a Strom MSCONS, INVOIC, REMADV or IFTSTA has until noon on the next
/// Werktag, not 45 minutes. [`aperak_strom_due_at`] is the UTILMD/ORDERS
/// carve-out and is roughly twenty times tighter; applying it to the rest of
/// the Strom traffic reports a breach on every message that takes longer than
/// three quarters of an hour to acknowledge.
///
/// Same shape as the Gas Folgeprozess window, and deliberately a separate
/// function: the two rest on different sections, and a shared one would let a
/// change to either silently move the other.
///
/// # Panics
///
/// Panics if the date arithmetic overflows the calendar (unreachable for any
/// practical date).
///
/// # Example
///
/// ```rust
/// use mako_fristen as fristen;
/// use time::{Date, Month, OffsetDateTime, Time};
///
/// // Monday 2025-01-06 10:00 UTC → Tuesday 2025-01-07 12:00 Berlin.
/// let received = OffsetDateTime::new_utc(
///     Date::from_calendar_date(2025, Month::January, 6).unwrap(),
///     Time::from_hms(10, 0, 0).unwrap(),
/// );
/// let due = fristen::aperak_strom_allgemein_due_at(received);
/// assert_eq!(
///     fristen::berlin_date(due),
///     Date::from_calendar_date(2025, Month::January, 7).unwrap()
/// );
/// ```
#[must_use]
pub fn aperak_strom_allgemein_due_at(received: OffsetDateTime) -> OffsetDateTime {
    let berlin = timezones::db::europe::BERLIN;
    let received_date = received.to_timezone(berlin).date();
    let next_day = received_date
        .next_day()
        .expect("date overflow — unreachable for any practical date");
    noon_berlin(next_werktag(next_day, HolidayCalendar::BdewMaKo))
}

// ── APERAK Gas sending windows ────────────────────────────────────────────────

/// Deadline label for Gas APERAK sending obligations on Folgeprozesse.
///
/// Per APERAK AHB 1.1 Kap. 2.3.1 (Gas rules):
/// „Bei Verarbeitbarkeitsfehlern in Geschäftsvorfällen von Folgeprozessen teilt
/// der Empfänger … unverzüglich, jedoch spätestens bis zum nächsten Werktag
/// 12 Uhr gesetzlicher deutscher Zeit nach Eingang des Geschäftsvorfalls, diesen
/// per APERAK mit."
///
/// Folgeprozesse are messages that follow up on an existing process
/// (confirmations, rejections, status messages).
pub const APERAK_GAS_FOLGEPROZESS_LABEL: &str = "aperak-gas-folgeprozess-naechster-wt-1200";

/// Deadline label for Gas APERAK sending obligations on Initialprozesse.
///
/// Per APERAK AHB 1.1 Kap. 2.3.1 (Gas rules):
/// „Bei Verarbeitbarkeitsfehlern in Geschäftsvorfällen von Initialprozessen
/// teilt der Empfänger … unverzüglich, jedoch spätestens 3 Werktage nach Eingang
/// des Geschäftsvorfalls, diesen per APERAK mit." — no clock time, so the window
/// runs to the end of the third Werktag.
///
/// Initialprozesse are messages that open a new business process
/// (Lieferbeginn-Anfragen, MSB-Anmeldungen, etc.).
pub const APERAK_GAS_INITIALPROZESS_LABEL: &str = "aperak-gas-initialprozess-3-werktage";

/// Compute the Gas APERAK sending deadline for **Folgeprozesse**.
///
/// Per APERAK AHB 1.1 Kap. 2.3.1: the receiver must dispatch the APERAK by the
/// **next Werktag at 12:00 Uhr Berliner Lokalzeit** after receiving the message.
///
/// | `received` Berlin local date | Deadline |
/// |---|---|
/// | Monday – Friday | next Werktag after the received date, 12:00 Berlin |
/// | Saturday | Monday 12:00 Berlin (or next Werktag if Monday is a holiday) |
/// | Sunday | Monday 12:00 Berlin (or next Werktag if Monday is a holiday) |
///
/// **Regulatory basis:** APERAK AHB 1.1 Kap. 2.3.1 — Gas Folgeprozesse.
///
/// # Panics
///
/// Panics if `12:00:00` cannot be constructed as a `time::Time` (statically
/// valid — not a reachable panic), or if date arithmetic overflows the calendar
/// (unreachable for any practical date), or if the timezone database cannot
/// resolve 12:00 Europe/Berlin (12:00 is never inside a DST gap).
///
/// # Example
///
/// ```rust
/// use mako_fristen as fristen;
/// use time::{Date, Month, OffsetDateTime, Time};
///
/// // Monday 2025-01-06 10:00 UTC (= 11:00 CET): next Werktag is Tuesday.
/// // Deadline: Tuesday 2025-01-07 12:00 CET = 11:00 UTC.
/// let received = OffsetDateTime::new_utc(
///     Date::from_calendar_date(2025, Month::January, 6).unwrap(),
///     Time::from_hms(10, 0, 0).unwrap(),
/// );
/// let due = fristen::aperak_gas_folgeprozess_due_at(received);
/// // 12:00 CET (UTC+1) = 11:00 UTC on 2025-01-07.
/// assert_eq!(due.to_offset(time::UtcOffset::UTC).hour(), 11);
/// ```
#[must_use]
pub fn aperak_gas_folgeprozess_due_at(received: OffsetDateTime) -> OffsetDateTime {
    let berlin = timezones::db::europe::BERLIN;
    let received_date = received.to_timezone(berlin).date();
    // "nächster Werktag" means the Werktag AFTER the received date.
    // First find the next calendar day, then advance to the next Werktag.
    let next_day = received_date
        .next_day()
        .expect("date overflow — unreachable for any practical date");
    let due_date = next_werktag(next_day, HolidayCalendar::BdewMaKo);
    noon_berlin(due_date)
}

/// Compute the Gas APERAK sending deadline for **Initialprozesse**.
///
/// Per APERAK AHB 1.1 Kap. 2.3.1: *"Bei Verarbeitbarkeitsfehlern in
/// Geschäftsvorfällen von Initialprozessen teilt der Empfänger der
/// Übertragungsdatei dem Absender unverzüglich, jedoch spätestens **3 Werktage
/// nach Eingang** des Geschäftsvorfalls, diesen per APERAK mit."*
///
/// The window is the **whole** third Werktag — the sentence names no clock
/// time. The „12 Uhr" belongs to the Folgeprozess rule in the paragraph above
/// it ([`aperak_gas_folgeprozess_due_at`]) and does not carry over; applying it
/// here removes twelve hours from every Gas Initialprozess window and raises a
/// breach the counterparty is not in.
///
/// **Regulatory basis:** APERAK AHB 1.1 Kap. 2.3.1 — Gas Initialprozesse.
///
/// # Panics
///
/// Same conditions as [`aperak_gas_folgeprozess_due_at`].
///
/// # Example
///
/// ```rust
/// use mako_fristen::{self as fristen, HolidayCalendar};
/// use time::{Date, Month, OffsetDateTime, Time};
///
/// // Monday 2025-01-06 10:00 UTC (= 11:00 CET):
/// // 3 Werktage = Tue 07, Wed 08, Thu 09 → deadline the end of Thu 2025-01-09.
/// let received = OffsetDateTime::new_utc(
///     Date::from_calendar_date(2025, Month::January, 6).unwrap(),
///     Time::from_hms(10, 0, 0).unwrap(),
/// );
/// let due = fristen::aperak_gas_initialprozess_due_at(received);
/// assert_eq!(
///     fristen::berlin_date(due),
///     Date::from_calendar_date(2025, Month::January, 9).unwrap()
/// );
/// ```
#[must_use]
pub fn aperak_gas_initialprozess_due_at(received: OffsetDateTime) -> OffsetDateTime {
    let berlin = timezones::db::europe::BERLIN;
    let start_date = received.to_timezone(berlin).date();
    let due_date = add_werktage(start_date, 3, HolidayCalendar::BdewMaKo);
    end_of_day_berlin(due_date)
}

/// The Gas Prüfidentifikatoren that open a business process — the
/// **Initialprozessschritte**, which carry the 3-Werktage APERAK window instead
/// of the next-Werktag-noon one.
///
/// The BDEW makes this decidable rather than a matter of judgement. APERAK AHB
/// 1.1 Kap. 2.1.3.6: the Initialprozessschritte of GeLi Gas, GPKE und WiM „sind im
/// EDI@Energy-Dokument ‚Anwendungsübersicht der Prüfidentifikatoren' daran zu
/// erkennen, dass in der Spalte ‚Zuordnung zu einem Objekt' die
/// Tupel-Kennzeichnung den (Teil-)String ‚ZO-F' enthält". Everything else is a
/// Folgeprozess and identifies purely by Markt-/Messlokations-ID.
///
/// The four Gas rows carrying `ZO-F` in *Anwendungsübersicht der
/// Prüfidentifikatoren* 4.0:
///
/// | PID | Anwendungsfall | Festlegung |
/// |---|---|---|
/// | 44001 | Anmeldung NN (Lieferbeginn) | GeLi Gas 2.0 |
/// | 44016 | Kündigung beim alten Lieferanten | GeLi Gas 2.0 |
/// | 44039 | Kündigung MSB | AWH WiM Gas 2.0 |
/// | 44042 | Anmeldung MSB (Beginn Messstellenbetrieb) | AWH WiM Gas 2.0 |
///
/// Note what is *not* here: the Ende MSB 44051 and the Verpflichtungsanfrage
/// 44168 are `ZO-T1`, so they are Folgeprozesse despite opening a Use-Case —
/// they identify an object that already exists.
pub const GAS_INITIALPROZESS_PIDS: &[u32] = &[44_001, 44_016, 44_039, 44_042];

/// The Gas APERAK sending deadline for an inbound Geschäftsvorfall, chosen by
/// its Prüfidentifikator.
///
/// Returns the instant **and** the deadline label to register it under, so the
/// two cannot drift apart. See [`GAS_INITIALPROZESS_PIDS`] for the rule.
#[must_use]
pub fn aperak_gas_due_at(pid: u32, received: OffsetDateTime) -> (&'static str, OffsetDateTime) {
    if GAS_INITIALPROZESS_PIDS.contains(&pid) {
        (
            APERAK_GAS_INITIALPROZESS_LABEL,
            aperak_gas_initialprozess_due_at(received),
        )
    } else {
        (
            APERAK_GAS_FOLGEPROZESS_LABEL,
            aperak_gas_folgeprozess_due_at(received),
        )
    }
}

/// Whether the Sparte's APERAK regime has a **positive** acknowledgement at all.
///
/// * **Strom** (APERAK AHB 1.1 Kap. 2.4): both polarities — `BGM+312`
///   Anerkennungsmeldung when the Geschäftsvorfall is processable, `BGM+313`
///   Verarbeitbarkeitsfehlermeldung when it is not.
/// * **Gas** (APERAK AHB 1.1 Kap. 2.3): the APERAK reports „ausschließlich" errors.
///   There is no Anerkennungsmeldung — silence past the Frist *is* the
///   acknowledgement — and every APERAK is answered with a CONTRL.
#[must_use]
pub const fn aperak_hat_anerkennungsmeldung(sparte_ist_gas: bool) -> bool {
    !sparte_ist_gas
}

/// The Europe/Berlin calendar date of `instant`.
///
/// A German market obligation is stated in calendar days — a Lieferbeginn, a
/// Rechnungsdatum, the day a Frist starts counting from. `OffsetDateTime::date`
/// answers the **UTC** date, which is the previous day for every instant
/// between 23:00 Berlin and midnight (22:00 in summer). One hour a night, every
/// such date is off by one, and nothing about the value says so.
///
/// # Example
///
/// ```rust
/// use mako_fristen::berlin_date;
/// use time::macros::{date, datetime};
///
/// // 00:30 Berlin on 1 February is 23:30 UTC on 31 January.
/// let instant = datetime!(2026-01-31 23:30 UTC);
/// assert_eq!(instant.date(), date!(2026-01-31));
/// assert_eq!(berlin_date(instant), date!(2026-02-01));
/// ```
///
/// **Only for instants that are instants.** A BO4E `date-time` field carrying a
/// pure date — `rechnungsdatum`, `wunschtermin`, a `Zeitraum` bound — is written
/// as UTC midnight and read back with `OffsetDateTime::date`; converting one of
/// those here answers the day before.
#[must_use]
pub fn berlin_date(instant: OffsetDateTime) -> Date {
    instant.to_timezone(timezones::db::europe::BERLIN).date()
}

/// `instant` on the German wall clock — the same instant, carrying the
/// Europe/Berlin offset in force then (CET or CEST).
///
/// For rendering an instant the way a German reader states it — „05.11.2026,
/// 11:00 Uhr" for `2026-11-05T10:00:00Z` — and for comparing such a statement
/// with the instant a service returned.
///
/// ```rust
/// use mako_fristen::in_berlin;
/// use time::macros::datetime;
///
/// let berlin = in_berlin(datetime!(2026-11-05 10:00 UTC));
/// assert_eq!((berlin.hour(), berlin.minute()), (11, 0));
/// let summer = in_berlin(datetime!(2026-07-01 10:00 UTC));
/// assert_eq!(summer.hour(), 12);
/// ```
#[must_use]
pub fn in_berlin(instant: OffsetDateTime) -> OffsetDateTime {
    instant.to_timezone(timezones::db::europe::BERLIN)
}

/// The instant in Europe/Berlin, when its local date is representable.
#[must_use]
pub fn checked_in_berlin(instant: OffsetDateTime) -> Option<OffsetDateTime> {
    use time_tz::{Offset as _, TimeZone as _};
    let offset = timezones::db::europe::BERLIN
        .get_offset_utc(&instant)
        .to_utc();
    instant.checked_to_offset(offset)
}

/// Now, expressed in the Europe/Berlin offset.
///
/// The same instant `OffsetDateTime::now_utc()` returns, carrying the German
/// wall clock rather than UTC. For a record a regulator reads — an audit row, a
/// dead-letter entry — that is the clock the obligation was stated in, and
/// converting at display time puts the conversion in as many places as there
/// are readers.
#[must_use]
pub fn berlin_now() -> OffsetDateTime {
    OffsetDateTime::now_utc().to_timezone(timezones::db::europe::BERLIN)
}

/// Today, as the German market states it — the Europe/Berlin calendar date.
///
/// The one answer to „welcher Tag ist heute" for every business decision:
/// which price slice is in force, which profile version applies, what date an
/// invoice carries, which day a Frist starts counting from. See
/// [`berlin_date`] for why the UTC date is not that answer.
#[must_use]
pub fn heute() -> Date {
    berlin_date(OffsetDateTime::now_utc())
}

/// The instant at which the Europe/Berlin **calendar** day `date` begins,
/// expressed in UTC.
///
/// Consecutive days tile the timeline without gap or overlap across both DST
/// transitions, so `[berlin_midnight(from), berlin_midnight(to.next_day()))`
/// is exactly the German calendar window `from..=to` — the window a Strom
/// billing period, a Bilanzierungsmonat and a § 41a Lastgang query all mean. A
/// window built from UTC midnights loses the first hour of the first day and
/// gains the last hour of the day after the last.
///
/// **Not the Gastag.** Gas balances on a day running 06:00 → 06:00 Berlin
/// (Art. 3 Nr. 6 VO (EU) 312/2014, KoV), which is a different boundary and a
/// different date for the six hours before it opens. Use
/// `mako_gabi_gas::GasDay` — or `metering::DayBoundary::Gas` — for
/// anything settled on a gas day; this function is the electricity and
/// calendar-date answer only. For the UTC instant an EDIFACT process date
/// carries in either Sparte, [`tagesbeginn_utc`] answers both.
///
/// # Panics
///
/// Panics if the timezone database cannot resolve local midnight, which the
/// Europe/Berlin transitions (02:00 → 03:00) never touch.
#[must_use]
pub fn berlin_midnight(date: Date) -> OffsetDateTime {
    berlin_at(date, Time::MIDNIGHT).to_offset(time::UtcOffset::UTC)
}

/// Construct an [`OffsetDateTime`] at `at` Europe/Berlin on `date`, in UTC.
///
/// Every Frist in the BDEW MaKo rulebook is stated in German local time, so a
/// deadline is only correct if the wall-clock hour is resolved against
/// Europe/Berlin and *then* converted. Doing the arithmetic in UTC produces a
/// deadline that is one hour wrong for half the year — a reportable BNetzA
/// violation with no visible signal.
///
/// # Panics
///
/// Panics if the timezone database cannot resolve `at` on `date`. `at` must not
/// fall inside the 02:00–03:00 Europe/Berlin DST gap; every Frist clock time in
/// the rulebook (05:00, 06:00, 09:00, 11:00, 12:00, 17:00, end-of-day) is outside
/// it.
#[must_use]
pub fn berlin_at(date: Date, at: Time) -> OffsetDateTime {
    let berlin = timezones::db::europe::BERLIN;
    let local = PrimitiveDateTime::new(date, at);
    match local.assume_timezone(berlin) {
        OffsetResult::Some(dt) => dt,
        // A folded (repeated) local time resolves to the earlier instant: the
        // earlier one is the shorter Frist, and a Frist must never be widened
        // by an accident of the calendar.
        OffsetResult::Ambiguous(earlier, _later) => earlier,
        OffsetResult::None => {
            // Unreachable for every clock time the rulebook uses. If we land
            // here the timezone database is corrupt or absent. Panic rather
            // than silently computing a wrong regulatory deadline.
            panic!(
                "CRITICAL: timezone database failure — could not resolve \
                 {at} Europe/Berlin for date {date}. \
                 Cannot compute a correct regulatory Frist. \
                 Ensure tzdata is installed and up to date."
            );
        }
    }
}

/// Construct an [`OffsetDateTime`] at 12:00 Europe/Berlin on `date`, in UTC.
#[must_use]
fn noon_berlin(date: Date) -> OffsetDateTime {
    berlin_at(date, Time::from_hms(12, 0, 0).expect("12:00:00 is valid"))
        .to_offset(time::UtcOffset::UTC)
}

/// The **last moment of `date`** in Europe/Berlin.
///
/// The rulebook's „bis zum Ablauf des … Werktags" is a day-granular Frist: it
/// runs to the end of that calendar day in German local time, not to an
/// end-of-business hour. Sizing such a Frist at 17:00 expires it seven hours
/// early and reports a met obligation as a missed one.
///
/// „Ablauf des Tages" is the last instant of it, so the Frist carries to the
/// final nanosecond rather than to 23:59:59.0. The difference is the last
/// second of every such day, and it falls the way that reports a met obligation
/// as a breach — the same direction, and the same argument, as the 17:00 case.
///
/// # Panics
///
/// Panics under the same conditions as [`berlin_at`].
#[must_use]
pub fn end_of_day_berlin(date: Date) -> OffsetDateTime {
    berlin_at(
        date,
        Time::from_hms_nano(23, 59, 59, 999_999_999).expect("the last instant of a day is valid"),
    )
}

/// „… Uhr des 1. Werktags nach dem ÜT" — the dominant answer-Frist shape in
/// GPKE Teil 2.
///
/// The BNetzA sequence diagrams state every business answer window as a
/// wall-clock instant on the **first Werktag strictly after the day the message
/// arrived** (the ÜT), in German local time:
///
/// | Process | Trigger | Answerer | `at` |
/// |---|---|---|---|
/// | Lieferbeginn | 55001 / 55077 | NB | 11:00 |
/// | Lieferende von LF an NB | 55004 | NB | 06:00 |
/// | Lieferende von NB an LF | 55007 | LF | 05:00 |
/// | Anfrage zur Beendigung der Zuordnung | 55010 | LFA | 09:00 |
///
/// This is **not** interchangeable with a flat 24-hour window, and the error
/// runs in both directions: a message that arrives on a Friday afternoon has
/// until Monday, while one that arrives on a Tuesday evening has less than
/// sixteen hours. A 24-hour approximation both raises false "missed deadline"
/// alarms and, worse, reports a genuinely lapsed Frist as still running.
///
/// # Panics
///
/// Panics under the same conditions as [`berlin_at`].
///
/// # Example
///
/// ```rust
/// use mako_fristen::{self as fristen, HolidayCalendar};
/// use time::{Date, Month, OffsetDateTime, Time, UtcOffset};
///
/// // Friday 2025-01-10 14:00 CET: the next Werktag is Monday the 13th.
/// let received = OffsetDateTime::new_utc(
///     Date::from_calendar_date(2025, Month::January, 10).unwrap(),
///     Time::from_hms(13, 0, 0).unwrap(),
/// );
/// let due = fristen::next_werktag_at(
///     received,
///     Time::from_hms(11, 0, 0).unwrap(),
///     HolidayCalendar::BdewMaKo,
/// );
/// assert_eq!(due.date(), Date::from_calendar_date(2025, Month::January, 13).unwrap());
/// // 11:00 CET (UTC+1 in January) = 10:00 UTC.
/// assert_eq!(due.to_offset(UtcOffset::UTC).hour(), 10);
/// ```
#[must_use]
pub fn next_werktag_at(received: OffsetDateTime, at: Time, cal: HolidayCalendar) -> OffsetDateTime {
    nth_werktag_at(received, 1, at, cal)
}

/// „Unverzüglich, jedoch spätester ÜZ ist `at` Uhr des `n`. WT nach dem ÜT."
///
/// The generalisation of [`next_werktag_at`]: the deadline falls at `at` on the
/// `n`-th Werktag **strictly after** the arrival day, in German local time.
/// `n = 1` is the ordinary GPKE Teil 2 shape; the Neuanlage answer window is
/// `00:00 Uhr des 61. WT nach dem ÜT` — the same shape with a larger `n`, not a
/// duration.
///
/// `n = 0` is meaningless here (the ÜT itself is not „nach dem ÜT") and is
/// treated as `1`.
///
/// # Panics
///
/// Never for any practical date; the internal `next_day` cannot overflow inside
/// the representable calendar range.
#[must_use]
pub fn nth_werktag_at(
    received: OffsetDateTime,
    n: u32,
    at: Time,
    cal: HolidayCalendar,
) -> OffsetDateTime {
    let berlin = timezones::db::europe::BERLIN;
    let received_date = received.to_timezone(berlin).date();
    // „nach dem ÜT" — strictly after the arrival day, then forward to the first
    // Werktag.
    let day_after = received_date
        .next_day()
        .expect("date overflow — unreachable for any practical date");
    let first = next_werktag(day_after, cal);
    let target = if n <= 1 {
        first
    } else {
        add_werktage(first, n - 1, cal)
    };
    berlin_at(target, at)
}

/// „unverzüglich, spätestens jedoch bis zum Ablauf des `werktage`. Werktags
/// nach Eingang" — the GeLi Gas answer-Frist shape.
///
/// GeLi Gas 3.0 Kap. 2.6 fixes the counting rule: „Die Frist beginnt gemäß
/// § 187 Abs. 1 BGB mit Beginn des auf den Meldungseingang folgenden Werktags."
/// The arrival day is therefore not counted, and the Frist ends at the **end**
/// of the `werktage`-th Werktag after it.
///
/// | Process | Trigger | Answerer | `werktage` |
/// |---|---|---|---|
/// | Anmeldung (Lieferbeginn) | 44001 | NB | 4 |
/// | Abmeldung (Lieferende) | 44004 | NB | 3 |
///
/// The same instant as [`deadline_at_werktage`]: „Ablauf des n. Werktags" and
/// „spätester ÜT ist der n. WT" are one Frist shape, and both run to the end of
/// the day they name.
///
/// # Panics
///
/// Panics under the same conditions as [`berlin_at`].
#[must_use]
pub fn end_of_werktag_after(
    received: OffsetDateTime,
    werktage: u32,
    cal: HolidayCalendar,
) -> OffsetDateTime {
    let berlin = timezones::db::europe::BERLIN;
    let received_date = received.to_timezone(berlin).date();
    end_of_day_berlin(add_werktage(received_date, werktage, cal))
}

/// Selects which set of public holidays to observe when counting Werktage.
///
/// BDEW MaKo processes use a single Germany-wide holiday calendar defined by
/// BDEW EDI@Energy. This calendar is conservative-inclusive: it treats every
/// public holiday observed in *any* German state as a non-Werktag, ensuring
/// no deadline is ever shorter than the AHB requires for any counterparty.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HolidayCalendar {
    /// BDEW-defined Germany-wide holiday calendar for MaKo Werktag calculations.
    ///
    /// This is the single calendar used by all BNetzA MaKo processes (GPKE,
    /// WiM, GeLi Gas, MABIS). BDEW EDI@Energy specifies a conservative-inclusive
    /// approach: every holiday observed in *any* German state is treated as a
    /// non-Werktag. This guarantees that no APERAK Frist is ever computed shorter
    /// than the AHB requires for any market participant in Germany.
    ///
    /// Includes the 9 nationwide (*bundesweite*) public holidays **plus** all
    /// *Landesfeiertage* that are observed in at least one German state:
    ///
    /// MaKo also treats 24 and 31 December as non-working days (GPKE Teil 1,
    /// BK6-24-174, Werktag definition, p. 27).
    ///
    /// | Date | Non-working day | Scope |
    /// |------|---------|--------|
    /// | 1 Jan | Neujahr | all |
    /// | 6 Jan | Heilige Drei Könige | BY, BW, ST |
    /// | 8 Mar | Internationaler Frauentag | BE, MV |
    /// | 1 May | Tag der Arbeit | all |
    /// | 20 Sep | Weltkindertag | TH |
    /// | 3 Oct | Tag der Deutschen Einheit | all |
    /// | 31 Oct | Reformationstag | BB, HB, HH, MV, NI, SN, ST, SH, TH |
    /// | 1 Nov | Allerheiligen | BW, BY, NW, RP, SL |
    /// | Wed before 23 Nov | Buß- und Bettag | SN |
    /// | 24 Dec | Heiligabend (MaKo non-working day) | all |
    /// | 25 Dec | 1. Weihnachtstag | all |
    /// | 26 Dec | 2. Weihnachtstag | all |
    /// | 31 Dec | Silvester (MaKo non-working day) | all |
    /// | Easter−2 | Karfreitag | all |
    /// | Easter+1 | Ostermontag | all |
    /// | Easter+39 | Christi Himmelfahrt | all |
    /// | Easter+49 | Pfingstsonntag | all |
    /// | Easter+50 | Pfingstmontag | all |
    /// | Easter+60 | Fronleichnam | BW, BY, HE, NW, RP, SL, SN (parts), TH (parts) |
    /// | 15 Aug | Mariä Himmelfahrt | BY, SL |
    ///
    /// Augsburger Friedensfest (8 Aug) is deliberately absent: it is observed by
    /// the city of Augsburg, not by a Bundesland, so the BDEW rule does not
    /// extend it nationwide — and the published Feiertagskalender omits it.
    ///
    /// **Rationale**: A counterparty in any of these states is legally entitled
    /// not to process messages on their regional holiday. Using a maximally
    /// inclusive calendar ensures no deadline is shorter than the AHB requires
    /// for any market participant in Germany, at the cost of occasionally
    /// granting one extra day to counterparties in states where that day is a
    /// regular Werktag.
    BdewMaKo,
}

// ── Wall-clock helpers ────────────────────────────────────────────────────────

/// Add `hours` wall-clock hours to `from`.
///
/// Use this for windows the Festlegungen state as wall-clock durations — the
/// CONTRL 6 h Übertragungsquittung and the 45-minute Strom APERAK. Weekends and
/// public holidays do **not** extend such a window.
///
/// There is **no** 24-hour GPKE Lieferantenwechsel window; see
/// [`antwort::GPKE_IS_NOT_TWENTY_FOUR_HOURS`].
///
/// # Example
///
/// ```rust
/// use mako_fristen as fristen;
/// use time::OffsetDateTime;
///
/// let received = OffsetDateTime::now_utc();
/// let due = fristen::add_hours(received, 6);   // the CONTRL window
/// assert_eq!(due - received, time::Duration::hours(6));
/// ```
#[must_use]
pub fn add_hours(from: OffsetDateTime, hours: u32) -> OffsetDateTime {
    from + Duration::hours(i64::from(hours))
}

// ── Werktage helpers ──────────────────────────────────────────────────────────
/// Add calendar months, clamping the day to the target month’s last day.
/// Returns `None` if the resulting date is outside the supported range.
///
/// ```
/// use time::macros::date;
/// assert_eq!(mako_fristen::add_months(date!(2026-01-31), 1), Some(date!(2026-02-28)));
/// assert_eq!(mako_fristen::add_months(time::Date::MAX, 1), None);
/// ```
#[must_use]
pub fn add_months(date: Date, n: u32) -> Option<Date> {
    checked_shift_months(date, i64::from(n))
}

/// Shift a date `n` calendar months back, clamping to the month's last day.
///
/// The mirror of [`add_months`]; see it for why `Date::replace_month` is not a
/// substitute.
#[must_use]
pub fn subtract_months(date: Date, n: u32) -> Option<Date> {
    checked_shift_months(date, -i64::from(n))
}

fn checked_shift_months(date: Date, delta: i64) -> Option<Date> {
    let total = i64::from(date.year()) * 12 + i64::from(u8::from(date.month())) - 1 + delta;
    let year = i32::try_from(total.div_euclid(12)).ok()?;
    let month = Month::try_from(u8::try_from(total.rem_euclid(12) + 1).ok()?).ok()?;
    let day = date.day().min(time::util::days_in_month(month, year));
    Date::from_calendar_date(year, month, day).ok()
}

/// Add `n` Werktage (working days) to `from`.
///
/// GPKE (BK6-24-174) Teil 1: a Werktag is any day that is not a Saturday, a
/// Sunday or a public holiday. A holiday observed in any single Bundesland
/// counts nationwide, and 24.12. and 31.12. count as holidays.
///
/// Use this for **WiM / GeLi Gas / MABIS** deadlines.
///
/// # Semantics of `n = 0`
///
/// Returns `from` unchanged regardless of whether `from` is itself a Werktag.
/// To find the first Werktag on or after a given date, use
/// [`next_werktag`] instead.
///
/// # Example
///
/// ```rust
/// use mako_fristen::{self as fristen, HolidayCalendar};
/// use time::{Date, Month};
///
/// // Monday + 5 Werktage. Saturday and Sunday are not Werktage:
/// let start = Date::from_calendar_date(2025, Month::January, 6).unwrap();
/// let due   = fristen::add_werktage(start, 5, HolidayCalendar::BdewMaKo);
/// // Tue 07, Wed 08, Thu 09, Fri 10, Mon 13 → 2025-01-13
/// assert_eq!(due, Date::from_calendar_date(2025, Month::January, 13).unwrap());
/// ```
///
/// # Panics
///
/// Panics if date arithmetic overflows the calendar (unreachable for any
/// realistic date within the Gregorian calendar range).
#[must_use]
pub fn add_werktage(from: Date, n: u32, cal: HolidayCalendar) -> Date {
    checked_add_werktage(from, n, cal).expect("date overflow")
}

/// Add Werktage when the result fits in the calendar.
#[must_use]
pub fn checked_add_werktage(from: Date, n: u32, cal: HolidayCalendar) -> Option<Date> {
    let limit = Date::MAX - from;
    if i64::from(n) > limit.whole_days() {
        return None;
    }
    let mut current = from;
    let mut remaining = n;
    while remaining > 0 {
        current = current.next_day()?;
        if is_werktag(current, cal) {
            remaining -= 1;
        }
    }
    Some(current)
}

/// Subtract `n` Werktage from `from` — the mirror of [`add_werktage`].
///
/// This is the arithmetic behind a **Vorlauffrist**: „spätester ÜT ist der
/// *n*. WT **vor** dem gewünschten Termin" (WiM Strom Teil 1 Kap. 2.3.2 Nr. 1,
/// 2.4.2 Nr. 1, 3.3.1.2 Nr. 1). A Vorlauffrist is anchored on a date carried
/// *in the message* rather than on the arrival instant, so it cannot be
/// expressed by [`add_werktage`] with a negative count — the two run in
/// opposite directions from different anchors and conflating them silently
/// accepts an order that is weeks too late.
///
/// # Semantics of `n = 0`
///
/// Returns `from` unchanged, symmetric with [`add_werktage`].
///
/// # Example
///
/// ```rust
/// use mako_fristen::{self as fristen, HolidayCalendar};
/// use time::{Date, Month};
///
/// // Monday − 5 Werktage. Saturday and Sunday are not Werktage, and
/// // 2025-01-06 (Heilige Drei Könige) is in the BdewMaKo calendar:
/// let target = Date::from_calendar_date(2025, Month::January, 13).unwrap();
/// let latest = fristen::sub_werktage(target, 5, HolidayCalendar::BdewMaKo);
/// // Fri 10, Thu 09, Wed 08, Tue 07, (Mon 06 skipped), Fri 03 → 2025-01-03
/// assert_eq!(latest, Date::from_calendar_date(2025, Month::January, 3).unwrap());
/// ```
///
/// # Panics
///
/// Panics if date arithmetic underflows the calendar (unreachable for any
/// realistic date within the Gregorian calendar range).
#[must_use]
pub fn sub_werktage(from: Date, n: u32, cal: HolidayCalendar) -> Date {
    checked_sub_werktage(from, n, cal).expect("date overflow")
}

/// Subtract Werktage when the result fits in the calendar.
#[must_use]
pub fn checked_sub_werktage(from: Date, n: u32, cal: HolidayCalendar) -> Option<Date> {
    let limit = from - Date::MIN;
    if i64::from(n) > limit.whole_days() {
        return None;
    }
    let mut current = from;
    let mut remaining = n;
    while remaining > 0 {
        current = current.previous_day()?;
        if is_werktag(current, cal) {
            remaining -= 1;
        }
    }
    Some(current)
}

/// How many Werktage separate `from` and `to` — the inverse of [`add_werktage`].
///
/// The range is half-open the other way round from the usual convention: `from`
/// is not counted, `to` is. That is what makes
/// `werktage_between(d, add_werktage(d, n, cal), cal) == n` hold for every `d`
/// and `n`, which is the property every caller relies on.
///
/// Returns `0` when `to <= from`; the caller decides whether a target in the
/// past is a violation, because for a Vorlauffrist it always is and for a
/// Realisierungskorridor it need not be.
///
/// # Example
///
/// ```rust
/// use mako_fristen::{self as fristen, HolidayCalendar};
/// use time::{Date, Month};
///
/// let mon = Date::from_calendar_date(2025, Month::January, 6).unwrap();
/// let next_mon = Date::from_calendar_date(2025, Month::January, 13).unwrap();
/// assert_eq!(fristen::werktage_between(mon, next_mon, HolidayCalendar::BdewMaKo), 5);
/// ```
///
/// # Panics
///
/// Panics if date arithmetic overflows the calendar (unreachable for any
/// realistic date within the Gregorian calendar range).
#[must_use]
pub fn werktage_between(from: Date, to: Date, cal: HolidayCalendar) -> u32 {
    let mut current = from;
    let mut count = 0_u32;
    while current < to {
        current = current.next_day().expect("date overflow");
        if is_werktag(current, cal) {
            count += 1;
        }
    }
    count
}

/// Return the first Werktag that is on or after `from`.
///
/// Unlike `add_werktage(from, 0, cal)` (which always returns `from`
/// unchanged), `next_werktag` advances past Sundays and public holidays.
///
/// # Example
///
/// ```rust
/// use mako_fristen::{self as fristen, HolidayCalendar};
/// use time::{Date, Month};
///
/// // Sunday 2025-01-12 → next Werktag is Monday 2025-01-13 (no holiday).
/// // Note: 2025-01-06 (Heilige Drei Könige) is in the fristen federal
/// // calendar and must not be used as the expected "next Monday" here.
/// let sunday = Date::from_calendar_date(2025, Month::January, 12).unwrap();
/// assert_eq!(
///     fristen::next_werktag(sunday, HolidayCalendar::BdewMaKo),
///     Date::from_calendar_date(2025, Month::January, 13).unwrap(),
/// );
///
/// // Monday 2025-01-13 is already a Werktag → returned unchanged.
/// let monday = Date::from_calendar_date(2025, Month::January, 13).unwrap();
/// assert_eq!(fristen::next_werktag(monday, HolidayCalendar::BdewMaKo), monday);
/// ```
///
/// # Panics
///
/// Panics if date arithmetic overflows the calendar (unreachable for any
/// realistic date within the Gregorian calendar range).
#[must_use]
pub fn next_werktag(from: Date, cal: HolidayCalendar) -> Date {
    checked_next_werktag(from, cal).expect("date overflow")
}

fn checked_next_werktag(from: Date, cal: HolidayCalendar) -> Option<Date> {
    let mut current = from;
    while !is_werktag(current, cal) {
        current = current.next_day()?;
    }
    Some(current)
}

/// Compute a deadline `werktage` Werktage after `from`, running to the **end of
/// that Werktag** in Europe/Berlin.
///
/// The rulebook states this Frist shape as a day and never as an hour: the WiM
/// and GeLi Gas Aktivitätsdiagramme word it „**Ablauf des** n. WT", and the GPKE
/// sequence diagrams „spätester **ÜT** ist der n. WT nach dem ÜT" — a
/// Übertragungs*tag*. A day-granular Frist runs to the end of that day, so that
/// is where the deadline lands; see [`end_of_day_berlin`], which this delegates
/// to and which carries the argument in full.
///
/// No BDEW or BNetzA document in this domain states an end-of-business hour for
/// it. Placing the deadline at 17:00 expires every one of these windows seven
/// hours early, which reports a met obligation as a breach and escalates a
/// counterparty still inside its Frist.
///
/// The deadline is computed in German local time (CET in winter, CEST in
/// summer). Using UTC directly would give a systematic 1–2 hour error on every
/// regulatory deadline.
///
/// # The count starts on the day of receipt
///
/// `from` is the Übertragungstag, and the count runs from its Berlin calendar
/// date whatever weekday that is — a message received on a Saturday starts its
/// Frist on the Saturday. **GPKE Teil 1 (BK6-24-174 Lesefassung) Kap. 7** defines
/// the ÜT as „der Tag des Empfangs der Übertragungsdatei … aus der
/// AS4-Zustellquittung" and attaches no rule deeming a non-Werktag arrival
/// received on the next Werktag; nor does Allgemeine Festlegungen 6.1d, whose
/// Werktag definition covers only which days count. Only the Werktage *counted*
/// skip weekends and holidays.
///
/// The same Kapitel adds the one condition that does apply: the ÜT counts „nur
/// …, sofern es sich um eine positive Zustellquittung bzw. Response-Nachricht
/// handelt". A negative acknowledgement starts no Frist, which is the caller's
/// to enforce — `mako_wim::wertebestellung::Zustellquittung` is the model for
/// carrying it.
///
/// The last instant of a day is never inside a DST transition window for
/// Europe/Berlin (transitions happen at 02:00), so the conversion is
/// unambiguous on all dates.
///
/// # Example
///
/// ```rust
/// use mako_fristen::{self as fristen, HolidayCalendar};
/// use time::{Date, Month, OffsetDateTime, Time};
///
/// let received = OffsetDateTime::new_utc(
///     Date::from_calendar_date(2025, Month::January, 6).unwrap(),
///     Time::MIDNIGHT,
/// );
/// let due = fristen::deadline_at_werktage(received, 5, HolidayCalendar::BdewMaKo);
/// // The Frist runs to the end of the fifth Werktag in Berlin.
/// assert_eq!(
///     fristen::berlin_date(due),
///     Date::from_calendar_date(2025, Month::January, 13).unwrap()
/// );
/// // …and to the end of it, not to an end-of-business hour.
/// assert_eq!(
///     due,
///     fristen::end_of_werktag_after(received, 5, HolidayCalendar::BdewMaKo)
/// );
/// ```
///
/// # Panics
///
/// Panics if date arithmetic overflows the calendar (unreachable for any
/// realistic date within the Gregorian calendar range).
#[must_use]
pub fn deadline_at_werktage(
    from: OffsetDateTime,
    werktage: u32,
    cal: HolidayCalendar,
) -> OffsetDateTime {
    let berlin = timezones::db::europe::BERLIN;
    // Convert to Berlin local time before extracting the calendar date.
    // `from.date()` returns the UTC date which is wrong for messages arriving
    // between 23:00–00:00 UTC (= 00:00–01:00 CET next day in winter, or
    // 00:00–02:00 CEST in summer).  Using the UTC date would count Werktage
    // starting from yesterday's calendar date, yielding a deadline that is one
    // calendar day — and potentially one Werktag — too early.
    let start_date = from.to_timezone(berlin).date();
    end_of_day_berlin(add_werktage(start_date, werktage, cal))
}

// ── Holiday tables ────────────────────────────────────────────────────────────

/// Return `true` when `date` is a non-Werktag public holiday under the
/// [`HolidayCalendar::BdewMaKo`] calendar.
///
/// Covers all 9 *bundesweite* public holidays plus the *Landesfeiertage*
/// observed in at least one German state. See [`HolidayCalendar::BdewMaKo`]
/// for the complete list and rationale.
///
/// Easter is computed algorithmically using the Anonymous Gregorian algorithm —
/// no pre-computed table, no year ceiling.
#[must_use]
pub fn is_bdew_mako_holiday(date: Date) -> bool {
    let (y, m, d) = (date.year(), date.month() as u8, date.day());

    // Fixed-date holidays. GPKE Teil 1: "Wenn in einem Bundesland ein Tag als
    // Feiertag ausgewiesen wird, gilt dieser Tag bundesweit als Feiertag", so
    // Landesfeiertage are included. The same passage adds: "Der 24.12. und der
    // 31.12. eines jeden Jahres gelten als Feiertage."
    if matches!(
        (m, d),
        (1 | 5 | 11, 1)      // Neujahr, Tag der Arbeit, Allerheiligen
            | (1, 6)          // Heilige Drei Könige
            | (3, 8)          // Internationaler Frauentag (BE, MV)
            | (8, 15)         // Mariä Himmelfahrt
            | (9, 20)         // Weltkindertag (TH)
            | (10, 3 | 31)    // Tag der Deutschen Einheit, Reformationstag
            | (12, 24 | 25 | 26 | 31) // Heiligabend, Weihnachten, Silvester
    ) {
        return true;
    }

    // Buß- und Bettag (SN): the last Wednesday before 23 November.
    if m == 11 && date == buss_und_bettag(y) {
        return true;
    }

    // Moveable Easter-based holidays — computed algorithmically.
    let e_date = easter_sunday(y);

    let offsets: &[i64] = &[
        -2, // Karfreitag
        1,  // Ostermontag
        39, // Christi Himmelfahrt
        49, // Pfingstsonntag
        50, // Pfingstmontag
        60, // Fronleichnam (BW, BY, HE, NW, RP, SL, SN/TH parts)
    ];

    for &offset in offsets {
        let holiday = e_date + Duration::days(offset);
        if holiday == date {
            return true;
        }
    }

    false
}

/// Compute Buß- und Bettag — the last Wednesday before 23 November.
///
/// A statutory holiday in Sachsen, and therefore a non-Werktag nationwide under
/// the BDEW rule. It always falls on a weekday, so it always moves a Frist.
fn buss_und_bettag(year: i32) -> Date {
    let mut day = Date::from_calendar_date(year, Month::November, 22)
        .expect("22 November is a valid date in every year");
    while day.weekday() != Weekday::Wednesday {
        day -= Duration::days(1);
    }
    day
}

/// Compute Easter Sunday for `year` using the Anonymous Gregorian algorithm.
///
/// Valid for all years in the proleptic Gregorian calendar. No table, no
/// year ceiling.
///
/// # Example
///
/// ```rust,ignore
/// // Easter 2025: 20 April
/// let e = easter_sunday(2025);
/// assert_eq!((e.year(), e.month() as u8, e.day()), (2025, 4, 20));
/// ```
#[expect(
    clippy::many_single_char_names,
    reason = "the variable names are those of the published Easter algorithm"
)]
fn easter_sunday(year: i32) -> Date {
    let a = year.rem_euclid(19);
    let b = year.div_euclid(100);
    let c = year.rem_euclid(100);
    let d = b.div_euclid(4);
    let e = b.rem_euclid(4);
    let f = (b + 8).div_euclid(25);
    let g = (b - f + 1).div_euclid(3);
    let h = (19 * a + b - d - g + 15).rem_euclid(30);
    let i = c.div_euclid(4);
    let k = c.rem_euclid(4);
    let l = (32 + 2 * e + 2 * i - h - k).rem_euclid(7);
    let m = (a + 11 * h + 22 * l).div_euclid(451);
    let month = (h + l - 7 * m + 114).div_euclid(31);
    let day = (h + l - 7 * m + 114).rem_euclid(31) + 1;
    // The algorithm guarantees month in 3..=4 and day in 1..=31; both casts are safe.
    let month_u8 = u8::try_from(month).expect("algorithm yields valid month index");
    let day_u8 = u8::try_from(day).expect("algorithm yields valid day");
    Date::from_calendar_date(
        year,
        time::Month::try_from(month_u8).expect("algorithm yields valid month"),
        day_u8,
    )
    .expect("algorithm yields valid date")
}

/// Return `true` when `date` is a Werktag under `cal`.
///
/// GPKE (BK6-24-174) Teil 1 defines the term for Fristberechnung:
///
/// > **Werktag (WT)**: darunter sind alle Tage zu verstehen, die kein Samstag,
/// > Sonntag oder gesetzlicher Feiertag sind.
///
/// **Saturday is not a Werktag** in market communication, unlike the everyday
/// German sense of the word and unlike §193 BGB.
#[must_use]
pub fn is_werktag(date: Date, cal: HolidayCalendar) -> bool {
    if matches!(date.weekday(), Weekday::Saturday | Weekday::Sunday) {
        return false;
    }
    match cal {
        HolidayCalendar::BdewMaKo => !is_bdew_mako_holiday(date),
    }
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use time::{Date, Month, OffsetDateTime, Time};

    #[test]
    fn subtracting_past_the_calendar_has_no_cutoff() {
        assert_eq!(subtract_months(Date::MIN, 1), None);
        assert_eq!(subtract_months(Date::MAX, u32::MAX), None);
        // The first calendar day is New Year, so even a single Werktag is unavailable.
        assert_eq!(
            checked_sub_werktage(Date::MIN.next_day().unwrap(), 1, HolidayCalendar::BdewMaKo),
            None
        );
    }

    #[test]
    fn berlin_date_is_not_the_utc_date_at_the_turn_of_the_day() {
        // 23:30 UTC in winter is already the next day in Berlin.
        let winter = time::macros::datetime!(2026-01-31 23:30 UTC);
        assert_eq!(winter.date(), time::macros::date!(2026 - 01 - 31));
        assert_eq!(berlin_date(winter), time::macros::date!(2026 - 02 - 01));
        // In summer the window opens an hour earlier.
        let summer = time::macros::datetime!(2026-06-30 22:30 UTC);
        assert_eq!(summer.date(), time::macros::date!(2026 - 06 - 30));
        assert_eq!(berlin_date(summer), time::macros::date!(2026 - 07 - 01));
        // Midday is the same date either way.
        let midday = time::macros::datetime!(2026-06-30 10:00 UTC);
        assert_eq!(berlin_date(midday), midday.date());
    }

    #[test]
    fn berlin_days_tile_the_timeline_across_both_dst_transitions() {
        // Spring forward: 29.03.2026 is 23 hours long.
        let spring = time::macros::date!(2026 - 03 - 29);
        let start = berlin_midnight(spring);
        let end = berlin_midnight(spring.next_day().unwrap());
        assert_eq!(end - start, Duration::hours(23));
        // Autumn back: 25.10.2026 is 25 hours long.
        let autumn = time::macros::date!(2026 - 10 - 25);
        let start = berlin_midnight(autumn);
        let end = berlin_midnight(autumn.next_day().unwrap());
        assert_eq!(end - start, Duration::hours(25));
        // A UTC-midnight window would have been 24 hours in both cases, and
        // would have started an hour into the German day.
        assert_ne!(berlin_midnight(spring), spring.midnight().assume_utc());
    }

    #[test]
    fn heute_agrees_with_berlin_date_of_now() {
        assert_eq!(heute(), berlin_date(OffsetDateTime::now_utc()));
    }

    fn date(y: i32, m: u8, d: u8) -> Date {
        Date::from_calendar_date(y, Month::try_from(m).unwrap(), d).unwrap()
    }

    // ── add_hours ─────────────────────────────────────────────────────────────

    #[test]
    fn add_hours_advances_exactly() {
        let t = OffsetDateTime::now_utc();
        assert_eq!(add_hours(t, 24) - t, Duration::hours(24));
    }

    #[test]
    fn add_hours_crosses_midnight() {
        let t = OffsetDateTime::now_utc();
        let due = add_hours(t, 24);
        // 24h later is exactly one day forward (ignoring leap-seconds):
        assert_eq!(due.date(), t.date() + Duration::days(1));
    }

    // ── contrl_due_at ─────────────────────────────────────────────────────────

    #[test]
    fn contrl_frist_label_is_stable() {
        // Changing this label would silently orphan all existing Deadline records.
        assert_eq!(CONTRL_FRIST_LABEL, "contrl-delivery-window");
    }

    #[test]
    fn the_contrl_windows_match_the_ahb() {
        // A Wednesday, so the Saturday exception does not apply.
        let mittwoch = OffsetDateTime::new_utc(
            date(2026, 9, 9),
            Time::from_hms(9, 0, 0).expect("09:00 is valid"),
        );
        assert_eq!(
            contrl_due_at(mittwoch, ContrlAnlass::Regelfall) - mittwoch,
            Duration::hours(CONTRL_FRIST_HOURS),
            "Kap. 2.3.1 / Kap. 2.4.1: 6 Stunden"
        );
        assert_eq!(
            contrl_due_at(mittwoch, ContrlAnlass::GasAlocat) - mittwoch,
            Duration::minutes(CONTRL_ALOCAT_MINUTEN),
            "Kap. 2.3.1: 45 Minuten für die ALOCAT"
        );
        assert_eq!(
            contrl_due_at(mittwoch, ContrlAnlass::StromUtilmdOderOrders) - mittwoch,
            Duration::minutes(CONTRL_STROM_SCHNELL_MINUTEN),
            "Kap. 2.4.1: 15 Minuten für UTILMD/ORDERS"
        );
    }

    /// Kap. 2.4.1 states the Saturday exception for UTILMD/ORDERS separately, and it
    /// is a **German** Saturday: 23:30 UTC on a Friday is already Saturday in
    /// Berlin, so the window is 6 hours rather than 15 minutes.
    #[test]
    fn the_strom_saturday_exception_is_a_berlin_saturday() {
        let samstag = OffsetDateTime::new_utc(
            date(2026, 9, 12),
            Time::from_hms(9, 0, 0).expect("09:00 is valid"),
        );
        assert_eq!(samstag.weekday(), Weekday::Saturday);
        assert_eq!(
            contrl_due_at(samstag, ContrlAnlass::StromUtilmdOderOrders) - samstag,
            Duration::hours(CONTRL_FRIST_HOURS)
        );

        // Friday 23:30 UTC is Saturday 01:30 CEST.
        let freitag_spaet = OffsetDateTime::new_utc(
            date(2026, 9, 11),
            Time::from_hms(23, 30, 0).expect("23:30 is valid"),
        );
        assert_eq!(
            freitag_spaet.weekday(),
            Weekday::Friday,
            "still Friday in UTC"
        );
        assert_eq!(
            contrl_due_at(freitag_spaet, ContrlAnlass::StromUtilmdOderOrders) - freitag_spaet,
            Duration::hours(CONTRL_FRIST_HOURS),
            "the AHB dates the exception in gesetzlicher deutscher Zeit"
        );
    }

    /// Kap. 2.3.1 / Kap. 2.4.1 close by making deviations inside the Formatumstellung
    /// window something the counterparty must accept. A CONTRL owed inside it is
    /// therefore owed at its end, not fifteen minutes after the interchange —
    /// otherwise every Formatumstellung weekend reports Fristverletzungen that
    /// cannot be raised.
    #[test]
    fn the_formatumstellung_window_defers_the_contrl_deadline() {
        // 31.03.2026 19:00 Berlin = 17:00 UTC (CEST), inside the window.
        let im_fenster = OffsetDateTime::new_utc(
            date(2026, 3, 31),
            Time::from_hms(17, 0, 0).expect("17:00 is valid"),
        );
        assert_eq!(
            contrl_due_at(im_fenster, ContrlAnlass::StromUtilmdOderOrders),
            berlin_midnight(date(2026, 4, 2)),
            "the deadline is the end of the window, not 19:15"
        );

        // An interchange arriving before 18:00 whose 15 minutes run out inside
        // the window is the same deviation, so it gets the same end.
        let kurz_davor = OffsetDateTime::new_utc(
            date(2026, 3, 31),
            Time::from_hms(15, 55, 0).expect("15:55 is valid"),
        );
        assert_eq!(
            contrl_due_at(kurz_davor, ContrlAnlass::StromUtilmdOderOrders),
            berlin_midnight(date(2026, 4, 2)),
            "17:55 Berlin + 15 min falls inside the window"
        );

        // 30.09 is the other one, and it is a window in both Sparten.
        let herbst = OffsetDateTime::new_utc(
            date(2026, 9, 30),
            Time::from_hms(20, 0, 0).expect("20:00 is valid"),
        );
        assert_eq!(
            contrl_due_at(herbst, ContrlAnlass::GasAlocat),
            berlin_midnight(date(2026, 10, 2))
        );
    }

    /// The window is two dates a year and nothing else: an ordinary day keeps
    /// the window the AHB gives it.
    #[test]
    fn the_formatumstellung_window_does_not_leak_into_ordinary_days() {
        let gewoehnlich = OffsetDateTime::new_utc(
            date(2026, 3, 30),
            Time::from_hms(17, 0, 0).expect("17:00 is valid"),
        );
        assert_eq!(
            contrl_due_at(gewoehnlich, ContrlAnlass::StromUtilmdOderOrders) - gewoehnlich,
            Duration::minutes(CONTRL_STROM_SCHNELL_MINUTEN)
        );
        // 02.04. 00:00 Berlin is the exclusive end — the window is over.
        let danach = berlin_midnight(date(2026, 4, 2));
        assert_eq!(
            contrl_due_at(danach, ContrlAnlass::Regelfall) - danach,
            Duration::hours(CONTRL_FRIST_HOURS)
        );
    }

    // ── is_bdew_mako_holiday ────────────────────────────────────────────────────

    #[test]
    fn fixed_holidays_are_detected() {
        assert!(is_bdew_mako_holiday(date(2025, 1, 1)), "Neujahr");
        assert!(
            is_bdew_mako_holiday(date(2025, 1, 6)),
            "Heilige Drei Könige"
        );
        assert!(
            is_bdew_mako_holiday(date(2025, 3, 8)),
            "Internationaler Frauentag (BE, MV)"
        );
        assert!(is_bdew_mako_holiday(date(2025, 5, 1)), "Tag der Arbeit");
        assert!(is_bdew_mako_holiday(date(2025, 8, 15)), "Mariä Himmelfahrt");
        assert!(
            is_bdew_mako_holiday(date(2025, 9, 20)),
            "Weltkindertag (TH)"
        );
        assert!(
            is_bdew_mako_holiday(date(2025, 10, 3)),
            "Tag der Deutschen Einheit"
        );
        assert!(is_bdew_mako_holiday(date(2025, 10, 31)), "Reformationstag");
        assert!(is_bdew_mako_holiday(date(2025, 11, 1)), "Allerheiligen");
        assert!(is_bdew_mako_holiday(date(2025, 12, 25)), "1. Weihnachtstag");
        assert!(is_bdew_mako_holiday(date(2025, 12, 26)), "2. Weihnachtstag");
    }

    /// Buß- und Bettag is the last Wednesday before 23 November, so it always
    /// falls on a weekday and always moves a Frist. Dates cross-checked against
    /// the published BDEW Feiertagskalender GPKE/GeLi Gas.
    #[test]
    fn buss_und_bettag_is_the_wednesday_before_23_november() {
        assert_eq!(buss_und_bettag(2025), date(2025, 11, 19));
        assert_eq!(buss_und_bettag(2026), date(2026, 11, 18));
        assert_eq!(buss_und_bettag(2027), date(2027, 11, 17));
        // 2029: 23 Nov is a Friday, so the Wednesday before is the 21st.
        assert_eq!(buss_und_bettag(2029), date(2029, 11, 21));

        assert!(is_bdew_mako_holiday(date(2025, 11, 19)));
        assert!(!is_bdew_mako_holiday(date(2025, 11, 20)));
        assert!(
            !is_bdew_mako_holiday(date(2025, 8, 8)),
            "Augsburger Friedensfest is city-level, not a Landesfeiertag"
        );
    }

    #[test]
    fn easter_2025_moveable_holidays() {
        // Easter Sunday 2025-04-20
        assert!(is_bdew_mako_holiday(date(2025, 4, 18)), "Karfreitag");
        assert!(is_bdew_mako_holiday(date(2025, 4, 21)), "Ostermontag");
        assert!(
            is_bdew_mako_holiday(date(2025, 5, 29)),
            "Christi Himmelfahrt"
        );
        assert!(is_bdew_mako_holiday(date(2025, 6, 8)), "Pfingstsonntag");
        assert!(is_bdew_mako_holiday(date(2025, 6, 9)), "Pfingstmontag");
        assert!(is_bdew_mako_holiday(date(2025, 6, 19)), "Fronleichnam");
    }

    /// Verify the Anonymous Gregorian algorithm is correct beyond 2035, where
    /// a lookup table would end.
    #[test]
    fn easter_beyond_2035_table_ceiling() {
        // 2036: Easter Sunday = 13 April (verified against multiple Easter calculators)
        assert_eq!(easter_sunday(2036), date(2036, 4, 13));
        assert!(is_bdew_mako_holiday(date(2036, 4, 11)), "Karfreitag 2036"); // -2
        assert!(is_bdew_mako_holiday(date(2036, 4, 14)), "Ostermontag 2036"); // +1
        assert!(
            is_bdew_mako_holiday(date(2036, 5, 22)),
            "Christi Himmelfahrt 2036"
        ); // +39
        assert!(
            is_bdew_mako_holiday(date(2036, 6, 1)),
            "Pfingstsonntag 2036"
        ); // +49
        assert!(is_bdew_mako_holiday(date(2036, 6, 2)), "Pfingstmontag 2036"); // +50
        assert!(is_bdew_mako_holiday(date(2036, 6, 12)), "Fronleichnam 2036"); // +60

        // 2050: Easter Sunday = 10 April
        assert_eq!(easter_sunday(2050), date(2050, 4, 10));
    }

    /// Every weekday of 2026 and 2027 that is no Werktag, written out: a
    /// Landesfeiertag dropped from or added to the calendar shifts every Frist
    /// that crosses it, and a rule-by-rule test does not see a stray extra day.
    #[test]
    fn the_non_werktage_on_weekdays_of_2026_and_2027_are_these() {
        let expected: [(i32, &[(u8, u8)]); 2] = [
            (
                2026,
                &[
                    (1, 1),
                    (1, 6),
                    (4, 3),
                    (4, 6),
                    (5, 1),
                    (5, 14),
                    (5, 25),
                    (6, 4),
                    (11, 18),
                    (12, 24),
                    (12, 25),
                    (12, 31),
                ],
            ),
            (
                2027,
                &[
                    (1, 1),
                    (1, 6),
                    (3, 8),
                    (3, 26),
                    (3, 29),
                    (5, 6),
                    (5, 17),
                    (5, 27),
                    (9, 20),
                    (11, 1),
                    (11, 17),
                    (12, 24),
                    (12, 31),
                ],
            ),
        ];
        for (year, days) in expected {
            let mut found = Vec::new();
            let mut d = date(year, 1, 1);
            while d.year() == year {
                if !matches!(d.weekday(), Weekday::Saturday | Weekday::Sunday)
                    && !is_werktag(d, HolidayCalendar::BdewMaKo)
                {
                    found.push((d.month() as u8, d.day()));
                }
                d += Duration::days(1);
            }
            assert_eq!(found, days, "{year}");
        }
    }

    #[test]
    fn saturday_is_not_a_holiday() {
        // 2025-01-04 is a Saturday — not a holiday
        assert!(!is_bdew_mako_holiday(date(2025, 1, 4)));
    }

    // ── is_werktag ────────────────────────────────────────────────────────────

    #[test]
    fn sunday_is_not_werktag() {
        assert!(!is_werktag(date(2025, 1, 5), HolidayCalendar::BdewMaKo));
    }

    #[test]
    fn saturday_is_not_a_werktag() {
        // GPKE Teil 1: "alle Tage ..., die kein Samstag, Sonntag oder
        // gesetzlicher Feiertag sind". 2025-01-04 is a Saturday.
        assert!(!is_werktag(date(2025, 1, 4), HolidayCalendar::BdewMaKo));
    }

    #[test]
    fn heiligabend_and_silvester_are_holidays() {
        // GPKE Teil 1: "Der 24.12. und der 31.12. eines jeden Jahres gelten als
        // Feiertage." 2025-12-24 is a Wednesday, 2025-12-31 a Wednesday.
        assert!(!is_werktag(date(2025, 12, 24), HolidayCalendar::BdewMaKo));
        assert!(!is_werktag(date(2025, 12, 31), HolidayCalendar::BdewMaKo));
    }

    #[test]
    fn holiday_is_not_werktag() {
        assert!(!is_werktag(date(2025, 1, 1), HolidayCalendar::BdewMaKo));
    }

    #[test]
    fn landesfeiertage_are_not_werktage() {
        // Heilige Drei Könige
        assert!(!is_werktag(date(2025, 1, 6), HolidayCalendar::BdewMaKo));
        // Mariä Himmelfahrt
        assert!(!is_werktag(date(2025, 8, 15), HolidayCalendar::BdewMaKo));
        // Reformationstag 2025 falls on a Friday
        assert!(!is_werktag(date(2025, 10, 31), HolidayCalendar::BdewMaKo));
        // Allerheiligen
        assert!(!is_werktag(date(2025, 11, 1), HolidayCalendar::BdewMaKo));
    }

    // ── add_werktage ──────────────────────────────────────────────────────────

    #[test]
    fn five_werktage_plain_week() {
        // Monday 2025-01-06 is Heilige Drei Könige, but the count starts from the
        // day after: Tue 07 (+1), Wed 08 (+2), Thu 09 (+3), Fri 10 (+4),
        // Sat 11 and Sun 12 skipped, Mon 13 (+5).
        let start = date(2025, 1, 6);
        let due = add_werktage(start, 5, HolidayCalendar::BdewMaKo);
        assert_eq!(due, date(2025, 1, 13));
    }

    #[test]
    fn skips_reformationstag_and_allerheiligen() {
        // 2025-10-29 is a Wednesday.
        // +5 Werktage:
        //   Thu 30 (+1), Fri 31 = Reformationstag (skip), Sat 01 Nov = Allerheiligen (skip),
        //   Sun 02 (skip), Mon 03 (+2), Tue 04 (+3), Wed 05 (+4), Thu 06 (+5) → 2025-11-06
        let start = date(2025, 10, 29);
        let due = add_werktage(start, 5, HolidayCalendar::BdewMaKo);
        assert_eq!(due, date(2025, 11, 6));
    }

    #[test]
    fn skips_heilige_drei_koenige() {
        // Counting starts the day after 2025-01-04 (a Saturday).
        // +1 Werktag: Sun 05 (skip), Mon 06 = Heilige Drei Könige (skip),
        //              Tue 07 → 2025-01-07
        let start = date(2025, 1, 4);
        let due = add_werktage(start, 1, HolidayCalendar::BdewMaKo);
        assert_eq!(due, date(2025, 1, 7));
    }

    #[test]
    fn skips_sunday_correctly() {
        // Saturday 2025-01-11:  +1 Werktag → skip Sun 12 → Mon 13
        // (Using a date that avoids Heilige Drei Könige on 06-Jan)
        let start = date(2025, 1, 11);
        let due = add_werktage(start, 1, HolidayCalendar::BdewMaKo);
        assert_eq!(due, date(2025, 1, 13));
    }

    #[test]
    fn skips_holiday_and_sunday() {
        // 2025-04-17 is Thursday before Easter.
        // +1 Werktag: Fri 18 = Karfreitag (skip), Sat 19 / Sun 20 (not Werktage),
        // Mon 21 = Ostermontag (skip), Tue 22 (+1).
        let start = date(2025, 4, 17);
        let due = add_werktage(start, 1, HolidayCalendar::BdewMaKo);
        assert_eq!(due, date(2025, 4, 22));
    }

    #[test]
    fn zero_werktage_returns_start() {
        let start = date(2025, 1, 6);
        assert_eq!(add_werktage(start, 0, HolidayCalendar::BdewMaKo), start);
    }

    // ── next_werktag ──────────────────────────────────────────────────────────

    #[test]
    fn next_werktag_from_sunday_advances_to_monday() {
        // Use Jan 12 (Sunday) → Jan 13 (Monday, no holiday).
        // Jan 6 is Heilige Drei Könige (included in the fristen federal calendar),
        // so that date cannot be used as the expected "next regular Monday".
        let sunday = date(2025, 1, 12);
        assert_eq!(
            next_werktag(sunday, HolidayCalendar::BdewMaKo),
            date(2025, 1, 13), // Monday
        );
    }

    #[test]
    fn next_werktag_from_werktag_returns_same() {
        let monday = date(2025, 1, 13);
        assert_eq!(next_werktag(monday, HolidayCalendar::BdewMaKo), monday);
    }

    #[test]
    fn next_werktag_from_holiday_advances_to_next_werktag() {
        // Neujahr 2025-01-01 is Wednesday; next Werktag is Thursday 2025-01-02.
        assert_eq!(
            next_werktag(date(2025, 1, 1), HolidayCalendar::BdewMaKo),
            date(2025, 1, 2),
        );
    }

    // ── deadline_at_werktage ──────────────────────────────────────────────────

    /// The deadline is the end of the Berlin day, and the offset it carries is
    /// the Berlin offset in force on that date — CET in winter.
    #[test]
    fn deadline_at_werktage_winter_cet() {
        let received = OffsetDateTime::new_utc(date(2025, 1, 6), Time::MIDNIGHT);
        let due = deadline_at_werktage(received, 5, HolidayCalendar::BdewMaKo);
        let berlin = due.to_timezone(timezones::db::europe::BERLIN);
        assert_eq!(berlin.date(), date(2025, 1, 13));
        assert_eq!((berlin.hour(), berlin.minute()), (23, 59));
        assert_eq!(
            berlin.offset(),
            time::UtcOffset::from_hms(1, 0, 0).unwrap(),
            "January is CET (UTC+1)"
        );
    }

    /// Same, in summer: CEST.
    #[test]
    fn deadline_at_werktage_summer_cest() {
        let received = OffsetDateTime::new_utc(date(2025, 7, 1), Time::MIDNIGHT);
        let due = deadline_at_werktage(received, 1, HolidayCalendar::BdewMaKo);
        let berlin = due.to_timezone(timezones::db::europe::BERLIN);
        assert_eq!((berlin.hour(), berlin.minute()), (23, 59));
        assert_eq!(
            berlin.offset(),
            time::UtcOffset::from_hms(2, 0, 0).unwrap(),
            "July is CEST (UTC+2)"
        );
    }

    /// A deadline landing on the day *after* the spring-forward transition is
    /// resolved against CEST, not CET.
    ///
    /// 2025-03-30 02:00 CET → 03:00 CEST. received = Wednesday 2025-03-26;
    /// +4 Werktage: Thu 27 (+1), Fri 28 (+2), Mon 31 (+3), Tue 2025-04-01 (+4).
    #[test]
    fn deadline_on_day_after_spring_forward_is_cest() {
        let received = OffsetDateTime::new_utc(date(2025, 3, 26), Time::MIDNIGHT);
        let due = deadline_at_werktage(received, 4, HolidayCalendar::BdewMaKo);
        let berlin = due.to_timezone(timezones::db::europe::BERLIN);
        assert_eq!(berlin.date(), date(2025, 4, 1));
        assert_eq!(
            berlin.offset(),
            time::UtcOffset::from_hms(2, 0, 0).unwrap(),
            "spring-forward has already happened"
        );
    }

    /// And one landing after the fall-back transition against CET.
    ///
    /// 2025-10-26 03:00 CEST → 02:00 CET. received = Wednesday 2025-10-22.
    #[test]
    fn deadline_on_day_after_fall_back_is_cet() {
        let received = OffsetDateTime::new_utc(date(2025, 10, 22), Time::MIDNIGHT);
        let due = deadline_at_werktage(received, 4, HolidayCalendar::BdewMaKo);
        let berlin = due.to_timezone(timezones::db::europe::BERLIN);
        assert_eq!(berlin.date(), date(2025, 10, 28));
        assert_eq!(
            berlin.offset(),
            time::UtcOffset::from_hms(1, 0, 0).unwrap(),
            "fall-back has already happened"
        );
    }

    /// The Frist is **not** cut short at an end-of-business hour.
    ///
    /// „Ablauf des n. WT" and „spätester ÜT ist der n. WT" both name a day. No
    /// BDEW or BNetzA document in this domain attaches a clock time to either,
    /// and placing one at 17:00 expires the window seven hours early — which
    /// reports a met obligation as a breach and escalates a counterparty that is
    /// still inside its Frist.
    #[test]
    fn a_werktage_frist_is_not_truncated_to_an_end_of_business_hour() {
        let received = OffsetDateTime::new_utc(date(2025, 1, 6), Time::MIDNIGHT);
        let due = deadline_at_werktage(received, 5, HolidayCalendar::BdewMaKo);
        let seventeen_hundred = berlin_at(
            due.to_timezone(timezones::db::europe::BERLIN).date(),
            Time::from_hms(17, 0, 0).unwrap(),
        );
        assert!(
            due > seventeen_hundred,
            "the window runs past 17:00 to the end of the Werktag"
        );
    }

    /// The UTC-date edge case: arrival is dated in Berlin, not UTC.
    ///
    /// A message arriving at 23:30 UTC on 2025-01-06 (Monday) is already
    /// 00:30 CET on 2025-01-07 (Tuesday) in Berlin local time.  The deadline
    /// must be counted from 2025-01-07 (Tuesday), not 2025-01-06 (Monday).
    ///
    /// Counting from Monday: Tue 07, Wed 08, Thu 09, Fri 10, Sat 11 → 2025-01-11
    /// Counting from Tuesday: Wed 08, Thu 09, Fri 10, Sat 11, Mon 13 → 2025-01-13
    ///   (2025-01-12 is Sunday; 2025-01-13 is Monday)
    #[test]
    fn deadline_at_werktage_uses_berlin_date_not_utc_date() {
        use time::Time;
        // 23:30 UTC on 2025-01-06 (Monday) = 00:30 CET on 2025-01-07 (Tuesday)
        let received =
            OffsetDateTime::new_utc(date(2025, 1, 6), Time::from_hms(23, 30, 0).unwrap());
        let due = deadline_at_werktage(received, 5, HolidayCalendar::BdewMaKo);
        // Should start from 2025-01-07 (Tuesday Berlin date), not 2025-01-06
        assert_eq!(
            due.date(),
            date(2025, 1, 14),
            "5 WT from Tuesday 2025-01-07: Wed 08 (+1), Thu 09 (+2), Fri 10 (+3), \
             Mon 13 (+4), Tue 14 (+5) — Sat 11 and Sun 12 are not Werktage"
        );
    }

    /// Edge case: a message at 23:59 UTC on Friday 2025-01-10 is already
    /// Saturday 00:59 CET in Berlin, so the count starts from the Saturday.
    /// Saturday and Sunday are both skipped, putting 1 WT on the Monday.
    #[test]
    fn deadline_at_werktage_friday_night_utc_is_saturday_berlin() {
        use time::Time;
        // 23:59 UTC on Friday 2025-01-10 = 00:59 CET on Saturday 2025-01-11
        let received =
            OffsetDateTime::new_utc(date(2025, 1, 10), Time::from_hms(23, 59, 0).unwrap());
        let due = deadline_at_werktage(received, 1, HolidayCalendar::BdewMaKo);
        // Starting from Saturday 2025-01-11: 1 WT = Monday 2025-01-13 (Sunday skipped)
        assert_eq!(
            due.date(),
            date(2025, 1, 13),
            "1 WT from Saturday 2025-01-11 is Monday 2025-01-13 (Sunday not a Werktag)"
        );
    }

    // ── aperak_strom_due_at ───────────────────────────────────────────────────

    /// Any day but Samstag: the deadline is exactly 45 minutes after receipt.
    /// APERAK AHB 1.1 Kap. 2.4.1 carves out Samstag and nothing else.
    #[test]
    fn aperak_strom_non_saturday_is_45_minutes() {
        // Monday 2025-01-06 10:00 UTC (= 11:00 CET)
        let received = OffsetDateTime::new_utc(date(2025, 1, 6), Time::from_hms(10, 0, 0).unwrap());
        let due = aperak_strom_due_at(received);
        assert_eq!(
            due - received,
            time::Duration::minutes(45),
            "any day but Samstag: due at received + 45 min"
        );
    }

    /// Friday: deadline is exactly 45 minutes (last workday before weekend).
    #[test]
    fn aperak_strom_friday_is_45_minutes() {
        // Friday 2025-01-10 14:00 UTC (= 15:00 CET)
        let received =
            OffsetDateTime::new_utc(date(2025, 1, 10), Time::from_hms(14, 0, 0).unwrap());
        let due = aperak_strom_due_at(received);
        assert_eq!(due - received, time::Duration::minutes(45));
    }

    /// Saturday: deadline is next Sunday 12:00 Berlin.
    /// APERAK AHB 1.1 Kap. 2.4.1: "samstags bis spätestens Sonntag 12:00 Uhr".
    ///
    /// 2025-01-11 (Saturday) in CET → 2025-01-12 12:00 CET = 11:00 UTC.
    #[test]
    fn aperak_strom_saturday_is_sunday_noon_berlin() {
        // Saturday 2025-01-11 08:00 UTC (= 09:00 CET)
        let received = OffsetDateTime::new_utc(date(2025, 1, 11), Time::from_hms(8, 0, 0).unwrap());
        let due = aperak_strom_due_at(received);
        // Sunday 2025-01-12 12:00 CET = 11:00 UTC.
        assert_eq!(due.date(), date(2025, 1, 12), "due date must be Sunday");
        assert_eq!(
            due.to_offset(time::UtcOffset::UTC).hour(),
            11,
            "12:00 CET (UTC+1 in January) = 11:00 UTC"
        );
        assert_eq!(due.to_offset(time::UtcOffset::UTC).minute(), 0);
    }

    /// Saturday in summer (CEST): deadline is Sunday 12:00 CEST = 10:00 UTC.
    #[test]
    fn aperak_strom_saturday_summer_is_sunday_noon_cest() {
        // Saturday 2025-07-05 08:00 UTC (= 10:00 CEST)
        let received = OffsetDateTime::new_utc(date(2025, 7, 5), Time::from_hms(8, 0, 0).unwrap());
        let due = aperak_strom_due_at(received);
        // Sunday 2025-07-06 12:00 CEST = 10:00 UTC.
        assert_eq!(due.date(), date(2025, 7, 6), "due date must be Sunday");
        assert_eq!(
            due.to_offset(time::UtcOffset::UTC).hour(),
            10,
            "12:00 CEST (UTC+2 in July) = 10:00 UTC"
        );
        assert_eq!(due.to_offset(time::UtcOffset::UTC).minute(), 0);
    }

    /// Saturday at 23:50 Berlin time (late): deadline is still Sunday 12:00.
    #[test]
    fn aperak_strom_saturday_late_night_is_still_sunday_noon() {
        // Saturday 2025-01-11 22:50 UTC (= 23:50 CET) — one of the last moments on Saturday
        let received =
            OffsetDateTime::new_utc(date(2025, 1, 11), Time::from_hms(22, 50, 0).unwrap());
        let due = aperak_strom_due_at(received);
        // Still Sunday 12:00 CET = 11:00 UTC — not 45 minutes from receipt.
        assert_eq!(
            due.date(),
            date(2025, 1, 12),
            "late Saturday → Sunday deadline"
        );
        assert_eq!(due.to_offset(time::UtcOffset::UTC).hour(), 11);
    }

    // ── aperak_gas_folgeprozess_due_at ────────────────────────────────────────

    #[test]
    fn aperak_gas_folgeprozess_weekday_is_next_day_noon_cet() {
        // Monday 2025-01-13 10:00 UTC (= 11:00 CET): next Werktag = Tuesday 14.
        // Deadline: Tuesday 2025-01-14 12:00 CET = 11:00 UTC.
        let received =
            OffsetDateTime::new_utc(date(2025, 1, 13), Time::from_hms(10, 0, 0).unwrap());
        let due = aperak_gas_folgeprozess_due_at(received);
        assert_eq!(
            due.to_offset(time::UtcOffset::UTC).date(),
            date(2025, 1, 14)
        );
        assert_eq!(
            due.to_offset(time::UtcOffset::UTC).hour(),
            11,
            "12:00 CET = 11:00 UTC"
        );
        assert_eq!(due.to_offset(time::UtcOffset::UTC).minute(), 0);
    }

    #[test]
    fn aperak_gas_folgeprozess_friday_skips_weekend_to_monday_noon() {
        // Friday 2025-01-17 10:00 UTC. Saturday and Sunday are not Werktage, so
        // the next Werktag is Monday 2025-01-20.
        let received =
            OffsetDateTime::new_utc(date(2025, 1, 17), Time::from_hms(10, 0, 0).unwrap());
        let due = aperak_gas_folgeprozess_due_at(received);
        assert_eq!(
            due.to_offset(time::UtcOffset::UTC).date(),
            date(2025, 1, 20),
            "next Werktag after Friday is Monday — Saturday is not a Werktag"
        );
        assert_eq!(
            due.to_offset(time::UtcOffset::UTC).hour(),
            11,
            "12:00 CET = 11:00 UTC"
        );
    }

    #[test]
    fn aperak_gas_folgeprozess_saturday_skips_sunday_to_monday() {
        // Saturday 2025-01-11: next Werktag after Saturday = next day = Sunday (skip) → Monday 13.
        let received =
            OffsetDateTime::new_utc(date(2025, 1, 11), Time::from_hms(10, 0, 0).unwrap());
        let due = aperak_gas_folgeprozess_due_at(received);
        assert_eq!(
            due.to_offset(time::UtcOffset::UTC).date(),
            date(2025, 1, 13),
            "Saturday → Monday 12:00"
        );
        assert_eq!(
            due.to_offset(time::UtcOffset::UTC).hour(),
            11,
            "12:00 CET = 11:00 UTC"
        );
    }

    #[test]
    fn aperak_gas_folgeprozess_summer_cest_noon() {
        // Tuesday 2025-07-08 10:00 UTC (= 12:00 CEST): next Werktag = Wednesday 09.
        // Deadline: Wednesday 2025-07-09 12:00 CEST = 10:00 UTC.
        let received = OffsetDateTime::new_utc(date(2025, 7, 8), Time::from_hms(10, 0, 0).unwrap());
        let due = aperak_gas_folgeprozess_due_at(received);
        assert_eq!(due.to_offset(time::UtcOffset::UTC).date(), date(2025, 7, 9));
        assert_eq!(
            due.to_offset(time::UtcOffset::UTC).hour(),
            10,
            "12:00 CEST = 10:00 UTC"
        );
        assert_eq!(due.to_offset(time::UtcOffset::UTC).minute(), 0);
    }

    // Spring-forward: message arrives on Friday 2025-03-28, next Werktag is
    // Saturday 2025-03-29 — but 2025-03-30 is spring-forward Sunday (skip).
    // The clocks go forward at 02:00 CET on Sunday 30.
    // Saturday 2025-03-29 12:00 CET = 11:00 UTC (CET still in effect Saturday).
    #[test]
    fn aperak_gas_folgeprozess_day_before_spring_forward() {
        let received =
            OffsetDateTime::new_utc(date(2025, 3, 28), Time::from_hms(10, 0, 0).unwrap());
        let due = aperak_gas_folgeprozess_due_at(received);
        assert_eq!(
            due.to_offset(time::UtcOffset::UTC).date(),
            date(2025, 3, 31),
            "next Werktag is the Monday after the spring-forward weekend"
        );
        assert_eq!(
            due.to_offset(time::UtcOffset::UTC).hour(),
            10,
            "the deadline lands after the 2025-03-30 spring-forward, so 12:00 CEST = 10:00 UTC"
        );
    }

    // ── aperak_gas_initialprozess_due_at ──────────────────────────────────────

    #[test]
    fn aperak_gas_initialprozess_3_werktage_winter_cet() {
        // Monday 2025-01-13 10:00 UTC (= 11:00 CET).
        // 3 Werktage: Tue 14 (+1), Wed 15 (+2), Thu 16 (+3).
        // APERAK AHB 1.1 Kap. 2.3.1 names no clock time for the Initialprozess
        // window — „spätestens 3 Werktage nach Eingang" — so the whole of
        // Thursday 2025-01-16 is inside it, ending 23:59:59.999999999 CET.
        let received =
            OffsetDateTime::new_utc(date(2025, 1, 13), Time::from_hms(10, 0, 0).unwrap());
        let due = aperak_gas_initialprozess_due_at(received);
        let berlin = due.to_timezone(timezones::db::europe::BERLIN);
        assert_eq!(berlin.date(), date(2025, 1, 16));
        assert_eq!(
            (berlin.hour(), berlin.minute(), berlin.second()),
            (23, 59, 59),
            "the Frist runs to the end of the third Werktag, not to noon on it"
        );
    }

    #[test]
    fn aperak_gas_initialprozess_3_werktage_skips_holiday() {
        // Wednesday 2025-04-16 (day before Karfreitag).
        // +3 Werktage: Thu 17 (+1), Fri 18 = Karfreitag (skip), Sat 19 / Sun 20
        //              (not Werktage), Mon 21 = Ostermontag (skip), Tue 22 (+2),
        //              Wed 23 (+3).
        // Deadline: the end of Wednesday 2025-04-23 in Berlin (CEST).
        let received =
            OffsetDateTime::new_utc(date(2025, 4, 16), Time::from_hms(10, 0, 0).unwrap());
        let due = aperak_gas_initialprozess_due_at(received);
        let berlin = due.to_timezone(timezones::db::europe::BERLIN);
        assert_eq!(berlin.date(), date(2025, 4, 23));
        assert_eq!((berlin.hour(), berlin.minute()), (23, 59));
    }

    /// The Initialprozess window is not the Folgeprozess window.
    ///
    /// APERAK AHB 1.1 Kap. 2.3.1 states the Folgeprozess rule („bis zum nächsten
    /// Werktag 12 Uhr") in the paragraph directly above the Initialprozess one
    /// („spätestens 3 Werktage nach Eingang"), and only the first names a clock
    /// time. Carrying the noon over to the second removes twelve hours from
    /// every Gas Initialprozess window — in the tightening direction, so it
    /// raises a breach the counterparty is not in.
    #[test]
    fn the_gas_initialprozess_window_is_not_truncated_to_noon() {
        let received =
            OffsetDateTime::new_utc(date(2025, 1, 13), Time::from_hms(10, 0, 0).unwrap());
        let due = aperak_gas_initialprozess_due_at(received);
        let noon_on_the_same_day = berlin_at(
            due.to_timezone(timezones::db::europe::BERLIN).date(),
            Time::from_hms(12, 0, 0).unwrap(),
        );
        assert!(
            due > noon_on_the_same_day,
            "the window must outlast noon on the third Werktag by the rest of the day"
        );
    }

    /// A Strom message that is neither UTILMD nor ORDERS has the next Werktag
    /// at noon, not 45 minutes.
    #[test]
    fn the_general_strom_window_is_the_next_werktag_at_noon() {
        // Monday 2025-01-13 10:00 UTC → Tuesday 2025-01-14 12:00 Berlin.
        let received =
            OffsetDateTime::new_utc(date(2025, 1, 13), Time::from_hms(10, 0, 0).unwrap());
        let due = aperak_strom_allgemein_due_at(received);
        let berlin = due.to_timezone(timezones::db::europe::BERLIN);
        assert_eq!(berlin.date(), date(2025, 1, 14));
        assert_eq!((berlin.hour(), berlin.minute()), (12, 0));
        assert!(
            due > aperak_strom_due_at(received),
            "the general window is looser than the UTILMD/ORDERS 45 minutes"
        );
    }

    /// Friday's general window skips the weekend to Monday noon.
    #[test]
    fn the_general_strom_window_skips_the_weekend() {
        // Friday 2025-01-17 → Monday 2025-01-20 12:00 Berlin.
        let received =
            OffsetDateTime::new_utc(date(2025, 1, 17), Time::from_hms(10, 0, 0).unwrap());
        let due = aperak_strom_allgemein_due_at(received);
        let berlin = due.to_timezone(timezones::db::europe::BERLIN);
        assert_eq!(berlin.date(), date(2025, 1, 20));
        assert_eq!(berlin.hour(), 12);
    }

    #[test]
    fn aperak_gas_initialprozess_label_is_stable() {
        assert_eq!(
            APERAK_GAS_INITIALPROZESS_LABEL,
            "aperak-gas-initialprozess-3-werktage"
        );
    }

    #[test]
    fn aperak_gas_folgeprozess_label_is_stable() {
        assert_eq!(
            APERAK_GAS_FOLGEPROZESS_LABEL,
            "aperak-gas-folgeprozess-naechster-wt-1200"
        );
    }

    // ── next_werktag_at / end_of_werktag_after ────────────────────────────────

    fn utc(y: i32, m: Month, d: u8, h: u8) -> OffsetDateTime {
        OffsetDateTime::new_utc(
            Date::from_calendar_date(y, m, d).expect("valid date"),
            Time::from_hms(h, 0, 0).expect("valid time"),
        )
    }

    fn at(h: u8) -> Time {
        Time::from_hms(h, 0, 0).expect("valid time")
    }

    /// The GPKE answer Frist is anchored on the first Werktag *after* the ÜT,
    /// so a Friday arrival is answerable on Monday — not 24 hours later on a
    /// Saturday, which is what a flat wall-clock window claims.
    #[test]
    fn a_friday_arrival_is_due_on_the_following_werktag() {
        // Friday 2025-01-10 13:00 UTC (14:00 CET).
        let due = next_werktag_at(
            utc(2025, Month::January, 10, 13),
            at(11),
            HolidayCalendar::BdewMaKo,
        );
        assert_eq!(
            due.date(),
            Date::from_calendar_date(2025, Month::January, 13).expect("valid date"),
            "Monday, not Saturday"
        );
        assert_eq!(
            due.to_offset(time::UtcOffset::UTC).hour(),
            10,
            "11:00 CET = 10:00 UTC"
        );
    }

    /// The other direction, and the dangerous one: a late-evening arrival has
    /// **less** than 24 hours, so a 24-hour window reports a lapsed Frist as
    /// still running.
    #[test]
    fn a_late_evening_arrival_has_less_than_a_day() {
        // Monday 2025-01-13 19:00 UTC (20:00 CET).
        let received = utc(2025, Month::January, 13, 19);
        let due = next_werktag_at(received, at(11), HolidayCalendar::BdewMaKo);
        assert_eq!(
            due.date(),
            Date::from_calendar_date(2025, Month::January, 14).expect("valid date")
        );
        assert!(
            due - received < time::Duration::hours(24),
            "a flat 24 h window would overshoot the real Frist by {} h",
            (due - received - time::Duration::hours(24)).whole_hours()
        );
    }

    /// A message arriving between 23:00 UTC and midnight is already on the next
    /// Berlin day; counting from the UTC date would give a Frist a day early.
    #[test]
    fn the_arrival_day_is_the_berlin_day() {
        // 2025-01-13 23:30 UTC = 2025-01-14 00:30 CET → next Werktag is the 15th.
        let received = OffsetDateTime::new_utc(
            Date::from_calendar_date(2025, Month::January, 13).expect("valid date"),
            Time::from_hms(23, 30, 0).expect("valid time"),
        );
        let due = next_werktag_at(received, at(6), HolidayCalendar::BdewMaKo);
        assert_eq!(
            due.date(),
            Date::from_calendar_date(2025, Month::January, 15).expect("valid date")
        );
    }

    /// Holidays are skipped: the Werktag after Wednesday 2025-12-24 (a MaKo
    /// holiday) and Christmas is Monday 2025-12-29.
    #[test]
    fn next_werktag_at_skips_holidays() {
        let due = next_werktag_at(
            utc(2025, Month::December, 23, 10),
            at(11),
            HolidayCalendar::BdewMaKo,
        );
        assert_eq!(
            due.date(),
            Date::from_calendar_date(2025, Month::December, 29).expect("valid date"),
            "24.12., 25.12., 26.12. and the weekend are all non-Werktage"
        );
    }

    /// GeLi Gas 3.0 Kap. 2.6: the arrival day is not counted (Kap. 187 Abs. 1
    /// BGB), and the Frist runs to the **end** of the n-th Werktag.
    #[test]
    fn end_of_werktag_after_counts_from_the_day_after_arrival() {
        // Monday 2025-01-13 → Werktage: Tue 14, Wed 15, Thu 16, Fri 17.
        let due = end_of_werktag_after(
            utc(2025, Month::January, 13, 10),
            4,
            HolidayCalendar::BdewMaKo,
        );
        assert_eq!(
            due.date(),
            Date::from_calendar_date(2025, Month::January, 17).expect("valid date")
        );
        assert_eq!(due.hour(), 23, "Ablauf des Werktags, not 17:00");
    }

    /// „Ablauf des n. WT" and „spätester ÜT ist der n. WT" are one Frist, so the
    /// two spellings resolve to the same instant.
    ///
    /// They were two: the second was placed at a 17:00 „end-of-business"
    /// cut-off that no BDEW or BNetzA document in this domain states. Holding
    /// them equal here is what stops a clock time being reintroduced into a
    /// Frist the rulebook states as a day.
    #[test]
    fn both_spellings_of_a_werktage_frist_resolve_to_the_same_instant() {
        for n in [1, 2, 3, 5, 7, 10] {
            for received in [
                utc(2025, Month::June, 3, 8),
                utc(2025, Month::January, 6, 23),
                utc(2025, Month::December, 22, 12),
            ] {
                assert_eq!(
                    end_of_werktag_after(received, n, HolidayCalendar::BdewMaKo),
                    deadline_at_werktage(received, n, HolidayCalendar::BdewMaKo),
                    "n={n}, received={received}"
                );
            }
        }
    }

    /// Summer: 11:00 CEST is 09:00 UTC. Computing the hour in UTC year-round
    /// would move the deadline by an hour for half the year.
    #[test]
    fn the_clock_hour_is_german_local_time_across_dst() {
        let winter = next_werktag_at(
            utc(2025, Month::January, 13, 8),
            at(11),
            HolidayCalendar::BdewMaKo,
        );
        let summer = next_werktag_at(
            utc(2025, Month::July, 14, 8),
            at(11),
            HolidayCalendar::BdewMaKo,
        );
        assert_eq!(winter.to_offset(time::UtcOffset::UTC).hour(), 10);
        assert_eq!(summer.to_offset(time::UtcOffset::UTC).hour(), 9);
    }

    /// „Ablauf des Tages" runs to the last instant of it. A deadline stopping
    /// at 23:59:59.0 reports a message received in the final second of the day
    /// as a breach.
    #[test]
    fn the_end_of_a_day_is_its_last_instant() {
        let d = time::macros::date!(2026 - 03 - 17);
        let end = end_of_day_berlin(d);
        let last_second = berlin_at(d, Time::from_hms(23, 59, 59).unwrap());
        assert!(
            end > last_second,
            "the Frist must outlast 23:59:59.0 itself"
        );
        let next_midnight = berlin_at(d.next_day().unwrap(), Time::MIDNIGHT);
        assert!(end < next_midnight, "and must not reach the next day");
        assert_eq!(next_midnight - end, Duration::nanoseconds(1));
    }
}
