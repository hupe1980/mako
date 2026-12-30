//! What a Feldauftrag is.

use metering::time::holiday::Bundesland;
use serde::{Deserialize, Serialize};
use time::{Date, OffsetDateTime, Weekday};
use uuid::Uuid;

use mako_fristen::HolidayCalendar;

/// The kind of work; [`crate::feld::ergebnis::arten`] holds what each asks for.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    sqlx::Type,
    schemars::JsonSchema,
    utoipa::ToSchema,
)]
#[sqlx(type_name = "TEXT", rename_all = "snake_case")]
#[serde(rename_all = "snake_case")]
pub enum Art {
    /// A meter is installed where there was none.
    Zaehlereinbau,
    /// One meter is exchanged for another.
    Zaehlerwechsel,
    /// An intelligentes Messsystem is installed.
    ImsysEinbau,
    /// A connection or a plant is put into operation.
    Inbetriebsetzung,
    /// The metering equipment of a Messlokation is changed (ORDERS 17011).
    Technikaenderung,
}

/// The Marktrolle whose work this is. Only its callers see the order.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    sqlx::Type,
    schemars::JsonSchema,
    utoipa::ToSchema,
)]
#[sqlx(type_name = "TEXT", rename_all = "UPPERCASE")]
#[serde(rename_all = "UPPERCASE")]
pub enum Rolle {
    Nb,
    Msb,
}

#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    sqlx::Type,
    schemars::JsonSchema,
    utoipa::ToSchema,
)]
#[sqlx(type_name = "TEXT", rename_all = "UPPERCASE")]
#[serde(rename_all = "UPPERCASE")]
pub enum Sparte {
    Strom,
    Gas,
}

/// Where the order stands.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    sqlx::Type,
    schemars::JsonSchema,
    utoipa::ToSchema,
)]
#[sqlx(type_name = "TEXT", rename_all = "snake_case")]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// Open, and nobody has taken it.
    Angelegt,
    /// A workforce tool or a contractor has it, under its `external_ref`.
    Vergeben,
    /// The appointment stands.
    Terminiert,
    /// Done.
    Erledigt,
    /// Not done, and no further visit is planned.
    Gescheitert,
    /// Withdrawn.
    Storniert,
}

impl Status {
    #[must_use]
    pub const fn offen(self) -> bool {
        matches!(self, Self::Angelegt | Self::Vergeben | Self::Terminiert)
    }
}

/// Where the report to the ordering market partner stands.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    sqlx::Type,
    schemars::JsonSchema,
    utoipa::ToSchema,
)]
#[sqlx(type_name = "TEXT", rename_all = "snake_case")]
#[serde(rename_all = "snake_case")]
pub enum Meldung {
    /// Nobody in the market waits for this result.
    Keine,
    /// The result is not in yet.
    Offen,
    /// Recorded, and on its way to makod.
    Unterwegs,
    /// makod has it.
    Zugestellt,
    /// makod refused it: a person has to act, `meldung_fehler` says why.
    Abgewiesen,
}

/// What an order waits for.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    sqlx::Type,
    schemars::JsonSchema,
    utoipa::ToSchema,
)]
#[sqlx(type_name = "TEXT", rename_all = "snake_case")]
#[serde(rename_all = "snake_case")]
pub enum Feldschritt {
    /// Nobody has it and no appointment stands.
    Planen,
    /// The visit.
    Besuch,
    /// The appointment or the window is over, and its result is not in.
    Melden,
    /// makod refused the report on a market order.
    Klaeren,
}

/// Where the work is.
#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct Einsatzort {
    #[serde(default)]
    pub malo_id: Option<String>,
    #[serde(default)]
    pub melo_id: Option<String>,
    /// The meter that hangs there today.
    #[serde(default)]
    pub geraetenummer: Option<String>,
    /// Street and number.
    #[serde(default)]
    pub strasse: Option<String>,
    #[serde(default)]
    pub plz: Option<String>,
    #[serde(default)]
    pub ort: Option<String>,
    /// ISO 3166-2:DE without `DE-` (`BY`). It decides the public holidays of
    /// the visit; without it a holiday of any Land counts.
    #[serde(default)]
    #[schemars(with = "Option<String>")]
    #[schema(value_type = Option<String>)]
    pub bundesland: Option<Bundesland>,
    /// How to get in: whom to call, where the cabinet is.
    #[serde(default)]
    pub zugang: Option<String>,
}

