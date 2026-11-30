//! B2B framework contracts.

use std::sync::Arc;

use axum::{
    Extension,
    extract::{Path, Query},
    http::StatusCode,
};
use mako_service::{ApiError, ApiResult, Json, oidc::Claims};
use serde::Deserialize;
use uuid::Uuid;

use super::{CedarEnforcer, Ctx, authorize, ok, require_kunde};
use crate::{
    domain::{self, Vertragsart},
    events, pg,
};

/// `POST /api/v1/kunden/{id}/rahmenvertraege` — create a framework contract.
///
/// A Rahmenvertrag sets shared pricing, notice periods and billing terms for N
/// Versorgungsverträge below it — the model for portfolio customers with many
/// delivery points.
#[utoipa::path(
    post,
    path = "/api/v1/kunden/{id}/rahmenvertraege",
    tag = "rahmenvertraege",
    operation_id = "create_rahmenvertrag",
    params(("id" = uuid::Uuid, Path, description = "The resource's id")),
    request_body(content = serde_json::Value, description = "`CreateRahmenvertragInput`"),
    responses(
        (status = 201, body = serde_json::Value),
        (status = 401, description = "No valid token", body = ApiError),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 404, body = ApiError),
        (status = 422, description = "A refusal naming the rule that decided", body = ApiError),
    )
)]
pub async fn create(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(ctx): Extension<Arc<Ctx>>,
    Path(customer_id): Path<Uuid>,
    Json(input): Json<pg::CreateRahmenvertragInput>,
) -> ApiResult<(StatusCode, Json<serde_json::Value>)> {
    authorize(&enforcer, &claims, "create-rahmenvertrag", ctx.tenant())?;
    require_kunde(&ctx, customer_id).await?;
    let id = pg::insert_rahmenvertrag(&ctx.pool, customer_id, ctx.tenant(), &input)
        .await
        .map_err(ApiError::Internal)?;
    Ok((
        StatusCode::CREATED,
        Json(serde_json::json!({ "rahmenvertrag_id": id })),
    ))
}

#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ListQuery {
    pub status: Option<String>,
    pub limit: Option<i64>,
}

/// `GET /api/v1/rahmenvertraege` — operator list view.
#[utoipa::path(
    get,
    path = "/api/v1/rahmenvertraege",
    tag = "rahmenvertraege",
    operation_id = "list_rahmenvertraege",
    params(ListQuery),
    responses(
        (status = 200, body = serde_json::Value),
        (status = 401, description = "No valid token", body = ApiError),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 422, description = "A refusal naming the rule that decided", body = ApiError),
    )
)]
pub async fn list(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(ctx): Extension<Arc<Ctx>>,
    Query(q): Query<ListQuery>,
) -> ApiResult<Json<serde_json::Value>> {
    authorize(&enforcer, &claims, "read-rahmenvertrag", ctx.tenant())?;
    let rows = pg::list_all_rahmenvertraege(
        &ctx.pool,
        ctx.tenant(),
        q.status.as_deref(),
        q.limit.unwrap_or(100).clamp(1, 500),
    )
    .await
    .map_err(ApiError::Internal)?;
    ok(serde_json::json!({ "count": rows.len(), "rahmenvertraege": rows }))
}

/// `GET /api/v1/kunden/{id}/rahmenvertraege`
#[utoipa::path(
    get,
    path = "/api/v1/kunden/{id}/rahmenvertraege",
    tag = "rahmenvertraege",
    operation_id = "list_rahmenvertraege_by_kunde",
    params(("id" = uuid::Uuid, Path, description = "The resource's id")),
    responses(
        (status = 200, body = serde_json::Value),
        (status = 401, description = "No valid token", body = ApiError),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 404, body = ApiError),
    )
)]
pub async fn list_by_kunde(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(ctx): Extension<Arc<Ctx>>,
    Path(customer_id): Path<Uuid>,
) -> ApiResult<Json<serde_json::Value>> {
    authorize(&enforcer, &claims, "read-rahmenvertrag", ctx.tenant())?;
    require_kunde(&ctx, customer_id).await?;
    let rows = pg::list_rahmenvertraege_by_kunde(&ctx.pool, customer_id, ctx.tenant())
        .await
        .map_err(ApiError::Internal)?;
    ok(rows)
}

