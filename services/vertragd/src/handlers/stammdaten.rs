//! GGV operators, § 41e Aggregatorverträge, and the outbound dead-letter queue.

use std::sync::Arc;

use axum::{
    Extension,
    extract::{Path, Query},
    http::StatusCode,
};
use mako_service::{ApiError, ApiResult, Json, oidc::Claims};
use serde::Deserialize;
use time::Date;
use uuid::Uuid;

use super::{CedarEnforcer, Ctx, authorize, is_exclusion_violation, ok};
use crate::{outbound, pg};

// ── GGV-Betreiber (§ 42b EnWG) ────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetGgvBetreiberRequest {
    /// The Kunde operating the community — the BG-7 buyer of its bundled
    /// Sammelrechnung.
    pub customer_id: Uuid,
}

/// `PUT /api/v1/ggv/{ggv_id}/betreiber` — record who operates a GGV.
///
/// The § 42b operator is a **Kunde**, not a Marktpartner: it has no MP-ID and
/// never appears in MaKo, but it is who the bundled GGV Sammelrechnung bills —
/// so the mapping from the operator-assigned `ggv_id` to a customer lives here,
/// beside every other buyer. Idempotent; a re-PUT moves the pointer.
#[utoipa::path(
    put,
    path = "/api/v1/ggv/{ggv_id}/betreiber",
    tag = "stammdaten",
    params(("ggv_id" = String, Path, description = "The GGV's id")),
    request_body(content = serde_json::Value, description = "`SetGgvBetreiberRequest`"),
    responses(
        (status = 204, description = "Done"),
        (status = 401, description = "No valid token", body = ApiError),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 404, body = ApiError),
        (status = 422, description = "A refusal naming the rule that decided", body = ApiError),
    )
)]
pub async fn put_ggv_betreiber(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(ctx): Extension<Arc<Ctx>>,
    Path(ggv_id): Path<String>,
    Json(req): Json<SetGgvBetreiberRequest>,
) -> ApiResult<StatusCode> {
    authorize(&enforcer, &claims, "write-stammdaten", ctx.tenant())?;
    if pg::upsert_ggv_betreiber(&ctx.pool, ctx.tenant(), &ggv_id, req.customer_id)
        .await
        .map_err(ApiError::Internal)?
    {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::NotFound)
    }
}

/// `GET /api/v1/ggv/{ggv_id}/betreiber` — the BG-7 buyer of the GGV bundle.
///
/// `404` until a Betreiber is recorded — billingd treats that as "no buyer
/// reachable" and its e-invoice findings say what is missing, exactly as an
/// unconfigured retail buyer does.
#[utoipa::path(
    get,
    path = "/api/v1/ggv/{ggv_id}/betreiber",
    tag = "stammdaten",
    params(("ggv_id" = String, Path, description = "The GGV's id")),
    responses(
        (status = 200, body = serde_json::Value),
        (status = 401, description = "No valid token", body = ApiError),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 404, body = ApiError),
    )
)]
pub async fn get_ggv_betreiber(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(ctx): Extension<Arc<Ctx>>,
    Path(ggv_id): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    authorize(&enforcer, &claims, "read-stammdaten", ctx.tenant())?;
    let re = pg::fetch_rechnungsempfaenger_by_ggv(&ctx.pool, &ggv_id, ctx.tenant())
        .await
        .map_err(ApiError::Internal)?
        .ok_or(ApiError::NotFound)?;
    ok(serde_json::json!({ "ggv_id": ggv_id, "rechnungsempfaenger": re }))
}

// ── Aggregatorverträge (§ 41e EnWG) ──────────────────────────────────────────

/// `PUT /api/v1/aggregatorvertraege/{sr_id}` — create or replace the § 41e
/// Aggregatorvertrag for a SteuerbareRessource.
///
/// Answers `409` when the validity window overlaps an existing contract for the
/// same resource: two simultaneously active Aggregatorverträge are not
/// representable, and the `agg_no_overlap` exclusion constraint is what says so.
#[utoipa::path(
    put,
    path = "/api/v1/aggregatorvertraege/{sr_id}",
    tag = "stammdaten",
    params(("sr_id" = String, Path, description = "The SteuerbareRessource's id")),
    request_body(content = serde_json::Value, description = "`UpsertAggregatorvertragInput`"),
    responses(
        (status = 200, body = serde_json::Value),
        (status = 401, description = "No valid token", body = ApiError),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 404, body = ApiError),
        (status = 422, description = "A refusal naming the rule that decided", body = ApiError),
    )
)]
pub async fn put_aggregatorvertrag(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(ctx): Extension<Arc<Ctx>>,
    Path(sr_id): Path<String>,
    Json(input): Json<pg::UpsertAggregatorvertragInput>,
) -> ApiResult<Json<serde_json::Value>> {
    authorize(&enforcer, &claims, "write-stammdaten", ctx.tenant())?;
    match pg::upsert_aggregatorvertrag(&ctx.pool, ctx.tenant(), &sr_id, &input).await {
        Ok(Some(id)) => ok(serde_json::json!({ "id": id })),
        Ok(None) => Err(
            ApiError::conflict("Customer unavailable or contract owner differs")
                .with_code("term_owner_conflict"),
        ),
        Err(e) if is_exclusion_violation(&e) => Err(ApiError::conflict(format!(
            "überlappender Aggregatorvertrag für SR {sr_id}"
        ))),
        Err(e) => Err(ApiError::Internal(e)),
    }
}

