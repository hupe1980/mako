//! HTTP handlers of the `sperr` module.
//!
//! Every route is authenticated (`Claims`) **and** authorized (Cedar);
//! `tests/it/sperr/authorization_guard.rs` pins both. Authentication alone would let a
//! valid token from any tenant order a disconnection in this operator's name.

use axum::{
    Extension,
    extract::{Path, Query},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use mako_service::Json;
use mako_service::cedar::CedarEnforcer;
use mako_service::oidc::Claims;
use mako_service::{ApiError, ApiResult};
use serde::Deserialize;
use sqlx::PgPool;
use std::sync::Arc;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::sperr::{
    Makod, Tenant,
    auswahl::SperrOrderDetail,
    events,
    ingest::Notiz,
    model::{OrderStatus, OrderStatus as Status, Responsible, Schritt},
    pg::{
        self, Cancelled, CreateOrderRequest, EXECUTED_AFTER_CANCEL, ExternalRefTaken, Outcome,
        RefSet, Reported, SperrOrderRow, SperrOrderView, Vermerkt, cancel_order_pg,
        create_order_pg, fetch_order_pg, list_orders_pg, report_outcome, set_external_ref,
        stats_pg, validate_external_ref,
    },
};

/// Stable `code` of a report or a cancel that reached an order no longer
/// pending.
const ORDER_NOT_PENDING: &str = "order_not_pending";
/// Stable `code` of an `external_ref` another order already carries.
const EXTERNAL_REF_TAKEN: &str = "external_ref_taken";
/// Stable `code` of a field report on an order the Lieferant has no answer to.
const ORDER_NOT_ANSWERED: &str = "order_not_answered";
/// Stable `code` of an answer nobody waits for: the order is an operator's own,
/// or already answered.
const NO_ANSWER_OWED: &str = "no_answer_owed";
/// Stable `code` of a code or remark the Sparte's Entscheidungsbaum refuses.
const ANSWER_REFUSED: &str = "answer_not_in_tree";
/// Stable `code` of a report on a visit the order already counts.
const VISIT_ALREADY_REPORTED: &str = "visit_already_reported";
/// Stable `code` of an execution reported ahead of its time.
const EXECUTED_AT_IN_FUTURE: &str = "executed_at_in_future";
/// Stable `code` of an execution reported before the Lieferant issued the order.
const EXECUTED_AT_BEFORE_ORDER: &str = "executed_at_before_order";
/// Stable `code` of a reason longer than the IFTSTA carries.
const REASON_TOO_LONG: &str = "reason_too_long";
/// Stable `code` of a withdrawal while makod still has to take the outcome.
const REPORT_UNDER_WAY: &str = "report_under_way";
/// Stable `code` of an operator's cancel on the Lieferant's order.
const ORDER_FROM_MARKET: &str = "order_from_market";

fn rfc3339(at: Option<OffsetDateTime>) -> Option<String> {
    at.and_then(|t| {
        t.format(&time::format_description::well_known::Rfc3339)
            .ok()
    })
}

/// `409 order_not_pending`, with what the order became and when the act
/// happened — the answer to „which came first".
fn not_pending(status: Status, executed_at: Option<OffsetDateTime>) -> ApiError {
    ApiError::conflict_with(
        ORDER_NOT_PENDING,
        format!("the order is {} and no longer pending", status.as_str()),
        serde_json::json!({
            "status": status.as_str(),
            "executed_at": rfc3339(executed_at),
        }),
    )
}

fn external_ref_taken() -> ApiError {
    ApiError::conflict("another order already carries this external_ref")
        .with_code(EXTERNAL_REF_TAKEN)
}

#[derive(Debug, Deserialize)]
pub struct OrdersQuery {
    /// `pending` | `rejected` | `executed` | `failed` | `cancelled`.
    pub status: Option<String>,
    /// Only orders whose next step this is.
    pub schritt: Option<Schritt>,
    pub malo_id: Option<String>,
    /// The order that carries this `external_ref`.
    pub external_ref: Option<String>,
    pub limit: Option<i64>,
    /// Only orders the field team may carry out now: confirmed to the
    /// Lieferant with no Stornierung waiting, and the requested execution date
    /// has arrived or the order names none (an Entsperrauftrag).
    ///
    /// This is the field-dispatch list, and it measures the **Lieferant's** date
    /// (`DTM+203 Ausführungsdatum` or `DTM+469 frühestes Startdatum`): when the
    /// LF wanted the work done. The regulatory window — 6 WT after the
    /// frühestmöglicher Sperrtermin (GPKE Teil 2 Kap. 3.5.1.2 Nr. 1,
    /// [`crate::sperr::pg::AUSFUEHRUNG_WERKTAGE`]) — is a different question and is
    /// reported separately as `frist_ueberschritten` on `/stats`.
    #[serde(default)]
    pub due: bool,
}

/// `POST /api/v1/sperr-orders`
#[utoipa::path(
    post,
    path = "/api/v1/sperr-orders",
    tag = "sperr",
    request_body = CreateOrderRequest,
    responses(
        (status = 201, description = "The order's id", body = serde_json::Value),
        (status = 403, description = "Cedar `create-sperr-order` refused", body = ApiError),
        (status = 409, description = "An order for this process already exists, or `external_ref_taken`", body = ApiError),
        (status = 422, description = "The order fails its validation", body = ApiError),
    ),
)]
pub async fn create_order(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(Tenant(tenant)): Extension<Tenant>,
    Json(req): Json<CreateOrderRequest>,
) -> ApiResult<Response> {
    if let Err(e) = cedar.check(&claims.principal(), "create-sperr-order", &tenant) {
        return Err(ApiError::forbidden(e.to_string()));
    }
    req.validate().map_err(ApiError::unprocessable)?;
    let created = match create_order_pg(&pool, &tenant, &req).await {
        Err(e) if e.is::<ExternalRefTaken>() => return Err(external_ref_taken()),
        Err(e) if e.is::<super::pg::SperrterminOutOfRange>() => {
            return Err(
                ApiError::unprocessable(e.to_string()).with_code("sperrtermin_nicht_berechenbar")
            );
        }
        other => other?,
    };
    let Some(id) = created else {
        // A duplicate is not a failure: the order already exists and the field
        // team already has it.
        return Err(ApiError::conflict(
            "an order for this process already exists",
        ));
    };
    Ok((StatusCode::CREATED, Json(serde_json::json!({ "id": id }))).into_response())
}

