//! §20b EnWG Netzzugangsplattform — request registry API.
//!
//! Projection of §20b requests (Zählpunktanordnung, Verrechnungskonzept,
//! §42c-Vereinbarungs-Registrierung) submitted through the makod `netzzugang`
//! adapter. makod upserts the record when a command is accepted and advances
//! its status after outbox delivery; the operator (or, once one exists, the
//! platform's answer channel) sets the final `bestaetigt`/`abgelehnt` state.
//!
//! Every write increments the record's optimistic-locking `version` (returned
//! in all responses); the status PATCH accepts an optional `expected_version`
//! and fails with a version-conflict problem response on mismatch.
//!
//! Every state change emits `de.mako.markt.netzzugang.antrag.updated`.

use mako_service::ApiError;
use std::sync::Arc;

use axum::{
    Extension,
    extract::{Path, Query},
    http::StatusCode,
    response::IntoResponse,
};
use mako_markt::repository::{NetzzugangAntrag, NetzzugangStatus};
use mako_service::Json;
use mako_service::cedar::CedarEnforcer;
use serde::Deserialize;
use utoipa::ToSchema;
use uuid::Uuid;

use super::{Claims, IntoMdmResponse as _, Tenant};

/// Injected `Arc<PgNetzzugangRepository>`.
pub type NetzzugangRepoExt = Arc<crate::pg::PgNetzzugangRepository>;
/// Enqueue `de.mako.markt.netzzugang.antrag.updated` on the write's transaction and
/// commit both, so the request never changes without its event.
async fn emit_and_commit(
    mut tx: sqlx::Transaction<'_, sqlx::Postgres>,
    tenant: &str,
    subject: String,
    data: crate::events::records::GridAccessUpdated,
) -> Result<(), sqlx::Error> {
    let evt = crate::events::typed_market_event(tenant, subject, &data, Default::default())
        .map_err(|e| sqlx::Error::Encode(Box::new(e)))?;
    crate::outbox::enqueue(&mut tx, &evt).await?;
    tx.commit().await
}

fn antrag_event(rec: &NetzzugangAntrag, version: i64) -> crate::events::records::GridAccessUpdated {
    crate::events::records::GridAccessUpdated {
        antrag_id: rec.id.to_string(),
        antrag_typ: rec.antrag_typ,
        aktion: rec.aktion,
        netzanschluss_id: rec.netzanschluss_id.clone(),
        nb_mp_id: rec.nb_mp_id.clone(),
        status: rec.status,
        platform_ref: rec.platform_ref.clone(),
        version,
    }
}

/// `PUT /api/v1/netzzugang/antraege` — upsert a request (makod adapter).
#[utoipa::path(
    put,
    path = "/api/v1/netzzugang/antraege",
    tag = "netzzugang",
    request_body = serde_json::Value,
    responses(
        (status = 200, description = "Upserted; returns id and version"),
        (status = 400, description = "Missing netzanschluss_id / nb_mp_id"),
        (status = 403, description = "Missing write-netzzugang scope"),
    )
)]
pub async fn upsert_antrag(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(Tenant(tenant)): Extension<Tenant>,
    Extension(pool): Extension<sqlx::PgPool>,
    Json(mut rec): Json<NetzzugangAntrag>,
) -> impl IntoResponse {
    if let Err(e) = cedar.check(&claims.principal(), "write-netzzugang", &tenant) {
        tracing::warn!(error = %e, "marktd: Cedar denied write-netzzugang");
        return ApiError::forbidden("write-netzzugang denied").into_response();
    }
    rec.tenant = tenant.clone();
    if rec.netzanschluss_id.trim().is_empty() || rec.nb_mp_id.trim().is_empty() {
        return ApiError::bad_request("netzanschluss_id and nb_mp_id are required").into_response();
    }
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(e) => return ApiError::internal(e).into_response(),
    };
    match crate::pg::PgNetzzugangRepository::upsert_tx(&mut tx, &rec).await {
        Ok((id, version)) => {
            rec.id = id;
            if let Err(e) =
                emit_and_commit(tx, &tenant, id.to_string(), antrag_event(&rec, version)).await
            {
                return ApiError::internal(anyhow::Error::from(e).context(format!(
                    "netzzugang: durable enqueue for Netzzugangsantrag {id}"
                )))
                .into_response();
            }
            (
                StatusCode::OK,
                Json(serde_json::json!({ "id": id, "version": version })),
            )
                .into_response()
        }
        Err(e) => e.into_response(),
    }
}

#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ListQuery {
    #[serde(default)]
    #[param(value_type = Option<String>)]
    pub status: Option<NetzzugangStatus>,
    #[serde(default)]
    pub netzanschluss_id: Option<String>,
}

