//! The register of Netzanschlussbegehren and of the answers the Netzbetreiber
//! owes on each (§ 17d EnWG, §§ 8 and 8b EEG).
//!
//! `mako_fristen::netzanschluss` states what is owed and by when; this module
//! keeps the dates it reads and what was sent. Whether an answer is late is
//! computed from the dates on every read, so it holds however long the sweep
//! was down. The sweep only announces: once when a due date comes close, once
//! when it has passed.

use std::time::Duration;

use mako_fristen::netzanschluss::{
    Faelligkeit, Klasse, PflichtArt, Stand, ergebnis_nummern, naechste_statusinformation, pflichten,
};
use mako_service::{ApiError, ApiResult};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use sqlx::{PgConnection, PgPool, Row as _, postgres::PgRow};
use time::Date;
use tokio_util::sync::CancellationToken;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::events::records::{GridConnectionDue, GridConnectionUpdated};

/// What is to be connected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Anlagenart {
    /// A Solaranlage.
    Solar,
    /// Any other Anlage producing from erneuerbare Energien or Grubengas.
    EeSonstige,
    /// A hocheffiziente KWK-Anlage: § 3 Abs. 1 Satz 2 KWKG applies § 8 EEG.
    Kwk,
    /// A storage system.
    Speicher,
    /// A Letztverbraucher, a Ladeeinrichtung included.
    Verbrauch,
}

impl Anlagenart {
    /// Every variant, in the order the SQL `CHECK` lists them.
    pub const VARIANTS: [Self; 5] = [
        Self::Solar,
        Self::EeSonstige,
        Self::Kwk,
        Self::Speicher,
        Self::Verbrauch,
    ];

    /// The wire and storage spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Solar => "solar",
            Self::EeSonstige => "ee_sonstige",
            Self::Kwk => "kwk",
            Self::Speicher => "speicher",
            Self::Verbrauch => "verbrauch",
        }
    }
}

/// `POST /api/v1/netzanschluss/begehren`.
#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NeuesBegehren {
    /// The Netzbetreiber the Begehren reached.
    #[schema(value_type = String)]
    pub nb_mp_id: rubo4e::identifiers::MarktpartnerId,
    /// The portal's or the operator's own reference, unique per Netzbetreiber.
    /// Not a name or an address.
    pub referenz: String,
    /// The day it arrived.
    #[schema(value_type = String, format = Date)]
    pub eingang_am: Date,
    /// What is to be connected.
    pub anlagenart: Anlagenart,
    /// Installed power in kW, in total: an extension counts with what is
    /// already installed at the Verknüpfungspunkt.
    #[schema(value_type = String)]
    pub leistung_gesamt_kw: Decimal,
    /// Whether the Grundstück already has a Netzanschluss.
    pub bestehender_anschluss: bool,
    /// Whether the total stays within the capacity of that connection.
    /// Required for solar above 30 kW and up to 100 kW on such a Grundstück.
    #[serde(default)]
    pub kapazitaet_ausreichend: Option<bool>,
}

/// Which rules a Begehren falls under.
///
/// # Errors
///
/// 422 when a figure the class rests on is missing or impossible.
#[must_use = "the class decides every window"]
pub fn klasse(b: &NeuesBegehren) -> ApiResult<Klasse> {
    let kw = b.leistung_gesamt_kw;
    if kw <= Decimal::ZERO {
        return Err(
            ApiError::unprocessable("leistung_gesamt_kw must be greater than zero")
                .with_code("leistung_ungueltig"),
        );
    }
    if matches!(b.anlagenart, Anlagenart::Speicher | Anlagenart::Verbrauch) {
        return Ok(Klasse::OhneEeg);
    }
    if !b.bestehender_anschluss {
        return Ok(Klasse::Anlage);
    }
    if kw <= Decimal::from(30) {
        return Ok(Klasse::KleineAnlage);
    }
    if b.anlagenart != Anlagenart::Solar || kw > Decimal::ONE_HUNDRED {
        return Ok(Klasse::Anlage);
    }
    match b.kapazitaet_ausreichend {
        Some(true) => Ok(Klasse::SolarBis100Kw),
        Some(false) => Ok(Klasse::Anlage),
        None => Err(ApiError::unprocessable(
            "solar above 30 kW and up to 100 kW on a connected Grundstück needs \
             kapazitaet_ausreichend (§ 8 Abs. 6a EEG)",
        )
        .with_code("kapazitaet_fehlt")),
    }
}

/// Something that happened to a Begehren.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum EreignisArt {
    /// Documents were found missing.
    UnterlagenFehlen,
    /// The required information is complete.
    InformationenVollstaendig,
    /// The Anschlussbegehrende asked for the information and grid data of
    /// § 8 Abs. 7 Satz 4 Nr. 2 EEG.
    NetzdatenVerlangt,
    /// The Verknüpfungspunkt is fixed.
    VerknuepfungspunktFestgelegt,
    /// The Begehren was withdrawn.
    Zurueckgezogen,
}

