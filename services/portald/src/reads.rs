//! What a customer reads from the services behind the portal.
//!
//! Those services key their data by Marktlokation, and a Marktlokation outlives
//! its customers. Every function here therefore takes the [`PortalAuthCtx`],
//! never a `malo_id`, and narrows the answer to what is the customer's own:
//! metering to the days they were supplied, invoices to their contracts, the
//! statement to the balance they brought themselves.

use mako_service::http::UpstreamError;
use mako_service::{ApiError, ApiResult};
use serde_json::Value;
use time::{Date, Duration};
use uuid::Uuid;

use crate::{
    auth::{PortalAuthCtx, Window},
    clients::{PortalClients, UpstreamClient},
};

/// The longest Lastgang one request may ask for — edmd's own bound.
pub const MAX_LASTGANG_DAYS: i64 = 731;

/// An upstream failure as the caller sees it: the service named, its status
/// and body logged beside the `error_id` and never echoed — an upstream's
/// error text is that service's internals.
pub(crate) fn upstream_err(e: UpstreamError) -> ApiError {
    match e {
        UpstreamError::Transport { service, source } => ApiError::upstream_request(service, source),
        UpstreamError::Status {
            service,
            status,
            body,
        } => ApiError::upstream_status(service, status, body),
        UpstreamError::Body { service, source } => ApiError::upstream(service, source),
    }
}

/// Require an upstream, or the 503 for one this deployment does not configure.
pub(crate) fn require<'a>(
    client: Option<&'a std::sync::Arc<UpstreamClient>>,
    service: &str,
) -> ApiResult<&'a UpstreamClient> {
    client.map(AsRef::as_ref).ok_or_else(|| {
        ApiError::upstream_unreachable(service, anyhow::anyhow!("{service} not configured"))
    })
}

/// GET a JSON body; absence is the 404 of the resource the route names.
pub(crate) async fn get(
    client: &UpstreamClient,
    path: &str,
    query: &[(&str, &str)],
) -> ApiResult<Value> {
    client
        .get_json(path, query)
        .await
        .map_err(upstream_err)?
        .ok_or(ApiError::NotFound)
}

/// [`get`] for a collection.
async fn list(
    client: &UpstreamClient,
    service: &str,
    path: &str,
    query: &[(&str, &str)],
) -> ApiResult<Vec<Value>> {
    match get(client, path, query).await? {
        Value::Array(rows) => Ok(rows),
        _ => Err(ApiError::upstream(
            service,
            anyhow::anyhow!("{path} answered no array"),
        )),
    }
}

// ── Metering (edmd) ───────────────────────────────────────────────────────────

/// The Lastgang inside the customer's own supply; the last 31 days of the
/// window when no `from` is given.
pub async fn lastgang(
    clients: &PortalClients,
    ctx: &PortalAuthCtx,
    from: Option<Date>,
    to: Option<Date>,
) -> ApiResult<Value> {
    let edmd = require(clients.edmd.as_ref(), "edmd")?;
    let w = ctx.window(from, to)?;
    let first = if from.is_none() {
        w.from.max(w.to - Duration::days(30))
    } else {
        w.from
    };
    if (w.to - first).whole_days() >= MAX_LASTGANG_DAYS {
        return Err(
            ApiError::unprocessable("a Lastgang spans at most two years")
                .with_code("period_too_long"),
        );
    }
    let sparte = if ctx.contract()?.sparte == "GAS" {
        mako_fristen::Sparte::Gas
    } else {
        mako_fristen::Sparte::Strom
    };
    let instant = |t: time::OffsetDateTime| {
        t.format(&time::format_description::well_known::Rfc3339)
            .map_err(ApiError::internal)
    };
    let start = instant(mako_fristen::tagesbeginn_utc(first, sparte))?;
    // edmd's `to` is inclusive; the next day's first interval is not ours.
    let end = instant(
        mako_fristen::tagesbeginn_utc(w.to + Duration::days(1), sparte) - Duration::seconds(1),
    )?;
    get(
        edmd,
        &format!("/api/v1/lastgang/{}", ctx.malo_id),
        &[("from", &start), ("to", &end)],
    )
    .await
}

