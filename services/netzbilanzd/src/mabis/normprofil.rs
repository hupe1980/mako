//! The Netzbetreiber's normierte Profile: what a Marktlokation without a
//! Lastgang is balanced on (BK6-24-174 Anlage 3 Kap. 6.1, S. 58–65).
//!
//! A profile is stored per calendar month and version, as it was sent to the
//! Lieferanten; a run reads the highest version. `mako_mabis::Normierung` holds
//! the divisor and the unit of each procedure.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::{
    Extension,
    extract::{Path, State},
};
use mako_mabis::{MaloZeitreihentyp, Normierung};
use mako_service::cedar::CedarEnforcer;
use mako_service::oidc::Claims;
use mako_service::{ApiError, ApiResult, Json};
use rust_decimal::Decimal;
use sqlx::PgPool;
use time::{Date, OffsetDateTime};

use super::server::{ServerState, internal};
use crate::handlers::authorize;

/// A profile as one Bilanzierungsmonat reads it.
#[derive(Debug, Clone)]
pub struct Normprofil {
    /// The Zeitreihentyp every Marktlokation on the profile is balanced in.
    pub zeitreihentyp: MaloZeitreihentyp,
    /// How it is normalised.
    pub normierung: Normierung,
    /// One value per quarter-hour of the month.
    pub werte: Vec<Decimal>,
    /// What the values are divided by, or why nothing can be.
    pub divisor: Result<Decimal, String>,
}

/// The highest version of each month of a calendar year, and their sum.
///
/// Read inside the caller's transaction, so a write is checked with what it
/// wrote.
async fn jahressumme(
    conn: &mut sqlx::PgConnection,
    tenant: &str,
    bezeichnung: &str,
    jahr: i32,
) -> Result<(i64, Option<Decimal>), sqlx::Error> {
    sqlx::query_as(
        "WITH hoechste AS (
             SELECT DISTINCT ON (monat) monat, werte FROM normprofil_monate
              WHERE tenant = $1 AND bezeichnung = $2 AND extract(year FROM monat) = $3
              ORDER BY monat, version DESC)
         SELECT (SELECT count(*) FROM hoechste),
                (SELECT sum(w) FROM hoechste, unnest(werte) AS w)",
    )
    .bind(tenant)
    .bind(bezeichnung)
    .bind(jahr)
    .fetch_one(conn)
    .await
}

/// The profiles `namen` for the month beginning `erster`. A name without values
/// for that month is absent from the answer.
///
/// # Errors
///
/// Propagates database errors.
pub async fn laden(
    pool: &PgPool,
    tenant: &str,
    namen: &[String],
    erster: Date,
) -> Result<BTreeMap<String, Normprofil>, sqlx::Error> {
    if namen.is_empty() {
        return Ok(BTreeMap::new());
    }
    let rows: Vec<(String, String, String, Vec<Decimal>)> = sqlx::query_as(
        "SELECT DISTINCT ON (p.bezeichnung) p.bezeichnung, p.zeitreihentyp, p.normierung, m.werte
           FROM normprofile p
           JOIN normprofil_monate m USING (tenant, bezeichnung)
          WHERE p.tenant = $1 AND p.bezeichnung = ANY($2) AND m.monat = $3
          ORDER BY p.bezeichnung, m.version DESC",
    )
    .bind(tenant)
    .bind(namen)
    .bind(erster)
    .fetch_all(pool)
    .await?;
    let mut conn = pool.acquire().await?;
    let mut out = BTreeMap::new();
    for (bezeichnung, zrt, normierung, werte) in rows {
        let (Some(zeitreihentyp), Some(normierung)) = (
            MaloZeitreihentyp::from_code(&zrt),
            Normierung::from_name(&normierung),
        ) else {
            return Err(sqlx::Error::Decode(
                format!("profile {bezeichnung}: {zrt} / {normierung}").into(),
            ));
        };
        let summe = if normierung == Normierung::Synthetisch {
            let (monate, summe) =
                jahressumme(&mut conn, tenant, &bezeichnung, erster.year()).await?;
            summe.filter(|_| monate == 12)
        } else {
            None
        };
        out.insert(
            bezeichnung,
            Normprofil {
                zeitreihentyp,
                normierung,
                werte,
                divisor: normierung.divisor(summe).map_err(|e| e.to_string()),
            },
        );
    }
    Ok(out)
}

/// `PUT /api/v1/mabis/profile/{bezeichnung}` body.
#[derive(Debug, serde::Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NormprofilRequest {
    /// `SLS`, `TLS`, `SES` or `TES`.
    #[schema(value_type = String)]
    pub zeitreihentyp: MaloZeitreihentyp,
    /// How the profile is normalised: `SYNTHETISCH`, `ANALYTISCH`,
    /// `PROFILSCHAR`, `ANHANG_D`, `REFERENZ_LEISTUNG` or `REFERENZ_ARBEIT`.
    #[schema(value_type = String)]
    pub normierung: Normierung,
    /// The version it was sent to the Lieferanten under (RFC 3339).
    #[serde(with = "time::serde::rfc3339")]
    pub version: OffsetDateTime,
    /// First day of the first month `werte` covers.
    pub ab: Date,
    /// One value per quarter-hour, whole calendar months on end.
    #[schema(value_type = Vec<String>)]
    pub werte: Vec<Decimal>,
}