/// `GET /api/v1/netzzugang/antraege` — list requests.
#[utoipa::path(
    get,
    path = "/api/v1/netzzugang/antraege",
    tag = "netzzugang",
    params(
        ("status" = Option<String>, Query, description = "Filter by lifecycle status"),
        ("netzanschluss_id" = Option<String>, Query, description = "Filter by Netzanschluss"),
    ),
    responses(
        (status = 200, description = "Requests incl. version, newest first"),
        (status = 403, description = "Missing read-netzzugang scope"),
    )
)]
pub async fn list_antraege(
    claims: Claims,
    Extension(repo): Extension<NetzzugangRepoExt>,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(Tenant(tenant)): Extension<Tenant>,
    Query(q): Query<ListQuery>,
) -> impl IntoResponse {
    if let Err(e) = cedar.check(&claims.principal(), "read-netzzugang", &tenant) {
        tracing::warn!(error = %e, "marktd: Cedar denied read-netzzugang");
        return ApiError::forbidden("read-netzzugang denied").into_response();
    }
    match repo
        .list(&tenant, q.status, q.netzanschluss_id.as_deref())
        .await
    {
        Ok(rows) => (StatusCode::OK, Json(serde_json::json!({ "data": rows }))).into_response(),
        Err(e) => e.into_response(),
    }
}

/// `GET /api/v1/netzzugang/antraege/{id}` — fetch a request.
#[utoipa::path(
    get,
    path = "/api/v1/netzzugang/antraege/{id}",
    tag = "netzzugang",
    params(("id" = Uuid, Path, description = "Request id")),
    responses(
        (status = 200, description = "The request incl. version"),
        (status = 403, description = "Missing read-netzzugang scope"),
        (status = 404, description = "Unknown id"),
    )
)]
pub async fn get_antrag(
    claims: Claims,
    Extension(repo): Extension<NetzzugangRepoExt>,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(Tenant(tenant)): Extension<Tenant>,
    Path(id): Path<Uuid>,
) -> impl IntoResponse {
    if let Err(e) = cedar.check(&claims.principal(), "read-netzzugang", &tenant) {
        tracing::warn!(error = %e, "marktd: Cedar denied read-netzzugang");
        return ApiError::forbidden("read-netzzugang denied").into_response();
    }
    match repo.get(&tenant, id).await {
        Ok(Some(rec)) => (StatusCode::OK, Json(serde_json::json!({ "data": rec }))).into_response(),
        Ok(None) => {
            ApiError::not_found(format!("Netzzugangsantrag {id} not found")).into_response()
        }
        Err(e) => e.into_response(),
    }
}

#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct StatusBody {
    /// Target lifecycle state.
    #[schema(value_type = String)]
    pub status: NetzzugangStatus,
    /// Platform reference, once known.
    #[serde(default)]
    pub platform_ref: Option<String>,
    /// Optimistic-locking guard: the version the caller last read. When
    /// supplied and stale, the update fails with a version-conflict problem
    /// response instead of overwriting.
    #[serde(default)]
    pub expected_version: Option<i64>,
}

/// `PATCH /api/v1/netzzugang/antraege/{id}/status` — advance the lifecycle.
///
/// Used by the makod sender (`uebermittelt`/`fehlgeschlagen`) and by the
/// operator or answer channel (`bestaetigt`/`abgelehnt`).
#[utoipa::path(
    patch,
    path = "/api/v1/netzzugang/antraege/{id}/status",
    tag = "netzzugang",
    params(("id" = Uuid, Path, description = "Request id")),
    request_body = StatusBody,
    responses(
        (status = 200, description = "Updated request incl. new version"),
        (status = 403, description = "Missing write-netzzugang scope"),
        (status = 404, description = "Unknown id"),
        (status = 412, description = "expected_version does not match the stored version"),
    )
)]
pub async fn set_antrag_status(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(Tenant(tenant)): Extension<Tenant>,
    Extension(pool): Extension<sqlx::PgPool>,
    Path(id): Path<Uuid>,
    Json(body): Json<StatusBody>,
) -> impl IntoResponse {
    if let Err(e) = cedar.check(&claims.principal(), "write-netzzugang", &tenant) {
        tracing::warn!(error = %e, "marktd: Cedar denied write-netzzugang");
        return ApiError::forbidden("write-netzzugang denied").into_response();
    }
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(e) => return ApiError::internal(e).into_response(),
    };
    match crate::pg::PgNetzzugangRepository::set_status_tx(
        &mut tx,
        &tenant,
        id,
        body.status,
        body.platform_ref,
        body.expected_version,
    )
    .await
    {
        Ok(Some(rec)) => {
            if let Err(e) = emit_and_commit(
                tx,
                &tenant,
                id.to_string(),
                antrag_event(&rec.antrag, rec.version),
            )
            .await
            {
                return ApiError::internal(anyhow::Error::from(e).context(format!(
                    "netzzugang: durable enqueue for Netzzugangsantrag {id}"
                )))
                .into_response();
            }
            (StatusCode::OK, Json(serde_json::json!({ "data": rec }))).into_response()
        }
        Ok(None) => {
            ApiError::not_found(format!("Netzzugangsantrag {id} not found")).into_response()
        }
        Err(e) => e.into_response(),
    }
}
