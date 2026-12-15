//! NB Energiemix authority endpoints.
//!
//! Routes:
//!   PUT  /api/v1/energiemix/{nb_mp_id}               — NB publishes annual grid-area mix
//!   GET  /api/v1/energiemix/{nb_mp_id}               — LF/portald reads current mix
//!   GET  /api/v1/energiemix/{nb_mp_id}/history       — all years
//!
//! ## Regulatory context (§42 EnWG)
//!
//! The NB is the authoritative source for the renewable energy mix in their
//! grid area, derived from local EEG plant feed-in data. Lieferanten use this
//! for §42 Abs. 5 EnWG Reststrommix disclosure on customer bills and for
//! Ökostrom / green-tariff labelling in `productd`.
//!
//! ## Validation
//!
//! PUT body: `rubo4e::current::Energiemix` COM JSON (camelCase).
//! - Deserialized via rubo4e to validate `erzeugungsart` enum values.
//! - Re-serialised to canonical camelCase before storage.
//! - No `_typ` required (Energiemix is a COM, not a BO).
//!
//! ## Hard cut
//!
//! No version history in the API — GET always returns the most recent year.
//! `/history` returns all available years for audit purposes.

use axum::{
    Extension,
    extract::{Path, Query},
    http::StatusCode,
    response::IntoResponse,
};
use mako_service::ApiError;
use mako_service::Json;
use rubo4e::current::Energiemix;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use utoipa::IntoParams;

use std::sync::Arc;

use mako_service::cedar::CedarEnforcer;

use super::{Claims, Tenant, mdm_error};
use crate::pg::PgNbEnergiemixRepository;
use crate::pg::nb_energiemix::NbEnergiemixWrite;

// ── DTOs ─────────────────────────────────────────────────────────────────────

/// Query parameters for `GET /api/v1/energiemix/{nb_mp_id}`.
#[derive(Debug, Deserialize, IntoParams)]
pub struct NbEnergiemixQuery {
    /// Calendar year to fetch.  Defaults to the most recent available year.
    pub year: Option<i16>,
}

/// Request body for `PUT /api/v1/energiemix/{nb_mp_id}`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PutNbEnergiemixRequest {
    /// The BO4E `Energiemix`, crossing [the gate](mako_markt::bo4e::decode) as
    /// the request deserialises.
    ///
    /// Its strict-enum stage is what stops an unrecognised `erzeugungsart`
    /// decoding to `Unknown` and being published as a § 42 EnWG
    /// Stromkennzeichnung naming a source that does not exist.
    pub energiemix: mako_markt::bo4e::Bo4e<Energiemix>,
    /// Calendar year this mix is valid for.  Defaults to current year (UTC).
    pub gueltig_fuer: Option<i16>,
    /// Total EEG feed-in into this grid area in kWh (optional informational).
    pub eeg_einspeisung_kwh: Option<i64>,
    /// Total grid withdrawal (Gesamtentnahme) in kWh (optional informational).
    pub gesamtentnahme_kwh: Option<i64>,
}

/// Response body for `GET /api/v1/energiemix/{nb_mp_id}`.
#[derive(Debug, Serialize)]
pub struct NbEnergiemixResponse {
    pub nb_mp_id: String,
    pub gueltig_fuer: i16,
    pub energiemix: Energiemix,
    pub eeg_einspeisung_kwh: Option<i64>,
    pub gesamtentnahme_kwh: Option<i64>,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}

// ── Handlers ─────────────────────────────────────────────────────────────────