impl EreignisArt {
    const fn as_str(self) -> &'static str {
        match self {
            Self::UnterlagenFehlen => "unterlagen_fehlen",
            Self::InformationenVollstaendig => "informationen_vollstaendig",
            Self::NetzdatenVerlangt => "netzdaten_verlangt",
            Self::VerknuepfungspunktFestgelegt => "verknuepfungspunkt_festgelegt",
            Self::Zurueckgezogen => "zurueckgezogen",
        }
    }
}

/// `POST /api/v1/netzanschluss/begehren/{id}/ereignisse`.
#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct Ereignis {
    /// What happened.
    pub art: EreignisArt,
    /// On which day.
    #[schema(value_type = String, format = Date)]
    pub am: Date,
}

/// `POST /api/v1/netzanschluss/begehren/{id}/antworten`.
#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct BegehrenAntwort {
    /// Which owed answer was sent: `eingangsbestaetigung`, `nachforderung`,
    /// `zeitplan`, `statusinformation`, `ergebnis` or `einspeiseort`.
    pub pflicht: String,
    /// The day it was sent.
    #[schema(value_type = String, format = Date)]
    pub uebermittelt_am: Date,
    /// Where the sent document is kept.
    pub dokument: String,
    /// For an `ergebnis` under the EEG: the numbered items of § 8 Abs. 6
    /// Satz 1 or Abs. 7 Satz 4 EEG the document carries.
    #[serde(default)]
    pub nummern: Vec<u8>,
}

/// How an owed answer stands today.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, schemars::JsonSchema, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Zustand {
    /// Owed, not yet close to its due date.
    Offen,
    /// Due within the configured Vorwarnung.
    FaelligBald,
    /// Past its due date and not sent.
    Versaeumt,
    /// Sent in time, or owed without a last day.
    Erfuellt,
    /// Sent after its due date.
    VerspaetetErfuellt,
}

impl Zustand {
    fn am(heute: Date, faellig: Option<Date>, gesendet: Option<Date>, vorwarnung: u16) -> Self {
        match (faellig, gesendet) {
            (Some(f), Some(g)) if g > f => Self::VerspaetetErfuellt,
            (_, Some(_)) => Self::Erfuellt,
            (Some(f), None) if f < heute => Self::Versaeumt,
            (Some(f), None) if f - heute <= time::Duration::days(vorwarnung.into()) => {
                Self::FaelligBald
            }
            _ => Self::Offen,
        }
    }

    const fn as_str(self) -> &'static str {
        match self {
            Self::Offen => "offen",
            Self::FaelligBald => "faellig_bald",
            Self::Versaeumt => "versaeumt",
            Self::Erfuellt => "erfuellt",
            Self::VerspaetetErfuellt => "verspaetet_erfuellt",
        }
    }
}

/// One answer owed on a Begehren.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct PflichtStand {
    /// `eingangsbestaetigung`, `nachforderung`, `zeitplan`,
    /// `statusinformation`, `ergebnis` or `einspeiseort`.
    pub pflicht: String,
    /// Counts the repeated Statusinformationen; 1 for every other answer.
    pub lfd_nr: i32,
    /// Where the duty is written.
    pub grundlage: String,
    /// `am` (see `faellig_am`), `unverzueglich`, `wartet_auf_informationen` or
    /// `ohne_frist`.
    pub faelligkeit: String,
    /// The last day, where the statute names one.
    #[schema(value_type = Option<String>, format = Date)]
    pub faellig_am: Option<Date>,
    /// How it stands today.
    pub zustand: Zustand,
    /// The day it was sent.
    #[schema(value_type = Option<String>, format = Date)]
    pub uebermittelt_am: Option<Date>,
    /// Where the sent document is kept.
    pub dokument: Option<String>,
    /// What the Anschlussbegehrende may do because this answer is late.
    pub folgen: Vec<String>,
}

/// A recorded Netzanschlussbegehren with every answer owed on it.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct Begehren {
    /// The id mako gave it.
    pub id: Uuid,
    /// The Netzbetreiber the Begehren reached.
    pub nb_mp_id: String,
    /// The portal's or the operator's own reference.
    pub referenz: String,
    /// What is to be connected.
    pub anlagenart: String,
    /// Installed power in kW, in total.
    #[schema(value_type = String)]
    pub leistung_gesamt_kw: Decimal,
    /// `kleine_anlage`, `solar_bis_100_kw`, `anlage` or `ohne_eeg`.
    pub klasse: String,
    /// The day it arrived.
    #[schema(value_type = String, format = Date)]
    pub eingang_am: Date,
    /// The day documents were found missing.
    #[schema(value_type = Option<String>, format = Date)]
    pub unterlagen_fehlen_seit: Option<Date>,
    /// The day the required information was complete.
    #[schema(value_type = Option<String>, format = Date)]
    pub informationen_vollstaendig_am: Option<Date>,
    /// The day the Verknüpfungspunkt was fixed.
    #[schema(value_type = Option<String>, format = Date)]
    pub verknuepfungspunkt_am: Option<Date>,
    /// The day it was withdrawn; nothing is owed after it.
    #[schema(value_type = Option<String>, format = Date)]
    pub zurueckgezogen_am: Option<Date>,
    /// Every answer owed, the next due first.
    pub pflichten: Vec<PflichtStand>,
}

