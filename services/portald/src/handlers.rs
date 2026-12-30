//! HTTP handlers for `portald` — customer portal read-model gateway.
//!
//! # Shape of every handler
//!
//! ```text
//! (cfg, clients, headers, Path(malo_id)) -> authorize(..)? -> proxy upstream
//! ```
//!
//! [`crate::auth::authorize`] is the only way to obtain a
//! [`crate::auth::PortalAuthCtx`], and every customer-scoped handler takes one. A handler
//! that skips the check has no context to carry, which is what keeps the gate
//! from being forgotten on the next route.
//!
//! # What the context narrows
//!
//! A read goes through [`crate::reads`], which takes the context instead of a
//! `malo_id`: the Marktlokation served other customers before this one, and
//! what the services hold about them is under the same `malo_id`.

use axum::{
    Extension,
    extract::{Path, Query},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use mako_service::{ApiError, ApiResult, Json};
use serde::Deserialize;
use std::sync::Arc;
use time::Date;

use crate::{
    auth::authorize,
    clients::PortalClients,
    config::PortaldConfig,
    reads::{self, require, upstream_err},
};

// ── Shared plumbing ───────────────────────────────────────────────────────────

/// Config + clients, as every handler receives them.
type Cfg = Extension<Arc<PortaldConfig>>;
type Clients = Extension<Arc<PortalClients>>;

/// Relay an upstream write verdict.
///
/// A 4xx from `vertragd` or `accountingd` carries the rule it applied (a
/// notice period, a contract state, an IBAN check); rewriting it into a
/// generic error would strip exactly the part the customer needs, so a 4xx is
/// relayed with its status and body. Anything else is the upstream's own
/// failure: a 502 naming the service, its body only in the log.
fn relay_refusal(service: &str, status: u16, body: serde_json::Value) -> ApiResult<Response> {
    match StatusCode::from_u16(status) {
        Ok(code) if code.is_client_error() => Ok((code, Json(body)).into_response()),
        _ => Err(ApiError::upstream_status(service, status, body)),
    }
}

/// [`relay_refusal`] for a `vertragd` write whose success this service reports
/// as `202` — the market message the write triggers is asynchronous.
fn relay_write(
    status: u16,
    body: serde_json::Value,
    on_success: serde_json::Value,
) -> ApiResult<Response> {
    if (200..300).contains(&status) {
        return Ok((StatusCode::ACCEPTED, Json(on_success)).into_response());
    }
    relay_refusal("vertragd", status, body)
}

// ── Dashboard ─────────────────────────────────────────────────────────────────

/// The customer's start page: one field per upstream read.
///
/// A field is `null` where there is nothing to show. A field that could not be
/// read is `null` too and named in `unavailable`: without it, an unreachable
/// accountingd reads as a customer without a balance.
#[derive(Debug, serde::Serialize, utoipa::ToSchema)]
pub struct Dashboard {
    pub malo_id: String,
    pub tenant: String,
    pub kundentyp: String,
    /// marktd's supply status.
    pub versorgung: Option<serde_json::Value>,
    /// accountingd's open-items balance.
    pub balance: Option<serde_json::Value>,
    /// billingd's newest invoice of the customer, in a list of at most one.
    pub last_invoice: Option<serde_json::Value>,
    /// edmd's consumption of the running month.
    pub meter_summary: Option<serde_json::Value>,
    /// accountingd's Abschlag schedule.
    pub vorauszahlung: Option<serde_json::Value>,
    /// The fields whose upstream failed: `null` above, and not because nothing
    /// is there. Empty when every read answered.
    #[schema(value_type = Vec<String>)]
    pub unavailable: Vec<&'static str>,
}

/// One field of the [`Dashboard`]. Nothing held (404), nothing of this
/// customer's (409) and an upstream the deployment does not have are `None`;
/// any other failure is logged and named in `unavailable`.
fn tile(
    name: &'static str,
    configured: bool,
    read: ApiResult<serde_json::Value>,
    unavailable: &mut Vec<&'static str>,
) -> Option<serde_json::Value> {
    match read {
        Ok(value) => Some(value),
        Err(e)
            if !configured
                || matches!(e.status(), StatusCode::NOT_FOUND | StatusCode::CONFLICT) =>
        {
            None
        }
        Err(e) => {
            tracing::warn!(tile = name, error = ?e, "portald: a dashboard field could not be read");
            unavailable.push(name);
            None
        }
    }
}

/// `GET /api/v1/portal/{malo_id}/dashboard`
///
/// Supply status, account balance, latest invoice, current billing period and
/// advance-payment schedule in one call, fetched concurrently. One unreachable
/// backend costs its field, not the whole screen, and `unavailable` names it.
#[utoipa::path(
    get,
    path = "/api/v1/portal/{malo_id}/dashboard",
    tag = "read",
    params(
        ("malo_id" = String, Path, description = "11-digit Marktlokations-ID the caller must own"),
    ),
    responses(
        (status = 200, description = "Supply status, balance, latest invoice, billing period and advance-payment schedule; `unavailable` names the fields whose upstream failed", body = Dashboard),
        (status = 401, description = "No bearer token, an unverifiable one, or no customer behind it", body = ApiError),
        (status = 403, description = "The customer does not own this Marktlokation", body = ApiError),
        (status = 503, description = "vertragd cannot answer the ownership check, or the upstream is not configured", body = ApiError),
    ),
)]
pub async fn get_dashboard(
    Extension(cfg): Cfg,
    Extension(clients): Clients,
    headers: HeaderMap,
    Path(malo_id): Path<String>,
) -> ApiResult<Json<Dashboard>> {
    let ctx = authorize(&cfg, &clients, &headers, &malo_id).await?;

    let (versorgung, balance, invoices, meter_summary, vorauszahlung) = tokio::join!(
        reads::versorgung(&clients, &ctx),
        reads::balance(&clients, &ctx),
        reads::invoices(&clients, &ctx, None, 1),
        reads::meter_summary(&clients, &ctx),
        reads::vorauszahlung(&clients, &ctx),
    );

    let mut unavailable = Vec::new();
    let accounting = clients.accountingd.is_some();
    Ok(Json(Dashboard {
        malo_id,
        tenant: cfg.tenant.clone(),
        kundentyp: ctx.kundentyp.clone(),
        versorgung: tile(
            "versorgung",
            clients.marktd.is_some(),
            versorgung,
            &mut unavailable,
        ),
        balance: tile("balance", accounting, balance, &mut unavailable),
        last_invoice: tile(
            "last_invoice",
            clients.billingd.is_some(),
            invoices.map(serde_json::Value::Array),
            &mut unavailable,
        ),
        meter_summary: tile(
            "meter_summary",
            clients.edmd.is_some(),
            meter_summary,
            &mut unavailable,
        ),
        vorauszahlung: tile("vorauszahlung", accounting, vorauszahlung, &mut unavailable),
        unavailable,
    }))
}

