//! HTTP handlers for `accountingd`.
//!
//! Axum extractors are function parameters, so a handler that needs the pool,
//! the config, the ledger, the Cedar enforcer, a path, a query and a body is
//! already at seven before it has a line of body. The lint measures coupling,
//! which is the framework's here rather than this module's.
#![expect(
    clippy::too_many_arguments,
    reason = "a pedantic style lint this crate does not adopt"
)]
//!
//! ## Security model
//!
//! - **Inbound webhook** (`POST /webhook`): Standard Webhooks verification with
//!   the configured `erp_hmac_secret`.
//! - **REST endpoints**: OIDC JWT via the `Claims` extractor, then a Cedar
//!   check. Dev mode: synthetic claims.
//! - **MCP tools**: protected by `McpAuth` (API-key bearer or OIDC).

use axum::{
    Extension,
    body::Bytes,
    extract::{Path, Query},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
};
use mako_markt::bo4e::Bo4e;
use mako_service::ApiError;
use mako_service::Json;
use mako_service::cedar::CedarEnforcer;
use mako_service::oidc::Claims;
use serde::Deserialize;
use sqlx::{PgPool, Row as _};
use std::sync::Arc;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::{
    config::AccountingdConfig,
    pg::{
        CreateMandateRequest, UpdateAccountRequest, create_dunning_case_announced, create_mandate,
        fetch_account, fetch_account_by_id, fetch_mandate, fetch_vorauszahlung,
        jahresabschluss_already_settled, list_active_mandates, list_ledger, record_jahresabschluss,
        resolve_dunning_case, update_account_tenanted, upsert_account, upsert_vorauszahlung,
    },
    sepa::build_pain_008,
};
// Re-export sepa crate's validate_iban so test code can import from this module.
pub use sepa::validate_iban;

// ── Helpers ───────────────────────────────────────────────────────────────────

/// The 500 for a failure of this service: logged under an `error_id`, which
/// is all the body carries.
fn internal(e: anyhow::Error) -> axum::response::Response {
    ApiError::internal(e).into_response()
}

/// The answer a SEPA message gives when the Lieferant's legal name is not set:
/// `503 creditor_name_not_configured`, never the tenant in its place.
fn creditor_name_fehlt() -> ApiError {
    ApiError::unavailable(crate::config::CREDITOR_NAME_FEHLT)
        .with_code("creditor_name_not_configured")
}

/// The answer an EEG receipt gives when `[eeg] nb_mp_id` is not set:
/// `503 eeg_nb_not_configured`, never the Lieferant's MP-ID in its place.
fn eeg_nb_fehlt() -> ApiError {
    ApiError::unavailable(crate::config::EEG_NB_FEHLT).with_code("eeg_nb_not_configured")
}

/// The answer an EEG payout gives when `[eeg] debtor_iban` or `debtor_name`
/// is not set: `503 eeg_debtor_not_configured`, never the Lieferant's
/// `creditor_name` in its place.
fn eeg_debtor_fehlt() -> ApiError {
    ApiError::unavailable(crate::config::EEG_DEBTOR_FEHLT).with_code("eeg_debtor_not_configured")
}

/// The 404 for a MaLo this tenant keeps no account for.
fn account_not_found(malo_id: &str) -> axum::response::Response {
    ApiError::not_found(format!("account for MaLo {malo_id} not found")).into_response()
}

/// The answer a booking or ledger failure anywhere in `e`'s chain carries.
fn ledger_answer(e: &anyhow::Error) -> Option<ApiError> {
    e.chain().find_map(|c| {
        c.downcast_ref::<crate::booking::BookingError>()
            .map(crate::booking::BookingError::to_api)
            .or_else(|| {
                c.downcast_ref::<crate::ledger::LedgerError>()
                    .map(crate::ledger::LedgerError::to_api)
            })
    })
}

/// A write refused for what it was asked to store answers `422` with the
/// refusal; a database failure underneath is a `500` with an `error_id`, never
/// its text. A booking or ledger failure answers as it says.
fn refusal(e: impl Into<anyhow::Error>) -> ApiError {
    let e = e.into();
    if let Some(answer) = ledger_answer(&e) {
        return answer;
    }
    if e.chain().any(|c| c.is::<sqlx::Error>()) {
        ApiError::internal(e)
    } else {
        ApiError::unprocessable(format!("{e:#}"))
    }
}

/// The answer to a failed ledger-backed read or write.
///
/// A booking or ledger failure anywhere in the chain decides it: a refusal is
/// `422` (`409` for a reused key), an unknown subject `404`, a retryable failure
/// `503`, and only an integrity or storage failure `500` with an `error_id`. A
/// refusal is never answered `500`: a CloudEvent redelivered into the same
/// refusal books nothing, and an operator sent to the log finds a request to
/// correct, not an outage. Any other failure is `500`.
pub(crate) fn ledger_failure(e: impl Into<anyhow::Error>) -> ApiError {
    let e = e.into();
    ledger_answer(&e).unwrap_or_else(|| ApiError::internal(e))
}

/// Convert an amount in ct (i64, × 10⁻² EUR) to a `"1234.56"` EUR string.
/// Uses pure integer arithmetic — no f64.
pub fn format_ct_as_eur(ct: i64) -> String {
    let sign = if ct < 0 { "-" } else { "" };
    let abs = ct.unsigned_abs();
    format!("{sign}{}.{:02}", abs / 100, abs % 100)
}

// ── Account endpoints ─────────────────────────────────────────────────────────

/// `GET /api/v1/accounts/{malo_id}`
#[utoipa::path(
    get,
    path = "/api/v1/accounts/{malo_id}",
    tag = "accounts",
    params(
        ("malo_id" = String, Path, description = "11-digit Marktlokations-ID"),
        KontoQuery,
    ),
    responses(
        (status = 200, description = "Done", body = serde_json::Value),
        (status = 403, description = "Cedar `read-account` refused", body = ApiError),
    ),
)]
pub async fn get_account(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    Path(malo_id): Path<String>,
    Query(q): Query<KontoQuery>,
) -> impl IntoResponse {
    if let Err(e) = cedar.check(&claims.principal(), "read-account", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    let mp_id = q.mp_id.as_deref().unwrap_or(&cfg.lf_mp_id);
    match fetch_account(&pool, &malo_id, mp_id, &cfg.tenant).await {
        Ok(Some(row)) => Json(row).into_response(),
        Ok(None) => account_not_found(&malo_id),
        Err(e) => ApiError::internal(e).into_response(),
    }
}

/// `PUT /api/v1/accounts/{malo_id}`  — upsert account + update fields (IBAN, Abschlag)
#[utoipa::path(
    put,
    path = "/api/v1/accounts/{malo_id}",
    tag = "accounts",
    params(
        ("malo_id" = String, Path, description = "11-digit Marktlokations-ID"),
        KontoQuery,
    ),
    request_body = crate::pg::UpdateAccountRequest,
    responses(
        (status = 204, description = "Done"),
        (status = 403, description = "Cedar `write-account` refused", body = ApiError),
        (status = 422, description = "A refusal naming the rule that decided", body = ApiError),
    ),
)]
pub async fn put_account(
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    Extension(iban_key): Extension<Option<[u8; 32]>>,
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Path(malo_id): Path<String>,
    Query(q): Query<KontoQuery>,
    Json(req): Json<crate::pg::UpdateAccountRequest>,
) -> impl IntoResponse {
    if let Err(e) = cedar.check(&claims.principal(), "write-account", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    let mp_id = q.mp_id.as_deref().unwrap_or(&cfg.lf_mp_id).to_owned();
    // Not `let _ =`: the update below keys on the row this creates, so a failed
    // upsert surfaces as „account not found" — a 404 for what is actually a
    // database fault, which sends the operator looking for the wrong problem.
    if let Err(e) = upsert_account(&pool, &malo_id, &mp_id, &cfg.tenant).await {
        tracing::error!(error = %e, %malo_id, "accountingd: account upsert failed");
        return ApiError::internal(e).into_response();
    }
    match update_account_tenanted(&pool, &malo_id, &mp_id, &cfg.tenant, iban_key.as_ref(), req)
        .await
    {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => refusal(e).into_response(),
    }
}

/// `PUT /api/v1/accounts/{malo_id}/verbraucher` — the § 13 BGB status of the
/// account, as the vertragd contract records it.
///
/// One writer: Cedar `sync-verbraucher` is held to vertragd's service
/// principal, because the status decides the § 288 Abs. 2 BGB Verzugszins and
/// the Abs. 5 Pauschale and the contract is its one source. An operator token
/// cannot set it here, and `PUT /api/v1/accounts/{malo_id}` does not carry it.
/// Creates the account when it is not there yet.
#[utoipa::path(
    put,
    path = "/api/v1/accounts/{malo_id}/verbraucher",
    tag = "accounts",
    params(
        ("malo_id" = String, Path, description = "11-digit Marktlokations-ID"),
        AccountQuery,
    ),
    request_body = crate::pg::SetVerbraucherRequest,
    responses(
        (status = 204, description = "Done"),
        (status = 403, description = "Cedar `sync-verbraucher` refused", body = ApiError),
        (status = 422, description = "A refusal naming the rule that decided", body = ApiError),
    ),
)]
pub async fn put_account_verbraucher(
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Path(malo_id): Path<String>,
    Query(q): Query<AccountQuery>,
    Json(req): Json<crate::pg::SetVerbraucherRequest>,
) -> impl IntoResponse {
    if let Err(e) = cedar.check(&claims.principal(), "sync-verbraucher", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    let lf_mp_id = q.lf_mp_id.as_deref().unwrap_or(&cfg.lf_mp_id).to_owned();
    if let Err(e) = upsert_account(&pool, &malo_id, &lf_mp_id, &cfg.tenant).await {
        tracing::error!(error = %e, %malo_id, "accountingd: account upsert failed");
        return ApiError::internal(e).into_response();
    }
    match crate::pg::set_verbraucher(
        &pool,
        &malo_id,
        &lf_mp_id,
        &cfg.tenant,
        req.verbraucher.flatten(),
    )
    .await
    {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => refusal(e).into_response(),
    }
}

/// `GET /api/v1/accounts/{malo_id}/balance` — the open-items balance
/// (`crate::reads::balance`, shared with MCP `get_balance`).
#[utoipa::path(
    get,
    path = "/api/v1/accounts/{malo_id}/balance",
    tag = "accounts",
    params(("malo_id" = String, Path, description = "11-digit Marktlokations-ID"), KontoQuery),
    extensions(("x-mcp" = json!({"tool":"get_balance","level":"read","manual":true}))),
    responses(
        (status = 200, description = "The balance", body = crate::reads::Kontostand),
        (status = 403, description = "Cedar `read-account` refused"),
        (status = 404, description = "`account_not_found`"),
    ),
)]
pub async fn get_balance(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    Path(malo_id): Path<String>,
    Query(q): Query<KontoQuery>,
) -> Result<Json<crate::reads::Kontostand>, ApiError> {
    if let Err(e) = cedar.check(&claims.principal(), "read-account", &cfg.tenant) {
        return Err(ApiError::forbidden(e.to_string()));
    }
    crate::reads::balance(
        &pool,
        &cfg.tenant,
        &malo_id,
        q.mp_id.as_deref().unwrap_or(&cfg.lf_mp_id),
    )
    .await
    .map(Json)
}

/// `GET /api/v1/accounts/{malo_id}/ledger` — the newest movements with the
/// balance the window opens at (`crate::reads::ledger`, shared with MCP
/// `list_ledger`).
#[utoipa::path(
    get,
    path = "/api/v1/accounts/{malo_id}/ledger",
    tag = "accounts",
    params(("malo_id" = String, Path, description = "11-digit Marktlokations-ID"), LedgerQuery),
    extensions(("x-mcp" = json!({"tool":"list_ledger","level":"read","manual":true}))),
    responses(
        (status = 200, description = "The statement window", body = crate::reads::Kontoauszug),
        (status = 403, description = "Cedar `read-account` refused"),
        (status = 404, description = "`account_not_found`"),
    ),
)]
pub async fn get_ledger(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(ledger): Extension<Arc<crate::ledger::PgLedger>>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    Path(malo_id): Path<String>,
    Query(q): Query<LedgerQuery>,
) -> Result<Json<crate::reads::Kontoauszug>, ApiError> {
    if let Err(e) = cedar.check(&claims.principal(), "read-account", &cfg.tenant) {
        return Err(ApiError::forbidden(e.to_string()));
    }
    crate::reads::ledger(
        &pool,
        &ledger,
        &cfg.tenant,
        &malo_id,
        q.mp_id.as_deref().unwrap_or(&cfg.lf_mp_id),
        q.limit,
    )
    .await
    .map(Json)
}

/// `GET /api/v1/accounts/{malo_id}/kontoauszug`  — account statement (portald-consumable)
#[utoipa::path(
    get,
    path = "/api/v1/accounts/{malo_id}/kontoauszug",
    tag = "accounts",
    params(
        ("malo_id" = String, Path, description = "11-digit Marktlokations-ID"),
        KontoauszugQuery,
    ),
    responses(
        (status = 200, description = "Done", body = serde_json::Value),
        (status = 403, description = "Cedar `read-account` refused", body = ApiError),
        (status = 422, description = "A refusal naming the rule that decided", body = ApiError),
    ),
)]
pub async fn get_kontoauszug(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(ledger): Extension<Arc<crate::ledger::PgLedger>>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    Path(malo_id): Path<String>,
    Query(q): Query<KontoauszugQuery>,
) -> impl IntoResponse {
    if let Err(e) = cedar.check(&claims.principal(), "read-account", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    let mp_id = q.mp_id.as_deref().unwrap_or(&cfg.lf_mp_id);
    // `from`/`to` narrow the statement to a period. Both are needed for a
    // period: a bare `to` is the cumulative position through that date, which is
    // a balance rather than a Kontoauszug, and a bare `from` has no closing
    // date to open the *next* one at.
    let unprocessable = |msg: String| ApiError::unprocessable(msg).into_response();
    let (from, to) = match (
        optional_date("from", q.from.as_deref()),
        optional_date("to", q.to.as_deref()),
    ) {
        (Ok(from), Ok(to)) => (from, to),
        (Err(e), _) | (_, Err(e)) => return unprocessable(e),
    };
    let period = match (from, to) {
        (None, None) => None,
        (Some(from), Some(to)) if from > to => {
            return unprocessable("from must not be after to".to_owned());
        }
        (Some(from), Some(to)) => Some((from, to)),
        _ => return unprocessable("from and to must be given together".to_owned()),
    };
    let account = match fetch_account(&pool, &malo_id, mp_id, &cfg.tenant).await {
        Ok(Some(a)) => a,
        Ok(None) => return account_not_found(&malo_id),
        Err(e) => return ApiError::internal(e).into_response(),
    };
    let query = period.map_or_else(doubleentry::BalanceQuery::all, |(from, to)| {
        doubleentry::BalanceQuery::between(from, to)
    });
    let window = match list_ledger(&ledger, &pool, &cfg.tenant, mp_id, &malo_id, &query, 500).await
    {
        Ok(e) => e,
        Err(e) => return ledger_failure(e).into_response(),
    };
    // Eröffnungs- und Schlusssaldo: the two figures that make the page add up.
    // The closing figure is the opening plus everything on it, not the account's
    // current balance — a statement for last March must not close at today's.
    let bewegung_ct: i64 = window.lines.iter().map(|l| l.signed_ct).sum();
    Json(serde_json::json!({
        "malo_id": malo_id,
        "mp_id": mp_id,
        "from": period.map(|(from, _)| from.to_string()),
        "to": period.map(|(_, to)| to.to_string()),
        "eroeffnungssaldo_ct": window.opening_ct,
        "bewegung_ct": bewegung_ct,
        "schlusssaldo_ct": window.opening_ct + bewegung_ct,
        "balance_ct": account.balance_ct,
        "abschlag_ct": account.abschlag_ct,
        "generated_at": OffsetDateTime::now_utc().to_string(),
        "entries": window.lines,
    }))
    .into_response()
}

/// An optional ISO 8601 date query parameter: absent or empty is `None`, a
/// malformed one is refused naming the field.
fn optional_date(field: &str, raw: Option<&str>) -> Result<Option<time::Date>, String> {
    raw.filter(|s| !s.is_empty())
        .map(|s| mako_service::dates::parse_iso_date(field, s))
        .transpose()
        .map_err(|e| e.to_string())
}

#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct AbschlaegeQuery {
    pub lf_mp_id: Option<String>,
    /// Inclusive lower bound on the advance's `periode` (ISO 8601 date).
    pub from: Option<String>,
    /// Inclusive upper bound on the advance's `periode` (ISO 8601 date).
    pub to: Option<String>,
    /// Include advances that were demanded but not received, and ones a
    /// previous settling invoice already absorbed. Default `false`.
    ///
    /// Off by default because the caller is a settling invoice, and
    /// § 14 Abs. 5 Satz 2 UStG lets one deduct „die **vereinnahmten**
    /// Teilentgelte" — the advances actually received. Deducting a demanded but
    /// unpaid advance would hand the customer a settlement that credits money
    /// nobody paid.
    pub include_open: Option<bool>,
}

/// `GET /api/v1/accounts/{malo_id}/abschlaege`
///
/// The advances of one Marktlokation in a period, in exactly the shape a
/// settling invoice deducts them: date, gross amount, and **the VAT rate the
/// advance was raised at** (§ 14 Abs. 5 Satz 2 UStG — an Endrechnung deducts
/// the part-payments *and the tax attributable to them*, and a gross figure
/// alone cannot express that when a rate changed mid-year).
///
/// This is the read `billingd`'s § 40b sweep needs to issue a lawful
/// Jahresrechnung unattended. Without it the sweep refused every annual
/// settlement, because it could not itemise or deduct the advances § 40 Abs. 1
/// EnWG requires it to show — the correct refusal, but it left automated annual
/// billing switched off.
///
/// **On the service graph.** `accountingd` sits downstream of `billingd` for
/// *events* (`de.mako.billing.rechnung.erstellt` → the receivable). This is a read
/// in the other direction, at billing time, and it does not invert anything:
/// the advance register is customer-account state that only the ledger holds,
/// exactly as SAP IS-U billing reads FI-CA advances. What would invert the
/// graph is `accountingd` computing an invoice, and it does not.
///
/// Response: `[{ "datum", "betrag_eur", "ust_satz", "beschreibung" }]` —
/// `energy_billing::AbschlagDeduction` verbatim, oldest first, plus
/// `reference`, `offen_ct` and `verrechnet_mit` for reconciliation.
#[utoipa::path(
    get,
    path = "/api/v1/accounts/{malo_id}/abschlaege",
    tag = "accounts",
    params(
        ("malo_id" = String, Path, description = "11-digit Marktlokations-ID"),
        AbschlaegeQuery,
    ),
    responses(
        (status = 200, description = "Done", body = serde_json::Value),
        (status = 403, description = "Cedar `read-account` refused", body = ApiError),
        (status = 400, description = "A malformed parameter", body = ApiError),
    ),
)]
pub async fn get_abschlaege(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(ledger): Extension<Arc<crate::ledger::PgLedger>>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    Path(malo_id): Path<String>,
    Query(q): Query<AbschlaegeQuery>,
) -> impl IntoResponse {
    if let Err(e) = cedar.check(&claims.principal(), "read-account", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    let lf_mp_id = q.lf_mp_id.as_deref().unwrap_or(&cfg.lf_mp_id);
    let parse = |label: &str, raw: Option<&str>, fallback: time::Date| match raw {
        None => Ok(fallback),
        Some(s) => time::Date::parse(s, &time::format_description::well_known::Iso8601::DEFAULT)
            .map_err(|e| format!("{label}: {e} (expected ISO 8601, e.g. 2026-01-01)")),
    };
    let epoch = time::Date::from_calendar_date(1970, time::Month::January, 1)
        .unwrap_or(time::OffsetDateTime::UNIX_EPOCH.date());
    let from = match parse("from", q.from.as_deref(), epoch) {
        Ok(d) => d,
        Err(e) => return ApiError::bad_request(e).into_response(),
    };
    let to = match parse("to", q.to.as_deref(), mako_fristen::heute()) {
        Ok(d) => d,
        Err(e) => return ApiError::bad_request(e).into_response(),
    };
    if from > to {
        return ApiError::bad_request("from must not be after to").into_response();
    }
    match fetch_account(&pool, &malo_id, lf_mp_id, &cfg.tenant).await {
        Ok(Some(_)) => {}
        Ok(None) => return account_not_found(&malo_id),
        Err(error) => return ApiError::internal(error).into_response(),
    }
    let all = match crate::pg::list_abschlag_forderungen(
        &ledger,
        &pool,
        &cfg.tenant,
        &malo_id,
        lf_mp_id,
        from,
        to,
    )
    .await
    {
        Ok(v) => v,
        Err(e) => return ledger_failure(e).into_response(),
    };
    let include_open = q.include_open.unwrap_or(false);
    let out: Vec<serde_json::Value> = all
        .into_iter()
        .filter(|a| include_open || a.deductible())
        .map(|a| {
            serde_json::json!({
                // `AbschlagDeduction` field names, so the caller deserialises
                // straight into the engine's type.
                "datum":          a.faellig_am.to_string(),
                "betrag_eur":     format_ct_as_eur(a.betrag_ct),
                "ust_satz":       a.ust_satz.to_string(),
                "beschreibung":   format!(
                    "Abschlag {:04}-{:02}",
                    a.periode.year(),
                    a.periode.month() as u8
                ),
                // Reconciliation, ignored by the engine.
                "reference":      a.reference,
                "offen_ct":       a.offen_ct,
                "verrechnet_mit": a.verrechnet_mit,
            })
        })
        .collect();
    Json(out).into_response()
}

/// Body of `PUT /api/v1/accounts/{malo_id}/abschlag`.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct PutAbschlagRequest {
    /// The new monthly Abschlag in ct (× 10⁻² EUR). Required.
    pub abschlag_ct: i64,
}

/// The `422` for a BO4E document an operator entered with a key BO4E does not
/// define: the gate keeps such a key under `_additional`, where the field it
/// was meant to fill would read back absent.
fn bo4e_refusal(r: &mako_markt::bo4e::Bo4eRejection) -> ApiError {
    ApiError::unprocessable_with(r.to_string(), serde_json::Value::Object(r.detail()))
}

/// `PUT /api/v1/accounts/{malo_id}/abschlag`  — update monthly advance payment
#[utoipa::path(
    put,
    path = "/api/v1/accounts/{malo_id}/abschlag",
    tag = "accounts",
    params(
        ("malo_id" = String, Path, description = "11-digit Marktlokations-ID"),
    ),
    request_body = PutAbschlagRequest,
    extensions(("x-mcp" = json!({"tool":"update_abschlag","level":"act-with-approval"}))),
    responses(
        (status = 204, description = "Done"),
        (status = 403, description = "Cedar `write-account` refused", body = ApiError),
        (status = 422, description = "A refusal naming the rule that decided", body = ApiError),
    ),
)]
pub async fn put_abschlag(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    Path(malo_id): Path<String>,
    Json(body): Json<PutAbschlagRequest>,
) -> impl IntoResponse {
    if let Err(e) = cedar.check(&claims.principal(), "write-account", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    match update_account_tenanted(
        &pool,
        &malo_id,
        &cfg.lf_mp_id,
        &cfg.tenant,
        None,
        crate::pg::UpdateAccountRequest {
            iban: None,
            mandatsref: None,
            abschlag_ct: Some(body.abschlag_ct),
            billing_day: None,
            address: Default::default(),
        },
    )
    .await
    {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => refusal(e).into_response(),
    }
}

#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(deny_unknown_fields)]
pub struct AccountQuery {
    /// The Lieferant's MP-ID the customer account is kept under; defaults to
    /// the configured `lf_mp_id`.
    pub lf_mp_id: Option<String>,
}

/// Query for the endpoints that serve every account — a Lieferant's customer
/// and a Netzbetreiber's EEG plant alike.
#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(deny_unknown_fields)]
pub struct KontoQuery {
    /// The own MP-ID the account is kept under — the Lieferant's for a
    /// customer, `[eeg] nb_mp_id` for an EEG plant; defaults to the
    /// configured `lf_mp_id`.
    pub mp_id: Option<String>,
}

/// Query for `GET /api/v1/accounts/{malo_id}/kontoauszug`.
#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct KontoauszugQuery {
    /// The own MP-ID the account is kept under — the Lieferant's for a
    /// customer, `[eeg] nb_mp_id` for an EEG plant; defaults to the
    /// configured `lf_mp_id`.
    pub mp_id: Option<String>,
    /// Inclusive start of the statement period (ISO 8601 date).
    pub from: Option<String>,
    /// Inclusive end of the statement period (ISO 8601 date).
    pub to: Option<String>,
}

#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct LedgerQuery {
    /// The own MP-ID the account is kept under — the Lieferant's for a
    /// customer, `[eeg] nb_mp_id` for an EEG plant; defaults to the
    /// configured `lf_mp_id`.
    pub mp_id: Option<String>,
    /// Maximum movements, newest first (default 100, at most 1000); what is
    /// cut off is folded into `opening_ct`.
    pub limit: Option<i64>,
}

// ── CloudEvent ingest (webhook) ───────────────────────────────────────────────

/// `POST /webhook` — ingest CloudEvents from billingd, invoicd, einsd, netzbilanzd.
///
/// ## Security
///
/// When `erp_hmac_secret` is configured, the Standard Webhooks headers
/// is verified before any processing. Requests without a valid signature are rejected
/// with HTTP 403 to prevent fake invoice injection.
///
/// Supported event types:
/// - `de.mako.billing.rechnung.erstellt` → debit entry
/// - `de.mako.invoic.receipt.disputed`   → no entry (dispute logged)
/// - `de.mako.eeg.verguetung.berechnet`  → credit entry (EEG settlement)
pub async fn ingest_webhook(
    Extension(pool): Extension<PgPool>,
    Extension(ledger): Extension<Arc<crate::ledger::PgLedger>>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    headers: HeaderMap,
    body: Bytes,
) -> impl IntoResponse {
    // ── Inbound Standard Webhooks verification ────────────────────────
    use secrecy::ExposeSecret;
    let secret = cfg.erp_hmac_secret.as_ref().map(|s| s.expose_secret());
    let ce = match mako_service::webhook::verify_cloud_event(&cfg.tenant, secret, &headers, &body) {
        Ok(event) => event,
        Err(err) => return err.into_response(),
    };

    let ce_type = ce.get("type").and_then(|v| v.as_str()).unwrap_or("");
    // A CloudEvent id is mandatory (CE spec) and is the ledger idempotency key —
    // without it a redelivery could not be deduplicated, so reject it outright.
    let Some(ce_id) = ce
        .get("id")
        .and_then(|v| v.as_str())
        .filter(|id| !id.trim().is_empty())
        .map(str::to_owned)
    else {
        tracing::warn!("accountingd: CloudEvent without an id — cannot deduplicate, rejected");
        return ApiError::bad_request(
            "CloudEvent carries no id — a redelivery could not be deduplicated",
        )
        .into_response();
    };
    let data = ce.get("data");
    let today = mako_fristen::heute();

    match ce_type {
        // ── Billing invoice (billingd) ────────────────────────────────────────
        // de.mako.billing.rechnung.erstellt:
        //   is_correction=false → RECHNUNG debit  (customer owes money)
        //   is_correction=true  → STORNO debit/credit (negated amount; billing reversal)
        mako_events::billing::RECHNUNG_ERSTELLT => {
            let expected = mako_service::source("billingd", &cfg.tenant);
            if ce.get("source").and_then(serde_json::Value::as_str) != Some(expected.as_str()) {
                return ApiError::forbidden("invoice source does not match this deployment")
                    .with_code("invoice_source_mismatch")
                    .into_response();
            }
            // A Sammelrechnung identifies its collective account by the Rahmenvertrag.
            let Some(malo_id) = data
                .and_then(|d| d.get("malo_id"))
                .and_then(serde_json::Value::as_str)
                .filter(|id| !id.trim().is_empty())
            else {
                return ApiError::unprocessable("invoice event requires its account identifier")
                    .with_code("invalid_invoice_account")
                    .into_response();
            };
            let Some(lf_mp_id) = data
                .and_then(|d| d.get("lf_mp_id"))
                .and_then(serde_json::Value::as_str)
                .filter(|id| rubo4e::identifiers::MarktpartnerId::new(id).is_ok())
            else {
                return ApiError::unprocessable("invoice event requires the issuer's MP-ID")
                    .with_code("invalid_invoice_issuer")
                    .into_response();
            };
            let is_correction: bool = data
                .and_then(|d| d.get("is_correction"))
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let invoice = &ce["data"]["rechnung"];
            let cents = |field: &str| {
                invoice[field]["wert"]
                    .as_str()
                    .and_then(crate::guthaben::eur_to_ct)
            };
            // The receivable is the invoice's **gross**: that is what it charges
            // for the supply. Advances already demanded were debited when they
            // were raised, so booking the gross alone would have the customer
            // owe the period twice — the deduction the document itself states
            // (`gesamtbrutto − zuZahlen`, § 14 Abs. 5 Satz 2 UStG) is booked
            // separately as an `ABSCHLAG_VERRECHNUNG` credit below.
            //
            // An unreadable `gesamtbrutto` is not a zero invoice. Treating it as
            // one acknowledges the event and books no receivable, so the supply
            // is billed and never collected, with nothing in the log to find.
            // The payload cannot improve on redelivery, so this is a 422.
            let Some(amount_ct) = cents("gesamtbrutto") else {
                tracing::error!(
                    ce_id = %ce_id,
                    malo_id,
                    "accountingd: invoice event carries no readable gesamtbrutto — refusing \
                     rather than booking nothing"
                );
                return ApiError::unprocessable("invoice event carries no readable gesamtbrutto")
                    .with_code("invalid_invoice_amount")
                    .into_response();
            };
            let verrechnete_abschlaege_ct = if invoice["zuZahlen"].is_null() {
                0
            } else {
                let Some(zu_zahlen) = cents("zuZahlen") else {
                    return ApiError::unprocessable("invoice event carries an invalid zuZahlen")
                        .with_code("invalid_invoice_amount")
                        .into_response();
                };
                let difference = (i128::from(amount_ct) - i128::from(zu_zahlen)).max(0);
                let Ok(deduction) = i64::try_from(difference) else {
                    return ApiError::unprocessable(
                        "invoice advance deduction exceeds the cent range",
                    )
                    .with_code("invalid_invoice_amount")
                    .into_response();
                };
                deduction
            };
            let rechnungsnummer = data
                .and_then(|d| d.get("rechnung"))
                .and_then(|r| r.get("rechnungsnummer"))
                .and_then(|v| v.as_str())
                .unwrap_or(&ce_id)
                .to_owned();
            // A Schlussrechnung ending in a Guthaben owes it back within two
            // weeks (§ 40c Abs. 3 EnWG). Read before anything is booked: an
            // event that cannot state the due date is refused whole, not
            // booked without its payout item.
            let guthaben = match data.map(crate::guthaben::aus_rechnung).transpose() {
                Ok(g) => g.flatten(),
                Err(reason) => {
                    tracing::error!(ce_id = %ce_id, malo_id, %reason, "accountingd: invoice event refused");
                    return ApiError::unprocessable(reason)
                        .with_code("credit_without_due_date")
                        .into_response();
                }
            };
            // The receivable is posted against this row. Answering 200 with no
            // account means the invoice is never booked and the sender is told
            // it landed — so a failure here is a 500 that earns a redelivery,
            // the same choice the ledger write below makes.
            let account_id = match upsert_account(&pool, malo_id, lf_mp_id, &cfg.tenant).await {
                Ok(id) => id,
                Err(e) => {
                    return ApiError::internal(e.context(format!(
                        "account upsert for MaLo {malo_id} — returning 500 so the sender redelivers"
                    )))
                    .into_response();
                }
            };

            // Learn the commodity from the invoice. It drives the ISO 20022
            // `Purp/Cd` on the next direct debit (`ELEC` / `GASB` / `WTER`) —
            // what the debtor's statement and their accounting software read to
            // categorise the collection. Best-effort: a failure here must never
            // hold up the receivable.
            if let Some(sparte) = data
                .and_then(|d| d.get("rechnung"))
                .and_then(|r| r.get("sparte"))
                .and_then(|v| v.as_str())
                .filter(|s| {
                    matches!(
                        *s,
                        "STROM" | "GAS" | "FERNWAERME" | "NAHWAERME" | "WASSER" | "ABWASSER"
                    )
                })
                && let Err(e) =
                    crate::pg::set_account_sparte(&pool, account_id, &cfg.tenant, sparte).await
            {
                tracing::warn!(error = %e, malo_id, "accountingd: could not record account Sparte");
            }

            if amount_ct != 0 {
                let record_id = data
                    .and_then(|d| d.get("record_id"))
                    .and_then(|v| v.as_str());
                // STORNO: billing reversal (Stornorechnung). Amount already negated by billingd.
                // RECHNUNG: normal invoice debit.
                let (entry_type, description) = if is_correction {
                    ("STORNO", "Stornorechnung / Korrekturrechnung")
                } else {
                    ("RECHNUNG", "Kundenrechnung")
                };
                if let Err(e) = crate::pg::post_entry(
                    &ledger,
                    &pool,
                    &cfg.tenant,
                    malo_id,
                    lf_mp_id,
                    entry_type,
                    amount_ct,
                    &ce_id,
                    Some(&ce_id),
                    record_id,
                    today,
                    today,
                    Some(description),
                    None,
                )
                .await
                {
                    return ledger_failure(e.context(format!(
                        "ledger write for MaLo {malo_id} — returning 500 so the sender redelivers"
                    )))
                    .into_response();
                }
            }
            // The advances this invoice settled stop being advances. A
            // Storno reverses its original's gross, and the original's
            // Verrechnung is reversed by re-billing the released period —
            // so only an ordinary invoice books one.
            if !is_correction
                && verrechnete_abschlaege_ct > 0
                && let Err(e) = crate::pg::verrechne_abschlaege(
                    &ledger,
                    &pool,
                    &cfg.tenant,
                    malo_id,
                    lf_mp_id,
                    verrechnete_abschlaege_ct,
                    &rechnungsnummer,
                    &format!("{ce_id}:abschlag-verrechnung"),
                    today,
                )
                .await
            {
                return ledger_failure(e.context(format!(
                    "Abschlag-Verrechnung for MaLo {malo_id} — returning 500 so the sender \
                         redelivers; without it the customer owes the period twice"
                )))
                .into_response();
            }
            // SR-058: one item per Schlussrechnung (keyed on its number), and
            // its Storno cancels it. A failure is a 500: the booking above
            // replays as a no-op on redelivery, the item is raised then.
            if let Some(credit) = &guthaben
                && let Err(e) =
                    crate::guthaben::raise(&pool, &cfg.tenant, malo_id, lf_mp_id, credit, &ce_id)
                        .await
            {
                return ApiError::internal(e.context(format!(
                    "credit payout for {} — returning 500 so the sender redelivers",
                    credit.rechnungsnummer
                )))
                .into_response();
            }
            if is_correction
                && let Some(original) = data
                    .and_then(|d| d.get("rechnung"))
                    .and_then(|r| r.get("originalRechnungsnummer"))
                    .and_then(|v| v.as_str())
                && let Err(e) = crate::guthaben::cancel(&pool, &cfg.tenant, original, &ce_id).await
            {
                return ApiError::internal(e.context(format!(
                    "credit payout cancellation for {original} — returning 500 so the sender \
                     redelivers"
                )))
                .into_response();
            }
            StatusCode::OK.into_response()
        }

        // ── EEG settlement receipts (einsd) ──────────────────────────────────
        // de.mako.eeg.verguetung.berechnet   → EEG_GUTSCHRIFT
        // de.mako.eeg.marktpraemie.berechnet → EEG_MARKTPRAEMIE
        // Automatic mode orders the outstanding payment.
        // Both book what the receipt changes its chain by, never a correction's
        // whole amount again — see `crate::eeg_auszahlung`.
        mako_events::eeg::VERGUETUNG_BERECHNET => {
            ingest_eeg_beleg(
                &pool,
                &ledger,
                &cfg,
                &ce,
                ce_id,
                crate::eeg_auszahlung::Art::Verguetung,
                today,
            )
            .await
        }
        mako_events::eeg::MARKTPRAEMIE_BERECHNET => {
            ingest_eeg_beleg(
                &pool,
                &ledger,
                &cfg,
                &ce,
                ce_id,
                crate::eeg_auszahlung::Art::Marktpraemie,
                today,
            )
            .await
        }

        _ => {
            tracing::debug!(ce_type, "accountingd: unknown CloudEvent type — ignored");
            StatusCode::OK.into_response()
        }
    }
}