/// A page of the queue, what is due first on top.
#[derive(Debug, serde::Serialize, utoipa::ToSchema)]
pub struct SperrOrderPage {
    pub orders: Vec<SperrOrderView>,
    /// More orders match than the page holds.
    pub saturated: bool,
}

/// `GET /api/v1/sperr-orders`
#[utoipa::path(
    get,
    path = "/api/v1/sperr-orders",
    tag = "sperr",
    params(("status" = Option<String>, Query, description = "`pending`, `rejected`, `executed`, `failed` or `cancelled`"), ("schritt" = Option<Schritt>, Query, description = "Only orders whose next step this is: `stornierung`, `antwort`, `ausfuehrung` or `bericht`"), ("malo_id" = Option<String>, Query, description = "One Marktlokation"), ("external_ref" = Option<String>, Query, description = "The order that carries this reference of the executing system"), ("limit" = Option<i64>, Query, description = "1–1000; 100 when absent"), ("due" = Option<bool>, Query, description = "Only orders the field team may carry out now: confirmed, no Stornierung waiting, and the requested date has arrived or the order names none")),
    extensions(("x-mcp" = json!({"tool":"list_sperr_orders","level":"read","manual":true}))),
    responses(
        (status = 200, description = "The orders, the earliest Frist of a next step first, closed ones last", body = SperrOrderPage),
        (status = 400, description = "An unknown status or step", body = ApiError),
        (status = 403, description = "Cedar `read-sperr-order` refused", body = ApiError),
    ),
)]
pub async fn list_orders(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(Tenant(tenant)): Extension<Tenant>,
    Extension(lesart): Extension<crate::sperr::Lesart>,
    Query(q): Query<OrdersQuery>,
) -> ApiResult<Json<SperrOrderPage>> {
    if let Err(e) = cedar.check(&claims.principal(), "read-sperr-order", &tenant) {
        return Err(ApiError::forbidden(e.to_string()));
    }
    // An unknown status is a client error, not a filter that quietly matches
    // nothing and looks like "no work outstanding".
    let status = q
        .status
        .as_deref()
        .map(str::parse::<OrderStatus>)
        .transpose()
        .map_err(ApiError::bad_request)?;
    let seite = list_orders_pg(
        &pool,
        &tenant,
        &pg::Auswahl {
            status,
            schritt: q.schritt,
            malo_id: q.malo_id.as_deref(),
            external_ref: q.external_ref.as_deref(),
            due: q.due,
        },
        q.limit.unwrap_or(100).clamp(1, 1000),
    )
    .await?;
    Ok(Json(SperrOrderPage {
        orders: seite
            .orders
            .into_iter()
            .map(|r| SperrOrderView::new(r, &lesart.0))
            .collect(),
        saturated: seite.saturated,
    }))
}

/// `GET /api/v1/sperr-orders/{id}`
#[utoipa::path(
    get,
    path = "/api/v1/sperr-orders/{id}",
    tag = "sperr",
    params(("id" = uuid::Uuid, Path, description = "The order id")),
    extensions(("x-mcp" = json!({"tool":"get_sperr_order","level":"read","manual":true}))),
    responses(
        (status = 200, description = "The order, and what the caller may do about it", body = SperrOrderDetail),
        (status = 403, description = "Cedar `read-sperr-order` refused", body = ApiError),
        (status = 404, description = "No such order", body = ApiError),
    ),
)]
pub async fn get_order(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(Tenant(tenant)): Extension<Tenant>,
    Extension(lesart): Extension<crate::sperr::Lesart>,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<SperrOrderDetail>> {
    if let Err(e) = cedar.check(&claims.principal(), "read-sperr-order", &tenant) {
        return Err(ApiError::forbidden(e.to_string()));
    }
    aktueller_stand(&pool, id, &tenant, &lesart, &cedar, &claims).await
}

/// The non-binding range of the individual costs, in EUR.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct KostenspanneRequest {
    /// `MOA+Z02`, a decimal string.
    pub mindestbetrag: String,
    /// `MOA+Z03`, a decimal string.
    pub hoechstbetrag: String,
}

