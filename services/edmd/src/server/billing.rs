//! Deliveries, imbalance and billing-period read endpoints.

use super::*;
use crate::calendar::as_time;

/// Mehr-/Mindermengen are a GPKE / GaBi Gas process, not a StromNZV one.
///
/// § 13 Abs. 3 StromNZV and § 25 GasNZV were repealed with effect from the end
/// of 31 December 2025; the rules live in the Festlegungen themselves.
const IMBALANCE_LEGAL_BASIS: &str =
    "GPKE (BK6-24-174) Teil 1 Kap. 8.4 (Strom) · GaBi Gas 2.1 (BK7-24-01-008) Ziff. 3a (Gas)";

/// A failed settlement read, answered. An interval no reading divides at the
/// period's edge is `422 interval_crosses_period`, naming the interval; every
/// other failure is edmd's own.
fn settlement_read_failed(err: crate::domain::error::EdmError, what: String) -> ApiError {
    if let crate::domain::error::EdmError::IntervalCrossesPeriod {
        malo_id,
        interval_from,
        interval_to,
        period_from,
        period_to,
    } = &err
    {
        let rfc3339 = |t: &OffsetDateTime| {
            t.format(&time::format_description::well_known::Rfc3339)
                .unwrap_or_else(|_| t.to_string())
        };
        return ApiError::unprocessable(err.to_string())
            .with_code("interval_crosses_period")
            .with_fields(serde_json::json!({
                "malo_id": malo_id,
                "interval_from": rfc3339(interval_from),
                "interval_to": rfc3339(interval_to),
                "period_from": period_from.to_string(),
                "period_to": period_to.to_string(),
            }));
    }
    ApiError::internal(anyhow::Error::from(err).context(what))
}

/// The commodity a settlement query balances on: `?sparte=`, else the Sparte
/// the MaLo's readings are stored under (`domain::settlement_sparte`). A gas
/// period runs on the 06:00–06:00 Gastag, so a read assuming Strom would carry
/// six hours of the neighbouring day.
async fn sparte_of(
    state: &HandlerState,
    malo_id: &str,
    raw: Option<&str>,
) -> Result<crate::domain::Sparte, axum::response::Response> {
    let stored = match state.repo.latest_read(malo_id, &state.tenant).await {
        Ok(r) => r.map(|r| r.sparte),
        Err(crate::domain::error::EdmError::InvalidMaloId { malo_id, reason }) => {
            return Err(ApiError::bad_request(format!("{malo_id}: {reason}")).into_response());
        }
        Err(e) => {
            return Err(ApiError::internal(
                anyhow::Error::from(e).context(format!("stored sparte of MaLo {malo_id}")),
            )
            .into_response());
        }
    };
    crate::domain::settlement_sparte(raw, stored).map_err(|e| {
        ApiError::unprocessable_with(
            e,
            serde_json::json!({ "expected": crate::domain::Sparte::CODES }),
        )
        .into_response()
    })
}

#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct DeliveryQueryParams {
    from: Option<String>,
    to: Option<String>,
}

#[utoipa::path(
    get,
    path = "/api/v1/deliveries/{malo_id}",
    tag = "billing",
    params(("malo_id" = String, Path, description = "11-digit Marktlokations-ID"), DeliveryQueryParams),
    responses(
        (status = 200, description = "OK", body = serde_json::Value),
        (status = 401, description = "No or unverifiable token", body = mako_service::ApiError),
        (status = 403, description = "Cedar refused the action", body = mako_service::ApiError),
        (status = 500, description = "Internal error, with an `error_id` the log carries", body = mako_service::ApiError),
    )
)]
pub(crate) async fn get_deliveries(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    State(state): State<HandlerState>,
    Path(malo_id): Path<String>,
    Query(params): Query<DeliveryQueryParams>,
) -> impl IntoResponse {
    // Cedar check — resource tenant is the service-level tenant injected at startup.
    let resource_tenant = state.tenant.as_str();
    if let Err(e) = enforcer.check(&claims.principal(), "read-timeseries", resource_tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }

    let (from, to) = match read_window(params.from.as_deref(), params.to.as_deref()) {
        Ok(w) => w,
        Err(refusal) => return refusal.into_response(),
    };
    let q = TimeSeriesQuery {
        malo_id: malo_id.clone(),
        from,
        to,
        sparte: None,
        tenant: state.tenant.clone(),
    };

    match state.repo.query(&q).await {
        Ok(reads) => {
            let energiemengen: Vec<Energiemenge> = reads.iter().map(read_to_energiemenge).collect();
            Json(energiemengen).into_response()
        }
        Err(err) => ApiError::internal(
            anyhow::Error::from(err).context(format!("get_deliveries failed (malo_id {malo_id})")),
        )
        .into_response(),
    }
}