/// The running month's consumption up to yesterday.
pub async fn meter_summary(clients: &PortalClients, ctx: &PortalAuthCtx) -> ApiResult<Value> {
    let edmd = require(clients.edmd.as_ref(), "edmd")?;
    let yesterday = mako_fristen::heute() - Duration::days(1);
    let month = yesterday - Duration::days(i64::from(yesterday.day()) - 1);
    let w = ctx.window(Some(month), Some(yesterday))?;
    get(
        edmd,
        &format!("/api/v1/billing-period/{}", ctx.malo_id),
        &[("from", &w.from.to_string()), ("to", &w.to.to_string())],
    )
    .await
}

// ── Invoices (billingd) ───────────────────────────────────────────────────────

/// The customer's own issued invoices, newest first. A record the risk gate
/// withholds is no invoice yet.
pub async fn invoices(
    clients: &PortalClients,
    ctx: &PortalAuthCtx,
    outcome: Option<&str>,
    limit: u32,
) -> ApiResult<Vec<Value>> {
    let billingd = require(clients.billingd.as_ref(), "billingd")?;
    ctx.window(None, None)?;
    let page = limit.to_string();
    let mut query = vec![
        ("malo_id", ctx.malo_id.as_str()),
        ("limit", page.as_str()),
        ("issued", "true"),
    ];
    if let Some(outcome) = outcome {
        query.push(("outcome", outcome));
    }
    if ctx.sole_occupant {
        let mut rows = list(billingd, "billingd", "/api/v1/billing", &query).await?;
        rows.retain(|r| is_own(ctx, r));
        return Ok(rows);
    }
    let mut numbers: Vec<&str> = ctx.begun().map(|s| s.vertrags_nr.as_str()).collect();
    numbers.sort_unstable();
    numbers.dedup();
    let mut rows = Vec::new();
    for number in numbers {
        let mut own = query.clone();
        own.push(("vertrags_nr", number));
        // Checked again here: an upstream that ignores the filter answers with
        // the whole Marktlokation.
        rows.extend(
            list(billingd, "billingd", "/api/v1/billing", &own)
                .await?
                .into_iter()
                .filter(|r| is_own(ctx, r)),
        );
    }
    rows.sort_by(|a, b| b["created_at"].as_str().cmp(&a["created_at"].as_str()));
    rows.truncate(limit as usize);
    Ok(rows)
}

fn is_own(ctx: &PortalAuthCtx, record: &Value) -> bool {
    record["malo_id"].as_str() == Some(ctx.malo_id.as_str())
        && record["dispatched_at"].is_string()
        && (ctx.sole_occupant
            || record["vertrags_nr"]
                .as_str()
                .is_some_and(|nr| ctx.begun().any(|s| s.vertrags_nr == nr)))
}

/// One invoice as XRechnung CII XML.
///
/// The record is read back first: the id is a UUID, but that is obscurity, not
/// authorization. A foreign one is `404`, not `403` — confirming it exists
/// would turn the id space into an oracle for which invoices the tenant holds.
pub async fn invoice_xml(
    clients: &PortalClients,
    ctx: &PortalAuthCtx,
    record_id: Uuid,
) -> ApiResult<String> {
    let billingd = require(clients.billingd.as_ref(), "billingd")?;
    ctx.window(None, None)?;
    let record = get(billingd, &format!("/api/v1/billing/{record_id}"), &[]).await?;
    if !is_own(ctx, &record) {
        tracing::warn!(
            %record_id,
            requested_malo = %ctx.malo_id,
            "portald: invoice download refused — it is not this customer's"
        );
        return Err(ApiError::NotFound);
    }
    billingd
        .get_text(&format!("/api/v1/billing/{record_id}/xrechnung"))
        .await
        .map_err(upstream_err)?
        .ok_or(ApiError::NotFound)
}

// ── Account (accountingd) ─────────────────────────────────────────────────────