/// `GET /api/v1/netzanschluss/begehren`.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct BegehrenListe {
    /// The Begehren, the most urgent first.
    pub begehren: Vec<Begehren>,
    /// How many match in all.
    pub gesamt: i64,
}

/// The stored row a write works on.
struct Zeile {
    id: Uuid,
    nb_mp_id: String,
    referenz: String,
    netzdaten_verlangt_am: Option<Date>,
    stand: Stand,
}

const KLASSEN: [Klasse; 4] = [
    Klasse::KleineAnlage,
    Klasse::SolarBis100Kw,
    Klasse::Anlage,
    Klasse::OhneEeg,
];

/// Every class spelling, for the guard on the SQL `CHECK`.
#[must_use]
pub fn klassen() -> Vec<&'static str> {
    KLASSEN.iter().map(|k| k.as_str()).collect()
}

fn klasse_aus(wert: &str) -> Result<Klasse, sqlx::Error> {
    KLASSEN
        .into_iter()
        .find(|k| k.as_str() == wert)
        .ok_or_else(|| sqlx::Error::Decode(format!("unknown klasse {wert}").into()))
}

fn pflicht_aus(wert: &str) -> Option<PflichtArt> {
    PflichtArt::ALL.into_iter().find(|p| p.as_str() == wert)
}

const fn spalten(f: Faelligkeit) -> (&'static str, Option<Date>) {
    match f {
        Faelligkeit::Am(tag) => ("am", Some(tag)),
        Faelligkeit::Unverzueglich => ("unverzueglich", None),
        Faelligkeit::WartetAufInformationen => ("wartet_auf_informationen", None),
        Faelligkeit::OhneFrist => ("ohne_frist", None),
    }
}

fn nicht_vor_eingang(am: Date, eingang: Date, heute: Date) -> ApiResult<()> {
    if am < eingang || am > heute {
        return Err(
            ApiError::unprocessable("the date must lie between eingang_am and today")
                .with_code("datum_ausserhalb"),
        );
    }
    Ok(())
}

fn nicht_leer(feld: &str, wert: &str) -> ApiResult<()> {
    if wert.trim().is_empty() {
        return Err(ApiError::unprocessable(format!("{feld} must not be empty"))
            .with_code("angabe_fehlt")
            .with_fields(serde_json::json!({ "feld": feld })));
    }
    Ok(())
}

/// Record a Begehren and open what is owed on it.
///
/// # Errors
///
/// 409 `begehren_existiert` with the `id` of the Begehren already recorded
/// under this reference; 422 when no window can be stated for it.
#[must_use = "a refused Begehren is not recorded"]
pub async fn erfassen(
    pool: &PgPool,
    tenant: &str,
    b: &NeuesBegehren,
    heute: Date,
) -> ApiResult<Uuid> {
    nicht_leer("referenz", &b.referenz)?;
    nicht_vor_eingang(b.eingang_am, b.eingang_am, heute)?;
    let zeile = Zeile {
        id: Uuid::new_v4(),
        nb_mp_id: b.nb_mp_id.to_string(),
        referenz: b.referenz.trim().to_owned(),
        netzdaten_verlangt_am: None,
        stand: Stand {
            klasse: klasse(b)?,
            eingang_am: b.eingang_am,
            informationen_vollstaendig_am: None,
            unterlagen_fehlen_seit: None,
            verknuepfungspunkt_am: None,
        },
    };
    let mut tx = pool.begin().await?;
    let neu = sqlx::query(
        "INSERT INTO netzanschlussbegehren \
           (id, tenant, nb_mp_id, referenz, anlagenart, leistung_gesamt_kw, \
            bestehender_anschluss, kapazitaet_ausreichend, anschluss_klasse, eingang_am) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10) \
         ON CONFLICT (tenant, nb_mp_id, referenz) DO NOTHING",
    )
    .bind(zeile.id)
    .bind(tenant)
    .bind(&zeile.nb_mp_id)
    .bind(&zeile.referenz)
    .bind(b.anlagenart.as_str())
    .bind(b.leistung_gesamt_kw)
    .bind(b.bestehender_anschluss)
    .bind(b.kapazitaet_ausreichend)
    .bind(zeile.stand.klasse.as_str())
    .bind(b.eingang_am)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if neu == 0 {
        let id: Uuid = sqlx::query_scalar(
            "SELECT id FROM netzanschlussbegehren \
             WHERE tenant = $1 AND nb_mp_id = $2 AND referenz = $3",
        )
        .bind(tenant)
        .bind(&zeile.nb_mp_id)
        .bind(&zeile.referenz)
        .fetch_one(&mut *tx)
        .await?;
        return Err(ApiError::conflict_with(
            "begehren_existiert",
            "a Begehren is already recorded under this reference",
            serde_json::json!({ "id": id }),
        ));
    }
    pflichten_abgleichen(&mut tx, &zeile).await?;
    melden(&mut tx, tenant, &zeile, "erfasst").await?;
    tx.commit().await?;
    Ok(zeile.id)
}