/// `GET /api/v1/imbalance/{malo_id}/{year}/{month}` query parameters.
#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct ImbalanceParams {
    /// `strom` · `gas` — the saldo aggregates over the commodity's balancing
    /// day, and for Gas that is the 06:00 Gastag. Absent, the Sparte the MaLo's
    /// readings are stored under; with none stored, `422`.
    sparte: Option<String>,
    /// The **bilanzierte** (profile-allocated) quantity for the period, in kWh.
    ///
    /// Required. edmd measures; it does not balance. The bilanzierte Menge is
    /// what the Bilanzkreis was charged from the load profile — a commercial
    /// figure held by the supplier or read from the MaBiS/allocation side — and
    /// no amount of metering data yields it. Without it there is no comparison
    /// to make, so the endpoint refuses rather than returning the measured total
    /// twice and calling the difference zero.
    #[param(value_type = Option<String>)]
    bilanziert_kwh: Option<Decimal>,
}

#[utoipa::path(
    get,
    path = "/api/v1/imbalance/{malo_id}/{year}/{month}",
    tag = "billing",
    params(("malo_id" = String, Path, description = "11-digit Marktlokations-ID"), ("year" = i32, Path, description = "Calendar year"), ("month" = u8, Path, description = "Month, 1–12"), ImbalanceParams),
    extensions(("x-mcp" = json!({"tool":"get_imbalance","level":"read","manual":true}))),
    responses(
        (status = 200, description = "OK", body = serde_json::Value),
        (status = 400, description = "Malformed request", body = mako_service::ApiError),
        (status = 401, description = "No or unverifiable token", body = mako_service::ApiError),
        (status = 403, description = "Cedar refused the action", body = mako_service::ApiError),
        (status = 404, description = "Not found", body = mako_service::ApiError),
        (status = 422, description = "Refused on its content", body = mako_service::ApiError),
        (status = 500, description = "Internal error, with an `error_id` the log carries", body = mako_service::ApiError),
    )
)]
pub(crate) async fn get_imbalance(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    State(state): State<HandlerState>,
    Path((malo_id, year, month)): Path<(String, i32, u8)>,
    Query(params): Query<ImbalanceParams>,
) -> impl IntoResponse {
    use time::{Date, Month};

    let resource_tenant = state.tenant.as_str();
    if let Err(e) = enforcer.check(&claims.principal(), "read-imbalance", resource_tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }

    let month_enum = match Month::try_from(month) {
        Ok(m) => m,
        Err(_) => return ApiError::bad_request("invalid month").into_response(),
    };

    let from = match Date::from_calendar_date(year, month_enum, 1) {
        Ok(d) => d,
        Err(_) => return ApiError::bad_request("invalid date").into_response(),
    };
    // The last day of the month, from `Month::length`, which already knows about
    // leap years. Rolling forward to the first of the next month and stepping
    // back needed a December special case and a `Month::try_from(month + 1)` that
    // only avoided panicking because of it.
    let to = match Date::from_calendar_date(year, month_enum, month_enum.length(year)) {
        Ok(d) => d,
        Err(_) => return ApiError::bad_request("date calculation failed").into_response(),
    };

    let Some(bilanziert_kwh) = params.bilanziert_kwh else {
        return ApiError::unprocessable_with("bilanziert_kwh is required", serde_json::json!({ "hinweis": "Der Mehr-/Mindermengensaldo vergleicht die gemessene mit der \
                            bilanzierten Menge. edmd hält nur die gemessene Hälfte; die \
                            bilanzierte Menge stammt aus der Bilanzkreisabrechnung und ist \
                            als Parameter zu übergeben.", "legal_basis": IMBALANCE_LEGAL_BASIS })).into_response();
    };

    let sparte = match sparte_of(&state, &malo_id, params.sparte.as_deref()).await {
        Ok(s) => s,
        Err(r) => return r,
    };
    match state
        .repo
        .imbalance(&malo_id, from, to, &state.tenant, sparte, bilanziert_kwh)
        .await
    {
        Ok(report) => {
            let mut body = serde_json::to_value(&report).unwrap_or_default();
            if let Some(obj) = body.as_object_mut() {
                obj.insert(
                    "legal_basis".to_owned(),
                    serde_json::json!(IMBALANCE_LEGAL_BASIS),
                );
                // Which side owes whom, spelled out: the naming is from the
                // network operator's side and inverts the intuitive reading.
                obj.insert(
                    "richtung".to_owned(),
                    serde_json::json!(if report.mehrmenge_kwh > Decimal::ZERO {
                        "MEHRMENGE — Netzbetreiber vergütet dem Lieferanten"
                    } else if report.mindermenge_kwh > Decimal::ZERO {
                        "MINDERMENGE — Netzbetreiber stellt dem Lieferanten in Rechnung"
                    } else {
                        "AUSGEGLICHEN"
                    }),
                );
            }
            Json(body).into_response()
        }
        Err(crate::domain::error::EdmError::NoData { .. }) => {
            ApiError::not_found("no billable reading for this MaLo in the period")
                .with_fields(serde_json::json!({
                    "hinweis": "Ohne gemessene Menge ist der Saldo unbekannt, nicht null.",
                }))
                .into_response()
        }
        Err(crate::domain::error::EdmError::InvalidMaloId { malo_id, reason }) => {
            ApiError::bad_request(format!("{malo_id}: {reason}")).into_response()
        }
        Err(err) => {
            settlement_read_failed(err, format!("get_imbalance failed (malo_id {malo_id})"))
                .into_response()
        }
    }
}