/// An EEG settlement receipt CloudEvent, read into a [`crate::eeg_auszahlung::Beleg`].
///
/// Every field the chain rules need is required: a receipt without its
/// plant, billing month, receipt id or chain position (`ketten_folge`) cannot
/// be placed in its chain, and one without an amount cannot be booked — each
/// is refused rather than defaulted (a defaulted month books the receipt into
/// the wrong chain).
fn eeg_beleg_aus(
    ce: &serde_json::Value,
    ce_id: &str,
    art: crate::eeg_auszahlung::Art,
) -> Result<crate::eeg_auszahlung::Beleg, String> {
    let data = ce.get("data").ok_or("the event carries no data")?;
    let text = |k: &str| {
        data.get(k)
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .map(str::to_owned)
    };
    let pflicht = |k: &str| text(k).ok_or_else(|| format!("data.{k} is missing"));
    let uuid = |k: &str| -> Result<Option<uuid::Uuid>, String> {
        match data.get(k) {
            None | Some(serde_json::Value::Null) => Ok(None),
            Some(v) => v
                .as_str()
                .and_then(|s| s.parse().ok())
                .map(Some)
                .ok_or_else(|| format!("data.{k} is not a UUID")),
        }
    };
    let smallint = |k: &str| {
        data.get(k)
            .and_then(serde_json::Value::as_i64)
            .and_then(|v| i16::try_from(v).ok())
            .ok_or_else(|| format!("data.{k} is missing or not a year/month"))
    };
    let billing_month = smallint("billing_month")?;
    if !(1..=12).contains(&billing_month) {
        return Err("data.billing_month must be 1–12".into());
    }
    let net = crate::guthaben::eur_to_ct(&pflicht("settlement_eur")?)
        .ok_or("data.settlement_eur is outside the ledger's cent range or is not a decimal")?;
    let document = [
        "gutschrift_nummer",
        "gutschrift_brutto_eur",
        "gutschrift_steuer_eur",
    ];
    let has_document = document
        .iter()
        .any(|k| data.get(k).is_some_and(|v| !v.is_null()));
    let model = pflicht("settlement_model")?;
    let anspruch_ct = match (art, model.as_str(), has_document) {
        (
            crate::eeg_auszahlung::Art::Marktpraemie,
            "DIREKTVERMARKTUNG" | "AUSSCHREIBUNG",
            false,
        ) => net,
        (crate::eeg_auszahlung::Art::Verguetung, _, false) if net == 0 => 0,
        (
            crate::eeg_auszahlung::Art::Verguetung,
            "VERGUETUNG" | "AUSFALLVERGUETUNG" | "POST_EEG_SPOT",
            true,
        ) => {
            pflicht("gutschrift_nummer")?;
            let cents = |field: &str| -> Result<i64, String> {
                let value = pflicht(field)?;
                let decimal = rust_decimal::Decimal::from_str_exact(&value).ok();
                if decimal.is_none_or(|v| v.normalize().scale() > 2) {
                    return Err(format!("data.{field} is not a document amount in cents"));
                }
                crate::guthaben::eur_to_ct(&value)
                    .ok_or_else(|| format!("data.{field} is outside the ledger range"))
            };
            let gross = cents("gutschrift_brutto_eur")?;
            let tax = cents("gutschrift_steuer_eur")?;
            if gross.checked_sub(tax) != Some(net) || (tax != 0 && tax.signum() != net.signum()) {
                return Err("The Gutschrift gross less VAT must equal the settled net".into());
            }
            gross
        }
        _ => return Err("The settlement model and tax document do not support this payout".into()),
    };
    // The position einsd assigned in the write that recorded the receipt — the
    // chain's order. The event's `time` is einsd's clock, which two replicas
    // can skew, so it orders nothing.
    let ketten_folge = data
        .get("ketten_folge")
        .and_then(serde_json::Value::as_i64)
        .filter(|f| *f > 0)
        .ok_or("data.ketten_folge is missing or not a positive integer — the receipt cannot be ordered in its chain")?;
    // Object member order does not change a receipt. Redelivery must bind the full
    // payload, including bank routing and any tax document evidence.
    let mut payload = serde_json::json!([art.token(), data]);
    payload.sort_all_objects();
    let receipt_digest = *blake3::hash(payload.to_string().as_bytes()).as_bytes();
    Ok(crate::eeg_auszahlung::Beleg {
        source_ce_id: ce_id.to_owned(),
        receipt_digest,
        art,
        receipt_id: uuid("receipt_id")?.ok_or("data.receipt_id is missing")?,
        korrektur_von: uuid("korrektur_von")?,
        tr_id: pflicht("tr_id")?,
        malo_id: pflicht("malo_id")?,
        billing_year: smallint("billing_year")?,
        billing_month,
        anspruch_ct,
        vat_ct: anspruch_ct
            .checked_sub(net)
            .ok_or("VAT is outside the ledger range")?,
        ketten_folge,
        bank_iban: text("bank_iban"),
        zahlungsempfaenger: text("zahlungsempfaenger"),
        anschrift: zahlungsempfaenger_anschrift(data)?,
        sect52_aufgerechnet_ct: sect52_aufgerechnet_ct(data)?,
    })
}

/// `data.zahlungsempfaenger_anschrift` — the payee's structured `PstlAdr`;
/// empty where the receipt states none.
///
/// One that is stated is held to the rules the pain.001 applies, so a receipt
/// whose address the payout could not carry is refused at intake rather than
/// leaving every payout of its chain unorderable.
fn zahlungsempfaenger_anschrift(
    data: &serde_json::Value,
) -> Result<crate::sepa::AddressParts, String> {
    let anschrift = match data.get("zahlungsempfaenger_anschrift") {
        None | Some(serde_json::Value::Null) => return Ok(crate::sepa::AddressParts::default()),
        Some(v) => serde_json::from_value::<crate::sepa::AddressParts>(v.clone())
            .map_err(|e| format!("data.zahlungsempfaenger_anschrift: {e}"))?,
    };
    anschrift
        .to_postal_address()
        .map_err(|e| format!("data.zahlungsempfaenger_anschrift: {e}"))?;
    Ok(anschrift)
}

/// `data.sect52.aufgerechnet_eur` in ct — the § 52 Abs. 6 Satz 2 EEG 2023
/// set-off einsd states beside the receipt's claim; 0 where it states none.
fn sect52_aufgerechnet_ct(data: &serde_json::Value) -> Result<i64, String> {
    let Some(setoff) = data.get("sect52").filter(|value| !value.is_null()) else {
        return Ok(0);
    };
    let amount = match setoff.get("aufgerechnet_eur") {
        Some(serde_json::Value::String(value)) => value.clone(),
        Some(serde_json::Value::Number(value)) => value.to_string(),
        _ => return Err("data.sect52 requires a decimal aufgerechnet_eur".into()),
    };
    if amount.starts_with('-') {
        return Err("data.sect52.aufgerechnet_eur must be non-negative".into());
    }
    crate::guthaben::eur_to_ct(&amount).ok_or_else(|| {
        "data.sect52.aufgerechnet_eur is outside the ledger's cent range or is not a decimal".into()
    })
}

/// `de.mako.eeg.verguetung.berechnet` / `de.mako.eeg.marktpraemie.berechnet`: record the
/// receipt in its chain, book what it changes the chain by, and — under
/// `payout_mode = "automatic"` — pay what the chain has outstanding.
///
/// Every failure answers an error so the sender redelivers: a refused payload
/// — a second receipt at a taken chain position among them — `422` (einsd
/// dead-letters it), an unset `[eeg] nb_mp_id` `503 eeg_nb_not_configured`,
/// anything else `500`. A redelivery is safe —
/// the receipt, its booking and the payout are each idempotent — so a payout
/// that could not be ordered is retried with the event, and
/// `POST /api/v1/eeg/payouts/run` pays the same outstanding difference.
async fn ingest_eeg_beleg(
    pool: &PgPool,
    ledger: &crate::ledger::PgLedger,
    cfg: &AccountingdConfig,
    ce: &serde_json::Value,
    ce_id: String,
    art: crate::eeg_auszahlung::Art,
    today: time::Date,
) -> axum::response::Response {
    let expected = mako_service::source("einsd", &cfg.tenant);
    if ce["source"].as_str() != Some(expected.as_str()) {
        return ApiError::forbidden("EEG settlement source does not match this deployment")
            .with_code("eeg_source_mismatch")
            .into_response();
    }
    // § 19 Abs. 1 EEG 2023: the Anspruch is „gegen den Netzbetreiber", so the
    // plant account is the Netzbetreiber's. Unset, the receipt is refused with
    // a 503 and redelivered once the MP-ID is configured — never booked on the
    // Lieferant's Kontokorrent in its place.
    let Some(nb_mp_id) = cfg.eeg.nb_mp_id() else {
        return eeg_nb_fehlt().into_response();
    };
    let beleg = match eeg_beleg_aus(ce, &ce_id, art) {
        Ok(b) => b,
        Err(m) => return ApiError::unprocessable(m).into_response(),
    };
    let malo_id = beleg.malo_id.as_str();

    // The receipt and its staged booking commit together.
    let erfasst = async {
        let mut tx = pool.begin().await?;
        let e = crate::eeg_auszahlung::erfasse(
            &mut tx,
            ledger,
            &cfg.tenant,
            nb_mp_id,
            cfg.eeg.payout_mode,
            &beleg,
            today,
        )
        .await?;
        tx.commit().await?;
        Ok::<_, crate::eeg_auszahlung::ErfassFehler>(e)
    }
    .await;
    let erfasst = match erfasst {
        Ok(e) => e,
        Err(e @ crate::eeg_auszahlung::ErfassFehler::ConflictingReplay) => {
            return ApiError::conflict(e.to_string()).into_response();
        }
        Err(e @ crate::eeg_auszahlung::ErfassFehler::FolgeVergeben { .. }) => {
            return ApiError::unprocessable(e.to_string()).into_response();
        }
        Err(crate::eeg_auszahlung::ErfassFehler::Technisch(e)) => {
            return ledger_failure(e.context("record EEG receipt")).into_response();
        }
    };
    if erfasst.has_booking {
        let booked = match crate::booking::book(ledger, pool, &cfg.tenant, &ce_id).await {
            Ok(crate::booking::Booked::Gebucht { .. }) => Ok(()),
            Ok(_) => Err(anyhow::anyhow!(
                "booking {ce_id} is parked; clear it in the parked list"
            )),
            Err(e) => Err(anyhow::Error::from(e)),
        };
        if let Err(e) = booked {
            return ledger_failure(e.context(format!(
                "ledger write for MaLo {malo_id} — returning 500 so the sender redelivers"
            )))
            .into_response();
        }
    }

    if cfg.eeg.payout_mode == crate::config::EegPayoutMode::Automatic {
        match zahle_eeg_kette(
            pool,
            cfg,
            &beleg.tr_id,
            beleg.billing_year,
            beleg.billing_month,
            cfg.eeg.sepa_instant,
        )
        .await
        {
            Ok(crate::eeg_auszahlung::Zahlung::OhneKonto { offen_ct }) => tracing::info!(
                malo_id,
                tr_id = %beleg.tr_id,
                offen_ct,
                "accountingd: EEG payout outstanding but no creditor IBAN — set bank_iban in \
                 the einsd plant record or PUT zahlungsinformation, then run the payouts"
            ),
            Ok(_) => {}
            Err(e) => {
                return ApiError::internal(anyhow::Error::from(e).context(format!(
                    "EEG payout for plant {} — returning 500 so the sender redelivers",
                    beleg.tr_id
                )))
                .into_response();
            }
        }
    }
    StatusCode::OK.into_response()
}

/// Pay one receipt chain's outstanding difference in its own transaction, then
/// hand the order to the bank adapter when one is configured.
async fn zahle_eeg_kette(
    pool: &PgPool,
    cfg: &AccountingdConfig,
    tr_id: &str,
    year: i16,
    month: i16,
    instant: bool,
) -> Result<crate::eeg_auszahlung::Zahlung, crate::eeg_auszahlung::AuszahlungFehler> {
    let mut tx = pool.begin().await?;
    let zahlung = crate::eeg_auszahlung::zahle(
        &mut tx,
        cfg,
        tr_id,
        year,
        month,
        instant,
        mako_fristen::heute(),
    )
    .await?;
    tx.commit().await?;
    if let crate::eeg_auszahlung::Zahlung::Auftrag(a) = &zahlung {
        tracing::info!(
            tr_id,
            e2e_ref = %a.end_to_end_ref,
            amount_ct = a.amount_ct,
            "accountingd: EEG payout order created"
        );
        if let Some(ref url) = cfg.eeg.bank_submit_url {
            submit_pain001_to_bank(
                url,
                cfg.eeg.bank_api_key.as_deref(),
                &a.pain001_xml,
                &a.end_to_end_ref,
                pool,
                &cfg.tenant,
            )
            .await;
        }
    }
    Ok(zahlung)
}

/// `POST /api/v1/payments/import`  — ingest a **flat bank export** (JSON array).
///
/// Each row: `{ "iban": "...", "amount_eur": "155.42", "reference": "...", "date": "YYYY-MM-DD",
///             "bank_transaction_id": "...", "end_to_end_id": "...", "return_reason_code": "..." }`
///
/// Parsed by [`crate::sepa::BankStatementEntry`] — amounts through
/// `sepa::ct_from_eur_str` (integer ct, **no f64**), dates through
/// `sepa::IsoDate`. The shape is accountingd's own import contract, not an ISO
/// 20022 message: prefer `POST /api/v1/payments/import/camt054` wherever the
/// bank offers real camt, because `EndToEndId`, the `Btch` block and return
/// reason codes do not survive a flattening.
///
/// A row gives money back when it carries a `return_reason_code` **or** a
/// negative `amount_eur` → `BANKRUECKLAST` debit; anything else is a `ZAHLUNG`
/// credit. The sign is flipped into the ledger's open-items convention by
/// `sepa::bank_to_ledger_ct`, the same single conversion the camt paths use.
///
/// ## Deduplication
///
/// Each row is checked against `bank_import_log` before processing.
/// If `bank_transaction_id` is present and already imported, the row is skipped
/// and counted as `deduplicated` — no duplicate ledger entries are created.
/// When `bank_transaction_id` is absent, a stable hash of (iban+amount+date+reference)
/// is used as the deduplication key.
///
/// `skipped` is a total; the summary breaks it down into `malformed` (the row
/// could not be read), `unmatched` (no account claims it) and `failed` (the
/// lookup or the ledger write errored). They call for different responses, and
/// a single number cannot tell a quiet day from a broken database.
#[utoipa::path(
    post,
    path = "/api/v1/payments/import",
    tag = "payments",
    request_body(content = Vec<serde_json::Value>, description = "The bank export rows"),
    extensions(("x-mcp" = json!({"tool":"import_payments","level":"act-with-approval"}))),
    responses(
        (status = 200, description = "Done", body = serde_json::Value),
        (status = 403, description = "Cedar `import-payments` refused", body = ApiError),
    ),
)]
pub async fn import_payments(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(ledger): Extension<Arc<crate::ledger::PgLedger>>,
    Extension(iban_key): Extension<Option<[u8; 32]>>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    Json(entries): Json<Vec<serde_json::Value>>,
) -> impl IntoResponse {
    if let Err(e) = cedar.check(&claims.principal(), "import-payments", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    let mut accepted = 0usize;
    let mut deduplicated = 0usize;
    let mut skipped = 0usize;
    // `skipped` is the total; these say which kind, because "nobody paid",
    // "the bank sent us nonsense" and "the ledger is down" need different
    // answers from whoever reads the import summary.
    let mut malformed = 0usize;
    let mut unmatched = 0usize;
    let mut failed = 0usize;

    for raw in &entries {
        // Every rejection names the field and the reason, so a skipped bank row
        // is diagnosable rather than silently dropped.
        let entry = match crate::sepa::BankStatementEntry::parse(raw) {
            Ok(entry) => entry,
            Err(e) => {
                tracing::warn!(error = %e, "accountingd: bank export row rejected — skipping");
                malformed += 1;
                skipped += 1;
                continue;
            }
        };
        let date = entry.date;

        // ── Deduplication ────────────────────────────────────────────────────
        // Derive a stable bank_transaction_id: use the one in the row if present,
        // otherwise compute a deterministic hash from the row's identifying fields.
        let bank_txn_id = entry.bank_transaction_id.clone().unwrap_or_else(|| {
            // Fallback: hash (iban + amount + date + reference) for stability
            let key = format!(
                "{}|{}|{}|{}",
                entry.iban.as_str(),
                entry.ledger_ct(),
                date,
                &entry.reference
            );
            // Simple deterministic key (not cryptographic — only for dedup)
            format!(
                "{:016x}",
                key.bytes().fold(0u64, |acc, b| {
                    acc.wrapping_mul(1099511628211).wrapping_add(u64::from(b))
                })
            )
        });

        // Check deduplication log
        match crate::pg::bank_import_already_processed(&pool, &cfg.tenant, &bank_txn_id).await {
            Ok(true) => {
                tracing::debug!(
                    bank_txn_id = %bank_txn_id,
                    "accountingd: bank export row already imported — skipping (dedup)"
                );
                deduplicated += 1;
                continue;
            }
            Err(e) => {
                tracing::warn!(error = %e, "accountingd: dedup check failed — processing entry anyway");
            }
            Ok(false) => {}
        }

        // Resolve the customer. The counterparty IBAN (keyed BLAKE3 hash) is the
        // strongest evidence, but it is not the only one — see
        // `resolve_account_for_payment` for the ladder and why matching on the
        // IBAN alone loses every payment made from a second account.
        let iban_h = crate::ledger::iban_hash(iban_key.as_ref(), entry.iban.as_str());
        let matched = crate::pg::resolve_account_for_payment(
            &pool,
            &cfg.tenant,
            crate::pg::PaymentClues {
                iban_hash: Some(&iban_h),
                end_to_end_id: entry.end_to_end_id.as_deref(),
                remittance: Some(entry.reference.as_str()),
            },
        )
        .await;

        // Three outcomes, and they are not the same thing: a match, a row no
        // account claims, and a lookup that never ran. Collapsing the last two
        // into one silent `skipped` is how a database fault reads as "nobody
        // paid" — the count is identical and nothing is logged.
        let matched = match matched {
            Ok(Some(matched)) => matched,
            Ok(None) => {
                tracing::warn!(
                    bank_txn_id = %bank_txn_id,
                    amount_ct = entry.ledger_ct(),
                    reference = %entry.reference,
                    has_end_to_end_id = entry.end_to_end_id.is_some(),
                    "accountingd: no account claims this payment — kept as unmatched"
                );
                // Kept for an operator to assign: money in the bank account
                // that no list shows is a receivable nobody closes.
                if let Err(e) = crate::unmatched::record(
                    &pool,
                    &cfg.tenant,
                    &crate::unmatched::NewUnmatched {
                        bank_transaction_id: &bank_txn_id,
                        ledger_ct: entry.ledger_ct(),
                        value_date: date,
                        reference: &entry.reference,
                        end_to_end_id: entry.end_to_end_id.as_deref(),
                        iban: Some(entry.iban.as_str()),
                        source: crate::unmatched::Quelle::Flat,
                    },
                )
                .await
                {
                    tracing::error!(
                        error = %e,
                        bank_txn_id = %bank_txn_id,
                        "accountingd: unmatched payment could not be kept — investigate DB health"
                    );
                    failed += 1;
                    skipped += 1;
                    continue;
                }
                unmatched += 1;
                skipped += 1;
                continue;
            }
            Err(e) => {
                tracing::error!(
                    error = %e,
                    bank_txn_id = %bank_txn_id,
                    "accountingd: account resolution FAILED — entry discarded; investigate DB health"
                );
                failed += 1;
                skipped += 1;
                continue;
            }
        };
        {
            let malo_id = matched.malo_id.clone();
            let lf_mp_id = matched.mp_id.clone();
            {
                let is_return = entry.is_return();
                let entry_type = if is_return {
                    "BANKRUECKLAST"
                } else {
                    "ZAHLUNG"
                };
                // Idempotency keyed on the bank transaction id — a re-import of the
                // same row replays as a ledger no-op rather than double-booking.
                let key = format!("bank:{bank_txn_id}");
                let draft = crate::pg::draft(
                    &malo_id,
                    &lf_mp_id,
                    entry_type,
                    entry.ledger_ct(),
                    &key,
                    None,
                    Some(entry.reference.as_str()),
                    date,
                    date,
                    Some(entry.description().as_str()),
                    None,
                );
                // Announce the booking. `de.mako.accounting.bankruecklast` is what
                // drives agentd's payment-reconciliation agent, and a returned
                // direct debit is what that exists for.
                let amount_ct = entry.ledger_ct().abs();
                let staged = stage_bank_row(&ledger, &pool, &cfg.tenant, &draft, |ledger_id| {
                    (
                        crate::pg::BankImport {
                            bank_transaction_id: &bank_txn_id,
                            amount_ct,
                            iban: Some(entry.iban.as_str()),
                            value_date: date,
                            ledger_entry_id: ledger_id,
                            payment_info_id: None,
                            end_to_end_id: entry.end_to_end_id.as_deref(),
                        },
                        crate::events::BankBooking {
                            malo_id: malo_id.clone(),
                            lf_mp_id: lf_mp_id.clone(),
                            amount_ct,
                            amount_eur: crate::handlers::format_ct_as_eur(amount_ct),
                            is_return,
                            bank_txn_id: bank_txn_id.clone(),
                            booking_date: date.to_string(),
                            ledger_id: ledger_id.to_string(),
                            matched_by: matched.matched_by.to_owned(),
                            reference: entry.reference.clone(),
                            return_reason: None,
                            payment_info_id: None,
                            end_to_end_id: None,
                        }
                        .into_event(&cfg.tenant),
                    )
                })
                .await;
                match staged {
                    Ok(_) => accepted += 1,
                    Err(e) => {
                        tracing::error!(
                            error = %e,
                            "accountingd: bank booking FAILED — entry discarded; investigate DB health"
                        );
                        failed += 1;
                        skipped += 1;
                    }
                }
            }
        }
    }
    Json(serde_json::json!({
        "accepted": accepted,
        "deduplicated": deduplicated,
        "skipped": skipped,
        // Why a row was skipped, so a caller can tell a payment nobody
        // recognises from one the ledger refused to book.
        "unmatched": unmatched,
        "malformed": malformed,
        "failed": failed,
        "total": entries.len(),
    }))
    .into_response()
}

/// One bank row: its booking draft, its `bank_import_log` row and its
/// announcement commit in one transaction, then the draft is booked.
///
/// The entry id is derived from the key, so the log row and the event can name
/// it before the ledger has recorded anything; a crash after the commit leaves
/// the draft `offen` for the recovery worker, never a logged payment without
/// its booking or a booking nobody hears about.
async fn stage_bank_row<'a>(
    ledger: &crate::ledger::PgLedger,
    pool: &sqlx::PgPool,
    tenant: &str,
    draft: &crate::ledger::PostEntry,
    row: impl FnOnce(
        Uuid,
    ) -> (
        crate::pg::BankImport<'a>,
        serde_json::Result<mako_service::CloudEvent>,
    ),
) -> anyhow::Result<Uuid> {
    let mut tx = pool.begin().await?;
    let ledger_id = crate::booking::stage(&mut tx, ledger, tenant, draft).await?;
    let (log, ce) = row(ledger_id);
    let ce = ce?;
    crate::pg::record_bank_import(&mut *tx, tenant, &log).await?;
    // A line kept as unmatched by an earlier import is booked now: it leaves
    // the list in the same commit.
    crate::unmatched::close_by_import(
        &mut tx,
        tenant,
        log.bank_transaction_id,
        &draft.malo_id,
        &draft.mp_id,
        ledger_id,
    )
    .await?;
    mako_service::outbox::enqueue(&mut tx, &ce).await?;
    tx.commit().await?;
    if let Err(e) = crate::booking::book(ledger, pool, tenant, &draft.idempotency).await {
        tracing::warn!(key = %draft.idempotency, error = %e, "accountingd: bank booking deferred");
    }
    Ok(ledger_id)
}

/// Everything the shared camt importer needs, so camt.053 and camt.054 differ
/// only in how the entries were parsed out of the document.
struct CamtImportCtx {
    pool: PgPool,
    ledger: Arc<crate::ledger::PgLedger>,
    iban_key: Option<[u8; 32]>,
    cfg: Arc<AccountingdConfig>,
    /// The door, recorded on a line no account claims.
    source: crate::unmatched::Quelle,
}

/// Counters returned by [`import_cash_entries`].
#[derive(Default, serde::Serialize)]
struct CamtImportResult {
    accepted: usize,
    deduplicated: usize,
    skipped: usize,
    total: usize,
    /// Collections attributed back to a `sepa_collection_runs` group via the
    /// bank's own `NtryDtls/Btch/PmtInfId`.
    batches_matched: usize,
    /// Transactions no rung of the resolution ladder could attribute to an
    /// account. A persistently non-zero count is money sitting in the bank
    /// account against a receivable that stays open — worth an alert, which is
    /// why it is counted separately from the other `skipped` reasons.
    unresolved: usize,
    /// Batch bookings whose itemised details do not sum to the entry total.
    /// Non-zero means the bank booked more (or less) than it itemised, and the
    /// difference reaches no customer account.
    unreconciled_batches: usize,
    /// Entries the bank has not booked (`PDNG`, `INFO`, `FUTR`). Reported, not
    /// posted — the normal and expected majority of an intraday camt.052.
    not_booked: usize,
}

/// Book every transaction in a set of camt cash entries.
///
/// Shared by `camt.054` (Debit/Credit Notification) and `camt.053` (end-of-day
/// statement): both carry the same `Ntry` structure, and the difference — a
/// notification is intraday and a statement is the closing record — is about
/// *when* the file arrives, not what booking it implies. Splitting the loop in
/// two would leave two copies of the sign convention, the return detection and
/// the deduplication key.
///
/// Batch-booked entries are expanded per `TxDtls`, so a batched SEPA collection
/// books every underlying transaction. Returns (Rückläufer) become
/// `BANKRUECKLAST` debits; ordinary credits become `ZAHLUNG`. Deduplication is
/// keyed on `AcctSvcrRef` (disambiguated per detail by `EndToEndId`), falling
/// back to a stable hash of the transaction fields.
async fn import_cash_entries(
    ctx: &CamtImportCtx,
    entries: &[crate::sepa::CashEntry],
) -> CamtImportResult {
    let CamtImportCtx {
        pool,
        ledger,
        iban_key,
        cfg,
        source,
    } = ctx;
    let mut out = CamtImportResult::default();

    for entry in entries {
        // `Btch/PmtInfId` is the bank's own assertion of which submitted
        // `PmtInf` group this booking aggregates — the element that matches a
        // booked collection back to what was sent, without guessing from
        // amounts and dates.
        let batch_pmt_inf_id = entry
            .batch
            .as_ref()
            .and_then(|b| b.payment_info_id.as_deref());

        // ── Only a *booked* entry is a money movement ────────────────────────
        //
        // `Ntry/Sts` is not decoration. `INFO` is explicitly informational — the
        // bank is telling you something, not moving money. `PDNG` has not
        // settled and may still be amended or dropped; `FUTR` has not happened
        // yet. Posting any of them into an append-only ledger books a payment
        // that does not exist and cannot be un-booked — and the camt.053 that
        // later carries the real entry has a different `AcctSvcrRef`, so the
        // deduplication key does not save you.
        //
        // This is what makes the intraday camt.052 door safe: its entries are
        // provisional by design, and the booked ones are exactly the subset that
        // is not.
        // An absent `Sts` parses as `Booked`, which is the right default — a
        // bank that omits the element has booked the entry. So this skips only
        // what the bank explicitly said is not settled.
        if entry.status != crate::sepa::EntryStatus::Booked {
            // `PDNG`, `INFO` and `FUTR` are the expected majority of an intraday
            // file and are not worth a warning. A code outside the enumeration
            // is a bank doing something this service has never seen, and
            // declining to post it is a decision an operator should know about.
            if matches!(entry.status, crate::sepa::EntryStatus::Other(_)) {
                tracing::warn!(
                    status = ?entry.status,
                    account_servicer_ref = ?entry.account_servicer_ref,
                    amount_ct = entry.signed_ct(),
                    "accountingd: camt entry carries an unrecognised booking status — \
                     not posted. If this bank uses the code for a settled booking, the \
                     money is in the account and no ledger entry exists for it."
                );
            } else {
                tracing::debug!(
                    status = ?entry.status,
                    account_servicer_ref = ?entry.account_servicer_ref,
                    "accountingd: camt entry is not booked — reported, not posted"
                );
            }
            out.total += 1;
            out.not_booked += 1;
            continue;
        }

        // A batch booking asserts that its details add up to the entry total.
        // When they do not, the bank has itemised only part of what it booked —
        // the rest is real money that will never reach a customer account, and
        // it shows up nowhere unless someone says so. `details_reconcile()` is
        // the crate's own check; the import continues (the itemised part is
        // still correct) but the discrepancy is logged and counted.
        if entry.batch_booked && !entry.details.is_empty() && !entry.details_reconcile() {
            let itemised = entry.details_signed_sum_ct();
            tracing::warn!(
                account_servicer_ref = ?entry.account_servicer_ref,
                payment_info_id = ?batch_pmt_inf_id,
                entry_total_ct = entry.signed_ct(),
                itemised_sum_ct = ?itemised,
                detail_count = entry.details.len(),
                batch_count = ?entry.batch.as_ref().and_then(|b| b.transaction_count),
                "accountingd: camt batch booking does not reconcile with its itemised details \
                 — the difference is money booked at the bank that reaches no customer account"
            );
            out.unreconciled_batches += 1;
        }

        // One import per transaction detail; entry-level fallback when the
        // bank reported no TxDtls (single unbatched booking).
        let details: Vec<Option<&crate::sepa::EntryDetail>> = if entry.details.is_empty() {
            vec![None]
        } else {
            entry.details.iter().map(Some).collect()
        };

        for detail in details {
            out.total += 1;
            // `EntryDetail::signed_ct()` resolves the per-detail amount
            // (TxDtls/Amt → AmtDtls → entry total only for a single-detail
            // entry), signed by CdtDbtInd, and is `None` when the statement
            // doesn't determine it — precisely when the obvious "reuse the entry
            // total per detail" fallback would multiply a batch by its
            // transaction count. An entry with no details is the transaction.
            let signed_ct = match crate::sepa::camt_posting_ct(entry, detail) {
                Ok(ct) => ct,
                Err(e) => {
                    tracing::warn!(
                        account_servicer_ref = ?entry.account_servicer_ref,
                        amount_raw = ?entry.amount.amount_raw,
                        currency = ?entry.amount.currency,
                        direction_raw = ?entry.amount.direction_raw,
                        reason = %e,
                        "accountingd: camt booking not posted"
                    );
                    out.skipped += 1;
                    continue;
                }
            };
            // A bank does not always report the counterparty IBAN — a cash
            // deposit, a foreign transfer, a booking whose `RltdPties` block the
            // bank omits. Not a dead end: the resolution ladder can still
            // identify the payer from the reference.
            let counterparty_iban = detail
                .and_then(|d| d.counterparty_iban.as_deref())
                .unwrap_or("");
            let end_to_end_id = detail.and_then(|d| d.end_to_end_id.as_deref());
            // `AddtlTxInf` / `AddtlNtryInf` carry the bank's own statement text;
            // for an entry with no `NtryDtls` the latter is often the only
            // remittance information in the file.
            let reference = detail
                .and_then(|d| {
                    d.reference
                        .as_deref()
                        .or(d.end_to_end_id.as_deref())
                        .or(d.additional_info.as_deref())
                })
                .or(entry.additional_info.as_deref())
                .unwrap_or("camt import");
            let Some(date) = entry
                .value_date()
                .or_else(|| entry.booking_date())
                .and_then(|iso| time::Date::try_from(iso).ok())
            else {
                tracing::warn!(
                    account_servicer_ref = ?entry.account_servicer_ref,
                    "accountingd: camt entry carries neither a value nor a booking date — skipping"
                );
                out.skipped += 1;
                continue;
            };

            let bank_txn_id = entry
                .account_servicer_ref
                .clone()
                .map(|r| {
                    // A batched entry shares one AcctSvcrRef — disambiguate
                    // per detail with the EndToEndId when present.
                    match end_to_end_id {
                        Some(e2e) => format!("{r}#{e2e}"),
                        None => r,
                    }
                })
                .unwrap_or_else(|| {
                    let key = format!("{counterparty_iban}|{signed_ct}|{date}|{reference}");
                    format!(
                        "{:016x}",
                        key.bytes().fold(0u64, |acc, b| {
                            acc.wrapping_mul(1099511628211).wrapping_add(u64::from(b))
                        })
                    )
                });

            match crate::pg::bank_import_already_processed(pool, &cfg.tenant, &bank_txn_id).await {
                Ok(true) => {
                    out.deduplicated += 1;
                    continue;
                }
                Err(e) => {
                    tracing::warn!(error = %e, "accountingd: dedup check failed — processing entry anyway");
                }
                Ok(false) => {}
            }

            // The counterparty IBAN is the strongest evidence but not the only
            // one — see `resolve_account_for_payment`.
            let iban_h = (!counterparty_iban.is_empty())
                .then(|| crate::ledger::iban_hash(iban_key.as_ref(), counterparty_iban));
            let matched = crate::pg::resolve_account_for_payment(
                pool,
                &cfg.tenant,
                crate::pg::PaymentClues {
                    iban_hash: iban_h.as_deref(),
                    end_to_end_id,
                    remittance: Some(reference),
                },
            )
            .await;
            // As in the flat import: a row nobody claims and a lookup that
            // errored are different facts, and only one of them means the
            // payment is unattributable.
            let matched = match matched {
                Ok(Some(matched)) => matched,
                Ok(None) => {
                    tracing::warn!(
                        bank_txn_id = %bank_txn_id,
                        amount_ct = signed_ct,
                        reference = %reference,
                        "accountingd: no account claims this camt entry — kept as unmatched"
                    );
                    if let Err(e) = crate::unmatched::record(
                        pool,
                        &cfg.tenant,
                        &crate::unmatched::NewUnmatched {
                            bank_transaction_id: &bank_txn_id,
                            ledger_ct: crate::sepa::bank_to_ledger_ct(signed_ct),
                            value_date: date,
                            reference,
                            end_to_end_id,
                            iban: (!counterparty_iban.is_empty()).then_some(counterparty_iban),
                            source: *source,
                        },
                    )
                    .await
                    {
                        tracing::error!(
                            error = %e,
                            bank_txn_id = %bank_txn_id,
                            "accountingd: unmatched camt entry could not be kept — investigate DB health"
                        );
                        out.skipped += 1;
                        continue;
                    }
                    out.unresolved += 1;
                    out.skipped += 1;
                    continue;
                }
                Err(e) => {
                    tracing::error!(
                        error = %e,
                        bank_txn_id = %bank_txn_id,
                        "accountingd: account resolution FAILED — camt entry discarded; investigate DB health"
                    );
                    out.skipped += 1;
                    continue;
                }
            };
            let malo_id = matched.malo_id.clone();
            let lf_mp_id = matched.mp_id.clone();

            // Per **detail**, not per entry: a batch booking mixes settled
            // collections with returns, and `CashEntry::is_return` answers for
            // the aggregate. Reading the aggregate here mislabelled the event
            // for every transaction in a mixed batch.
            let return_reason = detail.and_then(|d| d.return_reason_code.as_deref());
            let is_return = return_reason.is_some() || signed_ct < 0;
            let entry_type = if is_return {
                "BANKRUECKLAST"
            } else {
                "ZAHLUNG"
            };
            // Bank-statement sign → ledger sign, through the one conversion
            // every bank path shares: the ledger convention is positive =
            // Forderung (debit), so an incoming payment (bank credit) REDUCES
            // the receivable and a returned direct debit (bank debit) RE-OPENS
            // it.
            let ledger_ct = crate::sepa::bank_to_ledger_ct(signed_ct);
            let description = match return_reason {
                Some(code) => format!("camt Rückläufer ({code})"),
                None => "camt Zahlungseingang".to_owned(),
            };

            let key = format!("bank:{bank_txn_id}");
            let draft = crate::pg::draft(
                &malo_id,
                &lf_mp_id,
                entry_type,
                ledger_ct,
                &key,
                None,
                Some(reference),
                date,
                date,
                Some(&description),
                None,
            );
            let amount_ct = ledger_ct.abs();
            let staged = stage_bank_row(ledger, pool, &cfg.tenant, &draft, |ledger_id| {
                (
                    crate::pg::BankImport {
                        bank_transaction_id: &bank_txn_id,
                        amount_ct: signed_ct.abs(),
                        iban: Some(counterparty_iban),
                        value_date: date,
                        ledger_entry_id: ledger_id,
                        payment_info_id: batch_pmt_inf_id,
                        end_to_end_id,
                    },
                    crate::events::BankBooking {
                        malo_id: malo_id.clone(),
                        lf_mp_id: lf_mp_id.clone(),
                        amount_ct,
                        amount_eur: crate::handlers::format_ct_as_eur(amount_ct),
                        is_return,
                        bank_txn_id: bank_txn_id.clone(),
                        booking_date: date.to_string(),
                        ledger_id: ledger_id.to_string(),
                        matched_by: matched.matched_by.to_owned(),
                        reference: reference.to_owned(),
                        return_reason: return_reason.map(str::to_owned),
                        payment_info_id: batch_pmt_inf_id.map(str::to_owned),
                        end_to_end_id: end_to_end_id.map(str::to_owned),
                    }
                    .into_event(&cfg.tenant),
                )
            })
            .await;
            match staged {
                Ok(_) => {
                    // Close the loop on the collection this booking settles or
                    // returns. The EndToEndId is accountingd's Mandatsreferenz,
                    // so a booked collection stops being an open SUBMITTED row
                    // and a Rückläufer is recorded as the R-transaction it is.
                    if let Some(e2e) = end_to_end_id {
                        match crate::pg::find_collection_entry_by_e2e(pool, &cfg.tenant, e2e).await
                        {
                            Ok(Some(collected)) => {
                                let status = if is_return { "RETURNED" } else { "SETTLED" };
                                // committed apart: the booking committed with its
                                // own event in `stage_bank_row`; this follows the
                                // collection it settles and announces nothing.
                                match crate::pg::set_collection_entry_status(
                                    pool,
                                    collected.entry_id,
                                    status,
                                    return_reason,
                                )
                                .await
                                {
                                    Err(e) => {
                                        tracing::warn!(error = %e, "accountingd: collection entry status update failed");
                                    }
                                    // Not an error: the entry is already in a
                                    // state this reply cannot move it out of —
                                    // a replayed camt, or a Rückläufer for a
                                    // collection the bank had already rejected.
                                    // It is still worth seeing, because the
                                    // booking it describes did happen.
                                    Ok(false) => {
                                        tracing::warn!(
                                            entry_id = %collected.entry_id,
                                            target = status,
                                            "accountingd: camt reply does not apply to this collection's current state"
                                        );
                                    }
                                    // The same rule as the pain.002 path: a
                                    // booked first collection is a successful
                                    // one, and ends the mandate's FRST life. A
                                    // Rückläufer must not, so this is gated on
                                    // settlement rather than on the reply.
                                    Ok(true) => {
                                        if !is_return
                                            && collected.sequence_type == "FRST"
                                            && let Some(mandate_id) = collected.mandate_id
                                            && let Err(e) = crate::pg::transition_mandate_to_rcur(
                                                pool,
                                                mandate_id,
                                                &cfg.tenant,
                                            )
                                            .await
                                        {
                                            tracing::warn!(error = %e, %mandate_id, "accountingd: FRST→RCUR transition failed");
                                        }
                                    }
                                }
                                if batch_pmt_inf_id.is_some_and(|p| p == collected.payment_info_id)
                                {
                                    out.batches_matched += 1;
                                }
                            }
                            Ok(None) => {}
                            Err(e) => {
                                tracing::warn!(error = %e, "accountingd: collection entry lookup failed");
                            }
                        }
                    }

                    out.accepted += 1;
                }
                Err(e) => {
                    tracing::error!(
                        error = %e,
                        "accountingd: bank booking FAILED — entry discarded; investigate DB health"
                    );
                    out.skipped += 1;
                }
            }
        }
    }
    out
}