/// When the work may be done, as the person or message that ordered it says.
#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct Feldzeitraum {
    #[serde(default)]
    #[schemars(with = "Option<String>", extend("format" = "date"))]
    pub fruehestens_am: Option<Date>,
    #[serde(default)]
    #[schemars(with = "Option<String>", extend("format" = "date"))]
    pub spaetestens_am: Option<Date>,
    /// What sets the last day: a message, a contract, a statute.
    #[serde(default)]
    pub quelle: Option<String>,
}

/// The window and its last working day.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema, utoipa::ToSchema)]
#[schemars(deny_unknown_fields)]
pub struct Fenster {
    #[schemars(with = "Option<String>", extend("format" = "date"))]
    pub fruehestens_am: Option<Date>,
    #[schemars(with = "Option<String>", extend("format" = "date"))]
    pub spaetestens_am: Option<Date>,
    pub quelle: Option<String>,
    /// The last Monday to Friday of the window that is no public holiday in
    /// the Land of the visit: plan by this day. `null` without a last day, or
    /// where the window holds no working day.
    #[schemars(with = "Option<String>", extend("format" = "date"))]
    pub letzter_arbeitstag: Option<Date>,
}

impl Fenster {
    #[must_use]
    pub fn new(zeitraum: Feldzeitraum, land: Option<Bundesland>) -> Self {
        Self {
            letzter_arbeitstag: zeitraum
                .spaetestens_am
                .and_then(|bis| letzter_arbeitstag(zeitraum.fruehestens_am, bis, land)),
            fruehestens_am: zeitraum.fruehestens_am,
            spaetestens_am: zeitraum.spaetestens_am,
            quelle: zeitraum.quelle,
        }
    }

    /// Whether `tag` lies in the window.
    #[must_use]
    pub fn umfasst(&self, tag: Date) -> bool {
        self.fruehestens_am.is_none_or(|von| tag >= von)
            && self.spaetestens_am.is_none_or(|bis| tag <= bis)
    }
}

/// No run of weekends and holidays is longer than this.
const LAENGSTE_PAUSE: usize = 14;

/// The last working day of a technician in the window. A visit follows the
/// public holidays of its own Land; the market calendar counts a holiday of
/// any Land everywhere, which is right for a Frist and would keep technicians
/// at home in fifteen Länder.
fn letzter_arbeitstag(von: Option<Date>, bis: Date, land: Option<Bundesland>) -> Option<Date> {
    std::iter::successors(Some(bis), |d| d.previous_day())
        .take(LAENGSTE_PAUSE)
        .take_while(|d| von.is_none_or(|von| *d >= von))
        .find(|d| match land {
            Some(land) => {
                !matches!(d.weekday(), Weekday::Saturday | Weekday::Sunday) && !holiday(land, *d)
            }
            // The Land is not known: a day that is a working day in every one.
            None => mako_fristen::is_werktag(*d, HolidayCalendar::BdewMaKo),
        })
}

fn holiday(land: Bundesland, tag: Date) -> bool {
    metering::jiff::civil::Date::new(
        i16::try_from(tag.year()).unwrap_or(i16::MAX),
        i8::try_from(u8::from(tag.month())).unwrap_or(1),
        i8::try_from(tag.day()).unwrap_or(1),
    )
    .is_ok_and(|d| land.is_holiday(d))
}

/// A Produkt-Code of the order and what it asks for.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema, utoipa::ToSchema)]
#[schemars(deny_unknown_fields)]
pub struct Produkt {
    pub code: String,
    /// The wording of the Codeliste der Konfigurationen, where mako holds it.
    pub bezeichnung: Option<String>,
}

impl Produkt {
    #[must_use]
    pub fn new(code: String) -> Self {
        Self {
            bezeichnung: mako_wim::technik_aenderung::MESSLOKATION_PRODUKTE
                .iter()
                .find(|(c, ..)| *c == code)
                .map(|(_, text, _)| (*text).to_owned()),
            code,
        }
    }
}