/// Record what happened to a Begehren and re-date what is still owed on it.
///
/// # Errors
///
/// 404 for an unknown Begehren, 409 for a withdrawn one, 422 for a date before
/// the Eingang or in the future.
#[must_use = "a refused event is not recorded"]
pub async fn ereignis(
    pool: &PgPool,
    tenant: &str,
    id: Uuid,
    e: &Ereignis,
    heute: Date,
) -> ApiResult<()> {
    let mut tx = pool.begin().await?;
    let mut zeile = sperren(&mut tx, tenant, id).await?;
    nicht_vor_eingang(e.am, zeile.stand.eingang_am, heute)?;
    let spalte = match e.art {
        EreignisArt::UnterlagenFehlen => {
            zeile.stand.unterlagen_fehlen_seit = Some(e.am);
            "UPDATE netzanschlussbegehren SET unterlagen_fehlen_seit = $2 WHERE id = $1"
        }
        EreignisArt::InformationenVollstaendig => {
            zeile.stand.informationen_vollstaendig_am = Some(e.am);
            "UPDATE netzanschlussbegehren SET informationen_vollstaendig_am = $2 WHERE id = $1"
        }
        EreignisArt::NetzdatenVerlangt => {
            "UPDATE netzanschlussbegehren SET netzdaten_verlangt_am = $2 WHERE id = $1"
        }
        EreignisArt::VerknuepfungspunktFestgelegt => {
            zeile.stand.verknuepfungspunkt_am = Some(e.am);
            "UPDATE netzanschlussbegehren SET verknuepfungspunkt_am = $2 WHERE id = $1"
        }
        EreignisArt::Zurueckgezogen => {
            "UPDATE netzanschlussbegehren SET zurueckgezogen_am = $2 WHERE id = $1"
        }
    };
    sqlx::query(spalte)
        .bind(id)
        .bind(e.am)
        .execute(&mut *tx)
        .await?;
    pflichten_abgleichen(&mut tx, &zeile).await?;
    melden(&mut tx, tenant, &zeile, e.art.as_str()).await?;
    tx.commit().await?;
    Ok(())
}

/// Record that an owed answer was sent.
///
/// A Statusinformation opens the next one three months later. The result ends
/// that series, because § 17d Abs. 1 Satz 2 EnWG asks for the information only
/// while no result can be given.
///
/// # Errors
///
/// 409 `pflicht_nicht_offen` when that answer is not owed; 422
/// `ergebnis_unvollstaendig` naming the missing items of a partial result.
#[must_use = "a refused answer leaves the duty open"]
pub async fn antwort(
    pool: &PgPool,
    tenant: &str,
    id: Uuid,
    a: &BegehrenAntwort,
    heute: Date,
) -> ApiResult<()> {
    let art = pflicht_aus(&a.pflicht).ok_or_else(|| {
        ApiError::unprocessable(format!("unknown pflicht {:?}", a.pflicht))
            .with_code("pflicht_unbekannt")
    })?;
    nicht_leer("dokument", &a.dokument)?;
    let mut tx = pool.begin().await?;
    let zeile = sperren(&mut tx, tenant, id).await?;
    nicht_vor_eingang(a.uebermittelt_am, zeile.stand.eingang_am, heute)?;

    let verlangt = if art == PflichtArt::Ergebnis {
        ergebnis_nummern(
            zeile.stand.klasse,
            a.uebermittelt_am,
            zeile.netzdaten_verlangt_am.is_some(),
        )
    } else {
        &[]
    };
    let fehlend: Vec<u8> = verlangt
        .iter()
        .copied()
        .filter(|n| !a.nummern.contains(n))
        .collect();
    if !fehlend.is_empty() {
        return Err(ApiError::unprocessable(format!(
            "the result lacks {} Nr. {fehlend:?}; a partial result does not discharge the duty",
            art.grundlage(zeile.stand.klasse)
        ))
        .with_code("ergebnis_unvollstaendig")
        .with_fields(serde_json::json!({ "fehlende_nummern": fehlend })));
    }

    let lfd_nr: Option<i32> = sqlx::query_scalar(
        "UPDATE netzanschluss_pflichten SET uebermittelt_am = $3, dokument = $4 \
         WHERE begehren_id = $1 AND pflicht = $2 AND uebermittelt_am IS NULL \
         RETURNING lfd_nr",
    )
    .bind(id)
    .bind(art.as_str())
    .bind(a.uebermittelt_am)
    .bind(a.dokument.trim())
    .fetch_optional(&mut *tx)
    .await?;
    let lfd_nr = lfd_nr.ok_or_else(|| {
        ApiError::conflict_with(
            "pflicht_nicht_offen",
            format!("no open {} is owed on this Begehren", art.as_str()),
            serde_json::json!({}),
        )
    })?;
    match art {
        PflichtArt::Statusinformation => {
            let naechste = naechste_statusinformation(a.uebermittelt_am)
                .ok_or_else(|| ApiError::unprocessable("the date is outside the calendar"))?;
            sqlx::query(
                "INSERT INTO netzanschluss_pflichten \
                   (begehren_id, pflicht, lfd_nr, faelligkeit, faellig_am) \
                 SELECT $1, 'statusinformation', $2, 'am', $3 \
                 WHERE NOT EXISTS (SELECT 1 FROM netzanschluss_pflichten \
                                   WHERE begehren_id = $1 AND pflicht = 'ergebnis' \
                                     AND uebermittelt_am IS NOT NULL)",
            )
            .bind(id)
            .bind(lfd_nr + 1)
            .bind(naechste)
            .execute(&mut *tx)
            .await?;
        }
        PflichtArt::Ergebnis => {
            sqlx::query(
                "UPDATE netzanschluss_pflichten SET uebermittelt_am = $2, dokument = $3 \
                 WHERE begehren_id = $1 AND pflicht = 'statusinformation' \
                   AND uebermittelt_am IS NULL",
            )
            .bind(id)
            .bind(a.uebermittelt_am)
            .bind(a.dokument.trim())
            .execute(&mut *tx)
            .await?;
        }
        _ => {}
    }
    melden(&mut tx, tenant, &zeile, art.as_str()).await?;
    tx.commit().await?;
    Ok(())
}