/// `GET /api/v1/messstellenvertraege/{melo_id}/{msb_mp_id}`
///
/// The Messstellenbetriebsvertrag the MSB holds at a Messlokation on `?on=`
/// (default today), plus the date a Kündigung received that day could take
/// effect.
///
/// `?on=` picks the contract as well as dating the answer: the same MSB may hold
/// successive contracts at one Messlokation, and the one that answers is the
/// latest to have begun by that day. An ended term still answers — `E_0200`
/// tells „bereits beendet" apart from „keine Zuordnung".
///
/// `processd` reads this to answer a WiM Kündigung MSB out of `E_0200`. A `404`
/// is **no contract** — the `ZC9` case; a `5xx` is a lookup that could not be
/// performed and must never be read as absence.
///
/// `?haushaltskunde=true` applies the § 309 Nr. 9 lit. c BGB one-month cap to
/// the contractual notice period.
#[utoipa::path(
    get,
    path = "/api/v1/messstellenvertraege/{melo_id}/{msb_mp_id}",
    tag = "stammdaten",
    params(("melo_id" = String, Path, description = "The Messlokations-ID"), ("msb_mp_id" = String, Path, description = "The MSB's MP-ID"), MessstellenvertragQuery),
    responses(
        (status = 200, body = serde_json::Value),
        (status = 401, description = "No valid token", body = ApiError),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 404, body = ApiError),
        (status = 422, description = "A refusal naming the rule that decided", body = ApiError),
    )
)]
pub async fn get_messstellenvertrag(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(ctx): Extension<Arc<Ctx>>,
    Path((melo_id, msb_mp_id)): Path<(String, String)>,
    Query(q): Query<MessstellenvertragQuery>,
) -> ApiResult<Json<serde_json::Value>> {
    authorize(&enforcer, &claims, "read-stammdaten", ctx.tenant())?;
    let on = q.on.unwrap_or_else(mako_fristen::heute);
    let row = pg::find_messstellenvertrag(&ctx.pool, ctx.tenant(), &melo_id, &msb_mp_id, on)
        .await
        .map_err(ApiError::Internal)?
        .ok_or(ApiError::NotFound)?;
    ok(row.view(on, q.haushaltskunde.unwrap_or(true)))
}

/// `PUT /api/v1/messstellenvertraege/{melo_id}/{msb_mp_id}`
///
/// Answers `409` when the term overlaps an existing contract for the same MSB
/// and Messlokation — two simultaneously active ones would let the Kündigung
/// answer depend on row order.
#[utoipa::path(
    put,
    path = "/api/v1/messstellenvertraege/{melo_id}/{msb_mp_id}",
    tag = "stammdaten",
    params(("melo_id" = String, Path, description = "The Messlokations-ID"), ("msb_mp_id" = String, Path, description = "The MSB's MP-ID")),
    request_body(content = serde_json::Value, description = "`UpsertMessstellenvertragInput`"),
    responses(
        (status = 200, body = serde_json::Value),
        (status = 401, description = "No valid token", body = ApiError),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 404, body = ApiError),
        (status = 422, description = "A refusal naming the rule that decided", body = ApiError),
    )
)]
pub async fn put_messstellenvertrag(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(ctx): Extension<Arc<Ctx>>,
    Path((melo_id, msb_mp_id)): Path<(String, String)>,
    Json(input): Json<pg::UpsertMessstellenvertragInput>,
) -> ApiResult<Json<serde_json::Value>> {
    authorize(&enforcer, &claims, "write-stammdaten", ctx.tenant())?;
    match pg::upsert_messstellenvertrag(&ctx.pool, ctx.tenant(), &melo_id, &msb_mp_id, &input).await
    {
        Ok(Some(id)) => ok(serde_json::json!({ "id": id })),
        Ok(None) => Err(
            ApiError::conflict("Customer unavailable or contract owner differs")
                .with_code("term_owner_conflict"),
        ),
        Err(e) if is_exclusion_violation(&e) => Err(ApiError::conflict(format!(
            "überlappender Messstellenvertrag für MeLo {melo_id}"
        ))),
        Err(e) => Err(ApiError::Internal(e)),
    }
}