/// `POST /api/v1/payments/import/camt054` — ingest a **camt.054 XML document**
/// exactly as the bank delivers it (Bank-to-Customer Debit/Credit Notification).
///
/// The booking rules are shared with the camt.053 statement import: batched
/// entries are expanded per `TxDtls`, returns (Rückläufer) become
/// `BANKRUECKLAST` debits and ordinary credits `ZAHLUNG`, and deduplication is
/// keyed on `AcctSvcrRef` (disambiguated per detail by `EndToEndId`) with a
/// stable hash of the transaction fields as the fallback.
#[utoipa::path(
    post,
    path = "/api/v1/payments/import/camt054",
    tag = "payments",
    request_body(content = String, content_type = "application/xml", description = "The camt.054 document exactly as the bank delivers it"),
    responses(
        (status = 200, description = "Done", body = serde_json::Value),
        (status = 403, description = "Cedar `import-payments` refused", body = ApiError),
        (status = 422, description = "A refusal naming the rule that decided", body = ApiError),
    ),
)]
pub async fn import_payments_camt054(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(ledger): Extension<Arc<crate::ledger::PgLedger>>,
    Extension(iban_key): Extension<Option<[u8; 32]>>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    body: String,
) -> impl IntoResponse {
    if let Err(e) = cedar.check(&claims.principal(), "import-payments", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    let doc = match crate::sepa::parse_camt054(&body) {
        Ok(d) => d,
        Err(e) => {
            return ApiError::unprocessable(format!("camt.054 parse failed: {e}")).into_response();
        }
    };

    let ctx = CamtImportCtx {
        pool,
        ledger,
        iban_key,
        cfg,
        source: crate::unmatched::Quelle::Camt054,
    };
    let mut result = CamtImportResult::default();
    let mut accounts = Vec::new();
    for notification in &doc.notifications {
        let r = import_cash_entries(&ctx, &notification.entries).await;
        result.accepted += r.accepted;
        result.deduplicated += r.deduplicated;
        result.skipped += r.skipped;
        result.total += r.total;
        result.batches_matched += r.batches_matched;
        result.unresolved += r.unresolved;
        result.unreconciled_batches += r.unreconciled_batches;
        result.not_booked += r.not_booked;
        accounts.push(account_ref_json(&notification.account));
    }

    Json(serde_json::json!({
        "msg_id": doc.msg_id,
        "accounts": accounts,
        "accepted": result.accepted,
        "deduplicated": result.deduplicated,
        "skipped": result.skipped,
        "unresolved": result.unresolved,
        "not_booked": result.not_booked,
        "unreconciled_batches": result.unreconciled_batches,
        "batches_matched": result.batches_matched,
        "total": result.total,
    }))
    .into_response()
}

/// `POST /api/v1/payments/import/camt052` — ingest a **camt.052 XML report**
/// (Bank-to-Customer Account Report), the bank's intraday view.
///
/// The door for a bank that offers intraday reporting as camt.052 rather than
/// camt.054 notifications — a common pairing with an end-of-day camt.053, and
/// one mako had no way to read at all.
///
/// ## Provisional by design
///
/// camt.052 reports movements *during* the business day, and its entries are
/// provisional: an entry that is `PDNG` now may be booked, amended or dropped by
/// the time the statement arrives. An append-only ledger cannot un-book a
/// posting, so only entries the bank has marked `BOOK` are posted here. The rest
/// are counted as `not_booked` and reported back — normally the majority of an
/// intraday file, and not an error.
///
/// The booked ones are safe to take early: the same transaction arriving again
/// in the evening's camt.053 carries the same `AcctSvcrRef`, so the ledger
/// idempotency key makes the second import a no-op.
///
/// Interim balances (`ITBD`) are returned rather than posted — a receivables
/// ledger has no place to put a treasury figure.
#[utoipa::path(
    post,
    path = "/api/v1/payments/import/camt052",
    tag = "payments",
    request_body(content = String, content_type = "application/xml", description = "The camt.052 document exactly as the bank delivers it"),
    responses(
        (status = 200, description = "Done", body = serde_json::Value),
        (status = 403, description = "Cedar `import-payments` refused", body = ApiError),
        (status = 422, description = "A refusal naming the rule that decided", body = ApiError),
    ),
)]
pub async fn import_payments_camt052(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(ledger): Extension<Arc<crate::ledger::PgLedger>>,
    Extension(iban_key): Extension<Option<[u8; 32]>>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    body: String,
) -> impl IntoResponse {
    if let Err(e) = cedar.check(&claims.principal(), "import-payments", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    let doc = match crate::sepa::parse_camt052(&body) {
        Ok(d) => d,
        Err(e) => {
            return ApiError::unprocessable(format!("camt.052 parse failed: {e}")).into_response();
        }
    };

    let ctx = CamtImportCtx {
        pool,
        ledger,
        iban_key,
        cfg,
        source: crate::unmatched::Quelle::Camt052,
    };
    let mut result = CamtImportResult::default();
    let mut reports = Vec::new();
    for report in &doc.reports {
        let r = import_cash_entries(&ctx, &report.entries).await;
        result.accepted += r.accepted;
        result.deduplicated += r.deduplicated;
        result.skipped += r.skipped;
        result.total += r.total;
        result.batches_matched += r.batches_matched;
        result.unresolved += r.unresolved;
        result.unreconciled_batches += r.unreconciled_batches;
        result.not_booked += r.not_booked;
        reports.push(serde_json::json!({
            "report_id":        report.report_id,
            "account":          account_ref_json(&report.account),
            "from_date":        report.from_date_raw,
            "to_date":          report.to_date_raw,
            "net_movement_ct":  report.net_movement_ct(),
            "balances":         balances_json(&report.balances),
        }));
    }

    Json(serde_json::json!({
        "msg_id": doc.msg_id,
        "reports": reports,
        "accepted": result.accepted,
        "deduplicated": result.deduplicated,
        "skipped": result.skipped,
        "unresolved": result.unresolved,
        "not_booked": result.not_booked,
        "unreconciled_batches": result.unreconciled_batches,
        "batches_matched": result.batches_matched,
        "total": result.total,
    }))
    .into_response()
}

/// `POST /api/v1/payments/import/camt053` — ingest a **camt.053 XML statement**
/// (Bank-to-Customer Statement), the end-of-day record of the operator's own
/// account.
///
/// Bookings follow the same rules as the camt.054 import; what a statement adds
/// is the balance set. The reported closing balance is
/// returned alongside the import counters so an operator — or the reconciliation
/// agent — can compare the bank's own closing figure against the ledger without
/// a second request.
///
/// Running both imports is safe: `bank_import_log` and the ledger idempotency
/// key are keyed on the bank's transaction reference, so a transaction notified
/// intraday by camt.054 and again in the evening's camt.053 books once.
#[utoipa::path(
    post,
    path = "/api/v1/payments/import/camt053",
    tag = "payments",
    request_body(content = String, content_type = "application/xml", description = "The camt.053 document exactly as the bank delivers it"),
    responses(
        (status = 200, description = "Done", body = serde_json::Value),
        (status = 403, description = "Cedar `import-payments` refused", body = ApiError),
        (status = 422, description = "A refusal naming the rule that decided", body = ApiError),
    ),
)]
pub async fn import_payments_camt053(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(ledger): Extension<Arc<crate::ledger::PgLedger>>,
    Extension(iban_key): Extension<Option<[u8; 32]>>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    body: String,
) -> impl IntoResponse {
    if let Err(e) = cedar.check(&claims.principal(), "import-payments", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    let doc = match crate::sepa::parse_camt053(&body) {
        Ok(d) => d,
        Err(e) => {
            return ApiError::unprocessable(format!("camt.053 parse failed: {e}")).into_response();
        }
    };

    let ctx = CamtImportCtx {
        pool,
        ledger,
        iban_key,
        cfg,
        source: crate::unmatched::Quelle::Camt053,
    };
    let mut result = CamtImportResult::default();
    let mut statements = Vec::new();
    for statement in &doc.statements {
        let r = import_cash_entries(&ctx, &statement.entries).await;
        result.accepted += r.accepted;
        result.deduplicated += r.deduplicated;
        result.skipped += r.skipped;
        result.total += r.total;
        result.batches_matched += r.batches_matched;
        result.unresolved += r.unresolved;
        result.unreconciled_batches += r.unreconciled_batches;
        result.not_booked += r.not_booked;
        statements.push(serde_json::json!({
            "stmt_id":  statement.stmt_id,
            "account":  account_ref_json(&statement.account),
            "balances": balances_json(&statement.balances),
        }));
    }

    Json(serde_json::json!({
        "msg_id": doc.msg_id,
        "statements": statements,
        "accepted": result.accepted,
        "deduplicated": result.deduplicated,
        "skipped": result.skipped,
        "unresolved": result.unresolved,
        "not_booked": result.not_booked,
        "unreconciled_batches": result.unreconciled_batches,
        "batches_matched": result.batches_matched,
        "total": result.total,
    }))
    .into_response()
}

/// Render a pain.002's `NbOfTxsPerSts` rows — group and payment-info level —
/// for the import response.
///
/// Every observation is kept as it arrived: a row whose count or control sum
/// the bank wrote unreadably still reports the bucket, with `null` for the
/// typed value and the bank's text in the `*_raw` field. An absent count is not
/// zero, and a status outside ISO 20022 is reported verbatim and is not a
/// verification.
#[must_use]
pub fn pain002_status_counts_json(doc: &crate::sepa::Pain002Document) -> Vec<serde_json::Value> {
    doc.group_status_counts
        .iter()
        .chain(
            doc.payment_info_statuses
                .iter()
                .flat_map(|p| &p.status_counts),
        )
        .map(|c| {
            serde_json::json!({
                "status":     c.status.as_ref().map(crate::sepa::PaymentStatus::as_code),
                "status_raw": c.status_raw,
                "count":      c.count,
                "count_raw":  c.count_raw,
                "total_ct":   c.total_ct,
                "total_raw":  c.total_raw,
                "is_verification": c
                    .status
                    .as_ref()
                    .is_some_and(crate::sepa::PaymentStatus::is_verification),
            })
        })
        .collect()
}

/// Render a camt balance set for the response body.
fn balances_json(balances: &[sepa::camt::StatementBalance]) -> Vec<serde_json::Value> {
    balances
        .iter()
        .map(|b| {
            serde_json::json!({
                "type":      b.balance_type.as_code(),
                "signed_ct": b.signed_ct(),
                "currency":  b.amount.currency,
                "date":      b.date().map(|d| d.to_string()),
            })
        })
        .collect()
}

/// Render an [`AccountRef`](crate::sepa::AccountRef) for the response body.
///
/// `Acct/Id` is a choice between an IBAN and a proprietary `Othr/Id`, so an
/// account that is not IBAN-addressable stays distinguishable from one with no
/// identifier at all.
fn account_ref_json(account: &crate::sepa::AccountRef) -> serde_json::Value {
    serde_json::json!({
        "iban":         account.iban,
        "other_id":     account.other_id,
        "currency":     account.currency,
        "servicer_bic": account.servicer_bic,
    })
}

// ── Prometheus metrics ────────────────────────────────────────────────────────

/// `GET /metrics` — Prometheus exposition of live financial + operational gauges.
///
/// Queried on scrape (no in-memory counters to drift). Exposes the money-path
/// signals an SRE alerts on: open receivables, credit balances awaiting refund,
/// dunning progression, and stuck SEPA runs.
pub async fn metrics(
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
) -> impl IntoResponse {
    let m = match crate::pg::financial_metrics(&pool, &cfg.tenant).await {
        Ok(m) => m,
        Err(e) => {
            return ApiError::internal(e).into_response();
        }
    };
    let t = &cfg.tenant;
    let body = format!(
        "# HELP accountingd_accounts_total Number of customer accounts.\n\
         # TYPE accountingd_accounts_total gauge\n\
         accountingd_accounts_total{{tenant=\"{t}\"}} {}\n\
         # HELP accountingd_open_receivables_ct Sum of positive balances (ct).\n\
         # TYPE accountingd_open_receivables_ct gauge\n\
         accountingd_open_receivables_ct{{tenant=\"{t}\"}} {}\n\
         # HELP accountingd_credit_balances_ct Sum of credit balances owed to customers (ct).\n\
         # TYPE accountingd_credit_balances_ct gauge\n\
         accountingd_credit_balances_ct{{tenant=\"{t}\"}} {}\n\
         # HELP accountingd_dunning_open Open dunning cases by Mahnstufe.\n\
         # TYPE accountingd_dunning_open gauge\n\
         accountingd_dunning_open{{tenant=\"{t}\",stufe=\"1\"}} {}\n\
         accountingd_dunning_open{{tenant=\"{t}\",stufe=\"2\"}} {}\n\
         accountingd_dunning_open{{tenant=\"{t}\",stufe=\"3\"}} {}\n\
         # HELP accountingd_sepa_runs_pending SEPA collection runs not yet dispatched.\n\
         # TYPE accountingd_sepa_runs_pending gauge\n\
         accountingd_sepa_runs_pending{{tenant=\"{t}\"}} {}\n\
         # HELP accountingd_sperrung_pending Mahnstufe-3 cases handed on as a Sperrauftrag.\n\
         # TYPE accountingd_sperrung_pending gauge\n\
         accountingd_sperrung_pending{{tenant=\"{t}\"}} {}\n\
         # HELP accountingd_sepa_collections Direct-debit collections by lifecycle state.\n\
         # TYPE accountingd_sepa_collections gauge\n\
         accountingd_sepa_collections{{tenant=\"{t}\",status=\"submitted\"}} {}\n\
         accountingd_sepa_collections{{tenant=\"{t}\",status=\"rejected\"}} {}\n\
         accountingd_sepa_collections{{tenant=\"{t}\",status=\"returned\"}} {}\n\
         # HELP accountingd_sepa_collections_open_ct Amount in ct collected but not yet confirmed by the bank.\n\
         # TYPE accountingd_sepa_collections_open_ct gauge\n\
         accountingd_sepa_collections_open_ct{{tenant=\"{t}\"}} {}\n",
        m.accounts_total,
        m.open_receivables_ct,
        m.credit_balances_ct,
        m.dunning_stufe1,
        m.dunning_stufe2,
        m.dunning_stufe3,
        m.sepa_runs_pending,
        m.sperrung_pending,
        m.sepa_collections_open,
        m.sepa_collections_rejected,
        m.sepa_collections_returned,
        m.sepa_collections_open_ct,
    );
    (
        StatusCode::OK,
        [("Content-Type", "text/plain; version=0.0.4")],
        body,
    )
        .into_response()
}

// ── Business partner (Geschäftspartner) aggregation ───────────────────────────

/// Body of `PUT /api/v1/accounts/{malo_id}/business-partner`.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct PutBusinessPartnerRequest {
    /// The vertragd `kunden_nr` the account belongs to. Required, non-blank.
    pub kunden_nr: String,
}

/// `PUT /api/v1/accounts/{malo_id}/business-partner` — link an account to a
/// vertragd `kunden_nr` so its balance/dunning aggregate with the customer's
/// other market locations (FI-CA contract-account model).
#[utoipa::path(
    put,
    path = "/api/v1/accounts/{malo_id}/business-partner",
    tag = "accounts",
    params(
        ("malo_id" = String, Path, description = "11-digit Marktlokations-ID"),
        AccountQuery,
    ),
    request_body = PutBusinessPartnerRequest,
    responses(
        (status = 204, description = "Done"),
        (status = 403, description = "Cedar `write-account` refused", body = ApiError),
        (status = 422, description = "A refusal naming the rule that decided", body = ApiError),
    ),
)]
pub async fn put_account_business_partner(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    Path(malo_id): Path<String>,
    Query(q): Query<AccountQuery>,
    Json(body): Json<PutBusinessPartnerRequest>,
) -> impl IntoResponse {
    if let Err(e) = cedar.check(&claims.principal(), "write-account", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    let lf_mp_id = q.lf_mp_id.as_deref().unwrap_or(&cfg.lf_mp_id);
    let kunden_nr = body.kunden_nr.trim();
    if kunden_nr.is_empty() {
        return ApiError::unprocessable("kunden_nr must not be blank").into_response();
    }
    match crate::pg::set_account_kunden_nr(&pool, &malo_id, lf_mp_id, &cfg.tenant, kunden_nr).await
    {
        Ok(0) => account_not_found(&malo_id),
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => ApiError::internal(e).into_response(),
    }
}

/// `GET /api/v1/business-partners/{kunden_nr}/accounts` — all accounts.
#[utoipa::path(
    get,
    path = "/api/v1/business-partners/{kunden_nr}/accounts",
    tag = "accounts",
    params(
        ("kunden_nr" = String, Path, description = "vertragd Kundennummer"),
    ),
    responses(
        (status = 200, description = "Done", body = serde_json::Value),
        (status = 403, description = "Cedar `read-account` refused", body = ApiError),
    ),
)]
pub async fn get_bp_accounts(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    Path(kunden_nr): Path<String>,
) -> impl IntoResponse {
    if let Err(e) = cedar.check(&claims.principal(), "read-account", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    match crate::pg::list_accounts_by_bp(&pool, &cfg.tenant, &kunden_nr).await {
        Ok(rows) => Json(serde_json::json!({
            "kunden_nr": kunden_nr,
            "account_count": rows.len(),
            "accounts": rows,
        }))
        .into_response(),
        Err(e) => ApiError::internal(e).into_response(),
    }
}

/// `GET /api/v1/business-partners/{kunden_nr}/balance` — consolidated balance.
#[utoipa::path(
    get,
    path = "/api/v1/business-partners/{kunden_nr}/balance",
    tag = "accounts",
    params(
        ("kunden_nr" = String, Path, description = "vertragd Kundennummer"),
    ),
    responses(
        (status = 200, description = "Done", body = serde_json::Value),
        (status = 403, description = "Cedar `read-account` refused", body = ApiError),
    ),
)]
pub async fn get_bp_balance(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    Path(kunden_nr): Path<String>,
) -> impl IntoResponse {
    if let Err(e) = cedar.check(&claims.principal(), "read-account", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    match crate::pg::bp_consolidated_balance(&pool, &cfg.tenant, &kunden_nr).await {
        Ok(total_ct) => Json(serde_json::json!({
            "kunden_nr": kunden_nr,
            "balance_ct": total_ct,
            "balance_eur": format_ct_as_eur(total_ct),
        }))
        .into_response(),
        Err(e) => ApiError::internal(e).into_response(),
    }
}

// ── Offene Posten ─────────────────────────────────────────────────────────────

/// `GET /api/v1/offene-posten` — the accounts with an open balance, largest
/// first (`crate::reads::overdue`, shared with MCP `list_overdue`). A
/// tenant-wide book read, so Cedar `read-books`.
#[utoipa::path(
    get,
    path = "/api/v1/offene-posten",
    tag = "books",
    params(OffenePostenQuery),
    extensions(("x-mcp" = json!({"tool":"list_overdue","level":"read","manual":true}))),
    responses(
        (status = 200, description = "The accounts", body = crate::reads::UeberfaelligeKonten),
        (status = 403, description = "Cedar `read-books` refused"),
        (status = 422, description = "`invalid_min_balance`"),
    ),
)]
pub async fn get_offene_posten(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    Query(q): Query<OffenePostenQuery>,
) -> Result<Json<crate::reads::UeberfaelligeKonten>, ApiError> {
    if let Err(e) = cedar.check(&claims.principal(), "read-books", &cfg.tenant) {
        return Err(ApiError::forbidden(e.to_string()));
    }
    crate::reads::overdue(&pool, &cfg.tenant, q.min_balance_eur.as_deref(), q.limit)
        .await
        .map(Json)
}

/// Query parameters for `GET /api/v1/offene-posten`.
///
/// `min_balance_eur` is a **decimal string** (e.g. `"1.99"`) to avoid f64 rounding errors.
/// Float query parameters in financial APIs can silently lose precision.
#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct OffenePostenQuery {
    /// Minimum balance in EUR, as a decimal string (e.g. `"1.99"`). Default: 1 ct minimum.
    pub min_balance_eur: Option<String>,
    /// Maximum accounts (default 100, at most 1000).
    pub limit: Option<i64>,
}

// ── Dunning ───────────────────────────────────────────────────────────────────

/// `GET /api/v1/dunning` — the open dunning cases, newest Mahnung first
/// (`crate::reads::dunning`, shared with MCP `list_dunning`).
#[utoipa::path(
    get,
    path = "/api/v1/dunning",
    tag = "books",
    params(DunningQuery),
    extensions(("x-mcp" = json!({"tool":"list_dunning","level":"read","manual":true}))),
    responses(
        (status = 200, description = "The open cases", body = crate::reads::Mahnfaelle),
        (status = 403, description = "Cedar `read-books` refused"),
    ),
)]
pub async fn get_dunning(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    Query(q): Query<DunningQuery>,
) -> Result<Json<crate::reads::Mahnfaelle>, ApiError> {
    if let Err(e) = cedar.check(&claims.principal(), "read-books", &cfg.tenant) {
        return Err(ApiError::forbidden(e.to_string()));
    }
    crate::reads::dunning(&pool, &cfg.tenant, q.limit, &cfg.suspension_reviewers)
        .await
        .map(Json)
}

/// `POST /api/v1/payments/match` — the accounts an incoming payment may
/// belong to (`crate::reads::payment_match`, shared with MCP
/// `suggest_payment_match`). Reads only; booking is the camt import or a
/// manual Buchung.
///
/// A read posted as a body because it carries the payer's IBAN: in a query
/// string the IBAN lands in every access log and trace span that records the
/// URI, which is personal data no log may hold.
#[utoipa::path(
    post,
    path = "/api/v1/payments/match",
    tag = "payments",
    request_body = crate::reads::PaymentMatchParams,
    extensions(("x-mcp" = json!({"tool":"suggest_payment_match","level":"read","manual":true}))),
    responses(
        (status = 200, description = "The candidates", body = crate::reads::Zahlungszuordnung),
        (status = 403, description = "Cedar `read-account` refused"),
        (status = 422, description = "A body that is not a payment to match"),
    ),
)]
pub async fn match_payment(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    Extension(iban_key): Extension<Option<[u8; 32]>>,
    Json(q): Json<crate::reads::PaymentMatchParams>,
) -> Result<Json<crate::reads::Zahlungszuordnung>, ApiError> {
    if let Err(e) = cedar.check(&claims.principal(), "read-account", &cfg.tenant) {
        return Err(ApiError::forbidden(e.to_string()));
    }
    crate::reads::payment_match(&pool, &cfg.tenant, iban_key.as_ref(), q)
        .await
        .map(Json)
}

/// Query of `GET /api/v1/payments/unmatched`.
#[derive(Debug, Deserialize, schemars::JsonSchema, utoipa::IntoParams)]
#[serde(deny_unknown_fields)]
#[into_params(parameter_in = Query)]
pub struct UnmatchedQuery {
    /// Maximum rows (default 100, at most 1000).
    pub limit: Option<i64>,
}

/// `GET /api/v1/payments/unmatched` — the bank lines no account claimed,
/// oldest first (`crate::unmatched::list`, shared with MCP
/// `list_unmatched_payments`). The payer's IBAN appears masked only.
#[utoipa::path(
    get,
    path = "/api/v1/payments/unmatched",
    tag = "payments",
    params(UnmatchedQuery),
    extensions(("x-mcp" = json!({"tool":"list_unmatched_payments","level":"read","manual":true}))),
    responses(
        (status = 200, description = "The lines waiting for an account", body = crate::unmatched::UnzugeordneteZahlungen),
        (status = 403, description = "Cedar `read-books` refused", body = ApiError),
    ),
)]
pub async fn get_unmatched_payments(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    Query(q): Query<UnmatchedQuery>,
) -> Result<Json<crate::unmatched::UnzugeordneteZahlungen>, ApiError> {
    if let Err(e) = cedar.check(&claims.principal(), "read-books", &cfg.tenant) {
        return Err(ApiError::forbidden(e.to_string()));
    }
    crate::unmatched::list(&pool, &cfg.tenant, q.limit)
        .await
        .map(Json)
}

/// `POST /api/v1/payments/{payment_id}/assign` — book an unmatched bank line
/// to the account the operator chose and close it, in one transaction
/// (`crate::unmatched::assign`). `POST /api/v1/payments/match` proposes the
/// account.
#[utoipa::path(
    post,
    path = "/api/v1/payments/{payment_id}/assign",
    tag = "payments",
    params(("payment_id" = Uuid, Path, description = "The unmatched line, as `GET /api/v1/payments/unmatched` names it")),
    request_body = crate::unmatched::AssignRequest,
    responses(
        (status = 200, description = "Booked and closed", body = crate::unmatched::ZahlungZugeordnet),
        (status = 403, description = "Cedar `import-payments` refused", body = ApiError),
        (status = 404, description = "`payment_not_found` or `account_not_found`", body = ApiError),
        (status = 409, description = "`payment_already_assigned`", body = ApiError),
    ),
)]
pub async fn assign_payment(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(ledger): Extension<Arc<crate::ledger::PgLedger>>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    Path(payment_id): Path<Uuid>,
    Json(req): Json<crate::unmatched::AssignRequest>,
) -> Result<Json<crate::unmatched::ZahlungZugeordnet>, ApiError> {
    if let Err(e) = cedar.check(&claims.principal(), "import-payments", &cfg.tenant) {
        return Err(ApiError::forbidden(e.to_string()));
    }
    crate::unmatched::assign(
        &pool,
        &ledger,
        &cfg.tenant,
        &cfg.lf_mp_id,
        payment_id,
        &req,
        claims.sub(),
    )
    .await
    .map(Json)
}

/// `GET /api/v1/credit-payouts` — the Guthaben Schlussrechnungen owe back,
/// earliest due date first, each saying whether it is overdue
/// (`crate::guthaben::list`, shared with MCP `list_credit_payouts`).
/// `?overdue=true` is the Desk's Heute source.
#[utoipa::path(
    get,
    path = "/api/v1/credit-payouts",
    tag = "books",
    params(crate::guthaben::CreditPayoutQuery),
    extensions(("x-mcp" = json!({"tool":"list_credit_payouts","level":"read","manual":true}))),
    responses(
        (status = 200, description = "The payout items", body = crate::guthaben::Guthabenauszahlungen),
        (status = 403, description = "Cedar `read-books` refused", body = ApiError),
    ),
)]
pub async fn get_credit_payouts(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    Query(q): Query<crate::guthaben::CreditPayoutQuery>,
) -> Result<Json<crate::guthaben::Guthabenauszahlungen>, ApiError> {
    if let Err(e) = cedar.check(&claims.principal(), "read-books", &cfg.tenant) {
        return Err(ApiError::forbidden(e.to_string()));
    }
    crate::guthaben::list(&pool, &cfg.tenant, &q, mako_fristen::heute())
        .await
        .map(Json)
}

/// `POST /api/v1/credit-payouts/{payout_id}/paid` — book the transfer of a
/// Guthaben and close its item, in one transaction; an item is paid once
/// (`crate::guthaben::pay`).
#[utoipa::path(
    post,
    path = "/api/v1/credit-payouts/{payout_id}/paid",
    tag = "books",
    params(("payout_id" = Uuid, Path, description = "The payout item")),
    request_body = crate::guthaben::PaidRequest,
    responses(
        (status = 200, description = "Booked and closed", body = crate::guthaben::GuthabenAusgezahlt),
        (status = 403, description = "Cedar `post-entry` refused", body = ApiError),
        (status = 404, description = "`credit_payout_not_found`", body = ApiError),
        (status = 409, description = "`credit_payout_not_open` — paid or cancelled", body = ApiError),
        (status = 422, description = "`invalid_date`", body = ApiError),
    ),
)]
pub async fn post_credit_payout_paid(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(ledger): Extension<Arc<crate::ledger::PgLedger>>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    Path(payout_id): Path<Uuid>,
    Json(req): Json<crate::guthaben::PaidRequest>,
) -> Result<Json<crate::guthaben::GuthabenAusgezahlt>, ApiError> {
    if let Err(e) = cedar.check(&claims.principal(), "post-entry", &cfg.tenant) {
        return Err(ApiError::forbidden(e.to_string()));
    }
    crate::guthaben::pay(&pool, &ledger, &cfg.tenant, payout_id, &req, claims.sub())
        .await
        .map(Json)
}

/// Body of `POST /api/v1/dunning/{account_id}/escalate`.
///
/// Both fields are required. The Mahnstufe and the Zahlungsfrist are what the
/// Mahnung tells the customer, and accountingd has no configured policy for a
/// manual escalation's Zahlungsfrist — so a value the operator did not send is
/// refused rather than substituted.
#[derive(Debug, Clone, Copy, Deserialize, utoipa::ToSchema)]
pub struct EscalateDunningRequest {
    /// Mahnstufe, 1–3 (the `dunning_cases.stufe` range).
    pub stufe: i16,
    /// Zahlungsfrist in calendar days from today (Europe/Berlin), at least 1.
    pub due_days: u16,
}

impl EscalateDunningRequest {
    /// The Mahnstufe and the Zahlungsfrist's date, counted from `today` (the
    /// Europe/Berlin business date).
    ///
    /// # Errors
    ///
    /// `422` for a `stufe` outside 1–3, a `due_days` of 0, or a due date past
    /// the calendar's range.
    pub fn resolve(&self, today: time::Date) -> Result<(i16, time::Date), ApiError> {
        let Self { stufe, due_days } = *self;
        if !(1..=3).contains(&stufe) {
            return Err(ApiError::unprocessable(format!(
                "stufe must be 1, 2 or 3, got {stufe}"
            )));
        }
        if due_days == 0 {
            return Err(ApiError::unprocessable("due_days must be at least 1"));
        }
        today
            .checked_add(time::Duration::days(i64::from(due_days)))
            .map(|due| (stufe, due))
            .ok_or_else(|| {
                ApiError::unprocessable(format!("due_days {due_days} is out of the date range"))
            })
    }
}

/// `POST /api/v1/dunning/{account_id}/escalate`  — manual dunning escalation
#[utoipa::path(
    post,
    path = "/api/v1/dunning/{account_id}/escalate",
    tag = "dunning",
    params(
        ("account_id" = uuid::Uuid, Path, description = "The account"),
    ),
    request_body = EscalateDunningRequest,
    responses(
        (status = 201, description = "Created", body = serde_json::Value),
        (status = 403, description = "Cedar `manage-dunning` refused", body = ApiError),
        (status = 404, description = "No such account", body = ApiError),
        (status = 422, description = "A refusal naming the rule that decided", body = ApiError),
    ),
)]
pub async fn escalate_dunning(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    Path(account_id): Path<Uuid>,
    Json(body): Json<EscalateDunningRequest>,
) -> impl IntoResponse {
    if let Err(e) = cedar.check(&claims.principal(), "manage-dunning", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    let (stufe, due_date) = match body.resolve(mako_fristen::heute()) {
        Ok(v) => v,
        Err(e) => return e.into_response(),
    };
    let account = match fetch_account_by_id(&pool, account_id, &cfg.tenant).await {
        Ok(Some(a)) => a,
        Ok(None) => {
            return ApiError::not_found(format!("account {account_id} not found")).into_response();
        }
        Err(e) => return ApiError::internal(e).into_response(),
    };
    match crate::pg::is_eeg_anlagenkonto(&pool, &cfg.tenant, account_id).await {
        Ok(false) => {}
        Ok(true) => {
            return ApiError::unprocessable(format!(
                "account {account_id} is an EEG plant account: what its operator owes back is \
                 an EEG Rückforderung (GET /api/v1/eeg/rueckforderungen), not dunned"
            ))
            .with_code("eeg_anlagenkonto")
            .into_response();
        }
        Err(e) => return ApiError::internal(e).into_response(),
    }
    let amount_due_ct = account.balance_ct.max(0);

    // Manual escalation announces the Mahnstufe exactly like the auto-dunning
    // worker — a case opened by an operator is no less material to the ERP or
    // to agentd's payment-reconciliation agent.
    match create_dunning_case_announced(
        &pool,
        &cfg.tenant,
        account_id,
        &account.malo_id,
        &account.mp_id,
        stufe,
        amount_due_ct,
        due_date,
        None,
    )
    .await
    {
        Ok(id) => (StatusCode::CREATED, Json(serde_json::json!({ "id": id }))).into_response(),
        Err(e) => ApiError::internal(e).into_response(),
    }
}

/// `POST /api/v1/dunning/{id}/resolve`
#[utoipa::path(
    post,
    path = "/api/v1/dunning/{id}/resolve",
    tag = "dunning",
    params(
        ("id" = uuid::Uuid, Path, description = "The dunning case"),
    ),
    responses(
        (status = 204, description = "Done"),
        (status = 403, description = "Cedar `manage-dunning` refused", body = ApiError),
        (status = 404, description = "No such dunning case", body = ApiError),
    ),
)]
pub async fn resolve_dunning(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    Path(id): Path<Uuid>,
) -> impl IntoResponse {
    if let Err(e) = cedar.check(&claims.principal(), "manage-dunning", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    match resolve_dunning_case(&pool, id, &cfg.tenant).await {
        Ok(0) => ApiError::not_found(format!("open dunning case {id} not found")).into_response(),
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => ApiError::internal(e).into_response(),
    }
}
/// The facts the reviewer sees on the announced interruption.
#[derive(Deserialize, utoipa::ToSchema, Clone)]
#[serde(deny_unknown_fields)]
pub struct SuspensionApproval {
    pub malo_id: String,
    pub lf_mp_id: String,
    pub amount_due_ct: i64,
    #[schema(format = Date)]
    pub geplantes_sperrdatum: String,
}

/// Approve one delivered announcement. The worker rechecks the decision before dispatch.
#[utoipa::path(put, path="/api/v1/dunning/{id}/notices/{notice_id}/approval",tag="dunning",
params(("id"=Uuid,Path),("notice_id"=Uuid,Path)), request_body=SuspensionApproval,
responses((status=204,description="Review recorded"),(status=403,description="Named supplier reviewer required",body=ApiError),
(status=409,description="Announcement or debt no longer matches",body=ApiError)))]
#[must_use = "return the approval result"]
pub async fn approve_suspension(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    Extension(verifier): Extension<mako_service::oidc::OidcVerifier>,
    headers: HeaderMap,
    Path((case, notice)): Path<(Uuid, Uuid)>,
    Json(body): Json<SuspensionApproval>,
) -> mako_service::ApiResult<StatusCode> {
    cedar
        .check(&claims.principal(), "manage-dunning", &cfg.tenant)
        .map_err(|e| ApiError::forbidden(e.to_string()))?;
    // Claims also accepts opaque service keys. Only the verified JWT path identifies a reviewer.
    let jwt = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split_once(' '))
        .is_some_and(|(_, token)| mako_service::oidc::OidcVerifier::looks_like_jwt(token));
    if verifier.is_disabled() || verifier.is_demo() || !jwt {
        return Err(ApiError::Forbidden);
    }
    record_approval(&pool, &cfg, claims.sub(), case, notice, &body).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[must_use = "check the current decision"]