/// Lock the Begehren for this write, so two of them never re-date one duty.
async fn sperren(tx: &mut PgConnection, tenant: &str, id: Uuid) -> ApiResult<Zeile> {
    let row = sqlx::query(
        "SELECT id, nb_mp_id, referenz, anschluss_klasse, eingang_am, unterlagen_fehlen_seit, \
                informationen_vollstaendig_am, netzdaten_verlangt_am, verknuepfungspunkt_am, \
                zurueckgezogen_am \
         FROM netzanschlussbegehren WHERE tenant = $1 AND id = $2 FOR UPDATE",
    )
    .bind(tenant)
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(ApiError::NotFound)?;
    if row
        .try_get::<Option<Date>, _>("zurueckgezogen_am")?
        .is_some()
    {
        return Err(ApiError::conflict("the Begehren was withdrawn").with_code("zurueckgezogen"));
    }
    Ok(Zeile {
        id: row.try_get("id")?,
        nb_mp_id: row.try_get("nb_mp_id")?,
        referenz: row.try_get("referenz")?,
        netzdaten_verlangt_am: row.try_get("netzdaten_verlangt_am")?,
        stand: Stand {
            klasse: klasse_aus(row.try_get("anschluss_klasse")?)?,
            eingang_am: row.try_get("eingang_am")?,
            informationen_vollstaendig_am: row.try_get("informationen_vollstaendig_am")?,
            unterlagen_fehlen_seit: row.try_get("unterlagen_fehlen_seit")?,
            verknuepfungspunkt_am: row.try_get("verknuepfungspunkt_am")?,
        },
    })
}

/// Bring the stored duties in line with the dates of the Begehren. A duty
/// already discharged keeps its date; a changed date is announced afresh.
async fn pflichten_abgleichen(tx: &mut PgConnection, z: &Zeile) -> ApiResult<()> {
    let owed = pflichten(&z.stand)
        .map_err(|e| ApiError::unprocessable(e.to_string()).with_code("frist_unberechenbar"))?;
    let arten: Vec<&str> = owed.iter().map(|p| p.art.as_str()).collect();
    for p in owed {
        let (faelligkeit, faellig_am) = spalten(p.faelligkeit);
        sqlx::query(
            "INSERT INTO netzanschluss_pflichten AS p \
               (begehren_id, pflicht, lfd_nr, faelligkeit, faellig_am) \
             VALUES ($1, $2, 1, $3, $4) \
             ON CONFLICT (begehren_id, pflicht, lfd_nr) DO UPDATE SET \
               faelligkeit = EXCLUDED.faelligkeit, faellig_am = EXCLUDED.faellig_am, \
               gemeldet = NULL \
             WHERE p.uebermittelt_am IS NULL \
               AND p.faellig_am IS DISTINCT FROM EXCLUDED.faellig_am",
        )
        .bind(z.id)
        .bind(p.art.as_str())
        .bind(faelligkeit)
        .bind(faellig_am)
        .execute(&mut *tx)
        .await?;
    }
    // Complete documents end a Nachforderung nobody sent.
    sqlx::query(
        "DELETE FROM netzanschluss_pflichten \
         WHERE begehren_id = $1 AND uebermittelt_am IS NULL AND pflicht <> ALL($2)",
    )
    .bind(z.id)
    .bind(&arten)
    .execute(&mut *tx)
    .await?;
    Ok(())
}

