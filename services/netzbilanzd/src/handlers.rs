//! HTTP handlers for `netzbilanzd`.
//!
//! Every handler returns [`mako_service::ApiResult`], so failures render as one
//! JSON problem body with the right status, and an internal error is logged
//! rather than echoed. Hand-rolled `(StatusCode, e.to_string())` tuples return
//! bare text and put database error strings — table names, constraint names,
//! sometimes the connection string — in the response body.

use std::sync::Arc;

use axum::{
    Extension,
    extract::{Path, Query},
    http::StatusCode,
};
use mako_markt::{makod_client::MakodClient, marktd_client::MarktdClient};
use mako_service::{ApiError, ApiResult, Json, cedar::CedarEnforcer, oidc::Claims};
use serde::Deserialize;
use sqlx::PgPool;
use uuid::Uuid;

use crate::billing::{self, Resolver};
use crate::config::NetzbilanzConfig;
use crate::pg::{self, AuditQuery, DraftFilter, InsertDraftError, NewDraft};
use crate::request::{BillingRunRequest, SettlementRequest};

/// Shorthand for the handler's shared state.
type Cfg = Extension<Arc<NetzbilanzConfig>>;
/// Shorthand for the Cedar enforcer every routed handler consults.
pub(crate) type Authz = Extension<Arc<CedarEnforcer>>;

/// Authorize `action` for the caller against the service tenant.
///
/// Authentication establishes *who* is calling; this decides what they may do,
/// and every routed handler runs it before it reads a row or reaches the wire.
/// A token alone must not be enough to send an INVOIC to a market partner over
/// AS4, reverse one that partner already holds, mark a receivable paid, or
/// export the tenant's § 147 AO record for a whole period.
///
/// The denial reason names the principal, the action and the tenant, and goes
/// to the log rather than the response: the caller learns that it may not, not
/// which policy shape would let it.
///
/// # Errors
///
/// `403` when the policy does not permit the action.
pub(crate) fn authorize(
    enforcer: &CedarEnforcer,
    claims: &Claims,
    action: &'static str,
    tenant: &str,
) -> ApiResult<()> {
    enforcer
        .check(&claims.principal(), action, tenant)
        .map_err(|e| {
            tracing::warn!(action, sub = %claims.sub(), reason = %e, "netzbilanzd: authorization denied");
            ApiError::Forbidden
        })
}

// Every JSON request body in this service is `deny_unknown_fields`, for the
// reason [`crate::request`] spells out: a field that is accepted and ignored is
// a charge that silently does not happen. A misspelt `konzessionsabgabe` on a
// GGV run drops the Konzessionsabgabe; a misspelt `dispatch_kwh_override` on a
// Kostenblatt compute falls back to `edmd` without saying so. Query strings are
// deliberately not strict — an unknown query parameter is a cache-buster or a
// proxy artefact, not a missing charge.

/// Positions one `POST /billing/run` may carry.
///
/// A GGV building, a Turnus batch or a monthly MMM sweep all sit far below
/// this; anything above it is a portfolio job that belongs in several runs.
const MAX_POSITIONS_PER_RUN: usize = 1_000;

// ── CloudEvents ───────────────────────────────────────────────────────────────

/// Enqueue a business CloudEvent in the caller's transaction.
///
/// The event and the write it describes commit together; the subscription
/// worker fans it out to every matching webhook endpoint with at-least-once
/// semantics, signing and dead-lettering, and the retention window prunes it.
async fn emit<P: mako_service::EventPayload>(
    conn: &mut sqlx::PgConnection,
    cfg: &NetzbilanzConfig,
    draft_id: uuid::Uuid,
    payload: &P,
) -> Result<(), sqlx::Error> {
    let ce = mako_service::CloudEvent::typed(
        mako_service::source("netzbilanzd", &cfg.tenant),
        draft_id.to_string(),
        payload,
    )
    .map_err(|error| sqlx::Error::Encode(Box::new(error)))?;
    mako_service::outbox::enqueue(conn, &ce).await
}

// ── POST /api/v1/billing/run ──────────────────────────────────────────────────

/// `POST /api/v1/billing/run`
///
/// Settle every position, render each as a BO4E `Rechnung`, check it, and store
/// it as a draft. The whole run is one transaction: invoice numbers, drafts and
/// `invoic.drafted` events commit together, so a failed run consumes no invoice
/// number and leaves no orphaned event.
///
/// # Errors
///
/// - `422` when a position does not describe a computable settlement.
/// - `409` when a position's MaLo, period and Prüfidentifikator are already billed.
#[utoipa::path(
    post,
    path = "/api/v1/billing/run",
    tag = "billing",
    request_body(content = serde_json::Value, description = "`BillingRunRequest`: the positions to settle and the Rechnungsdatum"),
    responses(
        (status = 201, description = "The drafts, numbered and checked", body = serde_json::Value),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 409, description = "A position's MaLo, period and Prüfidentifikator are already billed", body = ApiError),
        (status = 422, description = "A position does not describe a computable settlement", body = ApiError),
    )
)]
pub async fn run_billing(
    claims: Claims,
    Extension(cedar): Authz,
    Extension(pool): Extension<PgPool>,
    Extension(marktd): Extension<Arc<MarktdClient>>,
    Extension(cfg): Cfg,
    Json(mut req): Json<BillingRunRequest>,
) -> ApiResult<(StatusCode, Json<serde_json::Value>)> {
    authorize(&cedar, &claims, "run-settlement", &cfg.tenant)?;
    if req.positions.is_empty() {
        return Err(ApiError::bad_request("positions must not be empty"));
    }
    // The whole run is one transaction, so its size is how long a pooled
    // connection and the Rechnungskreis row lock are held. An unbounded run
    // blocks every concurrent billing job behind it for as long as it takes.
    if req.positions.len() > MAX_POSITIONS_PER_RUN {
        return Err(ApiError::bad_request(format!(
            "a billing run carries at most {MAX_POSITIONS_PER_RUN} positions ({} supplied) — \
             split it; every run is one transaction",
            req.positions.len()
        )));
    }
    let drafted = draft_positions(
        &pool,
        &marktd,
        &cfg,
        &mut req.positions,
        req.invoice_date,
        req.due_date,
        req.rechnungskreis.as_deref(),
    )
    .await?;
    Ok((
        StatusCode::CREATED,
        Json(serde_json::json!({ "drafted": drafted.len(), "drafts": drafted })),
    ))
}

/// Resolve, settle, render, check and store a batch of positions in one
/// transaction, emitting one `invoic.drafted` event per draft.
///
/// The whole batch is atomic. A run that bills six of nine tenants of a §42b
/// building and reports success is worse than one that bills none: the missing
/// three are invisible, and re-running trips the double-billing guard on the six
/// that did land.
///
/// # Errors
///
/// - `409` when a position's MaLo, period and Prüfidentifikator are already billed.
/// - `422` when a position does not describe a computable settlement, or when
///   its Zahlungsziel is unset or breaks a published bound
///   ([`crate::zahlungsziel`]).
pub async fn draft_positions(
    pool: &PgPool,
    marktd: &Arc<MarktdClient>,
    cfg: &NetzbilanzConfig,
    positions: &mut [crate::request::BillingPositionRequest],
    invoice_date: time::Date,
    requested_due_date: Option<time::Date>,
    rechnungskreis: Option<&str>,
) -> ApiResult<Vec<serde_json::Value>> {
    if let Some(due_date) = requested_due_date
        && due_date < invoice_date
    {
        return Err(ApiError::unprocessable(format!(
            "due_date {due_date} is before invoice_date {invoice_date}"
        )));
    }

    // Auto-fetch runs before the transaction opens: it is network I/O, and
    // holding a transaction across it pins a pooled connection for the duration
    // of every marktd round-trip.
    let mut resolver = Resolver::new(marktd);
    for position in &mut *positions {
        resolver.resolve(position).await?;
    }

    let mut tx = pool.begin().await.map_err(ApiError::from)?;
    let mut drafted = Vec::with_capacity(positions.len());

    for position in &*positions {
        let settlement =
            billing::settle(position).map_err(|e| ApiError::unprocessable(format!("{e:#}")))?;

        let rechnungsnummer =
            pg::next_rechnungsnummer(&mut tx, &cfg.tenant, rechnungskreis, invoice_date.year())
                .await
                .map_err(ApiError::Internal)?;

        let abschlaege = pg::load_abschlaege(
            &mut tx,
            &cfg.tenant,
            &position.malo_id,
            &position.abschlaege,
        )
        .await
        .map_err(ApiError::Internal)?
        .map_err(|problems| {
            ApiError::unprocessable(format!(
                "these Abschlagsrechnungen cannot be deducted: {}",
                problems.join("; ")
            ))
        })?;

        let due_date = crate::zahlungsziel::faellig(
            cfg.zahlungsziel_werktage,
            invoice_date,
            requested_due_date,
            settlement.settlement_type.default_pid(),
            settlement.sparte,
            billing::zu_zahlen_eur(&settlement, &abschlaege) < rust_decimal::Decimal::ZERO,
            false,
        )?;
        let settled = billing::render_and_check(
            settlement,
            rechnungsnummer.clone(),
            invoice_date,
            due_date,
            billing::DocumentFacts {
                cadence: position.cadence,
                abschlaege,
                artikel_ids: billing::DocumentFacts::artikel_ids_of(&position.settlement),
                ..billing::DocumentFacts::default()
            },
        );
        billing::refuse_unissuable(position, &settled)
            .map_err(|e| ApiError::unprocessable(format!("{e:#}")))?;
        crate::zahlungsziel::refuse_unzulaessig(&settled.report)?;
        let id = store(
            &mut tx,
            cfg,
            position,
            &settled,
            "RECHNUNG",
            None,
            None,
            invoice_date,
            due_date,
        )
        .await?;

        emit(
            &mut tx,
            cfg,
            id,
            &crate::events::Drafted::Original {
                draft_id: id.to_string(),
                tenant: &cfg.tenant,
                malo_id: &position.malo_id,
                rechnungsnummer: &rechnungsnummer,
                pid: settled.pid,
                check_outcome: pg::outcome_str(settled.report.outcome),
                brutto_eur: settled.settlement.steuer.brutto_eur().to_string(),
                zu_zahlen_eur: settled.zu_zahlen_eur.to_string(),
            },
        )
        .await
        .map_err(ApiError::from)?;

        drafted.push(serde_json::json!({
            "draft_id": id,
            "malo_id": position.malo_id,
            "rechnungsnummer": rechnungsnummer,
            "pid": settled.pid,
            "sparte": sparte_code(position.settlement.sparte()),
            "check_outcome": pg::outcome_str(settled.report.outcome),
            // Surfaced, not merely stored: a run that produced ten Warn drafts
            // and said nothing is a run whose warnings nobody read.
            "check_findings": settled.report.findings,
            "settlement_warnings": settled.settlement.warnings,
            "netto_eur": settled.settlement.total_eur.to_string(),
            "steuer_eur": settled.settlement.steuer.steuer_eur.to_string(),
            "brutto_eur": settled.settlement.steuer.brutto_eur().to_string(),
            // What is owed after any Abschläge — the figure the payment run uses.
            "zu_zahlen_eur": settled.zu_zahlen_eur.to_string(),
        }));
    }

    tx.commit().await.map_err(ApiError::from)?;
    Ok(drafted)
}