/// The individual costs `A09` of a Sperrauftrag announces.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct KostenRequest {
    /// `SG27 FTX+ABO` — how the costs come about.
    pub beschreibung: String,
    pub spanne: Option<KostenspanneRequest>,
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AnswerRequest {
    /// The code of `E_0470` / `E_0497` (Strom) or `E_1000` / `E_1004` (Gas). It
    /// decides between Bestätigung and Ablehnung.
    pub antwortcode: String,
    /// The reason, required beside the codes whose tree asks for it (`A05` of a
    /// Sperrauftrag, `A99`) and refused beside any other.
    pub bemerkung: Option<String>,
    /// Required beside `A09` of a Sperrauftrag and refused beside any other.
    pub kosten: Option<KostenRequest>,
}

/// What the order has come to, as the Stornierung trees ask for it.
pub(super) const fn auftragsstand(status: Status) -> mako_engine::sperrung_nb::Auftragsstand {
    use mako_engine::sperrung_nb::Auftragsstand;
    match status {
        Status::Rejected => Auftragsstand::Abgelehnt,
        Status::Executed => Auftragsstand::Ausgefuehrt,
        Status::Pending | Status::Failed | Status::Cancelled => Auftragsstand::Offen,
    }
}

/// Run a rule of the shared workflow for the order's Sparte.
macro_rules! je_sparte {
    ($sparte:expr, $regel:ident($($arg:expr),* $(,)?)) => {
        match $sparte {
            crate::sperr::model::Sparte::Strom => {
                mako_engine::sperrung_nb::$regel::<mako_gpke::sperrung::SperrenStrom>($($arg),*)
            }
            crate::sperr::model::Sparte::Gas => {
                mako_engine::sperrung_nb::$regel::<mako_geli_gas::sperrung_nb::SperrenGas>($($arg),*)
            }
        }
    };
}
pub(super) use je_sparte;

fn nicht_im_baum(e: mako_engine::error::WorkflowError) -> ApiError {
    ApiError::unprocessable(e.to_string()).with_code(ANSWER_REFUSED)
}

/// Give makod one answer now, so its refusal reaches the person who answered.
///
/// `key` names the answer: the same one sent again is answered with the first
/// receipt, a different one after it is refused.
async fn an_makod(
    makod: &Makod,
    order: &SperrOrderRow,
    key: &str,
    command: &str,
    payload: serde_json::Result<serde_json::Value>,
) -> ApiResult<()> {
    let cmd = mako_markt::makod_client::ForwardCommand {
        command: command.to_owned(),
        marktrolle: Some(pg::marktrolle(order.sparte).to_owned()),
        malo_id: None,
        melo_id: None,
        payload: payload.map_err(|e| ApiError::internal(anyhow::Error::from(e)))?,
    };
    makod
        .0
        .post_command(key, &cmd)
        .await
        .map(|_| ())
        .map_err(crate::server::rest::makod_dispatch_error)
}

/// The makod process of the Lieferant's order; an operator's own has none.
fn prozess(order: &SperrOrderRow) -> ApiResult<Uuid> {
    order
        .process_id
        .as_deref()
        .and_then(|p| p.parse().ok())
        .ok_or_else(|| {
            ApiError::conflict_with(
                NO_ANSWER_OWED,
                "an operator created this order; no Lieferant waits for an answer".to_owned(),
                serde_json::json!({ "status": order.status.as_str() }),
            )
        })
}

async fn aktueller_stand(
    pool: &PgPool,
    id: Uuid,
    tenant: &str,
    lesart: &crate::sperr::Lesart,
    cedar: &CedarEnforcer,
    claims: &Claims,
) -> ApiResult<Json<SperrOrderDetail>> {
    let row = fetch_order_pg(pool, id, tenant)
        .await?
        .ok_or(ApiError::NotFound)?;
    let darf = |action| cedar.check(&claims.principal(), action, tenant).is_ok();
    Ok(Json(SperrOrderDetail::new(
        SperrOrderView::new(row, &lesart.0),
        darf("answer-sperr-order"),
        darf("execute-sperr-order"),
    )))
}