/// What a calendar year of a profile holds, in the highest version of each month.
#[derive(Debug, serde::Serialize, serde::Deserialize, utoipa::ToSchema)]
pub struct Profiljahr {
    pub jahr: i32,
    /// How many of its months have values.
    pub monate: i64,
    /// The sum of those values.
    #[schema(value_type = Option<String>, format = "decimal")]
    pub summe: Option<Decimal>,
}

/// A stored version of a normiertes Profil.
#[derive(Debug, serde::Serialize, utoipa::ToSchema)]
pub struct NormprofilGespeichert {
    pub bezeichnung: String,
    #[serde(with = "time::serde::rfc3339")]
    pub version: OffsetDateTime,
    /// The first day of each month stored.
    pub monate: Vec<Date>,
    /// The calendar years these months belong to.
    pub jahre: Vec<Profiljahr>,
}

/// A normiertes Profil and the months it holds values for.
#[derive(Debug, serde::Serialize, serde::Deserialize, utoipa::ToSchema)]
pub struct NormprofilBestand {
    pub bezeichnung: String,
    #[schema(value_type = String)]
    pub zeitreihentyp: MaloZeitreihentyp,
    #[schema(value_type = String)]
    pub normierung: Normierung,
    pub jahre: Vec<Profiljahr>,
}

/// Every normiertes Profil of the tenant.
#[derive(Debug, serde::Serialize, utoipa::ToSchema)]
pub struct Normprofile {
    pub profile: Vec<NormprofilBestand>,
}

/// `PUT /api/v1/mabis/profile/{bezeichnung}` — store a version of a normiertes
/// Profil for one or more calendar months.
///
/// Zeitreihentyp and Normierung belong to the Bezeichnung: „Ändert sich das
/// Bilanzierungsverfahren …, der Zeitreihentyp … oder das Lastprofilverfahren …
/// eines normierten Profils ist ein neuer Bezeichner zu verwenden“ (Kap. 6.1,
/// S. 58).
#[utoipa::path(
    put,
    path = "/api/v1/mabis/profile/{bezeichnung}",
    tag = "mabis",
    params(
        ("bezeichnung" = String, Path, description = "The Code des normierten Profils, as the Marktlokationen's Lastprofil names it"),
    ),
    request_body = NormprofilRequest,
    responses(
        (status = 200, description = "Stored; the months, and what the year sums to", body = NormprofilGespeichert),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 409, description = "`profile_redefined`, or `version_not_higher` than a stored one", body = ApiError),
        (status = 422, description = "The values are no whole months, or `year_not_normalised`", body = ApiError),
    )
)]
pub async fn put_normprofil(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    State(state): State<ServerState>,
    Path(bezeichnung): Path<String>,
    Json(body): Json<NormprofilRequest>,
) -> ApiResult<Json<NormprofilGespeichert>> {
    let tenant = &state.cfg.tenant;
    authorize(&cedar, &claims, "write-mabis-profil", tenant)?;
    if !(1..=35).contains(&bezeichnung.len())
        || !bezeichnung.bytes().all(|b| b.is_ascii_alphanumeric())
    {
        return Err(ApiError::unprocessable(
            "bezeichnung is the Code des normierten Profils: 1 to 35 letters and digits",
        ));
    }
    if !body.normierung.gilt_fuer(body.zeitreihentyp) {
        return Err(ApiError::unprocessable(format!(
            "a profile of Zeitreihentyp {} is not normalised as {} (BK6-24-174 Anlage 3 Kap. 6.1.1)",
            body.zeitreihentyp,
            body.normierung.as_str()
        )));
    }
    if body.version.nanosecond() != 0 {
        return Err(ApiError::unprocessable(
            "version is stated in whole seconds, as the message carries it",
        ));
    }
    if body.ab.day() != 1 {
        return Err(ApiError::unprocessable(
            "ab must be the first day of a month",
        ));
    }
    if let Some(i) = body
        .werte
        .iter()
        .position(|w| w.is_sign_negative() && !w.is_zero())
    {
        return Err(ApiError::unprocessable(format!(
            "value {} is negative",
            i + 1
        )));
    }
    let monate = mako_mabis::in_monate(body.ab, &body.werte).map_err(|n| {
        ApiError::unprocessable(format!(
            "{n} values from {} are not whole calendar months; that month has {} quarter-hours",
            body.ab,
            mako_mabis::viertelstunden(body.ab)
        ))
    })?;

    let fehler = |e| internal("write a normiertes Profil", e);
    let mut tx = state.pool.begin().await.map_err(fehler)?;
    sqlx::query(
        "INSERT INTO normprofile (tenant, bezeichnung, zeitreihentyp, normierung)
         VALUES ($1, $2, $3, $4) ON CONFLICT DO NOTHING",
    )
    .bind(tenant)
    .bind(&bezeichnung)
    .bind(body.zeitreihentyp.as_str())
    .bind(body.normierung.as_str())
    .execute(&mut *tx)
    .await
    .map_err(fehler)?;
    // The row lock makes writes of one profile take turns, so two versions
    // cannot both pass the check below.
    let (zrt, normierung): (String, String) = sqlx::query_as(
        "SELECT zeitreihentyp, normierung FROM normprofile
          WHERE tenant = $1 AND bezeichnung = $2 FOR UPDATE",
    )
    .bind(tenant)
    .bind(&bezeichnung)
    .fetch_one(&mut *tx)
    .await
    .map_err(fehler)?;
    if (zrt.as_str(), normierung.as_str())
        != (body.zeitreihentyp.as_str(), body.normierung.as_str())
    {
        return Err(ApiError::conflict(format!(
            "{bezeichnung} is a profile of Zeitreihentyp {zrt}, normalised as {normierung}; \
             another procedure needs a new Bezeichnung (BK6-24-174 Anlage 3 Kap. 6.1)"
        ))
        .with_code("profile_redefined"));
    }
    for (monat, werte) in &monate {
        let geschrieben = sqlx::query(
            "INSERT INTO normprofil_monate (tenant, bezeichnung, monat, version, werte)
             SELECT $1, $2, $3, $4, $5
              WHERE NOT EXISTS (SELECT 1 FROM normprofil_monate
                                 WHERE tenant = $1 AND bezeichnung = $2 AND monat = $3
                                   AND version >= $4)",
        )
        .bind(tenant)
        .bind(&bezeichnung)
        .bind(monat)
        .bind(body.version)
        .bind(werte)
        .execute(&mut *tx)
        .await
        .map_err(fehler)?
        .rows_affected();
        if geschrieben == 0 {
            return Err(ApiError::conflict(format!(
                "{bezeichnung} already holds this or a higher version for the month of {monat}; \
                 new values take a higher one (BK6-24-174 Anlage 3 Kap. 6.1)"
            ))
            .with_code("version_not_higher"));
        }
    }
    let mut jahre = Vec::new();
    for jahr in body.ab.year()..=monate.last().map_or(body.ab, |(m, _)| *m).year() {
        let (vorhanden, summe) = jahressumme(&mut tx, tenant, &bezeichnung, jahr)
            .await
            .map_err(fehler)?;
        if vorhanden == 12
            && let Err(e) = body.normierung.divisor(summe)
        {
            return Err(
                ApiError::unprocessable(format!("{jahr}: {e}")).with_code("year_not_normalised")
            );
        }
        jahre.push(Profiljahr {
            jahr,
            monate: vorhanden,
            summe,
        });
    }
    tx.commit().await.map_err(fehler)?;
    Ok(Json(NormprofilGespeichert {
        bezeichnung,
        version: body.version,
        monate: monate.iter().map(|(m, _)| *m).collect(),
        jahre,
    }))
}