/// Persist one settled invoice and the Abschlagsrechnungen it settles,
/// translating a double-billing conflict into 409.
///
/// The two writes are one transaction step: an invoice that deducts an Anzahlung
/// without the record of having done so lets the next invoice deduct it again.
#[expect(
    clippy::too_many_arguments,
    reason = "each argument is a separate input of this operation; a parameter struct would exist for this one call"
)]
async fn store(
    conn: &mut sqlx::PgConnection,
    cfg: &NetzbilanzConfig,
    position: &crate::request::BillingPositionRequest,
    settled: &billing::SettledInvoice,
    rechnungsart: &str,
    original_draft_id: Option<Uuid>,
    korrektur_grund: Option<&str>,
    invoice_date: time::Date,
    due_date: time::Date,
) -> ApiResult<Uuid> {
    let sparte = sparte_code(position.settlement.sparte());
    let settlement_type = format!("{:?}", settled.settlement.settlement_type);
    let draft = NewDraft {
        tenant: &cfg.tenant,
        malo_id: &position.malo_id,
        sender_mp_id: &settled.settlement.sender_mp_id,
        recipient_mp_id: &settled.settlement.recipient_mp_id,
        pid: i32::try_from(settled.pid).unwrap_or_default(),
        sparte,
        settlement_type: &settlement_type,
        period_from: position.period_from,
        period_to: position.period_to,
        rechnungsnummer: &settled.rechnungsnummer,
        invoice_date,
        due_date,
        settlement_input: serde_json::to_value(&position.settlement)
            .map_err(|e| ApiError::Internal(anyhow::Error::new(e)))?,
        rechnung: serde_json::to_value(&settled.rechnung)
            .map_err(|e| ApiError::Internal(anyhow::Error::new(e)))?,
        netto_eur_units: billing::eur_units(settled.settlement.total_eur)
            .map_err(ApiError::Internal)?,
        steuer_eur_units: billing::eur_units(settled.settlement.steuer.steuer_eur)
            .map_err(ApiError::Internal)?,
        brutto_eur_units: billing::eur_units(settled.settlement.steuer.brutto_eur())
            .map_err(ApiError::Internal)?,
        zu_zahlen_eur_units: billing::eur_units(settled.zu_zahlen_eur)
            .map_err(ApiError::Internal)?,
        steuer_kategorie: settled.settlement.steuer.kategorie.code(),
        steuer_satz_prozent: settled.settlement.steuer.satz_prozent,
        check_outcome: settled.report.outcome,
        check_findings: serde_json::to_value(&settled.report.findings)
            .map_err(|e| ApiError::Internal(anyhow::Error::new(e)))?,
        settlement_warnings: serde_json::to_value(&settled.settlement.warnings)
            .map_err(|e| ApiError::Internal(anyhow::Error::new(e)))?,
        rechnungsart,
        original_draft_id,
        korrektur_grund,
    };
    fn conflict(e: InsertDraftError, malo_id: &str) -> ApiError {
        match e {
            InsertDraftError::AlreadyBilled
            | InsertDraftError::AbschlagAlreadyBilled
            | InsertDraftError::AbschlagAlreadyDeducted
            | InsertDraftError::DuplicateRechnungsnummer
            | InsertDraftError::AlreadyReversed => ApiError::conflict(format!("{malo_id} ({e})")),
            InsertDraftError::Database(e) => ApiError::Internal(e),
        }
    }
    let id = pg::insert_draft(conn, &draft)
        .await
        .map_err(|e| conflict(e, &position.malo_id))?;

    // The deduction and the record of it are written together. An Abschlag is
    // an Anzahlung settled once; without this row the next monthly invoice can
    // name the same one and deduct it again, and both documents are
    // well-formed.
    pg::record_abschlag_verrechnungen(conn, &cfg.tenant, id, &position.abschlaege)
        .await
        .map_err(|e| conflict(e, &position.malo_id))?;
    Ok(id)
}

/// The three amounts an invoice states, in units of 10⁻⁵ EUR.
///
/// Compared as a whole rather than field by field: a reversal that matches the
/// net but not the tax is not a reversal, and asserting on one number is how
/// that goes unnoticed.
#[derive(Debug, PartialEq, Eq)]
struct Totals {
    netto: i64,
    steuer: i64,
    brutto: i64,
}

impl Totals {
    /// The totals a settlement result carries.
    fn of(settlement: &grid_billing::SettlementResult) -> anyhow::Result<Self> {
        Ok(Self {
            netto: billing::eur_units(settlement.total_eur)?,
            steuer: billing::eur_units(settlement.steuer.steuer_eur)?,
            brutto: billing::eur_units(settlement.steuer.brutto_eur())?,
        })
    }
}

impl std::fmt::Display for Totals {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "netto {} + Steuer {} = brutto {} EUR",
            billing::format_eur(self.netto),
            billing::format_eur(self.steuer),
            billing::format_eur(self.brutto),
        )
    }
}

/// The `sparte` column's value for a settlement.
const fn sparte_code(sparte: grid_billing::Sparte) -> &'static str {
    match sparte {
        grid_billing::Sparte::Strom => "STROM",
        grid_billing::Sparte::Gas => "GAS",
    }
}

// ── GET /api/v1/billing/drafts ────────────────────────────────────────────────

/// Query string for the draft listing.
#[derive(Debug, Deserialize)]
pub struct DraftsQuery {
    /// Lifecycle status.
    pub status: Option<String>,
    /// MaLo-ID.
    pub malo_id: Option<String>,
    /// Issuing party.
    pub sender_mp_id: Option<String>,
    /// Billed party.
    pub recipient_mp_id: Option<String>,
    /// BDEW Prüfidentifikator.
    pub pid: Option<i32>,
    /// `STROM` or `GAS` — PID 31002 and 31005 are shared between the Sparten,
    /// so the Prüfidentifikator alone cannot separate them.
    pub sparte: Option<String>,
    /// `invoic-checker` verdict.
    pub check_outcome: Option<String>,
    /// `RECHNUNG` / `STORNORECHNUNG` / `KORREKTURRECHNUNG`.
    pub rechnungsart: Option<String>,
    /// `next_cursor` from the previous page.
    pub after: Option<String>,
    /// Maximum rows (capped at 1 000).
    pub limit: Option<i64>,
}

/// Normalise a caller-supplied Sparte to the stored code, or refuse it.
///
/// `sparte=strom` and `sparte=Strom` are the same question; `sparte=STORM` is a
/// typo that would otherwise return an empty page and read as "no gas invoices
/// exist".
fn sparte_filter(raw: Option<&str>) -> ApiResult<Option<&'static str>> {
    match raw.map(str::trim) {
        None | Some("") => Ok(None),
        Some(v) if v.eq_ignore_ascii_case("strom") => Ok(Some("STROM")),
        Some(v) if v.eq_ignore_ascii_case("gas") => Ok(Some("GAS")),
        Some(other) => Err(ApiError::bad_request(format!(
            "sparte must be Strom or Gas, not {other:?}"
        ))),
    }
}

/// Parse a page cursor, refusing a malformed one rather than silently
/// restarting at page one — a caller walking pages would loop forever.
fn cursor(raw: Option<&str>) -> ApiResult<Option<pg::Cursor>> {
    match raw {
        None => Ok(None),
        Some(raw) => pg::Cursor::parse(raw).map(Some).ok_or_else(|| {
            ApiError::bad_request("after must be a next_cursor from a previous page")
        }),
    }
}

/// The cursor that resumes after the last row of a page, if the page is full.
///
/// A short page is the last one, and handing back a cursor there invites one
/// more round-trip that returns nothing.
fn next_cursor(rows: &[pg::DraftSummaryRow], limit: i64) -> Option<String> {
    let last = rows.last()?;
    (i64::try_from(rows.len()).unwrap_or(i64::MAX) >= limit)
        .then(|| pg::Cursor::encode(last.created_at, last.id))
        .flatten()
}

/// `GET /api/v1/billing/drafts`
///
/// # Errors
///
/// Propagates database failures as 500.
#[utoipa::path(
    get,
    path = "/api/v1/billing/drafts",
    tag = "billing",
    params(
        ("status" = Option<String>, Query, description = "Lifecycle status"),
        ("malo_id" = Option<String>, Query, description = "MaLo-ID"),
        ("sender_mp_id" = Option<String>, Query, description = "Issuing party"),
        ("recipient_mp_id" = Option<String>, Query, description = "Billed party"),
        ("pid" = Option<i32>, Query, description = "BDEW Prüfidentifikator"),
        ("sparte" = Option<String>, Query, description = "STROM or GAS"),
        ("check_outcome" = Option<String>, Query, description = "invoic-checker verdict"),
        ("rechnungsart" = Option<String>, Query, description = "RECHNUNG, STORNORECHNUNG or KORREKTURRECHNUNG"),
        ("after" = Option<String>, Query, description = "next_cursor of the previous page"),
        ("limit" = Option<i64>, Query, description = "Rows, at most 1 000"),
    ),
    extensions(("x-mcp" = json!({"tool":"list_drafts","level":"read","manual":true}))),
    responses(
        (status = 200, description = "A page of drafts", body = serde_json::Value),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 422, description = "A filter is refused", body = ApiError),
    )
)]
pub async fn list_drafts(
    claims: Claims,
    Extension(cedar): Authz,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Cfg,
    Query(q): Query<DraftsQuery>,
) -> ApiResult<Json<serde_json::Value>> {
    authorize(&cedar, &claims, "read-settlement", &cfg.tenant)?;
    let limit = q.limit.unwrap_or(100).clamp(1, 1_000);
    let filter = DraftFilter {
        status: q.status.as_deref(),
        malo_id: q.malo_id.as_deref(),
        sender_mp_id: q.sender_mp_id.as_deref(),
        recipient_mp_id: q.recipient_mp_id.as_deref(),
        pid: q.pid,
        sparte: sparte_filter(q.sparte.as_deref())?,
        check_outcome: q.check_outcome.as_deref(),
        rechnungsart: q.rechnungsart.as_deref(),
        after: cursor(q.after.as_deref())?,
        limit,
    };
    let rows = pg::list_drafts(&pool, &cfg.tenant, &filter)
        .await
        .map_err(ApiError::Internal)?;
    Ok(Json(serde_json::json!({
        "count": rows.len(),
        "next_cursor": next_cursor(&rows, limit),
        "drafts": rows,
    })))
}