/// `PUT /api/v1/sperr-orders/{id}/answer`
///
/// Answer the Lieferant's order with ORDRSP 19116 or 19117. The code decides:
/// a confirmation makes the order field work, a refusal closes it. makod sends
/// the message before this route answers, so its refusal is this route's.
#[utoipa::path(
    put,
    path = "/api/v1/sperr-orders/{id}/answer",
    tag = "sperr",
    params(("id" = uuid::Uuid, Path, description = "The order id")),
    request_body = AnswerRequest,
    responses(
        (status = 200, description = "Answered; the order as it stands", body = SperrOrderDetail),
        (status = 403, description = "Cedar `answer-sperr-order` refused", body = ApiError),
        (status = 404, description = "No such order", body = ApiError),
        (status = 409, description = "`no_answer_owed`: answered, ended, or created by an operator", body = ApiError),
        (status = 422, description = "`answer_not_in_tree`: the Entscheidungsbaum refuses the code, the reason or the costs; `makod_refused`: makod's own check does", body = ApiError),
        (status = 502, description = "makod did not answer; send the same answer again", body = ApiError),
    ),
)]
#[expect(clippy::too_many_arguments, reason = "axum extractors")]
pub async fn answer_order(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(Tenant(tenant)): Extension<Tenant>,
    Extension(lesart): Extension<crate::sperr::Lesart>,
    Extension(makod): Extension<Makod>,
    Path(id): Path<Uuid>,
    Json(req): Json<AnswerRequest>,
) -> ApiResult<Json<SperrOrderDetail>> {
    if let Err(e) = cedar.check(&claims.principal(), "answer-sperr-order", &tenant) {
        return Err(ApiError::forbidden(e.to_string()));
    }
    let order = fetch_order_pg(&pool, id, &tenant)
        .await?
        .ok_or(ApiError::NotFound)?;
    let process_id = prozess(&order)?;
    if !order.antwort_offen() {
        return Err(ApiError::conflict_with(
            NO_ANSWER_OWED,
            "the Lieferant has its answer to this order".to_owned(),
            serde_json::json!({
                "status": order.status.as_str(),
                "antwortcode": order.antwortcode,
            }),
        ));
    }
    let code = req.antwortcode.trim();
    let kosten = req.kosten.map(|k| mako_engine::payload::Einzelkosten {
        beschreibung: k.beschreibung,
        spanne: k.spanne.map(|s| mako_engine::payload::Kostenspanne {
            mindestbetrag: s.mindestbetrag,
            hoechstbetrag: s.hoechstbetrag,
        }),
    });
    let (regel, _) = je_sparte!(
        order.sparte,
        antwort_pruefen(
            order.order_type.pid(),
            code,
            req.bemerkung.as_deref(),
            kosten.as_ref(),
        )
    )
    .map_err(nicht_im_baum)?;
    let command = match order.sparte {
        crate::sperr::model::Sparte::Strom => mako_markt::commands::GPKE_SPERRUNG_BEANTWORTEN,
        crate::sperr::model::Sparte::Gas => mako_markt::commands::GELI_SPERRUNG_BEANTWORTEN,
    };
    let body = mako_markt::commands::SperrungBeantworten {
        malo_id: order.malo_id.clone(),
        process_id: process_id.into(),
        antwortcode: code.to_owned(),
        bemerkung: req.bemerkung,
        kosten,
    };
    an_makod(
        &makod,
        &order,
        &format!("processd-sperr-antwort-{id}"),
        command,
        serde_json::to_value(body),
    )
    .await?;
    pg::record_antwort(
        &pool,
        &tenant,
        process_id,
        regel.zustimmung,
        Some(code),
        OffsetDateTime::now_utc(),
    )
    .await?;
    aktueller_stand(&pool, id, &tenant, &lesart, &cedar, &claims).await
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CancellationAnswerRequest {
    /// The code of `E_0468` (Strom) or `E_1006` (Gas).
    pub antwortcode: String,
}

/// `PUT /api/v1/sperr-orders/{id}/cancellation-answer`
///
/// Answer the Lieferant's Stornierung with ORDRSP 19128 or 19129. A
/// confirmation withdraws the order, a refusal gives it back to the field.
#[utoipa::path(
    put,
    path = "/api/v1/sperr-orders/{id}/cancellation-answer",
    tag = "sperr",
    params(("id" = uuid::Uuid, Path, description = "The order id")),
    request_body = CancellationAnswerRequest,
    responses(
        (status = 200, description = "Answered; the order as it stands", body = SperrOrderDetail),
        (status = 403, description = "Cedar `answer-sperr-order` refused", body = ApiError),
        (status = 404, description = "No such order", body = ApiError),
        (status = 409, description = "`no_answer_owed`: no Stornierung waits for an answer. `report_under_way`: the order has an outcome makod has not taken, so it can be refused but not withdrawn", body = ApiError),
        (status = 422, description = "`answer_not_in_tree`: the code does not answer the Stornierung of this order; `makod_refused`: makod's own check refuses", body = ApiError),
        (status = 502, description = "makod did not answer; send the same answer again", body = ApiError),
    ),
)]
#[expect(clippy::too_many_arguments, reason = "axum extractors")]
pub async fn answer_cancellation(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(Tenant(tenant)): Extension<Tenant>,
    Extension(lesart): Extension<crate::sperr::Lesart>,
    Extension(makod): Extension<Makod>,
    Path(id): Path<Uuid>,
    Json(req): Json<CancellationAnswerRequest>,
) -> ApiResult<Json<SperrOrderDetail>> {
    if let Err(e) = cedar.check(&claims.principal(), "answer-sperr-order", &tenant) {
        return Err(ApiError::forbidden(e.to_string()));
    }
    let order = fetch_order_pg(&pool, id, &tenant)
        .await?
        .ok_or(ApiError::NotFound)?;
    let process_id = prozess(&order)?;
    let Some(eingang) = order
        .storno_eingegangen_at
        .filter(|_| order.stornierung_offen())
    else {
        return Err(ApiError::conflict_with(
            NO_ANSWER_OWED,
            "no Stornierung of this order waits for an answer".to_owned(),
            serde_json::json!({
                "status": order.status.as_str(),
                "storno_code": order.storno_code,
            }),
        ));
    };
    let code = req.antwortcode.trim();
    let (regel, _) = je_sparte!(
        order.sparte,
        stornierungsantwort_pruefen(
            order.order_type.pid(),
            auftragsstand(order.status),
            order.storno_vor_dem_sperrtag(),
            code
        )
    )
    .map_err(nicht_im_baum)?;
    if regel.zustimmung && order.bericht_unterwegs() {
        return Err(ApiError::conflict_with(
            REPORT_UNDER_WAY,
            "the order's outcome is on its way to makod; it cannot be withdrawn now".to_owned(),
            serde_json::json!({
                "status": order.status.as_str(),
                "executed_at": rfc3339(order.executed_at),
            }),
        ));
    }
    let command = match order.sparte {
        crate::sperr::model::Sparte::Strom => {
            mako_markt::commands::GPKE_SPERRUNG_STORNIERUNG_BEANTWORTEN
        }
        crate::sperr::model::Sparte::Gas => {
            mako_markt::commands::GELI_SPERRUNG_STORNIERUNG_BEANTWORTEN
        }
    };
    let body = mako_markt::commands::SperrungStornierungBeantworten {
        malo_id: order.malo_id.clone(),
        process_id: process_id.into(),
        antwortcode: code.to_owned(),
    };
    an_makod(
        &makod,
        &order,
        // A refused Stornierung leaves room for another, answered on its own.
        &format!("processd-sperr-storno-{id}-{}", eingang.unix_timestamp()),
        command,
        serde_json::to_value(body),
    )
    .await?;
    pg::record_stornierungsantwort(
        &pool,
        &tenant,
        process_id,
        regel.zustimmung,
        Some(code),
        OffsetDateTime::now_utc(),
    )
    .await?;
    aktueller_stand(&pool, id, &tenant, &lesart, &cedar, &claims).await
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ExecuteRequest {
    /// Optional note from the field team.
    pub note: Option<String>,
    /// Actual completion instant, in RFC 3339.
    pub executed_at: String,
    /// EBD Prüfschritt of a terminal market-linked report.
    pub pruefschritt_code: Option<String>,
}

/// `PUT /api/v1/sperr-orders/{id}/execute`
///
/// Record an executed field visit and queue its report to makod.
#[utoipa::path(
    put,
    path = "/api/v1/sperr-orders/{id}/execute",
    tag = "sperr",
    params(("id" = uuid::Uuid, Path, description = "The order id")),
    request_body = ExecuteRequest,
    responses(
        (status = 202, description = "The field report is queued to makod. An execution after withdrawal is recorded and flagged for review.", body = serde_json::Value),
        (status = 204, description = "Recorded; an operator-created order owes no IFTSTA"),
        (status = 403, description = "Cedar `execute-sperr-order` refused", body = ApiError),
        (status = 404, description = "No such order", body = ApiError),
        (status = 409, description = "`order_not_pending`: already executed, failed or refused; carries `status` and `executed_at`. `order_not_answered`: the Lieferant's order is not confirmed", body = ApiError),
        (status = 422, description = "`executed_at_in_future`; `executed_at_before_order`, with `beauftragt_at`; or an invalid completion time or EBD outcome code", body = ApiError),
    ),
)]
pub async fn execute_order(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(Tenant(tenant)): Extension<Tenant>,
    Path(id): Path<Uuid>,
    Json(req): Json<ExecuteRequest>,
) -> ApiResult<Response> {
    if let Err(e) = cedar.check(&claims.principal(), "execute-sperr-order", &tenant) {
        return Err(ApiError::forbidden(e.to_string()));
    }
    let executed_at = OffsetDateTime::parse(
        &req.executed_at,
        &time::format_description::well_known::Rfc3339,
    )
    .map_err(|e| ApiError::unprocessable(format!("invalid executed_at: {e}")))?;
    if executed_at > OffsetDateTime::now_utc() {
        return Err(ApiError::unprocessable(
            "executed_at lies in the future; DTM+293 Fertigstellungsdatum must be \
             at or before the IFTSTA document date (AHB 2.1 condition [495])",
        )
        .with_code(EXECUTED_AT_IN_FUTURE));
    }

    let outcome = Outcome::Executed {
        at: executed_at,
        note: req.note.as_deref(),
        pruefschritt_code: req.pruefschritt_code.as_deref(),
    };
    finish(&pool, id, &tenant, &outcome).await
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct FailRequest {
    /// `SG25 FTX+ACB` — why it could not be carried out.
    pub reason: String,
    /// `SG15 STS DE9013` — the EBD Prüfschritt code from the "gescheitert"
    /// cluster of `E_0472` / `E_0499` (Strom) or `E_1003` / `E_1005` (Gas); with
    /// `msb_refused` the `A01` of `E_0501` / `E_1002`.
    pub pruefschritt_code: Option<String>,
    /// The MSB refused the Sperrung, so nobody goes: the order ends at once and
    /// the Lieferant is told `Z32` abgelehnt with the MSB's reason.
    #[serde(default)]
    pub msb_refused: bool,
    /// A legal or factual impediment ends the order. Other failed restoration visits keep it open.
    #[serde(default)]
    pub endgueltig: bool,
    /// Whom the visit is put down to: `customer`, `contractor`, `operator` or
    /// `nobody`. Kept on the order and in its events; the Lieferant asks why.
    pub responsible: Option<Responsible>,
    /// The order's `sperrversuche` as the reporter read it. A report sent twice
    /// is then refused with `visit_already_reported`, not counted as a second
    /// visit that ends the order.
    pub bisherige_versuche: Option<i32>,
}

/// `PUT /api/v1/sperr-orders/{id}/fail`
///
/// Record an unsuccessful visit. A suspension has at most two attempts; restoration continues
/// until completion or a legal or factual impediment (GPKE Teil 2 ch. 3.5.1.2/3.5.2.2, pp. 107, 111).
#[utoipa::path(
    put,
    path = "/api/v1/sperr-orders/{id}/fail",
    tag = "sperr",
    params(("id" = uuid::Uuid, Path, description = "The order id")),
    request_body = FailRequest,
    responses(
        (status = 202, description = "The terminal field report is queued to makod, or the order stays open for another visit.", body = serde_json::Value),
        (status = 204, description = "Recorded; an operator-created order owes no IFTSTA"),
        (status = 403, description = "Cedar `execute-sperr-order` refused", body = ApiError),
        (status = 404, description = "No such order", body = ApiError),
        (status = 409, description = "`order_not_pending`: executed, failed, refused or withdrawn; carries `status` and `executed_at`. `order_not_answered`: the Lieferant's order is not confirmed. `visit_already_reported`: the order counts another number of visits than `bisherige_versuche`", body = ApiError),
        (status = 422, description = "`reason_too_long`: beyond the 2560 characters the IFTSTA carries; or an empty reason or invalid EBD outcome code", body = ApiError),
    ),
)]
pub async fn fail_order(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(Tenant(tenant)): Extension<Tenant>,
    Path(id): Path<Uuid>,
    Json(req): Json<FailRequest>,
) -> ApiResult<Response> {
    if let Err(e) = cedar.check(&claims.principal(), "execute-sperr-order", &tenant) {
        return Err(ApiError::forbidden(e.to_string()));
    }
    if req.reason.trim().is_empty() {
        return Err(ApiError::unprocessable(
            "reason must not be empty — it becomes the SG25 FTX+ACB free text the \
             Lieferant reads",
        ));
    }
    if !mako_engine::payload::fits_ftx(req.reason.trim()) {
        return Err(ApiError::unprocessable(format!(
            "reason is longer than the {} characters SG25 FTX+ACB carries",
            mako_engine::payload::FTX_MAX
        ))
        .with_code(REASON_TOO_LONG));
    }
    let outcome = Outcome::Failed {
        reason: req.reason.trim(),
        pruefschritt_code: req.pruefschritt_code.as_deref(),
        endgueltig: req.endgueltig,
        msb_refused: req.msb_refused,
        responsible: req.responsible,
        bisherige_versuche: req.bisherige_versuche,
    };
    finish(&pool, id, &tenant, &outcome).await
}