/// The account statement, `from..=to` or the whole supply.
///
/// accountingd keeps one account per Marktlokation. Where somebody else was
/// supplied there, the statement is cut to the customer's own supply and the
/// balance the account carried into it is taken out of every total.
pub async fn statement(
    clients: &PortalClients,
    ctx: &PortalAuthCtx,
    from: Option<Date>,
    to: Option<Date>,
) -> ApiResult<Value> {
    let accountingd = require(clients.accountingd.as_ref(), "accountingd")?;
    if ctx.sole_occupant {
        return match (from, to) {
            (Some(from), Some(to)) => statement_of(accountingd, ctx, from, to).await,
            _ => {
                get(
                    accountingd,
                    &format!("/api/v1/accounts/{}/kontoauszug", ctx.malo_id),
                    &[],
                )
                .await
            }
        };
    }
    let w = ctx.window(from, to)?;
    let carried = carried_over(accountingd, ctx, w).await?;
    let mut statement = statement_of(accountingd, ctx, w.from, w.to).await?;
    for key in ["eroeffnungssaldo_ct", "schlusssaldo_ct"] {
        statement[key] = (cents(&statement, key)? - carried).into();
    }
    // The account's balance today is the customer's only while they are supplied.
    statement["balance_ct"] = match ctx.current() {
        Ok(start) if start == w.supply_from => (cents(&statement, "balance_ct")? - carried).into(),
        _ => Value::Null,
    };
    Ok(statement)
}

/// The open-items balance.
pub async fn balance(clients: &PortalClients, ctx: &PortalAuthCtx) -> ApiResult<Value> {
    let accountingd = require(clients.accountingd.as_ref(), "accountingd")?;
    let path = format!("/api/v1/accounts/{}/balance", ctx.malo_id);
    if ctx.sole_occupant {
        return get(accountingd, &path, &[]).await;
    }
    let start = ctx.current()?;
    let carried = carried_over(accountingd, ctx, ctx.window(Some(start), None)?).await?;
    let mut account = get(accountingd, &path, &[]).await?;
    let own = cents(&account, "balance_ct")? - carried;
    account["balance_ct"] = own.into();
    account["balance_eur"] = format!(
        "{}{}.{:02}",
        if own < 0 { "-" } else { "" },
        own.abs() / 100,
        own.abs() % 100
    )
    .into();
    account["status"] = match own.signum() {
        1 => "overdue",
        -1 => "credit",
        _ => "settled",
    }
    .into();
    Ok(account)
}

async fn statement_of(
    accountingd: &UpstreamClient,
    ctx: &PortalAuthCtx,
    from: Date,
    to: Date,
) -> ApiResult<Value> {
    get(
        accountingd,
        &format!("/api/v1/accounts/{}/kontoauszug", ctx.malo_id),
        &[("from", &from.to_string()), ("to", &to.to_string())],
    )
    .await
}

/// What the account stood at when the customer's supply began.
async fn carried_over(
    accountingd: &UpstreamClient,
    ctx: &PortalAuthCtx,
    w: Window,
) -> ApiResult<i64> {
    let first_day = statement_of(accountingd, ctx, w.supply_from, w.supply_from).await?;
    cents(&first_day, "eroeffnungssaldo_ct")
}

fn cents(v: &Value, key: &str) -> ApiResult<i64> {
    v[key].as_i64().ok_or_else(|| {
        ApiError::upstream(
            "accountingd",
            anyhow::anyhow!("the answer carries no {key}"),
        )
    })
}

/// The Abschlag schedule (§ 40 Abs. 1 EnWG).
pub async fn vorauszahlung(clients: &PortalClients, ctx: &PortalAuthCtx) -> ApiResult<Value> {
    let accountingd = require(clients.accountingd.as_ref(), "accountingd")?;
    account_is_own(ctx)?;
    get(
        accountingd,
        &format!("/api/v1/accounts/{}/vorauszahlung", ctx.malo_id),
        &[],
    )
    .await
}