// ── Shared query shapes ───────────────────────────────────────────────────────

/// An inclusive `from`/`to` date range narrowing a read. A missing bound is the
/// edge of the customer's own supply.
#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct PeriodQuery {
    /// Inclusive start (`YYYY-MM-DD`).
    pub from: Option<Date>,
    /// Inclusive end (`YYYY-MM-DD`).
    pub to: Option<Date>,
}

// ── Consumption ───────────────────────────────────────────────────────────────

/// `GET /api/v1/portal/{malo_id}/lastgang?from=&to=`
///
/// edmd's Lastgang on the days the customer was supplied, whatever range is
/// asked for; the last 31 days when `from` is absent.
#[utoipa::path(
    get,
    path = "/api/v1/portal/{malo_id}/lastgang",
    tag = "read",
    params(
        ("malo_id" = String, Path, description = "11-digit Marktlokations-ID the caller must own"),
        PeriodQuery,
    ),
    responses(
        (status = 200, description = "edmd's Lastgang for the Marktlokation", body = serde_json::Value),
        (status = 409, description = "`supply_not_started` / `supply_ended`: nothing here is this customer's", body = ApiError),
        (status = 401, description = "No bearer token, an unverifiable one, or no customer behind it", body = ApiError),
        (status = 403, description = "The customer does not own this Marktlokation", body = ApiError),
        (status = 404, description = "The upstream holds nothing for this Marktlokation", body = ApiError),
        (status = 502, description = "The upstream service failed; its body is only logged", body = ApiError),
        (status = 503, description = "vertragd cannot answer the ownership check, or the upstream is not configured", body = ApiError),
    ),
)]
pub async fn get_lastgang(
    Extension(cfg): Cfg,
    Extension(clients): Clients,
    headers: HeaderMap,
    Path(malo_id): Path<String>,
    Query(q): Query<PeriodQuery>,
) -> ApiResult<Response> {
    let ctx = authorize(&cfg, &clients, &headers, &malo_id).await?;
    Ok(Json(reads::lastgang(&clients, &ctx, q.from, q.to).await?).into_response())
}

// ── Invoices ──────────────────────────────────────────────────────────────────

#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct InvoicesQuery {
    /// Page size, clamped to 1..=100; 24 when absent.
    pub limit: Option<u32>,
    /// Only records in this state.
    #[param(inline)]
    pub outcome: Option<InvoiceOutcome>,
}

/// The states billingd keeps an issued record in.
#[derive(Debug, Clone, Copy, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum InvoiceOutcome {
    Dispatched,
    Paid,
    Partial,
    Disputed,
    Cancelled,
}

impl InvoiceOutcome {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Dispatched => "dispatched",
            Self::Paid => "paid",
            Self::Partial => "partial",
            Self::Disputed => "disputed",
            Self::Cancelled => "cancelled",
        }
    }
}

/// `GET /api/v1/portal/{malo_id}/invoices?limit=&outcome=`
///
/// The billing records of the customer's own contracts at the Marktlokation.
/// The page size is clamped here: an unbounded `limit` reaches `billingd` as a
/// full-table read on a customer-facing route.
#[utoipa::path(
    get,
    path = "/api/v1/portal/{malo_id}/invoices",
    tag = "read",
    params(
        ("malo_id" = String, Path, description = "11-digit Marktlokations-ID the caller must own"),
        InvoicesQuery,
    ),
    responses(
        (status = 200, description = "billingd's billing records for the Marktlokation", body = serde_json::Value),
        (status = 409, description = "`supply_not_started` / `supply_ended`: nothing here is this customer's", body = ApiError),
        (status = 401, description = "No bearer token, an unverifiable one, or no customer behind it", body = ApiError),
        (status = 403, description = "The customer does not own this Marktlokation", body = ApiError),
        (status = 404, description = "The upstream holds nothing for this Marktlokation", body = ApiError),
        (status = 502, description = "The upstream service failed; its body is only logged", body = ApiError),
        (status = 503, description = "vertragd cannot answer the ownership check, or the upstream is not configured", body = ApiError),
    ),
)]
pub async fn get_invoices(
    Extension(cfg): Cfg,
    Extension(clients): Clients,
    headers: HeaderMap,
    Path(malo_id): Path<String>,
    Query(q): Query<InvoicesQuery>,
) -> ApiResult<Response> {
    let ctx = authorize(&cfg, &clients, &headers, &malo_id).await?;
    let limit = q.limit.unwrap_or(24).clamp(1, MAX_INVOICE_PAGE);
    let outcome = q.outcome.map(InvoiceOutcome::as_str);
    Ok(Json(reads::invoices(&clients, &ctx, outcome, limit).await?).into_response())
}

/// Largest invoice page a portal caller may request.
pub const MAX_INVOICE_PAGE: u32 = 100;