async fn melden(tx: &mut PgConnection, tenant: &str, z: &Zeile, anlass: &str) -> ApiResult<()> {
    let evt = crate::events::typed_market_event(
        tenant,
        z.id.to_string(),
        &GridConnectionUpdated {
            begehren_id: z.id.to_string(),
            nb_mp_id: z.nb_mp_id.clone(),
            referenz: z.referenz.clone(),
            klasse: z.stand.klasse.as_str().to_owned(),
            eingang_am: z.stand.eingang_am.to_string(),
            anlass: anlass.to_owned(),
        },
        strom(),
    )
    .map_err(ApiError::internal)?;
    crate::outbox::enqueue(tx, &evt).await?;
    Ok(())
}

/// § 17d EnWG and the EEG govern electricity networks only.
fn strom() -> crate::events::MarketExtensions {
    crate::events::MarketExtensions {
        marktsparte: Some("STROM".to_owned()),
        marktrole: Some("NB".to_owned()),
        ..Default::default()
    }
}

/// The day a read or a sweep judges lateness on.
#[derive(Debug, Clone, Copy)]
pub struct Blick {
    /// The German calendar day.
    pub heute: Date,
    /// How many days before its due date an answer is `faellig_bald`.
    pub vorwarnung: u16,
}

impl Blick {
    /// Today, with the configured Vorwarnung.
    #[must_use]
    pub fn jetzt(vorwarnung: u16) -> Self {
        Self {
            heute: mako_fristen::heute(),
            vorwarnung,
        }
    }
}

// ── Reads ─────────────────────────────────────────────────────────────────────

const BEGEHREN: &str = "id, nb_mp_id, referenz, anlagenart, leistung_gesamt_kw, anschluss_klasse, \
                        eingang_am, unterlagen_fehlen_seit, informationen_vollstaendig_am, \
                        verknuepfungspunkt_am, zurueckgezogen_am";

/// How many Begehren one page of the list carries.
pub const SEITE: i64 = 200;

fn begehren_aus(row: &PgRow) -> Result<Begehren, sqlx::Error> {
    Ok(Begehren {
        id: row.try_get("id")?,
        nb_mp_id: row.try_get("nb_mp_id")?,
        referenz: row.try_get("referenz")?,
        anlagenart: row.try_get("anlagenart")?,
        leistung_gesamt_kw: row.try_get("leistung_gesamt_kw")?,
        klasse: row.try_get("anschluss_klasse")?,
        eingang_am: row.try_get("eingang_am")?,
        unterlagen_fehlen_seit: row.try_get("unterlagen_fehlen_seit")?,
        informationen_vollstaendig_am: row.try_get("informationen_vollstaendig_am")?,
        verknuepfungspunkt_am: row.try_get("verknuepfungspunkt_am")?,
        zurueckgezogen_am: row.try_get("zurueckgezogen_am")?,
        pflichten: Vec::new(),
    })
}

/// Attach every duty to its Begehren, the next due first.
async fn mit_pflichten(
    pool: &PgPool,
    mut liste: Vec<Begehren>,
    blick: Blick,
) -> ApiResult<Vec<Begehren>> {
    let ids: Vec<Uuid> = liste.iter().map(|b| b.id).collect();
    let rows = sqlx::query(
        "SELECT begehren_id, pflicht, lfd_nr, faelligkeit, faellig_am, uebermittelt_am, dokument \
         FROM netzanschluss_pflichten WHERE begehren_id = ANY($1) \
         ORDER BY uebermittelt_am IS NOT NULL, faellig_am NULLS FIRST, pflicht, lfd_nr",
    )
    .bind(&ids)
    .fetch_all(pool)
    .await?;
    let platz: std::collections::HashMap<Uuid, usize> =
        ids.into_iter().enumerate().map(|(i, id)| (id, i)).collect();
    for row in rows {
        let id: Uuid = row.try_get("begehren_id")?;
        let b = &mut liste[platz[&id]];
        let klasse = klasse_aus(&b.klasse)?;
        let pflicht: String = row.try_get("pflicht")?;
        let art = pflicht_aus(&pflicht)
            .ok_or_else(|| sqlx::Error::Decode(format!("unknown pflicht {pflicht}").into()))?;
        let faellig_am = row.try_get("faellig_am")?;
        let uebermittelt_am = row.try_get("uebermittelt_am")?;
        let zustand = Zustand::am(blick.heute, faellig_am, uebermittelt_am, blick.vorwarnung);
        b.pflichten.push(PflichtStand {
            pflicht,
            lfd_nr: row.try_get("lfd_nr")?,
            grundlage: art.grundlage(klasse).to_owned(),
            faelligkeit: row.try_get("faelligkeit")?,
            faellig_am,
            zustand,
            uebermittelt_am,
            dokument: row.try_get("dokument")?,
            folgen: folgen(art, klasse, zustand),
        });
    }
    Ok(liste)
}

fn folgen(art: PflichtArt, klasse: Klasse, zustand: Zustand) -> Vec<String> {
    if !matches!(zustand, Zustand::Versaeumt | Zustand::VerspaetetErfuellt) {
        return Vec::new();
    }
    art.folge_bei_versaeumnis(klasse)
        .iter()
        .map(|f| (*f).to_owned())
        .collect()
}

