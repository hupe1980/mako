//! `GET|PUT /api/v1/melos/{melo_id}/msb` — the per-Messlokation dated MSB
//! timeline (WiM Teil 2 UC 4.1.1 historical Werteanfrage routing).
//!
//! A historical Werteanfrage must be addressed to the MSB that served the MeLo
//! **at the requested period**. MaLo-level MSB data (rollenzuordnungen,
//! versorgungsstatus) cannot answer this when a MaLo bundles MeLos with
//! divergent MSB history, so this per-MeLo timeline is the authoritative source.
//!
//! ## Access control
//!
//! - `GET` — any authenticated caller in the same tenant
//! - `PUT` — MSB/NB role (`write-melo-msb` Cedar action)

use mako_service::ApiError;
use std::sync::Arc;

use axum::{
    Extension,
    extract::{Path, Query},
    http::StatusCode,
    response::IntoResponse,
};
use mako_service::Json;
use serde::Deserialize;
use tracing::info;

use mako_service::cedar::CedarEnforcer;

use crate::handlers::{Claims, Tenant, mdm_error};
use crate::pg::PgMeloMsbRepository;

/// Extension alias — concrete type so AFIT dispatches statically.
pub type MeloMsbRepoExt = Arc<PgMeloMsbRepository>;

#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct MsbAtQuery {
    /// Point-in-time date (ISO `YYYY-MM-DD`). Defaults to today.
    pub at: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PutMeloMsbBody {
    /// GLN of the Messstellenbetreiber.
    pub msb_mp_id: String,
    /// Assignment start (ISO `YYYY-MM-DD`).
    pub valid_from: String,
    /// Which kind of MSB it is — the role a UTILMD `CAV+Z91` names.
    #[serde(default)]
    pub msb_rolle: Option<mako_markt::utilmd_stammdaten::MsbRolle>,
    /// On which footing it operates the Messstelle (`CAV+Z91` DE 7110).
    #[serde(default)]
    pub grundlage: Option<mako_markt::utilmd_stammdaten::MsbGrundlage>,
    /// MP-ID of the grundzuständiger MSB for the Messlokation (`CAV+ZF0`).
    #[serde(default)]
    pub gmsb_mp_id: Option<String>,
}

/// `GET /api/v1/melos/{melo_id}/msb?at=YYYY-MM-DD` — the MSB responsible on a date.
#[utoipa::path(
    get,
    path = "/api/v1/melos/{melo_id}/msb",
    tag = "melo-msb",
    params(("melo_id" = String, Path, description = "33-character Messlokations-ID"), MsbAtQuery),
    responses(
        (status = 200, description = "OK", body = serde_json::Value),
        (status = 401, description = "No valid credentials", body = ApiError),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 404, description = "Not found", body = ApiError),
    )
)]
pub async fn get_melo_msb_at(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(repo): Extension<MeloMsbRepoExt>,
    Extension(Tenant(tenant)): Extension<Tenant>,
    Path(melo_id): Path<String>,
    Query(q): Query<MsbAtQuery>,
) -> impl IntoResponse {
    if let Err(e) = enforcer.check(&claims.principal(), "read-melo-msb", &tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    let at = match q.at.as_deref() {
        Some(s) => match mako_service::dates::parse_iso_date("at", s) {
            Ok(d) => d,
            Err(e) => return mako_service::ApiError::from(e).into_response(),
        },
        None => mako_fristen::heute(),
    };
    match repo.find_msb_at(&tenant, &melo_id, at).await {
        Ok(Some(msb_mp_id)) => Json(serde_json::json!({
            "melo_id": melo_id,
            "at": at.to_string(),
            "msb_mp_id": msb_mp_id,
        }))
        .into_response(),
        Ok(None) => ApiError::not_found("no MSB assignment covers this date")
            .with_fields(serde_json::json!({ "melo_id": melo_id, "at": at.to_string() }))
            .into_response(),
        Err(e) => mdm_error(e).into_response(),
    }
}

/// `GET /api/v1/melos/{melo_id}/msb/history` — full dated MSB timeline.
#[utoipa::path(
    get,
    path = "/api/v1/melos/{melo_id}/msb/history",
    tag = "melo-msb",
    params(("melo_id" = String, Path, description = "33-character Messlokations-ID")),
    responses(
        (status = 200, description = "OK", body = serde_json::Value),
        (status = 401, description = "No valid credentials", body = ApiError),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 404, description = "Not found", body = ApiError),
    )
)]
pub async fn get_melo_msb_history(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(repo): Extension<MeloMsbRepoExt>,
    Extension(Tenant(tenant)): Extension<Tenant>,
    Path(melo_id): Path<String>,
) -> impl IntoResponse {
    if let Err(e) = enforcer.check(&claims.principal(), "read-melo-msb", &tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    match repo.history(&tenant, &melo_id).await {
        Ok(rows) => {
            Json(serde_json::json!({ "melo_id": melo_id, "history": rows })).into_response()
        }
        Err(e) => mdm_error(e).into_response(),
    }
}

/// `PUT /api/v1/melos/{melo_id}/msb` — record a new dated MSB assignment.
#[utoipa::path(
    put,
    path = "/api/v1/melos/{melo_id}/msb",
    tag = "melo-msb",
    params(("melo_id" = String, Path, description = "33-character Messlokations-ID")),
    request_body(content = serde_json::Value, description = "`PutMeloMsbBody`"),
    responses(
        (status = 204, description = "Written"),
        (status = 401, description = "No valid credentials", body = ApiError),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 422, description = "The request was refused; `code` names the rule", body = ApiError),
    )
)]
pub async fn put_melo_msb(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(repo): Extension<MeloMsbRepoExt>,
    Extension(Tenant(tenant)): Extension<Tenant>,
    Path(melo_id): Path<String>,
    Json(body): Json<PutMeloMsbBody>,
) -> impl IntoResponse {
    if let Err(e) = enforcer.check(&claims.principal(), "write-melo-msb", &tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    let valid_from = match mako_service::dates::parse_iso_date("valid_from", &body.valid_from) {
        Ok(d) => d,
        Err(e) => return mako_service::ApiError::from(e).into_response(),
    };
    info!(%melo_id, msb_mp_id = %body.msb_mp_id, %valid_from, "marktd: assigning MSB to MeLo");
    let details = crate::pg::MsbDetails {
        source: None,
        rolle: body.msb_rolle,
        grundlage: body.grundlage,
        gmsb_mp_id: body.gmsb_mp_id.as_deref(),
    };
    match repo
        .assign_msb_with(&tenant, &melo_id, &body.msb_mp_id, valid_from, details)
        .await
    {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => mdm_error(e).into_response(),
    }
}
