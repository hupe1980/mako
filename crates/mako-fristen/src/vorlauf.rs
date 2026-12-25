//! **Vorlauffristen** — the windows anchored on a date the message *carries*.
//!
//! [`antwort`](crate::antwort) answers one question: how long may the receiver
//! take? This module answers the other one: was the sender allowed to ask for
//! that date at all?
//!
//! The two are different in kind and mixing them loses one of them. An
//! Antwortfrist runs forward from the Übertragungstag and produces a deadline;
//! a Vorlauffrist runs *backward* from a Wunschtermin inside the payload and
//! produces a verdict on the message. WiM Strom Teil 1 states both for almost
//! every Use-Case, and the Netzbetreiber is required to check the second —
//! Kap. 2.3.2 Nr. 2 lists „Zulässiger Zuordnungsbeginn: Einhaltung der
//! Mindestvorlaufzeit gem. Prozessschritt 1" as one of three checks on an
//! Anmeldung MSB. Without it every Anmeldung is confirmed on the date the
//! counterparty picked, and `E17` (Ablehnung wg. Fristüberschreitung) — a code
//! the Entscheidungsbaum publishes for exactly this — can never be reached.
//!
//! ## Vorlauf shapes
//!
//! | Shape | Wording |
//! |---|---|
//! | [`VorlaufShape::LatestWerktageBefore`] | „Spätester ÜT ist der *n*. WT vor dem …" |
//! | [`VorlaufShape::WindowWerktageBefore`] | „Frühester ÜT ist der *a*. WT und spätester der *b*. WT vor dem …" |
//! | [`VorlaufShape::LatestWerktageAfter`] | „Spätester ÜT ist der *n*. WT nach dem …" |
//! | [`VorlaufShape::EarliestWerktageAfter`] | „… frühestens am *n*. auf diese Aktion folgenden WT" |
//! | [`VorlaufShape::Korridor`] | „… muss in einem Zeitraum vom *n*. WT vor bis zum *n*. WT nach dem … liegen" |
//! | [`VorlaufShape::TagVorDemLetztenWerktagVor`] | Calendar day before the final Werktag before the anchor |
//! | [`VorlaufShape::LatestMonateBefore`] | Calendar months before the anchor |
//! | [`VorlaufShape::LatestMonateUndWerktageBefore`] | Calendar months, then Werktage, before the anchor |
//!
//! The Korridor is not two independent bounds: WiM Teil 1 Kap. 2.3.2 Nr. 5/6
//! calls it the *Realisierungskorridor* and it is symmetric by construction.
//!
//! # Sources
//!
//! - BK6-24-174 Anlage 2a — WiM Strom Teil 1 (Lesefassung), Kap. 2.3–3.3
//! - EDI@Energy Entscheidungsbaum-Diagramme und Codelisten 4.3 — `E17`

use time::Date;

use crate::HolidayCalendar;

/// The shape of a Vorlauffrist, in Werktagen relative to its anchor date.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VorlaufShape {
    /// „Spätester ÜT ist der `n`. WT **vor** dem …" — a minimum lead time.
    LatestWerktageBefore(u32),
    /// „Frühester ÜT ist der `earliest`. WT und spätester der `latest`. WT
    /// **vor** dem …" — a send window with both ends closed.
    ///
    /// `earliest` is the *larger* number: the 8. WT vor a date is earlier than
    /// the 5. WT vor the same date.
    WindowWerktageBefore {
        /// Werktage before the anchor at which the window opens (the larger).
        earliest: u32,
        /// Werktage before the anchor at which it closes (the smaller).
        latest: u32,
    },
    /// „Spätester ÜT ist der `n`. WT **nach** dem …" — a reporting deadline
    /// anchored on a business date rather than on an arrival instant.
    LatestWerktageAfter(u32),
    /// A reporting cutoff measured back from a calendar-day endpoint after the anchor.
    LatestBeforeCalendarEndpoint {
        /// Calendar days from the anchor to the endpoint.
        days_after: u32,
        /// Working days counted backwards from the endpoint.
        werktage_before: u32,
    },
    /// „… frühestens am `n`. auf diese Aktion folgenden WT" — a minimum
    /// notice period the *requested* date must respect.
    EarliestWerktageAfter(u32),
    /// „… muss in einem Zeitraum vom `n`. WT vor bis zum `n`. WT nach dem …
    /// liegen" — the WiM Realisierungskorridor.
    Korridor(u32),
    /// „Spätester ÜT ist der **Tag vor dem letzten Werktag vor** dem …"
    ///
    /// GPKE Teil 2 states the Beendigung der Zuordnung this way rather than in
    /// Werktagen, and the two differ: the anchor is the last Werktag strictly
    /// before the date, and the deadline is the calendar day before *that* —
    /// which may itself be a Sunday.
    TagVorDemLetztenWerktagVor,
    /// „Spätester ÜT liegt `n` Monat(e) vor dem …"
    ///
    /// A calendar interval, not a Werktag count: GPKE Teil 2 Kap. 2.5.2 Nr. 1
    /// uses it for EEG-Marktlokationen and Tranchen of EEG-Marktlokationen.
    /// Clamped to the last day of the month when the anchor day does not exist
    /// there (§ 188 Abs. 3 BGB).
    LatestMonateBefore(u32),
    /// „Spätester ÜT liegt `monate` Monate **und** `werktage` WT vor dem …"
    ///
    /// The two units compose in that order — the calendar interval first, then
    /// the Werktage back from the day it lands on. WiM Strom Teil 1 Kap. 3.5.2
    /// Nr. 1 states the Vorabinformation zum Ersteinbau eines iMS this way, and
    /// collapsing it to either unit alone moves the deadline by up to a week.
    LatestMonateUndWerktageBefore {
        /// Calendar months before the anchor.
        monate: u32,
        /// Werktage before the date the months land on.
        werktage: u32,
    },
}

/// What a date was checked against, so a rejection can name it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Anchor {
    /// The Zuordnungsbeginn the sender wishes for (Anmeldung MSB).
    GewuenschterZuordnungsbeginn,
    /// The Zuordnungsende the sender wishes for (Ende MSB).
    GewuenschtesZuordnungsende,
    /// The Zuordnungsbeginn the NB confirmed in its Anmeldebestätigung.
    BestaetigterZuordnungsbeginn,
    /// The Zuordnungsende the NB confirmed — possibly moved by a
    /// Weiterverpflichtung („verschobenes Zuordnungsende").
    BestaetigtesZuordnungsende,
    /// The Übertragungstag of the message that opened the step.
    Uebertragungstag,
    /// The Änderungstermin of a Messlokationsänderung.
    Aenderungstermin,
    /// The Gerätewechseltermin announced in the Gerätewechselabsicht.
    Gerätewechseltermin,
    /// Actual removal date of the meter.
    Geräteausbau,
    /// The Zahlungsziel the Rechnung itself carries (`DTM+265`).
    Zahlungsziel,
    /// The day a Preisblatt takes effect.
    Inkrafttreten,
    /// The day the Messlokation is planned to be re-equipped.
    Umstellungszeitpunkt,
    /// The **frühestmöglicher Sperrtermin** the Lieferant names in its
    /// Sperrauftrag, or — once the NB has confirmed the order — the Sperrtermin
    /// the NB set. Both are the same slot on the wire (`DTM+469` an earliest
    /// start, `DTM+203` a fixed date), and every Sperrung Vorlauffrist counts
    /// back from it.
    Sperrtermin,
    /// The day the invoiced service ended — the Beendigung der temporären
    /// Fortführung, the Überlassung der Einrichtung, the Ende des
    /// Abrechnungszeitraums or the Versand der Zusatz-/Kontrollablesung.
    Leistungsende,
    /// The last day of the Umsetzungszeitraum a Bestellung of a
    /// Messlokationsänderung names (BDEW-AWH Änderung der Technik an
    /// Lokationen V1.1).
    UmsetzungszeitraumEnde,
    /// The event that sends a Berechnungsformel: the MSB's Zuordnung to a
    /// Messlokation in the Lokationsbündel, or the change of the formula
    /// becoming known (WiM Strom Teil 2 Kap. 2.3.2 Nr. 1).
    BerechnungsformelAnlass,
}

impl Anchor {
    /// The wire spelling, for operator-facing rejection reasons.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::GewuenschterZuordnungsbeginn => "gewünschter Zuordnungsbeginn",
            Self::GewuenschtesZuordnungsende => "gewünschtes Zuordnungsende",
            Self::BestaetigterZuordnungsbeginn => "bestätigter Zuordnungsbeginn",
            Self::BestaetigtesZuordnungsende => "bestätigtes Zuordnungsende",
            Self::Uebertragungstag => "Übertragungstag",
            Self::Aenderungstermin => "Änderungstermin",
            Self::Geräteausbau => "Geräteausbau",
            Self::Gerätewechseltermin => "Gerätewechseltermin",
            Self::Zahlungsziel => "Zahlungsziel",
            Self::Inkrafttreten => "Inkrafttreten",
            Self::Umstellungszeitpunkt => "Umstellungszeitpunkt",
            Self::Sperrtermin => "Sperrtermin",
            Self::Leistungsende => "Leistungsende",
            Self::UmsetzungszeitraumEnde => "letzter Tag des Umsetzungszeitraums",
            Self::BerechnungsformelAnlass => {
                "Zuordnung des MSB zur Messlokation oder Bekanntwerden der Veränderung der Berechnungsformel"
            }
        }
    }
}

/// Why a Vorlauf calculation cannot return a date.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VorlaufUnavailable {
    /// The opening offset is smaller than the closing offset.
    InvalidWindow,
    /// No anchor can satisfy both bounds for this Übertragungstag.
    NoCandidate,
    /// A required date lies outside the supported calendar.
    DateOutOfRange,
}

/// The verdict of a Vorlauffrist check.
///
/// `TooLate` is the one that carries a published Antwortcode — `E17`,
/// „Ablehnung wg. Fristüberschreitung" (EBD 4.3 `S_0056` / `S_0060` /
/// `S_0064`). `TooEarly` has none: no WiM Ablehnungsgrund says „you asked too
/// far ahead", so a caller must escalate rather than invent one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VorlaufVerdict {
    /// The date respects the window.
    Ok,
    /// The Übertragungstag is later than the window allows. `shortfall_wt` is
    /// how many Werktage of lead time are missing; `earliest_possible` is the
    /// next date that *would* satisfy it, which several Use-Cases require the
    /// answer to name.
    TooLate {
        /// Werktage of lead time missing.
        shortfall_wt: u32,
        /// The earliest anchor date this Übertragungstag could still reach.
        earliest_possible: Date,
    },
    /// The window or its correction has no representable date.
    Unavailable(VorlaufUnavailable),
    /// The requested date lies outside the fixed Realisierungskorridor.
    OutsideCorridor {
        /// First permitted date.
        opens: Date,
        /// Last permitted date.
        closes: Date,
    },
    /// A report arrived after its historical deadline.
    ReportOverdue {
        /// Last permitted Übertragungstag for the recorded event.
        latest_uet: Date,
        /// Werktage between the deadline and the actual Übertragungstag.
        overdue_wt: u32,
    },
    /// The Übertragungstag is earlier than the window opens.
    TooEarly {
        /// Werktage before the window opens.
        excess_wt: u32,
    },
}

impl VorlaufVerdict {
    /// Whether the check passed.
    #[must_use]
    pub const fn is_ok(self) -> bool {
        matches!(self, Self::Ok)
    }
}

impl VorlaufShape {
    /// Last permissible reporting day for a deadline measured from an observed event.
    #[must_use]
    pub fn latest_report_date(self, anchor: Date, cal: HolidayCalendar) -> Option<Date> {
        match self {
            Self::LatestWerktageAfter(days) => crate::checked_add_werktage(anchor, days, cal),
            Self::LatestBeforeCalendarEndpoint {
                days_after,
                werktage_before,
            } => {
                let endpoint = anchor.checked_add(time::Duration::days(i64::from(days_after)))?;
                crate::checked_sub_werktage(endpoint, werktage_before, cal)
            }
            _ => None,
        }
    }

    /// Check an Übertragungstag against an anchor date.
    ///
    /// `uebertragungstag` is the day the message was transmitted;
    /// `anchor` is the date it carries (or, for the anchored-after shapes, the
    /// business date the report follows).
    ///
    /// An invalid window or an unrepresentable correction returns `Unavailable`.
    #[must_use]
    pub fn check(
        self,
        uebertragungstag: Date,
        anchor: Date,
        cal: HolidayCalendar,
    ) -> VorlaufVerdict {
        self.checked_verdict(uebertragungstag, anchor, cal)
            .unwrap_or(VorlaufVerdict::Unavailable(
                VorlaufUnavailable::DateOutOfRange,
            ))
    }

    fn checked_verdict(
        self,
        sent: Date,
        anchor: Date,
        cal: HolidayCalendar,
    ) -> Option<VorlaufVerdict> {
        use crate::{
            checked_add_werktage as forward, checked_shift_months as months,
            checked_sub_werktage as back,
        };
        let report_by = |latest_uet| {
            if sent <= latest_uet {
                VorlaufVerdict::Ok
            } else {
                VorlaufVerdict::ReportOverdue {
                    latest_uet,
                    overdue_wt: crate::werktage_between(latest_uet, sent, cal),
                }
            }
        };
        match self {
            Self::LatestWerktageBefore(n) => {
                latest_with_recovery(sent, back(anchor, n, cal)?, cal, || {
                    first_anchor_after_workdays(sent, n, cal)
                })
            }
            Self::WindowWerktageBefore { earliest, latest } => {
                if earliest < latest {
                    return Some(VorlaufVerdict::Unavailable(
                        VorlaufUnavailable::InvalidWindow,
                    ));
                }
                let opens = back(anchor, earliest, cal)?;
                // Both limits of a positive equal-count window are the very same Werktag.
                if earliest == latest && latest > 0 && !crate::is_werktag(sent, cal) {
                    return Some(VorlaufVerdict::Unavailable(VorlaufUnavailable::NoCandidate));
                }
                if sent < opens {
                    return Some(VorlaufVerdict::TooEarly {
                        excess_wt: crate::werktage_between(sent, opens, cal),
                    });
                }
                let verdict = latest_with_recovery(sent, back(anchor, latest, cal)?, cal, || {
                    first_anchor_after_workdays(sent, latest, cal)
                })?;
                if let VorlaufVerdict::TooLate {
                    earliest_possible, ..
                } = verdict
                    && back(earliest_possible, earliest, cal)? > sent
                {
                    return Some(VorlaufVerdict::Unavailable(VorlaufUnavailable::NoCandidate));
                }
                Some(verdict)
            }
            Self::LatestWerktageAfter(_) | Self::LatestBeforeCalendarEndpoint { .. } => {
                self.latest_report_date(anchor, cal).map(report_by)
            }
            Self::EarliestWerktageAfter(n) => {
                let earliest_possible = forward(sent, n, cal)?;
                Some(if anchor >= earliest_possible {
                    VorlaufVerdict::Ok
                } else {
                    VorlaufVerdict::TooLate {
                        shortfall_wt: crate::werktage_between(anchor, earliest_possible, cal),
                        earliest_possible,
                    }
                })
            }
            Self::TagVorDemLetztenWerktagVor => {
                latest_with_recovery(sent, back(anchor, 1, cal)?.previous_day()?, cal, || {
                    fruehester_termin_nach_tag_vor_dem_letzten_werktag(sent, cal)
                })
            }
            Self::LatestMonateUndWerktageBefore { monate, werktage } => {
                let cutoff = back(months(anchor, -i64::from(monate))?, werktage, cal)?;
                latest_with_recovery(sent, cutoff, cal, || {
                    first_anchor_after_months(
                        first_anchor_after_workdays(sent, werktage, cal)?,
                        monate,
                    )
                })
            }
            Self::LatestMonateBefore(n) => {
                latest_with_recovery(sent, months(anchor, -i64::from(n))?, cal, || {
                    first_anchor_after_months(sent, n)
                })
            }
            Self::Korridor(n) => {
                let opens = back(anchor, n, cal)?;
                let closes = forward(anchor, n, cal)?;
                Some(if (opens..=closes).contains(&sent) {
                    VorlaufVerdict::Ok
                } else {
                    VorlaufVerdict::OutsideCorridor { opens, closes }
                })
            }
        }
    }
}