/// `PUT /api/v1/energiemix/{nb_mp_id}`
///
/// Publish or update the annual grid-area `Energiemix` for a Netzbetreiber.
///
/// Body: `{ "energiemix": <rubo4e::current::Energiemix COM JSON>, "gueltig_fuer": 2026 }`
///
/// Validation:
/// - `energiemix` is deserialized via rubo4e to validate all `Erzeugungsart` enum values.
/// - Re-serialised to canonical camelCase before storage.
/// - `gueltig_fuer` defaults to the current calendar year.
///
/// §42 EnWG: NB must disclose the renewable energy share in their grid area
/// to Lieferanten annually.  LFs incorporate this into their §42 Abs. 5
/// Reststrommix statement on customer bills.
#[utoipa::path(
    put,
    path = "/api/v1/energiemix/{nb_mp_id}",
    tag = "nb-energiemix",
    params(("nb_mp_id" = String, Path, description = "13-digit MP-ID of the Netzbetreiber")),
    request_body(content = serde_json::Value, description = "`PutNbEnergiemixRequest`"),
    responses(
        (status = 200, description = "OK", body = serde_json::Value),
        (status = 401, description = "No valid credentials", body = ApiError),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 422, description = "The request was refused; `code` names the rule", body = ApiError),
    )
)]
pub async fn put_nb_energiemix(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(Tenant(tenant)): Extension<Tenant>,
    Path(nb_mp_id): Path<String>,
    Json(req): Json<PutNbEnergiemixRequest>,
) -> impl IntoResponse {
    if enforcer
        .check(&claims.principal(), "write-energiemix", &tenant)
        .is_err()
    {
        return ApiError::forbidden("write-energiemix denied").into_response();
    }
    // The BO4E gate ran while the body deserialised (`Bo4e<Energiemix>`).
    // §42 Abs. 2 Nr. 2 EnWG completeness: the grid-area Reststrommix must carry
    // an energy-source breakdown that accounts for the whole supply. An empty
    // Energiemix satisfies neither the invoice nor the portal disclosure
    // obligation, so it is rejected here rather than stored as a hollow record.
    match req.energiemix.anteil.as_ref().filter(|a| !a.is_empty()) {
        None => {
            return ApiError::unprocessable(
                "§42 EnWG: Energiemix requires a non-empty `anteil[]` \
                              energy-source breakdown",
            )
            .into_response();
        }
        Some(anteile) => {
            let sum: rust_decimal::Decimal = anteile
                .iter()
                .filter_map(|h| h.anteil_prozent.as_ref())
                .copied()
                .sum();
            if (sum - rust_decimal::Decimal::from(100)).abs() > rust_decimal::Decimal::new(5, 1) {
                return ApiError::unprocessable(format!(
                    "§42 EnWG: Energiemix `anteil[]` shares sum to {sum} %, must be ~100 %"
                ))
                .into_response();
            }
        }
    }

    let canonical = match super::serialise_or_500(req.energiemix.get()) {
        Ok(v) => v,
        Err(e) => return e.into_response(),
    };

    // The § 42 EnWG disclosure year is a German calendar year; the column
    // default in the schema derives it the same way.
    let year = req
        .gueltig_fuer
        .unwrap_or_else(|| mako_fristen::heute().year() as i16);

    let repo = PgNbEnergiemixRepository::new(pool);
    let write = NbEnergiemixWrite {
        tenant: &tenant,
        nb_mp_id: &nb_mp_id,
        gueltig_fuer: year,
        energiemix: &canonical,
        eeg_einspeisung_kwh: req.eeg_einspeisung_kwh,
        gesamtentnahme_kwh: req.gesamtentnahme_kwh,
    };
    match repo.upsert(&write).await {
        Ok(()) => (
            StatusCode::OK,
            Json(serde_json::json!({
                "nb_mp_id": nb_mp_id,
                "gueltig_fuer": year,
                "message": "Energiemix stored",
            })),
        )
            .into_response(),
        Err(e) => mdm_error(e).into_response(),
    }
}