/// `GET /api/v1/billing/drafts/{id}`
///
/// # Errors
///
/// `404` when the draft does not exist for this tenant.
#[utoipa::path(
    get,
    path = "/api/v1/billing/drafts/{id}",
    tag = "billing",
    params(
        ("id" = uuid::Uuid, Path, description = "The invoice draft"),
    ),
    extensions(("x-mcp" = json!({"tool":"get_draft","level":"read","manual":true}))),
    responses(
        (status = 200, description = "The draft with its BO4E document and findings", body = serde_json::Value),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 404, description = "No such draft", body = ApiError),
    )
)]
pub async fn get_draft(
    claims: Claims,
    Extension(cedar): Authz,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Cfg,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<pg::DraftRow>> {
    authorize(&cedar, &claims, "read-settlement", &cfg.tenant)?;
    pg::fetch_draft(&pool, &cfg.tenant, id)
        .await
        .map_err(ApiError::Internal)?
        .map(Json)
        .ok_or(ApiError::NotFound)
}

// ── PUT /api/v1/billing/drafts/{id}/dispatch ─────────────────────────────────

/// `PUT /api/v1/billing/drafts/{id}/dispatch`
///
/// Attaches any Fremdkosten, re-checks the document that will actually leave the
/// house, then hands it to `makod`. The re-check runs on the amended document,
/// not on the verdict stored at drafting time — that one describes a document
/// the counterparty never sees.
///
/// # Errors
///
/// - `404` when the draft does not exist for this tenant.
/// - `409` when it is no longer in `draft` status.
/// - `422` when the checker disputes the document, or `makod` refuses it.
#[utoipa::path(
    put,
    path = "/api/v1/billing/drafts/{id}/dispatch",
    tag = "billing",
    params(
        ("id" = uuid::Uuid, Path, description = "The invoice draft"),
    ),
    responses(
        (status = 200, description = "Dispatched as INVOIC through makod", body = serde_json::Value),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 404, description = "No such draft", body = ApiError),
        (status = 409, description = "No longer a draft", body = ApiError),
        (status = 422, description = "The checker disputes the document, or makod refuses it", body = ApiError),
    )
)]
pub async fn dispatch_draft(
    claims: Claims,
    Extension(cedar): Authz,
    Extension(pool): Extension<PgPool>,
    Extension(makod): Extension<Arc<MakodClient>>,
    Extension(marktd): Extension<Arc<MarktdClient>>,
    Extension(cfg): Cfg,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<serde_json::Value>> {
    authorize(&cedar, &claims, "dispatch-settlement", &cfg.tenant)?;
    let mut tx = pool.begin().await.map_err(ApiError::from)?;
    let outcome = dispatch_one(&mut tx, &makod, &marktd, &cfg, id).await?;
    emit(
        &mut tx,
        &cfg,
        id,
        &crate::events::Dispatched {
            draft_id: id.to_string(),
            tenant: &cfg.tenant,
            dispatch_ref: &outcome.dispatch_ref,
            rechnungsnummer: &outcome.rechnungsnummer,
        },
    )
    .await
    .map_err(ApiError::from)?;
    tx.commit().await.map_err(ApiError::from)?;

    Ok(Json(serde_json::json!({
        "draft_id": id,
        "status": "dispatched",
        "dispatch_ref": outcome.dispatch_ref,
        "rechnungsnummer": outcome.rechnungsnummer,
        "check_outcome": outcome.check_outcome,
    })))
}

/// What a successful dispatch produced.
struct DispatchOutcome {
    dispatch_ref: String,
    rechnungsnummer: String,
    check_outcome: &'static str,
}

/// Validate, amend and dispatch one draft inside an open transaction.
async fn dispatch_one(
    conn: &mut sqlx::PgConnection,
    makod: &MakodClient,
    marktd: &MarktdClient,
    cfg: &NetzbilanzConfig,
    id: Uuid,
) -> ApiResult<DispatchOutcome> {
    let row = pg::fetch_draft(&mut *conn, &cfg.tenant, id)
        .await
        .map_err(ApiError::Internal)?
        .ok_or(ApiError::NotFound)?;

    if row.status != "draft" {
        return Err(ApiError::conflict(format!(
            "draft is already {}",
            row.status
        )));
    }

    let mut rechnung: rubo4e::current::Rechnung = serde_json::from_value(row.rechnung.clone())
        .map_err(|e| ApiError::Internal(anyhow::Error::new(e).context("stored Rechnung")))?;

    // BO4E models external cost pass-through as a first-class `fremdkosten`
    // field. It does not need to travel as a free-text ZusatzAttribut, and the
    // LF's own parser reads the typed field.
    if let Some(fk) = pg::fetch_fremdkosten(&mut *conn, &cfg.tenant, id)
        .await
        .map_err(ApiError::Internal)?
    {
        let typed: rubo4e::current::Fremdkosten = serde_json::from_value(fk.fremdkosten_json)
            .map_err(|e| ApiError::Internal(anyhow::Error::new(e).context("stored Fremdkosten")))?;
        rechnung.fremdkosten = Some(Box::new(typed));
    }

    // The parties and the Marktlokation, as marktd records them now: the
    // INVOIC names each party's Firmenname and Anschrift (`NAD+MS`/`NAD+MR`)
    // and the Lieferanschrift and ID of the Marktlokation (`NAD+DP`,
    // `LOC+172`), none of which the settlement carries.
    let beteiligte = beteiligte(marktd, &row).await?;
    let mut rechnung = billing::mit_beteiligten(rechnung, &row.malo_id, beteiligte)
        .map_err(|e| ApiError::Internal(anyhow::Error::new(e)))?;

    // The outbound gate, at the one point where this document is *assembled at
    // runtime* rather than emitted whole by an engine: a stored Rechnung plus a
    // separately stored Fremdkosten, each valid when it was written, combined
    // here into a document no test has ever seen. `invoic-checker` below covers
    // the arithmetic; this covers what it does not — an out-of-schema enum
    // anywhere in the merged tree, and the BO4E-stated Storno rule.
    mako_markt::bo4e::ensure_conformant(&rechnung).map_err(|e| {
        ApiError::unprocessable_with(
            format!("this invoice is not a document mako may send: {e}"),
            e.detail().into(),
        )
    })?;

    let pid = u32::try_from(row.pid).unwrap_or_default();
    // Dispatched today, so received today at the earliest.
    let sparte = if row.sparte == "GAS" {
        grid_billing::Sparte::Gas
    } else {
        grid_billing::Sparte::Strom
    };
    let report = billing::check(
        &rechnung,
        &row.sender_mp_id,
        pid,
        mako_fristen::heute(),
        sparte,
    );
    if report.outcome == invoic_checker::CheckOutcome::Dispute {
        return Err(ApiError::unprocessable(format!(
            "invoic-checker disputes this invoice — fix it before dispatching: {}",
            report
                .findings
                .iter()
                .filter(|f| f.is_dispute)
                .map(|f| f.message.as_str())
                .collect::<Vec<_>>()
                .join("; ")
        )));
    }

    let command = makod_command(pid, &row.sparte)?;
    let settlement: SettlementRequest = serde_json::from_value(row.settlement_input.clone())
        .map_err(|e| {
            ApiError::Internal(anyhow::Error::new(e).context("stored settlement input"))
        })?;
    let kopf = billing::kopfdaten(&settlement, row.period_from);
    // `DTM+171` of a Stornorechnung is the Ursprungsrechnung's `DTM+137`
    // (MIG 2.8e 00019): the Rechnungsdatum the original went out with.
    let original_rechnungsdatum = match row.original_draft_id {
        Some(original_id) if row.rechnungsart == "STORNORECHNUNG" => {
            let original = pg::fetch_draft(&mut *conn, &cfg.tenant, original_id)
                .await
                .map_err(ApiError::Internal)?
                .ok_or_else(|| {
                    ApiError::Internal(anyhow::anyhow!(
                        "Storno {id} names original draft {original_id}, which does not exist"
                    ))
                })?;
            // `IMD` is Muss on the Stornorechnung too (31004): it states the
            // Rechnungstyp of the document it cancels.
            if rechnung.netznutzungrechnungstyp.is_none() {
                rechnung.netznutzungrechnungstyp = original
                    .rechnung
                    .get("netznutzungrechnungstyp")
                    .cloned()
                    .and_then(|t| serde_json::from_value(t).ok());
            }
            let datum = original
                .rechnung
                .get("rechnungsdatum")
                .cloned()
                .unwrap_or(serde_json::Value::Null);
            if datum.is_null() {
                return Err(ApiError::unprocessable(format!(
                    "the Ursprungsrechnung {} states no rechnungsdatum — the Stornorechnung \
                     names it (DTM+171)",
                    original.rechnungsnummer
                )));
            }
            datum
        }
        _ => serde_json::Value::Null,
    };
    let rechnung = billing::fuer_die_invoic(rechnung, &settlement);
    let payload =
        serde_json::to_value(&rechnung).map_err(|e| ApiError::Internal(anyhow::Error::new(e)))?;
    let accepted = makod
        .post_command(
            &format!("netzbilanzd-invoic-{id}"),
            &mako_markt::makod_client::ForwardCommand {
                command: command.to_owned(),
                marktrolle: Some(marktrolle_for(pid, &row.sparte).to_owned()),
                malo_id: Some(row.malo_id.clone()),
                melo_id: None,
                payload: serde_json::json!({
                    // The business key the inbound REMADV correlates on. It has
                    // to be the number printed on the document the counterparty
                    // received, and makod rejects the command without it.
                    "invoice_ref":     row.rechnungsnummer,
                    "sender_mp_id":    row.sender_mp_id,
                    "recipient_mp_id": row.recipient_mp_id,
                    "payer_role": match &settlement {
                        SettlementRequest::Msb(msb) => Some(msb.empfaenger_rolle.code()),
                        _ => None,
                    },
                    "pid":             pid,
                    "sparte":          row.sparte,
                    "rechnung":        payload,
                    "zugehoeriges_dokument":   kopf.zugehoeriges_dokument,
                    "preise_mp_id":            kopf.preise_mp_id,
                    "rechnungstyp":            kopf.rechnungstyp,
                    "ausfuehrungsdatum":       kopf.ausfuehrungsdatum.map(|d| d.to_string()),
                    "original_rechnungsdatum": original_rechnungsdatum,
                }),
            },
        )
        .await
        .map_err(|e| {
            tracing::warn!(error = %e, %id, "netzbilanzd: makod refused the INVOIC");
            ApiError::Unprocessable(format!("dispatch to makod failed: {e}"))
        })?;

    let dispatch_ref = accepted.process_id.to_string();
    let stored =
        serde_json::to_value(&rechnung).map_err(|e| ApiError::Internal(anyhow::Error::new(e)))?;
    let findings = serde_json::to_value(&report.findings)
        .map_err(|e| ApiError::Internal(anyhow::Error::new(e)))?;
    // The stored document is now the dispatched one, so the stored verdict has
    // to be the verdict on *it*. Keeping the drafting verdict beside an amended
    // document would describe something that was never sent.
    if !pg::mark_dispatched(
        &mut *conn,
        &cfg.tenant,
        id,
        &dispatch_ref,
        &stored,
        report.outcome,
        &findings,
    )
    .await
    .map_err(ApiError::Internal)?
    {
        return Err(ApiError::conflict("draft changed status concurrently"));
    }

    // A dispatched Stornorechnung is the point the original stops standing, so
    // this is where the Anzahlungen it had settled become available to the
    // Korrekturrechnung that replaces it. Doing it when the Storno was merely
    // *drafted* freed them against an invoice still in force, and a rejected
    // Storno then left them free with nothing having been reversed.
    if row.rechnungsart == "STORNORECHNUNG"
        && let Some(original_id) = row.original_draft_id
    {
        let released = pg::release_abschlag_verrechnungen(&mut *conn, &cfg.tenant, original_id)
            .await
            .map_err(ApiError::Internal)?;
        if released > 0 {
            tracing::info!(
                storno_draft_id = %id, original_draft_id = %original_id, released,
                "netzbilanzd: Storno dispatched — Abschlagsverrechnungen released"
            );
        }
    }

    Ok(DispatchOutcome {
        dispatch_ref,
        rechnungsnummer: row.rechnungsnummer,
        check_outcome: pg::outcome_str(report.outcome),
    })
}

/// The parties and the Marktlokation of a draft, as marktd records them.
///
/// Each is a refusal when marktd has none: the INVOIC would otherwise go out
/// with a party or a Lieferanschrift made up, and makod refuses that too —
/// this says which record to fix.
async fn beteiligte(marktd: &MarktdClient, row: &pg::DraftRow) -> ApiResult<billing::Beteiligte> {
    let partner = |mp_id: &str, rolle: &'static str, nad: &'static str| {
        let mp_id = mp_id.to_owned();
        async move {
            marktd
                .get_geschaeftspartner(&mp_id)
                .await
                .map_err(|e| ApiError::Internal(anyhow::anyhow!("marktd: {e}")))?
                .ok_or_else(|| {
                    ApiError::unprocessable(format!(
                        "marktd records no Geschäftspartner for the {rolle} {mp_id} — the INVOIC \
                         names its Firmenname and Anschrift ({nad}); record it with \
                         PUT /api/v1/partners/{mp_id}"
                    ))
                })
        }
    };
    let ersteller = partner(&row.sender_mp_id, "Rechnungsersteller", "NAD+MS").await?;
    let empfaenger = partner(&row.recipient_mp_id, "Rechnungsempfänger", "NAD+MR").await?;
    let marktlokation = marktd
        .get_marktlokation(&row.malo_id)
        .await
        .map_err(|e| ApiError::Internal(anyhow::anyhow!("marktd: {e}")))?
        .ok_or_else(|| {
            ApiError::unprocessable(format!(
                "marktd records no Marktlokation {} — the INVOIC names its Lieferanschrift \
                 (NAD+DP) and ID (LOC+172)",
                row.malo_id
            ))
        })?;
    Ok(billing::Beteiligte {
        ersteller,
        empfaenger,
        marktlokation,
    })
}

/// The `makod` command that carries a given Prüfidentifikator.
///
/// Shared invoice PIDs use the same command in both sectors.
fn makod_command(pid: u32, sparte: &str) -> ApiResult<&'static str> {
    match (pid, sparte) {
        // A payment on account. The Abschlag prices no energy, so nothing about
        // it is Sparte-specific.
        (31001, _) => Ok(mako_markt::commands::INVOIC_NNE_ABSCHLAG_STELLEN),
        (31002, _) => Ok(mako_markt::commands::INVOIC_NNE_STELLEN),
        // The Mindermenge (31005) and the Mehrmenge (31006, selbst
        // ausgestellt) are both the NB's MMM-Rechnung to the LF.
        (31005 | 31006, _) => Ok(mako_markt::commands::INVOIC_MMM_STELLEN),
        (31009, "STROM") => Ok(mako_markt::commands::WIM_MSB_RECHNUNG_STELLEN),
        // BK7-24-01-009 Kap. 5.4 — the GNB bills the LFG for abrechnungswürdige
        // Handlungen performed during the Sperrprozess.
        (31011, "GAS") => Ok(mako_markt::commands::INVOIC_SONSTIGE_LEISTUNG_STELLEN),
        (other, _) => Err(ApiError::Internal(anyhow::anyhow!(
            "no makod command for Prüfidentifikator {other} in {sparte}"
        ))),
    }
}