// A representable passing cutoff needs no calculation of a future anchor.
fn latest_with_recovery(
    sent: Date,
    cutoff: Date,
    cal: HolidayCalendar,
    recover: impl FnOnce() -> Option<Date>,
) -> Option<VorlaufVerdict> {
    if sent <= cutoff {
        return Some(VorlaufVerdict::Ok);
    }
    Some(VorlaufVerdict::TooLate {
        earliest_possible: recover()?,
        shortfall_wt: crate::werktage_between(cutoff, sent, cal),
    })
}

// Count the first eligible Werktag inclusively. The anchor itself may be a weekend.
fn first_anchor_after_workdays(sent: Date, count: u32, cal: HolidayCalendar) -> Option<Date> {
    if count == 0 {
        return Some(sent);
    }
    let additional = if crate::is_werktag(sent, cal) {
        count - 1
    } else {
        count
    };
    crate::checked_add_werktage(sent, additional, cal)?.next_day()
}

// A clamped February date can map back before the required day in November.
fn first_anchor_after_months(sent: Date, months: u32) -> Option<Date> {
    let candidate = crate::checked_shift_months(sent, i64::from(months))?;
    if crate::checked_shift_months(candidate, -i64::from(months))? < sent {
        candidate.next_day()
    } else {
        Some(candidate)
    }
}

/// The earliest date a message transmitted on `uebertragungstag` can still
/// name under „spätester ÜT ist der Tag vor dem letzten WT vor dem …": the day
/// after the first Werktag **strictly after** the ÜT.
///
/// A full Werktag has to lie between the ÜT and the date. An ÜT on a Monday
/// reaches Wednesday, never Tuesday — Tuesday's last Werktag before it is the
/// Monday itself, and the day before that is the Sunday.
///
/// Returns `None` when the calendar has no reachable date.
#[must_use]
pub fn fruehester_termin_nach_tag_vor_dem_letzten_werktag(
    uebertragungstag: Date,
    cal: HolidayCalendar,
) -> Option<Date> {
    crate::checked_add_werktage(uebertragungstag, 1, cal)?.next_day()
}

/// One Prozessschritt's Vorlauffrist, with its Fundstelle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VorlaufObligation {
    /// Stable slug, used as the lookup key and in operator-facing reasons.
    pub key: &'static str,
    /// The **Strom** Prüfidentifikator carrying the message, where the step has
    /// one.
    pub pid: Option<u32>,
    /// The **Gas** Prüfidentifikator, where it differs from [`Self::pid`].
    ///
    /// `None` means one of two things and the difference matters: either the
    /// step has no PID at all (`pid` is `None` too), or Gas runs it on the very
    /// same Prüfidentifikator as Strom — every ORDERS/ORDRSP/IFTSTA leg of WiM
    /// does, because those AHBs are Sparte-neutral. Only the UTILMD legs split,
    /// 55xxx against 44xxx.
    pub pid_gas: Option<u32>,
    /// Human-readable Prozessschritt name.
    pub name: &'static str,
    /// What the window is measured against.
    pub anchor: Anchor,
    /// The window.
    pub shape: VorlaufShape,
    /// Citation, for the audit trail.
    pub source: &'static str,
}

/// Mindestvorlaufzeit for an Anmeldung MSB **at first setup** of the
/// Messstellenbetrieb, in Werktagen (WiM Teil 1 Kap. 2.3.2 Nr. 1).
pub const ANMELDUNG_ERSTMALIG_WT: u32 = 7;

/// Mindestvorlaufzeit for an ordinary Anmeldung MSB, in Werktagen
/// (WiM Teil 1 Kap. 2.3.2 Nr. 1).
pub const ANMELDUNG_WT: u32 = 15;

const STANDARD_MSB_ANMELDUNG: VorlaufShape = VorlaufShape::LatestWerktageBefore(ANMELDUNG_WT);
const FIRST_SETUP_MSB_ANMELDUNG: VorlaufShape =
    VorlaufShape::LatestWerktageBefore(ANMELDUNG_ERSTMALIG_WT);

/// Mindestvorlaufzeit for an Abmeldung (Ende MSB), in Werktagen
/// (WiM Teil 1 Kap. 2.4.2 Nr. 1).
///
/// Does **not** apply when the Abmeldegrund is Außerbetriebnahme der
/// Messlokation: that case is „unverzüglich nach Außerbetriebnahme", with the
/// gewünschtes Zuordnungsende fixed to the Folgetag 00:00 des
/// Geräteausbaudatums.
pub const ABMELDUNG_WT: u32 = 20;

/// The MSBN reports the Gesamtvorgang (IFTSTA 21010 / 21009) by this
/// Werktag after the Zuordnungsbeginn the NB confirmed: „spätester ÜT ist der
/// 10. WT nach dem in Nr. 2 vom NB bestätigten Zuordnungsbeginn" (WiM Teil 1
/// Kap. 2.3.2 Nr. 7, S. 28).
pub const MITTEILUNG_GESAMTVORGANG_WT: u32 = 10;

/// The NB reports that no Gesamtvorgang arrived (IFTSTA 21013) by this
/// Werktag after the confirmed Zuordnungsbeginn: „Spätester ÜT ist der 11. WT
/// nach dem in Nr. 2 vom NB bestätigten Zuordnungsbeginn" (WiM Teil 1
/// Kap. 2.3.2 Nr. 16, S. 30).
pub const SCHEITERN_GESAMTVORGANG_WT: u32 = 11;

/// The Zuordnungsende an LFA may state in its `A34` answer to the NB's
/// Abmeldeanfrage (Fall b) lies at least this many Werktage after the ÜT of the
/// Anmeldung — otherwise it is „ein Zuordnungsende, das nicht mindestens 1 WT
/// nach dem ÜT der Anmeldung liegt" and the Zuordnungsbeginn of the Anmeldung
/// stands (GPKE Teil 2 Kap. 2.1.2 Nr. 10, S. 23).
pub const LFA_ZUORDNUNGSENDE_FALL_B_WT: u32 = 1;

/// The effective end reported in Fall b (GPKE Teil 2 chapter 2.1.2 step 10, pp. 23–24).
#[must_use]
pub fn strom_lfa_zuordnungsende(
    requested: Date,
    reported: Option<Date>,
    receipt: Date,
) -> Option<Date> {
    let Some(earlier) = reported.filter(|end| *end < requested) else {
        return Some(requested);
    };
    let floor = crate::checked_add_werktage(
        receipt,
        LFA_ZUORDNUNGSENDE_FALL_B_WT,
        HolidayCalendar::BdewMaKo,
    )?;
    Some(if earlier >= floor { earlier } else { requested })
}

/// The WiM Realisierungskorridor, in Werktagen either side of the confirmed
/// Zuordnungstermin (WiM Teil 1 Kap. 2.3.2 Nr. 5/6 and 2.5.2 Nr. 1/2).
pub const REALISIERUNGSKORRIDOR_WT: u32 = 9;

/// Werktage before the Zahlungsziel by which the **NB** must answer the
/// Rechnung „Messstellenbetrieb mit iMS gegenüber dem NB"
/// (WiM Teil 1 Kap. 6.2 Nr. 2).
pub const ANTWORT_IMS_RECHNUNG_NB_WT: u32 = 4;

/// Werktage before the Zahlungsziel by which the MSB must state that the
/// invoice the NB refused was correct after all (WiM Teil 1 Kap. 6.2 Nr. 3).
pub const MITTEILUNG_RECHNUNG_KORREKT_WT: u32 = 2;

/// Werktage before the Zahlungsziel by which the **ESA** must answer the MSB's
/// Rechnung (WiM Strom **Teil 2** Kap. 4.5.2 Nr. 2).
///
/// The same lead the NB gets on the iMS-Rechnung, and deliberately not the
/// LF's: WiM Teil 2 states the ESA's window as „spätester ÜT ist der 4. WT vor
/// dem Zahlungsziel in der Rechnung", while WiM Teil 1 Kap. 3.6.3.8.2 has the
/// LF answer *zum* Zahlungsziel. Both invoices arrive as PID 31009 and the
/// message body does not say which Use-Case it belongs to — the recipient's
/// Marktrolle does.
pub const ANTWORT_ESA_RECHNUNG_WT: u32 = 4;

/// Werktage before the Zahlungsziel by which the MSB must tell the **ESA** that
/// the invoice it refused was correct after all — the COMDIS 29001 of
/// WiM Strom Teil 2 Kap. 4.5.2 Nr. 3 (`E_0265`).
pub const MITTEILUNG_ESA_RECHNUNG_KORREKT_WT: u32 = 2;

/// Calendar weeks in the E_0209 receipt lookback (EBD 4.3, ch. 8.12.1, p. 552).
pub const BEENDIGUNG_RUECKWIRKUNG_WOCHEN: i64 = 6;
/// Additional Werktage in the E_0209 receipt lookback.
pub const BEENDIGUNG_RUECKWIRKUNG_WT: u32 = 5;

/// Exclusive cutoff for an LF's end of MSB billing (EBD 4.3, ch. 8.12.1, E_0209 step 2, p. 552).
#[must_use]
pub fn billing_arrangement_end_cutoff(received_on: time::Date) -> Option<time::Date> {
    let six_weeks_before =
        received_on.checked_sub(time::Duration::weeks(BEENDIGUNG_RUECKWIRKUNG_WOCHEN))?;
    crate::checked_sub_werktage(
        six_weeks_before,
        BEENDIGUNG_RUECKWIRKUNG_WT,
        crate::HolidayCalendar::BdewMaKo,
    )
}

/// Werktage the Zahlungsziel of an invoice may not fall short of, counted
/// from the day the invoice is received: „Das Zahlungsziel darf 10 WT nach
/// Empfang der Rechnung nicht unterschreiten".
///
/// | Rechnung | Fundstelle |
/// |---|---|
/// | Netznutzung Strom | GPKE Teil 2 Kap. 3.3.2 Nr. 1 (S. 90) |
/// | Netznutzung Gas | GeLi Gas 3.0 (BK7-24-01-009 Anlage) Kap. 4.5 (S. 14) |
/// | Messstellenbetrieb | GPKE Teil 3 Kap. 3.5.2 / 3.5.3 Nr. 1; WiM Teil 1 Kap. 3.6.3.8.2 / 6.2 Nr. 1; WiM Teil 2 Kap. 4.5.2 Nr. 1 |
/// | WiM-Dienstleistung | WiM Teil 1 Kap. 3.7.2 Nr. 1; AWH WiM Gas 2.0 Kap. 4.7.2 Nr. 1 |
///
/// The recipient's trees answer it: `E_0406` Prüfschritt 31 `A10`, `E_0264`
/// Prüfschritt 70 `A07`.
///
/// A floor on the *sender*, not a window on the receiver: it constrains the
/// date the invoice may carry in `DTM+265`, and the answer window is then
/// measured against that date.
pub const ZAHLUNGSZIEL_MINDEST_WT: u32 = 10;

/// Werktage the Zahlungsziel of a **Rückerstattung** may not exceed, counted
/// from the Rechnungsdatum — the ceiling opposite [`ZAHLUNGSZIEL_MINDEST_WT`].
///
/// | Fundstelle | Wortlaut | Gilt für |
/// |---|---|---|
/// | EBD 4.3 Kap. 6.10.1 `E_0406` Prüfschritt 34 (S. 108) | „Ist die Frist der Fälligkeit überschritten?" — Hinweis: „Fälligkeit überschritten bedeutet: Zahlungsziel > 10 WT zum Rechnungsdatum"; `A11` „Das Zahlungsziel ist überschritten." | the tree reaches it from Prüfschritt 28 „Ist der fällige Betrag ≥ Null?" answered no |
/// | INVOIC AHB 1.0b, `SG8 DTM+265` DE2380, Bedingung `[25]` (S. 16, S. 39) | „Wert darf maximal 10 WT nach Wert aus DTM+137 DE2380 liegen" | 31001–31003 under `[493] ∧ [21]` (Empfänger Gas, fälliger Betrag < 0); 31005 under `[21]`; 31006 and 31008 unconditionally |
///
/// Both anchor on the Rechnungsdatum (`DTM+137`), not on the receipt: the
/// tree adds „Nach NNV/LRV § 8 Abrechnung, Zahlung und Verzug ist bei
/// Rückerstattungen das Ausstellungsdatum der Rückerstattung entscheidend."
/// Ten Werktage is admissible; the eleventh is not.
pub const RUECKERSTATTUNG_ZAHLUNGSZIEL_HOECHST_WT: u32 = 10;

// ── Sperrung / Entsperrung (GPKE Teil 2 Kap. 3.5) ───────────────────────────────
//
// Three windows that all count **backwards from the Sperrtermin**, which is why
// they live here and not in `antwort`: none of them is measured against an
// arrival, and reading any of them as „n Werktage nach Eingang" gives an answer
// that is wrong by the whole lead time.
//
// They also compose. Prozessschritt 2 obliges the NB to set the Sperrtermin so
// that Nr. 3 and Nr. 4 still fit — „Sofern keine generelle Zustimmung des MSB
// … vorliegt, ist der Sperrtermin vom NB so festzulegen, dass dem MSB noch eine
// fristgerechte Antwort auf Anfrage vor dem Sperrtermin möglich ist" — so the
// earliest admissible Sperrtermin without a standing MSB-Zustimmung is
// [`SPERRUNG_MSB_ANFRAGE_WT`] Werktage out, and the MSB's own answer window
// (3 WT, `antwort`) has to close inside it.

/// Werktage a BKV's Deaktivierung der Zuordnungsermächtigung (UTILMD 55072)
/// must precede the Deaktivierungsdatum: „Die Deaktivierung muss spätestens
/// 5 WT vor dem angestrebten Deaktivierungsdatum erfolgen" (BK6-24-174
/// Anlage 3 (MaBiS) Kap. 10.3.2 Nr. 1, S. 122).
pub const ZUORDNUNGSERMAECHTIGUNG_DEAKTIVIERUNG_VORLAUF_WT: u32 = 5;

/// Mindestvorlaufzeit of an **untermingebundener** Sperrauftrag, in Werktagen
/// before the frühestmöglicher Sperrtermin (GPKE Teil 2 Kap. 3.5.1.2 Nr. 1).
pub const SPERRAUFTRAG_VORLAUF_WT: u32 = 6;

/// Mindestvorlaufzeit of a **termingebundener** Sperrauftrag, in Werktagen
/// before the Sperrtermin (GPKE Teil 2 Kap. 3.5.1.2 Nr. 1).
///
/// Twice the ordinary lead and then some: a termingebundener Auftrag fixes
/// date, time and place — the Festlegung's example is a Gerichtsvollzieher — so
/// the NB cannot move it to fit its own scheduling, and the LF has to give it
/// room instead. Treating both cases as 6 WT accepts an order the NB then
/// cannot execute as instructed.
pub const SPERRAUFTRAG_TERMINGEBUNDEN_VORLAUF_WT: u32 = 12;