pub async fn record_approval(
    pool: &PgPool,
    cfg: &AccountingdConfig,
    reviewer: &str,
    case: Uuid,
    notice: Uuid,
    body: &SuspensionApproval,
) -> mako_service::ApiResult<()> {
    if reviewer.trim().is_empty() || !cfg.suspension_reviewers.iter().any(|s| s == reviewer) {
        return Err(ApiError::Forbidden);
    }
    let stale = || {
        ApiError::conflict("Review the current delivered announcement and supply debt")
            .with_code("suspension_review_stale")
    };
    let mut tx = pool.begin().await?;
    let current = crate::pg::lock_suspension(
        &mut tx,
        &cfg.tenant,
        cfg.sperrung_threshold_ct.unwrap_or(10_000),
        case,
        &cfg.suspension_reviewers,
    )
    .await
    .map_err(ApiError::internal)?
    .ok_or_else(stale)?;
    if current.notice_id != notice
        || current.malo_id != body.malo_id
        || current.mp_id != body.lf_mp_id
        || current.mp_id != cfg.lf_mp_id
        || current.verzug_ct != body.amount_due_ct
        || current.geplantes_sperrdatum.to_string() != body.geplantes_sperrdatum
        || current.suspension_request.is_some()
    {
        return Err(stale());
    }
    sqlx::query(
        "INSERT INTO suspension_approvals
         (tenant,case_id,notice_id,reviewer,malo_id,lf_mp_id,planned,amount_due_ct)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8) ON CONFLICT DO NOTHING",
    )
    .bind(&cfg.tenant)
    .bind(case)
    .bind(notice)
    .bind(reviewer)
    .bind(current.malo_id)
    .bind(current.mp_id)
    .bind(current.geplantes_sperrdatum)
    .bind(current.verzug_ct)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// Delivery confirmed by the service that delivered the named customer notice.
#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NoticeDelivery {
    #[serde(with = "time::serde::rfc3339")]
    pub delivered_at: OffsetDateTime,
    pub channel: NoticeChannel,
    pub receipt: String,
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum NoticeChannel {
    Post,
    Electronic,
}

#[utoipa::path(put, path = "/api/v1/dunning/{id}/notices/{notice_id}/delivery", tag="dunning",
    params(("id" = Uuid, Path), ("notice_id" = Uuid, Path)), request_body=NoticeDelivery,
    responses((status=204, description="Receipt recorded"), (status=403, description="Delivery service required", body=ApiError),
        (status=409, description="Receipt does not match the issued notice", body=ApiError), (status=422, description="Missing receipt", body=ApiError)))]
pub async fn confirm_notice_delivery(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    Path((case_id, notice)): Path<(Uuid, Uuid)>,
    Json(body): Json<NoticeDelivery>,
) -> impl IntoResponse {
    if let Err(e) = cedar.check(&claims.principal(), "confirm-notice-delivery", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    let receipt = body.receipt.trim();
    if receipt.is_empty() || receipt.chars().count() > 256 {
        return ApiError::unprocessable("receipt must identify the provider's delivery evidence")
            .with_code("invalid_notice_receipt")
            .into_response();
    }
    let channel = match body.channel {
        NoticeChannel::Post => "post",
        NoticeChannel::Electronic => "electronic",
    };
    match crate::pg::record_notice_delivery(
        &pool,
        &cfg.tenant,
        case_id,
        notice,
        body.delivered_at,
        channel,
        receipt,
    )
    .await
    {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => ApiError::conflict(
            "notice identity, delivery time, channel or receipt conflicts with the issued notice",
        )
        .with_code("notice_receipt_conflict")
        .into_response(),
        Err(e) => internal(e),
    }
}

/// `POST /api/v1/dunning/{id}/abwendung/angebot` — § 41g Abs. 1 S. 2 EnWG.
///
/// Records that the Grundversorger's **offer** went out, and emits
/// `de.mako.accounting.abwendung.angeboten` with the interest-free instalment terms.
///
/// Owed within **one week** of the customer demanding it after the Androhung, and
/// no later than the Ankündigung. Recorded separately from acceptance because it
/// is the only evidence the obligation was met — a supplier that never offered
/// and one that offered and was refused are otherwise indistinguishable.
///
/// The instalment period follows § 41g Abs. 1 S. 7–9: **6 to 18 months** in
/// general, and **12 to 24 months** once the arrears exceed 300 EUR.
#[utoipa::path(
    post,
    path = "/api/v1/dunning/{id}/abwendung/angebot",
    tag = "dunning",
    params(
        ("id" = uuid::Uuid, Path, description = "The dunning case"),
    ),
    responses(
        (status = 204, description = "Done"),
        (status = 403, description = "Cedar `manage-dunning` refused", body = ApiError),
        (status = 404, description = "No such dunning case", body = ApiError),
        (status = 409, description = "Conflicts with the current state", body = ApiError),
    ),
)]
pub async fn abwendung_angebot(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(ledger): Extension<Arc<crate::ledger::PgLedger>>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    Path(id): Path<Uuid>,
) -> impl IntoResponse {
    if let Err(e) = cedar.check(&claims.principal(), "manage-dunning", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    // `Err` is not "no such case": a database fault answered 404, and a client
    // told the Mahnfall does not exist stops retrying instead of backing off.
    let (_, malo_id, lf_mp_id) = match crate::pg::dunning_case_account(&pool, id, &cfg.tenant).await
    {
        Ok(Some(row)) => row,
        Ok(None) => {
            return ApiError::not_found(format!("dunning case {id} not found")).into_response();
        }
        Err(e) => return internal(e),
    };
    // Re-derived, not read: the instalment band depends on the arrears, and an
    // offer quoting the wrong band is a §41g Abs. 1 S. 7-9 defect.
    let verzug_ct =
        match crate::pg::refresh_verzug(&ledger, &pool, &cfg.tenant, &malo_id, &lf_mp_id).await {
            Ok(v) => v,
            Err(e) => return ledger_failure(e).into_response(),
        };
    // § 41g Abs. 1 S. 7–9: 6–18 Monate in der Regel, 12–24 Monate über 300 EUR.
    let (min_monate, max_monate) = if verzug_ct > 30_000 {
        (12, 24)
    } else {
        (6, 18)
    };

    let done = async {
        let ce = mako_service::CloudEvent::typed(
            mako_service::source("accountingd", &cfg.tenant),
            &malo_id,
            &crate::events::AgreementOffered {
                malo_id: malo_id.clone(),
                lf_mp_id,
                case_id: id.to_string(),
                amount_due_ct: verzug_ct,
                rechtsgrundlage: "§41g Abs. 1 EnWG".into(),
                ratenzahlung: crate::events::InstallmentTerms {
                    zinsfrei: true,
                    min_laufzeit_monate: min_monate,
                    max_laufzeit_monate: max_monate,
                    weiterversorgung: true,
                },
            },
        )?;

        let mut tx = pool.begin().await?;
        let marked = crate::pg::mark_abwendung_angeboten(&mut *tx, id, &cfg.tenant).await?;
        if marked {
            mako_service::outbox::enqueue(&mut tx, &ce).await?;
        }
        tx.commit().await?;
        anyhow::Ok(marked)
    }
    .await;
    match done {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        // Already offered, or the case is closed — either way there is nothing
        // to do and nothing went wrong.
        Ok(false) => ApiError::conflict(format!(
            "dunning case {id} does not exist or already carries an Abwendungsangebot"
        ))
        .into_response(),
        Err(e) => internal(e),
    }
}

/// `GET /api/v1/sepa/mandates/dormant?within_days=30` — the EPC 36-month sweep.
///
/// A mandate not presented for **36 consecutive months** must be cancelled by
/// the creditor. The clock resets on every presentation, *including collections
/// later rejected or refunded*, so it counts from `last_presented_at` — stamped
/// when the collection is written into a run, not when the bank confirms it.
///
/// The debtor banks do not enforce this, so `within_days` looks ahead: a mandate
/// going dormant next month is worth knowing about while the customer can still
/// be asked for a new one.
#[utoipa::path(
    get,
    path = "/api/v1/sepa/mandates/dormant",
    tag = "sepa",
    params(
        ReviewQuery,
    ),
    responses(
        (status = 200, description = "Done", body = serde_json::Value),
        (status = 403, description = "Cedar `read-banking` refused", body = ApiError),
    ),
)]
pub async fn get_dormant_mandates(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    Query(q): Query<ReviewQuery>,
) -> impl IntoResponse {
    if let Err(e) = cedar.check(&claims.principal(), "read-banking", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    let within = q.older_than_days.unwrap_or(30).clamp(0, 365);
    match crate::pg::list_dormant_mandates(&pool, &cfg.tenant, within).await {
        Ok(rows) => Json(serde_json::json!({
            "dormancy_months": crate::pg::MANDATE_DORMANCY_MONTHS,
            "within_days": within,
            "count": rows.len(),
            "mandates": rows,
            "note": "a mandate past the 36-month limit is uncollectable and must be \
                     cancelled; the debtor banks do not enforce this, so the first \
                     symptom of ignoring it is a rejected batch",
        }))
        .into_response(),
        Err(e) => internal(e),
    }
}

// ── Mahnsperren (§§41f/41g halts) ─────────────────────────────────────────────

/// Body of `POST /api/v1/dunning/{id}/locks`.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PlaceLockRequest {
    pub grund: crate::pg::LockGrund,
    /// The citation this rests on. Defaults to the ground's own.
    pub rechtsgrundlage: Option<String>,
    pub note: Option<String>,
    /// When the lock takes effect. Absent = today. Settable because the evidence
    /// a lock rests on has its own dates — a certificate covering January to
    /// March is recorded as it reads, not as of the day it was typed in.
    pub valid_from: Option<time::Date>,
    /// When the lock lapses. Absent = open-ended, and open-ended locks are
    /// listed by `GET /api/v1/dunning/locks/review`.
    pub valid_to: Option<time::Date>,
}

/// `POST /api/v1/dunning/{id}/locks` — stop dunning this account, and say why.
///
/// One endpoint for every §§41f/41g halt. A lock carries its ground, its
/// citation, a validity period and the operator who set it, and is lifted by
/// `DELETE .../locks/{lock_id}` with a reason — because § 41g Abs. 1 S. 11 lets
/// the supplier resume after a broken agreement, and § 41f Abs. 2 makes the
/// Gefahr *auf Verlangen glaubhaft zu machen*, hence reviewable.
#[utoipa::path(
    post,
    path = "/api/v1/dunning/{id}/locks",
    tag = "dunning",
    params(
        ("id" = uuid::Uuid, Path, description = "The dunning case"),
    ),
    request_body = PlaceLockRequest,
    responses(
        (status = 201, description = "Created", body = serde_json::Value),
        (status = 403, description = "Cedar `manage-dunning` refused", body = ApiError),
        (status = 404, description = "No such dunning case", body = ApiError),
        (status = 409, description = "Conflicts with the current state", body = ApiError),
        (status = 422, description = "A refusal naming the rule that decided", body = ApiError),
    ),
)]
pub async fn place_lock(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    Path(id): Path<Uuid>,
    Json(req): Json<PlaceLockRequest>,
) -> impl IntoResponse {
    if let Err(e) = cedar.check(&claims.principal(), "manage-dunning", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    if matches!(req.grund, crate::pg::LockGrund::Operator) && req.note.is_none() {
        return ApiError::unprocessable(
            "grund = \"operator\" requires a note — a halt with no \
                          statutory ground and no reason is not auditable",
        )
        .into_response();
    }
    let placed = crate::pg::place_dunning_lock(
        &pool,
        id,
        &cfg.tenant,
        req.grund,
        req.rechtsgrundlage.as_deref(),
        req.note.as_deref(),
        req.valid_from,
        req.valid_to,
        Some(claims.sub()),
    )
    .await;
    match placed {
        Ok(Some(lock_id)) => (
            StatusCode::CREATED,
            Json(serde_json::json!({ "lock_id": lock_id })),
        )
            .into_response(),
        Ok(None) => ApiError::not_found(format!("dunning case {id} not found")).into_response(),
        // `dl_no_overlap`: the account already carries a live lock on this
        // ground for part of the term. Two would make lifting one a release the
        // operator can read and the dunning run cannot see, so the second is
        // refused rather than stacked.
        Err(e) if is_exclusion_violation(&e) => ApiError::conflict(
            "the account already carries a live lock on this ground \
                          for part of that term — lift it or change the dates",
        )
        .into_response(),
        Err(e) => internal(e),
    }
}

/// `POST /api/v1/accounts/{malo_id}/locks` — the same lock, placed on the
/// account rather than through one of its dunning cases.
///
/// For a ground known before any Mahnung: an Insolvenz (§ 87 InsO) has to stop
/// Mahnstufe 1 from being opened at all, and an account without a case has no
/// case to name.
#[utoipa::path(
    post,
    path = "/api/v1/accounts/{malo_id}/locks",
    tag = "accounts",
    params(
        ("malo_id" = String, Path, description = "11-digit Marktlokations-ID"),
        AccountQuery,
    ),
    request_body = PlaceLockRequest,
    responses(
        (status = 201, description = "Created", body = serde_json::Value),
        (status = 403, description = "Cedar `manage-dunning` refused", body = ApiError),
        (status = 409, description = "Conflicts with the current state", body = ApiError),
        (status = 422, description = "A refusal naming the rule that decided", body = ApiError),
    ),
)]
pub async fn place_account_lock(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    Path(malo_id): Path<String>,
    Query(q): Query<AccountQuery>,
    Json(req): Json<PlaceLockRequest>,
) -> impl IntoResponse {
    if let Err(e) = cedar.check(&claims.principal(), "manage-dunning", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    if matches!(req.grund, crate::pg::LockGrund::Operator) && req.note.is_none() {
        return ApiError::unprocessable(
            "grund = \"operator\" requires a note — a halt with no \
             statutory ground and no reason is not auditable",
        )
        .into_response();
    }
    let lf_mp_id = q.lf_mp_id.as_deref().unwrap_or(&cfg.lf_mp_id);
    let account = match fetch_account(&pool, &malo_id, lf_mp_id, &cfg.tenant).await {
        Ok(Some(a)) => a,
        Ok(None) => return account_not_found(&malo_id),
        Err(e) => return ApiError::internal(e).into_response(),
    };
    let placed = crate::pg::place_account_lock(
        &pool,
        account.account_id,
        &cfg.tenant,
        req.grund,
        req.rechtsgrundlage.as_deref(),
        req.note.as_deref(),
        req.valid_from,
        req.valid_to,
        Some(claims.sub()),
    )
    .await;
    match placed {
        Ok(Some(lock_id)) => (
            StatusCode::CREATED,
            Json(serde_json::json!({ "lock_id": lock_id })),
        )
            .into_response(),
        Ok(None) => account_not_found(&malo_id),
        Err(e) if is_exclusion_violation(&e) => ApiError::conflict(
            "the account already carries a live lock on this ground \
             for part of that term — lift it or change the dates",
        )
        .into_response(),
        Err(e) => internal(e),
    }
}

/// `true` when the error is a Postgres exclusion-constraint violation (`23P01`).
fn is_exclusion_violation(e: &anyhow::Error) -> bool {
    e.downcast_ref::<sqlx::Error>()
        .and_then(sqlx::Error::as_database_error)
        .and_then(sqlx::error::DatabaseError::code)
        .is_some_and(|c| c == "23P01")
}

/// `GET /api/v1/dunning/{id}/locks` — every lock this account has carried.
#[utoipa::path(
    get,
    path = "/api/v1/dunning/{id}/locks",
    tag = "dunning",
    params(
        ("id" = uuid::Uuid, Path, description = "The dunning case"),
    ),
    responses(
        (status = 200, description = "Done", body = serde_json::Value),
        (status = 403, description = "Cedar `read-books` refused", body = ApiError),
    ),
)]
pub async fn get_locks(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    Path(id): Path<Uuid>,
) -> impl IntoResponse {
    if let Err(e) = cedar.check(&claims.principal(), "read-books", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    match crate::pg::list_dunning_locks(&pool, id, &cfg.tenant).await {
        Ok(rows) => Json(rows).into_response(),
        Err(e) => internal(e),
    }
}

/// `GET /api/v1/dunning/locks/review?older_than_days=90` — open-ended locks.
///
/// § 41f Abs. 2 contemplates circumstances with no foreseeable end and equally
/// makes them reviewable, so an unbounded lock is allowed but surfaced here.
#[utoipa::path(
    get,
    path = "/api/v1/dunning/locks/review",
    tag = "dunning",
    params(
        ReviewQuery,
    ),
    responses(
        (status = 200, description = "Done", body = serde_json::Value),
        (status = 403, description = "Cedar `read-books` refused", body = ApiError),
    ),
)]
pub async fn get_locks_due_review(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    Query(q): Query<ReviewQuery>,
) -> impl IntoResponse {
    if let Err(e) = cedar.check(&claims.principal(), "read-books", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    let days = q.older_than_days.unwrap_or(90).clamp(0, 3650);
    match crate::pg::list_locks_due_review(&pool, &cfg.tenant, days).await {
        Ok(rows) => Json(serde_json::json!({
            "older_than_days": days,
            "count": rows.len(),
            "locks": rows,
        }))
        .into_response(),
        Err(e) => internal(e),
    }
}

#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ReviewQuery {
    pub older_than_days: Option<i64>,
}

/// Body of `DELETE /api/v1/dunning/locks/{lock_id}`.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LiftLockRequest {
    /// Why the lock no longer applies. `vereinbarung_gebrochen` carries the
    /// § 41g Abs. 1 S. 11 side effect described below.
    pub grund: String,
}

/// `DELETE /api/v1/dunning/locks/{lock_id}` — lift a lock, with a reason.
///
/// Lifting for **`vereinbarung_gebrochen`** is § 41g Abs. 1 S. 11: the supplier
/// may resume, but must re-observe § 41f Abs. 1 S. 2 **and Abs. 5**, so the
/// Ankündigung state is cleared and the case returns to a *fresh* 8-Werktage
/// announcement. Any other reason leaves the announcement standing.
#[utoipa::path(
    delete,
    path = "/api/v1/dunning/locks/{lock_id}",
    tag = "dunning",
    params(
        ("lock_id" = uuid::Uuid, Path, description = "The lock"),
    ),
    request_body = LiftLockRequest,
    responses(
        (status = 200, description = "Done", body = serde_json::Value),
        (status = 204, description = "Done"),
        (status = 403, description = "Cedar `manage-dunning` refused", body = ApiError),
        (status = 404, description = "No such lock", body = ApiError),
        (status = 422, description = "A refusal naming the rule that decided", body = ApiError),
    ),
)]
pub async fn lift_lock(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    Path(lock_id): Path<Uuid>,
    Json(req): Json<LiftLockRequest>,
) -> impl IntoResponse {
    if let Err(e) = cedar.check(&claims.principal(), "manage-dunning", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    if req.grund.trim().is_empty() {
        return ApiError::unprocessable("grund must not be empty").into_response();
    }
    let broken = req.grund.trim() == "vereinbarung_gebrochen";
    let done = async {
        let mut tx = pool.begin().await?;
        // A broken agreement re-opens the path to a disconnection and § 41f
        // Abs. 5 needs a fresh letter, so the lift, the cleared Ankündigung and
        // the announcement commit together — the payment-plan default worker
        // applies the same act.
        let lifted = if broken {
            crate::pg::vereinbarung_gebrochen(&mut tx, lock_id, &cfg.tenant).await?
        } else {
            crate::pg::lift_dunning_lock(&mut *tx, lock_id, &cfg.tenant, req.grund.trim()).await?
        };
        let Some(account_id) = lifted else {
            return anyhow::Ok(None);
        };
        tx.commit().await?;
        anyhow::Ok(Some(account_id))
    }
    .await;

    match done {
        Ok(Some(_)) if broken => (
            StatusCode::OK,
            Json(serde_json::json!({
                "lifted": true,
                "rechtsgrundlage": "\u{a7}41g Abs. 1 S. 11 EnWG",
                "note": "the Ankündigung was cleared — §41f Abs. 5 requires a fresh \
                         8-Werktage announcement before any Sperrauftrag",
            })),
        )
            .into_response(),
        Ok(Some(_)) => StatusCode::NO_CONTENT.into_response(),
        Ok(None) => {
            ApiError::not_found(format!("live dunning lock {lock_id} not found")).into_response()
        }
        Err(e) => internal(e),
    }
}

// ── Forderungseinwände (§ 41f Abs. 3 S. 3–5) ──────────────────────────────────

/// Body of `POST /api/v1/dunning/{id}/einwaende`.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct EinwandRequest {
    pub art: crate::pg::EinwandArt,
    pub betrag_ct: i64,
    /// The disputed booking, where one can be pointed at.
    pub ledger_entry_id: Option<Uuid>,
    pub note: Option<String>,
}

/// `POST /api/v1/dunning/{id}/einwaende` — § 41f Abs. 3 S. 3–5 EnWG.
///
/// Record an amount that must stay **out of the Verzug calculation**: a claim
/// disputed form- und fristgerecht and schlüssig, a disputed price increase, a
/// claim before a § 111b Schlichtungsverfahren, or instalments not yet due.
///
/// Not a lock: it does not halt the sequence, it reduces the number the § 41f
/// Abs. 3 gates are measured against, and the sequence stops by itself when what
/// remains falls below them.
#[utoipa::path(
    post,
    path = "/api/v1/dunning/{id}/einwaende",
    tag = "dunning",
    params(
        ("id" = uuid::Uuid, Path, description = "The dunning case"),
    ),
    request_body = EinwandRequest,
    responses(
        (status = 201, description = "Created", body = serde_json::Value),
        (status = 403, description = "Cedar `manage-dunning` refused", body = ApiError),
        (status = 404, description = "No such dunning case", body = ApiError),
        (status = 422, description = "A refusal naming the rule that decided", body = ApiError),
    ),
)]
pub async fn place_einwand(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(ledger): Extension<Arc<crate::ledger::PgLedger>>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    Path(id): Path<Uuid>,
    Json(req): Json<EinwandRequest>,
) -> impl IntoResponse {
    if let Err(e) = cedar.check(&claims.principal(), "manage-dunning", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    if req.betrag_ct <= 0 {
        return ApiError::unprocessable("betrag_ct must be positive").into_response();
    }
    let (account_id, malo_id, lf_mp_id) =
        match crate::pg::dunning_case_account(&pool, id, &cfg.tenant).await {
            Ok(Some(row)) => row,
            Ok(None) => {
                return ApiError::not_found(format!("dunning case {id} not found")).into_response();
            }
            Err(e) => return internal(e),
        };

    let done = async {
        let mut tx = pool.begin().await?;
        let einwand_id = crate::pg::record_einwand(
            &mut *tx,
            &cfg.tenant,
            account_id,
            req.art,
            req.betrag_ct,
            req.ledger_entry_id,
            req.note.as_deref(),
            Some(claims.sub()),
        )
        .await?;
        tx.commit().await?;
        // The objection changes the Verzug with no posting behind it, so the
        // cache has to be told; leaving it stale would let the sequence run on
        // arrears the statute says do not count.
        let verzug =
            crate::pg::refresh_verzug(&ledger, &pool, &cfg.tenant, &malo_id, &lf_mp_id).await?;
        anyhow::Ok((einwand_id, verzug))
    }
    .await;

    match done {
        Ok((einwand_id, verzug)) => (
            StatusCode::CREATED,
            Json(serde_json::json!({
                "einwand_id": einwand_id,
                "verzug_ct": verzug,
                "verzug_eur": format_ct_as_eur(verzug),
                "rechtsgrundlage": "\u{a7}41f Abs. 3 S. 3-5 EnWG",
            })),
        )
            .into_response(),
        Err(e) => ledger_failure(e).into_response(),
    }
}

/// `GET /api/v1/dunning/{id}/einwaende` — every objection on this account.
#[utoipa::path(
    get,
    path = "/api/v1/dunning/{id}/einwaende",
    tag = "dunning",
    params(
        ("id" = uuid::Uuid, Path, description = "The dunning case"),
    ),
    responses(
        (status = 200, description = "Done", body = serde_json::Value),
        (status = 403, description = "Cedar `read-books` refused", body = ApiError),
        (status = 404, description = "No such dunning case", body = ApiError),
    ),
)]
pub async fn get_einwaende(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    Path(id): Path<Uuid>,
) -> impl IntoResponse {
    if let Err(e) = cedar.check(&claims.principal(), "read-books", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    let (account_id, _, _) = match crate::pg::dunning_case_account(&pool, id, &cfg.tenant).await {
        Ok(Some(row)) => row,
        Ok(None) => {
            return ApiError::not_found(format!("dunning case {id} not found")).into_response();
        }
        Err(e) => return internal(e),
    };
    match crate::pg::list_einwaende(&pool, account_id, &cfg.tenant).await {
        Ok(rows) => Json(rows).into_response(),
        Err(e) => internal(e),
    }
}

/// Body of `POST /api/v1/einwaende/{einwand_id}/erledigen`.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CloseEinwandRequest {
    /// `stattgegeben` | `zurueckgenommen` | `zurueckgewiesen`.
    pub erledigung: String,
}

/// `POST /api/v1/einwaende/{einwand_id}/erledigen` — close an objection.
///
/// The amount re-enters the § 41f Abs. 3 Verzug from this point, whichever way it
/// was decided: upheld means the claim was reduced or written off (and the
/// posting that does so is what removes it from the arrears), withdrawn or
/// rejected means it was owed all along.
#[utoipa::path(
    post,
    path = "/api/v1/einwaende/{einwand_id}/erledigen",
    tag = "dunning",
    params(
        ("einwand_id" = uuid::Uuid, Path, description = "The objection"),
    ),
    request_body = CloseEinwandRequest,
    responses(
        (status = 204, description = "Done"),
        (status = 403, description = "Cedar `manage-dunning` refused", body = ApiError),
        (status = 404, description = "No such objection", body = ApiError),
        (status = 422, description = "A refusal naming the rule that decided", body = ApiError),
    ),
)]
pub async fn close_einwand(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(ledger): Extension<Arc<crate::ledger::PgLedger>>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    Path(einwand_id): Path<Uuid>,
    Json(req): Json<CloseEinwandRequest>,
) -> impl IntoResponse {
    if let Err(e) = cedar.check(&claims.principal(), "manage-dunning", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    if !matches!(
        req.erledigung.as_str(),
        "stattgegeben" | "zurueckgenommen" | "zurueckgewiesen"
    ) {
        return ApiError::unprocessable(
            "erledigung must be stattgegeben, zurueckgenommen or zurueckgewiesen",
        )
        .into_response();
    }
    let done = async {
        let mut tx = pool.begin().await?;
        let account =
            crate::pg::close_einwand(&mut *tx, einwand_id, &cfg.tenant, &req.erledigung).await?;
        tx.commit().await?;
        let Some(account_id) = account else {
            return anyhow::Ok(None);
        };
        let ids: Option<(String, String)> = sqlx::query_as(
            "SELECT malo_id, mp_id FROM accounts WHERE account_id = $1 AND tenant = $2",
        )
        .bind(account_id)
        .bind(&cfg.tenant)
        .fetch_optional(&pool)
        .await?;
        if let Some((malo_id, lf_mp_id)) = ids {
            crate::pg::refresh_verzug(&ledger, &pool, &cfg.tenant, &malo_id, &lf_mp_id).await?;
        }
        anyhow::Ok(Some(account_id))
    }
    .await;

    match done {
        Ok(Some(_)) => StatusCode::NO_CONTENT.into_response(),
        Ok(None) => {
            ApiError::not_found(format!("open objection {einwand_id} not found")).into_response()
        }
        Err(e) => ledger_failure(e).into_response(),
    }
}

#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct DunningQuery {
    /// Maximum cases (default 100, at most 1000).
    pub limit: Option<i64>,
}

// ── SEPA mandates ─────────────────────────────────────────────────────────────

/// `POST /api/v1/sepa/mandates`  — register SEPA mandate
/// `POST /api/v1/sepa/mandates`
#[utoipa::path(
    post,
    path = "/api/v1/sepa/mandates",
    tag = "sepa",
    request_body = CreateMandateRequest,
    responses(
        (status = 201, description = "Created", body = serde_json::Value),
        (status = 403, description = "Cedar `manage-sepa` refused", body = ApiError),
        (status = 422, description = "A refusal naming the rule that decided", body = ApiError),
    ),
)]
pub async fn post_mandate(
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    Extension(iban_key): Extension<Option<[u8; 32]>>,
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Json(req): Json<CreateMandateRequest>,
) -> impl IntoResponse {
    if let Err(e) = cedar.check(&claims.principal(), "manage-sepa", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    // Validate IBAN checksum before writing to DB (B16).
    // Malformed IBANs cause SEPA return charges (€3–15/return) + Mahnstufe escalation.
    if let Err(msg) = validate_iban(&req.iban) {
        return ApiError::unprocessable(format!("invalid IBAN: {msg}")).into_response();
    }
    // Mandatsreferenz is Max35Text (SEPA AT-01) and doubles as the pain.008
    // EndToEndId — an over-long value would make every future collection file
    // schema-invalid, so reject it at the boundary.
    let ref_len = req.mandatsref.chars().count();
    if ref_len == 0 || ref_len > 35 {
        return ApiError::unprocessable(format!(
            "mandatsref must be 1–35 characters (SEPA Max35Text), got {ref_len}"
        ))
        .into_response();
    }
    match create_mandate(&pool, &cfg.tenant, iban_key.as_ref(), req).await {
        Ok(id) => (
            StatusCode::CREATED,
            Json(serde_json::json!({ "mandate_id": id })),
        )
            .into_response(),
        Err(e) => refusal(e).into_response(),
    }
}

/// `GET /api/v1/sepa/mandates/{mandate_id}`
#[utoipa::path(
    get,
    path = "/api/v1/sepa/mandates/{mandate_id}",
    tag = "sepa",
    params(
        ("mandate_id" = uuid::Uuid, Path, description = "The SEPA mandate"),
    ),
    responses(
        (status = 200, description = "Done", body = serde_json::Value),
        (status = 403, description = "Cedar `read-banking` refused", body = ApiError),
        (status = 404, description = "No such mandate", body = ApiError),
    ),
)]
pub async fn get_mandate(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    Path(mandate_id): Path<Uuid>,
) -> impl IntoResponse {
    if let Err(e) = cedar.check(&claims.principal(), "read-banking", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    match fetch_mandate(&pool, mandate_id, &cfg.tenant).await {
        Ok(Some(row)) => Json(row).into_response(),
        Ok(None) => ApiError::not_found(format!("mandate {mandate_id} not found")).into_response(),
        Err(e) => ApiError::internal(e).into_response(),
    }
}

/// `DELETE /api/v1/sepa/mandates/{mandate_id}`  — revoke SEPA mandate.
///
/// Sets `revoked_at = today` on the mandate. Revoked mandates are excluded from
/// future pain.008 generation (§58 ZAG: debtor may revoke at any time until
/// the cut-off time of the collection date).
///
/// Does NOT affect existing `accounts.iban` or `mandatsref` columns —
/// update those separately if needed via `PUT /api/v1/accounts/{malo_id}`.
#[utoipa::path(
    delete,
    path = "/api/v1/sepa/mandates/{mandate_id}",
    tag = "sepa",
    params(
        ("mandate_id" = uuid::Uuid, Path, description = "The SEPA mandate"),
    ),
    responses(
        (status = 204, description = "Done"),
        (status = 403, description = "Cedar `manage-sepa` refused", body = ApiError),
        (status = 404, description = "No such mandate", body = ApiError),
    ),
)]
pub async fn delete_mandate(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    Path(mandate_id): Path<Uuid>,
) -> impl IntoResponse {
    if let Err(e) = cedar.check(&claims.principal(), "manage-sepa", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    let today = mako_fristen::heute();
    let rows = sqlx::query(
        "UPDATE sepa_mandates SET revoked_at = $1, updated_at = now() \
         WHERE mandate_id = $2 AND tenant = $3 AND revoked_at IS NULL",
    )
    .bind(today)
    .bind(mandate_id)
    .bind(&cfg.tenant)
    .execute(&pool)
    .await;

    match rows {
        Err(e) => ApiError::internal(e).into_response(),
        Ok(r) if r.rows_affected() == 0 => {
            ApiError::not_found(format!("active mandate {mandate_id} not found")).into_response()
        }
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
    }
}

/// `POST /api/v1/sepa/run`  — generate pain.008 XML for all active mandates with positive balance
#[utoipa::path(
    post,
    path = "/api/v1/sepa/run",
    tag = "sepa",
    responses(
        (status = 200, description = "Done", body = serde_json::Value),
        (status = 403, description = "Cedar `manage-sepa` refused", body = ApiError),
        (status = 409, description = "Conflicts with the current state", body = ApiError),
        (status = 422, description = "A refusal naming the rule that decided", body = ApiError),
    ),
)]
pub async fn run_sepa(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
) -> impl IntoResponse {
    if let Err(e) = cedar.check(&claims.principal(), "manage-sepa", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    let mandates = match list_active_mandates(&pool, &cfg.tenant, 10_000).await {
        Ok(m) => m,
        Err(e) => return ApiError::internal(e).into_response(),
    };

    // Filter: only mandates with a scheduled Abschlag (§40 Abs. 1 EnWG monthly collection).
    // Note: Abschlag is collected regardless of credit balance — the Jahresabschluss reconciles.
    let mut direct_debits = Vec::new();
    for mandate in &mandates {
        if let Some(acct) = fetch_account_by_id(&pool, mandate.account_id, &cfg.tenant)
            .await
            .ok()
            .flatten()
            .filter(|a| a.abschlag_ct > 0)
        {
            direct_debits.push((mandate, acct.abschlag_ct));
        }
    }

    // validate creditor_iban before generating pain.008.
    // A missing or invalid creditor IBAN causes hard rejection at the bank with return fees.
    let creditor_iban = match cfg.creditor_iban.as_deref().filter(|s| !s.is_empty()) {
        Some(iban) => iban,
        None => {
            return ApiError::internal(anyhow::anyhow!(
                "creditor_iban not configured — set a valid SEPA IBAN in accountingd.toml"
            ))
            .into_response();
        }
    };

    let Some(creditor_name) = cfg.creditor_name() else {
        return creditor_name_fehlt().into_response();
    };
    let Some(creditor_id) = cfg.creditor_id.as_deref().filter(|s| !s.is_empty()) else {
        return ApiError::internal(anyhow::anyhow!(
            "creditor_id not configured — the EPC rulebook mandates CdtrSchmeId; set the \
             Gläubiger-ID (Bundesbank registry) in accountingd.toml"
        ))
        .into_response();
    };

    // Ad-hoc runs collect at the SDD CORE minimum lead time (D-1, submit today).
    let collection_date = mako_fristen::heute() + time::Duration::days(2);

    let dd_schema = match crate::sepa::resolve_pain008_schema(cfg.pain008_schema.as_deref()) {
        Ok(s) => s,
        Err(e) => {
            return ApiError::internal(e).into_response();
        }
    };

    let creditor = crate::sepa::CreditorIdentity {
        iban: creditor_iban,
        name: creditor_name,
        creditor_id,
        address: Some(&cfg.creditor_address),
    };

    match build_pain_008(&creditor, collection_date, &direct_debits, dd_schema) {
        Ok(run) => {
            // Archive the ad-hoc run exactly like the N-5 scheduler's. A
            // pain.008 handed to a bank without an audit row is a collection
            // nothing can later attribute, settle or reverse.
            // The XML is only handed out once the archive row exists. It used
            // to be returned with `run_id: null` on a persistence failure,
            // which is precisely the collection the comment above warns
            // against: the operator submits it, the bank replies, and no entry
            // row carries the `EndToEndId` the reply names.
            let run_id =
                match crate::pg::persist_sepa_collection(&pool, &cfg.tenant, collection_date, &run)
                    .await
                {
                    Ok(id) => id,
                    Err(e) => {
                        // A run already dispatched for this date is an operator
                        // mistake, not a fault: building a second pain.008 for the
                        // same collection date is how a household gets debited
                        // twice. `409` says so; anything else is a real failure.
                        let already = e
                            .downcast_ref::<crate::pg::SepaRunAlreadyDispatched>()
                            .is_some();
                        if already {
                            return ApiError::conflict(format!(
                                "{e} (collection_date {collection_date})"
                            ))
                            .into_response();
                        }
                        return ApiError::internal(e.context("persist sepa_collection_run"))
                            .into_response();
                    }
                };
            (
                StatusCode::OK,
                Json(serde_json::json!({
                    // One pain.008 message; FRST/RCUR/… are separate PmtInf groups inside it.
                    "run_id": run_id.to_string(),
                    "msg_id": run.msg_id,
                    "collection_date": collection_date.to_string(),
                    "entry_count": run.entry_count,
                    "total_ct": run.total_ct,
                    "groups": run.groups,
                    "xml": &run.xml,
                })),
            )
                .into_response()
        }
        // The run cannot be built from the configured creditor and the mandates'
        // data; the sentence names which.
        Err(e) => refusal(e).into_response(),
    }
}

// ── Vorauszahlung (BO4E typed advance-payment, L12 — §40 Abs. 1 EnWG) ────────

/// `PUT /api/v1/accounts/{malo_id}/vorauszahlung`
///
/// Store or replace the BO4E `Vorauszahlung` COM for an account.
///
/// Body: `rubo4e::current::Vorauszahlung` JSON (camelCase).
///
/// Validation:
/// - Read as `Bo4e<rubo4e::current::Vorauszahlung>`, so the BO4E gate runs as
///   the body deserialises; the canonical round-trip is what is stored.
/// - `abschlag_ct` is updated atomically from `betrag.wert` (EUR → ct × 100)
///   so the existing Abschlagslauf scheduler continues to work.
///
/// Query parameter: `?lf_mp_id=<mp_id>` (defaults to the configured `lf_mp_id`).
///
/// §40 Abs. 1 EnWG: Abschlag must match estimated consumption.
/// Typed `Vorauszahlung` enables `portald` Jahresabschluss preview and
/// auto-adjustment when deviation exceeds 10 %.
#[utoipa::path(
    put,
    path = "/api/v1/accounts/{malo_id}/vorauszahlung",
    tag = "accounts",
    params(
        ("malo_id" = String, Path, description = "11-digit Marktlokations-ID"),
        VorauszahlungQuery,
    ),
    request_body(content = serde_json::Value, description = "The BO4E `Vorauszahlung` object (`Bo4e<…>`)"),
    responses(
        (status = 204, description = "Done"),
        (status = 403, description = "Cedar `write-account` refused", body = ApiError),
        (status = 422, description = "A refusal naming the rule that decided", body = ApiError),
    ),
)]
pub async fn put_vorauszahlung(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    Path(malo_id): Path<String>,
    Query(q): Query<VorauszahlungQuery>,
    Json(typed): Json<Bo4e<rubo4e::current::Vorauszahlung>>,
) -> impl IntoResponse {
    if let Err(e) = cedar.check(&claims.principal(), "write-account", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    if let Err(r) = typed.ensure_no_undefined_fields() {
        return bo4e_refusal(&r).into_response();
    }
    use rust_decimal::Decimal;

    // The BO4E gate — the same four stages every BO4E endpoint in mako runs —
    // ran while `Bo4e` deserialised the body; what is stored is its canonical
    // round-trip, not the request.
    let canonical = match typed.canonical_json() {
        Ok(v) => v,
        Err(e) => return ApiError::internal(e).into_response(),
    };

    // Derive abschlag_ct from betrag.wert (EUR → ct, kaufmännisch gerundet). A
    // Betrag that does not fit in ct is refused, never stored as 0.
    let abschlag_ct: Option<i64> = match typed.betrag.as_ref().and_then(|b| b.wert) {
        None => None,
        Some(eur) => {
            use rust_decimal::prelude::ToPrimitive as _;
            let ct = eur
                .checked_mul(Decimal::from(100))
                .map(|ct| {
                    ct.round_dp_with_strategy(
                        0,
                        rust_decimal::RoundingStrategy::MidpointAwayFromZero,
                    )
                })
                .and_then(|ct| ct.to_i64());
            match ct {
                Some(ct) => Some(ct),
                None => {
                    return ApiError::unprocessable(format!(
                        "betrag.wert {eur} is out of range for an Abschlag in ct"
                    ))
                    .into_response();
                }
            }
        }
    };

    let lf_mp_id = q.lf_mp_id.as_deref().unwrap_or(&cfg.lf_mp_id);

    match upsert_vorauszahlung(
        &pool,
        &malo_id,
        lf_mp_id,
        &cfg.tenant,
        canonical,
        abschlag_ct,
    )
    .await
    {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => refusal(e).into_response(),
    }
}

/// `GET /api/v1/accounts/{malo_id}/vorauszahlung`
///
/// Retrieve the stored BO4E `Vorauszahlung` for an account.
///
/// Falls back to synthesising a `Vorauszahlung` from `abschlag_ct` when no
/// typed record has been stored ([`vorauszahlung_view`]).
#[utoipa::path(
    get,
    path = "/api/v1/accounts/{malo_id}/vorauszahlung",
    tag = "accounts",
    params(
        ("malo_id" = String, Path, description = "11-digit Marktlokations-ID"),
        VorauszahlungQuery,
    ),
    extensions(("x-mcp" = json!({"tool":"get_vorauszahlung","level":"read","manual":true}))),
    responses(
        (status = 200, description = "Done", body = serde_json::Value),
        (status = 403, description = "Cedar `read-account` refused", body = ApiError),
        (status = 404, description = "No account for that Marktlokation", body = ApiError),
    ),
)]
pub async fn get_vorauszahlung(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    Path(malo_id): Path<String>,
    Query(q): Query<VorauszahlungQuery>,
) -> impl IntoResponse {
    if let Err(e) = cedar.check(&claims.principal(), "read-account", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    let lf_mp_id = q.lf_mp_id.as_deref().unwrap_or(&cfg.lf_mp_id);

    match fetch_vorauszahlung(&pool, &malo_id, lf_mp_id, &cfg.tenant).await {
        Ok(None) => ApiError::NotFound.into_response(),
        Ok(Some((vzahlung, abschlag_ct))) => {
            match vorauszahlung_view(&malo_id, vzahlung, abschlag_ct) {
                Ok(body) => Json(body).into_response(),
                Err(e) => ApiError::internal(anyhow::anyhow!(e)).into_response(),
            }
        }
        Err(e) => ApiError::internal(e).into_response(),
    }
}

/// The body `GET /api/v1/accounts/{malo_id}/vorauszahlung` and the MCP tool
/// `get_vorauszahlung` both serve, from what [`fetch_vorauszahlung`] read.
///
/// A stored typed `Vorauszahlung` is served as stored (`source: "stored"`);
/// with none stored, one is synthesised from `abschlag_ct`
/// (`source: "derived_from_abschlag_ct"`).
///
/// # Errors
///
/// The synthesised COM fails the BO4E canonical-JSON gate.
pub fn vorauszahlung_view(
    malo_id: &str,
    vzahlung: serde_json::Value,
    abschlag_ct: i64,
) -> Result<serde_json::Value, String> {
    if !vzahlung.is_null() {
        return Ok(serde_json::json!({
            "malo_id": malo_id,
            "vorauszahlung": vzahlung,
            "abschlag_ct": abschlag_ct,
            "source": "stored",
        }));
    }
    // Built typed rather than as a JSON literal: this is a BO4E COM served to
    // a caller, so `_typ` is stamped by rubo4e on the `Vorauszahlung` and the
    // nested `Betrag`, and `waehrung` goes through `Waehrungscode` rather than
    // a bare string.
    use rubo4e::current::{Betrag, Vorauszahlung, Waehrungscode};
    use rust_decimal::Decimal;
    let eur = Decimal::from(abschlag_ct) / Decimal::from(100);
    let vorauszahlung = Vorauszahlung {
        betrag: Some(Betrag {
            wert: Some(eur),
            waehrung: Some(Waehrungscode::Eur),
            ..Default::default()
        }),
        ..Default::default()
    };
    let vorauszahlung =
        mako_markt::bo4e::to_canonical_json(&vorauszahlung).map_err(|e| e.to_string())?;
    Ok(serde_json::json!({
        "malo_id": malo_id,
        "vorauszahlung": vorauszahlung,
        "abschlag_ct": abschlag_ct,
        "source": "derived_from_abschlag_ct",
    }))
}

#[derive(Debug, serde::Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct VorauszahlungQuery {
    pub lf_mp_id: Option<String>,
}