/// Market role for a dispatchable PID and sector.
fn marktrolle_for(pid: u32, sparte: &str) -> &'static str {
    match (pid, sparte) {
        (31009, _) => "MSB",
        // 31011 is Gas by construction; 31001 and 31002 carry both Sparten.
        (31011, _) | (_, "GAS") => "GNB",
        _ => "NB",
    }
}

// ── PUT /api/v1/billing/drafts/{id}/reject ───────────────────────────────────

/// Request body for a rejection.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RejectRequest {
    /// Why the operator is discarding the draft.
    pub reason: String,
}

/// `PUT /api/v1/billing/drafts/{id}/reject`
///
/// # Errors
///
/// `404` when the draft does not exist for this tenant or is no longer a draft.
#[utoipa::path(
    put,
    path = "/api/v1/billing/drafts/{id}/reject",
    tag = "billing",
    params(
        ("id" = uuid::Uuid, Path, description = "The invoice draft"),
    ),
    request_body(content = serde_json::Value, description = "`RejectRequest`: the reason"),
    responses(
        (status = 204, description = "Rejected"),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 404, description = "No such draft, or no longer a draft", body = ApiError),
    )
)]
pub async fn reject_draft(
    claims: Claims,
    Extension(cedar): Authz,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Cfg,
    Path(id): Path<Uuid>,
    Json(req): Json<RejectRequest>,
) -> ApiResult<StatusCode> {
    authorize(&cedar, &claims, "amend-settlement", &cfg.tenant)?;
    if req.reason.trim().is_empty() {
        return Err(ApiError::bad_request("reason must not be empty"));
    }
    if pg::reject_draft(&pool, &cfg.tenant, id, &req.reason)
        .await
        .map_err(ApiError::Internal)?
    {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::NotFound)
    }
}

// ── POST /api/v1/billing/drafts/dispatch-batch ────────────────────────────────

/// Request body for a batch dispatch.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DispatchBatchRequest {
    /// The drafts to dispatch.
    pub draft_ids: Vec<Uuid>,
}

/// `POST /api/v1/billing/drafts/dispatch-batch`
///
/// Each draft dispatches in its own transaction, so one refusal does not roll
/// back the ones that already went out.
///
/// # Errors
///
/// `400` for an empty or oversized batch.
#[utoipa::path(
    post,
    path = "/api/v1/billing/drafts/dispatch-batch",
    tag = "billing",
    request_body(content = serde_json::Value, description = "`DispatchBatchRequest`: the draft ids"),
    responses(
        (status = 200, description = "The outcome per draft", body = serde_json::Value),
        (status = 207, description = "The outcome per draft, at least one refused", body = serde_json::Value),
        (status = 400, description = "An empty or oversized batch", body = ApiError),
        (status = 403, description = "Cedar refused the action", body = ApiError),
    )
)]
pub async fn post_dispatch_batch(
    claims: Claims,
    Extension(cedar): Authz,
    Extension(pool): Extension<PgPool>,
    Extension(makod): Extension<Arc<MakodClient>>,
    Extension(marktd): Extension<Arc<MarktdClient>>,
    Extension(cfg): Cfg,
    Json(req): Json<DispatchBatchRequest>,
) -> ApiResult<(StatusCode, Json<serde_json::Value>)> {
    authorize(&cedar, &claims, "dispatch-settlement", &cfg.tenant)?;
    if req.draft_ids.is_empty() {
        return Err(ApiError::bad_request("draft_ids must not be empty"));
    }
    if req.draft_ids.len() > 500 {
        return Err(ApiError::bad_request("batch size must not exceed 500"));
    }

    let mut succeeded = Vec::new();
    let mut failures = Vec::new();
    for id in req.draft_ids {
        let mut tx = pool.begin().await.map_err(ApiError::from)?;
        match dispatch_one(&mut tx, &makod, &marktd, &cfg, id).await {
            Ok(outcome) => {
                let committed = async {
                    emit(
                        &mut tx,
                        &cfg,
                        id,
                        &crate::events::Dispatched {
                            draft_id: id.to_string(),
                            tenant: &cfg.tenant,
                            dispatch_ref: &outcome.dispatch_ref,
                            rechnungsnummer: &outcome.rechnungsnummer,
                        },
                    )
                    .await?;
                    tx.commit().await
                }
                .await;
                match committed {
                    Ok(()) => succeeded.push(serde_json::json!({
                        "draft_id": id,
                        "dispatch_ref": outcome.dispatch_ref,
                        "rechnungsnummer": outcome.rechnungsnummer,
                    })),
                    Err(e) => failures.push(failure(id, &e.to_string())),
                }
            }
            Err(e) => {
                // The transaction rolls back on drop, so a refused dispatch
                // leaves the draft exactly as it was.
                failures.push(failure(id, &e.to_string()));
            }
        }
    }

    let status = if failures.is_empty() {
        StatusCode::OK
    } else {
        StatusCode::MULTI_STATUS
    };
    Ok((
        status,
        Json(serde_json::json!({
            "succeeded": succeeded.len(),
            "failed": failures.len(),
            "dispatched": succeeded,
            "failures": failures,
        })),
    ))
}

fn failure(id: Uuid, reason: &str) -> serde_json::Value {
    serde_json::json!({ "draft_id": id, "reason": reason })
}

// ── POST /api/v1/billing/drafts/{id}/storno ───────────────────────────────────

/// Request body for a Stornorechnung.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StornoRequest {
    /// Why the settlement is being reversed.
    pub grund: grid_billing::KorrekturGrund,
    /// Issue date of the Stornorechnung. Defaults to today.
    #[serde(default)]
    pub invoice_date: Option<time::Date>,
    /// Payment due date. Absent, `zahlungsziel_werktage` Werktage after the
    /// issue date ([`crate::zahlungsziel::faellig`]).
    #[serde(default)]
    pub due_date: Option<time::Date>,
}

