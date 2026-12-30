//! `GET|PUT /api/v1/malos/{malo_id}/bilanzierung[/history]` — the first-class,
//! temporal BO4E `Bilanzierung` resource (BO #3).
//!
//! The PUT body is a `Bo4e<Bilanzierung>`, so [the gate](mako_markt::bo4e::decode)
//! runs as `serde` deserialises it. The typed columns are derived from the
//! **typed** object and the **canonical round-trip** is persisted as JSONB —
//! never the request body, so a column cannot disagree with the document it
//! shadows. `?at=` resolves the Bilanzierung effective at a point in time.
//!
//! ## `aggregationszustaendigkeit` is a fourth column, not a fifth spelling
//!
//! `Aggregationsverantwortung` has two members — `UENB` and `VNB` — and in
//! e-mobility Modell 2 the Aggregationsverantwortung *ruht* (BDEW
//! Anwendungshilfe to BK6-20-160 § 1.6.2). Its wire encoding is an **absent**
//! field, which is indistinguishable from a payload that simply does not say.
//! So the state is read from the **pair** with `abwicklungsmodell`, by
//! `rubo4e`'s `Bilanzierung::aggregationszustaendigkeit()`, and stored beside
//! the raw value rather than instead of it.
//!
//! `GET /api/v1/bilanzierungen` lists what each Bilanzierung of a period says
//! about the Summenzeitreihe the energy belongs in; `netzbilanzd` forms its
//! BK-SZR from it.
//!
//! ## Access control
//! - `GET` — any authenticated caller in the same tenant
//! - `PUT` — NB/BKV role (`write-bilanzierung` Cedar action)

use std::sync::Arc;

use axum::{
    Extension,
    extract::{Path, Query},
    http::StatusCode,
    response::IntoResponse,
};
use mako_markt::bo4e::Bo4e;
use mako_markt::repository::{BilanzierungRecord, BilanzierungszuordnungRecord};
use mako_service::{ApiError, ApiResult, Json};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use time::format_description::well_known::{Iso8601, Rfc3339};
use tracing::info;

use mako_service::cedar::CedarEnforcer;

use crate::handlers::{Claims, Tenant, mdm_error};
use crate::pg::PgBilanzierungRepository;

/// Extension alias — concrete type so AFIT dispatches statically.
pub type BilanzierungRepoExt = Arc<PgBilanzierungRepository>;

#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct AtQuery {
    /// Point-in-time instant (RFC 3339) or date (`YYYY-MM-DD`). Defaults to now.
    pub at: Option<String>,
}

/// Parse an `?at=` value as an instant: RFC 3339 first, then a bare date
/// (interpreted at 00:00 UTC).
fn parse_at(s: &str) -> Result<OffsetDateTime, String> {
    if let Ok(dt) = OffsetDateTime::parse(s, &Rfc3339) {
        return Ok(dt);
    }
    time::Date::parse(s, &Iso8601::DEFAULT)
        .map(|d| d.midnight().assume_utc())
        .map_err(|e| format!("invalid `at` {s:?}: expected RFC 3339 or YYYY-MM-DD ({e})"))
}

/// `PUT /api/v1/malos/{malo_id}/bilanzierung` — upsert a BO4E Bilanzierung.
///
/// The body is a `Bo4e<Bilanzierung>`, so the gate — `_typ`, schema, strict
/// enums with their JSON-paths, BO4E rules — runs as `serde` deserialises it.
/// Every typed column is then derived from the **typed** object by
/// [`BilanzierungRecord::from_bo4e`], and what is stored is the canonical
/// round-trip rather than the request body.
#[utoipa::path(
    put,
    path = "/api/v1/malos/{malo_id}/bilanzierung",
    tag = "bilanzierung",
    params(("malo_id" = String, Path, description = "11-digit Marktlokations-ID")),
    request_body(content = serde_json::Value, description = "`Bo4e<rubo4e::current::Bilanzierung>`"),
    responses(
        (status = 204, description = "Written"),
        (status = 401, description = "No valid credentials", body = ApiError),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 422, description = "The request was refused; `code` names the rule", body = ApiError),
    )
)]
pub async fn put_bilanzierung(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(repo): Extension<BilanzierungRepoExt>,
    Extension(Tenant(tenant)): Extension<Tenant>,
    Path(malo_id): Path<String>,
    Json(bo): Json<Bo4e<rubo4e::current::Bilanzierung>>,
) -> ApiResult<StatusCode> {
    enforcer
        .check(&claims.principal(), "write-bilanzierung", &tenant)
        .map_err(|_| ApiError::Forbidden)?;

    let rec = BilanzierungRecord::from_bo4e(&tenant, &malo_id, &bo)
        .map_err(|e| ApiError::unprocessable(e.to_string()))?;

    info!(
        %malo_id,
        beginn = %rec.bilanzierungsbeginn,
        zustaendigkeit = rec.aggregationszustaendigkeit.as_deref().unwrap_or("-"),
        "marktd: upserting BO4E Bilanzierung"
    );
    repo.upsert(&rec).await.map_err(super::mdm_error)?;
    Ok(StatusCode::NO_CONTENT)
}