/// `GET /api/v1/portal/{malo_id}/invoices/{record_id}/download`
///
/// Stream a billing document as XRechnung 3.0 CII XML (EN 16931).
///
/// Only an invoice of the customer's own contracts; see [`reads::invoice_xml`].
#[utoipa::path(
    get,
    path = "/api/v1/portal/{malo_id}/invoices/{record_id}/download",
    tag = "read",
    params(
        ("malo_id" = String, Path, description = "11-digit Marktlokations-ID the caller must own"),
        ("record_id" = uuid::Uuid, Path, description = "billingd record id"),
    ),
    responses(
        (status = 200, description = "The invoice as XRechnung 3.0 CII XML", body = String, content_type = "application/xml"),
        (status = 409, description = "`supply_not_started` / `supply_ended`: nothing here is this customer's", body = ApiError),
        (status = 401, description = "No bearer token, an unverifiable one, or no customer behind it", body = ApiError),
        (status = 403, description = "The customer does not own this Marktlokation", body = ApiError),
        (status = 404, description = "No such record, or it belongs to another Marktlokation", body = ApiError),
        (status = 502, description = "The upstream service failed; its body is only logged", body = ApiError),
        (status = 503, description = "vertragd cannot answer the ownership check, or the upstream is not configured", body = ApiError),
    ),
)]
pub async fn get_portal_invoice_download(
    Extension(cfg): Cfg,
    Extension(clients): Clients,
    headers: HeaderMap,
    Path((malo_id, record_id)): Path<(String, uuid::Uuid)>,
) -> ApiResult<Response> {
    let ctx = authorize(&cfg, &clients, &headers, &malo_id).await?;
    let xml = reads::invoice_xml(&clients, &ctx, record_id).await?;
    Ok((
        StatusCode::OK,
        [
            (
                axum::http::header::CONTENT_TYPE,
                "application/xml".to_owned(),
            ),
            (
                axum::http::header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"rechnung-{record_id}.xml\""),
            ),
        ],
        xml,
    )
        .into_response())
}

// ── Account ledger ────────────────────────────────────────────────────────────

/// `GET /api/v1/portal/{malo_id}/balance` — open-items balance.
#[utoipa::path(
    get,
    path = "/api/v1/portal/{malo_id}/balance",
    tag = "read",
    params(
        ("malo_id" = String, Path, description = "11-digit Marktlokations-ID the caller must own"),
    ),
    responses(
        (status = 200, description = "accountingd's open-items balance", body = serde_json::Value),
        (status = 409, description = "`supply_not_started` / `supply_ended`: nothing here is this customer's", body = ApiError),
        (status = 401, description = "No bearer token, an unverifiable one, or no customer behind it", body = ApiError),
        (status = 403, description = "The customer does not own this Marktlokation", body = ApiError),
        (status = 404, description = "The upstream holds nothing for this Marktlokation", body = ApiError),
        (status = 502, description = "The upstream service failed; its body is only logged", body = ApiError),
        (status = 503, description = "vertragd cannot answer the ownership check, or the upstream is not configured", body = ApiError),
    ),
)]
pub async fn get_balance(
    Extension(cfg): Cfg,
    Extension(clients): Clients,
    headers: HeaderMap,
    Path(malo_id): Path<String>,
) -> ApiResult<Response> {
    let ctx = authorize(&cfg, &clients, &headers, &malo_id).await?;
    Ok(Json(reads::balance(&clients, &ctx).await?).into_response())
}

/// `GET /api/v1/portal/{malo_id}/kontoauszug?from=&to=` — account statement
/// (§ 666 BGB).
///
/// With `from` and `to` a period statement, opening at the balance the period
/// started from; otherwise the whole account. Where the Marktlokation had
/// another customer, both are cut to this customer's own supply.
#[utoipa::path(
    get,
    path = "/api/v1/portal/{malo_id}/kontoauszug",
    tag = "read",
    params(
        ("malo_id" = String, Path, description = "11-digit Marktlokations-ID the caller must own"),
        PeriodQuery,
    ),
    responses(
        (status = 200, description = "accountingd's account statement", body = serde_json::Value),
        (status = 409, description = "`supply_not_started` / `supply_ended`: nothing here is this customer's", body = ApiError),
        (status = 401, description = "No bearer token, an unverifiable one, or no customer behind it", body = ApiError),
        (status = 403, description = "The customer does not own this Marktlokation", body = ApiError),
        (status = 404, description = "The upstream holds nothing for this Marktlokation", body = ApiError),
        (status = 502, description = "The upstream service failed; its body is only logged", body = ApiError),
        (status = 503, description = "vertragd cannot answer the ownership check, or the upstream is not configured", body = ApiError),
    ),
)]
pub async fn get_kontoauszug(
    Extension(cfg): Cfg,
    Extension(clients): Clients,
    headers: HeaderMap,
    Path(malo_id): Path<String>,
    Query(q): Query<PeriodQuery>,
) -> ApiResult<Response> {
    let ctx = authorize(&cfg, &clients, &headers, &malo_id).await?;
    Ok(Json(reads::statement(&clients, &ctx, q.from, q.to).await?).into_response())
}

/// `GET /api/v1/portal/{malo_id}/vorauszahlung` — Abschlag schedule (§ 40 Abs. 1 EnWG).
#[utoipa::path(
    get,
    path = "/api/v1/portal/{malo_id}/vorauszahlung",
    tag = "read",
    params(
        ("malo_id" = String, Path, description = "11-digit Marktlokations-ID the caller must own"),
    ),
    responses(
        (status = 200, description = "accountingd's Abschlag schedule", body = serde_json::Value),
        (status = 409, description = "`supply_not_started` / `supply_ended`: nothing here is this customer's", body = ApiError),
        (status = 401, description = "No bearer token, an unverifiable one, or no customer behind it", body = ApiError),
        (status = 403, description = "The customer does not own this Marktlokation", body = ApiError),
        (status = 404, description = "The upstream holds nothing for this Marktlokation", body = ApiError),
        (status = 502, description = "The upstream service failed; its body is only logged", body = ApiError),
        (status = 503, description = "vertragd cannot answer the ownership check, or the upstream is not configured", body = ApiError),
    ),
)]
pub async fn get_portal_vorauszahlung(
    Extension(cfg): Cfg,
    Extension(clients): Clients,
    headers: HeaderMap,
    Path(malo_id): Path<String>,
) -> ApiResult<Response> {
    let ctx = authorize(&cfg, &clients, &headers, &malo_id).await?;
    Ok(Json(reads::vorauszahlung(&clients, &ctx).await?).into_response())
}

// ── EEG + supply status ───────────────────────────────────────────────────────