/// Persist the terminal outcome and its command to makod together.
///
/// A market-linked order queues a command for makod. An operator-created order closes locally.
async fn finish(
    pool: &PgPool,
    id: Uuid,
    tenant: &str,
    outcome: &Outcome<'_>,
) -> ApiResult<Response> {
    match report_outcome(pool, id, tenant, outcome).await? {
        Reported::NotFound => Err(ApiError::NotFound),
        Reported::InvalidStatusCode => Err(ApiError::unprocessable(
            "pruefschritt_code must match the order and terminal field outcome",
        )
        .with_code("invalid_field_status_code")),
        Reported::VorDemAuftrag { beauftragt_at } => Err(ApiError::unprocessable_with(
            "executed_at lies before the Lieferant issued the order",
            serde_json::json!({ "beauftragt_at": rfc3339(Some(beauftragt_at)) }),
        )
        .with_code(EXECUTED_AT_BEFORE_ORDER)),
        Reported::Unbeantwortet => Err(ApiError::conflict(
            "the Lieferant's order is not confirmed — answer it before reporting on it",
        )
        .with_code(ORDER_NOT_ANSWERED)),
        Reported::SchonGemeldet { sperrversuche } => Err(ApiError::conflict_with(
            VISIT_ALREADY_REPORTED,
            format!("the order already counts {sperrversuche} unsuccessful visits"),
            serde_json::json!({ "sperrversuche": sperrversuche }),
        )),
        Reported::NichtOffen {
            status,
            executed_at,
        } => Err(not_pending(status, executed_at)),
        // Accepted, not refused: the supply was interrupted whatever the queue
        // says. The report is on the order and announced for a person.
        Reported::NachStorno { cancelled_at } => Ok((
            StatusCode::ACCEPTED,
            Json(serde_json::json!({
                "recorded": true,
                "status": "cancelled",
                "conflict": EXECUTED_AFTER_CANCEL,
                "cancelled_at": rfc3339(cancelled_at),
                "iftsta_queued": false,
            })),
        )
            .into_response()),
        // A Sperrversuch, not an outcome: the order is still owed a second
        // visit, so no IFTSTA goes out and the LF's process stays open.
        Reported::VersuchNotiert { sperrversuche } => Ok((
            StatusCode::ACCEPTED,
            Json(serde_json::json!({
                "recorded": true,
                "status": "pending",
                "sperrversuche": sperrversuche,
                "iftsta_queued": false,
                "note": "Unsuccessful visit recorded. The order remains open for another visit.",
            })),
        )
            .into_response()),
        Reported::Recorded { iftsta_queued } => {
            if iftsta_queued {
                Ok((
                    StatusCode::ACCEPTED,
                    Json(serde_json::json!({
                        "recorded": true,
                        "iftsta_queued": true,
                        "note": "Field outcome recorded. iftsta_dispatched_at records when makod accepts the command.",
                    })),
                )
                    .into_response())
            } else {
                Ok(StatusCode::NO_CONTENT.into_response())
            }
        }
    }
}