/// Latest ÜT of the NB's **Anfrage Sperrung** to the MSB (ORDERS 17116), in
/// Werktagen before the Sperrtermin (GPKE Teil 2 Kap. 3.5.1.2 Nr. 3).
///
/// Owed only „sofern keine generelle Zustimmung des MSB zur
/// Sperrung/Entsperrung durch den NB erteilt wurde". Not to be confused with
/// the MSB's *answer* window, which is 3 WT **after** the ÜT of this message
/// (`antwort`) — the two numbers are equal and measured from opposite ends.
pub const SPERRUNG_MSB_ANFRAGE_WT: u32 = 3;

// ── GeLi Gas — An-/Abmeldung ─────────────────────────────────────────────────
//
// These three live here rather than beside the `E_0622`/`E_0609` Prüfschritte
// that read them because they are Fristen, and every Frist in mako has one
// home: a role-gated crate cannot be the source of a window a role-agnostic
// caller (a config default, an operator queue) also needs.

/// Mindestvorlaufzeit for a Gas Lieferantenwechsel, in Werktagen
/// (AWH GeLi Gas 2.0 V1.2, SD „Lieferbeginn" Prozessschritt 1).
pub const GAS_WECHSEL_VORLAUF_WT: u32 = 10;

/// The earliest Lieferbeginn an Anmeldung transmitted on `uebertragungstag`
/// may name — the market's bound, before any contractual one.
///
/// - **Strom**, Wechsel and Einzug alike: „spätester ÜT ist der Tag vor dem
///   letzten WT vor dem Zuordnungsbeginn" (BK6-24-174 GPKE Teil 2 Kap. 2.1.2,
///   SD Lieferbeginn Nr. 1) — [`fruehester_termin_nach_tag_vor_dem_letzten_werktag`].
/// - **Gas, Wechsel**: „mindestens 10 WT vor Aufnahme der Belieferung"
///   ([`GAS_WECHSEL_VORLAUF_WT`]). Neither receipt nor supply start counts
///   (AWH GeLi Gas 1.2 ch. 1.7, pp. 16–17; ch. 2.5.2 step 1, p. 39).
/// - **Gas, Einzug or Neuanlage**: no lead time; the NB corrects a date it
///   cannot serve instead of refusing it (AWH GeLi Gas 2.0 Kap. 4), so the
///   bound is the ÜT itself.
#[must_use]
pub fn fruehester_lieferbeginn(
    sparte: crate::Sparte,
    wechsel: bool,
    uebertragungstag: Date,
    cal: HolidayCalendar,
) -> Option<Date> {
    match (sparte, wechsel) {
        (crate::Sparte::Strom, _) => {
            fruehester_termin_nach_tag_vor_dem_letzten_werktag(uebertragungstag, cal)
        }
        (crate::Sparte::Gas, true) => {
            crate::checked_add_werktage(uebertragungstag, GAS_WECHSEL_VORLAUF_WT, cal)?.next_day()
        }
        (crate::Sparte::Gas, false) => Some(uebertragungstag),
    }
}

/// How far back a Gas An-/Abmeldung that is **not** a Wechsel may reach, in
/// weeks (AWH GeLi Gas 2.0 Kap. 2.2 Grundregel 3a — „bis zu sechs Wochen zzgl.
/// einer zu berücksichtigenden Bearbeitungsfrist nach An- oder
/// Abmeldedatum").
pub const GAS_RUECKWIRKUNG_WOCHEN: i64 = 6;

/// Full Werktage between receipt of a Wechsel correction and the last assigned Gastag
/// (GeLi Gas 3.0 chapters 2.6 and 3.2.2; AWH GeLi Gas 1.2 chapter 2.5.2 step 4, p. 42).
pub const GAS_ABMELDUNG_WECHSEL_WT: u32 = 7;

/// First excluded date of a Gas Wechsel after seven full Werktage including the last assigned Gastag
/// (AWH GeLi Gas 1.2 ch. 1.7, pp. 15–17).
#[must_use]
pub fn gas_wechsel_fruehestes_zuordnungsende(
    received: Date,
    calendar: HolidayCalendar,
) -> Option<Date> {
    crate::checked_add_werktage(received, GAS_ABMELDUNG_WECHSEL_WT, calendar)?.next_day()
}

/// Exclusive end boundary of a released Gas assignment, or an unresolved decision.
/// AWH GeLi Gas 1.2 chapter 2.2, p. 25 and chapter 2.5.2 steps 4–6, pp. 41–45.
#[must_use]
pub fn gas_lfa_zuordnungsende(
    requested: time::Date,
    boundary: time::Date,
    antwort_eingang: time::Date,
    grund: Option<&str>,
    registrierende_messung: Option<bool>,
) -> Option<time::Date> {
    match boundary.cmp(&requested) {
        std::cmp::Ordering::Greater => return None,
        std::cmp::Ordering::Equal => return Some(requested),
        std::cmp::Ordering::Less => {}
    }
    let last_gastag = boundary.previous_day()?;
    let valid = match grund? {
        "E03" => {
            let first_end = gas_wechsel_fruehestes_zuordnungsende(
                antwort_eingang,
                crate::HolidayCalendar::BdewMaKo,
            )?;
            boundary >= first_end
        }
        "E01" | "E02" => {
            let age = antwort_eingang - last_gastag;
            if age > time::Duration::weeks(GAS_RUECKWIRKUNG_WOCHEN) {
                false
            } else if last_gastag > antwort_eingang {
                true
            } else if registrierende_messung != Some(true) {
                // AWH GeLi Gas 1.2 chapter 2.2, p. 25 also requires kME/nME.
                // The Anmeldung gives no device evidence for a retroactive correction.
                return None;
            } else {
                false
            }
        }
        _ => return None,
    };
    Some(if valid { boundary } else { requested })
}

/// The Bearbeitungsfrist added to [`GAS_RUECKWIRKUNG_WOCHEN`], in Werktagen.
///
/// The AWH quantifies it only for the Ersatz-/Grundversorgung (3 WT) and the
/// same value is applied to An-/Abmeldungen. It is a **default**, not a
/// published Frist: operators override it in configuration, which is why it is
/// the one constant in this module a caller may legitimately ignore.
pub const GAS_BEARBEITUNGSFRIST_WT_DEFAULT: u32 = 3;

/// Who received a WiM-Rechnung — the only thing that decides its answer window.
///
/// The **same PID 31009** carries three different Use-Cases with three
/// different windows, and the message body says which one it is nowhere:
///
/// | Empfänger | Fundstelle | Spätester ÜT der Antwort |
/// |---|---|---|
/// | NB | WiM Teil 1 Kap. 6.2 Nr. 2 | 4. WT **vor** dem Zahlungsziel |
/// | **ESA** | WiM Teil **2** Kap. 4.5.2 Nr. 2 | 4. WT **vor** dem Zahlungsziel |
/// | LF / MSB | WiM Teil 1 Kap. 3.6.3.8.2, 3.7.2 | **zum** Zahlungsziel |
///
/// The recipient's Marktrolle is what tells them apart (BDEW Allgemeine
/// Festlegungen Kap. 2.13: one MP-ID per Marktrolle). Folding the ESA into the LF
/// arm gave it four Werktage it does not have, and the breach only becomes
/// visible once the MSB has already stopped waiting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RechnungEmpfaenger {
    /// Netzbetreiber — Rechnung „Messstellenbetrieb mit iMS gegenüber dem NB",
    /// WiM Teil 1 Kap. 6.
    Netzbetreiber,
    /// Energieserviceanbieter — „Abrechnung einer für den ESA erbrachten
    /// Leistung", WiM Teil 2 Kap. 4.5. Its tree is `E_0264`, not `E_0406`.
    Esa,
    /// Lieferant or MSB — Abrechnung Messstellenbetrieb gegenüber dem LF,
    /// WiM Teil 1 Kap. 3.6.3.8, and the Sparte-neutral Abrechnung von
    /// Dienstleistungen, Kap. 3.7.
    LieferantOderMsb,
}

/// PID of the MSB-Rechnung — the only WiM invoice with a recipient-dependent
/// answer window (INVOIC AHB 1.0b; WiM Teil 1 Kap. 3.6.3.8 and Kap. 6).
pub const MSB_RECHNUNG_PID: u32 = 31_009;

/// The latest Übertragungstag for the REMADV answering a WiM-Rechnung.
///
/// The 4-Werktage lead applies to two of the three 31009 Use-Cases — the one
/// received by a **Netzbetreiber** (WiM Teil 1 Kap. 6.2 Nr. 2) and the one
/// received by an **ESA** (WiM Teil 2 Kap. 4.5.2 Nr. 2). The LF answers *zum*
/// Zahlungsziel, and so does every other WiM invoice PID.
///
/// Resolves all three windows from [`WIM`] by key rather than rebuilding them
/// from the same constants. The LF/MSB window is a *zero* lead, so a bare
/// `return zahlungsziel` would answer it without naming a row — and a row no
/// caller names is the orphan [`WIM`] exists to make visible, whatever its
/// value.
///
/// Returns `None` when the deadline lies outside the calendar or its rule is unavailable.
#[must_use]
pub fn rechnung_antwort_spaetester_uet(
    pid: u32,
    empfaenger: RechnungEmpfaenger,
    zahlungsziel: Date,
    cal: HolidayCalendar,
) -> Option<Date> {
    let row = if pid == MSB_RECHNUNG_PID {
        match empfaenger {
            RechnungEmpfaenger::Netzbetreiber => vorlauf("wim.antwort-rechnung-ims-nb"),
            RechnungEmpfaenger::Esa => vorlauf("wim.antwort-rechnung-esa"),
            RechnungEmpfaenger::LieferantOderMsb => vorlauf("wim.antwort-rechnung"),
        }
    } else {
        // Every other WiM invoice PID answers *zum* Zahlungsziel — the same row
        // the LF/MSB branch of 31009 uses (Kap. 3.6.3.8.2 and Kap. 3.7.2 state
        // it once for both).
        vorlauf("wim.antwort-rechnung")
    };
    let VorlaufShape::LatestWerktageBefore(wt) = row?.shape else {
        return None;
    };
    crate::checked_sub_werktage(zahlungsziel, wt, cal)
}

/// The latest Übertragungstag for the **COMDIS 29001** with which the MSB tells
/// an ESA that the invoice it refused was correct after all.
///
/// WiM Teil 2 Kap. 4.5.2 Nr. 3: „spätester ÜT ist der 2. WT vor dem
/// Zahlungsziel in der Rechnung". The answer to *that* message (Nr. 4) is due
/// **zum** Zahlungsziel — [`esa_zweite_antwort_spaetester_uet`].
///
/// Returns `None` if the cutoff lies outside the calendar.
#[must_use]
pub fn esa_comdis_spaetester_uet(zahlungsziel: Date, cal: HolidayCalendar) -> Option<Date> {
    crate::checked_sub_werktage(zahlungsziel, MITTEILUNG_ESA_RECHNUNG_KORREKT_WT, cal)
}

/// The latest Übertragungstag for the ESA's **second** REMADV — its answer to
/// the MSB's COMDIS 29001 (WiM Teil 2 Kap. 4.5.2 Nr. 4, `E_0266`).
///
/// „spätester ÜT ist zum Zahlungsziel in der Rechnung" — no lead this time,
/// because there is no further round: a second refusal ends the automation and
/// the two parties clear it bilaterally.
#[must_use]
pub const fn esa_zweite_antwort_spaetester_uet(zahlungsziel: Date) -> Date {
    zahlungsziel
}

