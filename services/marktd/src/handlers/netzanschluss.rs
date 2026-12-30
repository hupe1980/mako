//! The Netzanschlussbegehren register over HTTP. The two reads are also MCP
//! tools.

use std::sync::Arc;

use axum::{
    Extension,
    extract::{Path, Query},
    http::StatusCode,
};
use mako_service::{ApiError, ApiResult, Json, cedar::CedarEnforcer};
use serde::Deserialize;
use sqlx::PgPool;
use uuid::Uuid;

use super::{Claims, Tenant};
use crate::netzanschluss::{
    self, Begehren, BegehrenAntwort, BegehrenListe, Blick, Ereignis, NeuesBegehren,
};

/// How many days before its due date an answer counts as `faellig_bald`.
#[derive(Debug, Clone, Copy)]
pub struct Vorwarnung(pub u16);

/// The list's filter.
#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(deny_unknown_fields)]
pub struct Filter {
    /// Only Begehren on which an answer is still owed. Default `true`.
    #[serde(default = "ja")]
    pub offen: bool,
    /// How many to skip; a page holds 200.
    #[serde(default)]
    pub ab: u32,
}

const fn ja() -> bool {
    true
}

/// Record a Netzanschlussbegehren and open every answer owed on it.
#[utoipa::path(
    post,
    path = "/api/v1/netzanschluss/begehren",
    tag = "netzanschluss",
    request_body = NeuesBegehren,
    responses(
        (status = 201, description = "Recorded, with every answer owed", body = Begehren),
        (status = 403, description = "Needs the NB role", body = ApiError),
        (status = 409, description = "`begehren_existiert`: the reference is taken; `id` names the Begehren", body = ApiError),
        (status = 422, description = "The class or a window cannot be stated", body = ApiError),
    )
)]
pub async fn post_begehren(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(Tenant(tenant)): Extension<Tenant>,
    Extension(pool): Extension<PgPool>,
    Extension(Vorwarnung(tage)): Extension<Vorwarnung>,
    Json(body): Json<NeuesBegehren>,
) -> ApiResult<(StatusCode, Json<Begehren>)> {
    cedar
        .check(&claims.principal(), "write-netzanschluss", &tenant)
        .map_err(|e| ApiError::forbidden(e.to_string()))?;
    let id = netzanschluss::erfassen(&pool, &tenant, &body, mako_fristen::heute()).await?;
    let stand = netzanschluss::lesen(&pool, &tenant, id, Blick::jetzt(tage)).await?;
    Ok((StatusCode::CREATED, Json(stand)))
}

/// The Netzanschlussbegehren, the most urgent first, each with the answers owed
/// on it, their due dates and whether one is late.
#[utoipa::path(
    get,
    path = "/api/v1/netzanschluss/begehren",
    tag = "netzanschluss",
    params(Filter),
    extensions(("x-mcp" = json!({"tool":"list_netzanschlussbegehren","level":"read"}))),
    responses(
        (status = 200, description = "One page and the total", body = BegehrenListe),
        (status = 403, description = "Forbidden", body = ApiError),
    )
)]
pub async fn list_begehren(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(Tenant(tenant)): Extension<Tenant>,
    Extension(pool): Extension<PgPool>,
    Extension(Vorwarnung(tage)): Extension<Vorwarnung>,
    Query(filter): Query<Filter>,
) -> ApiResult<Json<BegehrenListe>> {
    cedar
        .check(&claims.principal(), "read-netzanschluss", &tenant)
        .map_err(|e| ApiError::forbidden(e.to_string()))?;
    netzanschluss::liste(
        &pool,
        &tenant,
        filter.offen,
        filter.ab.into(),
        Blick::jetzt(tage),
    )
    .await
    .map(Json)
}