/// `GET /api/v1/mabis/profile` — the normierte Profile and the months of each
/// calendar year they hold values for.
#[utoipa::path(
    get,
    path = "/api/v1/mabis/profile",
    tag = "mabis",
    responses(
        (status = 200, description = "Every profile with its years", body = Normprofile),
        (status = 403, description = "Cedar refused the action", body = ApiError),
    )
)]
pub async fn list_normprofile(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    State(state): State<ServerState>,
) -> ApiResult<Json<Normprofile>> {
    authorize(&cedar, &claims, "read-mabis-run", &state.cfg.tenant)?;
    let profile: sqlx::types::Json<Vec<NormprofilBestand>> = sqlx::query_scalar(
        "WITH hoechste AS (
             SELECT DISTINCT ON (bezeichnung, monat) bezeichnung, monat, werte
               FROM normprofil_monate WHERE tenant = $1
              ORDER BY bezeichnung, monat, version DESC),
         jahre AS (
             SELECT bezeichnung, extract(year FROM monat)::int AS jahr, count(*) AS monate,
                    sum((SELECT sum(w) FROM unnest(werte) AS w)) AS summe
               FROM hoechste GROUP BY 1, 2)
         SELECT COALESCE(jsonb_agg(jsonb_build_object(
                    'bezeichnung', p.bezeichnung, 'zeitreihentyp', p.zeitreihentyp,
                    'normierung', p.normierung,
                    'jahre', (SELECT COALESCE(jsonb_agg(jsonb_build_object(
                                  'jahr', j.jahr, 'monate', j.monate, 'summe', j.summe::text)
                                  ORDER BY j.jahr), '[]'::jsonb)
                                FROM jahre j WHERE j.bezeichnung = p.bezeichnung))
                    ORDER BY p.bezeichnung), '[]'::jsonb)
           FROM normprofile p WHERE p.tenant = $1",
    )
    .bind(&state.cfg.tenant)
    .fetch_one(&state.pool)
    .await
    .map_err(|e| internal("list the normierte Profile", e))?;
    Ok(Json(Normprofile { profile: profile.0 }))
}