/// `GET /api/v1/billing-period/{malo_id}?from=YYYY-MM-DD&to=YYYY-MM-DD`
///
/// Returns the aggregated billing-period summary for a MaLo.
///
/// Consumed by `invoicd` for RLM plausibility and by `netzbilanzd` for
/// NNE invoice generation.  Includes:
/// - `arbeitsmenge_kwh` — total energy quantity
/// - `spitzenleistung_kw` — peak demand (RLM Strom only)
/// - `brennwert_kwh_per_m3` / `zustandszahl` — Gas conversion factors
///
/// Source: GPKE (BK6-24-174) Teil 1; GeLi Gas 3.0 (BK7-24-01-009).
#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct BillingPeriodParams {
    /// ISO 8601 date `YYYY-MM-DD` — start of billing period (inclusive).
    from: Option<String>,
    /// ISO 8601 date `YYYY-MM-DD` — end of billing period (inclusive).
    to: Option<String>,
    /// `strom` · `gas` · `wasser` · `waerme` — decides whether the period runs
    /// on calendar days or on the Gastag. Absent, the Sparte the MaLo's
    /// readings are stored under; with none stored, `422`.
    sparte: Option<String>,
}

#[utoipa::path(
    get,
    path = "/api/v1/billing-period/{malo_id}",
    tag = "billing",
    params(("malo_id" = String, Path, description = "11-digit Marktlokations-ID"), BillingPeriodParams),
    extensions(("x-mcp" = json!({"tool":"get_billing_period","level":"read","manual":true}))),
    responses(
        (status = 200, description = "OK", body = serde_json::Value),
        (status = 400, description = "Malformed request", body = mako_service::ApiError),
        (status = 401, description = "No or unverifiable token", body = mako_service::ApiError),
        (status = 403, description = "Cedar refused the action", body = mako_service::ApiError),
        (status = 404, description = "No billable reading in the period", body = mako_service::ApiError),
        (status = 422, description = "`interval_crosses_period`: an interval runs across the period's edge, no reading divides it and a day of it has no weight (`PUT /api/v1/tagesgewichte/{sparte}`); or no Sparte is stored", body = mako_service::ApiError),
        (status = 500, description = "Internal error, with an `error_id` the log carries", body = mako_service::ApiError),
    )
)]
pub(crate) async fn get_billing_period(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    State(state): State<HandlerState>,
    Path(malo_id): Path<String>,
    Query(params): Query<BillingPeriodParams>,
) -> impl IntoResponse {
    use time::macros::format_description;

    let resource_tenant = state.tenant.as_str();
    if let Err(e) = enforcer.check(&claims.principal(), "read-billing-period", resource_tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }

    let fmt = format_description!("[year]-[month]-[day]");

    let period_from = match params.from.as_deref() {
        Some(s) => match time::Date::parse(s, &fmt) {
            Ok(d) => d,
            Err(_) => {
                return ApiError::bad_request("invalid 'from' date — use YYYY-MM-DD")
                    .into_response();
            }
        },
        None => {
            return ApiError::bad_request("'from' query parameter is required").into_response();
        }
    };

    let period_to = match params.to.as_deref() {
        Some(s) => match time::Date::parse(s, &fmt) {
            Ok(d) => d,
            Err(_) => {
                return ApiError::bad_request("invalid 'to' date — use YYYY-MM-DD").into_response();
            }
        },
        None => period_from, // Default: single-day period
    };

    if period_to < period_from {
        return ApiError::bad_request("'to' must be >= 'from'").into_response();
    }

    let sparte = match sparte_of(&state, &malo_id, params.sparte.as_deref()).await {
        Ok(s) => s,
        Err(r) => return r,
    };
    let q = BillingPeriodQuery {
        malo_id: malo_id.clone(),
        period_from,
        period_to,
        tenant: state.tenant.clone(),
        sparte,
    };

    match state.repo.billing_period(&q).await {
        Ok(Some(period)) => Json(serde_json::to_value(period).unwrap_or_default()).into_response(),
        Ok(None) => ApiError::NotFound.into_response(),
        Err(err) => settlement_read_failed(
            err,
            format!("get_billing_period failed (malo_id {malo_id})"),
        )
        .into_response(),
    }
}