#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct MessstellenvertragQuery {
    /// ISO 8601 date the contract is read as of and the next admissible
    /// Kündigungstermin is computed against; defaults to today.
    pub on: Option<Date>,
    /// Whether the Anschlussnutzer is a Haushaltskunde — decides the
    /// § 309 Nr. 9 lit. c BGB cap. Defaults to `true`, the protective reading.
    pub haushaltskunde: Option<bool>,
}

#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct AggregatorvertragQuery {
    pub sr_id: Option<String>,
    /// ISO 8601 date; defaults to today.
    pub on: Option<Date>,
}

/// `GET /api/v1/aggregatorvertraege`
///
/// With `?sr_id=…&on=YYYY-MM-DD`, returns the single contract in force for that
/// resource on that date (404 when none is) — the lookup `billingd` performs
/// when settling a dispatch.
#[utoipa::path(
    get,
    path = "/api/v1/aggregatorvertraege",
    tag = "stammdaten",
    params(AggregatorvertragQuery),
    responses(
        (status = 200, body = serde_json::Value),
        (status = 401, description = "No valid token", body = ApiError),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 422, description = "A refusal naming the rule that decided", body = ApiError),
    )
)]
pub async fn list_aggregatorvertraege(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(ctx): Extension<Arc<Ctx>>,
    Query(q): Query<AggregatorvertragQuery>,
) -> ApiResult<Json<serde_json::Value>> {
    authorize(&enforcer, &claims, "read-stammdaten", ctx.tenant())?;
    if let Some(sr_id) = q.sr_id {
        let on = q.on.unwrap_or_else(mako_fristen::heute);
        let row = pg::find_active_aggregatorvertrag(&ctx.pool, ctx.tenant(), &sr_id, on)
            .await
            .map_err(ApiError::Internal)?
            .ok_or(ApiError::NotFound)?;
        return ok(row);
    }
    let rows = pg::list_aggregatorvertraege(&ctx.pool, ctx.tenant())
        .await
        .map_err(ApiError::Internal)?;
    ok(serde_json::json!({ "count": rows.len(), "vertraege": rows }))
}

// ── Outbound dead-letter queue ────────────────────────────────────────────────

#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct DeadQuery {
    pub limit: Option<i64>,
}

/// `GET /api/v1/outbound/dead` — obligations the retries could not discharge.
///
/// A registration that never reached the NB or a Schlussablesung that was never
/// ordered is the operator's problem the moment the queue gives up on it, so it
/// has somewhere to be seen instead of only a log line.
#[utoipa::path(
    get,
    path = "/api/v1/outbound/dead",
    tag = "stammdaten",
    params(DeadQuery),
    responses(
        (status = 200, body = serde_json::Value),
        (status = 401, description = "No valid token", body = ApiError),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 422, description = "A refusal naming the rule that decided", body = ApiError),
    )
)]
pub async fn list_dead_tasks(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(ctx): Extension<Arc<Ctx>>,
    Query(q): Query<DeadQuery>,
) -> ApiResult<Json<serde_json::Value>> {
    authorize(&enforcer, &claims, "read-outbound-tasks", ctx.tenant())?;
    let rows = outbound::list_dead_lettered(
        &ctx.pool,
        ctx.tenant(),
        q.limit.unwrap_or(100).clamp(1, 500),
    )
    .await
    .map_err(ApiError::Internal)?;
    ok(serde_json::json!({ "count": rows.len(), "tasks": rows }))
}

/// `POST /api/v1/outbound/dead/{id}/retry` — queue a dead task again.
#[utoipa::path(
    post,
    path = "/api/v1/outbound/dead/{id}/retry",
    tag = "stammdaten",
    params(("id" = uuid::Uuid, Path, description = "The resource's id")),
    responses(
        (status = 200, body = serde_json::Value),
        (status = 401, description = "No valid token", body = ApiError),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 404, body = ApiError),
    )
)]
pub async fn retry_dead_task(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(ctx): Extension<Arc<Ctx>>,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<serde_json::Value>> {
    authorize(&enforcer, &claims, "retry-outbound-task", ctx.tenant())?;
    if outbound::retry_dead_lettered(&ctx.pool, ctx.tenant(), id)
        .await
        .map_err(ApiError::Internal)?
    {
        ok(serde_json::json!({ "id": id, "requeued": true }))
    } else {
        Err(ApiError::NotFound)
    }
}
