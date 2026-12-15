//! Authorised online read of a MaLo's dated Paket-ID and signed source.

use super::{Claims, Tenant};
use axum::{
    Extension,
    extract::{Path, Query},
};
use mako_service::{ApiError, ApiResult, Json, cedar::CedarEnforcer};
use std::sync::Arc;

/// Required instant query, shared in meaning with the MCP tool.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AtQuery {
    /// Requested RFC3339 instant.
    pub at: String,
}

/// Read effective Paket-ID state and its verifiable source.
#[utoipa::path(get, path = "/api/v1/malos/{id}/paket-id", tag = "malo",
    operation_id = "get_paket_id_at",
    params(("id" = String, Path), ("at" = String, Query, description = "Required RFC3339 instant")),
    extensions(("x-mcp" = json!({"tool":"get_paket_id_at","level":"read","manual":true}))),
    responses((status = 200, body = crate::reads::PaketIdAt, description = "Effective authoritative state"),
        (status = 403, description = "Missing read-utilmd-stammdaten"),
        (status = 404, description = "Unknown MaLo in this tenant"),
        (status = 422, description = "Invalid identifier or instant"))
)]
#[must_use = "a refused operator read must be handled"]
pub async fn get_paket_id_at(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<sqlx::PgPool>,
    Extension(Tenant(tenant)): Extension<Tenant>,
    Path(raw): Path<String>,
    query: Result<Query<AtQuery>, axum::extract::rejection::QueryRejection>,
) -> ApiResult<Json<crate::reads::PaketIdAt>> {
    enforcer
        .check(&claims.principal(), "read-utilmd-stammdaten", &tenant)
        .map_err(|e| ApiError::forbidden(e.to_string()))?;
    let Query(q) = query.map_err(|_| {
        ApiError::unprocessable("at requires an RFC3339 instant").with_code("invalid_instant")
    })?;
    crate::reads::paket_id_at(&pool, &tenant, &raw, &q.at)
        .await
        .map(Json)
}
