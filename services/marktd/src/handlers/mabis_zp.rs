//! `PUT /api/v1/bilanzierungsgebiete/{eic}/mabis-zp` and `GET /api/v1/mabis-zp`
//! — the MaBiS-Zählpunkt of each BK-SZR (Kategorie A).
//!
//! The Netzbetreiber files one BK-SZR per Bilanzierungsgebiet, Bilanzkreis and
//! Zeitreihentyp (BK6-24-174 Anlage 3 Tabelle 1, S. 8), each under the
//! MaBiS-Zählpunkt activated for that combination (Kap. 3.6 and 3.7,
//! S. 16–17). MSCONS 13003 states the Zählpunkt and nothing else about the
//! series, so a wrong one settles another Bilanzkreis and no check at the BIKO
//! can see it. `netzbilanzd` refuses a combination that has none.
//!
//! Strom only: Gas balances under GaBi Gas and has no MaBiS-Zählpunkt.
//!
//! ## Access control
//!
//! - `GET` — any authenticated caller in the same tenant (`netzbilanzd`, ERP)
//! - `PUT` — NB role only

use std::sync::Arc;

use axum::{
    Extension,
    extract::{Path, Query},
    http::StatusCode,
};
use mako_mabis::{BilanzierungsgebietId, BilanzkreisId, MabisZaehlpunktId, MaloZeitreihentyp};
use mako_markt::repository::MabisZpRecord;
use mako_service::cedar::CedarEnforcer;
use mako_service::{ApiError, ApiResult, Json};
use serde::{Deserialize, Serialize};
use time::Date;
use tracing::info;

use crate::handlers::{Claims, Tenant, mdm_error};
use crate::pg::PgMabisZpRepository;

/// Extension alias — concrete type so AFIT dispatches statically.
pub type MabisZpRepoExt = Arc<PgMabisZpRepository>;

// ── Request / response DTOs ───────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PutMabisZpBody {
    /// Bilanzkreis (EIC) the Zählpunkt was activated for.
    pub bilanzkreis: String,
    /// Zeitreihentyp code: `LGS`, `SLS`, `TLS`, `EGS`, `SES` or `TES`.
    pub zeitreihentyp: MaloZeitreihentyp,
    /// The 33-character Zählpunktbezeichnung filed as `LOC+172`.
    pub mabis_zp_id: String,
    /// First day the Zählpunkt is active, the first of a month.
    pub aktiviert_ab: Date,
    /// First day it is no longer active, the first of a month.
    #[serde(default)]
    pub deaktiviert_ab: Option<Date>,
    /// Origin of this entry: `"manual"` | `"erp"` | import name.
    #[serde(default = "default_source")]
    pub source: String,
}

fn default_source() -> String {
    "manual".to_owned()
}

#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(deny_unknown_fields)]
pub struct MabisZpQuery {
    /// Only the Zählpunkte active on this day (`YYYY-MM-DD`).
    #[param(value_type = Option<String>)]
    #[serde(default)]
    pub stichtag: Option<Date>,
}

#[derive(Debug, Serialize)]
pub struct MabisZpResponse {
    pub bilanzierungsgebiet: String,
    pub bilanzkreis: String,
    pub zeitreihentyp: String,
    pub mabis_zp_id: String,
    pub aktiviert_ab: Date,
    pub deaktiviert_ab: Option<Date>,
    pub source: String,
}

impl From<MabisZpRecord> for MabisZpResponse {
    fn from(r: MabisZpRecord) -> Self {
        Self {
            bilanzierungsgebiet: r.bilanzierungsgebiet,
            bilanzkreis: r.bilanzkreis,
            zeitreihentyp: r.zeitreihentyp,
            mabis_zp_id: r.mabis_zp_id,
            aktiviert_ab: r.aktiviert_ab,
            deaktiviert_ab: r.deaktiviert_ab,
            source: r.source,
        }
    }
}

// ── Handlers ──────────────────────────────────────────────────────────────────