/// `GET /api/v1/portal/{malo_id}/eeg` — EEG/KWKG plants and settlements.
#[utoipa::path(
    get,
    path = "/api/v1/portal/{malo_id}/eeg",
    tag = "read",
    params(
        ("malo_id" = String, Path, description = "11-digit Marktlokations-ID the caller must own"),
    ),
    responses(
        (status = 200, description = "einsd's EEG/KWKG plants and settlements", body = serde_json::Value),
        (status = 409, description = "`supply_not_started` / `supply_ended`: nothing here is this customer's", body = ApiError),
        (status = 401, description = "No bearer token, an unverifiable one, or no customer behind it", body = ApiError),
        (status = 403, description = "The customer does not own this Marktlokation", body = ApiError),
        (status = 404, description = "The upstream holds nothing for this Marktlokation", body = ApiError),
        (status = 502, description = "The upstream service failed; its body is only logged", body = ApiError),
        (status = 503, description = "vertragd cannot answer the ownership check, or the upstream is not configured", body = ApiError),
    ),
)]
pub async fn get_eeg_status(
    Extension(cfg): Cfg,
    Extension(clients): Clients,
    headers: HeaderMap,
    Path(malo_id): Path<String>,
) -> ApiResult<Response> {
    let ctx = authorize(&cfg, &clients, &headers, &malo_id).await?;
    Ok(Json(reads::plants(&clients, &ctx).await?).into_response())
}

/// `GET /api/v1/portal/{malo_id}/versorgung` — supply status.
#[utoipa::path(
    get,
    path = "/api/v1/portal/{malo_id}/versorgung",
    tag = "read",
    params(
        ("malo_id" = String, Path, description = "11-digit Marktlokations-ID the caller must own"),
    ),
    responses(
        (status = 200, description = "marktd's supply status", body = serde_json::Value),
        (status = 409, description = "`supply_not_started` / `supply_ended`: nothing here is this customer's", body = ApiError),
        (status = 401, description = "No bearer token, an unverifiable one, or no customer behind it", body = ApiError),
        (status = 403, description = "The customer does not own this Marktlokation", body = ApiError),
        (status = 404, description = "The upstream holds nothing for this Marktlokation", body = ApiError),
        (status = 502, description = "The upstream service failed; its body is only logged", body = ApiError),
        (status = 503, description = "vertragd cannot answer the ownership check, or the upstream is not configured", body = ApiError),
    ),
)]
pub async fn get_versorgung(
    Extension(cfg): Cfg,
    Extension(clients): Clients,
    headers: HeaderMap,
    Path(malo_id): Path<String>,
) -> ApiResult<Response> {
    let ctx = authorize(&cfg, &clients, &headers, &malo_id).await?;
    Ok(Json(reads::versorgung(&clients, &ctx).await?).into_response())
}

// ── Contract ──────────────────────────────────────────────────────────────────

/// `GET /api/v1/portal/{malo_id}/vertrag`
///
/// The active supply contract: product and tariff, delivery dates, notice
/// periods, and the Vertragskomponenten with their OBIS codes. A portal calls
/// this before offering Tarifwechsel or Kündigung.
#[utoipa::path(
    get,
    path = "/api/v1/portal/{malo_id}/vertrag",
    tag = "contract",
    params(
        ("malo_id" = String, Path, description = "11-digit Marktlokations-ID the caller must own"),
    ),
    responses(
        (status = 200, description = "vertragd's active supply contract", body = serde_json::Value),
        (status = 401, description = "No bearer token, an unverifiable one, or no customer behind it", body = ApiError),
        (status = 403, description = "The customer does not own this Marktlokation", body = ApiError),
        (status = 404, description = "No contract carries this Marktlokation", body = ApiError),
        (status = 502, description = "The upstream service failed; its body is only logged", body = ApiError),
        (status = 503, description = "vertragd cannot answer the ownership check, or the upstream is not configured", body = ApiError),
    ),
)]
pub async fn get_portal_vertrag(
    Extension(cfg): Cfg,
    Extension(clients): Clients,
    headers: HeaderMap,
    Path(malo_id): Path<String>,
) -> ApiResult<Response> {
    let ctx = authorize(&cfg, &clients, &headers, &malo_id).await?;
    let vertragd = require(clients.vertragd.as_ref(), "vertragd")?;
    let path = format!("/api/v1/vertraege/{}", ctx.contract()?.vertrag_id);
    let mut contract = reads::get(vertragd, &path, &[]).await?;
    // The operator's own remarks, as on the customer record.
    if let Some(vertrag) = contract["vertrag"].as_object_mut() {
        vertrag.remove("notizen");
    }
    Ok(Json(contract).into_response())
}

// ── Self-service writes (§ 41 EnWG customer rights) ──────────────────────────

/// Request body for `POST /api/v1/portal/{malo_id}/tarifwechsel`.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PortalTarifwechselRequest {
    /// The Endkunden-Angebot of `productd` the customer accepts. It fixes the
    /// product and its prices; the portal names neither.
    pub angebot_id: uuid::Uuid,
    /// When the new tariff takes effect (`YYYY-MM-DD`), after today.
    ///
    /// Whether that date is reachable is `vertragd`'s decision: it depends on
    /// the offer and the running Preisgarantie.
    pub wirksamkeit: Date,
    /// Optional customer reason, kept in the contract audit trail.
    pub grund: Option<String>,
}