/// `POST /api/v1/billing/drafts/{id}/storno`
///
/// Reverses a settled invoice by **recomputing** it from its stored input and
/// negating the result through `grid_billing::reverse`, then rendering that as
/// a Stornorechnung with its own invoice number.
///
/// Recomputing is what makes the reversal honest. Editing the stored document
/// instead — negating the total and leaving the positions positive — produces a
/// Storno whose parts do not sum to its whole, and one that never sets
/// `ist_storno` or `original_rechnungsnummer` is not a Storno to the receiving
/// LF at all: it runs the same `invoic-checker`, and stage 0 reads exactly those
/// two fields.
///
/// # Errors
///
/// - `404` when the original does not exist for this tenant.
/// - `409` when the original was never dispatched or was rejected (reject it, or
///   leave it rejected, and bill again), when it is already reversed, or when
///   replaying its stored input no longer reproduces the amounts it was issued
///   for.
#[utoipa::path(
    post,
    path = "/api/v1/billing/drafts/{id}/storno",
    tag = "billing",
    params(
        ("id" = uuid::Uuid, Path, description = "The invoice draft"),
    ),
    request_body(content = serde_json::Value, description = "`StornoRequest`: the reason"),
    responses(
        (status = 201, description = "The Stornorechnung", body = serde_json::Value),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 404, description = "No such draft", body = ApiError),
        (status = 409, description = "Never dispatched, rejected, already reversed, or no longer reproducible", body = ApiError),
    )
)]
pub async fn post_storno(
    claims: Claims,
    Extension(cedar): Authz,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Cfg,
    Path(id): Path<Uuid>,
    Json(req): Json<StornoRequest>,
) -> ApiResult<(StatusCode, Json<serde_json::Value>)> {
    authorize(&cedar, &claims, "correct-settlement", &cfg.tenant)?;
    let mut tx = pool.begin().await.map_err(ApiError::from)?;

    let (original, input) = pg::load_settlement_input(&mut tx, &cfg.tenant, id)
        .await
        .map_err(ApiError::Internal)?
        .ok_or(ApiError::NotFound)?;

    if original.rechnungsart != "RECHNUNG" {
        return Err(ApiError::conflict(
            "only an original RECHNUNG can be reversed",
        ));
    }
    // `draft` and `rejected` both mean "never left the house". Reversing either
    // issues a credit note against an invoice no counterparty received, booking
    // a negative amount an ERP will happily pay out.
    if matches!(original.status.as_str(), "draft" | "rejected") {
        return Err(ApiError::conflict(format!(
            "this invoice is '{}' — it was never dispatched, so there is nothing to reverse. \
             Reject the draft (or leave it rejected) and bill the period again.",
            original.status
        )));
    }

    let invoice_date = req.invoice_date.unwrap_or_else(mako_fristen::heute);
    // A Stornorechnung is 31004 on the wire, which publishes neither bound.
    let due_date = crate::zahlungsziel::faellig(
        cfg.zahlungsziel_werktage,
        invoice_date,
        req.due_date,
        31_004,
        input.sparte(),
        false,
        true,
    )?;

    let position = crate::request::BillingPositionRequest {
        malo_id: original.malo_id.clone(),
        period_from: original.period_from,
        period_to: original.period_to,
        // A reversal mirrors the original document, and the original's own
        // Abschlag deductions are cancelled with it rather than re-applied.
        cadence: None,
        abschlaege: Vec::new(),
        settlement: input,
    };
    let recomputed =
        billing::settle(&position).map_err(|e| ApiError::unprocessable(format!("{e:#}")))?;

    // A reversal has to negate the invoice that was actually sent — exactly.
    // Recomputation normally reproduces it, but the engine reads tabled figures
    // (the EnFG levy rates for the delivery year, the KAV ceilings, the
    // regulatory regime for the period), and a table corrected since the
    // original was issued would produce a near-miss: a Storno that cancels most
    // of an invoice and silently leaves a residue nothing downstream reconciles.
    //
    // So it is checked, and a mismatch is refused rather than rounded past.
    //
    // All three amounts are compared, not only the net. The tax is derived from
    // facts the input carries (the §13b Wiederverkäufer status, the rate window
    // the period falls in), so a corrected table can leave the net identical and
    // the tax different — and a reversal that cancels the net but not the
    // Umsatzsteuer leaves a §14c Abs. 1 liability standing.
    let replayed = Totals::of(&recomputed).map_err(ApiError::Internal)?;
    let issued = Totals {
        netto: original.netto_eur_units,
        steuer: original.steuer_eur_units,
        brutto: original.brutto_eur_units,
    };
    if replayed != issued {
        return Err(ApiError::conflict(format!(
            "recomputing this invoice from its stored settlement input yields {replayed}, but it \
             was issued for {issued} — a reversal must negate what was sent, exactly. Something \
             the engine reads has changed since (a published levy rate, a statutory ceiling, a \
             tax-rate window, the regime for the period). Investigate before reversing."
        )));
    }

    let reversal = grid_billing::reverse(&recomputed, req.grund);

    let rechnungsnummer = pg::next_rechnungsnummer(
        &mut tx,
        &cfg.tenant,
        rechnungskreis_of(&original.rechnungsnummer),
        invoice_date.year(),
    )
    .await
    .map_err(ApiError::Internal)?;

    let settled = billing::render_and_check(
        reversal,
        rechnungsnummer.clone(),
        invoice_date,
        due_date,
        billing::DocumentFacts {
            correction_of: Some(original.rechnungsnummer.clone()),
            artikel_ids: billing::DocumentFacts::artikel_ids_of(&position.settlement),
            ..billing::DocumentFacts::default()
        },
    );
    let storno_id = store(
        &mut tx,
        &cfg,
        &position,
        &settled,
        "STORNORECHNUNG",
        Some(id),
        Some(req.grund.code()),
        invoice_date,
        due_date,
    )
    .await?;

    // The original's Abschlag deductions are **not** released here.
    //
    // A Storno draft is a document that has not left the house: it can still be
    // rejected. Releasing on creation freed the Anzahlungen while the original
    // was still standing as a dispatched invoice that deducted them on the
    // wire — so a rejected Storno left the Abschläge available to a second
    // invoice and the customer's payment on account could be credited twice.
    // They are released when the reversal is actually dispatched
    // ([`dispatch_one`]), which is the point the original stops standing.
    let held = pg::count_abschlag_verrechnungen(&mut *tx, &cfg.tenant, id)
        .await
        .map_err(ApiError::Internal)?;

    emit(
        &mut tx,
        &cfg,
        storno_id,
        &crate::events::Drafted::Adjustment {
            draft_id: storno_id.to_string(),
            tenant: &cfg.tenant,
            rechnungsart: crate::events::Adjustment::Cancellation,
            original_draft_id: id.to_string(),
            rechnungsnummer: &rechnungsnummer,
        },
    )
    .await
    .map_err(ApiError::from)?;
    tx.commit().await.map_err(ApiError::from)?;

    Ok((
        StatusCode::CREATED,
        Json(serde_json::json!({
            "storno_draft_id": storno_id,
            "original_draft_id": id,
            "rechnungsnummer": rechnungsnummer,
            "original_rechnungsnummer": original.rechnungsnummer,
            "korrektur_grund": req.grund.code(),
            "total_eur": settled.settlement.total_eur.to_string(),
            // Abschlagsrechnungen the reversed invoice settles. They stay held
            // until this Storno is dispatched — a reversal that is rejected
            // instead leaves the original, and its deductions, standing.
            "abschlaege_held": held,
            "next": "review, then PUT /api/v1/billing/drafts/{storno_draft_id}/dispatch \
                     — the Abschläge are released then, and the Korrekturrechnung \
                     that replaces this invoice can deduct them",
        })),
    ))
}

/// Request body for a Korrekturrechnung.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KorrekturRequest {
    /// Why the settlement is being recalculated.
    pub grund: grid_billing::KorrekturGrund,
    /// The corrected settlement input. Same shape as a billing-run position.
    pub settlement: SettlementRequest,
    /// The billing cadence of the corrected document.
    #[serde(default)]
    pub cadence: Option<grid_billing::Rechnungscharakter>,
    /// Abschlagsrechnungen the corrected invoice settles, by draft ID.
    #[serde(default)]
    pub abschlaege: Vec<Uuid>,
    /// Issue date. Defaults to today.
    #[serde(default)]
    pub invoice_date: Option<time::Date>,
    /// Payment due date. Absent, `zahlungsziel_werktage` Werktage after the
    /// issue date, held to the published floor and ceiling
    /// ([`crate::zahlungsziel`]).
    #[serde(default)]
    pub due_date: Option<time::Date>,
}

/// `POST /api/v1/billing/drafts/{id}/korrektur`
///
/// Issues the corrected invoice for a period. A correction is a **new
/// settlement**, computed from corrected inputs by the same engine — not an
/// operator-supplied `Rechnung` JSON blob.
///
/// **The original must be reversed first.** A Korrekturrechnung here carries the
/// *whole* corrected amount, not the difference, so issuing one against a live
/// original bills the period twice — and both documents are well-formed, so
/// nothing downstream notices. The Storno is what makes the pair net out, which
/// is the Storno-und-Neuberechnung flow German accounting expects. A draft that
/// was never dispatched needs no correction at all: reject it and bill again.
///
/// **And it must correct the same invoice.** `original_draft_id` says which one,
/// but the corrected settlement arrives from the caller: it could name a
/// different settlement kind, Sparte or counterparty. Corrections are exempt
/// from the double-billing guard, so such a document would be stored without
/// complaint — a second, unrelated invoice wearing a correction's clothes.
///
/// # Errors
///
/// - `404` when the original does not exist for this tenant.
/// - `409` when the original is still live — reverse it first — or was never
///   dispatched at all.
/// - `422` when the corrected inputs do not describe a computable settlement,
///   or describe a different invoice than the one being corrected.
#[utoipa::path(
    post,
    path = "/api/v1/billing/drafts/{id}/korrektur",
    tag = "billing",
    params(
        ("id" = uuid::Uuid, Path, description = "The invoice draft"),
    ),
    request_body(content = serde_json::Value, description = "`KorrekturRequest`: the corrected inputs"),
    responses(
        (status = 201, description = "The Korrekturrechnung", body = serde_json::Value),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 404, description = "No such draft", body = ApiError),
        (status = 409, description = "The original is still live or was never dispatched", body = ApiError),
        (status = 422, description = "The corrected inputs are refused", body = ApiError),
    )
)]
pub async fn post_korrektur(
    claims: Claims,
    Extension(cedar): Authz,
    Extension(pool): Extension<PgPool>,
    Extension(marktd): Extension<Arc<MarktdClient>>,
    Extension(cfg): Cfg,
    Path(id): Path<Uuid>,
    Json(req): Json<KorrekturRequest>,
) -> ApiResult<(StatusCode, Json<serde_json::Value>)> {
    authorize(&cedar, &claims, "correct-settlement", &cfg.tenant)?;
    let mut tx = pool.begin().await.map_err(ApiError::from)?;
    let original = pg::fetch_draft(&mut *tx, &cfg.tenant, id)
        .await
        .map_err(ApiError::Internal)?
        .ok_or(ApiError::NotFound)?;

    if original.rechnungsart != "RECHNUNG" {
        return Err(ApiError::conflict(
            "corrections attach to the original RECHNUNG, not to another correction",
        ));
    }
    if matches!(original.status.as_str(), "draft" | "rejected") {
        return Err(ApiError::conflict(format!(
            "this invoice is '{}' — it was never dispatched, so there is nothing to correct. \
             Reject the draft and run the billing again.",
            original.status
        )));
    }
    if !pg::has_storno(&mut tx, &cfg.tenant, id)
        .await
        .map_err(ApiError::Internal)?
    {
        return Err(ApiError::conflict(
            "reverse the original first (POST /storno). This Korrekturrechnung carries the \
             whole corrected amount, not the difference, so issuing it against a live invoice \
             bills the period twice — and both documents look correct.",
        ));
    }

    let invoice_date = req.invoice_date.unwrap_or_else(mako_fristen::heute);

    let mut position = crate::request::BillingPositionRequest {
        malo_id: original.malo_id.clone(),
        period_from: original.period_from,
        period_to: original.period_to,
        cadence: req.cadence,
        abschlaege: req.abschlaege.clone(),
        settlement: req.settlement,
    };
    Resolver::new(&marktd).resolve(&mut position).await?;

    let mut replacement =
        billing::settle(&position).map_err(|e| ApiError::unprocessable(format!("{e:#}")))?;

    // A correction replaces one specific document, and `original_draft_id` says
    // which. Nothing else pinned the two together: the corrected settlement is
    // a caller-supplied `SettlementRequest`, so it could name a different
    // Sparte, a different counterparty, or a different settlement kind
    // altogether — and corrections are exempt from the double-billing guard, so
    // a "correction" that is really a second, unrelated invoice would be stored
    // without complaint, linked to an original it has nothing to do with.
    let settlement_type = format!("{:?}", replacement.settlement_type);
    corrects_the_same_invoice(
        &Identity {
            settlement_type: &settlement_type,
            sparte: sparte_code(position.settlement.sparte()),
            sender_mp_id: &replacement.sender_mp_id,
            recipient_mp_id: &replacement.recipient_mp_id,
        },
        &Identity {
            settlement_type: &original.settlement_type,
            sparte: &original.sparte,
            sender_mp_id: &original.sender_mp_id,
            recipient_mp_id: &original.recipient_mp_id,
        },
    )?;

    // What `grid_billing::correct` does to the replacement, without building the
    // reversal it would return alongside — the Storno already exists, and this
    // handler refuses to run until it does.
    replacement.status = grid_billing::SettlementStatus::Correction;
    replacement.korrektur_grund = Some(req.grund);

    let rechnungsnummer = pg::next_rechnungsnummer(
        &mut tx,
        &cfg.tenant,
        rechnungskreis_of(&original.rechnungsnummer),
        invoice_date.year(),
    )
    .await
    .map_err(ApiError::Internal)?;

    let abschlaege = pg::load_abschlaege(&mut tx, &cfg.tenant, &original.malo_id, &req.abschlaege)
        .await
        .map_err(ApiError::Internal)?
        .map_err(|problems| {
            ApiError::unprocessable(format!(
                "these Abschlagsrechnungen cannot be deducted: {}",
                problems.join("; ")
            ))
        })?;
    let due_date = crate::zahlungsziel::faellig(
        cfg.zahlungsziel_werktage,
        invoice_date,
        req.due_date,
        replacement.settlement_type.default_pid(),
        replacement.sparte,
        billing::zu_zahlen_eur(&replacement, &abschlaege) < rust_decimal::Decimal::ZERO,
        false,
    )?;
    let settled = billing::render_and_check(
        replacement,
        rechnungsnummer.clone(),
        invoice_date,
        due_date,
        billing::DocumentFacts {
            correction_of: Some(original.rechnungsnummer.clone()),
            cadence: req.cadence,
            abschlaege,
            artikel_ids: billing::DocumentFacts::artikel_ids_of(&position.settlement),
        },
    );
    billing::refuse_unissuable(&position, &settled)
        .map_err(|e| ApiError::unprocessable(format!("{e:#}")))?;
    crate::zahlungsziel::refuse_unzulaessig(&settled.report)?;
    let korrektur_id = store(
        &mut tx,
        &cfg,
        &position,
        &settled,
        "KORREKTURRECHNUNG",
        Some(id),
        Some(req.grund.code()),
        invoice_date,
        due_date,
    )
    .await?;

    emit(
        &mut tx,
        &cfg,
        korrektur_id,
        &crate::events::Drafted::Adjustment {
            draft_id: korrektur_id.to_string(),
            tenant: &cfg.tenant,
            rechnungsart: crate::events::Adjustment::Correction,
            original_draft_id: id.to_string(),
            rechnungsnummer: &rechnungsnummer,
        },
    )
    .await
    .map_err(ApiError::from)?;
    tx.commit().await.map_err(ApiError::from)?;

    Ok((
        StatusCode::CREATED,
        Json(serde_json::json!({
            "korrektur_draft_id": korrektur_id,
            "original_draft_id": id,
            "rechnungsnummer": rechnungsnummer,
            "korrektur_grund": req.grund.code(),
            "total_eur": settled.settlement.total_eur.to_string(),
            "check_outcome": pg::outcome_str(settled.report.outcome),
        })),
    ))
}

