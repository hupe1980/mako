//! Redispatch without bilanzieller Ausgleich: the Aufwendungsersatz a VNB pays,
//! the quarterly Vorab-Information figures, and the cost the Erlösobergrenze
//! recognises (BNetzA BK8-26-001-A). The arithmetic is
//! [`grid_billing::bilanzausgleich`]'s.
//!
//! A quarter's figures are kept in versions, never overwritten: a correction
//! must show „die ursprünglich veröffentlichten Werte und die Korrekturen mit
//! Datum" (Rn. 173, S. 48). Each version holds the adjustments it was formed
//! from, because the VNB must prove on request when each Vorab-Information
//! arrived (Rn. 148, S. 41).

use std::sync::Arc;

use axum::{Extension, extract::Path};
use grid_billing::{
    Anpassung, Anwendungsbereich, Aufwendungsersatz, BillingError, Kostenanerkennung, Quartal,
    Quartalswerte, Viertelstunde, aufwendungsersatz, kostenanerkennung, quartalswerte,
};
use mako_service::{ApiError, ApiResult, Json, oidc::Claims};
use rubo4e::identifiers::TrId;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Row as _, postgres::PgRow};
use time::{Date, OffsetDateTime};

use crate::ausfallarbeit_api::check_size;
use crate::config::NetzbilanzConfig;
use crate::handlers::{Authz, authorize};

type Cfg = Extension<Arc<NetzbilanzConfig>>;

fn refused(error: BillingError) -> ApiError {
    ApiError::unprocessable(error.to_string()).with_code("bilanzausgleich_refused")
}

// ── Aufwendungsersatz ─────────────────────────────────────────────────────────

/// The quarter hours of one plant to settle.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AufwendungsersatzRequest {
    /// `am_verteilernetz`, `bilanzieller_ausgleich_durch_vnb`,
    /// `vermarktung_durch_uenb`, `nur_bahnstromnetz`: the facts of Tenorziffer 1.
    #[schema(value_type = Object)]
    anwendungsbereich: Anwendungsbereich,
    /// `beginn`, `ausfallarbeit_kwh`, `intraday` (`index`, `eur_mwh`) and
    /// `rebap_eur_mwh` per quarter hour.
    #[schema(value_type = Vec<Object>)]
    viertelstunden: Vec<Viertelstunde>,
}

/// `POST /api/v1/redispatch/aufwendungsersatz/compute`
///
/// Stateless. A positive `betrag_eur` is owed to the Anlagenbetreiber, a
/// negative one to the VNB.
///
/// # Errors
///
/// `422` outside the Festlegung's scope or period, and for a missing price.
#[utoipa::path(
    post,
    path = "/api/v1/redispatch/aufwendungsersatz/compute",
    tag = "redispatch",
    request_body = AufwendungsersatzRequest,
    responses(
        (status = 200, description = "The payment and its quarter hours", body = serde_json::Value),
        (status = 400, description = "Too many quarter hours", body = ApiError),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 422, description = "The settlement is refused", body = ApiError),
    )
)]
pub async fn post_aufwendungsersatz(
    claims: Claims,
    Extension(cedar): Authz,
    Extension(cfg): Cfg,
    Json(req): Json<AufwendungsersatzRequest>,
) -> ApiResult<Json<Aufwendungsersatz>> {
    authorize(&cedar, &claims, "compute-verguetung", &cfg.tenant)?;
    check_size(req.viertelstunden.len())?;
    aufwendungsersatz(req.anwendungsbereich, &req.viertelstunden)
        .map(Json)
        .map_err(refused)
}

// ── Quarterly figures ─────────────────────────────────────────────────────────

/// The adjustments of a quarter, and those adjoining it.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct QuartalRequest {
    /// `tr_id`, `von`, `bis`, `ausfallarbeit_kwh`,
    /// `vom_vorgelagerten_nb_angefordert` and `vorab_informationen` (when each
    /// notice reached the operator) per adjustment.
    #[schema(value_type = Vec<Object>)]
    pub anpassungen: Vec<Anpassung>,
}