/// `GET /api/v1/rahmenvertraege/{id}` — with its child supply contracts.
#[utoipa::path(
    get,
    path = "/api/v1/rahmenvertraege/{id}",
    tag = "rahmenvertraege",
    operation_id = "get_rahmenvertrag",
    params(("id" = uuid::Uuid, Path, description = "The resource's id")),
    responses(
        (status = 200, body = serde_json::Value),
        (status = 401, description = "No valid token", body = ApiError),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 404, body = ApiError),
    )
)]
pub async fn get(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(ctx): Extension<Arc<Ctx>>,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<serde_json::Value>> {
    authorize(&enforcer, &claims, "read-rahmenvertrag", ctx.tenant())?;
    let rahmenvertrag = pg::fetch_rahmenvertrag(&ctx.pool, id, ctx.tenant())
        .await
        .map_err(ApiError::Internal)?
        .ok_or(ApiError::NotFound)?;
    let vertraege = pg::list_versorgungsvertraege_by_rahmenvertrag(&ctx.pool, id, ctx.tenant())
        .await
        .map_err(ApiError::Internal)?;
    ok(serde_json::json!({
        "rahmenvertrag": rahmenvertrag,
        "versorgungsvertraege": vertraege,
        "vertraege_count": vertraege.len(),
    }))
}

/// `GET /api/v1/rahmenvertraege/{id}/malos` — the sites a Sammelrechnung covers.
///
/// Each row carries the component's own `product_code`, which is what billingd
/// prices; the `rechnungsempfaenger` block is the **Rahmenvertrag holder**,
/// because a Sammelrechnung bills them rather than any one site's customer.
#[utoipa::path(
    get,
    path = "/api/v1/rahmenvertraege/{id}/malos",
    tag = "rahmenvertraege",
    operation_id = "list_rahmenvertrag_malos",
    params(("id" = uuid::Uuid, Path, description = "The resource's id")),
    responses(
        (status = 200, body = serde_json::Value),
        (status = 401, description = "No valid token", body = ApiError),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 404, body = ApiError),
    )
)]
pub async fn malos(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(ctx): Extension<Arc<Ctx>>,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<serde_json::Value>> {
    authorize(&enforcer, &claims, "read-rahmenvertrag", ctx.tenant())?;
    let rows = pg::list_rahmenvertrag_malos(&ctx.pool, id, ctx.tenant())
        .await
        .map_err(ApiError::Internal)?;
    // Best-effort: a missing Kunde must not fail the site enumeration a billing
    // run depends on; the invoice then falls back to its unaddressed buyer.
    let rechnungsempfaenger =
        match pg::fetch_rechnungsempfaenger_by_rahmenvertrag(&ctx.pool, id, ctx.tenant()).await {
            Ok(re) => re,
            Err(e) => {
                tracing::warn!(
                    rahmenvertrag_id = %id, error = %e,
                    "vertragd: BG-7 buyer lookup for the Rahmenvertrag failed",
                );
                None
            }
        };
    ok(serde_json::json!({
        "malos": rows,
        "rechnungsempfaenger": rechnungsempfaenger,
    }))
}

/// `POST /api/v1/rahmenvertraege/{id}/kuendigen` — cascade termination.
///
/// Terminates every live Versorgungsvertrag under the framework contract to the
/// same `lieferende`. Each child is checked against *its own* notice period —
/// the customer, the Vertragsart and the agreed period differ per site — so a
/// date that is lawful for most sites terminates those and reports the rest
/// rather than terminating none or terminating all unlawfully.
#[utoipa::path(
    post,
    path = "/api/v1/rahmenvertraege/{id}/kuendigen",
    tag = "rahmenvertraege",
    operation_id = "kuendigen_rahmenvertrag",
    params(("id" = uuid::Uuid, Path, description = "The resource's id")),
    request_body(content = serde_json::Value, description = "`KuendigungInput`"),
    responses(
        (status = 202, body = serde_json::Value),
        (status = 401, description = "No valid token", body = ApiError),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 404, body = ApiError),
        (status = 422, description = "A refusal naming the rule that decided", body = ApiError),
    )
)]
pub async fn kuendigen(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    Extension(ctx): Extension<Arc<Ctx>>,
    Path(rahmenvertrag_id): Path<Uuid>,
    Json(input): Json<pg::KuendigungInput>,
) -> ApiResult<(StatusCode, Json<serde_json::Value>)> {
    authorize(&enforcer, &claims, "kuendigen-rahmenvertrag", ctx.tenant())?;
    let rahmenvertrag = pg::fetch_rahmenvertrag(&ctx.pool, rahmenvertrag_id, ctx.tenant())
        .await
        .map_err(ApiError::Internal)?
        .ok_or(ApiError::NotFound)?;
    let vertraege =
        pg::list_versorgungsvertraege_by_rahmenvertrag(&ctx.pool, rahmenvertrag_id, ctx.tenant())
            .await
            .map_err(ApiError::Internal)?;
    if vertraege.is_empty() {
        return Err(ApiError::conflict(
            "keine laufenden Versorgungsverträge unter diesem Rahmenvertrag",
        ));
    }

    let today = mako_fristen::heute();
    let eingang = input.eingang.unwrap_or(today);
    if eingang > today {
        return Err(ApiError::unprocessable(
            "eingang liegt in der Zukunft — eine Kündigung kann nicht vorab zugehen",
        ));
    }

    let mut gekuendigt = Vec::new();
    let mut uebersprungen = Vec::new();
    let mut dispatched = 0usize;

    for v in &vertraege {
        if !matches!(v.status.as_str(), "AKTIV" | "TEILERFUELLUNG") {
            uebersprungen.push(serde_json::json!({
                "vertrag_id": v.id,
                "vertrags_nr": v.vertrags_nr,
                "grund": format!("Status '{}' ist nicht kündbar", v.status),
            }));
            continue;
        }
        let Some(kunde) = pg::fetch_kunde(&ctx.pool, v.customer_id, ctx.tenant())
            .await
            .map_err(ApiError::Internal)?
        else {
            uebersprungen.push(serde_json::json!({
                "vertrag_id": v.id,
                "grund": "Kunde nicht auffindbar",
            }));
            continue;
        };
        let frist = domain::kuendigungsfrist(
            eingang,
            Vertragsart::from_db(&v.vertragsart),
            kunde.haushaltskunde,
            input.grund,
            v.kuendigungsfrist_monate,
            input.preisanpassung_wirksam_zum,
        );
        if input.lieferende < frist.fruehestens {
            uebersprungen.push(serde_json::json!({
                "vertrag_id": v.id,
                "vertrags_nr": v.vertrags_nr,
                "grund": "lieferende liegt vor dem frühestmöglichen Kündigungstermin",
                "fruehestens": frist.fruehestens.to_string(),
                "frist": frist.frist,
                "rechtsgrundlage": frist.rechtsgrundlage,
            }));
            continue;
        }

        let mut tx = ctx.pool.begin().await.map_err(sqlx_err)?;
        let result = pg::kuendige_vertrag(&mut tx, v, &input, eingang)
            .await
            .map_err(ApiError::Internal)?;
        dispatched += result.dispatched.len();
        let ce = events::transition_event(
            &mut tx,
            ctx.tenant(),
            v.id,
            input.lieferende,
            if v.status == "AKTIV" {
                events::PreviousState::Active
            } else {
                events::PreviousState::PendingActive
            },
            events::Gekuendigt {
                vertrag_id: v.id,
                vertrags_nr: v.vertrags_nr.clone(),
                rahmenvertrag_id,
                rahmenvertrag_nr: rahmenvertrag.rahmenvertrag_nr.clone(),
                lieferende: input.lieferende.to_string(),
                grund: input.grund,
                rechtsgrundlage: frist.rechtsgrundlage,
                kuendigungsbestaetigung: events::Bestaetigung::zum(input.lieferende),
            },
        )
        .await
        .map_err(ApiError::Internal)?;
        mako_service::outbox::enqueue(&mut tx, &ce)
            .await
            .map_err(|e| ApiError::Internal(e.into()))?;
        pg::mark_kuendigung_bestaetigt(&mut *tx, v.id, ctx.tenant())
            .await
            .map_err(ApiError::Internal)?;
        tx.commit().await.map_err(sqlx_err)?;
        gekuendigt.push(v.id);
    }

    Ok((
        StatusCode::ACCEPTED,
        Json(serde_json::json!({
            "rahmenvertrag_id": rahmenvertrag_id,
            "lieferende": input.lieferende.to_string(),
            "vertraege_gesamt": vertraege.len(),
            "gekuendigt": gekuendigt.len(),
            "mako_dispatched": dispatched,
            "uebersprungen": uebersprungen.len(),
            "uebersprungen_details": uebersprungen,
        })),
    ))
}

fn sqlx_err(e: sqlx::Error) -> ApiError {
    ApiError::Internal(anyhow::Error::new(e))
}