/// WiM — every Prozessschritt whose window is anchored on a date in the payload
/// rather than on the arrival instant, **in both Sparten**.
///
/// AWH WiM Gas 2.0 restates WiM Strom Teil 1 Vorlauffrist for Vorlauffrist:
/// 15 / 7 WT on the Anmeldung, 20 WT on der Abmeldung, the 8.–5. WT window on
/// the Verpflichtungsanfrage, ±9 WT Realisierungskorridor, the 10./11. WT
/// Gesamtvorgang pair, 4 WT to the Gerätewechseltermin and 2 WT before it for
/// the answer. One table therefore serves both, with the Gas UTILMD PID beside
/// the Strom one.
///
/// Deliberately keyed by slug rather than by PID: three of these steps share a
/// PID with a differently-anchored one (55168 is both the Verpflichtungsanfrage
/// and the Aufforderung; 17011 covers the NB and the LF variant), and one —
/// the Anmeldung — has two windows selected by a payload flag rather than by
/// its PID. A PID alone cannot pick the right row.
pub const WIM: &[VorlaufObligation] = &[
    VorlaufObligation {
        key: "wim.meter-removal-notice",
        pid: Some(21_036),
        pid_gas: Some(21_036),
        name: "Zeitpunkt des Geräteausbaus",
        anchor: Anchor::Geräteausbau,
        shape: VorlaufShape::LatestWerktageAfter(3),
        source: "WiM Strom Teil 1 Kap. 3.1.2 Nr. 6 S. 48; AWH WiM Gas 2.0 Kap. 4.1.2 Nr. 6 S. 50",
    },
    VorlaufObligation {
        key: "wim.meter-removal-reading-strom",
        pid: Some(13_017),
        pid_gas: None,
        name: "Zählerstand bei Geräteausbau Strom",
        anchor: Anchor::Geräteausbau,
        shape: VorlaufShape::LatestBeforeCalendarEndpoint {
            days_after: 28,
            werktage_before: 3,
        },
        source: "WiM Strom Teil 1 Kap. 3.1.2 Nr. 5 S. 47–48",
    },
    VorlaufObligation {
        key: "wim.meter-removal-reading-gas",
        pid: None,
        pid_gas: Some(13_002),
        name: "Zählerstand bei Geräteausbau Gas",
        anchor: Anchor::Geräteausbau,
        // Three Werktage before the tenth Werktag after removal.
        shape: VorlaufShape::LatestWerktageAfter(7),
        source: "AWH WiM Gas 2.0 Kap. 4.1.2 Nr. 5 S. 50",
    },
    VorlaufObligation {
        key: "wim.berechnungsformel",
        pid: Some(25_001),
        pid_gas: None,
        name: "Übermittlung der Berechnungsformel an jeden MSB des Lokationsbündels",
        anchor: Anchor::BerechnungsformelAnlass,
        shape: VorlaufShape::LatestWerktageAfter(3),
        source: "WiM Strom Teil 2 Kap. 2.3.2 Nr. 1 — spätester ÜT ist der 3. WT nach der \
                 Zuordnung des MSB zur Messlokation im Lokationsbündel oder dem Bekanntwerden \
                 der Veränderung der Berechnungsformel",
    },
    VorlaufObligation {
        key: "wim.anmeldung-msb",
        pid: Some(55_042),
        pid_gas: Some(44_042),
        name: "Anmeldung MSB",
        anchor: Anchor::GewuenschterZuordnungsbeginn,
        shape: STANDARD_MSB_ANMELDUNG,
        source: "WiM Strom Teil 1 Kap. 2.3.2 Nr. 1 — spätester ÜT ist der 15. WT vor dem \
                 gewünschten Zuordnungsbeginn",
    },
    VorlaufObligation {
        key: "wim.anmeldung-msb.erstmalige-einrichtung",
        pid: Some(55_042),
        pid_gas: Some(44_042),
        name: "Anmeldung MSB (erstmalige Einrichtung des Messstellenbetriebes)",
        anchor: Anchor::GewuenschterZuordnungsbeginn,
        shape: FIRST_SETUP_MSB_ANMELDUNG,
        source: "WiM Strom Teil 1 Kap. 2.3.2 Nr. 1 — bei erstmaliger Einrichtung des \
                 Messstellenbetriebes: spätester ÜT ist der 7. WT",
    },
    VorlaufObligation {
        key: "wim.ende-msb",
        pid: Some(55_051),
        pid_gas: Some(44_051),
        name: "Ende MSB (Abmeldung)",
        anchor: Anchor::GewuenschtesZuordnungsende,
        shape: VorlaufShape::LatestWerktageBefore(ABMELDUNG_WT),
        source: "WiM Strom Teil 1 Kap. 2.4.2 Nr. 1 — spätester ÜT ist der 20. WT vor dem \
                 gewünschten Zuordnungsende",
    },
    VorlaufObligation {
        key: "wim.verpflichtungsanfrage",
        pid: Some(55_168),
        pid_gas: Some(44_168),
        name: "Verpflichtungsanfrage an den gMSB",
        anchor: Anchor::BestaetigtesZuordnungsende,
        shape: VorlaufShape::WindowWerktageBefore {
            earliest: 8,
            latest: 5,
        },
        source: "WiM Strom Teil 1 Kap. 2.4.2 Nr. 3 — frühester ÜT ist der 8. WT und spätester \
                 der 5. WT vor dem vorläufig bestätigten Zuordnungsende",
    },
    VorlaufObligation {
        key: "wim.gmsb-uebernahme-anstoss",
        pid: None,
        pid_gas: None,
        name: "Anstoß Gerätewechsel/Geräteübernahme durch den gMSB",
        anchor: Anchor::BestaetigtesZuordnungsende,
        shape: VorlaufShape::LatestWerktageBefore(4),
        source: "WiM Strom Teil 1 Kap. 2.5.2 Nr. 1/2, S. 38–39; AWH WiM Gas 2.0 Kap. 3.8.2, S. 39–40 — spätester ÜT ist der 4. WT vor dem \
                 vorläufig bestätigten bzw. verschobenen Zuordnungsende",
    },
    VorlaufObligation {
        key: "wim.realisierungskorridor",
        pid: None,
        pid_gas: None,
        name: "Realisierungskorridor Übernahme-/Wechselzeitpunkt",
        anchor: Anchor::BestaetigterZuordnungsbeginn,
        shape: VorlaufShape::Korridor(REALISIERUNGSKORRIDOR_WT),
        source: "WiM Strom Teil 1 Kap. 2.3.2 Nr. 5/6 — vom 9. WT vor bis zum 9. WT nach dem \
                 vom NB bestätigten Zuordnungsbeginn",
    },
    VorlaufObligation {
        key: "wim.mitteilung-gesamtvorgang",
        pid: Some(21_009),
        pid_gas: Some(21_009),
        name: "Mitteilung über Gesamtvorgang (MSBN → NB)",
        anchor: Anchor::BestaetigterZuordnungsbeginn,
        shape: VorlaufShape::LatestWerktageAfter(MITTEILUNG_GESAMTVORGANG_WT),
        source: "WiM Strom Teil 1 Kap. 2.3.2 Nr. 7 — spätester ÜT ist der 10. WT nach dem vom \
                 NB bestätigten Zuordnungsbeginn",
    },
    VorlaufObligation {
        key: "wim.scheitern-gesamtvorgang",
        pid: Some(21_013),
        pid_gas: Some(21_013),
        name: "Mitteilung über das Scheitern des Gesamtvorgangs (NB → MSBN)",
        anchor: Anchor::BestaetigterZuordnungsbeginn,
        shape: VorlaufShape::LatestWerktageAfter(SCHEITERN_GESAMTVORGANG_WT),
        source: "WiM Strom Teil 1 Kap. 2.3.2 Nr. 16 — spätester ÜT ist der 11. WT nach dem vom \
                 NB bestätigten Zuordnungsbeginn",
    },
    VorlaufObligation {
        key: "wim.geraetewechsel-termin",
        pid: Some(17_009),
        pid_gas: Some(17_009),
        name: "Gerätewechseltermin nach Anzeige der Gerätewechselabsicht",
        anchor: Anchor::Gerätewechseltermin,
        shape: VorlaufShape::EarliestWerktageAfter(4),
        source: "WiM Strom Teil 1 Kap. 3.1.2 Nr. 1 — frühestens am 4. auf die Anzeige \
                 folgenden WT",
    },
    VorlaufObligation {
        key: "wim.antwort-geraetewechselabsicht",
        pid: Some(19_015),
        pid_gas: Some(19_015),
        name: "Antwort auf die Gerätewechselabsicht (Eigenausbau ja/nein)",
        anchor: Anchor::Gerätewechseltermin,
        shape: VorlaufShape::LatestWerktageBefore(2),
        source: "WiM Strom Teil 1 Kap. 3.1.2 Nr. 2 — spätester ÜT ist der 2. WT vor dem \
                 Gerätewechseltermin",
    },
    VorlaufObligation {
        key: "wim.beauftragung-aenderung-technik",
        pid: Some(17_011),
        pid_gas: None,
        name: "Beauftragung Änderung der Technik an der Messlokation",
        anchor: Anchor::Aenderungstermin,
        shape: VorlaufShape::LatestWerktageBefore(20),
        source: "WiM Strom Teil 1 Kap. 3.3.1.2 / 3.3.2.2 Nr. 1 — spätester ÜT ist der 20. WT \
                 vor dem gewünschten Änderungstermin",
    },
    VorlaufObligation {
        key: "wim.scheitern-aenderung-technik",
        pid: None,
        pid_gas: None,
        name: "Scheitern der Änderung der Technik",
        anchor: Anchor::Aenderungstermin,
        shape: VorlaufShape::LatestWerktageAfter(3),
        source: "WiM Strom Teil 1 Kap. 3.3.1.2 / 3.3.2.2 Nr. 5 — spätester ÜT ist der 3. WT \
                 nach dem ursprünglich bestätigten Änderungstermin",
    },
    // The AWH path orders against a Umsetzungszeitraum rather than a
    // Änderungstermin, so its Scheitern counts from that period's last day.
    VorlaufObligation {
        key: "wim.scheitern-aenderung-technik.awh",
        // IFTSTA 21027 to the NB, 21025 to the LF: one window, two PIDs.
        pid: None,
        pid_gas: None,
        name: "Scheitern der Änderung der Technik (AWH Änderung der Technik)",
        anchor: Anchor::UmsetzungszeitraumEnde,
        shape: VorlaufShape::LatestWerktageAfter(3),
        source: "BDEW-AWH Änderung der Technik an Lokationen V1.1 Kap. 2.1.2 / 2.2.2 Nr. 6 \
                 (S. 10 / S. 18) — spätester ÜT ist der 3. WT nach dem letzten Tag des \
                 Umsetzungszeitraums",
    },
    VorlaufObligation {
        key: "wim.vorabinformation-ersteinbau-ims",
        pid: Some(21_029),
        pid_gas: None,
        name: "Vorabinformation zum Gerätewechsel (Ersteinbau iMS, gMSB → wMSB)",
        anchor: Anchor::Umstellungszeitpunkt,
        shape: VorlaufShape::LatestMonateUndWerktageBefore {
            monate: 3,
            werktage: 3,
        },
        source: "WiM Strom Teil 1 Kap. 3.5.2 Nr. 1 — spätester ÜT liegt 3 Monate und 3 WT vor \
                 dem geplanten Zeitpunkt der Ausstattung der Messlokation",
    },
    VorlaufObligation {
        // The answer leg. `pid` names the *Zustimmung* 21030; the Ablehnung
        // 21031 rides the same window, and `crate::antwort::WIM` carries the
        // pair keyed on the trigger 21029 — this entry exists so a caller
        // holding the answer PID finds the same three Werktage.
        //
        // It reads `antwort`'s constant rather than restating `3`. Both tables
        // publish this one window from opposite sides, `ERSTEINBAU_ANTWORT_WERKTAGE`
        // says in as many words that the two must not drift, and until this line
        // nothing stopped them: two literal `3`s in two files.
        key: "wim.information-bestandsschutz-eigenausbau",
        pid: Some(21_030),
        pid_gas: None,
        name: "Information Bestandsschutz / Eigenausbau iMS (wMSB → gMSB)",
        anchor: Anchor::Uebertragungstag,
        shape: VorlaufShape::LatestWerktageAfter(crate::antwort::ERSTEINBAU_ANTWORT_WERKTAGE),
        source: "WiM Strom Teil 1 Kap. 3.5.2 Nr. 2 — spätester ÜT ist der 3. WT nach dem ÜT \
                 der Vorabinformation",
    },
    VorlaufObligation {
        key: "wim.vorabinformation-ersteinbau-ims.an-lf-und-nb",
        pid: Some(21_029),
        pid_gas: None,
        name: "Vorabinformation zum Gerätewechsel an LF und NB (Ersteinbau iMS)",
        anchor: Anchor::Umstellungszeitpunkt,
        shape: VorlaufShape::LatestMonateBefore(3),
        source: "WiM Strom Teil 1 Kap. 3.5.2 Nr. 3/4, S. 62–64 — bei regulärem Neustart liegt der späteste ÜT 3 Monate vor dem \
                 geplanten Zeitpunkt der Ausstattung der Messlokation",
    },
    VorlaufObligation {
        key: "wim.angebot-rechnungsabwicklung",
        pid: Some(15_002),
        pid_gas: None,
        name: "Angebot zur Rechnungsabwicklung des Messstellenbetriebes über den LF",
        anchor: Anchor::Uebertragungstag,
        shape: VorlaufShape::LatestWerktageAfter(3),
        source: "WiM Strom Teil 1 Kap. 3.6.3.4.2 Nr. 1 — spätester ÜT ist der 3. WT nach dem \
                 ÜT der Mitteilung einer neuen LF-Zuordnung vom NB an den MSB",
    },
    VorlaufObligation {
        key: "wim.preisblatt-lf",
        pid: Some(27_002),
        pid_gas: None,
        name: "Übermittlung Preisblatt MSB an LF (Änderung bestehender Preisschlüsselstämme)",
        anchor: Anchor::Inkrafttreten,
        shape: VorlaufShape::LatestMonateBefore(3),
        source: "WiM Strom Teil 1 Kap. 3.6.2.3.2 Nr. 1 — spätester ÜT liegt 3 Monate vor dem \
                 Wirksamwerden der geänderten Preise zu bestehenden Preisschlüsselstämmen",
    },
    VorlaufObligation {
        key: "wim.preisblatt-nb.initial",
        pid: Some(27_002),
        pid_gas: None,
        name: "Preisblatt „Messstellenbetrieb mit iMS gegenüber dem NB\" (initial)",
        anchor: Anchor::Uebertragungstag,
        shape: VorlaufShape::LatestWerktageAfter(3),
        source: "WiM Strom Teil 1 Kap. 5.2 Nr. 1 — spätester ÜT ist der 3. WT, nachdem die \
                 EDIFACT-Kommunikation aufgebaut wurde",
    },
    VorlaufObligation {
        key: "wim.preisblatt-nb.aenderung",
        pid: Some(27_002),
        pid_gas: None,
        name: "Preisblatt „Messstellenbetrieb mit iMS gegenüber dem NB\" (Änderung)",
        anchor: Anchor::Inkrafttreten,
        shape: VorlaufShape::LatestWerktageBefore(20),
        source: "WiM Strom Teil 1 Kap. 5.2 Nr. 1 — spätester ÜT ist der 20. WT vor \
                 Inkrafttreten des geänderten Preisblatts",
    },
    VorlaufObligation {
        key: "wim.rechnung-dienstleistungen",
        pid: Some(31_003),
        pid_gas: Some(31_003),
        name: "Rechnung über Dienstleistungen im Messwesen",
        anchor: Anchor::Leistungsende,
        shape: VorlaufShape::LatestWerktageAfter(20),
        source: "WiM Strom Teil 1 Kap. 3.7.2 Nr. 1, S. 80–81 — spätester ÜT ist der 20. WT nach \
                 Beendigung der Leistung; bei Gerätekauf auch AWH WiM Gas 2.0 Kap. 4.7.2 Nr. 3, S. 69",
    },
    VorlaufObligation {
        key: "wim.antwort-rechnung",
        pid: Some(33_001),
        pid_gas: Some(33_001),
        name: "Antwort auf eine WiM-Rechnung (REMADV)",
        anchor: Anchor::Zahlungsziel,
        shape: VorlaufShape::LatestWerktageBefore(0),
        source: "WiM Strom Teil 1 Kap. 3.6.3.8.2 Nr. 2/4 und Kap. 3.7.2 Nr. 2/4 — spätester \
                 ÜT ist zum Zahlungsziel in der Rechnung",
    },
    VorlaufObligation {
        key: "wim.antwort-rechnung-ims-nb",
        pid: Some(33_001),
        pid_gas: None,
        name: "Antwort des NB auf die iMS-Rechnung (REMADV)",
        anchor: Anchor::Zahlungsziel,
        shape: VorlaufShape::LatestWerktageBefore(ANTWORT_IMS_RECHNUNG_NB_WT),
        source: "WiM Strom Teil 1 Kap. 6.2 Nr. 2 — spätester ÜT ist der 4. WT vor dem \
                 Zahlungsziel in der Rechnung",
    },
    VorlaufObligation {
        key: "wim.antwort-rechnung-esa",
        pid: Some(33_001),
        pid_gas: None,
        name: "Antwort des ESA auf die Rechnung einer für ihn erbrachten Leistung (REMADV)",
        anchor: Anchor::Zahlungsziel,
        shape: VorlaufShape::LatestWerktageBefore(ANTWORT_ESA_RECHNUNG_WT),
        source: "WiM Strom Teil 2 Kap. 4.5.2 Nr. 2 — spätester ÜT ist der 4. WT vor dem \
                 Zahlungsziel in der Rechnung",
    },
    VorlaufObligation {
        key: "wim.mitteilung-rechnung-korrekt",
        pid: Some(29_001),
        pid_gas: None,
        name: "Mitteilung, dass die ursprüngliche Rechnung korrekt war (COMDIS)",
        anchor: Anchor::Zahlungsziel,
        shape: VorlaufShape::LatestWerktageBefore(MITTEILUNG_RECHNUNG_KORREKT_WT),
        source: "WiM Strom Teil 1 Kap. 6.2 Nr. 3 — spätester ÜT ist der 2. WT vor dem \
                 Zahlungsziel in der Rechnung",
    },
    VorlaufObligation {
        key: "gpke.sperrauftrag",
        pid: Some(17_115),
        pid_gas: None,
        name: "Sperrauftrag (nicht termingebunden)",
        anchor: Anchor::Sperrtermin,
        shape: VorlaufShape::LatestWerktageBefore(SPERRAUFTRAG_VORLAUF_WT),
        source: "BK6-24-174 GPKE Teil 2 Kap. 3.5.1.2 SD Unterbrechung der Anschlussnutzung \
                 Nr. 1 — „Auftrag ist nicht termingebunden: Unverzüglich, jedoch spätester \
                 ÜT ist der 6. WT vor dem frühestmöglichen Sperrtermin\"; Gas: BDEW-AWH \
                 Sperrprozesse Gas V1.0 Kap. 3.2.2 Nr. 1 (S. 8)",
    },
    VorlaufObligation {
        key: "gpke.sperrauftrag.termingebunden",
        pid: Some(17_115),
        pid_gas: None,
        name: "Sperrauftrag (termingebunden)",
        anchor: Anchor::Sperrtermin,
        shape: VorlaufShape::LatestWerktageBefore(SPERRAUFTRAG_TERMINGEBUNDEN_VORLAUF_WT),
        source: "BK6-24-174 GPKE Teil 2 Kap. 3.5.1.2 Nr. 1 — „Auftrag ist termingebunden \
                 (z.B. der Gerichtsvollzieher gibt den Sperrtermin (Datum, Uhrzeit, Ort) \
                 vor): … spätester ÜT ist der 12. WT vor dem Sperrtermin\"; Gas: BDEW-AWH \
                 Sperrprozesse Gas V1.0 Kap. 3.2.2 Nr. 1 (S. 8)",
    },
    VorlaufObligation {
        key: "gpke.sperrung.anfrage-msb",
        pid: Some(17_116),
        pid_gas: None,
        name: "Anfrage Sperrung an den MSB",
        anchor: Anchor::Sperrtermin,
        shape: VorlaufShape::LatestWerktageBefore(SPERRUNG_MSB_ANFRAGE_WT),
        source: "BK6-24-174 GPKE Teil 2 Kap. 3.5.1.2 Nr. 3 — „Unverzüglich, jedoch spätester \
                 ÜT ist der 3. WT vor dem Sperrtermin\"; owed nur „sofern keine generelle \
                 Zustimmung des MSB … erteilt wurde\". Nr. 2 obliges the NB to set the \
                 Sperrtermin so that this and the MSB\u{2019}s 3-WT answer still fit. Gas: BDEW-AWH \
                 Sperrprozesse Gas V1.0 Kap. 3.2.2 Nr. 2 and 3 (S. 9–10)",
    },
];