/// What makes two invoices the same invoice for correction purposes.
struct Identity<'a> {
    settlement_type: &'a str,
    sparte: &'a str,
    sender_mp_id: &'a str,
    recipient_mp_id: &'a str,
}

/// Refuse a "correction" that is really a different invoice.
///
/// # Errors
///
/// `422` naming the first field that differs.
fn corrects_the_same_invoice(corrected: &Identity<'_>, original: &Identity<'_>) -> ApiResult<()> {
    let differing = [
        (
            "settlement_type",
            corrected.settlement_type,
            original.settlement_type,
        ),
        ("sparte", corrected.sparte, original.sparte),
        (
            "sender_mp_id",
            corrected.sender_mp_id,
            original.sender_mp_id,
        ),
        (
            "recipient_mp_id",
            corrected.recipient_mp_id,
            original.recipient_mp_id,
        ),
    ]
    .into_iter()
    .find(|(_, now, was)| now != was);

    match differing {
        None => Ok(()),
        Some((field, now, was)) => Err(ApiError::unprocessable(format!(
            "the corrected settlement changes {field} from {was:?} to {now:?}. A \
             Korrekturrechnung re-issues the *same* invoice with corrected figures; a different \
             settlement kind, Sparte or counterparty is a different invoice, and belongs in its \
             own billing run."
        ))),
    }
}

/// The Rechnungskreis a previous invoice number was issued under.
///
/// Numbers are `[<kreis>-]<year>-<seq>`, so a correction stays in the series
/// its original belongs to rather than starting a new one.
fn rechnungskreis_of(rechnungsnummer: &str) -> Option<&str> {
    let parts: Vec<&str> = rechnungsnummer.rsplitn(3, '-').collect();
    (parts.len() == 3).then(|| parts[2])
}

// ── REMADV lifecycle ──────────────────────────────────────────────────────────

/// Request body for `mark-paid`.
#[derive(Clone, Debug, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct MarkPaidRequest {
    /// The reference carried on the REMADV 33001.
    pub remadv_ref: String,
}

/// `PUT /api/v1/billing/drafts/{id}/mark-paid`
///
/// REMADV **33001** is the only Zahlungsbestätigung; 33002, 33003 and 33004 are
/// all Abweisungen and belong on `mark-disputed`.
///
/// # Errors
///
/// `404` when the draft does not exist for this tenant or is not dispatched.
#[utoipa::path(
    put,
    path = "/api/v1/billing/drafts/{id}/mark-paid",
    tag = "billing",
    params(
        ("id" = uuid::Uuid, Path, description = "The invoice draft"),
    ),
    request_body(content = MarkPaidRequest, description = "`MarkPaidRequest`: the REMADV 33001 reference"),
    responses(
        (status = 200, description = "Marked paid", body = serde_json::Value),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 404, description = "No such dispatched draft", body = ApiError),
    )
)]
pub async fn mark_paid(
    claims: Claims,
    Extension(cedar): Authz,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Cfg,
    Path(id): Path<Uuid>,
    Json(req): Json<MarkPaidRequest>,
) -> ApiResult<Json<serde_json::Value>> {
    authorize(&cedar, &claims, "record-payment", &cfg.tenant)?;
    let mut tx = pool.begin().await.map_err(ApiError::from)?;
    let event = RemadvDecision::Paid(req.clone())
        .apply(&mut tx, &cfg.tenant, id)
        .await?;
    mako_service::outbox::enqueue(&mut tx, &event).await?;
    tx.commit().await.map_err(ApiError::from)?;
    Ok(Json(
        serde_json::json!({ "draft_id": id, "status": "paid", "remadv_ref": req.remadv_ref }),
    ))
}

/// Request body for `mark-disputed`.
#[derive(Clone, Debug, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct MarkDisputedRequest {
    /// The EDIFACT ERC code from the REMADV Abweisung.
    pub erc_code: String,
    /// The counterparty's stated reason.
    pub reason: String,
}

/// `PUT /api/v1/billing/drafts/{id}/mark-disputed`
///
/// REMADV 33002/33003/33004. The dispute lands in its own status and its own
/// columns; the NB's pre-dispatch verdict is left intact, because it is the
/// evidence that says whether the invoice was defensible when it was sent.
///
/// # Errors
///
/// `404` when the draft does not exist for this tenant or is not dispatched.
#[utoipa::path(
    put,
    path = "/api/v1/billing/drafts/{id}/mark-disputed",
    tag = "billing",
    params(
        ("id" = uuid::Uuid, Path, description = "The invoice draft"),
    ),
    request_body(content = MarkDisputedRequest, description = "`MarkDisputedRequest`: the REMADV 33002/33003/33004 and its codes"),
    responses(
        (status = 200, description = "Marked disputed", body = serde_json::Value),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 404, description = "No such dispatched draft", body = ApiError),
    )
)]
pub async fn mark_disputed(
    claims: Claims,
    Extension(cedar): Authz,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Cfg,
    Path(id): Path<Uuid>,
    Json(req): Json<MarkDisputedRequest>,
) -> ApiResult<Json<serde_json::Value>> {
    authorize(&cedar, &claims, "record-payment", &cfg.tenant)?;
    let mut tx = pool.begin().await.map_err(ApiError::from)?;
    let event = RemadvDecision::Disputed(req.clone())
        .apply(&mut tx, &cfg.tenant, id)
        .await?;
    mako_service::outbox::enqueue(&mut tx, &event).await?;
    tx.commit().await.map_err(ApiError::from)?;
    Ok(Json(serde_json::json!({
        "draft_id": id,
        "status": "disputed",
        "erc_code": req.erc_code,
        "next": "issue a Storno + Korrektur, or escalate via makod COMDIS 29001",
    })))
}

/// ERP evidence for one issued invoice.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RemadvData {
    draft_id: Uuid,
    invoice_ref: String,
    decision: RemadvDecision,
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
enum RemadvDecision {
    Paid(MarkPaidRequest),
    Disputed(MarkDisputedRequest),
}

impl RemadvDecision {
    fn validate(&self) -> ApiResult<()> {
        let complete = match self {
            Self::Paid(req) => !req.remadv_ref.trim().is_empty(),
            Self::Disputed(req) => !req.erc_code.trim().is_empty() && !req.reason.trim().is_empty(),
        };
        if !complete {
            return Err(ApiError::unprocessable("REMADV evidence cannot be blank")
                .with_code("missing_remadv_evidence"));
        }
        Ok(())
    }

    async fn apply(
        &self,
        conn: &mut sqlx::PgConnection,
        tenant: &str,
        id: Uuid,
    ) -> ApiResult<mako_service::CloudEvent> {
        self.validate()?;
        let source = mako_service::source("netzbilanzd", tenant);
        let draft_id = id.to_string();
        let event = match self {
            Self::Paid(req) => {
                if !pg::mark_paid(conn, tenant, id, &req.remadv_ref)
                    .await
                    .map_err(ApiError::Internal)?
                {
                    return Err(ApiError::NotFound);
                }
                mako_service::CloudEvent::typed(
                    source,
                    &draft_id,
                    &crate::events::Paid {
                        draft_id: draft_id.clone(),
                        tenant,
                        remadv_ref: &req.remadv_ref,
                    },
                )
            }
            Self::Disputed(req) => {
                if !pg::mark_disputed(conn, tenant, id, &req.erc_code, &req.reason)
                    .await
                    .map_err(ApiError::Internal)?
                {
                    return Err(ApiError::NotFound);
                }
                mako_service::CloudEvent::typed(
                    source,
                    &draft_id,
                    &crate::events::Disputed {
                        draft_id: draft_id.clone(),
                        tenant,
                        erc_code: &req.erc_code,
                        reason: &req.reason,
                    },
                )
            }
        };
        event.map_err(ApiError::internal)
    }
}