/// `GET /api/v1/malos/{malo_id}/bilanzierung?at=<rfc3339|date>` — point-in-time.
#[utoipa::path(
    get,
    path = "/api/v1/malos/{malo_id}/bilanzierung",
    tag = "bilanzierung",
    params(("malo_id" = String, Path, description = "11-digit Marktlokations-ID"), AtQuery),
    responses(
        (status = 200, description = "OK", body = serde_json::Value),
        (status = 401, description = "No valid credentials", body = ApiError),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 404, description = "Not found", body = ApiError),
    )
)]
pub async fn get_bilanzierung_at(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(repo): Extension<BilanzierungRepoExt>,
    Extension(Tenant(tenant)): Extension<Tenant>,
    Path(malo_id): Path<String>,
    Query(q): Query<AtQuery>,
) -> impl IntoResponse {
    if let Err(e) = enforcer.check(&claims.principal(), "read-bilanzierung", &tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    let at = match q.at.as_deref() {
        Some(s) => match parse_at(s) {
            Ok(dt) => dt,
            Err(reason) => {
                return ApiError::bad_request(reason).into_response();
            }
        },
        None => OffsetDateTime::now_utc(),
    };
    match repo.find_at(&tenant, &malo_id, at).await {
        Ok(Some(rec)) => Json(rec).into_response(),
        Ok(None) => ApiError::not_found("no Bilanzierung effective at this instant")
            .with_fields(serde_json::json!({
                "malo_id": malo_id,
                "at": at.format(&Rfc3339).unwrap_or_default(),
            }))
            .into_response(),
        Err(e) => mdm_error(e).into_response(),
    }
}

/// `GET /api/v1/malos/{malo_id}/bilanzierung/history` — full temporal history.
#[utoipa::path(
    get,
    path = "/api/v1/malos/{malo_id}/bilanzierung/history",
    tag = "bilanzierung",
    params(("malo_id" = String, Path, description = "11-digit Marktlokations-ID")),
    responses(
        (status = 200, description = "OK", body = serde_json::Value),
        (status = 401, description = "No valid credentials", body = ApiError),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 404, description = "Not found", body = ApiError),
    )
)]
pub async fn get_bilanzierung_history(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(repo): Extension<BilanzierungRepoExt>,
    Extension(Tenant(tenant)): Extension<Tenant>,
    Path(malo_id): Path<String>,
) -> impl IntoResponse {
    if let Err(e) = enforcer.check(&claims.principal(), "read-bilanzierung", &tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    match repo.history(&tenant, &malo_id).await {
        Ok(rows) => {
            Json(serde_json::json!({ "malo_id": malo_id, "history": rows })).into_response()
        }
        Err(e) => mdm_error(e).into_response(),
    }
}

/// Most MaLos one page of [`list_bilanzierungen`] holds.
const MAX_MALOS: i64 = 5_000;

#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(deny_unknown_fields)]
pub struct BilanzierungenQuery {
    /// Start of the period (RFC 3339), inclusive.
    #[param(value_type = String)]
    #[serde(with = "time::serde::rfc3339")]
    pub von: OffsetDateTime,
    /// End of the period (RFC 3339), exclusive.
    #[param(value_type = String)]
    #[serde(with = "time::serde::rfc3339")]
    pub bis: OffsetDateTime,
    /// The `weiter` of the previous page.
    #[serde(default)]
    pub nach: Option<String>,
    /// MaLos per page (default and at most 5000).
    #[serde(default)]
    pub limit: Option<i64>,
}

/// One page of [`list_bilanzierungen`].
#[derive(Debug, Serialize)]
pub struct BilanzierungenResponse {
    /// By MaLo and start; the rows of one MaLo are never split.
    pub bilanzierungen: Vec<BilanzierungszuordnungRecord>,
    /// `nach` of the next page, `null` on the last one.
    pub weiter: Option<String>,
}

/// `GET /api/v1/bilanzierungen?von=&bis=` — the Strom Bilanzierungen in force
/// at some instant of the period.
#[utoipa::path(
    get,
    path = "/api/v1/bilanzierungen",
    tag = "bilanzierung",
    params(BilanzierungenQuery),
    responses(
        (status = 200, description = "A page of Bilanzierungen", body = serde_json::Value),
        (status = 400, description = "A parameter does not parse", body = ApiError),
        (status = 401, description = "No valid credentials", body = ApiError),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 422, description = "The period is empty", body = ApiError),
    )
)]
pub async fn list_bilanzierungen(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(repo): Extension<BilanzierungRepoExt>,
    Extension(Tenant(tenant)): Extension<Tenant>,
    Query(q): Query<BilanzierungenQuery>,
) -> ApiResult<Json<BilanzierungenResponse>> {
    enforcer
        .check(&claims.principal(), "read-bilanzierung", &tenant)
        .map_err(|_| ApiError::Forbidden)?;
    if q.bis <= q.von {
        return Err(ApiError::unprocessable("bis must be after von"));
    }
    let limit = q.limit.unwrap_or(MAX_MALOS).clamp(1, MAX_MALOS);
    // One MaLo more than the page holds: whether it exists says whether the
    // list goes on.
    let mut rows = repo
        .zuordnungen(&tenant, q.von, q.bis, q.nach.as_deref(), limit + 1)
        .await
        .map_err(mdm_error)?;
    let mut malos: Vec<String> = rows.iter().map(|r| r.malo_id.clone()).collect();
    malos.dedup();
    let page = usize::try_from(limit).unwrap_or(usize::MAX);
    let weiter = (malos.len() > page).then(|| malos[page - 1].clone());
    if let Some(last) = &weiter {
        rows.retain(|r| r.malo_id <= *last);
    }
    Ok(Json(BilanzierungenResponse {
        bilanzierungen: rows,
        weiter,
    }))
}