/// Look up a Vorlauffrist by its slug.
#[must_use]
pub fn vorlauf(key: &str) -> Option<&'static VorlaufObligation> {
    WIM.iter().find(|o| o.key == key)
}

/// The Mindestvorlaufzeit an Anmeldung MSB must respect.
///
/// The two windows are **not** interchangeable: an ordinary MSB-Wechsel needs
/// 15 Werktage, the erstmalige Einrichtung des Messstellenbetriebes 7. Picking
/// the ordinary one for a Neuanlage rejects a valid Anmeldung eight Werktage
/// early; picking the short one for a Wechsel confirms a date the NB cannot
/// honour, because the Realisierungskorridor around it no longer fits.
///
/// The catalogue and this selector share their rule constants.
#[must_use]
pub const fn anmeldung_vorlauf(erstmalige_einrichtung: bool) -> VorlaufShape {
    if erstmalige_einrichtung {
        FIRST_SETUP_MSB_ANMELDUNG
    } else {
        STANDARD_MSB_ANMELDUNG
    }
}

/// The Realisierungskorridor around a confirmed Zuordnungstermin, as a closed
/// date range.
///
/// Returns `None` if either end lies outside the calendar.
#[must_use]
pub fn realisierungskorridor(
    bestaetigter_termin: Date,
    cal: HolidayCalendar,
) -> Option<std::ops::RangeInclusive<Date>> {
    Some(
        crate::checked_sub_werktage(bestaetigter_termin, REALISIERUNGSKORRIDOR_WT, cal)?
            ..=crate::checked_add_werktage(bestaetigter_termin, REALISIERUNGSKORRIDOR_WT, cal)?,
    )
}

/// The latest clock time on the letzter Werktag vor dem Zuordnungsbeginn at
/// which the NB's Ankündigung der Zuordnung des E/G zur Marktlokation (UTILMD
/// 55013) may arrive — GPKE Teil 2 Kap. 2.3.2.2 Nr. 1 Frist I. (S. 35).
pub const EOG_ANKUENDIGUNG_SPAETESTENS: time::Time = time::macros::time!(13:00);

/// Whether the NB's Ankündigung der Zuordnung des E/G zur Marktlokation
/// (UTILMD 55013), received at `uez`, kept its Frist — `E_0615` Prüfschritt 30
/// „Wurden die Fristen zur Anmeldung eingehalten?" (EBD 4.3 Kap. 6.7.1, S. 89).
///
/// GPKE Teil 2 Kap. 2.3.2.2 Nr. 1 (S. 35 f.) states two Fristen, chosen by the
/// Zuordnungsbeginn:
///
/// - **I.** „sofern der Zuordnungsbeginn des E/G in der Zukunft liegt, gilt:
///   Frühester ÜZ ist 00:00 Uhr und spätester 13:00 Uhr des letzten WT vor dem
///   Zuordnungsbeginn des E/G" — a window on one day, decided here.
/// - **II.** „sofern der Zuordnungsbeginn des E/G nicht in der Zukunft liegt,
///   gilt: Unverzüglich" — measured from when the Zuordnungsgrund arose, which
///   no message carries, so `None`.
///
/// The Zuordnungsbeginn is the start of its day in gesetzlicher deutscher
/// Zeit; „in der Zukunft" compares the instant of receipt against it.
///
/// Returns `None` if the preceding Werktag is outside the calendar.
#[must_use]
pub fn eog_ankuendigung_fristgerecht(
    uez: time::OffsetDateTime,
    zuordnungsbeginn: Date,
    cal: HolidayCalendar,
) -> Option<bool> {
    let local = crate::checked_in_berlin(uez)?;
    if local.date() >= zuordnungsbeginn {
        return None;
    }
    let spaetestens = eog_ankuendigung_spaetestens(zuordnungsbeginn, cal)?;
    let letzter_wt = crate::checked_in_berlin(spaetestens)?.date();
    Some(local.date() == letzter_wt && uez <= spaetestens)
}

/// The spätester ÜZ of the NB's Ankündigung der Zuordnung des E/G zur
/// Marktlokation (UTILMD 55013) for a Zuordnungsbeginn that lies in the
/// future, in UTC: „spätester 13:00 Uhr des letzten WT vor dem
/// Zuordnungsbeginn des E/G" (GPKE Teil 2 Kap. 2.3.2.2 Nr. 1 Frist I., S. 35).
///
/// It answers for Frist I. alone. Whether the Zuordnungsbeginn still lies in
/// the future is the caller's comparison against its own clock; where it does
/// not, Frist II. („Unverzüglich", S. 36) applies and names no instant.
///
/// Returns `None` if the preceding Werktag is outside the calendar.
#[must_use]
pub fn eog_ankuendigung_spaetestens(
    zuordnungsbeginn: Date,
    cal: HolidayCalendar,
) -> Option<time::OffsetDateTime> {
    let letzter_wt = crate::checked_sub_werktage(zuordnungsbeginn, 1, cal)?;
    Some(crate::berlin_at(letzter_wt, EOG_ANKUENDIGUNG_SPAETESTENS).to_offset(time::UtcOffset::UTC))
}

// ── Widerrufsfrist (§§ 355, 356 BGB) ─────────────────────────────────────────

/// § 355 Abs. 2 Satz 1 BGB: „Die Widerrufsfrist beträgt 14 Tage."
pub const WIDERRUFSFRIST_TAGE: i64 = 14;

/// § 356 Abs. 4 Satz 1 BGB: „Das Widerrufsrecht erlischt spätestens zwölf
/// Monate und 14 Tage nach dem in Absatz 2 oder § 355 Absatz 2 Satz 2
/// genannten Zeitpunkt." — the months.
pub const WIDERRUF_ERLOESCHEN_MONATE: u32 = 12;

/// § 356 Abs. 4 Satz 1 BGB — the days after [`WIDERRUF_ERLOESCHEN_MONATE`].
pub const WIDERRUF_ERLOESCHEN_TAGE: i64 = 14;

/// A consumer's Widerrufsfrist for a Fernabsatz contract on the supply of Strom
/// or Gas, as [`widerrufsfrist`] decides it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Widerrufsfrist {
    /// The day the fourteen days start from — the later of the
    /// Vertragsschluss and the Belehrung. `None` while no Belehrung is proven:
    /// § 356 Abs. 3 Satz 1 BGB keeps the Frist from starting, and only the
    /// [`Self::erloeschen`] cap runs.
    pub beginn: Option<Date>,
    /// The last day a Widerruf may be sent (§ 355 Abs. 1 Satz 5 BGB: the
    /// sending decides), to its end in gesetzlicher deutscher Zeit.
    pub ende: Date,
    /// The last day before the right is extinguished whatever the Belehrung
    /// (§ 356 Abs. 4 Satz 1 BGB).
    pub erloeschen: Date,
}

impl Widerrufsfrist {
    /// Whether a Widerruf sent on `abgesendet` (a Berlin date) is in time.
    #[must_use]
    pub fn rechtzeitig(&self, abgesendet: Date) -> bool {
        abgesendet <= self.ende
    }
}

/// The Widerrufsfrist of a consumer's contract on the supply of Strom or Gas.
///
/// - **Start**: the Vertragsschluss — § 356 Abs. 2 Nr. 2 BGB names it for „die
///   nicht in einem begrenzten Volumen oder in einer bestimmten Menge
///   angebotene Lieferung von Wasser, Gas oder Strom", so the Lieferbeginn
///   plays no part and is not an argument. Never before the Belehrung: „Die
///   Widerrufsfrist beginnt nicht, bevor der Unternehmer den Verbraucher
///   entsprechend den Anforderungen des Artikels 246a § 1 Absatz 2 Satz 1
///   Nummer 1 … unterrichtet hat." (§ 356 Abs. 3 Satz 1 BGB). `belehrung` is
///   the day that Unterrichtung is proven; `None` when it is not (yet).
/// - **End**: 14 days (§ 355 Abs. 2 Satz 1); the start day is not counted
///   (§ 187 Abs. 1 BGB) and the Frist ends with the expiry of the last day
///   (§ 188 Abs. 1). A last day that is a Saturday, Sunday or holiday moves to
///   the next Werktag (§ 193 BGB).
/// - **Cap**: twelve months and 14 days after the Vertragsschluss (§ 356
///   Abs. 4 Satz 1) — the months by § 188 Abs. 2/3, clamped to the month's end
///   — and § 193 on its last day. The end never runs past it.
///
/// § 193 BGB names the holidays „am Erklärungs- oder Leistungsort", which mako
/// does not hold. `cal` is the union of every Land's holidays (with 24.12. and
/// 31.12.), so the end only ever moves later than the consumer's own Land
/// would move it: no Widerruf that is timely where it was declared is refused.
///
/// # Panics
///
/// Only if date arithmetic overflows the Gregorian calendar.
#[must_use]
pub fn widerrufsfrist(
    vertragsschluss: Date,
    belehrung: Option<Date>,
    cal: HolidayCalendar,
) -> Widerrufsfrist {
    checked_widerrufsfrist(vertragsschluss, belehrung, cal)
        .expect("Widerrufsfrist exceeds the calendar")
}

/// The same [`widerrufsfrist`] when its statutory cap fits in the calendar.
#[must_use]
pub fn checked_widerrufsfrist(
    vertragsschluss: Date,
    belehrung: Option<Date>,
    cal: HolidayCalendar,
) -> Option<Widerrufsfrist> {
    let cap = crate::checked_shift_months(vertragsschluss, i64::from(WIDERRUF_ERLOESCHEN_MONATE))?
        .checked_add(time::Duration::days(WIDERRUF_ERLOESCHEN_TAGE))?;
    let erloeschen = crate::checked_next_werktag(cap, cal)?;
    let beginn = belehrung.map(|d| vertragsschluss.max(d));
    let ende = match beginn {
        Some(start) if (erloeschen - start).whole_days() > WIDERRUFSFRIST_TAGE => {
            crate::checked_next_werktag(
                start.checked_add(time::Duration::days(WIDERRUFSFRIST_TAGE))?,
                cal,
            )?
        }
        _ => erloeschen,
    };
    Some(Widerrufsfrist {
        beginn,
        ende,
        erloeschen,
    })
}

// ── § 40c EnWG — when an invoice is owed, and its credit paid out ────────────
//
// When an energy invoice is owed to the customer, and when its credit is due.
//
// § 40c Abs. 2 EnWG: „Energielieferanten sind verpflichtet, dem Letztverbraucher
// die Rechnung spätestens sechs Wochen nach Beendigung des abzurechnenden
// Zeitraums und eine Abschlussrechnung spätestens sechs Wochen nach Beendigung
// des Lieferverhältnisses zur Verfügung zu stellen. Erfolgt eine Abrechnung nach
// § 40b Absatz 1 monatlich, beträgt die Frist für diese Abrechnung drei Wochen."
//
// § 40c Abs. 3 EnWG: „Ergibt sich aus der Abrechnung ein Guthaben für den
// Letztverbraucher, ist dieses von dem Energielieferanten vollständig mit der
// nächsten Abschlagszahlung zu verrechnen oder binnen zwei Wochen auszuzahlen.
// Guthaben, die aus einer Abschlussrechnung folgen, sind binnen zwei Wochen
// auszuzahlen."
//
// Both are German calendar dates: the input is the last day of the billed
// period or of supply, and the answer is the last day the duty is met on.

/// Which § 40c Abs. 2 EnWG deadline a billing period falls under.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Abrechnungsart {
    /// An Abrechnung in the cadence the Lieferant chose or the customer asked
    /// for — six weeks after the end of the billed period (Satz 1).
    Turnus,
    /// A monthly Abrechnung under § 40b Abs. 1 — three weeks (Satz 2). It
    /// follows the agreed cadence, never the length of one period.
    Monatlich,
    /// The Abschlussrechnung (Schlussrechnung) — six weeks after the end of the
    /// Lieferverhältnis (Satz 1), whatever the cadence was.
    Schlussrechnung,
}

impl Abrechnungsart {
    /// The kind for a contract's § 40b cadence (`MONATLICH`, `JAEHRLICH`, …)
    /// and whether the invoice closes the supply.
    #[must_use]
    pub fn aus_zyklus(zyklus: &str, schlussrechnung: bool) -> Self {
        if schlussrechnung {
            Self::Schlussrechnung
        } else if zyklus.eq_ignore_ascii_case("MONATLICH") {
            Self::Monatlich
        } else {
            Self::Turnus
        }
    }

    /// Weeks between the anchor day and the deadline.
    #[must_use]
    pub const fn wochen(self) -> i64 {
        match self {
            Self::Monatlich => 3,
            Self::Turnus | Self::Schlussrechnung => 6,
        }
    }

    /// The provision the deadline rests on.
    #[must_use]
    pub const fn rechtsgrundlage(self) -> &'static str {
        match self {
            Self::Monatlich => "§ 40c Abs. 2 Satz 2 EnWG",
            Self::Turnus | Self::Schlussrechnung => "§ 40c Abs. 2 Satz 1 EnWG",
        }
    }
}

/// The last day an invoice for a period may reach the customer.
///
/// `letzter_tag` is the last day of the billed period — for a
/// [`Abrechnungsart::Schlussrechnung`] the last day of supply (`lieferende`).
#[must_use]
pub fn abrechnung_faellig(letzter_tag: Date, art: Abrechnungsart) -> Date {
    letzter_tag.saturating_add(time::Duration::weeks(art.wochen()))
}

/// The last day a credit from an invoice issued on `rechnungsdatum` may be paid
/// out (§ 40c Abs. 3 EnWG, two weeks). The statute names no anchor for „binnen
/// zwei Wochen"; mako counts them from the Rechnungsdatum, the earliest reading,
/// so a payout is never reported on time that a later anchor would excuse. From a Schlussrechnung it must be paid
/// out by then; otherwise offsetting it in full against the next Abschlag
/// discharges the duty as well.
#[must_use]
pub fn guthaben_faellig(rechnungsdatum: Date) -> Date {
    rechnungsdatum.saturating_add(time::Duration::weeks(2))
}