/// `POST /api/v1/portal/{malo_id}/tarifwechsel`
///
/// Customer-initiated tariff switch.
///
/// **The notice period is not checked here.** § 41 EnWG states none for a
/// tariff switch, and the facts that decide the real one — Vertragsart,
/// running Preisgarantie, billing cycle — live in `vertragd`. A second, simpler
/// rule here could only disagree with the one that decides. `vertragd` answers
/// 422 with the rule it applied, relayed unchanged.
#[utoipa::path(
    post,
    path = "/api/v1/portal/{malo_id}/tarifwechsel",
    tag = "contract",
    params(
        ("malo_id" = String, Path, description = "11-digit Marktlokations-ID the caller must own"),
    ),
    request_body = PortalTarifwechselRequest,
    responses(
        (status = 202, description = "vertragd registered the switch", body = serde_json::Value),
        (status = 401, description = "No bearer token, an unverifiable one, or no customer behind it", body = ApiError),
        (status = 403, description = "The customer does not own this Marktlokation", body = ApiError),
        (status = 404, description = "No contract carries this Marktlokation", body = ApiError),
        (status = 422, description = "vertragd refused; its status (any 4xx) and body are relayed unchanged", body = serde_json::Value),
        (status = 502, description = "The upstream service failed; its body is only logged", body = ApiError),
        (status = 503, description = "vertragd cannot answer the ownership check, or the upstream is not configured", body = ApiError),
    ),
)]
pub async fn post_portal_tarifwechsel(
    Extension(cfg): Cfg,
    Extension(clients): Clients,
    headers: HeaderMap,
    Path(malo_id): Path<String>,
    Json(req): Json<PortalTarifwechselRequest>,
) -> ApiResult<Response> {
    let ctx = authorize(&cfg, &clients, &headers, &malo_id).await?;
    let vertragd = require(clients.vertragd.as_ref(), "vertragd")?;
    let supply = ctx.contract()?;

    // A switch the customer made in the portal is not a supplier exercising a
    // reserved right to change the contract, so § 41 Abs. 5 EnWG does not
    // attach: Satz 1 obliges notice of a *beabsichtigte* unilateral change and
    // Satz 4 hangs the Sonderkündigungsrecht on that same act. `vertragd` has a
    // route of its own for the customer's act, which takes the accepted offer
    // and no product.
    let body = serde_json::json!({
        "komp_id":     supply.komponente_id,
        "angebot_id":  req.angebot_id,
        "wirksamkeit": req.wirksamkeit,
        "grund":       req.grund,
    });
    match vertragd
        .post_json(
            &format!(
                "/api/v1/vertraege/{}/tarifwechsel/angebot",
                supply.vertrag_id
            ),
            &body,
        )
        .await
    {
        Ok((status, resp_body)) => relay_write(
            status,
            resp_body.clone(),
            serde_json::json!({
                "message":     "Tarifwechsel registered",
                "wirksamkeit": req.wirksamkeit,
                "angebot_id":  req.angebot_id,
                "detail":      resp_body,
            }),
        ),
        Err(e) => Err(upstream_err(e)),
    }
}

/// Request body for `POST /api/v1/portal/{malo_id}/kuendigen`.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PortalKuendigungRequest {
    /// Last day of supply (`YYYY-MM-DD`).
    ///
    /// `GET /api/v1/portal/{malo_id}/kuendigungsfrist` answers which dates are
    /// reachable before this is sent.
    pub lieferende: Date,
    /// Why. Decides the notice period: `ORDENTLICH` (default),
    /// `PREISANPASSUNG` (§ 41 Abs. 5 Satz 4 EnWG), `UMZUG` (§ 41b Abs. 5 EnWG)
    /// or `LIEFERANTENWECHSEL`.
    pub grund: Option<String>,
    /// Free-text note kept with the contract.
    pub bemerkung: Option<String>,
}

/// `GET /api/v1/portal/{malo_id}/kuendigungsfrist`
///
/// The earliest date this contract can end, per termination reason, with the
/// rule that produced it. A portal offering self-service termination has to
/// show the customer the date *before* they pick one, and the statutes behind
/// it (§ 20 Abs. 1 StromGVV/GasGVV, § 41b Abs. 5 EnWG, § 41 Abs. 5 Satz 4 EnWG,
/// § 309 Nr. 9 lit. c BGB) live in `vertragd`, not in a second implementation.
#[utoipa::path(
    get,
    path = "/api/v1/portal/{malo_id}/kuendigungsfrist",
    tag = "contract",
    params(
        ("malo_id" = String, Path, description = "11-digit Marktlokations-ID the caller must own"),
    ),
    responses(
        (status = 200, description = "The earliest end date per termination reason, with the rule that produced it", body = serde_json::Value),
        (status = 401, description = "No bearer token, an unverifiable one, or no customer behind it", body = ApiError),
        (status = 403, description = "The customer does not own this Marktlokation", body = ApiError),
        (status = 404, description = "No contract carries this Marktlokation", body = ApiError),
        (status = 502, description = "The upstream service failed; its body is only logged", body = ApiError),
        (status = 503, description = "vertragd cannot answer the ownership check, or the upstream is not configured", body = ApiError),
    ),
)]
pub async fn get_portal_kuendigungsfrist(
    Extension(cfg): Cfg,
    Extension(clients): Clients,
    headers: HeaderMap,
    Path(malo_id): Path<String>,
) -> ApiResult<Response> {
    let ctx = authorize(&cfg, &clients, &headers, &malo_id).await?;
    let vertragd = require(clients.vertragd.as_ref(), "vertragd")?;
    let path = format!(
        "/api/v1/vertraege/{}/kuendigungsfrist",
        ctx.contract()?.vertrag_id
    );
    Ok(Json(reads::get(vertragd, &path, &[]).await?).into_response())
}

/// `POST /api/v1/portal/{malo_id}/kuendigen`
///
/// Customer-initiated termination, decided by `vertragd`
/// — see [`get_portal_kuendigungsfrist`] for why the period is not duplicated.
#[utoipa::path(
    post,
    path = "/api/v1/portal/{malo_id}/kuendigen",
    tag = "contract",
    params(
        ("malo_id" = String, Path, description = "11-digit Marktlokations-ID the caller must own"),
    ),
    request_body = PortalKuendigungRequest,
    responses(
        (status = 202, description = "vertragd registered the Kündigung", body = serde_json::Value),
        (status = 401, description = "No bearer token, an unverifiable one, or no customer behind it", body = ApiError),
        (status = 403, description = "The customer does not own this Marktlokation", body = ApiError),
        (status = 404, description = "No contract carries this Marktlokation", body = ApiError),
        (status = 422, description = "vertragd refused; its status (any 4xx) and body are relayed unchanged", body = serde_json::Value),
        (status = 502, description = "The upstream service failed; its body is only logged", body = ApiError),
        (status = 503, description = "vertragd cannot answer the ownership check, or the upstream is not configured", body = ApiError),
    ),
)]
pub async fn post_portal_kuendigen(
    Extension(cfg): Cfg,
    Extension(clients): Clients,
    headers: HeaderMap,
    Path(malo_id): Path<String>,
    Json(req): Json<PortalKuendigungRequest>,
) -> ApiResult<Response> {
    let ctx = authorize(&cfg, &clients, &headers, &malo_id).await?;
    let vertragd = require(clients.vertragd.as_ref(), "vertragd")?;
    let vtid = ctx.contract()?.vertrag_id;

    let body = serde_json::json!({
        "lieferende": req.lieferende,
        "grund":      req.grund.as_deref().unwrap_or("ORDENTLICH"),
        "bemerkung":  req.bemerkung.as_deref().unwrap_or("Kündigung über das Kundenportal"),
    });
    match vertragd
        .post_json(&format!("/api/v1/vertraege/{vtid}/kuendigen"), &body)
        .await
    {
        Ok((status, resp_body)) => relay_write(
            status,
            resp_body.clone(),
            serde_json::json!({
                "message":    "Kündigung registered — UTILMD Lieferendemeldung will be dispatched",
                "lieferende": req.lieferende,
                "detail":     resp_body,
            }),
        ),
        Err(e) => Err(upstream_err(e)),
    }
}

