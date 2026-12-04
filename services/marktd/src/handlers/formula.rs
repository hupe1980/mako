//! A signed edmd revision creates the original market obligations. Reads return their frozen facts.
use super::{Claims, Tenant};
use axum::{
    Extension,
    body::Bytes,
    extract::Path,
    http::{HeaderMap, StatusCode},
};
use mako_service::{ApiError, ApiResult, Json, cedar::CedarEnforcer};
use sqlx::PgPool;
use std::sync::Arc;

#[derive(Clone)]
pub struct EdmdSecret(pub Option<String>);

#[utoipa::path(get, path="/api/v1/formula-obligations/{id}", tag="malo", params(("id"=uuid::Uuid,Path)),
    responses((status=200,description="Original NB formula obligation"),(status=404,description="Unknown obligation")))]
pub async fn get_obligation(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(Tenant(tenant)): Extension<Tenant>,
    Extension(pool): Extension<PgPool>,
    Path(id): Path<uuid::Uuid>,
) -> ApiResult<Json<serde_json::Value>> {
    cedar
        .check(&claims.principal(), "read-utilmd-stammdaten", &tenant)
        .map_err(|e| ApiError::forbidden(e.to_string()))?;
    sqlx::query_scalar(
        "SELECT jsonb_build_object('origin_id',o.origin_id,'origin',o.origin,'anchor',o.known_at,
        'msb_mp_id',d.msb_mp_id,'formula',r.formula)
        FROM formula_obligations d JOIN formula_origins o USING(tenant,origin_id)
        JOIN formula_revisions r USING(tenant,revision_id) WHERE d.tenant=$1 AND d.id=$2",
    )
    .bind(tenant)
    .bind(id)
    .fetch_optional(&pool)
    .await?
    .map(Json)
    .ok_or(ApiError::NotFound)
}

pub async fn receive_revision(
    Extension(EdmdSecret(secret)): Extension<EdmdSecret>,
    Extension(Tenant(tenant)): Extension<Tenant>,
    Extension(pool): Extension<PgPool>,
    headers: HeaderMap,
    body: Bytes,
) -> ApiResult<StatusCode> {
    let secret = secret
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| ApiError::unauthorized("no edmd revision signer configured"))?;
    let signed_id = mako_service::webhook::verify_configured_request(Some(secret), &headers, &body)
        .map_err(ApiError::from)?;
    let ce: mako_service::CloudEvent =
        serde_json::from_slice(&body).map_err(|e| ApiError::bad_request(e.to_string()))?;
    if signed_id.as_ref().map(|id| id.as_str()) != Some(ce.id.as_str())
        || ce.ce_type != mako_events::messwert::FORMULA_CHANGED
        || ce.source != mako_service::source("edmd", &tenant)
    {
        return Err(ApiError::unauthorized(
            "unexpected formula revision identity",
        ));
    }
    let id = uuid::Uuid::parse_str(&ce.id)
        .map_err(|_| ApiError::unprocessable("invalid revision ID"))?;
    let location = ce
        .subject
        .as_deref()
        .ok_or_else(|| ApiError::unprocessable("missing formula location"))?;
    if ce.data["virtual_malo_id"].as_str() != Some(location)
        || location.parse::<rubo4e::identifiers::MaloId>().is_err()
    {
        return Err(ApiError::unprocessable(
            "formula does not match the subject MaLo",
        ));
    }
    let start: time::Date = serde_json::from_value(ce.data["gueltig_ab"].clone())
        .map_err(|e| ApiError::unprocessable(e.to_string()))?;
    let end: Option<time::Date> = serde_json::from_value(ce.data["gueltig_bis"].clone())
        .map_err(|e| ApiError::unprocessable(e.to_string()))?;
    let mut tx = pool.begin().await?;
    crate::pg::formula::lock(&mut tx, &tenant).await?;
    let saved = sqlx::query("INSERT INTO formula_revisions(tenant,revision_id,location_id,known_at,valid_from,valid_to,formula)
        VALUES($1,$2,$3,$4,$5,$6,$7) ON CONFLICT(tenant,revision_id) DO UPDATE SET revision_id=EXCLUDED.revision_id
        WHERE (formula_revisions.location_id,formula_revisions.known_at,formula_revisions.formula)
        = (EXCLUDED.location_id,EXCLUDED.known_at,EXCLUDED.formula)")
        .bind(&tenant).bind(id).bind(location).bind(ce.time).bind(start).bind(end).bind(&ce.data).execute(&mut *tx).await?;
    if saved.rows_affected() == 0 {
        return Err(ApiError::conflict(
            "revision ID already names different formula evidence",
        ));
    }
    crate::pg::formula::record(
        &mut tx,
        &tenant,
        crate::pg::formula::Origin {
            id,
            location,
            known_at: ce.time,
            roster_date: mako_fristen::berlin_date(ce.time),
            kind: "formula_change",
            assigned_msb: None,
        },
    )
    .await?;
    tx.commit().await?;
    Ok(StatusCode::ACCEPTED)
}