#[cfg(test)]
mod widerrufsfrist_tests {
    use super::*;
    use time::macros::date;

    const CAL: HolidayCalendar = HolidayCalendar::BdewMaKo;

    /// § 356 Abs. 2 Nr. 2 BGB: the start is the Vertragsschluss; the
    /// Lieferbeginn is not even an input. Mon 02.11.2026 + 14 = Mon 16.11.
    #[test]
    fn starts_at_vertragsschluss_not_lieferbeginn() {
        let f = widerrufsfrist(date!(2026 - 11 - 02), Some(date!(2026 - 11 - 02)), CAL);
        assert_eq!(f.beginn, Some(date!(2026 - 11 - 02)));
        assert_eq!(f.ende, date!(2026 - 11 - 16));
    }

    /// § 356 Abs. 3 Satz 1 BGB: a Belehrung after the Vertragsschluss moves
    /// the start to it.
    #[test]
    fn belehrung_after_conclusion_moves_the_start() {
        let f = widerrufsfrist(date!(2026 - 11 - 02), Some(date!(2026 - 11 - 10)), CAL);
        assert_eq!(f.beginn, Some(date!(2026 - 11 - 10)));
        assert_eq!(f.ende, date!(2026 - 11 - 24));
    }

    /// § 356 Abs. 3 Satz 1 BGB says „nicht, bevor": a Belehrung shown on the
    /// order page before the click does not start the Frist before the
    /// Vertragsschluss.
    #[test]
    fn a_belehrung_before_conclusion_starts_at_conclusion() {
        let f = widerrufsfrist(date!(2026 - 11 - 02), Some(date!(2026 - 10 - 30)), CAL);
        assert_eq!(f.beginn, Some(date!(2026 - 11 - 02)));
        assert_eq!(f.ende, date!(2026 - 11 - 16));
    }

    /// § 356 Abs. 4 Satz 1 BGB with § 188 Abs. 2: 02.11.2026 + 12 Monate =
    /// 02.11.2027, + 14 Tage = Tue 16.11.2027.
    #[test]
    fn extinguishes_twelve_months_and_fourteen_days_after_conclusion() {
        let f = widerrufsfrist(date!(2026 - 11 - 02), Some(date!(2026 - 11 - 02)), CAL);
        assert_eq!(f.erloeschen, date!(2027 - 11 - 16));
    }

    /// § 356 Abs. 4 Satz 1 BGB: a Belehrung given so late that its fourteen
    /// days run past the cap ends at the cap, measured from the
    /// Vertragsschluss and not from the Belehrung.
    #[test]
    fn a_late_belehrung_never_runs_past_the_cap() {
        let f = widerrufsfrist(date!(2026 - 11 - 02), Some(date!(2027 - 11 - 10)), CAL);
        assert_eq!(f.ende, date!(2027 - 11 - 16));
        assert_eq!(f.ende, f.erloeschen);
    }

    /// § 193 BGB: Sun 15.11.2026 + 14 = Sun 29.11. → Mon 30.11.
    #[test]
    fn a_sunday_end_moves_to_monday() {
        let f = widerrufsfrist(date!(2026 - 11 - 15), Some(date!(2026 - 11 - 15)), CAL);
        assert_eq!(f.ende, date!(2026 - 11 - 30));
    }

    /// § 193 BGB names „Sonnabend" too: Sat 14.11.2026 + 14 = Sat 28.11. →
    /// Mon 30.11.
    #[test]
    fn a_saturday_end_moves_to_monday() {
        let f = widerrufsfrist(date!(2026 - 11 - 14), Some(date!(2026 - 11 - 14)), CAL);
        assert_eq!(f.ende, date!(2026 - 11 - 30));
    }

    /// § 193 BGB on the union calendar: Buß- und Bettag (Wed 18.11.2026) is a
    /// holiday in Sachsen alone, and still moves the end to Thu 19.11.
    #[test]
    fn a_holiday_of_any_land_moves_the_end() {
        let f = widerrufsfrist(date!(2026 - 11 - 04), Some(date!(2026 - 11 - 04)), CAL);
        assert_eq!(f.ende, date!(2026 - 11 - 19));
    }

    /// § 193 BGB across Christmas: Fri 11.12.2026 + 14 = Fri 25.12. → 26.12.
    /// holiday, 27.12. Sunday → Mon 28.12.
    #[test]
    fn a_christmas_end_moves_past_both_holidays_and_the_weekend() {
        let f = widerrufsfrist(date!(2026 - 12 - 11), Some(date!(2026 - 12 - 11)), CAL);
        assert_eq!(f.ende, date!(2026 - 12 - 28));
    }

    /// § 188 Abs. 3 BGB: twelve months from 29.02.2028 have no 29th, so the
    /// months end on 28.02.2029, and the 14 days end on Wed 14.03.2029.
    #[test]
    fn a_conclusion_on_the_29th_of_february_caps_at_the_month_end() {
        let f = widerrufsfrist(date!(2028 - 02 - 29), None, CAL);
        assert_eq!(f.erloeschen, date!(2029 - 03 - 14));
    }

    /// § 356 Abs. 3 Satz 1 BGB: without a proven Belehrung the fourteen days
    /// have not started, and only the § 356 Abs. 4 cap runs.
    #[test]
    fn without_a_belehrung_only_the_cap_runs() {
        let f = widerrufsfrist(date!(2026 - 11 - 02), None, CAL);
        assert_eq!(f.beginn, None);
        assert_eq!(f.ende, date!(2027 - 11 - 16));
        assert!(f.rechtzeitig(date!(2027 - 06 - 01)));
    }