// ── Manual booking ────────────────────────────────────────────────────────────

/// Request body for `POST /api/v1/accounts/{malo_id}/buchen`.
#[derive(Debug, serde::Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct BuchenRequest {
    /// Buchungsart. Must be a valid `entry_type` value.
    /// Allowed: `RECHNUNG`, `ZAHLUNG`, `GUTSCHRIFT`, `EEG_GUTSCHRIFT`,
    /// `EEG_MARKTPRAEMIE`, `EEG_AUSZAHLUNG`, `EEG_RUECKZAHLUNG`, `BANKRUECKLAST`,
    /// `MAHNGEBUEHR`, `VERZUGSZINSEN`, `ABSCHLAG`, `ABSCHLAG_VERRECHNUNG`,
    /// `SEPA_STORNO`, `JAHRESABSCHLUSS`, `KORREKTUR`, `STORNO`.
    ///
    /// The same list [`crate::ledger::ENTRY_TYPES`] holds, so an automated path
    /// and the operator interface accept exactly the same kinds.
    pub entry_type: String,
    /// Amount in ct (× 10⁻² EUR). Positive = debit; negative = credit.
    pub amount_ct: i64,
    /// External reference (invoice number, payment reference, etc.).
    pub reference_id: Option<String>,
    /// Human-readable description for the Kontoauszug.
    pub description: Option<String>,
    /// ISO 8601 booking date. Defaults to today when absent.
    pub booking_date: Option<String>,
    /// ISO 8601 value date. Defaults to `booking_date` when absent.
    pub value_date: Option<String>,
    /// The own MP-ID the account is kept under; defaults to `[eeg] nb_mp_id`
    /// for an `EEG_*` entry and the configured `lf_mp_id` for every other.
    pub mp_id: Option<String>,
}

/// `POST /api/v1/accounts/{malo_id}/buchen`
///
/// Post a manual ledger entry to a customer account (operator interface).
///
/// Use cases:
/// - Manual ZAHLUNG credit when a customer pays by bank transfer outside SEPA mandate
/// - BANKRUECKLAST debit when a SEPA direct debit is returned by the bank
/// - KORREKTUR for operator-authorised adjustments
/// - GUTSCHRIFT for one-off credits (e.g. goodwill, §40 EnWG compensation)
///
/// ## Idempotency
/// Supply `reference_id` to make the post idempotent — re-posting with the same
/// `reference_id` replays as a ledger no-op. Omit it and each call books a new
/// entry under a fresh random key.
#[utoipa::path(
    post,
    path = "/api/v1/accounts/{malo_id}/buchen",
    tag = "accounts",
    params(
        ("malo_id" = String, Path, description = "11-digit Marktlokations-ID"),
    ),
    request_body = BuchenRequest,
    extensions(("x-mcp" = json!({"tool":"post_manual_booking","level":"act-with-approval"}))),
    responses(
        (status = 201, description = "Created", body = serde_json::Value),
        (status = 403, description = "Cedar `post-entry` refused", body = ApiError),
        (status = 422, description = "A refusal naming the rule that decided", body = ApiError),
    ),
)]
pub async fn post_buchen(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(ledger): Extension<Arc<crate::ledger::PgLedger>>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    Path(malo_id): Path<String>,
    Json(req): Json<BuchenRequest>,
) -> impl IntoResponse {
    if let Err(e) = cedar.check(&claims.principal(), "post-entry", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }

    // Validate entry_type against the allowed set.
    const ALLOWED: &[&str] = crate::ledger::ENTRY_TYPES;
    if !ALLOWED.contains(&req.entry_type.as_str()) {
        return ApiError::unprocessable(format!(
            "unknown entry_type '{}'; allowed: {}",
            req.entry_type,
            ALLOWED.join(", ")
        ))
        .into_response();
    }
    if req.amount_ct == 0 {
        return ApiError::unprocessable("amount_ct must be non-zero").into_response();
    }

    let mp_id = match crate::ledger::buchungskonto(
        &req.entry_type,
        req.mp_id.as_deref(),
        &cfg.lf_mp_id,
        cfg.eeg.nb_mp_id(),
    ) {
        Ok(mp_id) => mp_id,
        Err(grund) => {
            return ApiError::unprocessable(grund)
                .with_code("eeg_nb_not_configured")
                .into_response();
        }
    };
    if let Err(e) = upsert_account(&pool, &malo_id, &mp_id, &cfg.tenant).await {
        return ApiError::internal(e).into_response();
    }

    let today = mako_fristen::heute();
    let booking_date = req
        .booking_date
        .as_deref()
        .and_then(|s| {
            time::Date::parse(s, &time::format_description::well_known::Iso8601::DEFAULT).ok()
        })
        .unwrap_or(today);
    let value_date = req
        .value_date
        .as_deref()
        .and_then(|s| {
            time::Date::parse(s, &time::format_description::well_known::Iso8601::DEFAULT).ok()
        })
        .unwrap_or(booking_date);

    // Idempotency: the operator's reference_id when given (repost = no-op), else a
    // fresh key so each call books a new entry.
    let idempotency = req
        .reference_id
        .clone()
        .unwrap_or_else(|| format!("manual:{}", Uuid::new_v4()));

    match crate::pg::post_entry(
        &ledger,
        &pool,
        &cfg.tenant,
        &malo_id,
        &mp_id,
        &req.entry_type,
        req.amount_ct,
        &idempotency,
        None,
        req.reference_id.as_deref(),
        booking_date,
        value_date,
        req.description.as_deref(),
        Some(claims.sub()),
    )
    .await
    {
        Ok(entry_id) => (
            StatusCode::CREATED,
            Json(serde_json::json!({
                "entry_id": entry_id,
                "malo_id": malo_id,
                "entry_type": req.entry_type,
                "amount_ct": req.amount_ct,
                "amount_eur": format_ct_as_eur(req.amount_ct),
                "booking_date": booking_date.to_string(),
            })),
        )
            .into_response(),
        Err(e) => ledger_failure(e).into_response(),
    }
}

// ── IBAN validation ───────────────────────────────────────────────────────────

/// Validate an IBAN using the ISO 13616 mod-97 algorithm.
///
/// 1. Remove whitespace and convert to uppercase.
/// 2. Move the first 4 characters to the end.
// ── IBAN validation ───────────────────────────────────────────────────────────
//
// validate_iban is re-exported from the `sepa` workspace crate (see imports above).
// The sepa crate implements ISO 13616 mod-97 and is shared with vertragd.

// ── Jahresabschluss REST API ──────────────────────────────────────────────────

#[derive(Debug, serde::Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct JahresabschlussQuery {
    pub lf_mp_id: Option<String>,
    pub year: Option<i32>,
    /// When `true`, returns the computed settlement without committing any entries.
    pub dry_run: Option<bool>,
}

/// `POST /api/v1/jahresabschluss/{malo_id}`
///
/// Compute and commit the annual Jahresabschluss settlement for one MaLo.
///
/// Atomically:
/// 1. Sums all `RECHNUNG` debits and `ABSCHLAG` credits for `year`.
/// 2. If settlement_ct ≠ 0: writes a `RECHNUNG` (Nachzahlung) or `GUTSCHRIFT` (Erstattung)
///    ledger entry to `accountingd`.
/// 3. Updates the monthly Abschlag to `actual_annual ÷ 12` (§40 Abs. 1 EnWG).
///
/// Returns `{ settlement_ct, settlement_eur, new_monthly_abschlag_ct, committed }`.
/// Use `?dry_run=true` for a preview without committing.
///
/// Announces the settlement on
/// [`mako_events::accounting::JAHRESABSCHLUSS_ABGESCHLOSSEN`]
/// (`de.mako.accounting.jahresabschluss.abgeschlossen`) — **every** time, whatever
/// the year came to — in the same transaction as the settlement it reports.
/// [`mako_events::accounting::ERSTATTUNG_FAELLIG`] rides alongside it when the
/// year produced a refund *and* an ERP webhook is configured, because that one
/// carries a pain.001 for a bank to execute rather than a fact to react to.
/// The year's Kontokorrent movements folded into the Jahresabschluss figures.
///
/// Every field is a signed Kontokorrent net (debit +, credit −) as produced by
/// [`crate::ledger::PgLedger::year_kind_sums`], so the parts simply add up —
/// and [`JahresabschlussSums::settlement_ct`] is the total of **every** kind
/// booked in the year, not of an enumerated subset. The buckets below only
/// decide how the total is *presented*; a Buchungsart nobody thought of lands
/// in [`JahresabschlussSums::sonstige_sum`] and still moves the settlement.
///
/// That is deliberate. While the total was assembled from a hand-written list
/// of kinds, adding one meant remembering to add it here too, and forgetting
/// meant a settlement that quietly disagreed with the balance it settles — the
/// failure mode that pays a refund out by pain.001.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JahresabschlussSums {
    /// What was billed for the supply: `RECHNUNG` + `STORNO` + `KORREKTUR` +
    /// `GUTSCHRIFT`. § 40 Abs. 1 EnWG — the Jahresabrechnung reflects the
    /// actual billed amounts, corrections included. Verzugsschaden is **not**
    /// here: a Mahngebühr is not consumption and must not recalibrate an
    /// Abschlag.
    pub rechnung_sum: i64,
    /// The Abschlag pair: `ABSCHLAG` demands (debits, +) net of
    /// `ABSCHLAG_VERRECHNUNG` (credits, −). In a year that both raised twelve
    /// advances and settled them on a Jahresrechnung this nets to zero — the
    /// advances were demanded and then absorbed — and what remains is whatever
    /// was demanded but not yet billed for.
    pub abschlag_sum: i64,
    /// Cash: `ZAHLUNG` (credit) net of `BANKRUECKLAST` and `SEPA_STORNO`
    /// chargebacks (debits).
    pub zahlung_sum: i64,
    /// Verzugsschaden: `MAHNGEBUEHR` + `VERZUGSZINSEN`. Owed by the customer
    /// and part of the settlement, but never part of the consumption figure
    /// that resets the Abschlag.
    pub verzugsschaden_sum: i64,
    /// Everything else booked in the year — a prior `JAHRESABSCHLUSS`
    /// Erstattung, an `EEG_GUTSCHRIFT`, a Buchungsart added later. Present so
    /// that the buckets always re-sum to `settlement_ct`.
    pub sonstige_sum: i64,
    /// `> 0` Nachzahlung, `< 0` Erstattung, `0` ausgeglichen. The signed net of
    /// the year's whole Kontokorrent movement.
    pub settlement_ct: i64,
}

impl JahresabschlussSums {
    /// The kinds that make up [`Self::rechnung_sum`] — the supply billing that
    /// also recalibrates the Abschlag (§ 40 Abs. 1 EnWG).
    const BILLED: &'static [&'static str] = &["RECHNUNG", "STORNO", "KORREKTUR", "GUTSCHRIFT"];
    /// The kinds that make up [`Self::abschlag_sum`].
    const ADVANCE: &'static [&'static str] = &["ABSCHLAG", "ABSCHLAG_VERRECHNUNG"];
    /// The kinds that make up [`Self::zahlung_sum`].
    const CASH: &'static [&'static str] = &["ZAHLUNG", "BANKRUECKLAST", "SEPA_STORNO"];

    #[must_use]
    pub fn from_kind_sums(sums: &std::collections::HashMap<String, i64>) -> Self {
        let bucket = |kinds: &[&str]| -> i64 {
            kinds
                .iter()
                .map(|k| sums.get(*k).copied().unwrap_or(0))
                .sum()
        };
        let rechnung_sum = bucket(Self::BILLED);
        let abschlag_sum = bucket(Self::ADVANCE);
        let zahlung_sum = bucket(Self::CASH);
        let verzugsschaden_sum = bucket(crate::pg::VERZUGSSCHADEN_KINDS);
        // The settlement is the whole year, so the residue is derived rather
        // than enumerated: whatever the four named buckets did not claim.
        let settlement_ct: i64 = sums.values().sum();
        Self {
            rechnung_sum,
            abschlag_sum,
            zahlung_sum,
            verzugsschaden_sum,
            sonstige_sum: settlement_ct
                - rechnung_sum
                - abschlag_sum
                - zahlung_sum
                - verzugsschaden_sum,
            settlement_ct,
        }
    }
}

/// A refusal from [`settle_jahresabschluss`], with the status it answers.
///
/// The settlement is driven by two callers — an operator's POST and the annual
/// worker — so it cannot answer in `axum` terms. This is the thin thing that
/// lets it keep saying *what* went wrong: a missing account is a `404`, an
/// unbuildable refund a `422`, an unconfigured creditor IBAN a `500`, and the
/// worker logs each with the same distinction rather than collapsing them into
/// "settlement failed".
#[derive(Debug)]
pub struct SettleError(pub ApiError);

impl SettleError {
    /// Whether retrying later could succeed.
    ///
    /// A `5xx` is a database or a bank adapter having a bad moment; a `4xx` is
    /// this account's own state and will look the same tomorrow. The worker
    /// uses the distinction to decide between a warning and an error.
    #[must_use]
    pub fn is_transient(&self) -> bool {
        self.0.status().is_server_error()
    }
}

impl From<ApiError> for SettleError {
    fn from(e: ApiError) -> Self {
        Self(e)
    }
}

impl std::fmt::Display for SettleError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {:#}", self.0.status(), self.0)
    }
}

/// `POST /api/v1/jahresabschluss/{malo_id}` — the operator-driven settlement.
///
/// A thin shell over [`settle_jahresabschluss`], which the annual worker also
/// drives. One implementation, because a settlement an operator triggers and
/// one a schedule triggers must produce the same postings, the same refund and
/// the same event — and a second copy of two hundred lines of money handling is
/// how they stop doing that.
#[utoipa::path(
    post,
    path = "/api/v1/jahresabschluss/{malo_id}",
    tag = "accounts",
    params(
        ("malo_id" = String, Path, description = "11-digit Marktlokations-ID"),
        JahresabschlussQuery,
    ),
    responses(
        (status = 200, description = "Done", body = serde_json::Value),
        (status = 403, description = "Cedar `close-period` refused", body = ApiError),
    ),
)]
pub async fn post_jahresabschluss(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(ledger): Extension<Arc<crate::ledger::PgLedger>>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    Path(malo_id): Path<String>,
    Query(q): Query<JahresabschlussQuery>,
) -> impl IntoResponse {
    if let Err(e) = cedar.check(&claims.principal(), "close-period", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    match settle_jahresabschluss(&pool, &ledger, &cfg, &malo_id, &q).await {
        Ok(body) => Json(body).into_response(),
        Err(e) => e.0.into_response(),
    }
}

pub async fn settle_jahresabschluss(
    pool: &PgPool,
    ledger: &Arc<crate::ledger::PgLedger>,
    cfg: &Arc<AccountingdConfig>,
    malo_id: &str,
    q: &JahresabschlussQuery,
) -> Result<serde_json::Value, SettleError> {
    let lf_mp_id = q.lf_mp_id.as_deref().unwrap_or(&cfg.lf_mp_id);
    // The Abrechnungsjahr defaults to the current German calendar year.
    let year = q.year.unwrap_or_else(|| mako_fristen::heute().year());
    // It is also the settlement's idempotency key, stored as a `SMALLINT`. A
    // year outside that range has no representation there, and substituting one
    // would let two different years share a key — the second settlement reading
    // back the first one's amount as „already settled". Refused here, before the
    // dry run, so both paths answer for the same year.
    let billing_year_i16 = i16::try_from(year).map_err(|_| {
        SettleError(ApiError::unprocessable(format!(
            "year {year} is outside the range an Abrechnungsjahr can take"
        )))
    })?;
    let dry_run = q.dry_run.unwrap_or(false);

    // 1. Resolve account.
    let acct = match fetch_account(pool, malo_id, lf_mp_id, &cfg.tenant).await {
        Ok(Some(a)) => a,
        Ok(None) => {
            return Err(SettleError(ApiError::NotFound));
        }
        Err(e) => {
            return Err(SettleError(ApiError::internal(e)));
        }
    };

    // 2. Sum the year's movements by kind from the doubleentry ledger.
    // Values are signed Kontokorrent contributions (debit +, credit −).
    let sums = match ledger.year_kind_sums(lf_mp_id, malo_id, year).await {
        Ok(s) => s,
        Err(e) => {
            return Err(SettleError(ApiError::from(e)));
        }
    };
    let JahresabschlussSums {
        rechnung_sum,
        abschlag_sum,
        zahlung_sum,
        verzugsschaden_sum,
        sonstige_sum,
        settlement_ct,
    } = JahresabschlussSums::from_kind_sums(&sums);
    // New monthly Abschlag = actual annual billed ÷ 12 (§40 Abs. 1 EnWG).
    // Only update when there were actual Rechnungen this year; keep unchanged
    // for years with no billed amounts to avoid zeroing the Abschlag on empty years.
    // Mahngebühren and Verzugszinsen stay out of the base: § 40 Abs. 1 ties the
    // Abschlag to the expected *consumption*, and raising it because a customer
    // was dunned would make the next year's advances a second penalty.
    let new_abschlag_ct = if rechnung_sum.abs() > 0 {
        rechnung_sum.abs() / 12
    } else {
        acct.abschlag_ct
    };

    let action = if settlement_ct > 0 {
        "NACHZAHLUNG"
    } else if settlement_ct < 0 {
        "ERSTATTUNG"
    } else {
        "AUSGEGLICHEN"
    };

    if dry_run {
        return Ok(serde_json::json!({
            "malo_id": malo_id,
            "year": year,
            "rechnung_sum_ct": rechnung_sum,
            "abschlag_net_ct": abschlag_sum,
            "zahlung_net_ct": zahlung_sum,
            "verzugsschaden_ct": verzugsschaden_sum,
            "sonstige_ct": sonstige_sum,
            "settlement_ct": settlement_ct,
            "settlement_eur": format_ct_as_eur(settlement_ct),
            "new_monthly_abschlag_ct": new_abschlag_ct,
            "action": action,
            "dry_run": true,
            "committed": false,
        }));
    }

    // Idempotency: a Jahresabschluss for (tenant, malo, year) runs exactly once.
    // Re-invocation (retry, double-click, concurrent) returns the prior result
    // instead of writing a second settlement entry and re-recalibrating Abschlag.
    match jahresabschluss_already_settled(pool, &cfg.tenant, malo_id, billing_year_i16).await {
        Ok(Some(prior_ct)) => {
            return Ok(serde_json::json!({
                "malo_id": malo_id,
                "year": year,
                "settlement_ct": prior_ct,
                "settlement_eur": format_ct_as_eur(prior_ct),
                "committed": true,
                "already_settled": true,
            }));
        }
        Ok(None) => {}
        Err(e) => {
            return Err(SettleError(ApiError::internal(e)));
        }
    }

    let today = mako_fristen::heute();
    // Deterministic idempotency key — the ledger post is keyed by it, so a
    // redelivery replays as a no-op returning the original settlement entry.
    let ce_id = format!("jahresabschluss:{malo_id}:{year}");

    // 3. Realise the settlement.
    //
    // The year's Kontokorrent movement already equals `settlement_ct` — the
    // gross RECHNUNG debits, less the ABSCHLAG_VERRECHNUNG the settling invoice
    // booked, plus the advances demanded, less the cash received — so a
    // **Nachzahlung** needs NO ledger entry: it is the open receivable,
    // collected by the SEPA/dunning path. An **Erstattung** (customer overpaid) is realised here: we book a
    // debit that clears the credit balance to zero and pay the money out via
    // pain.001 — but only when the account carries an IBAN. Without one the
    // credit is carried forward and offset against the next Rechnung
    // (§40 EnWG "Verrechnung mit der nächsten Abrechnung").
    // The refund's clearing debit, staged in the transaction below with the run
    // it belongs to and booked after its commit.
    let mut refund_draft: Option<crate::ledger::PostEntry> = None;
    let mut refund_pain001: Option<String> = None;
    if settlement_ct < 0 {
        let refund_ct = -settlement_ct; // positive: amount owed to the customer
        match acct.iban.as_deref().filter(|i| !i.is_empty()) {
            Some(customer_iban) => {
                let Some(creditor_name) = cfg.creditor_name() else {
                    return Err(SettleError(creditor_name_fehlt()));
                };
                let creditor_iban = match cfg.creditor_iban.as_deref().filter(|s| !s.is_empty()) {
                    Some(i) => i,
                    None => {
                        return Err(SettleError(ApiError::internal(anyhow::anyhow!(
                            "Erstattung due but creditor_iban (payer account) not configured"
                        ))));
                    }
                };
                let e2e = format!("REFUND-{malo_id}-{year}");
                let customer_name = format!("Kunde {malo_id}");
                // `Cdtr/PstlAdr` — on a refund the customer is the creditor.
                let customer_address = acct.postal_address();
                let ct_schema =
                    match crate::sepa::resolve_pain001_schema(cfg.pain001_schema.as_deref()) {
                        Ok(s) => s,
                        Err(e) => {
                            return Err(SettleError(ApiError::internal(e)));
                        }
                    };
                // A refund leaves today: §40 EnWG gives no grace period for
                // paying back what the customer overpaid.
                match crate::sepa::build_pain_001(
                    &crate::sepa::DebtorIdentity {
                        iban: creditor_iban,
                        name: creditor_name,
                        address: Some(&cfg.creditor_address),
                    },
                    &[crate::sepa::CreditTransferItem {
                        iban: customer_iban,
                        name: &customer_name,
                        amount_ct: refund_ct,
                        end_to_end_ref: &e2e,
                        address: Some(&customer_address),
                    }],
                    today,
                    false,
                    ct_schema,
                ) {
                    Ok(xml) => refund_pain001 = Some(xml),
                    Err(e) => {
                        return Err(SettleError(ApiError::unprocessable(format!(
                            "refund pain.001 build failed: {e}"
                        ))));
                    }
                }
                // Clearing debit: zeroes the credit balance the refund pays out.
                let desc = format!("Erstattung Jahresabschluss {year} (Auszahlung an Kunde)");
                refund_draft = Some(crate::pg::draft(
                    malo_id,
                    lf_mp_id,
                    "JAHRESABSCHLUSS",
                    refund_ct,
                    &ce_id,
                    Some(&ce_id),
                    None,
                    today,
                    today,
                    Some(&desc),
                    None,
                ));
            }
            None => {
                tracing::info!(
                    malo_id,
                    refund_ct,
                    "accountingd: Erstattung carried forward — account has no IBAN for refund"
                );
            }
        }
    }

    // Steps 3–5 commit atomically: the refund's booking draft, the
    // Jahresabschluss idempotency row, the Abschlag update, and the refund
    // CloudEvent (persist-before-dispatch) all land in ONE transaction, so a
    // crash can never leave a run without its booking, or a booking without
    // its run.
    let mut tx = match pool.begin().await {
        Ok(t) => t,
        Err(e) => {
            return Err(SettleError(ApiError::internal(e)));
        }
    };
    let settlement_entry_id = match &refund_draft {
        Some(draft) => match crate::booking::stage(&mut tx, ledger, &cfg.tenant, draft).await {
            Ok(id) => Some(id),
            Err(e) => return Err(SettleError(e.to_api())),
        },
        None => None,
    };

    // Record the run so a re-call is a no-op (audit + idempotency guard).
    let run_id = match record_jahresabschluss(
        &mut *tx,
        &cfg.tenant,
        malo_id,
        billing_year_i16,
        rechnung_sum,
        // What the customer contributed against the year's billing: the advances
        // still standing plus the cash actually received, plus whatever else
        // moved. `annual_bill + sum_abschlage == zahlbetrag` then holds in the
        // persisted run by construction rather than by hoping the buckets were
        // exhaustive.
        settlement_ct - rechnung_sum,
        settlement_ct,
        settlement_entry_id,
        refund_pain001.as_deref(),
    )
    .await
    {
        Ok(Some(id)) => id,
        Ok(None) => {
            tx.rollback()
                .await
                .map_err(|e| SettleError(ApiError::internal(e)))?;
            let settled = crate::pg::jahresabschluss_already_settled(
                pool,
                &cfg.tenant,
                malo_id,
                billing_year_i16,
            )
            .await
            .map_err(|e| SettleError(ApiError::internal(e)))?
            .ok_or_else(|| {
                SettleError(ApiError::internal(anyhow::anyhow!(
                    "settlement disappeared after concurrent commit"
                )))
            })?;
            return Ok(serde_json::json!({
                "malo_id": malo_id, "year": year, "settlement_ct": settled,
                "settlement_eur": format_ct_as_eur(settled), "committed": true, "already_settled": true,
            }));
        }
        Err(e) => return Err(SettleError(ApiError::internal(e))),
    };

    // 4. Update monthly Abschlag (§40 Abs. 1 EnWG: Abschlag must match actual consumption).
    if new_abschlag_ct != acct.abschlag_ct
        && let Err(e) = update_account_tenanted(
            &mut *tx,
            malo_id,
            lf_mp_id,
            &cfg.tenant,
            None,
            UpdateAccountRequest {
                iban: None,
                mandatsref: None,
                abschlag_ct: Some(new_abschlag_ct),
                billing_day: None,
                address: Default::default(),
            },
        )
        .await
    {
        tracing::warn!(
            malo_id,
            new_abschlag_ct,
            error = %e,
            "accountingd: Jahresabschluss Abschlag update failed"
        );
        return Err(SettleError(ApiError::internal(e)));
    }

    // 5. Enqueue the refund CloudEvent for the ERP/bank (persist-before-dispatch);
    //    the outbox worker signs and delivers it after commit.
    if refund_pain001.is_some() && cfg.erp_webhook_url.is_some() {
        let refund_ct = -settlement_ct;
        let ce = mako_service::CloudEvent::typed(
            mako_service::source("accountingd", &cfg.tenant),
            malo_id,
            &crate::events::RefundDue {
                malo_id: malo_id.to_string(),
                year,
                refund_ct,
                document_path: format!("/api/v1/sepa/documents/pain001/{run_id}"),
            },
        )
        .map_err(ApiError::internal)?
        .with_id(format!("{ce_id}:refund"))
        .extension("correlationid", ce_id.clone());
        if let Err(e) = mako_service::outbox::enqueue(&mut tx, &ce).await {
            tracing::error!(malo_id, error = %e, "accountingd: outbox enqueue (erstattung) failed");
            return Err(SettleError(ApiError::internal(e)));
        }
    }

    // 6. Announce the settlement — **unconditionally**, on every outcome.
    //
    // The refund event above fires only when the year produced a refund *and*
    // an ERP webhook is configured, so a Nachzahlung, a balanced year, and
    // every deployment without a webhook announced nothing at all: anything
    // downstream of the annual cycle had to poll `jahresabschluss_runs` to
    // notice it had happened. This is the completion signal, in the same
    // transaction as the settlement it reports, keyed on (MaLo, year) so the
    // idempotent re-run drops at the outbox.
    let done = mako_service::CloudEvent::typed(
        mako_service::source("accountingd", &cfg.tenant),
        malo_id,
        &crate::events::YearClosed {
            malo_id: malo_id.to_string(),
            lf_mp_id: lf_mp_id.to_string(),
            year,
            action: action.to_string(),
            settlement_ct,
            settlement_eur: format_ct_as_eur(settlement_ct),
            rechnung_sum_ct: rechnung_sum,
            abschlag_net_ct: abschlag_sum,
            zahlung_net_ct: zahlung_sum,
            verzugsschaden_ct: verzugsschaden_sum,
            sonstige_ct: sonstige_sum,
            new_monthly_abschlag_ct: new_abschlag_ct,
            refund_issued: refund_pain001.is_some(),
        },
    )
    .map_err(ApiError::internal)?
    .with_id(ce_id.clone());
    if let Err(e) = mako_service::outbox::enqueue(&mut tx, &done).await {
        tracing::error!(malo_id, error = %e, "accountingd: outbox enqueue (jahresabschluss) failed");
        return Err(SettleError(ApiError::internal(e)));
    }

    if let Err(e) = tx.commit().await {
        return Err(SettleError(ApiError::internal(e)));
    }
    // Committed with the run; a failure here leaves the draft `offen` for the
    // recovery worker, never a run without its booking.
    if let Some(draft) = &refund_draft
        && let Err(e) = crate::booking::book(ledger, pool, &cfg.tenant, &draft.idempotency).await
    {
        tracing::warn!(malo_id, error = %e, "accountingd: Erstattung booking deferred to recovery");
    }

    Ok(serde_json::json!({
        "malo_id": malo_id,
        "year": year,
        "rechnung_sum_ct": rechnung_sum,
        "abschlag_net_ct": abschlag_sum,
        "zahlung_net_ct": zahlung_sum,
        "verzugsschaden_ct": verzugsschaden_sum,
        "sonstige_ct": sonstige_sum,
        "settlement_ct": settlement_ct,
        "settlement_eur": format_ct_as_eur(settlement_ct),
        "new_monthly_abschlag_ct": new_abschlag_ct,
        "action": action,
        "refund_issued": refund_pain001.is_some(),
        "dry_run": false,
        "committed": true,
        "ce_id": ce_id,
    }))
}

// ── Zahlungsinformation (BO4E typed payment info — IBAN + BIC + SEPA) ────────

/// Query param helper for Zahlungsinformation endpoints.
#[derive(Debug, serde::Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ZahlungsQuery {
    /// The own MP-ID the account is kept under — the Lieferant's for a
    /// customer, `[eeg] nb_mp_id` for an EEG plant; defaults to the
    /// configured `lf_mp_id`.
    pub mp_id: Option<String>,
}