/// `GET /api/v1/energiemix/{nb_mp_id}`
///
/// Retrieve the current (or specific year's) grid-area `Energiemix` for a NB.
///
/// Used by:
/// - `productd` to attach NB Reststrommix to STROM products for §42 EnWG disclosure
/// - `portald` to display the local grid-area energy mix to customers
/// - `agentd` for grid sustainability analytics
#[utoipa::path(
    get,
    path = "/api/v1/energiemix/{nb_mp_id}",
    tag = "nb-energiemix",
    params(("nb_mp_id" = String, Path, description = "13-digit MP-ID of the Netzbetreiber"), NbEnergiemixQuery),
    extensions(("x-mcp" = json!({"tool":"get_nb_energiemix","level":"read","manual":true}))),
    responses(
        (status = 200, description = "OK", body = serde_json::Value),
        (status = 401, description = "No valid credentials", body = ApiError),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 404, description = "Not found", body = ApiError),
    )
)]
pub async fn get_nb_energiemix(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(Tenant(tenant)): Extension<Tenant>,
    Path(nb_mp_id): Path<String>,
    Query(q): Query<NbEnergiemixQuery>,
) -> impl IntoResponse {
    if enforcer
        .check(&claims.principal(), "read-energiemix", &tenant)
        .is_err()
    {
        return ApiError::forbidden("read-energiemix denied").into_response();
    }
    let record = match PgNbEnergiemixRepository::new(pool)
        .find(&tenant, &nb_mp_id, q.year)
        .await
    {
        Ok(Some(r)) => r,
        Ok(None) => return ApiError::NotFound.into_response(),
        Err(e) => return mdm_error(e).into_response(),
    };
    // A stored row can predate the current schema series, so a read is
    // drift-tolerant — but it says so. An *empty* Energiemix is a §42 EnWG
    // Stromkennzeichnung disclosure with no energy sources in it, served
    // with a 200 and no way to tell it from a genuine one.
    let typed: Energiemix = serde_json::from_value(record.energiemix).unwrap_or_else(|e| {
        tracing::error!(
            nb_mp_id = %nb_mp_id,
            error = %e,
            "schema drift: the stored Reststrommix is not a valid BO4E \
             Energiemix — re-PUT it; serving an empty disclosure"
        );
        Energiemix::default()
    });
    Json(NbEnergiemixResponse {
        nb_mp_id: record.nb_mp_id,
        gueltig_fuer: record.gueltig_fuer,
        energiemix: typed,
        eeg_einspeisung_kwh: record.eeg_einspeisung_kwh,
        gesamtentnahme_kwh: record.gesamtentnahme_kwh,
        updated_at: record.updated_at,
    })
    .into_response()
}

/// `GET /api/v1/energiemix/{nb_mp_id}/history`
///
/// Return all available years of grid-area Energiemix for a NB.
/// Used for audit and multi-year trend analysis.
#[utoipa::path(
    get,
    path = "/api/v1/energiemix/{nb_mp_id}/history",
    tag = "nb-energiemix",
    params(("nb_mp_id" = String, Path, description = "13-digit MP-ID of the Netzbetreiber")),
    responses(
        (status = 200, description = "OK", body = serde_json::Value),
        (status = 401, description = "No valid credentials", body = ApiError),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 404, description = "Not found", body = ApiError),
    )
)]
pub async fn get_nb_energiemix_history(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(Tenant(tenant)): Extension<Tenant>,
    Path(nb_mp_id): Path<String>,
) -> impl IntoResponse {
    if enforcer
        .check(&claims.principal(), "read-energiemix", &tenant)
        .is_err()
    {
        return ApiError::forbidden("read-energiemix denied").into_response();
    }
    match PgNbEnergiemixRepository::new(pool)
        .history(&tenant, &nb_mp_id)
        .await
    {
        Ok(rows) => {
            let items: Vec<serde_json::Value> = rows
                .into_iter()
                .map(|r| {
                    serde_json::json!({
                        "nb_mp_id":            r.nb_mp_id,
                        "gueltig_fuer":        r.gueltig_fuer,
                        "energiemix":          r.energiemix,
                        "eeg_einspeisung_kwh": r.eeg_einspeisung_kwh,
                        "gesamtentnahme_kwh":  r.gesamtentnahme_kwh,
                        "updated_at":          r.updated_at.format(&Rfc3339).unwrap_or_default(),
                    })
                })
                .collect();
            Json(serde_json::json!({ "nb_mp_id": nb_mp_id, "history": items })).into_response()
        }
        Err(e) => mdm_error(e).into_response(),
    }
}