/// Apply a signed ERP remittance to the named invoice. The issuer’s draft ID
/// and invoice number must agree. An invoicd receipt describes the other side.
#[utoipa::path(
    post,
    path = "/api/v1/webhooks/remadv",
    tag = "webhooks-inbound",
    request_body(content = serde_json::Value, description = "Signed CloudEvent remadv with dataschema urn:mako:netzbilanzd:remadv:1 and RemadvData in data"),
    responses(
        (status = 204, description = "Applied or identical retry"),
        (status = 400, description = "Malformed event", body = ApiError),
        (status = 401, description = "The signature does not verify", body = ApiError),
        (status = 404, description = "No matching invoice in the required state", body = ApiError),
        (status = 409, description = "An event identity was reused with different content", body = ApiError),
        (status = 422, description = "The event is refused", body = ApiError),
    )
)]
pub async fn post_remadv_webhook(
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Cfg,
    headers: axum::http::HeaderMap,
    raw: axum::body::Bytes,
) -> ApiResult<StatusCode> {
    let value = mako_service::webhook::verify_cloud_event(
        &cfg.tenant,
        cfg.inbound_secret.as_deref(),
        &headers,
        &raw,
    )?;
    let event: mako_service::CloudEvent = serde_json::from_value(value)
        .map_err(|e| ApiError::bad_request(format!("malformed CloudEvent: {e}")))?;
    if event.ce_type != "remadv"
        || event.dataschema.as_deref() != Some("urn:mako:netzbilanzd:remadv:1")
        || event
            .extensions
            .get("tenantid")
            .and_then(serde_json::Value::as_str)
            != Some(cfg.tenant.as_str())
        || event.source.trim().is_empty()
        || event.id.trim().is_empty()
        || !matches!(
            event.dataclassification.as_deref(),
            Some("confidential" | "restricted")
        )
    {
        return Err(
            ApiError::unprocessable("expected a tenant-bound ERP remittance")
                .with_code("invalid_remadv_event"),
        );
    }
    let body: RemadvData = serde_json::from_value(event.data)
        .map_err(|e| ApiError::bad_request(format!("malformed REMADV data: {e}")))?;
    let mut tx = pool.begin().await?;
    // The unique key serializes concurrent deliveries. Only a committed decision
    // consumes the ID, even when the draft is missing or the outbox refuses it.
    let inserted = sqlx::query(
        "INSERT INTO remadv_deliveries (tenant, source, event_id, digest)
        VALUES ($1,$2,$3,sha256($4)) ON CONFLICT DO NOTHING",
    )
    .bind(&cfg.tenant)
    .bind(&event.source)
    .bind(&event.id)
    .bind(raw.as_ref())
    .execute(&mut *tx)
    .await?;
    if inserted.rows_affected() == 0 {
        let identical: bool = sqlx::query_scalar(
            "SELECT digest=sha256($4) FROM remadv_deliveries
            WHERE tenant=$1 AND source=$2 AND event_id=$3",
        )
        .bind(&cfg.tenant)
        .bind(&event.source)
        .bind(&event.id)
        .bind(raw.as_ref())
        .fetch_one(&mut *tx)
        .await?;
        if identical {
            return Ok(StatusCode::NO_CONTENT);
        }
        return Err(
            ApiError::conflict("REMADV event content differs").with_code("remadv_id_conflict")
        );
    }
    let invoice = sqlx::query(
        "SELECT id FROM invoice_drafts WHERE tenant=$1 AND id=$2 AND rechnungsnummer=$3 FOR UPDATE",
    )
    .bind(&cfg.tenant)
    .bind(body.draft_id)
    .bind(body.invoice_ref)
    .fetch_optional(&mut *tx)
    .await?;
    if invoice.is_none() {
        return Err(ApiError::NotFound);
    }
    let mut result = body
        .decision
        .apply(&mut tx, &cfg.tenant, body.draft_id)
        .await?;
    result.dataclassification = event.dataclassification;
    result.dataregulation = event.dataregulation;
    result.datacategory = event.datacategory;
    for key in ["traceparent", "tracestate", "correlationid"] {
        if let Some(value) = event
            .extensions
            .get(key)
            .and_then(serde_json::Value::as_str)
        {
            result.extensions.insert(key.to_owned(), value.into());
        }
    }
    if !result.has_valid_handling() {
        return Err(ApiError::unprocessable("invalid REMADV handling labels")
            .with_code("event_handling_invalid"));
    }
    mako_service::outbox::enqueue(&mut tx, &result).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

// ── Reporting ─────────────────────────────────────────────────────────────────

/// Query string for the monthly summary.
#[derive(Debug, Deserialize)]
pub struct SummaryQuery {
    /// Calendar year. Defaults to the current one.
    pub year: Option<i32>,
    /// Calendar month. Defaults to the current one.
    pub month: Option<u8>,
}

/// `GET /api/v1/billing/summary?year=&month=`
///
/// # Errors
///
/// `400` for a month outside 1–12.
#[utoipa::path(
    get,
    path = "/api/v1/billing/summary",
    tag = "billing",
    params(
        ("year" = Option<i32>, Query, description = "Year"),
        ("month" = Option<u8>, Query, description = "Month 1–12"),
    ),
    extensions(("x-mcp" = json!({"tool":"get_billing_summary","level":"read","manual":true}))),
    responses(
        (status = 200, description = "Totals by PID, Sparte, status and Rechnungsart", body = serde_json::Value),
        (status = 403, description = "Cedar refused the action", body = ApiError),
    )
)]
pub async fn get_billing_summary(
    claims: Claims,
    Extension(cedar): Authz,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Cfg,
    Query(q): Query<SummaryQuery>,
) -> ApiResult<Json<serde_json::Value>> {
    authorize(&cedar, &claims, "read-settlement", &cfg.tenant)?;
    // The Abrechnungsmonat is a German calendar month.
    let today = mako_fristen::heute();
    let year = q.year.unwrap_or_else(|| today.year());
    let month = q.month.unwrap_or(today.month() as u8);
    if !(1..=12).contains(&month) {
        return Err(ApiError::bad_request("month must be 1–12"));
    }
    let rows = pg::billing_summary(&pool, &cfg.tenant, year, month)
        .await
        .map_err(ApiError::Internal)?;
    let sum = |f: fn(&pg::BillingSummaryRow) -> i64| rows.iter().map(f).sum::<i64>();
    Ok(Json(serde_json::json!({
        "year": year,
        "month": month,
        // Formatted from the integers, never through an f64: these are the
        // figures a month-end reconciliation is checked against.
        "total_netto_eur":  billing::format_eur(sum(|r| r.netto_eur_units)),
        "total_steuer_eur": billing::format_eur(sum(|r| r.steuer_eur_units)),
        "total_brutto_eur": billing::format_eur(sum(|r| r.brutto_eur_units)),
        // What is left to collect. On a portfolio with Abschläge this is below
        // the gross, and it is the figure a month-end reconciliation wants —
        // the gross is what was invoiced, not what anyone will pay.
        "total_zu_zahlen_eur": billing::format_eur(sum(|r| r.zu_zahlen_eur_units)),
        "by_group": rows,
    })))
}

/// Query string for the audit export.
#[derive(Debug, Deserialize)]
pub struct AuditExportQuery {
    /// Earliest delivery-period start.
    pub from: Option<time::Date>,
    /// Latest delivery-period end.
    pub to: Option<time::Date>,
    /// BDEW Prüfidentifikator.
    pub pid: Option<i32>,
    /// Lifecycle status.
    pub status: Option<String>,
    /// `next_cursor` from the previous page.
    pub after: Option<String>,
    /// Maximum rows (capped at 50 000).
    pub limit: Option<i64>,
}

/// `GET /api/v1/billing/audit`
///
/// § 147 Abs. 3 AO / § 14b UStG export. Invoices are Buchungsbelege: eight
/// years, reduced from ten with effect from 01.01.2025.
///
/// # Errors
///
/// Propagates database failures as 500.
#[utoipa::path(
    get,
    path = "/api/v1/billing/audit",
    tag = "billing",
    params(
        ("from" = Option<String>, Query, description = "First Rechnungsdatum, YYYY-MM-DD"),
        ("to" = Option<String>, Query, description = "Last Rechnungsdatum, YYYY-MM-DD"),
        ("pid" = Option<i32>, Query, description = "Prüfidentifikator"),
        ("status" = Option<String>, Query, description = "Lifecycle status"),
        ("after" = Option<String>, Query, description = "next_cursor of the previous page"),
        ("limit" = Option<i64>, Query, description = "Rows"),
    ),
    responses(
        (status = 200, description = "A page of the audit export", body = serde_json::Value),
        (status = 403, description = "Cedar refused the action", body = ApiError),
    )
)]
pub async fn get_billing_audit(
    claims: Claims,
    Extension(cedar): Authz,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Cfg,
    Query(q): Query<AuditExportQuery>,
) -> ApiResult<Json<serde_json::Value>> {
    authorize(&cedar, &claims, "export-audit", &cfg.tenant)?;
    let limit = q.limit.unwrap_or(10_000).clamp(1, 50_000);
    let rows = pg::list_audit(
        &pool,
        &AuditQuery {
            tenant: cfg.tenant.clone(),
            from: q.from,
            to: q.to,
            pid: q.pid,
            status: q.status,
            after: cursor(q.after.as_deref())?,
            limit,
        },
    )
    .await
    .map_err(ApiError::Internal)?;
    let next = rows.last().and_then(|last| {
        (i64::try_from(rows.len()).unwrap_or(i64::MAX) >= limit)
            .then(|| pg::Cursor::encode(last.created_at, last.id))
            .flatten()
    });
    Ok(Json(serde_json::json!({
        "count": rows.len(),
        "next_cursor": next,
        "records": rows,
        "retention": "§ 147 Abs. 3 AO / § 14b UStG — invoices are Buchungsbelege, 8 years",
        "full_document": "GET /api/v1/billing/drafts/{id}",
    })))
}

/// Query string for the per-MaLo history.
#[derive(Debug, Deserialize)]
pub struct MaloHistoryQuery {
    /// Maximum rows (capped at 1 000).
    pub limit: Option<i64>,
}

/// `GET /api/v1/billing/malo/{malo_id}`
///
/// # Errors
///
/// Propagates database failures as 500.
#[utoipa::path(
    get,
    path = "/api/v1/billing/malo/{malo_id}",
    tag = "billing",
    params(
        ("malo_id" = String, Path, description = "MaLo-ID"),
        ("limit" = Option<i64>, Query, description = "Rows"),
    ),
    responses(
        (status = 200, description = "The MaLo's invoices, newest first", body = serde_json::Value),
        (status = 403, description = "Cedar refused the action", body = ApiError),
    )
)]
pub async fn get_malo_billing_history(
    claims: Claims,
    Extension(cedar): Authz,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Cfg,
    Path(malo_id): Path<String>,
    Query(q): Query<MaloHistoryQuery>,
) -> ApiResult<Json<serde_json::Value>> {
    authorize(&cedar, &claims, "read-settlement", &cfg.tenant)?;
    let rows = pg::billing_history_for_malo(
        &pool,
        &cfg.tenant,
        &malo_id,
        q.limit.unwrap_or(100).clamp(1, 1_000),
    )
    .await
    .map_err(ApiError::Internal)?;
    Ok(Json(serde_json::json!({
        "malo_id": malo_id,
        "count": rows.len(),
        "records": rows,
    })))
}