// ── Billing periods collection (netzbilanzd MaLo discovery) ──────────────────

/// `GET /api/v1/billing-periods?from=YYYY-MM-DD&to=YYYY-MM-DD&tenant=...`
///
/// Every MaLo that **has meter data** in the requested window, with its
/// commodity and the observed extent of that data.
///
/// Used by `netzbilanzd` to discover which MaLo IDs to submit Summenzeitreihen
/// for. That is a question about readings, so it is answered from the readings:
/// a cross-MaLo `SELECT DISTINCT` over meterstore's version-resolved relation,
/// evaluated across both tiers in one plan.
///
/// Discovery must not run off `meter_billing_periods`: that table is the
/// **cache**, which `billing_period()` fills lazily on read-through. A MaLo whose
/// aggregate has never been requested has no row there, so scanning it would
/// make that MaLo invisible to discovery and leave its Summenzeitreihe
/// unsubmitted — a MaBiS gap no error surfaces, because an empty list is a valid
/// answer.
///
/// This is the collection form; `GET /api/v1/billing-period/{malo_id}` returns
/// the aggregate for a single MaLo.
#[derive(serde::Deserialize, utoipa::IntoParams)]
#[serde(deny_unknown_fields)]
#[into_params(parameter_in = Query)]
pub(crate) struct BillingPeriodsParams {
    /// Period start date inclusive (YYYY-MM-DD). Defaults to the start of the
    /// previous month — the window MaBiS actually asks about.
    from: Option<String>,
    /// Period end date inclusive (YYYY-MM-DD). Defaults to today.
    to: Option<String>,
    /// Optional tenant filter. It must equal the authorised tenant; it exists so
    /// a caller can assert which tenant it believes it is talking to.
    tenant: Option<String>,
    /// Only MaLos of this commodity (`STROM`, `GAS`).
    sparte: Option<String>,
    /// MaLos per page (default 1000, at most 5000).
    limit: Option<i64>,
    /// The `weiter` of the previous page.
    nach: Option<String>,
}

/// One MaLo with readings in the window.
#[derive(Debug, serde::Deserialize, serde::Serialize, utoipa::ToSchema)]
pub(crate) struct DiscoveredMalo {
    malo_id: String,
    /// Start of the first reading in the window.
    first_interval: String,
    /// End of the last reading in the window.
    last_interval: String,
    /// The commodity the readings are stored under.
    sparte: Option<String>,
    interval_count: i64,
}

/// A page of the MaLos with readings in a window, in `malo_id` order.
#[derive(Debug, serde::Serialize, utoipa::ToSchema)]
pub(crate) struct BillingPeriodsPage {
    billing_periods: Vec<DiscoveredMalo>,
    #[schema(format = Date)]
    from: String,
    #[schema(format = Date)]
    to: String,
    /// Pass as `nach` for the next page; `null` states that the list is
    /// complete, and is always present for a caller to require.
    #[schema(required)]
    weiter: Option<String>,
}