/// One recorded version of a quarter's figures.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct QuartalVersion {
    /// Calendar year.
    pub jahr: i16,
    /// Quarter, 1–4.
    pub quartal: i16,
    /// 1 for the first figures, counted up by each correction.
    pub version: i32,
    /// When the version was recorded.
    #[serde(with = "time::serde::rfc3339")]
    pub erfasst_am: OffsetDateTime,
    /// Ausfallarbeit of the VNB's own measures in MWh.
    #[schema(value_type = String)]
    pub ausfallarbeit_mwh: Decimal,
    /// Of that, with a timely Vorab-Information.
    #[schema(value_type = String)]
    pub rechtzeitig_mwh: Decimal,
    /// 10 GWh or more: the figures must be published.
    pub veroeffentlichungspflichtig: bool,
    /// The last day to publish them (YYYY-MM-DD).
    pub veroeffentlichung_bis: String,
}

/// A version with the adjustments that prove it.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct QuartalNachweis {
    /// The figures.
    #[serde(flatten)]
    pub werte: QuartalVersion,
    /// The adjustments the figures were formed from.
    #[schema(value_type = Vec<Object>)]
    pub anpassungen: serde_json::Value,
}

fn werte(row: &PgRow) -> ApiResult<Quartalswerte> {
    let quarter = i8::try_from(row.try_get::<i16, _>("quarter")?).map_err(ApiError::internal)?;
    Ok(Quartalswerte {
        quartal: Quartal::new(row.try_get("year")?, quarter).map_err(ApiError::internal)?,
        ausfallarbeit_mwh: row.try_get("ausfallarbeit_mwh")?,
        rechtzeitig_mwh: row.try_get("rechtzeitig_mwh")?,
    })
}

fn version(row: &PgRow) -> ApiResult<QuartalVersion> {
    let werte = werte(row)?;
    Ok(QuartalVersion {
        jahr: werte.quartal.jahr(),
        quartal: werte.quartal.nummer().into(),
        version: row.try_get("version")?,
        erfasst_am: row.try_get("recorded_at")?,
        ausfallarbeit_mwh: werte.ausfallarbeit_mwh,
        rechtzeitig_mwh: werte.rechtzeitig_mwh,
        veroeffentlichungspflichtig: werte.veroeffentlichungspflichtig(),
        veroeffentlichung_bis: werte.quartal.veroeffentlichung_bis().to_string(),
    })
}

/// One spelling per content, so a repeated request is recognised as the same.
fn kanonisch(anpassungen: &mut [Anpassung]) {
    anpassungen.sort_unstable_by(|a, b| (&a.tr_id, a.von).cmp(&(&b.tr_id, b.von)));
    for a in anpassungen {
        a.ausfallarbeit_kwh = a.ausfallarbeit_kwh.normalize();
        a.vorab_informationen.sort_unstable();
        a.vorab_informationen.dedup();
    }
}

/// Record a quarter's figures as of `heute`: a new version, or the latest one
/// when it was formed from the same adjustments.
///
/// # Errors
///
/// `422` before the quarter has ended, for an invalid TR-ID and for adjustments
/// [`quartalswerte`] refuses.
pub async fn record_quartal(
    pool: &PgPool,
    tenant: &str,
    quartal: Quartal,
    mut anpassungen: Vec<Anpassung>,
    heute: Date,
) -> ApiResult<QuartalVersion> {
    if heute <= quartal.letzter_tag() {
        return Err(ApiError::unprocessable(format!(
            "the quarter ends on {}; its figures are incomplete until then",
            quartal.letzter_tag()
        ))
        .with_code("quarter_not_over"));
    }
    if let Some(a) = anpassungen
        .iter()
        .find(|a| a.tr_id.parse::<TrId>().is_err())
    {
        return Err(
            ApiError::unprocessable(format!("{:?} is not a TR-ID", a.tr_id))
                .with_code("invalid_tr_id"),
        );
    }
    kanonisch(&mut anpassungen);
    let werte = quartalswerte(quartal, &anpassungen).map_err(refused)?;
    let nachweis = serde_json::to_value(&anpassungen).map_err(ApiError::internal)?;

    let mut tx = pool.begin().await?;
    // Two corrections of one quarter queue here, so the second reads the first.
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!(
            "vorab_information/{tenant}/{}/{}",
            quartal.jahr(),
            quartal.nummer()
        ))
        .execute(&mut *tx)
        .await?;
    let latest = sqlx::query(
        "SELECT year, quarter, version, ausfallarbeit_mwh, rechtzeitig_mwh, recorded_at,
                adjustments = $4 AS unchanged
           FROM vorab_information_quarters
          WHERE tenant = $1 AND year = $2 AND quarter = $3
          ORDER BY version DESC
          LIMIT 1",
    )
    .bind(tenant)
    .bind(quartal.jahr())
    .bind(i16::from(quartal.nummer()))
    .bind(&nachweis)
    .fetch_optional(&mut *tx)
    .await?;
    let next = match &latest {
        Some(row) if row.try_get("unchanged")? => return version(row),
        Some(row) => row.try_get::<i32, _>("version")? + 1,
        None => 1,
    };
    let row = sqlx::query(
        "INSERT INTO vorab_information_quarters
             (tenant, year, quarter, version, ausfallarbeit_mwh, rechtzeitig_mwh, adjustments)
         VALUES ($1, $2, $3, $4, $5, $6, $7)
         RETURNING year, quarter, version, ausfallarbeit_mwh, rechtzeitig_mwh, recorded_at",
    )
    .bind(tenant)
    .bind(quartal.jahr())
    .bind(i16::from(quartal.nummer()))
    .bind(next)
    .bind(werte.ausfallarbeit_mwh)
    .bind(werte.rechtzeitig_mwh)
    .bind(&nachweis)
    .fetch_one(&mut *tx)
    .await?;
    let recorded = version(&row)?;
    tx.commit().await?;
    Ok(recorded)
}