/// The Marktlokation's account belongs to the customer: nobody else had it, or
/// their supply is running.
pub(crate) fn account_is_own(ctx: &PortalAuthCtx) -> ApiResult<()> {
    if ctx.sole_occupant {
        return Ok(());
    }
    ctx.current().map(drop)
}

// ── Plants and supply status ──────────────────────────────────────────────────

/// EEG/KWKG plants and settlements of the running supply.
pub async fn plants(clients: &PortalClients, ctx: &PortalAuthCtx) -> ApiResult<Value> {
    let einsd = require(clients.einsd.as_ref(), "einsd")?;
    ctx.current()?;
    get(einsd, "/api/v1/anlagen", &[("malo_id", &ctx.malo_id)]).await
}

/// marktd's status of the running supply.
pub async fn versorgung(clients: &PortalClients, ctx: &PortalAuthCtx) -> ApiResult<Value> {
    let marktd = require(clients.marktd.as_ref(), "marktd")?;
    ctx.current()?;
    get(marktd, &format!("/api/v1/versorgung/{}", ctx.malo_id), &[]).await
}

// ── Documents (outputd) ───────────────────────────────────────────────────────

/// The documents issued to the customer, newest first.
pub async fn documents(
    clients: &PortalClients,
    ctx: &PortalAuthCtx,
    kind: Option<&str>,
    limit: u32,
) -> ApiResult<Vec<Value>> {
    let outputd = require(clients.outputd.as_ref(), "outputd")?;
    // Narrowed here, so the page is cut from the customer's own documents.
    let page: u32 = if ctx.sole_occupant { limit } else { 500 };
    let page = page.to_string();
    let mut query = vec![("malo_id", ctx.malo_id.as_str()), ("limit", page.as_str())];
    if let Some(kind) = kind {
        query.push(("kind", kind));
    }
    let mut rows = list(outputd, "outputd", "/api/v1/documents", &query).await?;
    if !ctx.sole_occupant {
        let own = own_invoice_numbers(clients, ctx).await?;
        rows.retain(|d| is_own_document(ctx, d, &own));
    }
    rows.truncate(limit as usize);
    Ok(rows)
}

/// One document's record, or `404` when it is not the customer's.
pub async fn document(
    clients: &PortalClients,
    ctx: &PortalAuthCtx,
    document_id: Uuid,
) -> ApiResult<Value> {
    let outputd = require(clients.outputd.as_ref(), "outputd")?;
    let document = get(outputd, &format!("/api/v1/documents/{document_id}"), &[]).await?;
    let own = if ctx.sole_occupant {
        Vec::new()
    } else {
        own_invoice_numbers(clients, ctx).await?
    };
    if !is_own_document(ctx, &document, &own) {
        tracing::warn!(
            %document_id,
            requested_malo = %ctx.malo_id,
            "portald: document refused — it is not this customer's"
        );
        return Err(ApiError::NotFound);
    }
    Ok(document)
}

/// Whose document it is: named by Kundennummer, or by an invoice number of one
/// of the customer's contracts.
fn is_own_document(ctx: &PortalAuthCtx, document: &Value, own_invoices: &[String]) -> bool {
    document["malo_id"].as_str() == Some(ctx.malo_id.as_str())
        && (ctx.sole_occupant
            || document["kunden_nr"]
                .as_str()
                .is_some_and(|nr| ctx.kunden_nr.as_deref() == Some(nr))
            || (document["kind"] == "INVOICE"
                && document["subject_ref"]
                    .as_str()
                    .is_some_and(|nr| own_invoices.iter().any(|own| own == nr))))
}

async fn own_invoice_numbers(
    clients: &PortalClients,
    ctx: &PortalAuthCtx,
) -> ApiResult<Vec<String>> {
    // Before Lieferbeginn there is no invoice to match, and still documents.
    if clients.billingd.is_none() || ctx.begun().next().is_none() {
        return Ok(Vec::new());
    }
    Ok(invoices(clients, ctx, None, 1000)
        .await?
        .iter()
        .filter_map(|r| r["rechnungsnummer"].as_str().map(str::to_owned))
        .collect())
}