/// `PUT /api/v1/accounts/{malo_id}/zahlungsinformation`
///
/// Store or replace the BO4E `Zahlungsinformation` COM for an account.
///
/// Body: `rubo4e::current::Zahlungsinformation` JSON (camelCase).
/// Accepts: `iban`, `bic`, `kontoinhaber`, `sepaReferenz`, `zahlungsart`.
///
/// Side effects:
/// - Validates IBAN via mod-97 before storing.
/// - Atomically syncs `accounts.iban` column from `typed.iban` so that
///   `import_payments` (CAMT.054) matching continues to work.
#[utoipa::path(
    put,
    path = "/api/v1/accounts/{malo_id}/zahlungsinformation",
    tag = "accounts",
    params(
        ("malo_id" = String, Path, description = "11-digit Marktlokations-ID"),
        ZahlungsQuery,
    ),
    request_body(content = serde_json::Value, description = "The BO4E `Zahlungsinformation` object (`Bo4e<…>`)"),
    responses(
        (status = 200, description = "Done", body = serde_json::Value),
        (status = 403, description = "Cedar `write-account` refused", body = ApiError),
        (status = 422, description = "A refusal naming the rule that decided", body = ApiError),
    ),
)]
pub async fn put_zahlungsinformation(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(iban_key): Extension<Option<[u8; 32]>>,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    Path(malo_id): Path<String>,
    Query(q): Query<ZahlungsQuery>,
    Json(typed): Json<Bo4e<rubo4e::current::Zahlungsinformation>>,
) -> impl IntoResponse {
    if let Err(e) = cedar.check(&claims.principal(), "write-account", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    if let Err(r) = typed.ensure_no_undefined_fields() {
        return bo4e_refusal(&r).into_response();
    }
    let mp_id = q.mp_id.as_deref().unwrap_or(&cfg.lf_mp_id).to_owned();

    // The BO4E gate ran while `Bo4e` deserialised the body. Its strict-enum
    // stage is what keeps `zahlungsart` — which drives the SEPA collection path
    // — from degrading to `Unknown` and being stored as a mandate instruction
    // nobody can act on.

    // Validate IBAN when present.
    if let Some(ref iban) = typed.iban
        && let Err(msg) = validate_iban(iban)
    {
        return ApiError::unprocessable(format!("invalid IBAN: {msg}")).into_response();
    }

    let canonical = match typed.canonical_json() {
        Ok(v) => v,
        Err(e) => return ApiError::internal(e).into_response(),
    };

    let iban_to_sync = typed.iban.clone();
    let bic_to_sync = typed.bic.clone();
    let hash = iban_to_sync
        .as_deref()
        .map(|iban| crate::ledger::iban_hash(iban_key.as_ref(), iban));
    let res = sqlx::query(
        "INSERT INTO accounts (malo_id, mp_id, tenant, zahlungsinformation, iban, iban_hash)
         VALUES ($1, $2, $3, $4, $5, $6)
         ON CONFLICT (malo_id, mp_id, tenant) DO UPDATE SET
             zahlungsinformation = EXCLUDED.zahlungsinformation,
             iban = COALESCE(EXCLUDED.iban, accounts.iban),
             iban_hash = COALESCE(EXCLUDED.iban_hash, accounts.iban_hash),
             updated_at = now()
         WHERE accounts.anonymized_at IS NULL",
    )
    .bind(&malo_id)
    .bind(mp_id)
    .bind(&cfg.tenant)
    .bind(&canonical)
    .bind(&iban_to_sync)
    .bind(hash)
    .execute(&pool)
    .await;

    match res {
        Ok(done) if done.rows_affected() == 0 => ApiError::conflict("account already anonymized")
            .with_code("account_anonymized")
            .into_response(),
        Ok(_) => (
            StatusCode::OK,
            Json(serde_json::json!({
                "malo_id": malo_id,
                "iban": iban_to_sync,
                "bic": bic_to_sync,
                "zahlungsinformation": canonical,
            })),
        )
            .into_response(),
        Err(e) => ApiError::internal(e).into_response(),
    }
}

/// `GET /api/v1/accounts/{malo_id}/zahlungsinformation`
///
/// Retrieve the stored `Zahlungsinformation` for an account.
/// Falls back to a minimal object from `accounts.iban` when no typed payload has
/// been PUT yet (backward-compatible with legacy IBAN-only mandates).
#[utoipa::path(
    get,
    path = "/api/v1/accounts/{malo_id}/zahlungsinformation",
    tag = "accounts",
    params(
        ("malo_id" = String, Path, description = "11-digit Marktlokations-ID"),
        ZahlungsQuery,
    ),
    responses(
        (status = 200, description = "Done", body = serde_json::Value),
        (status = 403, description = "Cedar `read-banking` refused", body = ApiError),
        (status = 404, description = "No account for that Marktlokation", body = ApiError),
    ),
)]
pub async fn get_zahlungsinformation(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    Path(malo_id): Path<String>,
    Query(q): Query<ZahlungsQuery>,
) -> impl IntoResponse {
    if let Err(e) = cedar.check(&claims.principal(), "read-banking", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    use rubo4e::current::Zahlungsinformation;
    let mp_id = q.mp_id.as_deref().unwrap_or(&cfg.lf_mp_id);
    let row = sqlx::query(
        "SELECT iban, zahlungsinformation FROM accounts \
         WHERE malo_id = $1 AND mp_id = $2 AND tenant = $3 LIMIT 1",
    )
    .bind(&malo_id)
    .bind(mp_id)
    .bind(&cfg.tenant)
    .fetch_optional(&pool)
    .await;

    match row {
        Ok(None) => account_not_found(&malo_id),
        Err(e) => ApiError::internal(e).into_response(),
        Ok(Some(row)) => {
            let typed_json: Option<serde_json::Value> =
                row.try_get("zahlungsinformation").ok().flatten();
            let iban: Option<String> = row.try_get("iban").ok().flatten();
            let payload = if let Some(json) = typed_json {
                json
            } else if let Some(ref iban_str) = iban {
                // Synthesise minimal Zahlungsinformation from legacy iban column.
                let z = Zahlungsinformation {
                    iban: Some(iban_str.clone()),
                    ..Default::default()
                };
                serde_json::to_value(&z).unwrap_or_default()
            } else {
                return ApiError::not_found(format!(
                    "account for MaLo {malo_id} carries no Zahlungsinformation"
                ))
                .into_response();
            };
            Json(payload).into_response()
        }
    }
}

#[cfg(test)]
mod iban_tests {
    use super::validate_iban;

    #[test]
    fn valid_de_iban() {
        assert!(validate_iban("DE89 3704 0044 0532 0130 00").is_ok());
        assert!(validate_iban("DE89370400440532013000").is_ok());
    }

    #[test]
    fn valid_gb_iban() {
        assert!(validate_iban("GB29 NWBK 6016 1331 9268 19").is_ok());
    }

    #[test]
    fn wrong_checksum() {
        assert!(validate_iban("DE89 3704 0044 0532 0130 01").is_err());
    }

    #[test]
    fn too_short() {
        assert!(validate_iban("DE89").is_err());
    }
}

// ── Open-item management ────────────────────────────────────────────────

/// `GET /api/v1/accounts/{malo_id}/open-items`
///
/// Returns all unpaid or partially-paid debit entries for this account,
/// computed via **FIFO clearing** of available credits against oldest debits.
///
/// ## What is an "open item"?
///
/// An open item (Offener Posten) is an individual RECHNUNG, STORNO, MAHNGEBUEHR,
/// or ABSCHLAG debit that has not been fully covered by ZAHLUNG/GUTSCHRIFT credits.
///
/// ## Why not just use `balance_ct`?
///
/// `balance_ct` tells you the total outstanding amount but not *which* invoices
/// are unpaid. Open-item management answers: "Invoice R2026-01 is unpaid;
/// Invoice R2025-12 is partially paid (€42 remaining)."
///
/// ## FIFO clearing
///
/// Payments are applied to the oldest debits first. This matches:
/// - Standard European utility billing practice (§252 HGB Vorsichtsprinzip)
/// - SAP FI-CA default (oldest-first clearing)
///
/// ## Response
///
/// ```json
/// [
///   { "id": "...", "entry_type": "RECHNUNG", "amount_ct": 15000,
///     "outstanding_ct": 7500, "reference_id": "R2026-01",
///     "booking_date": "2026-01-15", "description": "Kundenrechnung" }
/// ]
/// ```
#[utoipa::path(
    get,
    path = "/api/v1/accounts/{malo_id}/open-items",
    tag = "accounts",
    params(
        ("malo_id" = String, Path, description = "11-digit Marktlokations-ID"),
        KontoQuery,
    ),
    responses(
        (status = 200, description = "Done", body = serde_json::Value),
        (status = 403, description = "Cedar `read-account` refused", body = ApiError),
    ),
)]
pub async fn get_open_items(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(ledger): Extension<Arc<crate::ledger::PgLedger>>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    Path(malo_id): Path<String>,
    Query(q): Query<KontoQuery>,
) -> impl IntoResponse {
    if let Err(e) = cedar.check(&claims.principal(), "read-account", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    let mp_id = q.mp_id.as_deref().unwrap_or(&cfg.lf_mp_id);
    let account = match fetch_account(&pool, &malo_id, mp_id, &cfg.tenant).await {
        Ok(Some(a)) => a,
        Ok(None) => return account_not_found(&malo_id),
        Err(e) => return ApiError::internal(e).into_response(),
    };
    match crate::pg::list_open_items(&ledger, mp_id, &malo_id).await {
        Ok(items) => Json(serde_json::json!({
            "malo_id": malo_id,
            "balance_ct": account.balance_ct,
            "balance_eur": format_ct_as_eur(account.balance_ct),
            "open_item_count": items.len(),
            "open_items": items,
        }))
        .into_response(),
        Err(e) => ledger_failure(e).into_response(),
    }
}

// ── GDPR Art. 17 anonymization ─────────────────────────────────────────

#[derive(Debug, serde::Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AnonymizeRequest {
    /// Legal basis for erasure (e.g. `"GDPR Art. 17 - customer request #42"`).
    pub legal_basis: String,
}

/// `POST /api/v1/accounts/{malo_id}/anonymize`
///
/// Remove live payment details, customer links and addresses. The audit records
/// the authenticated operator. The ledger and payout evidence remain available.
#[utoipa::path(
    post,
    path = "/api/v1/accounts/{malo_id}/anonymize",
    tag = "accounts",
    params(
        ("malo_id" = String, Path, description = "11-digit Marktlokations-ID"),
        KontoQuery,
    ),
    request_body = AnonymizeRequest,
    responses(
        (status = 200, description = "Done", body = serde_json::Value),
        (status = 403, description = "Cedar `erase-pii` refused", body = ApiError),
        (status = 409, description = "Conflicts with the current state", body = ApiError),
        (status = 422, description = "A refusal naming the rule that decided", body = ApiError),
    ),
)]
pub async fn post_anonymize(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    Path(malo_id): Path<String>,
    Query(q): Query<KontoQuery>,
    Json(req): Json<AnonymizeRequest>,
) -> impl IntoResponse {
    if let Err(e) = cedar.check(&claims.principal(), "erase-pii", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    if req.legal_basis.trim().is_empty() {
        return ApiError::unprocessable("legal_basis is required for the audit trail")
            .into_response();
    }

    let mp_id = q.mp_id.as_deref().unwrap_or(&cfg.lf_mp_id);
    let account = match fetch_account(&pool, &malo_id, mp_id, &cfg.tenant).await {
        Ok(Some(a)) => a,
        Ok(None) => return account_not_found(&malo_id),
        Err(e) => return ApiError::internal(e).into_response(),
    };

    match crate::pg::anonymize_account(
        &pool,
        account.account_id,
        &cfg.tenant,
        claims.sub(),
        req.legal_basis.trim(),
    )
    .await
    {
        Ok(result) => (StatusCode::OK, Json(result)).into_response(),
        Err(e) if e.to_string().contains("already anonymized") => {
            ApiError::conflict("account already anonymized")
                .with_code("account_anonymized")
                .into_response()
        }
        Err(e) => ApiError::internal(e).into_response(),
    }
}

// ── Balance reconciliation ────────────────────────────────────────────────────

#[derive(Debug, serde::Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ReconcileQuery {
    /// The own MP-ID the account is kept under — the Lieferant's for a
    /// customer, `[eeg] nb_mp_id` for an EEG plant; defaults to the
    /// configured `lf_mp_id`.
    pub mp_id: Option<String>,
    /// When `true`, resets `balance_ct` to the recomputed value (safe, transactional).
    pub repair: Option<bool>,
}

/// `POST /api/v1/accounts/{malo_id}/reconcile`
///
/// Detect (and optionally repair) a `balance_ct` cache drift.
///
/// `balance_ct` is a denormalized cache maintained by the `write_entry` transaction.
/// A crash between `INSERT ledger_entries` and `UPDATE accounts SET balance_ct` could
/// leave the cache stale. This endpoint detects the drift and, with `?repair=true`,
/// atomically resets `balance_ct` to `SUM(ledger_entries.amount_ct)`.
///
/// ## Response
///
/// ```json
/// {
///   "is_consistent": true,
///   "cached_balance_ct": 5000,
///   "recomputed_balance_ct": 5000,
///   "drift_ct": 0
/// }
/// ```
///
/// A non-zero `drift_ct` indicates a bug and must be investigated before repair.
/// This endpoint is idempotent: running it multiple times with `repair=true` is safe.
#[utoipa::path(
    post,
    path = "/api/v1/accounts/{malo_id}/reconcile",
    tag = "accounts",
    params(
        ("malo_id" = String, Path, description = "11-digit Marktlokations-ID"),
        ReconcileQuery,
    ),
    responses(
        (status = 200, description = "Done", body = serde_json::Value),
        (status = 403, description = "Cedar `post-entry` refused", body = ApiError),
    ),
)]
pub async fn post_reconcile(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(ledger): Extension<Arc<crate::ledger::PgLedger>>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    Path(malo_id): Path<String>,
    Query(q): Query<ReconcileQuery>,
) -> impl IntoResponse {
    if let Err(e) = cedar.check(&claims.principal(), "post-entry", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    let mp_id = q.mp_id.as_deref().unwrap_or(&cfg.lf_mp_id);
    match fetch_account(&pool, &malo_id, mp_id, &cfg.tenant).await {
        Ok(Some(_)) => {}
        Ok(None) => return account_not_found(&malo_id),
        Err(error) => return ApiError::internal(error).into_response(),
    }
    let repair = q.repair.unwrap_or(false);
    match crate::pg::reconcile_balance(&ledger, &pool, &malo_id, mp_id, &cfg.tenant, repair).await {
        Ok(result) => Json(result).into_response(),
        Err(e) => ledger_failure(e).into_response(),
    }
}

// ── Festschreibung (period seals) + audit proofs — GoBD / § 146 AO / § 239 HGB ──

/// `POST /api/v1/periods/{period_id}/seal` — Festschreibung.
///
/// Seals every open calendar month through `period_id` (`YYYY-MM`), earliest
/// first, committing each month's closing balances to the log. After sealing,
/// a booking dated inside a sealed month is refused (`ledger.301`) and parks;
/// corrections book into a later open month (§ 146 Abs. 4 AO).
#[utoipa::path(
    post,
    path = "/api/v1/periods/{period_id}/seal",
    tag = "books",
    params(
        ("period_id" = String, Path, description = "The period, `YYYY-MM`"),
    ),
    responses(
        (status = 201, description = "Created", body = serde_json::Value),
        (status = 403, description = "Cedar `close-period` refused", body = ApiError),
    ),
)]
pub async fn post_seal_period(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    Extension(ledger): Extension<Arc<crate::ledger::PgLedger>>,
    Path(period_id): Path<String>,
) -> impl IntoResponse {
    if let Err(e) = cedar.check(&claims.principal(), "close-period", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    match ledger.seal_through(&period_id).await {
        Ok(sealed) => (
            StatusCode::CREATED,
            Json(serde_json::json!({
                "sealed_through": sealed.last().map(|s| s.end.to_string()),
                "count": sealed.len(),
                // Every month this call sealed, earliest first; empty when
                // `period_id` was sealed already.
                "sealed": sealed,
            })),
        )
            .into_response(),
        Err(e) => e.to_api().into_response(),
    }
}

/// `GET /api/v1/periods/seals` — the Festschreibung history and whether the
/// books verify.
///
/// `audit` replays the whole log and compares every derived table with it, so
/// `verified: true` says more than a seal chain could: no balance, clearing or
/// seal disagrees with the entries beneath it.
#[utoipa::path(
    get,
    path = "/api/v1/periods/seals",
    tag = "books",
    responses(
        (status = 200, description = "Done", body = serde_json::Value),
        (status = 403, description = "Cedar `read-books` refused", body = ApiError),
    ),
)]
pub async fn get_seals(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    Extension(ledger): Extension<Arc<crate::ledger::PgLedger>>,
) -> impl IntoResponse {
    if let Err(e) = cedar.check(&claims.principal(), "read-books", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    let seals = match ledger.seals().await {
        Ok(s) => s,
        Err(e) => return e.to_api().into_response(),
    };
    let audit = ledger.audit().await;
    Json(serde_json::json!({
        "count": seals.len(),
        "verified": audit.is_ok(),
        "audit_error": audit.as_ref().err().map(ToString::to_string),
        "log_size": audit.as_ref().ok().map(|a| a.size),
        // The watermark decides what may still be booked: every date at or
        // before it is sealed.
        "sealed_through": seals.last().map(|s| s.end.to_string()),
        "seals": seals,
    }))
    .into_response()
}

/// `GET /api/v1/entries/{entry_id}/proof` — a Merkle inclusion proof that the
/// entry is in the log, with the head it verifies against (RFC 6962).
#[utoipa::path(
    get,
    path = "/api/v1/entries/{entry_id}/proof",
    tag = "books",
    params(
        ("entry_id" = String, Path, description = "The ledger entry"),
    ),
    responses(
        (status = 200, description = "Done", body = serde_json::Value),
        (status = 403, description = "Cedar `read-books` refused", body = ApiError),
        (status = 400, description = "A malformed parameter", body = ApiError),
        (status = 404, description = "No such entry", body = ApiError),
    ),
)]
pub async fn get_entry_proof(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    Extension(ledger): Extension<Arc<crate::ledger::PgLedger>>,
    Path(entry_id): Path<String>,
) -> impl IntoResponse {
    if let Err(e) = cedar.check(&claims.principal(), "read-books", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    let Ok(uuid) = Uuid::parse_str(&entry_id) else {
        return ApiError::bad_request("invalid entry_id").into_response();
    };
    match ledger.prove_entry(crate::ledger::entry_id(uuid)).await {
        Ok((leaf, proof, head)) => {
            // Against the whole head, never the bare root: a proof is only
            // meaningful for a stated tree size.
            let verified = proof.verify(&leaf, &head).is_ok();
            Json(serde_json::json!({
                "entry_id": entry_id,
                "leaf_hash": leaf.to_string(),
                "tree_size": head.size,
                "tree_root": head.root.to_string(),
                "verified": verified,
                "proof": serde_json::to_value(&proof).unwrap_or(serde_json::Value::Null),
            }))
            .into_response()
        }
        Err(crate::ledger::LedgerError::NotFound(_)) => ApiError::NotFound.into_response(),
        Err(e) => e.to_api().into_response(),
    }
}

/// Query for `GET /api/v1/periods/{period_id}/balance-proof`.
#[derive(Debug, serde::Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct BalanceProofQuery {
    /// Marktlokation whose Kontokorrent balance is being proven.
    pub malo_id: String,
    /// The own MP-ID the Kontokorrent is kept under — the Lieferant's for a
    /// customer, `[eeg] nb_mp_id` for an EEG plant.
    pub mp_id: String,
}

/// `GET /api/v1/periods/{period_id}/balance-proof` — proves what one customer's
/// account closed a sealed month at.
///
/// The Betriebsprüfung question (§ 147 AO / GoBD) is not "is this booking in the
/// books" but "what did this customer owe at the balance-sheet date". A figure
/// read out of a table is not evidence for that; this returns the seal's
/// inclusion proof and the account's leaf in the sealed balance tree, verified
/// against the head before it is published.
#[utoipa::path(
    get,
    path = "/api/v1/periods/{period_id}/balance-proof",
    tag = "books",
    params(
        ("period_id" = String, Path, description = "The period, `YYYY-MM`"),
        BalanceProofQuery,
    ),
    responses(
        (status = 200, description = "Done", body = serde_json::Value),
        (status = 403, description = "Cedar `read-books` refused", body = ApiError),
        (status = 404, description = "No such period", body = ApiError),
    ),
)]
pub async fn get_period_balance_proof(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    Extension(ledger): Extension<Arc<crate::ledger::PgLedger>>,
    Path(period_id): Path<String>,
    Query(q): Query<BalanceProofQuery>,
) -> impl IntoResponse {
    if let Err(e) = cedar.check(&claims.principal(), "read-books", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    let (proof, head) = match ledger
        .prove_period_balance(&period_id, &q.mp_id, &q.malo_id)
        .await
    {
        Ok(p) => p,
        // The month is not sealed, or the account did not exist when it was:
        // the seal cannot speak about it, and no proof may be manufactured.
        Err(crate::ledger::LedgerError::NotFound(reason)) => {
            return ApiError::not_found(reason).into_response();
        }
        Err(e) => return e.to_api().into_response(),
    };
    // Verified here before it is published: handing out a proof that does not
    // check is worse than returning nothing, because it looks like evidence.
    let proven = match proof.verify(&head) {
        Ok(p) => p,
        Err(e) => {
            return ApiError::internal(anyhow::anyhow!(
                "constructed balance proof does not verify: {e}"
            ))
            .into_response();
        }
    };
    let ct = |a: crate::ledger::Eur| i64::try_from(a.to_minor()).unwrap_or(0);
    Json(serde_json::json!({
        "period": period_id,
        "malo_id": q.malo_id,
        "mp_id": q.mp_id,
        "account": proven.account.to_string(),
        "start": proven.start.to_string(),
        "end": proven.end.to_string(),
        "debits_ct": ct(proven.balance.debit()),
        "credits_ct": ct(proven.balance.credit()),
        // Positive = the customer owes, negative = the customer is owed.
        "balance_ct": ct(proven.balance.net()),
        "verified": true,
        "tree_size": head.size,
        "tree_root": head.root.to_string(),
        // The whole proof, verbatim: a recipient deserialises it into a
        // `doubleentry::log::SealedBalanceProof` and verifies it against the
        // head themselves. The fields above are for reading; this is the evidence.
        "proof": serde_json::to_value(&proof).unwrap_or(serde_json::Value::Null),
    }))
    .into_response()
}

/// Query for `GET /api/v1/entries/consistency-proof`.
#[derive(Debug, serde::Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ConsistencyQuery {
    /// The tree size the auditor archived on an earlier visit.
    pub since: u64,
}

/// `GET /api/v1/entries/consistency-proof?since=N` — proves the log has only
/// been appended to since it held `N` records.
///
/// An inclusion proof on its own says the ledger is internally consistent *now*,
/// which a rebuilt ledger would satisfy just as well. This is the half that makes
/// the log append-only in the eyes of someone who was here before: they check it
/// against the head they archived and the head returned here.
#[utoipa::path(
    get,
    path = "/api/v1/entries/consistency-proof",
    tag = "books",
    params(
        ConsistencyQuery,
    ),
    responses(
        (status = 200, description = "Done", body = serde_json::Value),
        (status = 403, description = "Cedar `read-books` refused", body = ApiError),
        (status = 400, description = "A malformed parameter", body = ApiError),
    ),
)]
pub async fn get_consistency_proof(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    Extension(ledger): Extension<Arc<crate::ledger::PgLedger>>,
    Query(q): Query<ConsistencyQuery>,
) -> impl IntoResponse {
    if let Err(e) = cedar.check(&claims.principal(), "read-books", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    // `since=0` is refused: every log extends the empty tree, so a proof from
    // it verifies against any root of the right size — `verified: true` from a
    // check that examined nothing.
    if q.since == 0 {
        return ApiError::bad_request("since must be at least 1").into_response();
    }
    match ledger.prove_append_only(q.since).await {
        Ok((proof, then, now)) => Json(serde_json::json!({
            "archived_size": then.size,
            "archived_root": then.root.to_string(),
            "current_size": now.size,
            "current_root": now.root.to_string(),
            "verified": proof.verify(&then, &now).is_ok(),
            "proof": serde_json::to_value(&proof).unwrap_or(serde_json::Value::Null),
        }))
        .into_response(),
        Err(e @ crate::ledger::LedgerError::Refused { .. }) => {
            ApiError::bad_request(e.to_string()).into_response()
        }
        Err(e) => e.to_api().into_response(),
    }
}

// ── Trial balance + open-item clearing (Zahlungszuordnung) ────────────────────

/// `GET /api/v1/trial-balance` — Summen- und Saldenliste (§ 238 HGB): gross debit
/// and credit turnover and the balance per GL account. Debits must equal credits.
#[utoipa::path(
    get,
    path = "/api/v1/trial-balance",
    tag = "books",
    responses(
        (status = 200, description = "Done", body = serde_json::Value),
        (status = 403, description = "Cedar `read-books` refused", body = ApiError),
        (status = 422, description = "A refusal naming the rule that decided", body = ApiError),
    ),
)]
pub async fn get_trial_balance(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    Extension(ledger): Extension<Arc<crate::ledger::PgLedger>>,
) -> impl IntoResponse {
    if let Err(e) = cedar.check(&claims.principal(), "read-books", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    match ledger.trial_balance().await {
        Ok(lines) => {
            let total_debits: i64 = lines.iter().map(|l| l.debits_ct).sum();
            let total_credits: i64 = lines.iter().map(|l| l.credits_ct).sum();
            Json(serde_json::json!({
                "lines": lines,
                "total_debits_ct": total_debits,
                "total_credits_ct": total_credits,
                "balanced": total_debits == total_credits,
            }))
            .into_response()
        }
        Err(e) => ApiError::from(e).into_response(),
    }
}

/// `POST /api/v1/accounts/{malo_id}/clear` — record a FIFO **Zahlungszuordnung**
/// (open credits matched against the oldest open debits). Idempotent: matches
/// nothing when everything is already assigned.
#[utoipa::path(
    post,
    path = "/api/v1/accounts/{malo_id}/clear",
    tag = "accounts",
    params(
        ("malo_id" = String, Path, description = "11-digit Marktlokations-ID"),
        KontoQuery,
    ),
    responses(
        (status = 200, description = "Done", body = serde_json::Value),
        (status = 403, description = "Cedar `post-entry` refused", body = ApiError),
        (status = 422, description = "A refusal naming the rule that decided", body = ApiError),
    ),
)]
pub async fn post_clear(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(ledger): Extension<Arc<crate::ledger::PgLedger>>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    Path(malo_id): Path<String>,
    Query(q): Query<KontoQuery>,
) -> impl IntoResponse {
    if let Err(e) = cedar.check(&claims.principal(), "post-entry", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    let mp_id = q.mp_id.as_deref().unwrap_or(&cfg.lf_mp_id);
    match fetch_account(&pool, &malo_id, mp_id, &cfg.tenant).await {
        Ok(Some(_)) => {}
        Ok(None) => return account_not_found(&malo_id),
        Err(error) => return ApiError::internal(error).into_response(),
    }
    let today = mako_fristen::heute();
    match ledger.apply_fifo_clearing(mp_id, &malo_id, today).await {
        Ok(positions) => Json(serde_json::json!({
            "cleared": !positions.is_empty(),
            // Each matched (debit, credit) pair is one clearing, named by its
            // log position — what `POST /clearings/{position}/reset` takes.
            "clearings": positions,
        }))
        .into_response(),
        Err(e) => ApiError::from(e).into_response(),
    }
}

/// `POST /api/v1/clearings/{position}/reset` — release one Zahlungszuordnung; the
/// applied amount returns to both postings' residuals (the clearing record stays).
#[utoipa::path(
    post,
    path = "/api/v1/clearings/{position}/reset",
    tag = "books",
    params(
        ("position" = u64, Path, description = "The clearing's log position"),
    ),
    responses(
        (status = 200, description = "Done", body = serde_json::Value),
        (status = 403, description = "Cedar `post-entry` refused", body = ApiError),
        (status = 422, description = "A refusal naming the rule that decided", body = ApiError),
    ),
)]
pub async fn post_reset_clearing(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    Extension(ledger): Extension<Arc<crate::ledger::PgLedger>>,
    Path(position): Path<u64>,
) -> impl IntoResponse {
    if let Err(e) = cedar.check(&claims.principal(), "post-entry", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    let today = mako_fristen::heute();
    match ledger.reset_clearing(position, today).await {
        Ok(()) => Json(serde_json::json!({ "reset": true })).into_response(),
        Err(e) => refusal(e).into_response(),
    }
}

// ── Parked bookings — drafts the ledger refused for good ─────────────────────

/// Body of `POST /api/v1/bookings/{key}/rebook`.
#[derive(Debug, serde::Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RebookRequest {
    /// The date to book on (ISO 8601) — an open month; the parked list names
    /// the first one as `vorschlag_datum`.
    pub buchungsdatum: String,
}

/// Body of `POST /api/v1/bookings/{key}/discard`.
#[derive(Debug, serde::Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct DiscardRequest {
    /// Why the booking is dropped — kept with the draft for the audit trail.
    pub grund: String,
}

/// `POST /api/v1/bookings/{key}/rebook` — book a parked draft on an open date.
///
/// The successor draft and the retirement of the parked one commit together;
/// the successor is then booked, and answers as the ledger does.
#[utoipa::path(
    post,
    path = "/api/v1/bookings/{key}/rebook",
    tag = "books",
    params(
        ("key" = String, Path, description = "The parked booking's key"),
    ),
    request_body = RebookRequest,
    responses(
        (status = 201, description = "Created", body = serde_json::Value),
        (status = 403, description = "Cedar `post-entry` refused", body = ApiError),
        (status = 400, description = "A malformed parameter", body = ApiError),
        (status = 409, description = "Conflicts with the current state", body = ApiError),
    ),
)]
pub async fn post_rebook(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    Extension(pool): Extension<PgPool>,
    Extension(ledger): Extension<Arc<crate::ledger::PgLedger>>,
    Path(key): Path<String>,
    Json(req): Json<RebookRequest>,
) -> impl IntoResponse {
    if let Err(e) = cedar.check(&claims.principal(), "post-entry", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    let Ok(on) = time::Date::parse(
        &req.buchungsdatum,
        &time::format_description::well_known::Iso8601::DATE,
    ) else {
        return ApiError::bad_request("buchungsdatum must be an ISO 8601 date").into_response();
    };
    match crate::booking::rebook(&ledger, &pool, &cfg.tenant, &key, on, claims.sub()).await {
        Ok(crate::booking::Booked::Gebucht { entry_id, .. }) => (
            StatusCode::CREATED,
            Json(serde_json::json!({ "gebucht": true, "entry_id": entry_id })),
        )
            .into_response(),
        Ok(_) => ApiError::conflict("the rebooking is parked again").into_response(),
        Err(e) => e.to_api().into_response(),
    }
}

/// `POST /api/v1/bookings/{key}/discard` — drop a parked draft with a reason.
#[utoipa::path(
    post,
    path = "/api/v1/bookings/{key}/discard",
    tag = "books",
    params(
        ("key" = String, Path, description = "The parked booking's key"),
    ),
    request_body = DiscardRequest,
    responses(
        (status = 200, description = "Done", body = serde_json::Value),
        (status = 403, description = "Cedar `post-entry` refused", body = ApiError),
    ),
)]
pub async fn post_discard(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    Extension(pool): Extension<PgPool>,
    Path(key): Path<String>,
    Json(req): Json<DiscardRequest>,
) -> impl IntoResponse {
    if let Err(e) = cedar.check(&claims.principal(), "post-entry", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    match crate::booking::discard(&pool, &cfg.tenant, &key, &req.grund, claims.sub()).await {
        Ok(()) => Json(serde_json::json!({ "verworfen": true })).into_response(),
        Err(e) => e.to_api().into_response(),
    }
}

// ── §25 EEG 2023 — SEPA Credit Transfer payout pipeline ──────────────────────
//
// When `de.mako.eeg.verguetung.berechnet` is ingested by the webhook handler
// (`ingest_eeg_beleg`, rules in `crate::eeg_auszahlung`):
//  1. the receipt is recorded in its chain (`eeg_belege`) and the ledger books
//     what it changes the chain by (`EEG_GUTSCHRIFT`);
//  2. if cfg.eeg.payout_mode == crate::config::EegPayoutMode::Automatic = true: the chain's outstanding difference is
//     ordered as a pain.001 in eeg_payout_orders, and optionally submitted to
//     the bank adapter.
//
// Operators can also pay a billing month via POST /api/v1/eeg/payouts/run,
// list payout orders and Rückforderungen, and process pain.002 status reports.
//
// Regulatory basis:
// - §25 Abs. 1 EEG 2023: Vergütung credited "unverzüglich nach Ende des Monats"
// - EU Regulation 2024/886: SCT Inst mandatory for all PSPs from Oct 2025
// - ISO 20022 pain.001.001.09 (SCT Inst) / pain.001.003.03 (SCT CORE)

/// `GET /api/v1/eeg/payouts` — the EEG payout orders, newest first
/// (`crate::reads::eeg_payouts`, shared with MCP `list_eeg_payouts`).
///
/// `?status=PDNG` finds orders awaiting pain.002 confirmation, `?status=RJCT`
/// the rejected ones (EPC reason codes), `?tr_id=` one plant's orders.
#[utoipa::path(
    get,
    path = "/api/v1/eeg/payouts",
    tag = "eeg",
    params(crate::reads::EegPayoutQuery),
    extensions(("x-mcp" = json!({"tool":"list_eeg_payouts","level":"read","manual":true}))),
    responses(
        (status = 200, description = "The payout orders", body = crate::reads::EegAuszahlungen),
        (status = 403, description = "Cedar `read-eeg-payouts` refused", body = ApiError),
    ),
)]
pub async fn get_eeg_payouts(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    Query(q): Query<crate::reads::EegPayoutQuery>,
) -> Result<Json<crate::reads::EegAuszahlungen>, ApiError> {
    if let Err(e) = cedar.check(&claims.principal(), "read-eeg-payouts", &cfg.tenant) {
        return Err(ApiError::forbidden(e.to_string()));
    }
    crate::reads::eeg_payouts(&pool, &cfg.tenant, &q)
        .await
        .map(Json)
}

/// `GET /api/v1/eeg/payouts/{payout_id}` — get a single payout order with pain.001 XML.
#[utoipa::path(
    get,
    path = "/api/v1/eeg/payouts/{payout_id}",
    tag = "eeg",
    params(
        ("payout_id" = uuid::Uuid, Path, description = "The payout order"),
    ),
    responses(
        (status = 200, description = "Done", body = serde_json::Value),
        (status = 403, description = "Cedar `read-eeg-payouts` refused", body = ApiError),
        (status = 404, description = "No such payout order", body = ApiError),
    ),
)]
pub async fn get_eeg_payout(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    Path(payout_id): Path<uuid::Uuid>,
) -> impl IntoResponse {
    if let Err(e) = cedar.check(&claims.principal(), "read-eeg-payouts", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    use sqlx::Row;
    let row =
        match sqlx::query("SELECT * FROM eeg_payout_orders WHERE payout_id = $1 AND tenant = $2")
            .bind(payout_id)
            .bind(&cfg.tenant)
            .fetch_optional(&pool)
            .await
        {
            Ok(Some(r)) => r,
            Ok(None) => return ApiError::NotFound.into_response(),
            Err(e) => return ApiError::internal(e).into_response(),
        };

    let submitted_at: Option<time::OffsetDateTime> = row.try_get("submitted_at").unwrap_or(None);
    let settled_at: Option<time::OffsetDateTime> = row.try_get("settled_at").unwrap_or(None);
    let created_at: time::OffsetDateTime = row.get("created_at");

    Json(serde_json::json!({
        "payout_id":     row.get::<uuid::Uuid, _>("payout_id").to_string(),
        "malo_id":       row.get::<String, _>("malo_id"),
        "tr_id":         row.try_get::<String, _>("tr_id").ok(),
        "billing_year":  row.get::<i16, _>("billing_year"),
        "billing_month": row.get::<i16, _>("billing_month"),
        "amount_ct":     row.get::<i64, _>("amount_ct"),
        "creditor_iban": row.get::<String, _>("creditor_iban"),
        "creditor_name": row.get::<String, _>("creditor_name"),
        "payment_type":  row.get::<String, _>("payment_type"),
        "end_to_end_ref": row.get::<String, _>("end_to_end_ref"),
        "pain001_xml":   row.try_get::<String, _>("pain001_xml").ok(),
        "pain002_status": row.try_get::<String, _>("pain002_status").ok(),
        "pain002_reason": row.try_get::<String, _>("pain002_reason").ok(),
        "submitted_at":  submitted_at.map(|t| t.to_string()),
        "settled_at":    settled_at.map(|t| t.to_string()),
        "source_ce_id":  row.try_get::<String, _>("source_ce_id").ok(),
        "created_at":    created_at.to_string(),
    }))
    .into_response()
}

// ── EnFG Belastungsausgleich — the payments made (§ 13 Abs. 1 EnFG) ──────────

/// Query for `GET /api/v1/eeg/enfg-zahlungen`.
#[derive(Debug, serde::Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(deny_unknown_fields)]
pub struct EnfgZahlungenQuery {
    pub year: i16,
    pub month: i16,
}

/// `GET /api/v1/eeg/enfg-zahlungen?year=&month=` — the EEG/KWKG payments made
/// for one billing month: payouts the bank settled (`ACSC`) and Aufrechnungen
/// (§ 13 Abs. 1 Satz 2 EnFG), and nothing that is merely owed. `einsd` builds
/// its EnFG ledger from this.
#[utoipa::path(
    get,
    path = "/api/v1/eeg/enfg-zahlungen",
    tag = "eeg",
    params(
        EnfgZahlungenQuery,
    ),
    responses(
        (status = 200, description = "Done", body = serde_json::Value),
        (status = 403, description = "Cedar `read-enfg` refused", body = ApiError),
        (status = 422, description = "A refusal naming the rule that decided", body = ApiError),
    ),
)]
pub async fn get_enfg_zahlungen(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    Query(q): Query<EnfgZahlungenQuery>,
) -> impl IntoResponse {
    if let Err(e) = cedar.check(&claims.principal(), "read-enfg", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    if !(1..=12).contains(&q.month) {
        return ApiError::unprocessable("month must be 1–12").into_response();
    }
    match crate::enfg::zahlungen_im_monat(&pool, &cfg.tenant, q.year, q.month).await {
        Ok(zahlungen) => Json(serde_json::json!({
            "billing_year": q.year,
            "billing_month": q.month,
            "zahlungen": zahlungen,
        }))
        .into_response(),
        Err(e) => internal(e),
    }
}

/// `POST /api/v1/eeg/aufrechnungen` — record that a plant operator's EEG claim
/// was extinguished by Aufrechnung against the named Gegenforderung.
#[utoipa::path(
    post,
    path = "/api/v1/eeg/aufrechnungen",
    tag = "eeg",
    request_body = crate::enfg::AufrechnungRequest,
    responses(
        (status = 201, description = "Created", body = serde_json::Value),
        (status = 403, description = "Cedar `record-aufrechnung` refused", body = ApiError),
        (status = 409, description = "Conflicts with the current state", body = ApiError),
        (status = 422, description = "A refusal naming the rule that decided", body = ApiError),
    ),
)]
pub async fn post_eeg_aufrechnung(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    Json(req): Json<crate::enfg::AufrechnungRequest>,
) -> impl IntoResponse {
    if let Err(e) = cedar.check(&claims.principal(), "record-aufrechnung", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    match crate::enfg::record_aufrechnung(&pool, &cfg.tenant, &req, Some(claims.sub())).await {
        Ok(id) => (
            StatusCode::CREATED,
            Json(serde_json::json!({ "aufrechnung_id": id })),
        )
            .into_response(),
        Err(crate::enfg::AufrechnungFehler::Ungueltig(m)) => {
            ApiError::unprocessable(m).into_response()
        }
        Err(e @ crate::enfg::AufrechnungFehler::Doppelt) => {
            ApiError::conflict(e.to_string()).into_response()
        }
        Err(crate::enfg::AufrechnungFehler::Db(e)) => internal(e.into()),
    }
}

/// Request body for `POST /api/v1/eeg/payouts/run`.
#[derive(Debug, serde::Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RunEegPayoutsRequest {
    /// When `true`, force SCT Inst regardless of `[eeg].sepa_instant` config.
    /// When `false` or absent, use the config flag.
    pub instant_override: Option<bool>,
    /// Only pay this MaLo's chains (for a targeted re-run).
    pub malo_id: Option<String>,
    /// The **billing** year of the receipts to pay — the period they settle,
    /// not the day the run happens.
    pub billing_year: i16,
    /// The billing month, 1–12.
    pub billing_month: i16,
}