/// `PUT /api/v1/redispatch/vorab-information/{year}/{quarter}`
///
/// Forms and records the quarter's figures. Different adjustments make a new
/// version; the same ones return the recorded version.
///
/// # Errors
///
/// `422` before the quarter has ended and for refused adjustments.
#[utoipa::path(
    put,
    path = "/api/v1/redispatch/vorab-information/{year}/{quarter}",
    tag = "redispatch",
    params(
        ("year" = i16, Path, description = "Calendar year, 2027 to 2031"),
        ("quarter" = i8, Path, description = "Quarter, 1 to 4"),
    ),
    request_body = QuartalRequest,
    responses(
        (status = 200, description = "The recorded version", body = QuartalVersion),
        (status = 400, description = "Too many adjustments", body = ApiError),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 422, description = "The figures are refused", body = ApiError),
    )
)]
pub async fn put_quartal(
    claims: Claims,
    Extension(cedar): Authz,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Cfg,
    Path((year, quarter)): Path<(i16, i8)>,
    Json(req): Json<QuartalRequest>,
) -> ApiResult<Json<QuartalVersion>> {
    authorize(&cedar, &claims, "record-vorab-information", &cfg.tenant)?;
    check_size(req.anpassungen.len())?;
    let quartal = Quartal::new(year, quarter).map_err(refused)?;
    record_quartal(
        &pool,
        &cfg.tenant,
        quartal,
        req.anpassungen,
        mako_fristen::heute(),
    )
    .await
    .map(Json)
}

/// `GET /api/v1/redispatch/vorab-information`
///
/// Every version of every quarter, newest quarter first: the published values
/// and their corrections with their dates.
///
/// # Errors
///
/// `403` when Cedar refuses the read.
#[utoipa::path(
    get,
    path = "/api/v1/redispatch/vorab-information",
    tag = "redispatch",
    responses(
        (status = 200, description = "The recorded versions", body = Vec<QuartalVersion>),
        (status = 403, description = "Cedar refused the action", body = ApiError),
    )
)]
pub async fn list_quartale(
    claims: Claims,
    Extension(cedar): Authz,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Cfg,
) -> ApiResult<Json<Vec<QuartalVersion>>> {
    authorize(&cedar, &claims, "read-kostenblatt", &cfg.tenant)?;
    sqlx::query(
        "SELECT year, quarter, version, ausfallarbeit_mwh, rechtzeitig_mwh, recorded_at
           FROM vorab_information_quarters
          WHERE tenant = $1
          ORDER BY year DESC, quarter DESC, version",
    )
    .bind(&cfg.tenant)
    .fetch_all(&pool)
    .await?
    .iter()
    .map(version)
    .collect::<ApiResult<_>>()
    .map(Json)
}