/// `GET /api/v1/portal/{malo_id}/kontakt`
///
/// The contact details the operator holds — DSGVO Art. 15, and the read half
/// of the rectification flow: [`put_portal_kontakt`] **replaces** the stored
/// `Geschaeftspartner`, so a client that has not read it first cannot change
/// one field without dropping the rest; without this read every correction
/// is a full re-entry, and a partial one silent data loss.
///
/// Projected, not proxied whole: `vertragd`'s customer record also carries
/// operator notes, the ERP key and the tenant, and none of those are the
/// customer's to see.
#[utoipa::path(
    get,
    path = "/api/v1/portal/{malo_id}/kontakt",
    tag = "contract",
    params(
        ("malo_id" = String, Path, description = "11-digit Marktlokations-ID the caller must own"),
    ),
    responses(
        (status = 200, description = "The Geschaeftspartner, SEPA consent and Kundentyp held for the customer", body = serde_json::Value),
        (status = 401, description = "No bearer token, an unverifiable one, or no customer behind it", body = ApiError),
        (status = 403, description = "The customer does not own this Marktlokation", body = ApiError),
        (status = 404, description = "vertragd holds no customer record", body = ApiError),
        (status = 502, description = "The upstream service failed; its body is only logged", body = ApiError),
        (status = 503, description = "vertragd cannot answer the ownership check, or the upstream is not configured", body = ApiError),
    ),
)]
pub async fn get_portal_kontakt(
    Extension(cfg): Cfg,
    Extension(clients): Clients,
    headers: HeaderMap,
    Path(malo_id): Path<String>,
) -> ApiResult<Response> {
    let ctx = authorize(&cfg, &clients, &headers, &malo_id).await?;
    let vertragd = require(clients.vertragd.as_ref(), "vertragd")?;
    match vertragd
        .get_json(&format!("/api/v1/kunden/{}", ctx.customer_id), &[])
        .await
    {
        Ok(Some(body)) => {
            let kunde = body.get("kunde").unwrap_or(&serde_json::Value::Null);
            let pick = |k: &str| kunde.get(k).cloned().unwrap_or(serde_json::Value::Null);
            Ok(Json(serde_json::json!({
                "geschaeftspartner": pick("geschaeftspartner"),
                "sepa_erlaubt":      pick("sepa_erlaubt"),
                "kundentyp":         pick("kundentyp"),
            }))
            .into_response())
        }
        Ok(None) => Err(ApiError::NotFound),
        Err(e) => Err(upstream_err(e)),
    }
}

/// Request body for `PUT /api/v1/portal/{malo_id}/kontakt`.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PortalKontaktRequest {
    /// The BO4E `Geschaeftspartner` (name, address, contact methods).
    ///
    /// **Replaces** the stored document — `vertragd` writes the column whole,
    /// not field by field, so a request carrying only a new telephone number
    /// leaves the customer with only a telephone number. Read
    /// `GET .../kontakt` first and send it back changed.
    ///
    /// Crosses [the BO4E gate](mako_markt::bo4e::decode) here, at the edge the
    /// customer reaches, rather than one hop later inside `vertragd`: a portal
    /// user who mistypes an enum gets the field named back, not a 502.
    #[schema(value_type = Option<Object>)]
    pub geschaeftspartner: Option<mako_markt::bo4e::Bo4e<rubo4e::current::Geschaeftspartner>>,
    /// Updated SEPA consent flag.
    pub sepa_erlaubt: Option<bool>,
}

/// `PUT /api/v1/portal/{malo_id}/kontakt`
///
/// Update contact details (GDPR Art. 16 right to rectification). Proxies to
/// `PUT /api/v1/kunden/{customer_id}` on `vertragd` — the customer id comes from
/// the authorization result, never from the request body.
#[utoipa::path(
    put,
    path = "/api/v1/portal/{malo_id}/kontakt",
    tag = "contract",
    params(
        ("malo_id" = String, Path, description = "11-digit Marktlokations-ID the caller must own"),
    ),
    request_body = PortalKontaktRequest,
    responses(
        (status = 204, description = "Updated"),
        (status = 400, description = "Nothing to update", body = ApiError),
        (status = 401, description = "No bearer token, an unverifiable one, or no customer behind it", body = ApiError),
        (status = 403, description = "The customer does not own this Marktlokation", body = ApiError),
        (status = 422, description = "The BO4E gate refused the Geschaeftspartner, or vertragd refused; its status (any 4xx) and body are relayed unchanged", body = serde_json::Value),
        (status = 502, description = "The upstream service failed; its body is only logged", body = ApiError),
        (status = 503, description = "vertragd cannot answer the ownership check, or the upstream is not configured", body = ApiError),
    ),
)]
pub async fn put_portal_kontakt(
    Extension(cfg): Cfg,
    Extension(clients): Clients,
    headers: HeaderMap,
    Path(malo_id): Path<String>,
    Json(req): Json<PortalKontaktRequest>,
) -> ApiResult<Response> {
    let ctx = authorize(&cfg, &clients, &headers, &malo_id).await?;
    if req.geschaeftspartner.is_none() && req.sepa_erlaubt.is_none() {
        return Err(ApiError::bad_request("nothing to update"));
    }
    let vertragd = require(clients.vertragd.as_ref(), "vertragd")?;

    let geschaeftspartner = match req
        .geschaeftspartner
        .as_ref()
        .map(mako_markt::bo4e::Bo4e::canonical_json)
        .transpose()
    {
        Ok(v) => v,
        Err(e) => return Err(ApiError::internal(e)),
    };
    let body = serde_json::json!({
        "geschaeftspartner": geschaeftspartner,
        "sepa_erlaubt":      req.sepa_erlaubt,
    });
    match vertragd
        .put_json(&format!("/api/v1/kunden/{}", ctx.customer_id), &body)
        .await
    {
        Ok((200..=299, _)) => Ok(StatusCode::NO_CONTENT.into_response()),
        Ok((status, body)) => relay_refusal("vertragd", status, body),
        Err(e) => Err(upstream_err(e)),
    }
}