/// One Begehren with everything owed on it.
///
/// # Errors
///
/// 404 for an unknown one.
#[must_use = "a failed read is not an empty register"]
pub async fn lesen(pool: &PgPool, tenant: &str, id: Uuid, blick: Blick) -> ApiResult<Begehren> {
    let row = sqlx::query(mako_service::sql::dynamic(format!(
        "SELECT {BEGEHREN} FROM netzanschlussbegehren WHERE tenant = $1 AND id = $2"
    )))
    .bind(tenant)
    .bind(id)
    .fetch_optional(pool)
    .await?
    .ok_or(ApiError::NotFound)?;
    mit_pflichten(pool, vec![begehren_aus(&row)?], blick)
        .await?
        .pop()
        .ok_or(ApiError::NotFound)
}

/// The register, the most urgent first: an answer owed „unverzüglich", then by
/// due date.
///
/// # Errors
///
/// Returns the database error.
#[must_use = "a failed read is not an empty register"]
pub async fn liste(
    pool: &PgPool,
    tenant: &str,
    nur_offen: bool,
    ab: i64,
    blick: Blick,
) -> ApiResult<BegehrenListe> {
    const FILTER: &str = "FROM netzanschlussbegehren b \
        LEFT JOIN LATERAL ( \
            SELECT min(CASE WHEN faelligkeit = 'unverzueglich' THEN b.eingang_am \
                            ELSE faellig_am END) AS naechste, \
                   count(*) AS offen \
            FROM netzanschluss_pflichten p \
            WHERE p.begehren_id = b.id AND p.uebermittelt_am IS NULL \
        ) p ON TRUE \
        WHERE b.tenant = $1 \
          AND (NOT $2 OR (b.zurueckgezogen_am IS NULL AND p.offen > 0))";
    let gesamt: i64 = sqlx::query_scalar(mako_service::sql::dynamic(format!(
        "SELECT count(*) {FILTER}"
    )))
    .bind(tenant)
    .bind(nur_offen)
    .fetch_one(pool)
    .await?;
    let rows = sqlx::query(mako_service::sql::dynamic(format!(
        "SELECT {BEGEHREN} {FILTER} \
         ORDER BY b.zurueckgezogen_am IS NOT NULL, p.naechste NULLS LAST, b.eingang_am, b.id \
         LIMIT $4 OFFSET $3"
    )))
    .bind(tenant)
    .bind(nur_offen)
    .bind(ab)
    .bind(SEITE)
    .fetch_all(pool)
    .await?;
    let begehren = rows.iter().map(begehren_aus).collect::<Result<_, _>>()?;
    Ok(BegehrenListe {
        begehren: mit_pflichten(pool, begehren, blick).await?,
        gesamt,
    })
}

// ── Sweep ─────────────────────────────────────────────────────────────────────

/// A due date is a day, so an hourly look announces it within an hour of
/// midnight.
const SWEEP_INTERVAL: Duration = Duration::from_secs(3_600);

/// How many announcements one transaction carries.
const STAPEL: i64 = 100;

/// Announce answers close to their due date or past it, hourly.
pub fn spawn_sweep(pool: PgPool, tenant: String, vorwarnung: u16, shutdown: CancellationToken) {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(SWEEP_INTERVAL);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                () = shutdown.cancelled() => break,
                _ = interval.tick() => {
                    if let Err(error) = ankuendigen(&pool, &tenant, Blick::jetzt(vorwarnung)).await {
                        tracing::error!(
                            %error,
                            "marktd: announcing due Netzanschluss answers failed; the next sweep retries"
                        );
                    }
                }
            }
        }
    });
}