/// `PUT /api/v1/sperr-orders/{id}/cancel`
///
/// Withdraw a pending order an operator created. No IFTSTA is dispatched —
/// nothing happened. The Lieferant's order is refused, reported as failed, or
/// withdrawn by its own Stornierung.
///
/// A cancel that reaches an order already carried out answers `409` with the
/// instant of the act, so the caller knows which came first.
#[utoipa::path(
    put,
    path = "/api/v1/sperr-orders/{id}/cancel",
    tag = "sperr",
    params(("id" = uuid::Uuid, Path, description = "The order id")),
    responses(
        (status = 204, description = "Withdrawn"),
        (status = 403, description = "Cedar `cancel-sperr-order` refused", body = ApiError),
        (status = 404, description = "No such order", body = ApiError),
        (status = 409, description = "`order_not_pending`: the act or an earlier withdrawal came first; carries `status` and `executed_at`. `order_from_market`: the Lieferant ordered it", body = ApiError),
    ),
)]
pub async fn cancel_order(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(Tenant(tenant)): Extension<Tenant>,
    Path(id): Path<Uuid>,
) -> ApiResult<StatusCode> {
    if cedar
        .check(&claims.principal(), "cancel-sperr-order", &tenant)
        .is_err()
    {
        return Err(ApiError::Forbidden);
    }
    let done = async {
        let mut tx = pool.begin().await?;
        let cancelled = cancel_order_pg(&mut tx, id, &tenant).await?;
        if let Cancelled::Done(order) = &cancelled {
            events::storniert(&mut tx, &tenant, id, order).await?;
        }
        tx.commit().await?;
        anyhow::Ok(cancelled)
    }
    .await?;

    match done {
        Cancelled::Done(_) => Ok(StatusCode::NO_CONTENT),
        Cancelled::NichtOffen {
            status,
            executed_at,
        } => Err(not_pending(status, executed_at)),
        Cancelled::MarktAuftrag => Err(ApiError::conflict(
            "the Lieferant ordered this: refuse it with an answer, or report why it was not \
             carried out",
        )
        .with_code(ORDER_FROM_MARKET)),
        Cancelled::NotFound => Err(ApiError::NotFound),
    }
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ExternalRefRequest {
    /// The executing system's own reference: 1–200 characters, opaque, unique
    /// per tenant.
    pub external_ref: String,
}

/// `PUT /api/v1/sperr-orders/{id}/external-ref`
///
/// Attach the executing system's reference to an order — the way an order
/// that arrived from the market gets one. Every later `de.mako.sperr.*` event of
/// the order echoes it, and `GET /api/v1/sperr-orders?external_ref=` finds it.
#[utoipa::path(
    put,
    path = "/api/v1/sperr-orders/{id}/external-ref",
    tag = "sperr",
    params(("id" = uuid::Uuid, Path, description = "The order id")),
    request_body = ExternalRefRequest,
    responses(
        (status = 204, description = "Attached"),
        (status = 403, description = "Cedar `execute-sperr-order` refused", body = ApiError),
        (status = 404, description = "No such order", body = ApiError),
        (status = 409, description = "`external_ref_taken`: another order carries it", body = ApiError),
        (status = 422, description = "Blank, longer than 200 characters, or with a control character", body = ApiError),
    ),
)]
pub async fn put_external_ref(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(Tenant(tenant)): Extension<Tenant>,
    Path(id): Path<Uuid>,
    Json(req): Json<ExternalRefRequest>,
) -> ApiResult<StatusCode> {
    if let Err(e) = cedar.check(&claims.principal(), "execute-sperr-order", &tenant) {
        return Err(ApiError::forbidden(e.to_string()));
    }
    validate_external_ref(&req.external_ref).map_err(ApiError::unprocessable)?;
    match set_external_ref(&pool, id, &tenant, &req.external_ref).await? {
        RefSet::Done => Ok(StatusCode::NO_CONTENT),
        RefSet::Taken => Err(external_ref_taken()),
        RefSet::NotFound => Err(ApiError::NotFound),
    }
}