/// The appointment with the customer.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, schemars::JsonSchema, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct Termin {
    #[serde(with = "time::serde::rfc3339")]
    #[schemars(with = "String", extend("format" = "date-time"))]
    pub von: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    #[schemars(with = "String", extend("format" = "date-time"))]
    pub bis: OffsetDateTime,
}

/// One order as it stands: what every route answers with, and the `data` of
/// every `de.mako.feld.*` event.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema, utoipa::ToSchema)]
#[schemars(deny_unknown_fields)]
pub struct Feldauftrag {
    #[schemars(with = "String", extend("format" = "uuid"))]
    pub id: Uuid,
    pub art: Art,
    pub rolle: Rolle,
    pub sparte: Sparte,
    pub status: Status,
    /// What the order waits for; `null` once nothing is left to do.
    pub schritt: Option<Feldschritt>,
    /// Until when: the end of `letzter_arbeitstag` while the visit is not
    /// planned, the end of the appointment once it is.
    #[serde(with = "time::serde::rfc3339::option")]
    #[schemars(with = "Option<String>", extend("format" = "date-time"))]
    pub schritt_faellig_at: Option<OffsetDateTime>,
    pub einsatzort: Einsatzort,
    pub fenster: Fenster,
    /// What is to be done, in the words of whoever ordered it.
    pub beschreibung: Option<String>,
    /// The Produkt-Codes of a market order.
    pub produkte: Vec<Produkt>,
    /// The workforce tool's own reference, unique per tenant.
    pub external_ref: Option<String>,
    pub termin: Option<Termin>,
    /// The makod process of a market order.
    #[schemars(with = "Option<String>", extend("format" = "uuid"))]
    pub process_id: Option<Uuid>,
    /// Who ordered the work in the market.
    pub partner_mp_id: Option<String>,
    /// The document number of the partner's order.
    pub auftragsreferenz: Option<String>,
    /// The result as it was posted. `null` on an order closed at makod directly.
    pub ergebnis: Option<serde_json::Value>,
    /// The day of the visit the result rests on.
    #[schemars(with = "Option<String>", extend("format" = "date"))]
    pub besuch_am: Option<Date>,
    /// Where the report to the ordering market partner stands.
    pub meldung: Meldung,
    /// Why makod refused the report.
    pub meldung_fehler: Option<String>,
    /// Why the order was withdrawn.
    pub storno_grund: Option<String>,
    /// A result that came in after the withdrawal. The work happened or was
    /// tried all the same; a person resolves it.
    pub ergebnis_nach_storno: Option<serde_json::Value>,
    #[serde(with = "time::serde::rfc3339")]
    #[schemars(with = "String", extend("format" = "date-time"))]
    pub created_at: OffsetDateTime,
    /// When the order was done, failed or was withdrawn.
    #[serde(with = "time::serde::rfc3339::option")]
    #[schemars(with = "Option<String>", extend("format" = "date-time"))]
    pub abgeschlossen_at: Option<OffsetDateTime>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::date;

    fn letzter(bis: Date, land: Option<Bundesland>) -> Option<Date> {
        letzter_arbeitstag(None, bis, land)
    }

    /// Fronleichnam 2027 (27.05.) is a holiday in Bayern and none in Hamburg.
    #[test]
    fn a_visit_follows_the_holidays_of_its_own_land() {
        let fronleichnam = date!(2027 - 05 - 27);
        assert_eq!(
            letzter(fronleichnam, Some(Bundesland::Hh)),
            Some(fronleichnam)
        );
        assert_eq!(
            letzter(fronleichnam, Some(Bundesland::By)),
            Some(date!(2027 - 05 - 26))
        );
        assert_eq!(
            letzter(fronleichnam, None),
            Some(date!(2027 - 05 - 26)),
            "an unknown Land is planned on the safe side"
        );
    }

    #[test]
    fn a_window_of_one_holiday_holds_no_working_day() {
        let neujahr = date!(2027 - 01 - 01);
        assert_eq!(
            letzter_arbeitstag(Some(neujahr), neujahr, Some(Bundesland::Hh)),
            None
        );
        assert_eq!(
            letzter(date!(2027 - 01 - 03), Some(Bundesland::Hh)),
            Some(date!(2026 - 12 - 31))
        );
    }
}