/// `GET /api/v1/mabis-zp?stichtag=` — the tenant's MaBiS-Zählpunkte.
#[utoipa::path(
    get,
    path = "/api/v1/mabis-zp",
    tag = "mabis-zp",
    params(MabisZpQuery),
    responses(
        (status = 200, description = "OK", body = serde_json::Value),
        (status = 401, description = "No valid credentials", body = ApiError),
        (status = 403, description = "Cedar refused the action", body = ApiError),
    )
)]
pub async fn list_mabis_zp(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(repo): Extension<MabisZpRepoExt>,
    Extension(Tenant(tenant)): Extension<Tenant>,
    Query(q): Query<MabisZpQuery>,
) -> ApiResult<Json<Vec<MabisZpResponse>>> {
    enforcer
        .check(&claims.principal(), "read-mabis-zp", &tenant)
        .map_err(|e| ApiError::forbidden(e.to_string()))?;
    let recs = repo.list(&tenant, q.stichtag).await.map_err(mdm_error)?;
    Ok(Json(recs.into_iter().map(MabisZpResponse::from).collect()))
}

/// `PUT /api/v1/bilanzierungsgebiete/{eic}/mabis-zp` — record an activation.
///
/// Keyed on the Bilanzierungsgebiet, `bilanzkreis`, `zeitreihentyp` and
/// `aktiviert_ab`; a second call with the same four replaces the entry.
#[utoipa::path(
    put,
    path = "/api/v1/bilanzierungsgebiete/{eic}/mabis-zp",
    tag = "mabis-zp",
    params(("eic" = String, Path, description = "EIC of the Bilanzierungsgebiet")),
    request_body(content = serde_json::Value, description = "`PutMabisZpBody`"),
    responses(
        (status = 204, description = "Written"),
        (status = 401, description = "No valid credentials", body = ApiError),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 422, description = "An identifier, date or window is refused", body = ApiError),
    )
)]
pub async fn put_mabis_zp(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(repo): Extension<MabisZpRepoExt>,
    Extension(Tenant(tenant)): Extension<Tenant>,
    Path(eic): Path<String>,
    Json(body): Json<PutMabisZpBody>,
) -> ApiResult<StatusCode> {
    enforcer
        .check(&claims.principal(), "write-mabis-zp", &tenant)
        .map_err(|e| ApiError::forbidden(e.to_string()))?;

    let gebiet = BilanzierungsgebietId::new(&eic)
        .map_err(|e| ApiError::unprocessable(format!("Bilanzierungsgebiet {eic}: {e}")))?;
    let bilanzkreis = BilanzkreisId::new(&body.bilanzkreis)
        .map_err(|e| ApiError::unprocessable(format!("bilanzkreis: {e}")))?;
    let zp = MabisZaehlpunktId::new(body.mabis_zp_id.trim())
        .map_err(|e| ApiError::unprocessable(format!("mabis_zp_id: {e}")))?;
    if body.aktiviert_ab.day() != 1 || body.deaktiviert_ab.is_some_and(|d| d.day() != 1) {
        return Err(ApiError::unprocessable(
            "aktiviert_ab and deaktiviert_ab must be the first of a month \
             (BK6-24-174 Anlage 3 Kap. 3.7)",
        ));
    }

    repo.upsert(&MabisZpRecord {
        bilanzierungsgebiet: gebiet.as_ref().to_owned(),
        bilanzkreis: bilanzkreis.as_ref().to_owned(),
        zeitreihentyp: body.zeitreihentyp.as_str().to_owned(),
        mabis_zp_id: zp.as_str().to_owned(),
        aktiviert_ab: body.aktiviert_ab,
        deaktiviert_ab: body.deaktiviert_ab,
        source: body.source,
        tenant: tenant.clone(),
    })
    .await
    .map_err(mdm_error)?;
    info!(
        bilanzierungsgebiet = %gebiet, bilanzkreis = %bilanzkreis,
        zeitreihentyp = %body.zeitreihentyp, "marktd: MaBiS-Zählpunkt recorded"
    );
    Ok(StatusCode::NO_CONTENT)
}