    /// § 355 Abs. 1 Satz 5 BGB: sending on the last day is in time, the day
    /// after is not.
    #[test]
    fn the_last_day_is_in_time_and_the_next_is_not() {
        let f = widerrufsfrist(date!(2026 - 11 - 15), Some(date!(2026 - 11 - 15)), CAL);
        assert!(f.rechtzeitig(date!(2026 - 11 - 30)));
        assert!(!f.rechtzeitig(date!(2026 - 12 - 01)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::Month;

    #[test]
    fn christmas_meter_removal_has_three_distinct_cutoffs() {
        let removal = time::macros::date!(2026 - 12 - 18);
        for (key, latest) in [
            (
                "wim.meter-removal-notice",
                time::macros::date!(2026 - 12 - 23),
            ),
            (
                "wim.meter-removal-reading-strom",
                time::macros::date!(2027 - 01 - 12),
            ),
            (
                "wim.meter-removal-reading-gas",
                time::macros::date!(2027 - 01 - 04),
            ),
        ] {
            let rule = vorlauf(key).unwrap();
            assert_eq!(rule.anchor, Anchor::Geräteausbau);
            assert_eq!(rule.shape.check(latest, removal, CAL), VorlaufVerdict::Ok);
            assert!(
                matches!(rule.shape.check(latest.next_day().unwrap(), removal, CAL),
                VorlaufVerdict::ReportOverdue { latest_uet, .. } if latest_uet == latest)
            );
        }
    }

    /// GPKE Teil 2 Kap. 2.3.2.2 Nr. 1: a Zuordnungsbeginn in the future takes
    /// the window 00:00–13:00 Uhr of the letzter WT before it; one not in the
    /// future is „unverzüglich", which no message lets anyone measure.
    #[test]
    fn the_eog_ankuendigung_window_is_the_morning_of_the_last_werktag() {
        use time::macros::datetime;
        // Zuordnungsbeginn Mon 16.11.2026 → letzter WT Fri 13.11.2026 (CET).
        let zb = d(2026, Month::November, 16);
        let ok = |uez| eog_ankuendigung_fristgerecht(uez, zb, CAL);
        assert_eq!(
            ok(datetime!(2026-11-12 22:59:59.999999999 UTC)),
            Some(false)
        );
        assert_eq!(ok(datetime!(2026-11-12 23:00 UTC)), Some(true));
        assert_eq!(
            ok(datetime!(2026-11-13 12:00:00.000000001 UTC)),
            Some(false)
        );
        assert_eq!(
            ok(datetime!(2026-11-15 22:59:59.999999999 UTC)),
            Some(false)
        );
        assert_eq!(ok(datetime!(2026-11-13 08:00 UTC)), Some(true));
        assert_eq!(ok(datetime!(2026-11-13 12:00 UTC)), Some(true), "13:00 MEZ");
        assert_eq!(ok(datetime!(2026-11-13 12:01 UTC)), Some(false));
        assert_eq!(
            ok(datetime!(2026-11-12 22:59 UTC)),
            Some(false),
            "the day before"
        );
        assert_eq!(ok(datetime!(2026-11-13 23:30 UTC)), Some(false), "Saturday");
        assert_eq!(
            ok(datetime!(2026-11-15 23:00 UTC)),
            None,
            "Zuordnungsbeginn reached"
        );
        assert_eq!(ok(datetime!(2026-11-20 09:00 UTC)), None);
    }

    /// GPKE Teil 2 Kap. 2.3.2.2 Nr. 1 Frist I. (S. 35): 13:00 Uhr gesetzlicher
    /// deutscher Zeit on the letzter WT before the Zuordnungsbeginn. Each row
    /// is counted by hand; a Saturday, a Sunday, a Feiertag, the 24.12. and the
    /// 31.12. are no Werktag, and the UTC hour follows the offset of the
    /// Werktag the Frist falls on, not of the Zuordnungsbeginn.
    #[test]
    fn the_latest_eog_ankuendigung_is_13_uhr_on_the_last_werktag_before() {
        use time::macros::datetime;
        for (zuordnungsbeginn, spaetestens, why) in [
            (
                d(2026, Month::November, 2),
                datetime!(2026-10-30 12:00 UTC),
                "Mon after Reformationstag (Sat) and Allerheiligen (Sun) → Fri, MEZ",
            ),
            (
                d(2026, Month::October, 26),
                datetime!(2026-10-23 11:00 UTC),
                "Mon after the change to MEZ on 25.10. → Fri, still MESZ",
            ),
            (
                d(2026, Month::March, 30),
                datetime!(2026-03-27 12:00 UTC),
                "Mon after the change to MESZ on 29.03. → Fri, still MEZ",
            ),
            (
                d(2026, Month::May, 26),
                datetime!(2026-05-22 11:00 UTC),
                "Tue after Pfingstmontag 25.05. → Fri, MESZ",
            ),
            (
                d(2026, Month::November, 12),
                datetime!(2026-11-11 12:00 UTC),
                "Thu → the Wed before it",
            ),
            (
                d(2026, Month::December, 28),
                datetime!(2026-12-23 12:00 UTC),
                "Mon after 24.12., both Weihnachtstage and the weekend → Wed 23.12.",
            ),
            (
                d(2027, Month::January, 1),
                datetime!(2026-12-30 12:00 UTC),
                "Fri 01.01. after the 31.12. → Wed 30.12.",
            ),
        ] {
            assert_eq!(
                eog_ankuendigung_spaetestens(zuordnungsbeginn, CAL),
                Some(spaetestens),
                "{why}"
            );
            // The predicate and the instant are one rule: the instant itself is
            // in time, the next nanosecond is not.
            assert_eq!(
                eog_ankuendigung_fristgerecht(spaetestens, zuordnungsbeginn, CAL),
                Some(true),
                "{why}"
            );
            assert_eq!(
                eog_ankuendigung_fristgerecht(
                    spaetestens + time::Duration::nanoseconds(1),
                    zuordnungsbeginn,
                    CAL
                ),
                Some(false),
                "{why}"
            );
        }
        assert_eq!(eog_ankuendigung_spaetestens(Date::MIN, CAL), None);
    }

    /// A recovery is the first *calendar* date satisfying the original predicate.
    #[test]
    fn exact_retry_dates_and_their_predecessors() {
        use VorlaufShape::*;
        use time::macros::date;
        let friday = date!(2026 - 11 - 13);
        let saturday = date!(2026 - 11 - 14);
        let mixed = |monate, werktage| LatestMonateUndWerktageBefore { monate, werktage };
        for (shape, sent, earliest) in [
            (
                LatestMonateBefore(1),
                date!(2026 - 01 - 30),
                date!(2026 - 03 - 01),
            ),
            (
                LatestMonateBefore(1),
                date!(2026 - 01 - 31),
                date!(2026 - 03 - 01),
            ),
            (
                LatestMonateBefore(1),
                date!(2026 - 12 - 31),
                date!(2027 - 01 - 31),
            ),
            (
                LatestMonateBefore(1),
                date!(2028 - 01 - 30),
                date!(2028 - 03 - 01),
            ),
            (
                LatestMonateBefore(1),
                date!(2028 - 01 - 31),
                date!(2028 - 03 - 01),
            ),
            (
                LatestMonateBefore(3),
                date!(2026 - 08 - 31),
                date!(2026 - 12 - 01),
            ),
            (mixed(3, 3), date!(2026 - 02 - 25), date!(2026 - 05 - 28)),
            (mixed(3, 3), date!(2026 - 02 - 26), date!(2026 - 06 - 03)),
            (LatestWerktageBefore(1), friday, saturday),
            (LatestWerktageBefore(1), saturday, date!(2026 - 11 - 17)),
            (
                LatestWerktageBefore(1),
                date!(2026 - 12 - 24),
                date!(2026 - 12 - 29),
            ),
            (LatestWerktageBefore(0), saturday, saturday),
            (LatestMonateBefore(0), saturday, saturday),
            (mixed(0, 1), saturday, date!(2026 - 11 - 17)),
            (mixed(1, 0), date!(2026 - 01 - 31), date!(2026 - 03 - 01)),
            (mixed(0, 0), saturday, saturday),
            (
                TagVorDemLetztenWerktagVor,
                date!(2026 - 11 - 09),
                date!(2026 - 11 - 11),
            ),
            (TagVorDemLetztenWerktagVor, saturday, date!(2026 - 11 - 17)),
            (EarliestWerktageAfter(1), saturday, date!(2026 - 11 - 16)),
            (EarliestWerktageAfter(4), date!(2026 - 11 - 09), friday),
            (EarliestWerktageAfter(0), saturday, saturday),
            (
                WindowWerktageBefore {
                    earliest: 8,
                    latest: 5,
                },
                saturday,
                date!(2026 - 11 - 24),
            ),
            (
                WindowWerktageBefore {
                    earliest: 1,
                    latest: 1,
                },
                friday,
                saturday,
            ),
            (
                WindowWerktageBefore {
                    earliest: 0,
                    latest: 0,
                },
                saturday,
                saturday,
            ),
        ] {
            let previous = earliest.previous_day().unwrap();
            assert!(
                matches!(shape.check(sent, previous, CAL),
                    VorlaufVerdict::TooLate { earliest_possible, .. } if earliest_possible == earliest
                ),
                "{shape:?}: sent {sent}, previous {previous}"
            );
            assert_eq!(
                shape.check(sent, earliest, CAL),
                VorlaufVerdict::Ok,
                "{shape:?}"
            );
        }
    }

    #[test]
    fn windows_and_fixed_anchors_distinguish_both_edges_and_empty_ranges() {
        use VorlaufShape::*;
        use VorlaufVerdict::*;
        use time::macros::date;
        let anchor = date!(2026 - 11 - 16);
        let window = WindowWerktageBefore {
            earliest: 8,
            latest: 5,
        };
        assert_eq!(
            window.check(date!(2026 - 11 - 03), anchor, CAL),
            TooEarly { excess_wt: 1 }
        );
        for sent in [date!(2026 - 11 - 04), date!(2026 - 11 - 09)] {
            assert_eq!(window.check(sent, anchor, CAL), Ok);
        }
        assert!(matches!(
            window.check(date!(2026 - 11 - 10), anchor, CAL),
            TooLate { .. }
        ));
        let single = WindowWerktageBefore {
            earliest: 1,
            latest: 1,
        };
        for anchor in [
            date!(2026 - 11 - 09),
            date!(2026 - 11 - 16),
            date!(2026 - 11 - 24),
        ] {
            assert_eq!(
                single.check(date!(2026 - 11 - 14), anchor, CAL),
                Unavailable(VorlaufUnavailable::NoCandidate)
            );
        }
        assert_eq!(
            single.check(date!(2026 - 11 - 13), date!(2026 - 11 - 16), CAL),
            Ok
        );
        assert!(matches!(
            single.check(date!(2026 - 11 - 13), date!(2026 - 11 - 17), CAL),
            TooEarly { .. }
        ));
        let june = date!(2026 - 06 - 01);
        for (shape, cutoff) in [
            (LatestMonateBefore(3), date!(2026 - 03 - 01)),
            (
                LatestMonateUndWerktageBefore {
                    monate: 3,
                    werktage: 3,
                },
                date!(2026 - 02 - 25),
            ),
        ] {
            assert_eq!(shape.check(cutoff, june, CAL), Ok);
            assert!(matches!(
                shape.check(cutoff.next_day().unwrap(), june, CAL),
                TooLate { .. }
            ));
        }
        let anchor = date!(2026 - 11 - 10);
        let opens = date!(2026 - 11 - 09);
        let closes = date!(2026 - 11 - 11);
        for requested in [opens, closes] {
            assert_eq!(Korridor(1).check(requested, anchor, CAL), Ok);
        }
        for requested in [date!(2026 - 11 - 08), date!(2026 - 11 - 12)] {
            assert_eq!(
                Korridor(1).check(requested, anchor, CAL),
                OutsideCorridor { opens, closes }
            );
        }
        assert_eq!(
            LatestWerktageAfter(3).check(date!(2026 - 11 - 12), opens, CAL),
            Ok
        );
        assert_eq!(
            LatestWerktageAfter(3).check(date!(2026 - 11 - 13), opens, CAL),
            ReportOverdue {
                latest_uet: date!(2026 - 11 - 12),
                overdue_wt: 1
            }
        );
        assert_eq!(
            LatestWerktageAfter(0).check(date!(2026 - 11 - 14), date!(2026 - 11 - 13), CAL),
            ReportOverdue {
                latest_uet: date!(2026 - 11 - 13),
                overdue_wt: 0
            }
        );
        assert_eq!(Korridor(0).check(anchor, anchor, CAL), Ok);
        assert_eq!(
            Korridor(0).check(closes, anchor, CAL),
            OutsideCorridor {
                opens: anchor,
                closes: anchor
            }
        );
    }

    #[test]
    fn invoice_cutoffs_admit_the_boundary_and_refuse_the_following_calendar_day() {
        use RechnungEmpfaenger::{Esa, LieferantOderMsb, Netzbetreiber};
        use time::macros::date;
        let ziel = date!(2026 - 06 - 19);
        let check = |key, cutoff, expected| {
            let shape = vorlauf(key).expect("catalogued invoice window").shape;
            assert_eq!(cutoff, expected);
            assert!(shape.check(cutoff, ziel, CAL).is_ok());
            assert!(!shape.check(cutoff.next_day().unwrap(), ziel, CAL).is_ok());
        };
        for (pid, party, key, cutoff) in [
            (
                31_009,
                Netzbetreiber,
                "wim.antwort-rechnung-ims-nb",
                date!(2026 - 06 - 15),
            ),
            (
                31_009,
                Esa,
                "wim.antwort-rechnung-esa",
                date!(2026 - 06 - 15),
            ),
            (31_009, LieferantOderMsb, "wim.antwort-rechnung", ziel),
            (31_003, Netzbetreiber, "wim.antwort-rechnung", ziel),
            (31_003, Esa, "wim.antwort-rechnung", ziel),
            (31_003, LieferantOderMsb, "wim.antwort-rechnung", ziel),
            (u32::MAX, Esa, "wim.antwort-rechnung", ziel),
        ] {
            check(
                key,
                rechnung_antwort_spaetester_uet(pid, party, ziel, CAL).unwrap(),
                cutoff,
            );
        }
        check(
            "wim.mitteilung-rechnung-korrekt",
            esa_comdis_spaetester_uet(ziel, CAL).unwrap(),
            date!(2026 - 06 - 17),
        );
        check(
            "wim.antwort-rechnung",
            esa_zweite_antwort_spaetester_uet(ziel),
            ziel,
        );
    }

    #[test]
    fn public_helpers_keep_their_dates_at_the_calendar_limits() {
        use time::macros::date;
        assert_eq!(
            eog_ankuendigung_fristgerecht(time::OffsetDateTime::UNIX_EPOCH, Date::MIN, CAL),
            None
        );
        assert_eq!(
            eog_ankuendigung_fristgerecht(
                time::PrimitiveDateTime::MAX.assume_utc(),
                Date::MAX,
                CAL
            ),
            None
        );
        assert_eq!(
            fruehester_lieferbeginn(crate::Sparte::Gas, false, Date::MAX, CAL),
            Some(Date::MAX)
        );
        for wechsel in [false, true] {
            assert_eq!(
                fruehester_lieferbeginn(crate::Sparte::Strom, wechsel, date!(2026 - 11 - 14), CAL),
                Some(date!(2026 - 11 - 17))
            );
        }
        for recipient in [
            RechnungEmpfaenger::Netzbetreiber,
            RechnungEmpfaenger::Esa,
            RechnungEmpfaenger::LieferantOderMsb,
        ] {
            for pid in [31_003, u32::MAX] {
                assert_eq!(
                    rechnung_antwort_spaetester_uet(pid, recipient, Date::MIN, CAL),
                    Some(Date::MIN)
                );
            }
        }
        assert_eq!(realisierungskorridor(Date::MIN, CAL), None);
        assert_eq!(
            fruehester_termin_nach_tag_vor_dem_letzten_werktag(Date::MAX, CAL),
            None
        );
        // Passing near the upper limit needs no forward calculation.
        let upper = Date::MAX;
        for shape in [
            VorlaufShape::LatestWerktageBefore(1),
            VorlaufShape::LatestMonateBefore(1),
        ] {
            assert_eq!(
                shape.check(
                    upper
                        .replace_day(1)
                        .unwrap()
                        .replace_month(time::Month::January)
                        .unwrap(),
                    upper,
                    CAL
                ),
                VorlaufVerdict::Ok
            );
        }
    }

    #[test]
    fn a_zero_werktag_shortfall_does_not_relax_the_calendar_predicate() {
        use time::macros::date;
        let weekend = date!(2026 - 11 - 14);
        let verdict =
            VorlaufShape::LatestWerktageBefore(1).check(weekend, date!(2026 - 11 - 16), CAL);
        assert_eq!(
            verdict,
            VorlaufVerdict::TooLate {
                shortfall_wt: 0,
                earliest_possible: date!(2026 - 11 - 17)
            }
        );
        assert!(!verdict.is_ok());
    }

    #[test]
    fn every_shape_refuses_unrepresentable_boundaries() {
        use VorlaufShape::*;
        for (shape, sent, anchor) in [
            (LatestWerktageBefore(1), Date::MIN, Date::MIN),
            (
                WindowWerktageBefore {
                    earliest: 2,
                    latest: 1,
                },
                Date::MIN,
                Date::MIN,
            ),
            (LatestWerktageAfter(1), Date::MAX, Date::MAX),
            (EarliestWerktageAfter(1), Date::MAX, Date::MAX),
            (TagVorDemLetztenWerktagVor, Date::MIN, Date::MIN),
            (LatestMonateBefore(1), Date::MIN, Date::MIN),
            (
                LatestMonateUndWerktageBefore {
                    monate: 0,
                    werktage: 1,
                },
                Date::MAX,
                Date::MAX,
            ),
            (Korridor(1), Date::MIN, Date::MIN),
            (Korridor(1), Date::MAX, Date::MAX),
            (LatestWerktageAfter(u32::MAX), Date::MIN, Date::MIN),
        ] {
            assert_eq!(
                shape.check(sent, anchor, CAL),
                VorlaufVerdict::Unavailable(VorlaufUnavailable::DateOutOfRange),
                "{shape:?}"
            );
        }
    }

    #[test]
    fn order_advice_needs_a_representable_widerrufsfrist() {
        use time::macros::date;
        assert!(checked_widerrufsfrist(Date::MAX, Some(Date::MAX), CAL).is_none());
        let contract = date!(2026 - 11 - 09);
        let cap = checked_widerrufsfrist(contract, None, CAL)
            .unwrap()
            .erloeschen;
        let late = checked_widerrufsfrist(contract, Some(Date::MAX), CAL).unwrap();
        assert_eq!(late.ende, cap);
        assert_eq!(late.beginn, Some(Date::MAX));
    }

    #[test]
    fn an_unreachable_window_has_no_retry_date() {
        assert_eq!(
            fruehester_lieferbeginn(crate::Sparte::Strom, true, Date::MAX, CAL),
            None
        );
        assert_eq!(
            fruehester_lieferbeginn(crate::Sparte::Gas, true, Date::MAX, CAL),
            None
        );
        assert_eq!(
            rechnung_antwort_spaetester_uet(
                MSB_RECHNUNG_PID,
                RechnungEmpfaenger::Esa,
                Date::MIN,
                CAL
            ),
            None
        );
        assert_eq!(esa_comdis_spaetester_uet(Date::MIN, CAL), None);
        assert_eq!(realisierungskorridor(Date::MAX, CAL), None);
        let saturday = d(2026, Month::November, 14);
        for (shape, sent, anchor, reason) in [
            (
                VorlaufShape::WindowWerktageBefore {
                    earliest: 1,
                    latest: 1,
                },
                saturday,
                saturday,
                VorlaufUnavailable::NoCandidate,
            ),
            (
                VorlaufShape::WindowWerktageBefore {
                    earliest: 1,
                    latest: 2,
                },
                saturday,
                saturday,
                VorlaufUnavailable::InvalidWindow,
            ),
            (
                VorlaufShape::LatestWerktageBefore(1),
                Date::MAX,
                Date::MAX,
                VorlaufUnavailable::DateOutOfRange,
            ),
            (
                VorlaufShape::LatestMonateBefore(u32::MAX),
                saturday,
                saturday,
                VorlaufUnavailable::DateOutOfRange,
            ),
            (
                VorlaufShape::LatestMonateBefore(3),
                Date::MAX,
                Date::MAX,
                VorlaufUnavailable::DateOutOfRange,
            ),
        ] {
            assert_eq!(
                shape.check(sent, anchor, CAL),
                VorlaufVerdict::Unavailable(reason),
                "{shape:?}"
            );
        }
    }

    #[test]
    fn a_late_report_keeps_its_historical_cutoff() {
        let anchor = d(2025, Month::March, 3);
        let limit = d(2025, Month::March, 6);
        let shape = VorlaufShape::LatestWerktageAfter(3);
        assert_eq!(shape.check(limit, anchor, CAL), VorlaufVerdict::Ok);
        assert_eq!(
            shape.check(d(2025, Month::March, 7), anchor, CAL),
            VorlaufVerdict::ReportOverdue {
                latest_uet: limit,
                overdue_wt: 1
            }
        );
    }

    #[test]
    fn a_suggested_start_date_is_the_first_one_that_passes_the_same_check() {
        let mut sent = d(2023, Month::December, 1);
        let end = d(2025, Month::April, 1);
        while sent < end {
            for shape in [
                VorlaufShape::LatestWerktageBefore(3),
                VorlaufShape::WindowWerktageBefore {
                    earliest: 8,
                    latest: 5,
                },
                VorlaufShape::LatestMonateBefore(3),
                VorlaufShape::LatestMonateUndWerktageBefore {
                    monate: 3,
                    werktage: 3,
                },
            ] {
                let VorlaufVerdict::TooLate {
                    earliest_possible, ..
                } = shape.check(sent, sent, CAL)
                else {
                    panic!("{shape:?} requires notice");
                };
                assert_eq!(
                    shape.check(sent, earliest_possible, CAL),
                    VorlaufVerdict::Ok,
                    "{shape:?} sent {sent}, suggested {earliest_possible}"
                );
                assert!(
                    matches!(
                        shape.check(sent, earliest_possible.previous_day().unwrap(), CAL),
                        VorlaufVerdict::TooLate { .. }
                    ),
                    "{shape:?} sent {sent}, suggested {earliest_possible}"
                );
            }
            sent = sent.next_day().unwrap();
        }
    }

    const CAL: HolidayCalendar = HolidayCalendar::BdewMaKo;

    fn d(y: i32, m: Month, day: u8) -> Date {
        Date::from_calendar_date(y, m, day).expect("valid date")
    }

    /// The date a too-late ÜT is pointed to must itself pass: a Monday ÜT
    /// reaches Wednesday, a Saturday ÜT Tuesday, and the day before is refused.
    #[test]
    fn the_earliest_date_named_after_a_late_uet_passes_the_check() {
        let shape = VorlaufShape::TagVorDemLetztenWerktagVor;
        for (uet, erwartet) in [
            (d(2026, Month::November, 9), d(2026, Month::November, 11)),
            (d(2026, Month::November, 14), d(2026, Month::November, 17)),
            // Fri before the 3. Oktober Saturday → Mon 05.10. is the Werktag.
            (d(2026, Month::October, 2), d(2026, Month::October, 6)),
        ] {
            assert_eq!(
                fruehester_termin_nach_tag_vor_dem_letzten_werktag(uet, CAL),
                Some(erwartet),
                "ÜT {uet}"
            );
            assert!(shape.check(uet, erwartet, CAL).is_ok(), "ÜT {uet}");
            let davor = erwartet.previous_day().expect("valid");
            match shape.check(uet, davor, CAL) {
                VorlaufVerdict::TooLate {
                    earliest_possible, ..
                } => assert_eq!(earliest_possible, erwartet, "ÜT {uet}"),
                other => panic!("ÜT {uet}, {davor}: {other:?}"),
            }
        }
    }

    /// „3 Monate und 3 WT vor" is not „3 Monate vor": the Werktage move the
    /// deadline further back, and over a weekend they move it by five days.
    #[test]
    fn monate_und_werktage_compose_in_that_order() {
        // Umstellung Mon 2026-06-01 → 3 Monate back is Sun 2026-03-01,
        // 3 WT before that is Wed 2026-02-25.
        let umstellung = d(2026, Month::June, 1);
        let shape = VorlaufShape::LatestMonateUndWerktageBefore {
            monate: 3,
            werktage: 3,
        };
        assert!(
            shape
                .check(d(2026, Month::February, 25), umstellung, CAL)
                .is_ok()
        );
        assert!(
            !shape
                .check(d(2026, Month::February, 26), umstellung, CAL)
                .is_ok()
        );
        // The months-only shape would still accept 2026-03-01.
        assert!(
            VorlaufShape::LatestMonateBefore(3)
                .check(d(2026, Month::March, 1), umstellung, CAL)
                .is_ok()
        );
    }

    /// The ESA answers by the **4. WT vor dem Zahlungsziel** (WiM Teil 2
    /// Kap. 4.5.2 Nr. 2), not zum Zahlungsziel like the LF — the same lead the
    /// NB gets. Folding it into the LF arm handed the ESA four Werktage it does
    /// not have.
    #[test]
    fn the_esa_answers_four_werktage_before_the_zahlungsziel() {
        // Zahlungsziel Fri 2026-06-19; 4 WT before is Mon 2026-06-15.
        let ziel = d(2026, Month::June, 19);
        assert_eq!(
            rechnung_antwort_spaetester_uet(MSB_RECHNUNG_PID, RechnungEmpfaenger::Esa, ziel, CAL)
                .unwrap(),
            d(2026, Month::June, 15)
        );
        assert_eq!(
            rechnung_antwort_spaetester_uet(
                MSB_RECHNUNG_PID,
                RechnungEmpfaenger::Netzbetreiber,
                ziel,
                CAL
            )
            .unwrap(),
            rechnung_antwort_spaetester_uet(MSB_RECHNUNG_PID, RechnungEmpfaenger::Esa, ziel, CAL)
                .unwrap(),
            "Teil 1 Kap. 6.2 Nr. 2 and Teil 2 Kap. 4.5.2 Nr. 2 state the same lead"
        );
        assert_ne!(
            rechnung_antwort_spaetester_uet(MSB_RECHNUNG_PID, RechnungEmpfaenger::Esa, ziel, CAL)
                .unwrap(),
            rechnung_antwort_spaetester_uet(
                MSB_RECHNUNG_PID,
                RechnungEmpfaenger::LieferantOderMsb,
                ziel,
                CAL
            )
            .unwrap(),
        );
    }

    /// The rest of the UC 4.5 round trip: the MSB's COMDIS is due by the 2. WT
    /// before the Zahlungsziel (Nr. 3) and the ESA's answer to it *zum*
    /// Zahlungsziel (Nr. 4) — three different windows on one invoice.
    #[test]
    fn the_esa_billing_round_trip_has_three_windows() {
        let ziel = d(2026, Month::June, 19);
        assert_eq!(
            esa_comdis_spaetester_uet(ziel, CAL).unwrap(),
            d(2026, Month::June, 17)
        );
        assert_eq!(esa_zweite_antwort_spaetester_uet(ziel), ziel);
        // Strictly ordered: answer → COMDIS → second answer.
        assert!(
            rechnung_antwort_spaetester_uet(MSB_RECHNUNG_PID, RechnungEmpfaenger::Esa, ziel, CAL)
                .unwrap()
                < esa_comdis_spaetester_uet(ziel, CAL).unwrap()
        );
        assert!(
            esa_comdis_spaetester_uet(ziel, CAL).unwrap() < esa_zweite_antwort_spaetester_uet(ziel)
        );
    }

    /// Only 31009 to a Netzbetreiber gets the 4-Werktage lead; the same PID to
    /// an LF, and 31003 to anyone, is answered zum Zahlungsziel.
    #[test]
    fn only_the_ims_rechnung_to_the_nb_leads_the_zahlungsziel() {
        // Zahlungsziel Fri 2026-06-19; 4 WT before is Mon 2026-06-15.
        let ziel = d(2026, Month::June, 19);
        assert_eq!(
            rechnung_antwort_spaetester_uet(
                MSB_RECHNUNG_PID,
                RechnungEmpfaenger::Netzbetreiber,
                ziel,
                CAL
            )
            .unwrap(),
            d(2026, Month::June, 15)
        );
        assert_eq!(
            rechnung_antwort_spaetester_uet(
                MSB_RECHNUNG_PID,
                RechnungEmpfaenger::LieferantOderMsb,
                ziel,
                CAL
            )
            .unwrap(),
            ziel
        );
        assert_eq!(
            rechnung_antwort_spaetester_uet(31_003, RechnungEmpfaenger::Netzbetreiber, ziel, CAL)
                .unwrap(),
            ziel
        );
    }

    /// Every row is reachable by its own key, and no key is claimed twice —
    /// `vorlauf()` returns the first match, so a duplicate silently shadows.
    #[test]
    fn every_key_is_unique_and_resolvable() {
        for o in WIM {
            assert_eq!(vorlauf(o.key).map(|f| f.name), Some(o.name), "{}", o.key);
        }
        let mut keys: Vec<_> = WIM.iter().map(|o| o.key).collect();
        keys.sort_unstable();
        let n = keys.len();
        keys.dedup();
        assert_eq!(keys.len(), n, "duplicate Vorlauffrist key");
    }

    /// Every convenience helper resolves against a row the table still has.
    ///
    /// `anmeldung_vorlauf` reads [`WIM`] by key, so a renamed key turns it from
    /// a wrong answer into a panic — this is what keeps that panic out of
    /// production rather than merely documenting it.
    #[test]
    fn catalogued_rows_back_every_helper() {
        assert_eq!(
            anmeldung_vorlauf(false),
            VorlaufShape::LatestWerktageBefore(ANMELDUNG_WT)
        );
        assert_eq!(
            anmeldung_vorlauf(true),
            VorlaufShape::LatestWerktageBefore(ANMELDUNG_ERSTMALIG_WT)
        );

        // `realisierungskorridor` returns a date range rather than a shape, so
        // it is held against the window the table states.
        let korridor = vorlauf("wim.realisierungskorridor").expect("catalogued");
        assert_eq!(
            korridor.shape,
            VorlaufShape::Korridor(REALISIERUNGSKORRIDOR_WT)
        );
        let termin = d(2025, Month::February, 3);
        let range = realisierungskorridor(termin, CAL).unwrap();
        assert_eq!(
            *range.start(),
            crate::sub_werktage(termin, REALISIERUNGSKORRIDOR_WT, CAL)
        );
        assert_eq!(
            *range.end(),
            crate::add_werktage(termin, REALISIERUNGSKORRIDOR_WT, CAL)
        );
    }

    #[test]
    fn anmeldung_fifteen_werktage_lead_time() {
        // Zuordnungsbeginn Mon 2025-02-03; 15 WT before is Mon 2025-01-13.
        let beginn = d(2025, Month::February, 3);
        let shape = anmeldung_vorlauf(false);
        assert_eq!(shape, VorlaufShape::LatestWerktageBefore(15));
        assert!(
            shape
                .check(d(2025, Month::January, 13), beginn, CAL)
                .is_ok()
        );
        assert!(
            !shape
                .check(d(2025, Month::January, 14), beginn, CAL)
                .is_ok()
        );
    }

    /// The Neuanlage window is shorter, and using the ordinary one refuses a
    /// valid Anmeldung eight Werktage early.
    #[test]
    fn erstmalige_einrichtung_uses_the_short_window() {
        let beginn = d(2025, Month::February, 3);
        let uet = d(2025, Month::January, 23);
        assert!(anmeldung_vorlauf(true).check(uet, beginn, CAL).is_ok());
        assert!(!anmeldung_vorlauf(false).check(uet, beginn, CAL).is_ok());
    }

    #[test]
    fn too_late_names_the_earliest_reachable_date() {
        let beginn = d(2025, Month::February, 3);
        let uet = d(2025, Month::January, 20);
        match anmeldung_vorlauf(false).check(uet, beginn, CAL) {
            VorlaufVerdict::TooLate {
                shortfall_wt,
                earliest_possible,
            } => {
                assert!(shortfall_wt > 0);
                assert_eq!(earliest_possible, d(2025, Month::February, 8));
            }
            other => panic!("expected TooLate, got {other:?}"),
        }
    }

    #[test]
    fn verpflichtungsanfrage_window_has_both_ends() {
        let ende = d(2025, Month::March, 3);
        let shape = vorlauf("wim.verpflichtungsanfrage")
            .expect("in table")
            .shape;
        let opens = crate::sub_werktage(ende, 8, CAL);
        let closes = crate::sub_werktage(ende, 5, CAL);
        assert!(shape.check(opens, ende, CAL).is_ok());
        assert!(shape.check(closes, ende, CAL).is_ok());
        assert!(matches!(
            shape.check(crate::sub_werktage(opens, 1, CAL), ende, CAL),
            VorlaufVerdict::TooEarly { .. }
        ));
        assert!(matches!(
            shape.check(crate::add_werktage(closes, 1, CAL), ende, CAL),
            VorlaufVerdict::TooLate { .. }
        ));
    }

    #[test]
    fn realisierungskorridor_is_symmetric() {
        let beginn = d(2025, Month::April, 1);
        let korridor = realisierungskorridor(beginn, CAL).unwrap();
        assert_eq!(*korridor.start(), crate::sub_werktage(beginn, 9, CAL));
        assert_eq!(*korridor.end(), crate::add_werktage(beginn, 9, CAL));
        let shape = VorlaufShape::Korridor(REALISIERUNGSKORRIDOR_WT);
        assert!(shape.check(*korridor.start(), beginn, CAL).is_ok());
        assert!(shape.check(*korridor.end(), beginn, CAL).is_ok());
        assert!(
            !shape
                .check(crate::add_werktage(beginn, 10, CAL), beginn, CAL)
                .is_ok()
        );
    }

    #[test]
    fn geraetewechsel_termin_needs_four_werktage_notice() {
        let shape = vorlauf("wim.geraetewechsel-termin")
            .expect("in table")
            .shape;
        let anzeige = d(2025, Month::May, 5);
        let earliest = crate::add_werktage(anzeige, 4, CAL);
        assert!(shape.check(anzeige, earliest, CAL).is_ok());
        assert!(matches!(
            shape.check(anzeige, crate::sub_werktage(earliest, 1, CAL), CAL),
            VorlaufVerdict::TooLate { .. }
        ));
    }

    #[test]
    fn every_entry_cites_a_chapter_and_has_a_unique_key() {
        let mut keys: Vec<_> = WIM.iter().map(|o| o.key).collect();
        keys.sort_unstable();
        let before = keys.len();
        keys.dedup();
        assert_eq!(keys.len(), before, "duplicate Vorlauffrist key");
        for o in WIM {
            // WiM and the AWH cite chapters; GPKE Teil 2 cites paragraphs.
            // Requiring „Kap." alone rejected a correctly-sourced GPKE entry.
            assert!(
                o.source.contains("Kap.") || o.source.contains('§'),
                "{} cites neither a Kapitel nor a §: {}",
                o.key,
                o.source
            );
        }
    }

    #[test]
    fn sub_and_add_werktage_are_inverse() {
        let start = d(2026, Month::August, 21);
        for n in 0..40 {
            let forward = crate::add_werktage(start, n, CAL);
            assert_eq!(crate::werktage_between(start, forward, CAL), n);
            let back = crate::sub_werktage(forward, n, CAL);
            // `start` may be a Sunday, in which case walking back lands on the
            // preceding Werktag — the count is what round-trips, not the date.
            assert_eq!(crate::add_werktage(back, n, CAL), forward);
        }
    }
}

#[cfg(test)]
mod abrechnung_tests {
    use super::*;
    use time::macros::date;

    #[test]
    fn a_period_ending_31_march_is_owed_by_12_may() {
        assert_eq!(
            abrechnung_faellig(date!(2026 - 03 - 31), Abrechnungsart::Turnus),
            date!(2026 - 05 - 12)
        );
    }

    #[test]
    fn monthly_billing_is_owed_after_three_weeks() {
        assert_eq!(
            abrechnung_faellig(date!(2026 - 03 - 31), Abrechnungsart::Monatlich),
            date!(2026 - 04 - 21)
        );
    }

    #[test]
    fn a_schlussrechnung_is_owed_six_weeks_after_lieferende() {
        assert_eq!(
            abrechnung_faellig(date!(2026 - 03 - 15), Abrechnungsart::Schlussrechnung),
            date!(2026 - 04 - 26)
        );
    }

    #[test]
    fn a_monthly_contract_ending_still_gets_six_weeks_for_its_schlussrechnung() {
        assert_eq!(
            Abrechnungsart::aus_zyklus("MONATLICH", true),
            Abrechnungsart::Schlussrechnung
        );
        assert_eq!(
            Abrechnungsart::aus_zyklus("monatlich", false),
            Abrechnungsart::Monatlich
        );
        assert_eq!(
            Abrechnungsart::aus_zyklus("JAEHRLICH", false),
            Abrechnungsart::Turnus
        );
    }

    #[test]
    fn a_credit_dated_1_april_is_due_15_april() {
        assert_eq!(
            guthaben_faellig(date!(2026 - 04 - 01)),
            date!(2026 - 04 - 15)
        );
    }
}

#[cfg(test)]
mod fruehester_lieferbeginn_tests {
    use super::*;
    use crate::Sparte;
    use time::macros::date;

    const CAL: HolidayCalendar = HolidayCalendar::BdewMaKo;

    /// Strom: an ÜT on Monday 23.11.2026 reaches Wednesday 25.11. — a full
    /// Werktag (Tuesday) lies between; Wechsel and Einzug share the rule.
    #[test]
    fn strom_needs_one_full_werktag_between() {
        for wechsel in [true, false] {
            assert_eq!(
                fruehester_lieferbeginn(Sparte::Strom, wechsel, date!(2026 - 11 - 23), CAL),
                Some(date!(2026 - 11 - 25))
            );
        }
    }

    /// AWH GeLi Gas 1.2 ch. 1.7 p. 17 gives both dates of the July fixture.
    #[test]
    fn gas_wechsel_needs_ten_werktage() {
        assert_eq!(
            fruehester_lieferbeginn(Sparte::Gas, true, date!(2016 - 07 - 04), CAL),
            Some(date!(2016 - 07 - 19))
        );
        assert_eq!(
            fruehester_lieferbeginn(Sparte::Gas, true, date!(2026 - 11 - 23), CAL),
            Some(date!(2026 - 12 - 08))
        );
    }

    /// AWH GeLi Gas 1.2 ch. 1.7 p. 16 gives 13 July as the last supplied day.
    #[test]
    fn gas_wechsel_and_fall_b_admit_the_seventh_werktag_as_the_last_gastag() {
        let receipt = date!(2016 - 07 - 04);
        let end = date!(2016 - 07 - 14);
        let requested = date!(2016 - 08 - 01);
        assert_eq!(
            gas_wechsel_fruehestes_zuordnungsende(receipt, CAL),
            Some(end)
        );
        assert_eq!(
            gas_lfa_zuordnungsende(requested, end, receipt, Some("E03"), None),
            Some(end)
        );
        assert_eq!(
            gas_lfa_zuordnungsende(
                requested,
                end.previous_day().unwrap(),
                receipt,
                Some("E03"),
                None
            ),
            Some(requested)
        );
    }

    /// Gas Einzug: the NB corrects the date rather than refusing it.
    #[test]
    fn gas_einzug_has_no_lead_time() {
        assert_eq!(
            fruehester_lieferbeginn(Sparte::Gas, false, date!(2026 - 11 - 23), CAL),
            Some(date!(2026 - 11 - 23))
        );
    }
}

#[cfg(test)]
mod berechnungsformel_tests {
    use super::*;

    /// WiM Strom Teil 2 Kap. 2.3.2 Nr. 1: the NB sends the Berechnungsformel by
    /// the 3. WT after its Anlass.
    #[test]
    fn the_berechnungsformel_is_sent_by_the_third_werktag() {
        let o = vorlauf("wim.berechnungsformel").expect("catalogued");
        assert_eq!(o.pid, Some(25_001));
        assert_eq!(o.anchor, Anchor::BerechnungsformelAnlass);
        assert_eq!(o.shape, VorlaufShape::LatestWerktageAfter(3));
    }
}