#[utoipa::path(
    get,
    path = "/api/v1/billing-periods",
    tag = "billing",
    params(BillingPeriodsParams),
    responses(
        (status = 200, description = "A page of the MaLos with readings in the window", body = BillingPeriodsPage),
        (status = 400, description = "Malformed request, or an unknown Sparte", body = mako_service::ApiError),
        (status = 401, description = "No or unverifiable token", body = mako_service::ApiError),
        (status = 403, description = "Cedar refused the action", body = mako_service::ApiError),
        (status = 500, description = "Internal error, with an `error_id` the log carries", body = mako_service::ApiError),
    )
)]
pub(crate) async fn list_billing_periods(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    State(state): State<HandlerState>,
    Query(params): Query<BillingPeriodsParams>,
) -> impl IntoResponse {
    use time::macros::format_description;
    let resource_tenant = state.tenant.as_str();
    if let Err(e) = enforcer.check(&claims.principal(), "read-billing-period", resource_tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }

    // Cedar authorised the caller against `resource_tenant`, so the query must
    // run against that same tenant. Binding a caller-supplied `?tenant=` would
    // let a principal cleared for its own tenant read any other tenant's
    // portfolio, since the parameter is never re-authorised.
    if let Some(requested) = params.tenant.as_deref()
        && requested != resource_tenant
    {
        return ApiError::forbidden("tenant parameter does not match the authorised tenant")
            .into_response();
    }

    let fmt = format_description!("[year]-[month]-[day]");
    let today = mako_fristen::heute();
    let parse_date = |raw: Option<&str>, fallback: time::Date| match raw {
        Some(s) => time::Date::parse(s, fmt)
            .map_err(|_| s.to_owned())
            .map(Some),
        None => Ok(Some(fallback)),
    };
    // A malformed date is a 400, not a silent `Date::MIN`/`Date::MAX` that
    // quietly widens the scan to all of history.
    let (from_date, to_date) = match (
        parse_date(params.from.as_deref(), previous_month_start(today)),
        parse_date(params.to.as_deref(), today),
    ) {
        (Ok(Some(f)), Ok(Some(t))) if f <= t => (f, t),
        (Err(bad), _) | (_, Err(bad)) => {
            return ApiError::bad_request(format!("invalid date {bad:?}; expected YYYY-MM-DD"))
                .into_response();
        }
        _ => {
            return ApiError::bad_request("`to` must be on or after `from`").into_response();
        }
    };

    let limit = params.limit.unwrap_or(1000).clamp(1, 5000);
    let (Some(first), Some(last)) = (
        crate::calendar::meter_date(from_date).and_then(|d| metering::DayBoundary::Strom.day(d)),
        crate::calendar::meter_date(to_date).and_then(|d| metering::DayBoundary::Strom.day(d)),
    ) else {
        return ApiError::bad_request("the window lies outside the supported calendar")
            .into_response();
    };
    let (from_ts, to_ts) = (first.start(), last.end());

    let sparte = match params.sparte.as_deref() {
        None => None,
        Some(raw) => match crate::domain::settlement_sparte(Some(raw), None) {
            Ok(s) => Some(s.as_str().to_uppercase()),
            Err(e) => return ApiError::bad_request(e).into_response(),
        },
    };
    let nach = params.nach.filter(|n| !n.is_empty());

    let store = state.repo.store();
    // One row past the page, so a page of exactly `limit` MaLos is known to be
    // the last one.
    let sql = discovery_sql(
        &store.resolved_table(),
        sparte.is_some(),
        nach.is_some(),
        limit + 1,
    );
    let text = |v: String| datafusion::scalar::ScalarValue::Utf8(Some(v));
    let mut bound = vec![
        text(resource_tenant.to_owned()),
        ts_param(as_time(from_ts)),
        ts_param(as_time(to_ts)),
    ];
    bound.extend(sparte.map(text));
    bound.extend(nach.map(text));

    let rows = match store
        .query_with_params(&sql, bound)
        .await
        .and_then(|r| r.to_json())
    {
        Ok(rows) => rows,
        Err(e) => {
            return ApiError::internal(
                anyhow::Error::from(e).context("list_billing_periods failed"),
            )
            .into_response();
        }
    };
    match rows
        .into_iter()
        .map(serde_json::from_value)
        .collect::<Result<Vec<DiscoveredMalo>, _>>()
    {
        Ok(rows) => {
            let (billing_periods, weiter) = page(rows, limit);
            Json(BillingPeriodsPage {
                billing_periods,
                from: from_date.to_string(),
                to: to_date.to_string(),
                weiter,
            })
            .into_response()
        }
        Err(e) => {
            ApiError::internal(anyhow::Error::from(e).context("a discovery row does not read"))
                .into_response()
        }
    }
}