// ── SEPA mandate self-service ─────────────────────────────────────────────────

/// Request body for `PUT /api/v1/portal/{malo_id}/sepa`.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PortalSepaRequest {
    /// IBAN in any whitespace-separated form — `accountingd` validates mod-97.
    pub iban: String,
    /// BIC/SWIFT — optional within the SEPA zone.
    pub bic: Option<String>,
    /// Account holder. Defaults to the customer name held by `accountingd`.
    pub kontoinhaber: Option<String>,
    /// The debtor's own postal address (`Dbtr/PstlAdr`), forwarded verbatim to
    /// `accountingd`, which validates it.
    ///
    /// Optional: EPC153-22 v2.2 (30 September 2026) permits a collection
    /// without a structured address and sets no end date for that. Shape: `{ "town", "country",
    /// "street", "building_number", "post_code", "country_subdivision" }`.
    pub debtor_address: Option<serde_json::Value>,
}

/// `PUT /api/v1/portal/{malo_id}/sepa`
///
/// Register a SEPA direct-debit mandate for the customer's account.
///
/// Two things the caller does not supply:
///
/// - **`sequence_type`** — the scheme requires a `FRST` collection before any
///   `RCUR`, and the sequence is `accountingd`'s to track across the mandate's
///   life rather than a portal input.
/// - **`mandatsref`** — derived here with a random suffix, so a customer
///   correcting a mistyped IBAN the same day gets a new mandate rather than
///   reusing the reference of the one being replaced.
#[utoipa::path(
    put,
    path = "/api/v1/portal/{malo_id}/sepa",
    tag = "sepa",
    params(
        ("malo_id" = String, Path, description = "11-digit Marktlokations-ID the caller must own"),
    ),
    request_body = PortalSepaRequest,
    responses(
        (status = 201, description = "accountingd registered the mandate", body = serde_json::Value),
        (status = 409, description = "`supply_not_started` / `supply_ended`: the account is another customer's", body = ApiError),
        (status = 401, description = "No bearer token, an unverifiable one, or no customer behind it", body = ApiError),
        (status = 403, description = "The customer does not own this Marktlokation", body = ApiError),
        (status = 422, description = "accountingd refused; its status (any 4xx) and body are relayed unchanged", body = serde_json::Value),
        (status = 502, description = "The upstream service failed; its body is only logged", body = ApiError),
        (status = 503, description = "vertragd cannot answer the ownership check, or the upstream is not configured", body = ApiError),
    ),
)]
pub async fn put_portal_sepa(
    Extension(cfg): Cfg,
    Extension(clients): Clients,
    headers: HeaderMap,
    Path(malo_id): Path<String>,
    Json(req): Json<PortalSepaRequest>,
) -> ApiResult<Response> {
    let ctx = authorize(&cfg, &clients, &headers, &malo_id).await?;
    let accountingd = require(clients.accountingd.as_ref(), "accountingd")?;
    // One account per Marktlokation: a mandate given before Lieferbeginn would
    // replace the one the predecessor still pays by.
    reads::account_is_own(&ctx)?;

    // `debtor_address` is **omitted** when absent, never sent as `null`.
    // `accountingd`'s `CreateMandateRequest` denies unknown fields and takes the
    // address as `#[serde(default)] AddressParts` — a plain struct, not an
    // `Option` — so `default` fills a *missing* key while an explicit `null` is
    // `invalid type: null, expected struct` and refuses the whole body. The
    // address is optional (EPC153-22 v2.2 sets no end date for the
    // unstructured form), so that is the normal case: every customer without
    // one would get a 422 on mandate registration.
    let mut body = serde_json::json!({
        "malo_id":      &malo_id,
        "lf_mp_id":     cfg.lf_mp_id(),
        "iban":         &req.iban,
        "bic":          req.bic,
        "kontoinhaber": req.kontoinhaber,
        "mandatsref":   mandatsref(&malo_id),
        "signed_at":    mako_fristen::heute().to_string(),
    });
    if let Some(addr) = req.debtor_address {
        body["debtor_address"] = addr;
    }

    match accountingd.post_json("/api/v1/sepa/mandates", &body).await {
        Ok((200..=299, body)) => Ok((StatusCode::CREATED, Json(body)).into_response()),
        Ok((status, body)) => relay_refusal("accountingd", status, body),
        Err(e) => Err(upstream_err(e)),
    }
}

/// A mandate reference unique to one mandate.
///
/// Kept under the SEPA scheme's 35-character limit for `MndtId`: the MaLo is 11
/// digits, so `PORTAL-` + 11 + `-` + 16 hex = 35 exactly.
fn mandatsref(malo_id: &str) -> String {
    let unique = uuid::Uuid::new_v4().simple().to_string();
    format!("PORTAL-{malo_id}-{}", &unique[..16])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The SEPA scheme caps `MndtId` at 35 characters, and a reference that is
    /// silently truncated by the bank stops matching the collections booked
    /// against it.
    #[test]
    fn a_mandate_reference_fits_the_sepa_field() {
        let r = mandatsref("51238696012");
        assert_eq!(r.len(), 35, "MndtId is capped at 35 characters: {r}");
        assert!(r.starts_with("PORTAL-51238696012-"));
    }

    /// Two mandates for the same MaLo on the same day are different mandates —
    /// a customer correcting a mistyped IBAN must not reuse the reference of
    /// the one being replaced.
    #[test]
    fn mandate_references_are_unique_per_mandate() {
        assert_ne!(mandatsref("51238696012"), mandatsref("51238696012"));
    }

    /// An unbounded `limit` on a customer-facing route reaches `billingd` as a
    /// full-table read.
    #[test]
    fn the_invoice_page_size_is_clamped_at_both_ends() {
        let clamp = |l: Option<u32>| l.unwrap_or(24).clamp(1, MAX_INVOICE_PAGE);
        assert_eq!(clamp(None), 24);
        assert_eq!(clamp(Some(0)), 1, "zero would return nothing");
        assert_eq!(clamp(Some(10_000)), MAX_INVOICE_PAGE);
    }
}