/// `POST /api/v1/eeg/payouts/run`
///
/// Order outstanding local feed-in payments for a billing month. Konto-owned chains are excluded.
#[utoipa::path(
    post,
    path = "/api/v1/eeg/payouts/run",
    tag = "eeg",
    request_body = RunEegPayoutsRequest,
    responses(
        (status = 200, description = "Done", body = serde_json::Value),
        (status = 409, description = "Konto owns EEG payouts", body = ApiError),
        (status = 403, description = "Cedar `run-payout` refused", body = ApiError),
        (status = 422, description = "A refusal naming the rule that decided", body = ApiError),
        (status = 503, description = "`eeg_debtor_not_configured` — `[eeg] debtor_iban` or `debtor_name` is not set", body = ApiError),
    ),
)]
pub async fn post_run_eeg_payouts(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    Json(req): Json<RunEegPayoutsRequest>,
) -> impl IntoResponse {
    if let Err(e) = cedar.check(&claims.principal(), "run-payout", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    if cfg.eeg.payout_mode == crate::config::EegPayoutMode::Konto {
        return ApiError::conflict("Konto owns EEG payouts for this deployment")
            .with_code("eeg_payout_owned_by_konto")
            .into_response();
    }
    if cfg.eeg.debtor_iban.is_none() || cfg.eeg.debtor_name().is_none() {
        return eeg_debtor_fehlt().into_response();
    }
    if !(1..=12).contains(&req.billing_month) {
        return ApiError::unprocessable("billing_month must be 1–12").into_response();
    }
    let use_instant = req.instant_override.unwrap_or(cfg.eeg.sepa_instant);

    let ketten = match crate::eeg_auszahlung::ketten_im_monat(
        &pool,
        &cfg.tenant,
        req.billing_year,
        req.billing_month,
        req.malo_id.as_deref(),
    )
    .await
    {
        Ok(k) => k,
        Err(e) => return ApiError::internal(e).into_response(),
    };

    let mut generated = 0usize;
    let mut skipped_no_iban = 0usize;
    let mut nothing_outstanding = 0usize;
    let mut errors = Vec::new();
    for k in &ketten {
        use crate::eeg_auszahlung::{AuszahlungFehler, Zahlung};
        match zahle_eeg_kette(
            &pool,
            &cfg,
            &k.tr_id,
            k.billing_year,
            k.billing_month,
            use_instant,
        )
        .await
        {
            Ok(Zahlung::Auftrag(_)) => generated += 1,
            Ok(Zahlung::OhneKonto { .. }) => skipped_no_iban += 1,
            Ok(Zahlung::NichtsOffen { .. } | Zahlung::KeinBeleg) => {
                nothing_outstanding += 1;
            }
            // A chain whose pain.001 cannot be built (an invalid creditor IBAN)
            // stays outstanding and is named; the run goes on with the rest.
            Err(e @ AuszahlungFehler::Pain001 { .. }) => errors.push(serde_json::json!({
                "tr_id": k.tr_id,
                "error": e.to_string(),
            })),
            Err(AuszahlungFehler::Konfiguration(m)) => {
                return ApiError::unprocessable(m).into_response();
            }
            Err(AuszahlungFehler::Db(e)) => return ApiError::internal(e).into_response(),
        }
    }

    Json(serde_json::json!({
        "billing_year":  req.billing_year,
        "billing_month": req.billing_month,
        "payment_type":  if use_instant { "SCT_INST" } else { "SCT_CORE" },
        "generated":     generated,
        "skipped_no_iban": skipped_no_iban,
        "nothing_outstanding": nothing_outstanding,
        "errors":        errors,
    }))
    .into_response()
}

/// `GET /api/v1/eeg/rueckforderungen` — every receipt chain whose plant
/// operator owes money back: a correction lowered the period below what was
/// already paid or ordered for it, less what the operator paid back
/// (`POST /api/v1/eeg/rueckzahlungen`). `rueckforderung_ct` is the difference.
///
/// The only place such a claim is served: an EEG plant account is never an
/// Offener Posten and never dunned. Held to `read-enfg` — the claim is the
/// Netzbetreiber's, like the payout it reverses.
#[utoipa::path(
    get,
    path = "/api/v1/eeg/rueckforderungen",
    tag = "eeg",
    responses(
        (status = 200, description = "Done", body = serde_json::Value),
        (status = 403, description = "Cedar `read-enfg` refused", body = ApiError),
    ),
)]
pub async fn get_eeg_rueckforderungen(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
) -> impl IntoResponse {
    if let Err(e) = cedar.check(&claims.principal(), "read-enfg", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    match crate::eeg_auszahlung::rueckforderungen(&pool, &cfg.tenant).await {
        Ok(ketten) => {
            let rows: Vec<serde_json::Value> = ketten
                .iter()
                .map(|k| {
                    serde_json::json!({
                        "tr_id": k.tr_id,
                        "malo_id": k.malo_id,
                        "billing_year": k.billing_year,
                        "billing_month": k.billing_month,
                        "receipt_id": k.receipt_id,
                        "anspruch_ct": k.anspruch_ct,
                        "geleistet_ct": k.geleistet_ct,
                        "rueckforderung_ct": k.ausgleich().rueckforderung_ct,
                    })
                })
                .collect();
            Json(serde_json::json!({ "rueckforderungen": rows })).into_response()
        }
        Err(e) => ApiError::internal(e).into_response(),
    }
}

/// `POST /api/v1/eeg/rueckzahlungen` — record what a plant operator paid back
/// of an overpaid receipt chain (`GET /api/v1/eeg/rueckforderungen`).
///
/// The repayment is booked `EEG_RUECKZAHLUNG` on the plant's Kontokorrent and
/// counted against the chain, so a repaid chain leaves the Rückforderungen.
/// More than the chain owes back is `422`, a chain owing nothing `422`, a
/// second repayment of the chain on the same day `409`.
#[utoipa::path(
    post,
    path = "/api/v1/eeg/rueckzahlungen",
    tag = "eeg",
    request_body = crate::eeg_auszahlung::RueckzahlungRequest,
    responses(
        (status = 201, description = "Created", body = serde_json::Value),
        (status = 403, description = "Cedar `record-rueckzahlung` refused", body = ApiError),
        (status = 409, description = "Conflicts with the current state", body = ApiError),
        (status = 422, description = "A refusal naming the rule that decided", body = ApiError),
    ),
)]
pub async fn post_eeg_rueckzahlung(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(ledger): Extension<Arc<crate::ledger::PgLedger>>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    Json(req): Json<crate::eeg_auszahlung::RueckzahlungRequest>,
) -> impl IntoResponse {
    use crate::eeg_auszahlung::RueckzahlungFehler;
    if let Err(e) = cedar.check(&claims.principal(), "record-rueckzahlung", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    let erfasst = async {
        let mut tx = pool.begin().await.map_err(anyhow::Error::from)?;
        let r = crate::eeg_auszahlung::erfasse_rueckzahlung(
            &mut tx,
            &ledger,
            &cfg.tenant,
            &req,
            Some(claims.sub()),
            mako_fristen::heute(),
        )
        .await?;
        tx.commit().await.map_err(anyhow::Error::from)?;
        Ok::<_, RueckzahlungFehler>(r)
    }
    .await;
    let r = match erfasst {
        Ok(r) => r,
        Err(e @ (RueckzahlungFehler::Ungueltig(_) | RueckzahlungFehler::NichtsZurueck { .. })) => {
            return ApiError::unprocessable(e.to_string()).into_response();
        }
        Err(e @ RueckzahlungFehler::Doppelt) => {
            return ApiError::conflict(e.to_string()).into_response();
        }
        Err(RueckzahlungFehler::Technisch(e)) => return ledger_failure(e).into_response(),
    };
    // Committed with the repayment; a failure here leaves the draft `offen`
    // for the recovery worker.
    if let Err(e) = crate::booking::book(&ledger, &pool, &cfg.tenant, &r.buchung).await {
        tracing::warn!(key = %r.buchung, error = %e, "accountingd: EEG Rückzahlung booking deferred to recovery");
    }
    (
        StatusCode::CREATED,
        Json(serde_json::json!({
            "rueckzahlung_id": r.rueckzahlung_id,
            "verbleibend_ct": r.verbleibend_ct,
        })),
    )
        .into_response()
}

/// Request body for `PUT /api/v1/eeg/payouts/{payout_id}/status`
///
/// Process a pain.002 Payment Status Report from the bank.
/// Updates the `pain002_status` and `settled_at` / `pain002_reason` columns.
///
/// EPC reason codes (ISO 20022):
/// - `AC01` — incorrect account number (IBAN)
/// - `AM04` — insufficient funds
/// - `AC06` — account blocked
/// - `MD01` — no mandate (direct debit only — not applicable here)
/// - `RJCT` + empty reason — generic rejection
#[derive(Debug, serde::Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct Pain002StatusUpdate {
    /// `ACCP` | `ACSC` | `RJCT` | `CANC`
    pub status: String,
    /// EPC/ISO 20022 reason code (e.g. `"AC01"`). Absent for ACCP.
    pub reason_code: Option<String>,
}

/// `PUT /api/v1/eeg/payouts/{payout_id}/status`
///
/// Record a pain.002 status report for a payout order.
/// `ACCP` / `ACSC` → sets `settled_at = now()`; `ACSC` — the funds moved — also
/// books the payment on the plant's Kontokorrent (`EEG_AUSZAHLUNG`), once.
/// `RJCT` / `CANC` → sets `pain002_reason` for audit; emits
/// `de.mako.accounting.eeg.payout.rejected` CloudEvent if ERP webhook is configured.
/// A settled order stays settled: a later status is `409` — money returned
/// after settlement arrives as a camt return, not as a pain.002.
#[utoipa::path(
    put,
    path = "/api/v1/eeg/payouts/{payout_id}/status",
    tag = "eeg",
    params(
        ("payout_id" = uuid::Uuid, Path, description = "The payout order"),
    ),
    request_body = Pain002StatusUpdate,
    responses(
        (status = 204, description = "Done"),
        (status = 403, description = "Cedar `run-payout` refused", body = ApiError),
        (status = 404, description = "No such payout order", body = ApiError),
        (status = 409, description = "Conflicts with the current state", body = ApiError),
        (status = 422, description = "A refusal naming the rule that decided", body = ApiError),
    ),
)]
pub async fn put_eeg_payout_status(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(ledger): Extension<Arc<crate::ledger::PgLedger>>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    Path(payout_id): Path<uuid::Uuid>,
    Json(req): Json<Pain002StatusUpdate>,
) -> impl IntoResponse {
    if let Err(e) = cedar.check(&claims.principal(), "run-payout", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    if !["ACCP", "ACSC", "RJCT", "CANC"].contains(&req.status.as_str()) {
        return ApiError::unprocessable("status must be ACCP, ACSC, RJCT, or CANC").into_response();
    }

    let settled_at: Option<time::OffsetDateTime> = if matches!(req.status.as_str(), "ACCP" | "ACSC")
    {
        Some(time::OffsetDateTime::now_utc())
    } else {
        None
    };

    // The status write, the RJCT/CANC CloudEvent and the ACSC booking draft
    // commit atomically: the CE is enqueued and the draft staged in the SAME
    // transaction as the eeg_payout_orders update (persist-before-dispatch).
    let mut tx = match pool.begin().await {
        Ok(t) => t,
        Err(e) => return ApiError::internal(e).into_response(),
    };
    let vorher: Option<Option<String>> = match sqlx::query_scalar(
        "SELECT pain002_status FROM eeg_payout_orders
          WHERE payout_id = $1 AND tenant = $2 FOR UPDATE",
    )
    .bind(payout_id)
    .bind(&cfg.tenant)
    .fetch_optional(&mut *tx)
    .await
    {
        Ok(v) => v,
        Err(e) => return ApiError::internal(e).into_response(),
    };
    let Some(vorher) = vorher else {
        return ApiError::NotFound.into_response();
    };
    if vorher.as_deref() == Some("ACSC") {
        if req.status == "ACSC" {
            return StatusCode::NO_CONTENT.into_response();
        }
        return ApiError::conflict(format!(
            "payout {payout_id} is settled (ACSC); {} cannot undo a payment that was made",
            req.status
        ))
        .into_response();
    }

    let updated = match sqlx::query(
        r"UPDATE eeg_payout_orders
          SET pain002_status = $1,
              pain002_reason = $2,
              settled_at     = COALESCE($3, settled_at)
          WHERE payout_id = $4 AND tenant = $5
          RETURNING payout_id, malo_id, end_to_end_ref, amount_ct, payment_type",
    )
    .bind(&req.status)
    .bind(req.reason_code.as_deref())
    .bind(settled_at)
    .bind(payout_id)
    .bind(&cfg.tenant)
    .fetch_optional(&mut *tx)
    .await
    {
        Ok(Some(r)) => r,
        Ok(None) => return ApiError::NotFound.into_response(),
        Err(e) => return ApiError::internal(e).into_response(),
    };

    use sqlx::Row;
    let malo_id: String = updated.get("malo_id");
    let e2e_ref: String = updated.get("end_to_end_ref");
    let amount_ct: i64 = updated.get("amount_ct");
    let payment_type: String = updated.get("payment_type");

    let buchung = if req.status == "ACSC" {
        match crate::eeg_auszahlung::bestaetige_auszahlung(
            &mut tx,
            &ledger,
            &cfg.tenant,
            payout_id,
            mako_fristen::heute(),
        )
        .await
        {
            Ok(key) => Some(key),
            Err(e) => return ledger_failure(e).into_response(),
        }
    } else {
        None
    };

    // Enqueue CloudEvent for RJCT / CANC so ERP can alert the operator.
    if matches!(req.status.as_str(), "RJCT" | "CANC") && cfg.erp_webhook_url.is_some() {
        let ce = mako_service::CloudEvent::typed(
            mako_service::source("accountingd", &cfg.tenant),
            &malo_id,
            &crate::events::PayoutRejected {
                payout_id: payout_id.to_string(),
                malo_id: malo_id.clone(),
                end_to_end_ref: e2e_ref,
                amount_ct,
                payment_type,
                pain002_status: req.status,
                pain002_reason: req.reason_code,
                additional_info: None,
            },
        );
        let ce = match ce {
            Ok(event) => event,
            Err(error) => return ApiError::internal(error).into_response(),
        };
        if let Err(e) = mako_service::outbox::enqueue(&mut tx, &ce).await {
            tracing::error!(malo_id, error = %e, "accountingd: outbox enqueue (eeg_payout_rejected) failed");
            return ApiError::internal(e).into_response();
        }
    }

    if let Err(e) = tx.commit().await {
        return ApiError::internal(e).into_response();
    }
    // Committed with the status; a failure here leaves the draft `offen` for
    // the recovery worker.
    if let Some(key) = buchung
        && let Err(e) = crate::booking::book(&ledger, &pool, &cfg.tenant, &key).await
    {
        tracing::warn!(%payout_id, error = %e, "accountingd: EEG payout booking deferred to recovery");
    }

    StatusCode::NO_CONTENT.into_response()
}

// ── pain.002 Payment Status Report ingestion ─────────────────────────────────

/// `POST /api/v1/sepa/pain002` — ingest a **pain.002 XML** exactly as the bank
/// delivers it (Customer Payment Status Report).
///
/// One document answers a whole submission, so it is applied to whatever it
/// refers to, keyed by the reference the bank echoes back:
///
/// | The report is about | Matched on | Effect |
/// |---|---|---|
/// | a pain.001 EEG payout | `eeg_payout_orders.end_to_end_ref` | status, reason, `settled_at`, VoP outcome |
/// | a pain.008 collection | `sepa_collection_entries.end_to_end_id` | `SETTLED` / `REJECTED` + a rejection event |
///
/// ## A rejected collection is not a Bankrücklastschrift
///
/// `RJCT` on a direct debit means the collection **never happened**: no money
/// moved, so nothing is reversed. accountingd books a `ZAHLUNG` only when a camt
/// booking confirms the money arrived, so posting a compensating
/// `BANKRUECKLAST` here would credit a payment that was never received and then
/// debit it back. The receivable simply stays open, the entry is marked
/// `REJECTED`, and `de.mako.accounting.sepa.collection-rejected` tells the ERP the
/// mandate needs attention. A collection that settled and was *then* returned
/// arrives as a camt.054 R-transaction and is the other event.
///
/// ## Verification of Payee
///
/// VoP has been mandatory for euro credit transfers since 9 October 2025 and its
/// result arrives inside this same message. It is a **different axis** from
/// acceptance: `RCVC` says a payee name matched, which is not a statement about
/// whether the payment was taken. The outcome is stored in `vop_outcome` and
/// leaves `pain002_status` alone; anything other than a match emits
/// `de.mako.accounting.payee.verification-mismatch`, because whether to execute
/// after anything but a match is an operator's decision. The codes are the
/// Deutsche Kreditwirtschaft's pain.002 conventions (DFÜ-Abkommen Anlage 3
/// V3.9 Kap. 2.2.6); they report the check, not who is liable for executing.
#[utoipa::path(
    post,
    path = "/api/v1/sepa/pain002",
    tag = "sepa",
    request_body(content = String, content_type = "application/xml", description = "The pain.002 document exactly as the bank delivers it"),
    responses(
        (status = 200, description = "Done", body = serde_json::Value),
        (status = 403, description = "Cedar `manage-sepa` refused", body = ApiError),
        (status = 422, description = "A refusal naming the rule that decided", body = ApiError),
    ),
)]
pub async fn import_pain002(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(ledger): Extension<Arc<crate::ledger::PgLedger>>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    body: String,
) -> impl IntoResponse {
    if let Err(e) = cedar.check(&claims.principal(), "manage-sepa", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    let doc = match crate::sepa::parse_pain002(&body) {
        Ok(d) => d,
        Err(e) => {
            return ApiError::unprocessable(format!("pain.002 parse failed: {e}")).into_response();
        }
    };

    let mut payouts_updated = 0usize;
    let mut collections_updated = 0usize;
    let mut unmatched = 0usize;
    let mut unrecognised = 0usize;
    let mut verifications = 0usize;
    let mut total = 0usize;

    for pmt_inf in &doc.payment_info_statuses {
        for tx in &pmt_inf.transactions {
            total += 1;
            // Both references are `0..1`; a bank may echo either. A report that
            // names neither is unattributable and must not be guessed at.
            let Some(reference) = tx
                .original_end_to_end_id
                .as_deref()
                .or(tx.original_instruction_id.as_deref())
            else {
                unmatched += 1;
                continue;
            };
            // A missing `TxSts` is not a status: the group status governs, and
            // "no status at all" is not an acceptance.
            let status = tx.status.as_ref().or(doc.group_status.as_ref());
            let Some(status) = status else {
                unmatched += 1;
                continue;
            };
            // Status codes are matched by their exact ISO spelling, so `rjct`
            // or a bank-proprietary code is neither an acceptance nor a
            // rejection. Nothing is applied for it: `pain002_status` holds only
            // the ISO codes, and guessing which outcome was meant would either
            // settle a payout or reopen a collection on a code nobody defined.
            if let crate::sepa::PaymentStatus::Other(code) = status {
                tracing::warn!(
                    reference,
                    status = %code,
                    "accountingd: pain.002 carries a status code outside ISO 20022 — not applied"
                );
                unrecognised += 1;
                continue;
            }
            let reason = tx.reason_codes.first().map(|r| r.as_code().to_owned());
            // `StsRsnInf/AddtlInf` is unbounded and banks use it: a legal notice
            // spans lines, and a VoP close-match name over 105 characters
            // arrives split in two. Join before storing.
            let additional_info = if tx.additional_info.is_empty() {
                None
            } else {
                Some(tx.additional_info.join(" "))
            };

            match apply_pain002_status(
                &pool,
                &ledger,
                &cfg,
                reference,
                status,
                reason.as_deref(),
                additional_info.as_deref(),
            )
            .await
            {
                Ok(Pain002Match::Payout) => payouts_updated += 1,
                Ok(Pain002Match::Collection) => collections_updated += 1,
                Ok(Pain002Match::None) => unmatched += 1,
                Err(e) => {
                    tracing::warn!(reference, error = %e, "accountingd: pain.002 status apply failed");
                    unmatched += 1;
                }
            }
            if status.is_verification() {
                verifications += 1;
            }
        }
    }

    // ── Rejections the bank did not itemise ──────────────────────────────────
    //
    // A whole file or a whole `PmtInf` group can bounce with no per-transaction
    // detail at all — a schema fault, a creditor identity the bank refuses, a
    // collection date it will not accept. Reading only `TxInfAndSts` leaves
    // every one of those collections sitting at `SUBMITTED` forever, waiting for
    // money that is never coming.
    //
    // Only rejections are broadcast this way. A group-level *acceptance* is not
    // settlement — `ACTC` says the file parsed — and the camt booking is what
    // confirms a collection actually moved.
    let mut bulk_rejected = 0usize;
    if doc
        .group_status
        .as_ref()
        .is_some_and(crate::sepa::PaymentStatus::is_rejected)
    {
        match crate::pg::reject_submitted_entries_of_run(
            &pool,
            &cfg.tenant,
            &doc.original_msg_id,
            "pain.002 GrpSts=RJCT",
        )
        .await
        {
            Ok(n) => bulk_rejected += n,
            Err(e) => {
                tracing::warn!(error = %e, "accountingd: group-level pain.002 rejection failed to apply");
            }
        }
    } else {
        for pmt_inf in &doc.payment_info_statuses {
            // An itemised group has already been handled per transaction.
            if !pmt_inf.transactions.is_empty() {
                continue;
            }
            let (Some(status), Some(pmt_inf_id)) =
                (&pmt_inf.status, &pmt_inf.original_payment_info_id)
            else {
                continue;
            };
            if !status.is_rejected() {
                continue;
            }
            let reason = pmt_inf.rejection_reasons().first().map_or_else(
                || "pain.002 PmtInfSts=RJCT".to_owned(),
                |r| r.as_code().to_owned(),
            );
            match crate::pg::reject_submitted_entries_of_group(
                &pool,
                &cfg.tenant,
                pmt_inf_id,
                &reason,
            )
            .await
            {
                Ok(n) => bulk_rejected += n,
                Err(e) => {
                    tracing::warn!(error = %e, "accountingd: group-level pain.002 rejection failed to apply");
                }
            }
        }
    }

    // `NbOfTxsPerSts` states counts per outcome for a whole file and itemises
    // only the transactions needing attention — a VoP report on hundreds of
    // payments may carry nothing else. Surface it rather than discard it.
    let status_counts = pain002_status_counts_json(&doc);

    Json(serde_json::json!({
        "msg_id":              doc.msg_id,
        "original_msg_id":     doc.original_msg_id,
        "original_msg_type":   doc.original_msg_type.as_ref().map(ToString::to_string),
        "group_status":        doc.group_status.as_ref().map(|s| s.as_code().to_owned()),
        "fully_accepted":      doc.is_fully_accepted(),
        "has_rejections":      doc.has_rejections(),
        "status_counts":       status_counts,
        "payouts_updated":     payouts_updated,
        "collections_updated": collections_updated,
        "bulk_rejected":       bulk_rejected,
        "verifications":       verifications,
        "unmatched":           unmatched,
        "unrecognised":        unrecognised,
        "total":               total,
    }))
    .into_response()
}

/// What a pain.002 transaction status was attributed to.
enum Pain002Match {
    Payout,
    Collection,
    None,
}

/// Apply one pain.002 transaction status to whatever it refers to.
///
/// A payout's first `ACSC` books the payment on the plant's Kontokorrent
/// (`EEG_AUSZAHLUNG`); a settled payout keeps `ACSC` whatever a later report
/// says, because a return after settlement is a camt R-transaction.
async fn apply_pain002_status(
    pool: &PgPool,
    ledger: &crate::ledger::PgLedger,
    cfg: &AccountingdConfig,
    reference: &str,
    status: &crate::sepa::PaymentStatus,
    reason: Option<&str>,
    additional_info: Option<&str>,
) -> anyhow::Result<Pain002Match> {
    use crate::sepa::VerificationOutcome;

    let verification = status.verification();
    let vop_outcome = verification.map(|v| match v {
        VerificationOutcome::Match => "MATCH",
        VerificationOutcome::CloseMatch => "CLOSE_MATCH",
        VerificationOutcome::NoMatch => "NO_MATCH",
        VerificationOutcome::NotApplicable => "NOT_APPLICABLE",
    });
    // A verification status is not a payment status: writing `RCVC` into
    // `pain002_status` would make a name check look like an acceptance.
    let payment_status = if status.is_verification() {
        None
    } else {
        Some(status.as_code())
    };
    // `ACSC` is the only status that means the money moved; the others that
    // pass `is_accepted` are milestones on the way there. `settled_at` records
    // the first of them, as it always has.
    let settled_at = status.is_accepted().then(time::OffsetDateTime::now_utc);

    let mut tx = pool.begin().await?;

    // ── A pain.001 payout order ──────────────────────────────────────────────
    let vorher: Option<Option<String>> = sqlx::query_scalar(
        "SELECT pain002_status FROM eeg_payout_orders
          WHERE end_to_end_ref = $1 AND tenant = $2 FOR UPDATE",
    )
    .bind(reference)
    .bind(&cfg.tenant)
    .fetch_optional(&mut *tx)
    .await?;
    let schon_bezahlt = vorher
        .as_ref()
        .is_some_and(|v| v.as_deref() == Some("ACSC"));
    let payout = sqlx::query(
        r"UPDATE eeg_payout_orders
          SET pain002_status  = CASE WHEN pain002_status = 'ACSC' THEN pain002_status
                                     ELSE COALESCE($1, pain002_status) END,
              pain002_reason  = COALESCE($2, pain002_reason),
              settled_at      = COALESCE($3, settled_at),
              vop_outcome     = COALESCE($4, vop_outcome),
              vop_name        = COALESCE($5, vop_name),
              vop_reported_at = CASE WHEN $4 IS NULL THEN vop_reported_at ELSE now() END
          WHERE end_to_end_ref = $6 AND tenant = $7
          RETURNING payout_id, malo_id, amount_ct, payment_type",
    )
    .bind(payment_status)
    .bind(reason)
    .bind(settled_at)
    .bind(vop_outcome)
    .bind(additional_info.filter(|_| vop_outcome.is_some()))
    .bind(reference)
    .bind(&cfg.tenant)
    .fetch_optional(&mut *tx)
    .await?;

    if let Some(row) = payout {
        let payout_id: uuid::Uuid = row.try_get("payout_id")?;
        let malo_id: String = row.try_get("malo_id")?;
        let amount_ct: i64 = row.try_get("amount_ct")?;
        let payment_type: String = row.try_get("payment_type")?;

        let buchung = if payment_status == Some("ACSC") && !schon_bezahlt {
            Some(
                crate::eeg_auszahlung::bestaetige_auszahlung(
                    &mut tx,
                    ledger,
                    &cfg.tenant,
                    payout_id,
                    mako_fristen::heute(),
                )
                .await?,
            )
        } else {
            None
        };

        if status.is_rejected() && !schon_bezahlt {
            let ce = mako_service::CloudEvent::typed(
                mako_service::source("accountingd", &cfg.tenant),
                &malo_id,
                &crate::events::PayoutRejected {
                    payout_id: payout_id.to_string(),
                    malo_id: malo_id.clone(),
                    end_to_end_ref: reference.to_owned(),
                    amount_ct,
                    payment_type,
                    pain002_status: status.as_code().to_owned(),
                    pain002_reason: reason.map(str::to_owned),
                    additional_info: additional_info.map(str::to_owned),
                },
            )?;
            mako_service::outbox::enqueue(&mut tx, &ce).await?;
        }
        // Anything but a clean match is an operator decision: whether to
        // execute the transfer after `RVMC`, `RVNM` or `RVNA` is not ours.
        if verification.is_some_and(|v| v != VerificationOutcome::Match) {
            let ce = mako_service::CloudEvent::typed(
                mako_service::source("accountingd", &cfg.tenant),
                &malo_id,
                &crate::events::PayeeVerificationMismatch {
                    payout_id: payout_id.to_string(),
                    malo_id: malo_id.to_string(),
                    end_to_end_ref: reference.to_string(),
                    amount_ct,
                    vop_outcome: vop_outcome.map(str::to_owned),
                    vop_name: additional_info.map(str::to_owned),
                    reason_code: reason.map(str::to_owned),
                },
            )?;
            mako_service::outbox::enqueue(&mut tx, &ce).await?;
        }
        tx.commit().await?;
        if let Some(key) = buchung
            && let Err(e) = crate::booking::book(ledger, pool, &cfg.tenant, &key).await
        {
            tracing::warn!(%payout_id, error = %e, "accountingd: EEG payout booking deferred to recovery");
        }
        return Ok(Pain002Match::Payout);
    }

    // ── A pain.008 collection ────────────────────────────────────────────────
    let Some(collected) =
        crate::pg::find_collection_entry_by_e2e(pool, &cfg.tenant, reference).await?
    else {
        tx.rollback().await?;
        return Ok(Pain002Match::None);
    };

    // A verification status says nothing about a collection's lifecycle.
    if status.is_verification() {
        tx.rollback().await?;
        return Ok(Pain002Match::Collection);
    }

    let new_status = if status.is_rejected() {
        "REJECTED"
    } else if status.is_accepted() {
        "SETTLED"
    } else {
        // PDNG and friends: still in flight, nothing to record yet.
        tx.rollback().await?;
        return Ok(Pain002Match::Collection);
    };
    // A replayed or out-of-order pain.002 must not walk a terminal state back.
    if !crate::pg::set_collection_entry_status(&mut *tx, collected.entry_id, new_status, reason)
        .await?
    {
        tracing::warn!(
            entry_id = %collected.entry_id,
            target = new_status,
            "accountingd: pain.002 does not apply to this collection's current state"
        );
        tx.rollback().await?;
        return Ok(Pain002Match::Collection);
    }

    // A first collection that the bank accepted is a first collection that
    // succeeded, which is exactly what ends the mandate's FRST life.
    if new_status == "SETTLED"
        && collected.sequence_type == "FRST"
        && let Some(mandate_id) = collected.mandate_id
    {
        crate::pg::transition_mandate_to_rcur(&mut *tx, mandate_id, &cfg.tenant).await?;
    }

    if status.is_rejected()
        && let Some(malo_id) = collected.malo_id.as_deref()
    {
        // No compensating ledger entry: the collection never settled, so the
        // receivable was never reduced. See the handler's doc comment.
        let ce = mako_service::CloudEvent::typed(
            mako_service::source("accountingd", &cfg.tenant),
            malo_id,
            &crate::events::CollectionRejected {
                malo_id: malo_id.to_string(),
                lf_mp_id: collected.mp_id.clone(),
                mandate_id: collected.mandate_id.map(|id| id.to_string()),
                mandatsref: collected.mandatsref.to_string(),
                end_to_end_id: collected.end_to_end_id.to_string(),
                payment_info_id: collected.payment_info_id.to_string(),
                amount_ct: collected.amount_ct,
                collection_date: collected.collection_date.to_string(),
                reason_code: reason.map(str::to_owned),
                additional_info: additional_info.map(str::to_owned),
            },
        )?;
        mako_service::outbox::enqueue(&mut tx, &ce).await?;
    }

    tx.commit().await?;
    Ok(Pain002Match::Collection)
}

// ── pain.007 SEPA Direct Debit reversal ──────────────────────────────────────

/// Request body for `POST /api/v1/sepa/reversals`.
#[derive(Debug, serde::Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateReversalRequest {
    /// The collected entry to give back (`sepa_collection_entries.entry_id`).
    pub collection_entry_id: uuid::Uuid,
    /// ISO 20022 `ExternalReversalReason1Code`. Defaults to `MS02` — "no reason
    /// specified by the customer", the code the DK's own reversal example
    /// carries and what a creditor uses when it simply collected in error.
    pub reason_code: Option<String>,
    /// Partial reversal amount in ct. Absent reverses the whole collection;
    /// more than was collected is refused.
    pub reversed_amount_ct: Option<i64>,
}