/// One Netzanschlussbegehren with every answer owed on it.
#[utoipa::path(
    get,
    path = "/api/v1/netzanschluss/begehren/{id}",
    tag = "netzanschluss",
    params(("id" = Uuid, Path, description = "Id of the Begehren")),
    extensions(("x-mcp" = json!({"tool":"get_netzanschlussbegehren","level":"read"}))),
    responses(
        (status = 200, description = "The Begehren", body = Begehren),
        (status = 403, description = "Forbidden", body = ApiError),
        (status = 404, description = "Unknown id", body = ApiError),
    )
)]
pub async fn get_begehren(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(Tenant(tenant)): Extension<Tenant>,
    Extension(pool): Extension<PgPool>,
    Extension(Vorwarnung(tage)): Extension<Vorwarnung>,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<Begehren>> {
    cedar
        .check(&claims.principal(), "read-netzanschluss", &tenant)
        .map_err(|e| ApiError::forbidden(e.to_string()))?;
    netzanschluss::lesen(&pool, &tenant, id, Blick::jetzt(tage))
        .await
        .map(Json)
}

/// Record what happened to a Begehren: a window it starts is dated from it.
#[utoipa::path(
    post,
    path = "/api/v1/netzanschluss/begehren/{id}/ereignisse",
    tag = "netzanschluss",
    params(("id" = Uuid, Path, description = "Id of the Begehren")),
    request_body = Ereignis,
    responses(
        (status = 200, description = "The Begehren as it now stands", body = Begehren),
        (status = 403, description = "Needs the NB role", body = ApiError),
        (status = 404, description = "Unknown id", body = ApiError),
        (status = 409, description = "`zurueckgezogen`", body = ApiError),
        (status = 422, description = "`datum_ausserhalb`: before the Eingang or in the future", body = ApiError),
    )
)]
pub async fn post_ereignis(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(Tenant(tenant)): Extension<Tenant>,
    Extension(pool): Extension<PgPool>,
    Extension(Vorwarnung(tage)): Extension<Vorwarnung>,
    Path(id): Path<Uuid>,
    Json(body): Json<Ereignis>,
) -> ApiResult<Json<Begehren>> {
    cedar
        .check(&claims.principal(), "write-netzanschluss", &tenant)
        .map_err(|e| ApiError::forbidden(e.to_string()))?;
    netzanschluss::ereignis(&pool, &tenant, id, &body, mako_fristen::heute()).await?;
    netzanschluss::lesen(&pool, &tenant, id, Blick::jetzt(tage))
        .await
        .map(Json)
}

/// Record that an owed answer was sent. mako does not send it: the answer goes
/// out through the Netzbetreiber's portal or by post.
#[utoipa::path(
    post,
    path = "/api/v1/netzanschluss/begehren/{id}/antworten",
    tag = "netzanschluss",
    params(("id" = Uuid, Path, description = "Id of the Begehren")),
    request_body = BegehrenAntwort,
    responses(
        (status = 200, description = "The Begehren as it now stands", body = Begehren),
        (status = 403, description = "Needs the NB role", body = ApiError),
        (status = 404, description = "Unknown id", body = ApiError),
        (status = 409, description = "`pflicht_nicht_offen` or `zurueckgezogen`", body = ApiError),
        (status = 422, description = "`ergebnis_unvollstaendig` with `fehlende_nummern`, `pflicht_unbekannt` or `datum_ausserhalb`", body = ApiError),
    )
)]
pub async fn post_antwort(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(Tenant(tenant)): Extension<Tenant>,
    Extension(pool): Extension<PgPool>,
    Extension(Vorwarnung(tage)): Extension<Vorwarnung>,
    Path(id): Path<Uuid>,
    Json(body): Json<BegehrenAntwort>,
) -> ApiResult<Json<Begehren>> {
    cedar
        .check(&claims.principal(), "write-netzanschluss", &tenant)
        .map_err(|e| ApiError::forbidden(e.to_string()))?;
    netzanschluss::antwort(&pool, &tenant, id, &body, mako_fristen::heute()).await?;
    netzanschluss::lesen(&pool, &tenant, id, Blick::jetzt(tage))
        .await
        .map(Json)
}