// ── Document inbox ────────────────────────────────────────────────────────────

/// `GET /api/v1/portal/{malo_id}/dokumente`
///
/// The customer's document inbox: what was actually issued to them — invoices,
/// Mahnungen, price-change notices — as `outputd` recorded it.
///
/// **Not the same list as `/invoices`.** That one is billing *records* —
/// what was calculated, drafts included. This is what the customer received.
///
/// Scoped by the authorised MaLo — `outputd` refuses an unscoped document query
/// outright — and, where the Marktlokation had another customer, by the
/// Kundennummer and the customer's own invoice numbers.
#[utoipa::path(
    get,
    path = "/api/v1/portal/{malo_id}/dokumente",
    tag = "documents",
    params(
        ("malo_id" = String, Path, description = "11-digit Marktlokations-ID the caller must own"),
        DokumenteQuery,
    ),
    responses(
        (status = 200, description = "outputd's documents issued to the customer", body = serde_json::Value),
        (status = 401, description = "No bearer token, an unverifiable one, or no customer behind it", body = ApiError),
        (status = 403, description = "The customer does not own this Marktlokation", body = ApiError),
        (status = 404, description = "The upstream holds nothing for this Marktlokation", body = ApiError),
        (status = 502, description = "The upstream service failed; its body is only logged", body = ApiError),
        (status = 503, description = "vertragd cannot answer the ownership check, or the upstream is not configured", body = ApiError),
    ),
)]
pub async fn get_dokumente(
    Extension(cfg): Cfg,
    Extension(clients): Clients,
    headers: HeaderMap,
    Path(malo_id): Path<String>,
    Query(q): Query<DokumenteQuery>,
) -> ApiResult<Response> {
    let ctx = authorize(&cfg, &clients, &headers, &malo_id).await?;
    let limit = q.limit.unwrap_or(50).clamp(1, 200);
    // An allowlist, not a passthrough — the value reaches outputd.
    let kind = q
        .kind
        .as_deref()
        .filter(|k| matches!(*k, "INVOICE" | "MAHNUNG" | "PREISANPASSUNG"));
    Ok(Json(reads::documents(&clients, &ctx, kind, limit).await?).into_response())
}

/// Filters for the document inbox.
#[derive(Debug, serde::Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct DokumenteQuery {
    /// `INVOICE`, `MAHNUNG` or `PREISANPASSUNG`. Anything else is ignored.
    pub kind: Option<String>,
    /// Page size, clamped to 1..=200; 50 when absent.
    pub limit: Option<u32>,
}

/// `GET /api/v1/portal/{malo_id}/dokumente/{document_id}`
///
/// The document itself — the bytes that were issued, not a re-render.
///
/// The document is read back and checked to be the customer's before anything is
/// streamed, as the invoice download does: a UUID is obscurity, not
/// authorization.
///
/// Fetching it also marks the portal delivery **read** — the evidence a
/// § 41f EnWG dispute asks about.
#[utoipa::path(
    get,
    path = "/api/v1/portal/{malo_id}/dokumente/{document_id}",
    tag = "documents",
    params(
        ("malo_id" = String, Path, description = "11-digit Marktlokations-ID the caller must own"),
        ("document_id" = uuid::Uuid, Path, description = "outputd document id"),
    ),
    responses(
        (status = 200, description = "The issued document's bytes, with the media type outputd recorded", body = String, content_type = "application/pdf"),
        (status = 401, description = "No bearer token, an unverifiable one, or no customer behind it", body = ApiError),
        (status = 403, description = "The customer does not own this Marktlokation", body = ApiError),
        (status = 404, description = "No such document, or it belongs to another Marktlokation", body = ApiError),
        (status = 502, description = "The upstream service failed; its body is only logged", body = ApiError),
        (status = 503, description = "vertragd cannot answer the ownership check, or the upstream is not configured", body = ApiError),
    ),
)]
pub async fn get_dokument(
    Extension(cfg): Cfg,
    Extension(clients): Clients,
    headers: HeaderMap,
    Path((malo_id, document_id)): Path<(String, uuid::Uuid)>,
) -> ApiResult<Response> {
    let ctx = authorize(&cfg, &clients, &headers, &malo_id).await?;
    let outputd = require(clients.outputd.as_ref(), "outputd")?;

    let document = reads::document(&clients, &ctx, document_id).await?;

    // Best-effort, before the bytes: a failed receipt must not withhold the
    // customer's own document.
    if let Some(delivery_id) = document["deliveries"]
        .as_array()
        .and_then(|ds| ds.iter().find(|d| d["channel"] == "PORTAL"))
        .and_then(|d| d["delivery_id"].as_str())
        && let Err(e) = outputd
            .post_json(
                &format!("/api/v1/deliveries/{delivery_id}/read"),
                &serde_json::Value::Null,
            )
            .await
    {
        tracing::warn!(%document_id, error = %e, "portald: could not record the portal read receipt");
    }

    match outputd
        .get_bytes(&format!("/api/v1/documents/{document_id}/content"))
        .await
    {
        Ok(Some((bytes, media_type))) => {
            let kind = document["kind"].as_str().unwrap_or("dokument");
            let name: String = document["subject_ref"]
                .as_str()
                .map_or_else(|| document_id.to_string(), str::to_owned)
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || c == '-' {
                        c
                    } else {
                        '_'
                    }
                })
                .collect();
            Ok((
                StatusCode::OK,
                [
                    (axum::http::header::CONTENT_TYPE, media_type),
                    (
                        axum::http::header::CONTENT_DISPOSITION,
                        format!(
                            "inline; filename=\"{}-{name}.pdf\"",
                            kind.to_ascii_lowercase()
                        ),
                    ),
                ],
                bytes,
            )
                .into_response())
        }
        Ok(None) => Err(ApiError::NotFound),
        Err(e) => Err(upstream_err(e)),
    }
}