/// Enqueue one event per answer that came close to its due date or passed it
/// since the last look, and return how many.
///
/// # Errors
///
/// Returns the database error; what was not committed is announced next time.
#[must_use = "a failed sweep leaves lapses unannounced"]
pub async fn ankuendigen(pool: &PgPool, tenant: &str, blick: Blick) -> ApiResult<usize> {
    let Blick { heute, vorwarnung } = blick;
    let warnen_bis = heute + time::Duration::days(vorwarnung.into());
    let mut gemeldet = 0;
    loop {
        let mut tx = pool.begin().await?;
        let rows = sqlx::query(
            "SELECT p.begehren_id, p.pflicht, p.lfd_nr, p.faellig_am, \
                    b.nb_mp_id, b.referenz, b.anschluss_klasse \
             FROM netzanschluss_pflichten p \
             JOIN netzanschlussbegehren b ON b.id = p.begehren_id \
             WHERE b.tenant = $1 AND b.zurueckgezogen_am IS NULL \
               AND p.uebermittelt_am IS NULL \
               AND ((p.faellig_am < $2 AND p.gemeldet IS DISTINCT FROM 'versaeumt') \
                 OR (p.faellig_am BETWEEN $2 AND $3 AND p.gemeldet IS NULL)) \
             ORDER BY p.faellig_am LIMIT $4 FOR UPDATE OF p SKIP LOCKED",
        )
        .bind(tenant)
        .bind(heute)
        .bind(warnen_bis)
        .bind(STAPEL)
        .fetch_all(&mut *tx)
        .await?;
        for row in &rows {
            let id: Uuid = row.try_get("begehren_id")?;
            let pflicht: String = row.try_get("pflicht")?;
            let lfd_nr: i32 = row.try_get("lfd_nr")?;
            let faellig_am: Date = row.try_get("faellig_am")?;
            let klasse = klasse_aus(row.try_get("anschluss_klasse")?)?;
            let art = pflicht_aus(&pflicht)
                .ok_or_else(|| sqlx::Error::Decode(format!("unknown pflicht {pflicht}").into()))?;
            let zustand = Zustand::am(heute, Some(faellig_am), None, vorwarnung);
            sqlx::query(
                "UPDATE netzanschluss_pflichten SET gemeldet = $4 \
                 WHERE begehren_id = $1 AND pflicht = $2 AND lfd_nr = $3",
            )
            .bind(id)
            .bind(&pflicht)
            .bind(lfd_nr)
            .bind(zustand.as_str())
            .execute(&mut *tx)
            .await?;
            let evt = crate::events::typed_market_event(
                tenant,
                id.to_string(),
                &GridConnectionDue {
                    begehren_id: id.to_string(),
                    nb_mp_id: row.try_get("nb_mp_id")?,
                    referenz: row.try_get("referenz")?,
                    pflicht,
                    lfd_nr,
                    grundlage: art.grundlage(klasse).to_owned(),
                    faellig_am: faellig_am.to_string(),
                    zustand,
                    folgen: folgen(art, klasse, zustand),
                },
                strom(),
            )
            .map_err(ApiError::internal)?;
            crate::outbox::enqueue(&mut tx, &evt).await?;
        }
        tx.commit().await?;
        gemeldet += rows.len();
        if (rows.len() as i64) < STAPEL {
            return Ok(gemeldet);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::date;

    fn begehren(anlagenart: Anlagenart, kw: Decimal, bestehend: bool) -> NeuesBegehren {
        NeuesBegehren {
            nb_mp_id: "9900357000004".parse().unwrap(),
            referenz: "P-1".into(),
            eingang_am: date!(2026 - 12 - 01),
            anlagenart,
            leistung_gesamt_kw: kw,
            bestehender_anschluss: bestehend,
            kapazitaet_ausreichend: None,
        }
    }

    #[test]
    fn the_class_follows_power_connection_and_capacity() {
        let kw = |n| Decimal::new(n, 1);
        for (art, leistung, bestehend, kapazitaet, erwartet) in [
            (Anlagenart::Solar, 98, true, None, Klasse::KleineAnlage),
            (Anlagenart::Kwk, 300, true, None, Klasse::KleineAnlage),
            (Anlagenart::Solar, 98, false, None, Klasse::Anlage),
            (
                Anlagenart::Solar,
                301,
                true,
                Some(true),
                Klasse::SolarBis100Kw,
            ),
            (
                Anlagenart::Solar,
                1000,
                true,
                Some(true),
                Klasse::SolarBis100Kw,
            ),
            (Anlagenart::Solar, 1001, true, None, Klasse::Anlage),
            (Anlagenart::Solar, 500, true, Some(false), Klasse::Anlage),
            (Anlagenart::EeSonstige, 350, true, None, Klasse::Anlage),
            (Anlagenart::Verbrauch, 110, true, None, Klasse::OhneEeg),
            (Anlagenart::Speicher, 110, true, None, Klasse::OhneEeg),
        ] {
            let mut b = begehren(art, kw(leistung), bestehend);
            b.kapazitaet_ausreichend = kapazitaet;
            assert_eq!(klasse(&b).unwrap(), erwartet, "{art:?} {leistung}");
        }
        assert!(klasse(&begehren(Anlagenart::Solar, kw(500), true)).is_err());
        assert!(klasse(&begehren(Anlagenart::Solar, kw(0), true)).is_err());
    }

    #[test]
    fn lateness_is_read_from_the_dates() {
        let heute = date!(2027 - 03 - 04);
        let z = |faellig, gesendet| Zustand::am(heute, faellig, gesendet, 14);
        assert_eq!(z(None, None), Zustand::Offen);
        assert_eq!(z(Some(date!(2027 - 03 - 19)), None), Zustand::Offen);
        assert_eq!(z(Some(date!(2027 - 03 - 18)), None), Zustand::FaelligBald);
        // The due day itself is still in time.
        assert_eq!(z(Some(heute), None), Zustand::FaelligBald);
        assert_eq!(z(Some(date!(2027 - 03 - 03)), None), Zustand::Versaeumt);
        assert_eq!(z(Some(heute), Some(heute)), Zustand::Erfuellt);
        assert_eq!(
            z(Some(date!(2027 - 03 - 03)), Some(heute)),
            Zustand::VerspaetetErfuellt
        );
        assert_eq!(z(None, Some(heute)), Zustand::Erfuellt);
    }
}