// ── Fremdkosten ───────────────────────────────────────────────────────────────

/// `PUT /api/v1/billing/fremdkosten/{draft_id}`
///
/// Attaches typed external costs to a draft. They are merged into the
/// `Rechnung`'s own `fremdkosten` field at dispatch.
///
/// Fremdkosten are **informational**: BO4E models them as a cost breakdown
/// beside the invoice rather than positions that add to it, so attaching them
/// changes what the document explains and not what it charges. Third-party
/// costs the counterparty actually owes belong in the settlement.
///
/// Only a `draft` accepts them, because the merge happens at dispatch. Taking
/// them on a dispatched or paid invoice stored costs that would never reach the
/// counterparty, and `GET` would then show a document nobody was sent.
///
/// # Errors
///
/// - `404` when the draft does not exist for this tenant.
/// - `409` when the draft has already left the house.
/// - `422` when the payload is not a `rubo4e::current::Fremdkosten`.
#[utoipa::path(
    put,
    path = "/api/v1/billing/fremdkosten/{draft_id}",
    tag = "billing",
    params(
        ("draft_id" = uuid::Uuid, Path, description = "The invoice draft"),
    ),
    request_body(content = serde_json::Value, description = "`UpsertFremdkostenRequest`: the third-party costs"),
    responses(
        (status = 200, description = "Stored", body = serde_json::Value),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 404, description = "No such draft", body = ApiError),
    )
)]
pub async fn put_fremdkosten(
    claims: Claims,
    Extension(cedar): Authz,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Cfg,
    Path(draft_id): Path<Uuid>,
    Json(req): Json<pg::UpsertFremdkostenRequest>,
) -> ApiResult<Json<serde_json::Value>> {
    authorize(&cedar, &claims, "amend-settlement", &cfg.tenant)?;
    // The BO4E gate ran while the body deserialised (`Bo4e<Fremdkosten>`): the
    // stored JSON has to *be* a Fremdkosten, not merely carry the right `_typ`,
    // because dispatch merges it into the document that reaches the
    // counterparty. Strict enums included — an out-of-schema
    // `bdewArtikelnummer` on a cost block would otherwise be dispatched as
    // `"UNKNOWN"`.
    //
    // Checked before the insert so a missing draft is a 404 rather than a
    // foreign-key violation matched on its error text.
    let draft = pg::fetch_draft(&pool, &cfg.tenant, draft_id)
        .await
        .map_err(ApiError::Internal)?
        .ok_or(ApiError::NotFound)?;
    if draft.status != "draft" {
        return Err(ApiError::conflict(format!(
            "this invoice is '{}' — Fremdkosten are merged into the document at dispatch, so \
             attaching them now would store costs the counterparty never receives. Reverse and \
             re-issue the invoice if they belong on it.",
            draft.status
        )));
    }

    let id = pg::upsert_fremdkosten(&pool, &cfg.tenant, draft_id, &req)
        .await
        .map_err(ApiError::Internal)?;
    Ok(Json(serde_json::json!({
        "id": id,
        "draft_id": draft_id,
        "total_eur": req.total_eur.to_string(),
        "applied": "merged into Rechnung.fremdkosten on dispatch",
    })))
}

/// `GET /api/v1/billing/fremdkosten/{draft_id}`
///
/// # Errors
///
/// `404` when no Fremdkosten are attached for this tenant.
#[utoipa::path(
    get,
    path = "/api/v1/billing/fremdkosten/{draft_id}",
    tag = "billing",
    params(
        ("draft_id" = uuid::Uuid, Path, description = "The invoice draft"),
    ),
    responses(
        (status = 200, description = "The third-party costs", body = serde_json::Value),
        (status = 403, description = "Cedar refused the action", body = ApiError),
        (status = 404, description = "None recorded", body = ApiError),
    )
)]
pub async fn get_fremdkosten(
    claims: Claims,
    Extension(cedar): Authz,
    Extension(pool): Extension<PgPool>,
    Extension(cfg): Cfg,
    Path(draft_id): Path<Uuid>,
) -> ApiResult<Json<pg::FremdkostenRow>> {
    authorize(&cedar, &claims, "read-settlement", &cfg.tenant)?;
    pg::fetch_fremdkosten(&pool, &cfg.tenant, draft_id)
        .await
        .map_err(ApiError::Internal)?
        .map(Json)
        .ok_or(ApiError::NotFound)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A correction stays in the series its original was issued under.
    #[test]
    fn a_correction_keeps_the_rechnungskreis() {
        assert_eq!(rechnungskreis_of("NNE-2026-000001"), Some("NNE"));
        assert_eq!(rechnungskreis_of("NNE-GAS-2026-000001"), Some("NNE-GAS"));
        // No Rechnungskreis was named, so the correction names none either.
        assert_eq!(rechnungskreis_of("2026-000001"), None);
    }

    /// The asserted Marktrolle follows the PID **and** the Sparte.
    ///
    /// `makod` checks the assertion against the deployment's licensed roles for
    /// any command permitted to more than one, so a flat `NB` would lock a gas
    /// network operator out of the gas invoices it alone issues.
    #[test]
    fn the_marktrolle_follows_the_pid_and_the_sparte() {
        // All seven 31009 cases name the Strom MSB.
        assert_eq!(marktrolle_for(31009, "STROM"), "MSB");
        assert!(makod_command(31009, "GAS").is_err());
        assert!(makod_command(31011, "STROM").is_err());
        // Abschlag and NN-Rechnung carry both Sparten; the role follows.
        assert_eq!(marktrolle_for(31001, "STROM"), "NB");
        assert_eq!(marktrolle_for(31001, "GAS"), "GNB");
        assert_eq!(marktrolle_for(31002, "STROM"), "NB");
        assert_eq!(marktrolle_for(31002, "GAS"), "GNB");
        assert_eq!(marktrolle_for(31005, "STROM"), "NB");
        // GeLi Gas AWH exists only in the gas Sperrprozess.
        assert_eq!(marktrolle_for(31011, "GAS"), "GNB");
    }

    /// A correction that is really a different invoice is refused.
    ///
    /// `original_draft_id` links the two, but the corrected settlement is
    /// caller-supplied — and corrections are exempt from the double-billing
    /// guard, so an unrelated second invoice would be stored without complaint.
    #[test]
    fn a_correction_must_correct_the_same_invoice() {
        let original = Identity {
            settlement_type: "NneStrom",
            sparte: "STROM",
            sender_mp_id: "9900357000004",
            recipient_mp_id: "9900012345678",
        };
        let same = Identity {
            ..original_copy(&original)
        };
        assert!(corrects_the_same_invoice(&same, &original).is_ok());

        for (label, changed) in [
            (
                "settlement kind",
                Identity {
                    settlement_type: "MmmStrom",
                    ..original_copy(&original)
                },
            ),
            (
                "Sparte",
                Identity {
                    sparte: "GAS",
                    ..original_copy(&original)
                },
            ),
            (
                "issuer",
                Identity {
                    sender_mp_id: "9900999000001",
                    ..original_copy(&original)
                },
            ),
            (
                "billed party",
                Identity {
                    recipient_mp_id: "9900111000002",
                    ..original_copy(&original)
                },
            ),
        ] {
            let err = corrects_the_same_invoice(&changed, &original)
                .expect_err("a changed {label} is a different invoice");
            assert_eq!(
                err.status(),
                StatusCode::UNPROCESSABLE_ENTITY,
                "changed {label}"
            );
        }
    }

    /// Copy an identity so a test can vary one field of it.
    fn original_copy<'a>(from: &Identity<'a>) -> Identity<'a> {
        Identity {
            settlement_type: from.settlement_type,
            sparte: from.sparte,
            sender_mp_id: from.sender_mp_id,
            recipient_mp_id: from.recipient_mp_id,
        }
    }

    /// The Sparte filter accepts what an operator would type, and refuses a typo.
    #[test]
    fn the_sparte_filter_normalises_and_refuses_a_typo() {
        assert_eq!(sparte_filter(Some("Strom")).expect("ok"), Some("STROM"));
        assert_eq!(sparte_filter(Some("gas")).expect("ok"), Some("GAS"));
        assert_eq!(sparte_filter(Some(" GAS ")).expect("ok"), Some("GAS"));
        assert_eq!(sparte_filter(None).expect("ok"), None);
        // A typo must not read as "no gas invoices exist".
        assert!(sparte_filter(Some("STORM")).is_err());
    }

    /// A page cursor round-trips, and a malformed one is refused.
    #[test]
    fn a_page_cursor_round_trips() {
        // A non-UTC instant, because that is the one that breaks: `+01:00`
        // renders a `+`, and a `+` in a query string decodes as a space.
        let local = time::macros::datetime!(2026-02-01 09:30:00 +1);
        let encoded_local = pg::Cursor::encode(local, Uuid::nil()).expect("encodes");
        assert!(
            encoded_local.contains('Z') && !encoded_local.contains('+'),
            "a cursor must survive a query string: {encoded_local}"
        );
        assert_eq!(
            cursor(Some(&encoded_local))
                .expect("parses")
                .expect("some")
                .created_at,
            local,
            "normalising to UTC must not move the instant"
        );

        let at = time::macros::datetime!(2026-02-01 08:30:00 UTC);
        let id = Uuid::from_u128(0x1234_5678_90ab_cdef_1234_5678_90ab_cdef);
        let encoded = pg::Cursor::encode(at, id).expect("encodes");
        let parsed = cursor(Some(&encoded)).expect("parses").expect("some");
        assert_eq!(parsed.created_at, at);
        assert_eq!(parsed.id, id);
        // A caller walking pages must be told, not silently restarted at page one.
        assert!(cursor(Some("not-a-cursor")).is_err());
        assert!(cursor(None).expect("none is fine").is_none());
    }

    /// The last page hands back no cursor — a full page does.
    #[test]
    fn only_a_full_page_offers_a_next_cursor() {
        assert_eq!(next_cursor(&[], 10), None);
    }

    /// Shared PIDs use the same dispatch command in both sectors.
    #[test]
    fn the_makod_command_follows_the_pid_and_the_sparte() {
        assert_eq!(
            makod_command(31002, "STROM").expect("strom NNE"),
            "invoic.nne.stellen"
        );
        assert_eq!(
            makod_command(31002, "GAS").expect("gas NNE"),
            "invoic.nne.stellen"
        );
        assert_eq!(
            makod_command(31005, "STROM").expect("MMM"),
            "invoic.mmm.stellen"
        );
        assert_eq!(
            makod_command(31009, "STROM").expect("MSB"),
            "wim.msb-rechnung.stellen"
        );
        assert_eq!(
            makod_command(31011, "GAS").expect("AWH"),
            "invoic.sonstige-leistung.stellen"
        );
        // An Abschlag prices no energy, so one command serves both Sparten.
        for sparte in ["STROM", "GAS"] {
            assert_eq!(
                makod_command(31001, sparte).expect("Abschlag"),
                "invoic.nne-abschlag.stellen"
            );
        }
    }
}