/// Cross-MaLo discovery over the version-resolved relation: `$1` tenant, `$2`
/// and `$3` the window, then the Sparte and the MaLo-ID the page starts after,
/// each where asked for. Every value is bound; `probe` is a clamped number.
/// `from` is a SQL reserved word, hence quoted.
fn discovery_sql(table: &str, sparte: bool, nach: bool, probe: i64) -> String {
    let sparte_clause = if sparte {
        r#" AND UPPER("sparte") = $4"#
    } else {
        ""
    };
    let nach_clause = match (nach, sparte) {
        (false, _) => "",
        (true, false) => r#" AND "malo_id" > $4"#,
        (true, true) => r#" AND "malo_id" > $5"#,
    };
    format!(
        r#"SELECT "malo_id",
                  MIN("from")  AS first_interval,
                  MAX("to")    AS last_interval,
                  MIN("sparte") AS sparte,
                  COUNT(*)     AS interval_count
             FROM "{table}"
            WHERE "tenant" = $1 AND "from" >= $2 AND "from" < $3{sparte_clause}{nach_clause}
            GROUP BY "malo_id"
            ORDER BY "malo_id"
            LIMIT {probe}"#
    )
}

/// `rows`, read one past `limit`, cut to the page, and the MaLo-ID the next
/// page starts after — `None` when the list ends here.
fn page(mut rows: Vec<DiscoveredMalo>, limit: i64) -> (Vec<DiscoveredMalo>, Option<String>) {
    let limit = usize::try_from(limit).unwrap_or(usize::MAX);
    let more = rows.len() > limit;
    rows.truncate(limit);
    let weiter = rows
        .last()
        .filter(|_| more)
        .map(|last| last.malo_id.clone());
    (rows, weiter)
}

/// The first day of the month before the one containing `day`.
fn previous_month_start(day: time::Date) -> time::Date {
    let first = day.replace_day(1).unwrap_or(day);
    first.previous_day().map_or(first, |last_of_prev| {
        last_of_prev.replace_day(1).unwrap_or(last_of_prev)
    })
}

#[cfg(test)]
mod discovery_page_tests {
    use super::{DiscoveredMalo, discovery_sql, page};

    fn rows(n: usize) -> Vec<DiscoveredMalo> {
        (0..n)
            .map(|i| DiscoveredMalo {
                malo_id: format!("M{i:05}"),
                first_interval: "2026-01-01T00:00:00Z".to_owned(),
                last_interval: "2026-02-01T00:00:00Z".to_owned(),
                sparte: Some("STROM".to_owned()),
                interval_count: 1,
            })
            .collect()
    }

    /// A list that exactly fills the page is complete: a `weiter` there would
    /// send every caller for one more, empty page.
    #[test]
    fn a_list_that_fills_the_page_ends_there() {
        let (out, weiter) = page(rows(1_000), 1_000);
        assert_eq!((out.len(), weiter), (1_000, None));
    }

    /// One row past the page is cut, and `weiter` names the last MaLo listed —
    /// a list cut without it reads as „that is all of them".
    #[test]
    fn a_longer_list_names_where_the_next_page_starts() {
        let (out, weiter) = page(rows(1_001), 1_000);
        assert_eq!(out.len(), 1_000);
        assert_eq!(weiter.as_deref(), Some("M00999"));
    }

    /// Each clause names the parameter bound for it, in the order bound.
    #[test]
    fn the_clauses_and_their_parameters_agree() {
        let sql = |sparte, nach| discovery_sql("t", sparte, nach, 11);
        assert!(!sql(false, false).contains("$4"));
        assert!(sql(true, false).contains(r#"UPPER("sparte") = $4"#));
        assert!(sql(false, true).contains(r#""malo_id" > $4"#));
        let both = sql(true, true);
        assert!(both.contains(r#"UPPER("sparte") = $4"#) && both.contains(r#""malo_id" > $5"#));
    }
}