/// `GET /api/v1/sperr-orders/stats`
#[utoipa::path(
    get,
    path = "/api/v1/sperr-orders/stats",
    tag = "sperr",
    extensions(("x-mcp" = json!({"tool":"get_sperr_stats","level":"read","manual":true}))),
    responses(
        (status = 200, description = "Counts per status and the orders past their Frist", body = pg::SperrStats),
        (status = 403, description = "Cedar `read-sperr-order` refused", body = ApiError),
    ),
)]
pub async fn get_stats(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(Tenant(tenant)): Extension<Tenant>,
) -> ApiResult<Json<pg::SperrStats>> {
    if let Err(e) = cedar.check(&claims.principal(), "read-sperr-order", &tenant) {
        return Err(ApiError::forbidden(e.to_string()));
    }
    Ok(Json(stats_pg(&pool, &tenant).await?))
}

// ── Market ingest ─────────────────────────────────────────────────────────────

/// Apply what makod says about an order of the queue: its arrival, its answer,
/// its Stornierung and its end.
///
/// Called by processd's one `POST /webhook` for every verified event, after the
/// read model has projected it. Returns `Ok(None)` when the event is not about
/// an order of this queue, so the webhook hands it on to the decision modules.
///
/// # Errors
///
/// `422` for a notice that cannot be read; `503` for one that overtook the
/// order it is about, and `5xx` for a store failure, so the fan-out redelivers.
pub async fn ingest(
    pool: &PgPool,
    tenant: &str,
    event: &serde_json::Value,
    received_at: time::OffsetDateTime,
) -> ApiResult<Option<Response>> {
    let Some((process_id, notiz)) = crate::sperr::ingest::notiz(event)
        .transpose()
        .map_err(|e| ApiError::unprocessable(e).with_code("sperrauftrag_ungueltig"))?
    else {
        // Not ours. Every other process kind lands here too, so this is the
        // normal case, not a failure.
        return Ok(None);
    };
    let vermerkt = match notiz {
        Notiz::Auftrag(req) => {
            return auftrag_eingang(pool, tenant, &req, received_at)
                .await
                .map(Some);
        }
        Notiz::Bestaetigt { code } => {
            pg::record_antwort(pool, tenant, process_id, true, code.as_deref(), received_at).await
        }
        Notiz::Abgelehnt { code } => {
            pg::record_antwort(
                pool,
                tenant,
                process_id,
                false,
                code.as_deref(),
                received_at,
            )
            .await
        }
        Notiz::StornierungEingegangen => {
            pg::record_stornierung(pool, tenant, process_id, received_at).await
        }
        Notiz::StornierungBeantwortet { code } => {
            pg::record_stornierungsantwort(
                pool,
                tenant,
                process_id,
                false,
                code.as_deref(),
                received_at,
            )
            .await
        }
        Notiz::Storniert { code } => {
            pg::record_stornierungsantwort(
                pool,
                tenant,
                process_id,
                true,
                code.as_deref(),
                received_at,
            )
            .await
        }
        Notiz::Gemeldet { completed_at } => {
            pg::record_meldung(pool, tenant, process_id, completed_at).await
        }
    }?;
    match vermerkt {
        Vermerkt::Neu | Vermerkt::Bekannt => Ok(Some(StatusCode::NO_CONTENT.into_response())),
        // The fan-out does not order its deliveries.
        Vermerkt::KeinAuftrag => Err(ApiError::unavailable(format!(
            "no order runs in process {process_id} yet"
        ))),
    }
}

/// Queue the Lieferant's order.
async fn auftrag_eingang(
    pool: &PgPool,
    tenant: &str,
    req: &CreateOrderRequest,
    received_at: time::OffsetDateTime,
) -> ApiResult<Response> {
    if let Err(e) = req.validate() {
        tracing::warn!(error = %e, "processd sperr: inbound ORDERS failed AHB validation");
        return Err(ApiError::unprocessable(e));
    }

    let created = pg::create_order_at(pool, tenant, req, received_at)
        .await
        .map_err(|e| {
            if e.is::<pg::SperrterminOutOfRange>() {
                ApiError::unprocessable(e.to_string()).with_code("sperrtermin_nicht_berechenbar")
            } else {
                ApiError::internal(e)
            }
        })?;
    match created {
        Some(id) => {
            tracing::info!(
                order_id = %id, malo_id = %req.malo_id, pid = req.order_type.pid(),
                "processd sperr: ORDERS queued for its answer"
            );
            Ok((StatusCode::CREATED, Json(serde_json::json!({ "id": id }))).into_response())
        }
        // Redelivery. AS4 ReceptionAwareness re-sends, so this is expected.
        None => Ok(StatusCode::NO_CONTENT.into_response()),
    }
}