/// `POST /api/v1/sepa/reversals` — build a **pain.007** giving a settled
/// direct-debit collection back.
///
/// A reversal is the creditor's own correction — the Abschlag collected twice,
/// or collected after the customer had already paid by transfer. It is the
/// counterpart to a debtor-initiated refund (which arrives as camt.054) and to a
/// reject (which arrives as pain.002 and never moved money at all).
///
/// Every field of `OrgnlTxRef` is restated from `sepa_collection_entries` and
/// `sepa_mandates` rather than from the request body, so the reversal cannot
/// disagree with what was collected. The DK technical validation subset makes
/// that block — and the mandate inside it — mandatory, so the references-only
/// form plain ISO permits is not one a German bank accepts.
///
/// The compensating `SEPA_STORNO` ledger entry re-opens the receivable: the
/// money leaves the bank account again, so what the collection discharged is
/// owed once more.
#[utoipa::path(
    post,
    path = "/api/v1/sepa/reversals",
    tag = "sepa",
    request_body = CreateReversalRequest,
    responses(
        (status = 201, description = "Created", body = serde_json::Value),
        (status = 403, description = "Cedar `manage-sepa` refused", body = ApiError),
        (status = 404, description = "Not found", body = ApiError),
        (status = 409, description = "Conflicts with the current state", body = ApiError),
        (status = 422, description = "A refusal naming the rule that decided", body = ApiError),
    ),
)]
pub async fn post_sepa_reversal(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(ledger): Extension<Arc<crate::ledger::PgLedger>>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    Json(req): Json<CreateReversalRequest>,
) -> impl IntoResponse {
    if let Err(e) = cedar.check(&claims.principal(), "manage-sepa", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    let entry = match crate::pg::fetch_collection_entry(&pool, req.collection_entry_id, &cfg.tenant)
        .await
    {
        Ok(Some(e)) => e,
        Ok(None) => {
            return ApiError::NotFound.into_response();
        }
        Err(e) => return ApiError::internal(e).into_response(),
    };

    // Only a *settled* collection can be reversed. A rejected one never moved
    // money, and an already-returned or already-reversed one would refund twice.
    if entry.status != "SETTLED" {
        return ApiError::conflict(format!(
            "collection is {} — only a SETTLED collection can be reversed \
                     (a REJECTED one never moved money; a RETURNED or REVERSED one \
                     has already been given back)",
            entry.status
        ))
        .into_response();
    }

    // The debtor identity lives on the mandate, so an erased mandate correctly
    // makes the reversal impossible rather than built from a stale copy.
    let (Some(debtor_iban), Some(signed_at)) =
        (entry.debtor_iban.as_deref(), entry.mandate_signed_at)
    else {
        return ApiError::conflict(
            "the mandate behind this collection is gone (revoked and deleted, \
                          or anonymised under GDPR Art. 17) — pain.007 needs its IBAN and \
                          signature date in OrgnlTxRef",
        )
        .into_response();
    };

    let (Some(creditor_iban), Some(creditor_id)) = (
        cfg.creditor_iban.as_deref().filter(|s| !s.is_empty()),
        cfg.creditor_id.as_deref().filter(|s| !s.is_empty()),
    ) else {
        return ApiError::internal(anyhow::anyhow!(
            "creditor_iban and creditor_id (Gläubiger-ID) must both be \
                          configured — a reversal restates the creditor identity the \
                          collection carried"
        ))
        .into_response();
    };
    let Some(creditor_name) = cfg.creditor_name() else {
        return creditor_name_fehlt().into_response();
    };
    let creditor = crate::sepa::CreditorIdentity {
        iban: creditor_iban,
        name: creditor_name,
        creditor_id,
        address: Some(&cfg.creditor_address),
    };

    let reason: crate::sepa::ReversalReason = req
        .reason_code
        .as_deref()
        .unwrap_or("MS02")
        .parse()
        .unwrap_or(crate::sepa::ReversalReason::Ms02);
    let reversed_amount_ct = req.reversed_amount_ct.unwrap_or(entry.amount_ct);
    if reversed_amount_ct <= 0 || reversed_amount_ct > entry.amount_ct {
        return ApiError::unprocessable(format!(
            "reversed_amount_ct must be between 1 and the collected {} ct",
            entry.amount_ct
        ))
        .into_response();
    }

    let dd_schema = match crate::sepa::resolve_pain008_schema(cfg.pain008_schema.as_deref()) {
        Ok(s) => s,
        Err(e) => {
            return ApiError::internal(e).into_response();
        }
    };

    let reversal_request = crate::sepa::ReversalRequest {
        original_msg_id: &entry.msg_id,
        original_payment_info_id: &entry.payment_info_id,
        original_end_to_end_id: &entry.end_to_end_id,
        original_amount_ct: entry.amount_ct,
        reversed_amount_ct: (reversed_amount_ct != entry.amount_ct).then_some(reversed_amount_ct),
        reason: reason.clone(),
        mandate_ref: &entry.mandatsref,
        mandate_signed_at: signed_at,
        collection_date: entry.collection_date,
        sequence_type: &entry.sequence_type,
        scheme: &entry.scheme,
        debtor_name: entry.debtor_name.as_deref().unwrap_or("Kunde"),
        debtor_iban,
        debtor_bic: entry.debtor_bic.as_deref(),
    };

    let reversal = match crate::sepa::build_pain_007(&creditor, &[reversal_request], dd_schema) {
        Ok(r) => r,
        Err(e) => {
            return ApiError::unprocessable(e.to_string()).into_response();
        }
    };

    // The compensating entry re-opens the receivable. Positive = Forderung.
    let storno = match (entry.malo_id.as_deref(), entry.mp_id.as_deref()) {
        (Some(malo_id), Some(lf_mp_id)) => {
            let today = mako_fristen::heute();
            Some(crate::pg::draft(
                malo_id,
                lf_mp_id,
                "SEPA_STORNO",
                reversed_amount_ct,
                &format!("sepa-reversal:{}", entry.entry_id),
                None,
                Some(&entry.end_to_end_id),
                today,
                today,
                Some(&format!(
                    "pain.007 Storno der Einzugs vom {} ({})",
                    entry.collection_date,
                    reason.as_code()
                )),
                Some(claims.sub()),
            ))
        }
        _ => None,
    };

    // Stage the booking, record the reversal, close the collected entry and
    // announce it in one transaction: the unique index on
    // `collection_entry_id` is what stops a second request refunding the same
    // collection twice, and a refused second request rolls its booking back
    // with it.
    let mut tx = match pool.begin().await {
        Ok(t) => t,
        Err(e) => return ApiError::internal(e).into_response(),
    };
    let ledger_entry_id = match &storno {
        Some(draft) => match crate::booking::stage(&mut tx, &ledger, &cfg.tenant, draft).await {
            Ok(id) => Some(id),
            Err(e) => return e.to_api().into_response(),
        },
        None => None,
    };
    let reversal_id = match crate::pg::record_sepa_reversal(
        &mut *tx,
        &cfg.tenant,
        &entry,
        &reversal,
        reversed_amount_ct,
        reason.as_code(),
        ledger_entry_id,
        Some(claims.sub()),
    )
    .await
    {
        Ok(id) => id,
        Err(e) => {
            return ApiError::conflict(format!(
                "reversal already recorded for this collection: {e}"
            ))
            .into_response();
        }
    };
    match crate::pg::set_collection_entry_status(
        &mut *tx,
        entry.entry_id,
        "REVERSED",
        Some(reason.as_code()),
    )
    .await
    {
        Err(e) => {
            return ApiError::internal(e).into_response();
        }
        // The collection is already REJECTED, RETURNED or REVERSED — there is
        // nothing left to send back. Dropping `tx` rolls back the reversal row
        // written just above, so we neither record nor announce a pain.007 for
        // a collection that cannot carry one.
        Ok(false) => {
            return ApiError::conflict(format!(
                "collection {} is not in a reversible state",
                entry.entry_id
            ))
            .into_response();
        }
        Ok(true) => {}
    }
    if let Some(malo_id) = entry.malo_id.as_deref() {
        let ce = match mako_service::CloudEvent::typed(
            mako_service::source("accountingd", &cfg.tenant),
            malo_id,
            &crate::events::ReversalIssued {
                reversal_id: reversal_id.to_string(),
                malo_id: malo_id.to_string(),
                lf_mp_id: entry.mp_id.clone(),
                mandatsref: entry.mandatsref.to_string(),
                original_msg_id: entry.msg_id.to_string(),
                original_end_to_end_id: entry.end_to_end_id.to_string(),
                original_amount_ct: entry.amount_ct,
                reversed_amount_ct,
                reason_code: (reason.as_code()).to_string(),
                ledger_id: ledger_entry_id.map(|id| id.to_string()),
            },
        ) {
            Ok(event) => event,
            Err(error) => return ApiError::internal(error).into_response(),
        };
        if let Err(e) = mako_service::outbox::enqueue(&mut tx, &ce).await {
            return ApiError::internal(e).into_response();
        }
    }
    if let Err(e) = tx.commit().await {
        return ApiError::internal(e).into_response();
    }
    if let Some(draft) = &storno
        && let Err(e) = crate::booking::book(&ledger, &pool, &cfg.tenant, &draft.idempotency).await
    {
        tracing::warn!(error = %e, "accountingd: SEPA_STORNO booking deferred to recovery");
    }

    (
        StatusCode::CREATED,
        Json(serde_json::json!({
            "reversal_id":        reversal_id.to_string(),
            "msg_id":             reversal.msg_id,
            "payment_info_id":    reversal.payment_info_id,
            "original_msg_id":    entry.msg_id,
            "reversed_amount_ct": reversed_amount_ct,
            "reason_code":        reason.as_code(),
            "ledger_id":          ledger_entry_id.map(|id| id.to_string()),
            "xml":                reversal.xml,
        })),
    )
        .into_response()
}

/// Body of `POST /api/v1/sepa/recalls`.
#[derive(Debug, serde::Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateRecallRequest {
    /// The submitted run to recall (`sepa_collection_runs.run_id`).
    pub run_id: uuid::Uuid,
    /// ISO 20022 `CancellationReason5Code` — `DUPL`, `AGNT`, `CURR`, `CUST`,
    /// `UPAY`, `CUTA`, `TECH`, `FRAD`. Defaults to `UPAY`: the ordinary case is
    /// a collection that was not due.
    pub reason_code: Option<String>,
    /// The `EndToEndId`s to recall. Absent or empty recalls the **whole**
    /// submission (`GrpCxl`), which is a different request, not a shorthand.
    pub end_to_end_ids: Option<Vec<String>>,
}

/// `POST /api/v1/sepa/recalls` — build a **camt.055** asking the bank to stop a
/// submitted collection before it settles.
///
/// The counterpart to `POST /api/v1/sepa/reversals`, and not a substitute for
/// it: a pain.007 gives back a collection that already settled, while a recall
/// tries to prevent the debit. Only entries still `SUBMITTED` can be recalled —
/// a settled one is the reversal's business and a rejected one never moved
/// money.
///
/// A recall is a **request**. The bank answers with a camt.029, which
/// `POST /api/v1/sepa/camt029` applies; until then the recall stands
/// `REQUESTED` and the collections stay open.
#[utoipa::path(
    post,
    path = "/api/v1/sepa/recalls",
    tag = "sepa",
    request_body = CreateRecallRequest,
    responses(
        (status = 201, description = "Created", body = serde_json::Value),
        (status = 403, description = "Cedar `manage-sepa` refused", body = ApiError),
        (status = 404, description = "Not found", body = ApiError),
        (status = 409, description = "Conflicts with the current state", body = ApiError),
        (status = 422, description = "A refusal naming the rule that decided", body = ApiError),
    ),
)]
pub async fn post_sepa_recall(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    Json(req): Json<CreateRecallRequest>,
) -> impl IntoResponse {
    if let Err(e) = cedar.check(&claims.principal(), "manage-sepa", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }

    let Some(run) = (match crate::pg::fetch_sepa_run(&pool, req.run_id, &cfg.tenant).await {
        Ok(r) => r,
        Err(e) => return ApiError::internal(e).into_response(),
    }) else {
        return ApiError::NotFound.into_response();
    };

    let Some(bic) = cfg.debtor_agent_bic.as_deref().filter(|s| !s.is_empty()) else {
        return ApiError::internal(anyhow::anyhow!(
            "debtor_agent_bic must be configured — a camt.055 is addressed to \
                          the bank that holds the submission (Assgnmt/Assgne)"
        ))
        .into_response();
    };
    let Some(creditor_name) = cfg.creditor_name() else {
        return creditor_name_fehlt().into_response();
    };

    let reason: crate::sepa::CancellationReason = match req.reason_code.as_deref() {
        None | Some("UPAY") => crate::sepa::CancellationReason::Upay,
        Some("DUPL") => crate::sepa::CancellationReason::Dupl,
        Some("AGNT") => crate::sepa::CancellationReason::Agnt,
        Some("CURR") => crate::sepa::CancellationReason::Curr,
        Some("CUST") => crate::sepa::CancellationReason::Cust,
        Some("CUTA") => crate::sepa::CancellationReason::Cuta,
        Some("TECH") => crate::sepa::CancellationReason::Tech,
        Some("FRAD") => crate::sepa::CancellationReason::Frad,
        Some(other) => crate::sepa::CancellationReason::Other(other.to_owned()),
    };

    let dd_schema = match crate::sepa::resolve_pain008_schema(cfg.pain008_schema.as_deref()) {
        Ok(s) => s,
        Err(e) => {
            return ApiError::internal(e).into_response();
        }
    };

    let targets = match crate::pg::recallable_entries(&pool, &cfg.tenant, req.run_id).await {
        Ok(t) => t,
        Err(e) => return ApiError::internal(e).into_response(),
    };
    let named = req.end_to_end_ids.as_deref().unwrap_or(&[]);
    let (scope_entries, recalled_ids): (Vec<crate::sepa::RecallEntry<'_>>, Option<Vec<String>>) =
        if named.is_empty() {
            (Vec::new(), None)
        } else {
            let mut picked = Vec::with_capacity(named.len());
            for id in named {
                let Some(t) = targets.iter().find(|t| &t.end_to_end_id == id) else {
                    return ApiError::unprocessable(format!(
                        "`{id}` is not a collection of this run"
                    ))
                    .into_response();
                };
                if t.status != "SUBMITTED" {
                    return ApiError::conflict(format!(
                        "`{id}` is {} — only a SUBMITTED collection is still in \
                                 flight; a SETTLED one is reversed with pain.007 and a \
                                 REJECTED one never moved money",
                        t.status
                    ))
                    .into_response();
                }
                picked.push(crate::sepa::RecallEntry {
                    end_to_end_id: t.end_to_end_id.as_str(),
                    payment_info_id: t.payment_info_id.as_str(),
                    amount_ct: t.amount_ct,
                });
            }
            (picked, Some(named.to_vec()))
        };
    let scope = if scope_entries.is_empty() {
        crate::sepa::RecallScope::WholeMessage
    } else {
        crate::sepa::RecallScope::Entries(&scope_entries)
    };

    let recall = match crate::sepa::build_camt_055(
        creditor_name,
        bic,
        &run.msg_id,
        dd_schema,
        &scope,
        reason.clone(),
    ) {
        Ok(r) => r,
        Err(e) => {
            return ApiError::unprocessable(e.to_string()).into_response();
        }
    };

    let mut tx = match pool.begin().await {
        Ok(t) => t,
        Err(e) => return ApiError::internal(e).into_response(),
    };
    let recall_id = match crate::pg::record_sepa_recall(
        &mut *tx,
        &cfg.tenant,
        req.run_id,
        &recall,
        reason.as_code(),
        Some(claims.sub()),
    )
    .await
    {
        Ok(id) => id,
        Err(e) => return ApiError::internal(e).into_response(),
    };
    let ce = match mako_service::CloudEvent::typed(
        mako_service::source("accountingd", &cfg.tenant),
        &run.msg_id,
        &crate::events::RecallRequested {
            recall_id: recall_id.to_string(),
            run_id: req.run_id.to_string(),
            assignment_id: recall.assignment_id.to_string(),
            original_msg_id: run.msg_id.to_string(),
            scope: recall.scope.to_string(),
            reason_code: (reason.as_code()).to_string(),
            entry_count: recall.entry_count,
            total_ct: recall.total_ct,
            end_to_end_ids: recalled_ids,
        },
    ) {
        Ok(event) => event,
        Err(error) => return ApiError::internal(error).into_response(),
    };
    if let Err(e) = mako_service::outbox::enqueue(&mut tx, &ce).await {
        return ApiError::internal(e).into_response();
    }
    if let Err(e) = tx.commit().await {
        return ApiError::internal(e).into_response();
    }

    (
        StatusCode::CREATED,
        Json(serde_json::json!({
            "recall_id":       recall_id.to_string(),
            "assignment_id":   recall.assignment_id,
            "original_msg_id": run.msg_id,
            "scope":           recall.scope,
            "reason_code":     reason.as_code(),
            "entry_count":     recall.entry_count,
            "total_ct":        recall.total_ct,
            "status":          "REQUESTED",
            "xml":             recall.xml,
        })),
    )
        .into_response()
}

/// `POST /api/v1/sepa/camt029` — apply the bank's answer to a recall.
///
/// The document quotes the request's `Assgnmt/Id` in `RslvdCase/Id`; that is the
/// only thing in it that points back at the case, so an answer naming an
/// assignment this tenant never opened is a `404` rather than a guess.
///
/// An accepted recall (`CNCL`, or every named transaction `ACCR`) closes the
/// collections it stopped as `RECALLED`. Any other outcome leaves them open:
/// a rejected recall means the collection stands, and a pending one means the
/// bank has not decided.
#[utoipa::path(
    post,
    path = "/api/v1/sepa/camt029",
    tag = "sepa",
    request_body(content = String, content_type = "application/xml", description = "The camt.029 document exactly as the bank delivers it"),
    responses(
        (status = 200, description = "Done", body = serde_json::Value),
        (status = 403, description = "Cedar `manage-sepa` refused", body = ApiError),
        (status = 404, description = "Not found", body = ApiError),
        (status = 422, description = "A refusal naming the rule that decided", body = ApiError),
    ),
)]
pub async fn import_camt029(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    body: String,
) -> impl IntoResponse {
    if let Err(e) = cedar.check(&claims.principal(), "manage-sepa", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    let doc = match crate::sepa::parse_camt029(&body) {
        Ok(d) => d,
        Err(e) => {
            return ApiError::unprocessable(format!("not a readable camt.029: {e}"))
                .into_response();
        }
    };
    let Some(case_id) = doc.resolved_case_id.clone() else {
        return ApiError::unprocessable(
            "the camt.029 carries no RslvdCase/Id, so it names no recall",
        )
        .into_response();
    };

    let status = crate::sepa::recall_status_of(&doc);
    let reason = doc
        .outcome
        .as_ref()
        .map(|o| o.as_code().to_owned())
        .unwrap_or_else(|| "no message-level Sts/Conf".to_owned());

    let mut tx = match pool.begin().await {
        Ok(t) => t,
        Err(e) => return ApiError::internal(e).into_response(),
    };
    let recall = match crate::pg::resolve_sepa_recall(
        &mut *tx,
        &cfg.tenant,
        &case_id,
        status,
        Some(&reason),
        &body,
    )
    .await
    {
        Ok(Some(r)) => r,
        Ok(None) => {
            return ApiError::NotFound.into_response();
        }
        Err(e) => return ApiError::internal(e).into_response(),
    };

    let mut closed = 0u64;
    if status == "ACCEPTED" {
        // A whole-message recall names no transaction, so it closes every entry
        // of the run still in flight; a named one closes exactly what it named.
        let named: Option<Vec<String>> = (recall.scope == "ENTRIES").then(|| {
            doc.transactions()
                .filter_map(|t| t.original_end_to_end_id.clone())
                .collect()
        });
        match crate::pg::mark_entries_recalled(
            &mut *tx,
            &cfg.tenant,
            recall.run_id,
            named.as_deref(),
            &format!("camt.029 {reason}"),
        )
        .await
        {
            Ok(n) => closed = n,
            Err(e) => return ApiError::internal(e).into_response(),
        }
    }

    let ce = match mako_service::CloudEvent::typed(
        mako_service::source("accountingd", &cfg.tenant),
        &recall.assignment_id,
        &crate::events::RecallResolved {
            recall_id: recall.recall_id.to_string(),
            run_id: recall.run_id.to_string(),
            assignment_id: recall.assignment_id.to_string(),
            status: status.to_string(),
            outcome: doc.outcome.as_ref().map(|o| o.as_code().to_owned()),
            collections_closed: closed,
        },
    ) {
        Ok(event) => event,
        Err(error) => return ApiError::internal(error).into_response(),
    };
    if let Err(e) = mako_service::outbox::enqueue(&mut tx, &ce).await {
        return ApiError::internal(e).into_response();
    }
    if let Err(e) = tx.commit().await {
        return ApiError::internal(e).into_response();
    }

    (
        StatusCode::OK,
        Json(serde_json::json!({
            "recall_id":          recall.recall_id.to_string(),
            "run_id":             recall.run_id.to_string(),
            "assignment_id":      recall.assignment_id,
            "status":             status,
            "outcome":            doc.outcome.as_ref().map(|o| o.as_code().to_owned()),
            "collections_closed": closed,
        })),
    )
        .into_response()
}

/// Bank documents available to the tenant's SEPA operator.
#[derive(serde::Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum SepaFormat {
    /// Credit transfer for an annual refund.
    Pain001,
    /// Direct debit collection run.
    Pain008,
}

/// Fetch the exact bank instruction named by a payment or refund event.
#[utoipa::path(
    get, path = "/api/v1/sepa/documents/{format}/{id}", tag = "sepa",
    params(("format" = SepaFormat, Path), ("id" = uuid::Uuid, Path)),
    responses(
        (status = 200, description = "Issued bank instruction", content_type = "application/xml", body = String),
        (status = 403, description = "Cedar `manage-sepa` refused", body = ApiError),
        (status = 404, description = "Document unavailable", body = ApiError),
    )
)]
pub async fn get_sepa_document(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    Path((format, id)): Path<(SepaFormat, uuid::Uuid)>,
) -> mako_service::ApiResult<impl IntoResponse> {
    cedar
        .check(&claims.principal(), "manage-sepa", &cfg.tenant)
        .map_err(|e| ApiError::forbidden(e.to_string()))?;
    let query = match format {
        SepaFormat::Pain001 => {
            "SELECT refund_pain001_xml FROM jahresabschluss_runs WHERE tenant = $1 AND id = $2 AND refund_pain001_xml IS NOT NULL"
        }
        SepaFormat::Pain008 => {
            "SELECT pain008_xml FROM sepa_collection_runs WHERE tenant = $1 AND run_id = $2"
        }
    };
    let xml: String = sqlx::query_scalar(query)
        .bind(&cfg.tenant)
        .bind(id)
        .fetch_optional(&pool)
        .await?
        .ok_or_else(|| {
            ApiError::not_found("bank document unavailable").with_code("sepa_document_not_found")
        })?;
    Ok((
        [
            (axum::http::header::CONTENT_TYPE, "application/xml"),
            (axum::http::header::CACHE_CONTROL, "no-store"),
        ],
        xml,
    ))
}

/// `GET /api/v1/sepa/collections/{run_id}/entries` — what a collection run
/// collected, and where each entry stands.
///
/// The list a reversal is chosen from: `entry_id` is what
/// `POST /api/v1/sepa/reversals` takes, and `status` says whether the collection
/// is still in flight (`SUBMITTED`), confirmed (`SETTLED`), refused before it
/// moved (`REJECTED`), returned by the debtor (`RETURNED`) or already given back
/// (`REVERSED`).
#[utoipa::path(
    get,
    path = "/api/v1/sepa/collections/{run_id}/entries",
    tag = "sepa",
    params(
        ("run_id" = uuid::Uuid, Path, description = "The collection run"),
    ),
    responses(
        (status = 200, description = "Done", body = serde_json::Value),
        (status = 403, description = "Cedar `read-banking` refused", body = ApiError),
    ),
)]
pub async fn get_collection_entries(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    Path(run_id): Path<uuid::Uuid>,
) -> impl IntoResponse {
    if let Err(e) = cedar.check(&claims.principal(), "read-banking", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    let rows = sqlx::query(
        r"SELECT ce.entry_id, ce.mandatsref, ce.end_to_end_id, ce.payment_info_id,
                 ce.sequence_type, ce.amount_ct, ce.status, ce.status_reason, ce.status_at,
                 a.malo_id
          FROM sepa_collection_entries ce
          LEFT JOIN accounts a ON a.account_id = ce.account_id
          WHERE ce.run_id = $1 AND ce.tenant = $2
          ORDER BY ce.payment_info_id, ce.mandatsref",
    )
    .bind(run_id)
    .bind(&cfg.tenant)
    .fetch_all(&pool)
    .await;

    match rows {
        Ok(rows) => Json(serde_json::json!({
            "run_id": run_id.to_string(),
            "entries": rows.iter().map(|r| serde_json::json!({
                "entry_id":        r.try_get::<uuid::Uuid, _>("entry_id").ok().map(|i| i.to_string()),
                "malo_id":         r.try_get::<Option<String>, _>("malo_id").ok().flatten(),
                "mandatsref":      r.try_get::<String, _>("mandatsref").ok(),
                "end_to_end_id":   r.try_get::<String, _>("end_to_end_id").ok(),
                "payment_info_id": r.try_get::<String, _>("payment_info_id").ok(),
                "sequence_type":   r.try_get::<String, _>("sequence_type").ok(),
                "amount_ct":       r.try_get::<i64, _>("amount_ct").ok(),
                "status":          r.try_get::<String, _>("status").ok(),
                "status_reason":   r.try_get::<Option<String>, _>("status_reason").ok().flatten(),
            })).collect::<Vec<_>>(),
        }))
        .into_response(),
        Err(e) => ApiError::internal(e).into_response(),
    }
}

// ── Internal helpers ─────────────────────────────────────────────────────────

/// Submit a pain.001 XML to the configured bank adapter and update `submitted_at`.
///
/// A submission failure is logged and does not roll back the payout order — the
/// order stands and can be re-submitted. A failure to *record* an accepted
/// submission is the dangerous one: the money has moved and the row still reads
/// unsubmitted, which is what an operator resubmits by hand. It is logged at
/// `error` with the `end_to_end_ref` the bank now holds, so the reconciliation
/// starts from the reference rather than from the missing stamp.
pub(crate) async fn submit_pain001_to_bank(
    bank_url: &str,
    api_key: Option<&str>,
    pain_xml: &str,
    end_to_end_ref: &str,
    pool: &PgPool,
    tenant: &str,
) {
    // `bank_url` is the full submission endpoint, so the upstream is addressed
    // at it with an empty path — the point here is uniform credential handling,
    // not path composition.
    let bank = mako_service::http::Upstream::new(
        "bank adapter",
        bank_url,
        api_key.map(|k| secrecy::SecretString::from(k.to_owned())),
        mako_service::http::default_client(),
    );
    let req = bank
        .post("")
        .header("Content-Type", "application/xml")
        .body(pain_xml.to_owned());

    match req.send().await {
        Ok(resp) if resp.status().is_success() => {
            let now = time::OffsetDateTime::now_utc();
            let recorded = sqlx::query(
                "UPDATE eeg_payout_orders SET submitted_at = $1, pain002_status = 'PDNG' \
                 WHERE end_to_end_ref = $2 AND tenant = $3",
            )
            .bind(now)
            .bind(end_to_end_ref)
            .bind(tenant)
            .execute(pool)
            .await;
            match recorded {
                Ok(r) if r.rows_affected() == 1 => {
                    tracing::info!(end_to_end_ref, "accountingd: pain.001 submitted to bank");
                }
                Ok(r) => tracing::error!(
                    end_to_end_ref,
                    rows_affected = r.rows_affected(),
                    "accountingd: pain.001 accepted by the bank but no payout order \
                     carries that end-to-end reference — the submission is unrecorded \
                     and must not be repeated"
                ),
                Err(e) => tracing::error!(
                    error = %e,
                    end_to_end_ref,
                    "accountingd: pain.001 accepted by the bank but `submitted_at` could \
                     not be written — the order still reads unsubmitted and must not be \
                     resubmitted before the bank statement is reconciled"
                ),
            }
        }
        Ok(resp) => {
            tracing::warn!(
                status = %resp.status(),
                end_to_end_ref,
                "accountingd: bank adapter rejected pain.001"
            );
        }
        Err(e) => {
            tracing::warn!(error = %e, end_to_end_ref, "accountingd: bank submit failed");
        }
    }
}

// ── Aging analysis ────────────────────────────────────────────────────────────

/// `GET /api/v1/aging` — open-receivables aging report.
///
/// Groups overdue account balances into four buckets:
/// `0-30d` · `31-60d` · `61-90d` · `>90d`
///
/// Uses the oldest unresolved dunning case issued_at as the "overdue since" date
/// when present; falls back to `accounts.updated_at` otherwise.
#[utoipa::path(
    get,
    path = "/api/v1/aging",
    tag = "books",
    responses(
        (status = 200, description = "Done", body = serde_json::Value),
        (status = 403, description = "Cedar `read-books` refused", body = ApiError),
    ),
)]
pub async fn get_aging(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
) -> impl IntoResponse {
    if let Err(e) = cedar.check(&claims.principal(), "read-books", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    match crate::pg::list_aging_buckets(&pool, &cfg.tenant).await {
        Ok(buckets) => {
            let total_ct: i64 = buckets.iter().map(|b| b.total_ct).sum();
            let total_accounts: i64 = buckets.iter().map(|b| b.account_count).sum();
            Json(serde_json::json!({
                "tenant": cfg.tenant,
                "total_overdue_ct": total_ct,
                "total_overdue_eur": format_ct_as_eur(total_ct),
                "total_overdue_accounts": total_accounts,
                "buckets": buckets,
            }))
            .into_response()
        }
        Err(e) => ApiError::internal(e).into_response(),
    }
}

// ── Interest charges (Verzugszinsen §288 BGB) ─────────────────────────────────

/// `GET /api/v1/accounts/{malo_id}/interest-charges` — list interest charges.
#[utoipa::path(
    get,
    path = "/api/v1/accounts/{malo_id}/interest-charges",
    tag = "accounts",
    params(
        ("malo_id" = String, Path, description = "11-digit Marktlokations-ID"),
        AccountQuery,
    ),
    responses(
        (status = 200, description = "Done", body = serde_json::Value),
        (status = 403, description = "Cedar `read-account` refused", body = ApiError),
    ),
)]
pub async fn get_interest_charges(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    Path(malo_id): Path<String>,
    Query(q): Query<AccountQuery>,
) -> impl IntoResponse {
    if let Err(e) = cedar.check(&claims.principal(), "read-account", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    let lf_mp_id = q.lf_mp_id.as_deref().unwrap_or(&cfg.lf_mp_id);
    let account = match fetch_account(&pool, &malo_id, lf_mp_id, &cfg.tenant).await {
        Ok(Some(a)) => a,
        Ok(None) => return account_not_found(&malo_id),
        Err(e) => return ApiError::internal(e).into_response(),
    };
    match crate::pg::list_interest_charges(&pool, account.account_id, &cfg.tenant, 200).await {
        Ok(rows) => Json(rows).into_response(),
        Err(e) => ApiError::internal(e).into_response(),
    }
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateInterestChargeRequest {
    pub lf_mp_id: Option<String>,
    pub invoice_reference: Option<String>,
    pub principal_ct: i64,
    pub period_from: String,
    pub period_to: String,
}

/// `POST /api/v1/accounts/{malo_id}/interest-charges` — calculate and book Verzugszinsen.
///
/// Calculates interest per §288 BGB against the §247 BGB Basiszinssatz in force
/// on `period_from`, read from `ecb_base_rates`, at the Absatz the account's
/// recorded Verbraucher status decides (`accounts.verbraucher`, from the
/// vertragd contract) — the request does not state it. Creates a `VERZUGSZINSEN`
/// ledger entry — §275 HGB reports Zinsen on their own line — and records the
/// charge in `interest_charges` for audit. Fails when no Basiszinssatz is
/// seeded for the period: the rate is announced, not estimated.
#[utoipa::path(
    post,
    path = "/api/v1/accounts/{malo_id}/interest-charges",
    tag = "accounts",
    params(
        ("malo_id" = String, Path, description = "11-digit Marktlokations-ID"),
    ),
    request_body = CreateInterestChargeRequest,
    responses(
        (status = 201, description = "Created", body = serde_json::Value),
        (status = 403, description = "Cedar `post-entry` refused", body = ApiError),
        (status = 400, description = "A malformed parameter", body = ApiError),
        (status = 422, description = "A refusal naming the rule that decided", body = ApiError),
    ),
)]
pub async fn post_interest_charge(
    Extension(pool): Extension<PgPool>,
    Extension(ledger): Extension<Arc<crate::ledger::PgLedger>>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Path(malo_id): Path<String>,
    Json(req): Json<CreateInterestChargeRequest>,
) -> impl IntoResponse {
    if let Err(e) = cedar.check(&claims.principal(), "post-entry", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    use time::format_description::well_known::Iso8601;

    let lf_mp_id = req.lf_mp_id.as_deref().unwrap_or(&cfg.lf_mp_id);
    let account = match fetch_account(&pool, &malo_id, lf_mp_id, &cfg.tenant).await {
        Ok(Some(a)) => a,
        Ok(None) => return account_not_found(&malo_id),
        Err(e) => return ApiError::internal(e).into_response(),
    };

    let period_from = match time::Date::parse(&req.period_from, &Iso8601::DEFAULT) {
        Ok(d) => d,
        Err(_) => return ApiError::bad_request("invalid period_from").into_response(),
    };
    let period_to = match time::Date::parse(&req.period_to, &Iso8601::DEFAULT) {
        Ok(d) => d,
        Err(_) => return ApiError::bad_request("invalid period_to").into_response(),
    };
    if req.principal_ct <= 0 {
        return ApiError::bad_request("principal_ct must be > 0").into_response();
    }

    match crate::pg::create_interest_charge(
        &ledger,
        &pool,
        account.account_id,
        &cfg.tenant,
        &malo_id,
        lf_mp_id,
        req.invoice_reference.as_deref(),
        req.principal_ct,
        period_from,
        period_to,
    )
    .await
    {
        Ok(charge) => (StatusCode::CREATED, Json(charge)).into_response(),
        Err(e) => refusal(e).into_response(),
    }
}

// ── Payment plans (Zahlungsvereinbarung) ──────────────────────────────────────

/// `GET /api/v1/accounts/{malo_id}/payment-plans` — list payment plans for a MaLo.
#[utoipa::path(
    get,
    path = "/api/v1/accounts/{malo_id}/payment-plans",
    tag = "accounts",
    params(
        ("malo_id" = String, Path, description = "11-digit Marktlokations-ID"),
        AccountQuery,
    ),
    responses(
        (status = 200, description = "Done", body = serde_json::Value),
        (status = 403, description = "Cedar `read-account` refused", body = ApiError),
    ),
)]
pub async fn get_payment_plans(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    Path(malo_id): Path<String>,
    Query(q): Query<AccountQuery>,
) -> impl IntoResponse {
    if let Err(e) = cedar.check(&claims.principal(), "read-account", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    let lf_mp_id = q.lf_mp_id.as_deref().unwrap_or(&cfg.lf_mp_id);
    let account = match fetch_account(&pool, &malo_id, lf_mp_id, &cfg.tenant).await {
        Ok(Some(a)) => a,
        Ok(None) => return account_not_found(&malo_id),
        Err(e) => return ApiError::internal(e).into_response(),
    };
    match crate::pg::list_payment_plans(&pool, account.account_id, &cfg.tenant).await {
        Ok(rows) => Json(rows).into_response(),
        Err(e) => ApiError::internal(e).into_response(),
    }
}

/// `POST /api/v1/accounts/{malo_id}/payment-plans` — create a Zahlungsvereinbarung.
///
/// Creates a structured payment plan with an auto-generated installment schedule.
/// An ACTIVE plan suppresses automatic Sperrung escalation (Mahnstufe 3).
#[utoipa::path(
    post,
    path = "/api/v1/accounts/{malo_id}/payment-plans",
    tag = "accounts",
    params(
        ("malo_id" = String, Path, description = "11-digit Marktlokations-ID"),
    ),
    request_body = crate::pg::CreatePaymentPlanRequest,
    responses(
        (status = 201, description = "Created", body = serde_json::Value),
        (status = 403, description = "Cedar `post-entry` refused", body = ApiError),
        (status = 422, description = "A refusal naming the rule that decided", body = ApiError),
    ),
)]
pub async fn post_payment_plan(
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Path(malo_id): Path<String>,
    Json(mut req): Json<crate::pg::CreatePaymentPlanRequest>,
) -> impl IntoResponse {
    if let Err(e) = cedar.check(&claims.principal(), "post-entry", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    req.malo_id = malo_id;
    match crate::pg::create_payment_plan(&pool, &cfg.tenant, &cfg.lf_mp_id, req).await {
        Ok(id) => (
            StatusCode::CREATED,
            Json(serde_json::json!({ "plan_id": id })),
        )
            .into_response(),
        Err(e) => refusal(e).into_response(),
    }
}

/// `GET /api/v1/payment-plans/{plan_id}` — get a payment plan with installments.
#[utoipa::path(
    get,
    path = "/api/v1/payment-plans/{plan_id}",
    tag = "accounts",
    params(
        ("plan_id" = uuid::Uuid, Path, description = "The payment plan"),
    ),
    responses(
        (status = 200, description = "Done", body = serde_json::Value),
        (status = 403, description = "Cedar `read-account` refused", body = ApiError),
        (status = 404, description = "No such payment plan", body = ApiError),
    ),
)]
pub async fn get_payment_plan(
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    Path(plan_id): Path<Uuid>,
) -> impl IntoResponse {
    if let Err(e) = cedar.check(&claims.principal(), "read-account", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    match crate::pg::get_payment_plan_with_installments(&pool, plan_id, &cfg.tenant).await {
        Ok(Some((plan, installments))) => Json(serde_json::json!({
            "plan": plan,
            "installments": installments,
        }))
        .into_response(),
        Ok(None) => {
            ApiError::not_found(format!("payment plan {plan_id} not found")).into_response()
        }
        Err(e) => ApiError::internal(e).into_response(),
    }
}

/// `DELETE /api/v1/payment-plans/{plan_id}` — cancel a payment plan.
#[utoipa::path(
    delete,
    path = "/api/v1/payment-plans/{plan_id}",
    tag = "accounts",
    params(
        ("plan_id" = uuid::Uuid, Path, description = "The payment plan"),
    ),
    responses(
        (status = 204, description = "Done"),
        (status = 403, description = "Cedar `post-entry` refused", body = ApiError),
        (status = 422, description = "A refusal naming the rule that decided", body = ApiError),
    ),
)]
pub async fn delete_payment_plan(
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Extension<Arc<AccountingdConfig>>,
    claims: Claims,
    Extension(cedar): Extension<Arc<CedarEnforcer>>,
    Path(plan_id): Path<Uuid>,
) -> impl IntoResponse {
    if let Err(e) = cedar.check(&claims.principal(), "post-entry", &cfg.tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }
    match crate::pg::cancel_payment_plan(&pool, plan_id, &cfg.tenant, Some(claims.sub())).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => refusal(e).into_response(),
    }
}

#[cfg(test)]
mod error_mapping_tests {
    use super::{SettleError, refusal};
    use axum::{http::StatusCode, response::IntoResponse as _};
    use mako_service::ApiError;

    /// A database failure under a write is a `500` with an `error_id`, never a
    /// `422` carrying the driver's text.
    #[tokio::test]
    async fn a_database_failure_under_a_write_is_a_500_without_its_text() {
        let e = anyhow::Error::new(sqlx::Error::PoolTimedOut).context("update account");
        let res = refusal(e).into_response();
        assert_eq!(res.status(), StatusCode::INTERNAL_SERVER_ERROR);
        let body: serde_json::Value = serde_json::from_slice(
            &axum::body::to_bytes(res.into_body(), 1 << 16)
                .await
                .unwrap(),
        )
        .unwrap();
        assert!(body["error_id"].is_string(), "{body}");
        assert!(!body.to_string().contains("pool"), "{body}");
    }

    /// A refusal of the input keeps its sentence.
    #[test]
    fn a_refused_input_is_a_422_with_its_sentence() {
        let e = refusal(anyhow::anyhow!("abschlag_ct must not be negative"));
        assert_eq!(e.status(), StatusCode::UNPROCESSABLE_ENTITY);
        assert!(e.to_string().contains("abschlag_ct"));
    }

    /// The annual worker retries a server-side failure and only that.
    #[test]
    fn only_a_server_side_settlement_failure_is_transient() {
        assert!(SettleError(ApiError::internal(anyhow::anyhow!("db"))).is_transient());
        assert!(!SettleError(ApiError::NotFound).is_transient());
        assert!(!SettleError(ApiError::unprocessable("no IBAN")).is_transient());
    }
}