/// `GET /api/v1/redispatch/vorab-information/{year}/{quarter}`
///
/// The quarter's versions, each with its adjustments: the proof the
/// Regulierungsbehörde may ask for.
///
/// # Errors
///
/// `404` when nothing is recorded for the quarter.
#[utoipa::path(
    get,
    path = "/api/v1/redispatch/vorab-information/{year}/{quarter}",
    tag = "redispatch",
    params(
        ("year" = i16, Path, description = "Calendar year"),
        ("quarter" = i16, Path, description = "Quarter, 1 to 4"),
    ),
    responses(
        (status = 200, description = "The versions with their adjustments", body = Vec<QuartalNachweis>),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 404, description = "Nothing recorded for the quarter", body = ApiError),
    )
)]
pub async fn get_quartal(
    claims: Claims,
    Extension(cedar): Authz,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Cfg,
    Path((year, quarter)): Path<(i16, i16)>,
) -> ApiResult<Json<Vec<QuartalNachweis>>> {
    authorize(&cedar, &claims, "read-kostenblatt", &cfg.tenant)?;
    let rows = sqlx::query(
        "SELECT year, quarter, version, ausfallarbeit_mwh, rechtzeitig_mwh, recorded_at,
                adjustments
           FROM vorab_information_quarters
          WHERE tenant = $1 AND year = $2 AND quarter = $3
          ORDER BY version",
    )
    .bind(&cfg.tenant)
    .bind(year)
    .bind(quarter)
    .fetch_all(&pool)
    .await?;
    if rows.is_empty() {
        return Err(ApiError::not_found("no figures recorded for the quarter")
            .with_code("quarter_not_recorded"));
    }
    rows.iter()
        .map(|row| {
            Ok(QuartalNachweis {
                werte: version(row)?,
                anpassungen: row.try_get("adjustments")?,
            })
        })
        .collect::<ApiResult<_>>()
        .map(Json)
}

// ── Kostenanerkennung ─────────────────────────────────────────────────────────

/// What the year paid.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct KostenanerkennungRequest {
    /// The Aufwendungsersatz paid for the year in EUR, signed.
    #[schema(value_type = String)]
    pub aufwendungsersatz_eur: Decimal,
}

/// The year's recognised cost from the latest version of its four quarters.
///
/// # Errors
///
/// `422` when a quarter is not recorded.
pub async fn year_recognition(
    pool: &PgPool,
    tenant: &str,
    year: i16,
    aufwendungsersatz_eur: Decimal,
) -> ApiResult<Kostenanerkennung> {
    let quartale = sqlx::query(
        "SELECT DISTINCT ON (quarter) year, quarter, ausfallarbeit_mwh, rechtzeitig_mwh
           FROM vorab_information_quarters
          WHERE tenant = $1 AND year = $2
          ORDER BY quarter, version DESC",
    )
    .bind(tenant)
    .bind(year)
    .fetch_all(pool)
    .await?
    .iter()
    .map(werte)
    .collect::<ApiResult<Vec<_>>>()?;
    kostenanerkennung(year, &quartale, aufwendungsersatz_eur).map_err(refused)
}

/// `POST /api/v1/redispatch/kostenanerkennung/{year}/compute`
///
/// # Errors
///
/// `422` when a quarter of the year is not recorded, or outside 2027–2031.
#[utoipa::path(
    post,
    path = "/api/v1/redispatch/kostenanerkennung/{year}/compute",
    tag = "redispatch",
    params(("year" = i16, Path, description = "Calendar year, 2027 to 2031")),
    request_body = KostenanerkennungRequest,
    responses(
        (status = 200, description = "Tolerance, Selbstbehalt and recognised cost", body = serde_json::Value),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 422, description = "A quarter is missing", body = ApiError),
    )
)]
pub async fn post_kostenanerkennung(
    claims: Claims,
    Extension(cedar): Authz,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Cfg,
    Path(year): Path<i16>,
    Json(req): Json<KostenanerkennungRequest>,
) -> ApiResult<Json<Kostenanerkennung>> {
    authorize(&cedar, &claims, "compute-verguetung", &cfg.tenant)?;
    year_recognition(&pool, &cfg.tenant, year, req.aufwendungsersatz_eur)
        .await
        .map(Json)
}

#[cfg(test)]
mod tests;
