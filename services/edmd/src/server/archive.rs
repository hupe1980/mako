//! Cold-tier archive surface: status, single-MaLo and portfolio MMM aggregation,
//! raw time-series export, and read-only analytical SQL — all evaluated by
//! meterstore across the hot + cold tiers. External Iceberg clients use
//! meterstore's own catalog facade, not an edmd-hosted REST catalog.

use super::*;
use crate::calendar::as_timestamp;
use crate::store::TENANT_COL;

/// Parse a path MaLo-ID, answering `400` rather than failing inside the store.
///
/// `metering::MaloId` enforces the BDEW Bildungsvorschrift (eleven digits,
/// Vergabestelle 1–9, Anwendungshilfe check digit). A value that cannot be a
/// MaLo is a bad request, not a lookup that happened to find nothing.
fn parse_malo(malo_id: &str) -> Result<metering::MaloId, ApiError> {
    malo_id
        .parse()
        .map_err(|e: metering::ParseError| ApiError::bad_request(format!("{malo_id}: {e}")))
}

/// Open a series query for `malo`, answering `500` if the store refuses.
fn open_series(
    store: &meterstore::MeterStore,
    malo: metering::MaloId,
) -> Result<meterstore::SeriesQuery<'_>, ApiError> {
    store.series(malo).map_err(ApiError::internal)
}

// ── Archive endpoint handlers ─────────────────────────────────────────────────

#[derive(serde::Serialize, utoipa::ToSchema)]
struct ArchiveStatus {
    cold_tier_enabled: bool,
    backend: &'static str,
    tables: Vec<ArchiveTable>,
    /// Tables whose status could not be read; the log carries the cause.
    unreadable: Vec<String>,
}

#[derive(serde::Serialize, utoipa::ToSchema)]
struct ArchiveTable {
    table: String,
    watermark: String,
    watermark_lag_seconds: Option<i64>,
    hot_partitions: i64,
    partitions_ahead: i64,
    invariant_violations: i64,
    healthy: bool,
}

/// Report the watermark, partition counts and tier health of each table.
#[utoipa::path(
    get,
    path = "/api/v1/archive/status",
    tag = "archive",
    responses(
        (status = 200, description = "Catalogue status", body = ArchiveStatus),
        (status = 401, description = "No or unverifiable token", body = mako_service::ApiError),
        (status = 403, description = "Cedar refused the action", body = mako_service::ApiError),
    )
)]
pub(crate) async fn get_archive_status(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    State(state): State<HandlerState>,
) -> impl IntoResponse {
    let resource_tenant = state.tenant.as_str();
    if let Err(e) = enforcer.check(&claims.principal(), "read-archive-status", resource_tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }

    let mut tables = Vec::new();
    let mut unreadable = Vec::new();
    for (table, status) in state
        .catalog
        .status(metering::prelude::Timestamp::now())
        .await
    {
        match status {
            Ok(row) => tables.push(ArchiveTable {
                table,
                watermark: row.watermark.to_string(),
                watermark_lag_seconds: row.watermark_lag_seconds,
                hot_partitions: row.hot_partitions,
                partitions_ahead: row.partitions_ahead,
                invariant_violations: row.invariant_violations,
                healthy: row.healthy,
            }),
            Err(error) => {
                tracing::error!(%table, %error, "archive status unreadable");
                unreadable.push(table);
            }
        }
    }
    Json(ArchiveStatus {
        cold_tier_enabled: state.cold_tier_enabled,
        backend: "meterstore",
        tables,
        unreadable,
    })
    .into_response()
}

#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct ArchiveOlapParams {
    /// RFC 3339 start (inclusive).
    from: Option<String>,
    /// RFC 3339 end (inclusive).
    to: Option<String>,
}

/// `GET /api/v1/archive/olap/{malo_id}?from=RFC3339&to=RFC3339`
///
/// DataFusion OLAP query over archived `meter_reads` for one MaLo.
///
/// Returns the aggregated MMM result: total kWh, read count, and period bounds.
/// Requires Iceberg/S3 archival to be enabled and configured.
///
/// This is the primary endpoint for MMM aggregation over archived data.
/// For recent data (< 12 months) use `/api/v1/billing-period/{malo_id}`.
#[utoipa::path(
    get,
    path = "/api/v1/archive/olap/{malo_id}",
    tag = "archive",
    params(("malo_id" = String, Path, description = "11-digit Marktlokations-ID"), ArchiveOlapParams),
    responses(
        (status = 200, description = "OK", body = serde_json::Value),
        (status = 401, description = "No or unverifiable token", body = mako_service::ApiError),
        (status = 403, description = "Cedar refused the action", body = mako_service::ApiError),
        (status = 500, description = "Internal error, with an `error_id` the log carries", body = mako_service::ApiError),
    )
)]
pub(crate) async fn get_archive_olap(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    State(state): State<HandlerState>,
    Path(malo_id): Path<String>,
    Query(params): Query<ArchiveOlapParams>,
) -> impl IntoResponse {
    let resource_tenant = state.tenant.as_str();
    if let Err(e) = enforcer.check(&claims.principal(), "read-archive-olap", resource_tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }

    let (from, to) = match read_window(params.from.as_deref(), params.to.as_deref()) {
        Ok(w) => w,
        Err(refusal) => return refusal.into_response(),
    };
    // MMM aggregation now runs against the version-resolved, tier-split series
    // meterstore hands back — the same numbers a settlement would reconcile.
    let query = match parse_malo(&malo_id).and_then(|m| open_series(state.repo.store(), m)) {
        Ok(q) => q,
        Err(refusal) => return refusal.into_response(),
    };

    let query = match query.column_eq(
        TENANT_COL,
        datafusion::scalar::ScalarValue::Utf8(Some(state.tenant.clone())),
    ) {
        Ok(q) => q,
        Err(e) => {
            return ApiError::internal(
                anyhow::Error::from(e).context("series read could not be scoped to the tenant"),
            )
            .into_response();
        }
    };
    let (Ok(start), Ok(end)) = (as_timestamp(from), as_timestamp(to)) else {
        return ApiError::bad_request("range outside the metering calendar").into_response();
    };
    match query.range(start, end).collect().await {
        Ok(Some(series)) => {
            // The same canonical Bezug projection the REST and MCP aggregates
            // use: a resolved read spans every register, so summing it raw mixed
            // Einspeisung into the total, counted a dual-tariff meter's
            // consumption twice, and admitted Faulty intervals the settlement
            // side must never see (`domain::register`).
            let intervals = crate::domain::register::energy_intervals_from(
                series.intervals,
                crate::domain::EnergyDirection::Bezug,
            );
            let total: rust_decimal::Decimal =
                intervals.iter().map(metering::MeterInterval::value).sum();
            Json(serde_json::json!({
                "malo_id": malo_id,
                "total_kwh": total.to_string(),
                "read_count": intervals.len(),
                "from": from.to_string(),
                "to": to.to_string(),
            }))
            .into_response()
        }
        Ok(None) => ApiError::NotFound.into_response(),
        Err(e) => ApiError::internal(
            anyhow::Error::from(e)
                .context(format!("archive OLAP query failed (malo_id {malo_id})")),
        )
        .into_response(),
    }
}

#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct PortfolioParams {
    from: Option<String>,
    to: Option<String>,
    #[serde(default = "default_portfolio_limit")]
    limit: usize,
}
pub(crate) fn default_portfolio_limit() -> usize {
    100
}

/// `GET /api/v1/archive/portfolio?from=RFC3339&to=RFC3339&limit=N`
///
/// Portfolio-level Bezug aggregation across both tiers, evaluated in one
/// version-resolved plan by meterstore, then projected onto the canonical
/// register set. Returns total kWh and read count per MaLo, ordered by
/// consumption descending, capped at `limit` measuring points.
///
/// # Why this is two steps rather than one `GROUP BY malo_id`
///
/// A bare `SUM("value") … GROUP BY "malo_id"` is the register defect at portfolio
/// scale: a prosumer's Einspeisung added to its Bezug, a dual-tariff meter's
/// `1.8.0` counted *again* as `1.8.1 + 1.8.2`, kvarh and kW registers in a kWh
/// figure, `FAULTY` intervals included — in a result this endpoint calls
/// portfolio-wide MMM, which is money.
///
/// The projection cannot be pushed into the scan: it needs to parse OBIS codes,
/// and meterstore registers calendar UDFs but no OBIS ones. So the scan groups
/// per `(malo_id, obis_code)` — a handful of rows per measuring point — and the
/// register decision is made in Rust by the *same* `energy_intervals_from` every
/// other aggregate uses, over one synthetic interval per register spanning that
/// register's own coverage. The total-vs-tariff overlap rule then does the right
/// thing: a tariff register whose coverage lies inside a total register's is
/// dropped, and one that reports where no total does is kept.
///
/// `limit` bounds **measuring points**. The scan itself is bounded separately,
/// and `truncated` says when that bound was reached — a capped list that looks
/// complete is how a partial portfolio gets mistaken for the whole one.
#[utoipa::path(
    get,
    path = "/api/v1/archive/portfolio",
    tag = "archive",
    params(PortfolioParams),
    responses(
        (status = 200, description = "OK", body = serde_json::Value),
        (status = 401, description = "No or unverifiable token", body = mako_service::ApiError),
        (status = 403, description = "Cedar refused the action", body = mako_service::ApiError),
        (status = 500, description = "Internal error, with an `error_id` the log carries", body = mako_service::ApiError),
    )
)]
pub(crate) async fn get_archive_portfolio(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    State(state): State<HandlerState>,
    Query(params): Query<PortfolioParams>,
) -> impl IntoResponse {
    use metering::MeterInterval;
    use rust_decimal::Decimal;
    use std::collections::BTreeMap;

    let resource_tenant = state.tenant.as_str();
    if let Err(e) = enforcer.check(&claims.principal(), "read-archive-olap", resource_tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }

    let (from, to) = match read_window(params.from.as_deref(), params.to.as_deref()) {
        Ok(w) => w,
        Err(refusal) => return refusal.into_response(),
    };
    // A hostile `limit` would otherwise reach the SQL text; clamp it to a sane
    // ceiling and render it as a plain integer so it cannot carry an injection.
    let limit = params.limit.clamp(1, 10_000);
    // Registers per measuring point, generously: Bezug + Einspeisung + HT + NT +
    // Blindarbeit + a maximum register + a fault counter is seven. The scan cap
    // is expressed here rather than as a magic number in the SQL so the response
    // can explain what `truncated` means.
    const REGISTERS_PER_POINT: usize = 8;
    let row_cap = limit.saturating_mul(REGISTERS_PER_POINT).max(1_000);

    // `from` is a SQL reserved word, hence quoted; the bounds and the tenant
    // travel as bound parameters so no value reaches the SQL text. The tenant
    // predicate is defence in depth — a deployment writes only its own tenant —
    // but it keeps the aggregate correct even if a store is ever shared.
    //
    // Non-billable qualities are excluded in the scan (§ 40a Abs. 2 EnWG) rather
    // than after materialising: it is the one part of the projection SQL *can*
    // express, and it is the part that removes the most rows.
    //
    // Ordered by `malo_id` so the cap is deterministic. Ordering by an
    // unprojected `SUM` would rank on precisely the inflated number this
    // endpoint exists to stop reporting.
    let store = state.repo.store();
    let sql = format!(
        r#"SELECT "malo_id",
                  "obis_code",
                  SUM("value")  AS total_kwh,
                  COUNT(*)      AS read_count,
                  MIN("from")   AS span_from,
                  MAX("to")     AS span_to
             FROM "{table}"
            WHERE "from" >= $1 AND "from" < $2 AND "tenant" = $3
              AND "quality" NOT IN ('FAULTY', 'UNKNOWN')
            GROUP BY "malo_id", "obis_code"
            ORDER BY "malo_id", "obis_code"
            LIMIT {row_cap}"#,
        table = store.resolved_table(),
    );

    let rows = match store
        .query_with_params(
            &sql,
            vec![
                ts_param(from),
                ts_param(to),
                datafusion::scalar::ScalarValue::Utf8(Some(state.tenant.clone())),
            ],
        )
        .await
    {
        Ok(result) => {
            let spans = result.spans_tiers();
            match result.to_json() {
                Ok(rows) => (rows, spans),
                Err(e) => {
                    return ApiError::internal(
                        anyhow::Error::from(e).context("portfolio JSON serialisation failed"),
                    )
                    .into_response();
                }
            }
        }
        Err(e) => {
            return ApiError::internal(
                anyhow::Error::from(e).context("portfolio aggregation query failed"),
            )
            .into_response();
        }
    };
    let (rows, spans_tiers) = rows;
    let truncated = rows.len() >= row_cap;

    // One synthetic interval per register, spanning that register's own
    // coverage, carrying its summed energy. `energy_intervals_from` then applies
    // the whole projection: non-kWh registers dropped, Einspeisung dropped, and
    // a tariff register dropped exactly where a total register covers it.
    let mut per_point: BTreeMap<String, (Vec<MeterInterval>, i64)> = BTreeMap::new();
    for row in &rows {
        let Some(malo_id) = row.get("malo_id").and_then(|v| v.as_str()) else {
            continue;
        };
        let obis = row
            .get("obis_code")
            .and_then(|v| v.as_str())
            .and_then(|s| s.parse().ok());
        let Some(value) = row.get("total_kwh").and_then(decimal_from_json) else {
            continue;
        };
        let (Some(span_from), Some(span_to)) = (
            row.get("span_from").and_then(json_instant),
            row.get("span_to").and_then(json_instant),
        ) else {
            continue;
        };
        let count = row
            .get("read_count")
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(0);
        // The scan already excluded the non-billable qualities, so every
        // register that reaches here is billable. The synthetic interval
        // carries the flag that says so rather than one it did not measure.
        let (Ok(span_from), Ok(span_to)) = (as_timestamp(span_from), as_timestamp(span_to)) else {
            return ApiError::internal(anyhow::anyhow!(
                "stored register span outside the metering calendar"
            ))
            .into_response();
        };
        let Ok(mut synthetic) =
            MeterInterval::new(span_from, span_to, value, QualityFlag::Measured)
        else {
            // A register whose coverage is a single instant spans no time.
            continue;
        };
        if let Some(code) = obis {
            synthetic = synthetic.with_obis(code);
        }
        let entry = per_point.entry(malo_id.to_owned()).or_default();
        entry.0.push(synthetic);
        entry.1 += count;
    }

    let mut portfolio: Vec<(String, Decimal, i64)> = per_point
        .into_iter()
        .map(|(malo_id, (registers, count))| {
            let projected = crate::domain::energy_intervals_from(
                registers,
                crate::domain::EnergyDirection::Bezug,
            );
            let total: Decimal = projected.iter().map(MeterInterval::value).sum();
            (malo_id, total, count)
        })
        .collect();
    // Ranked on the **projected** figure — the one the endpoint reports.
    portfolio.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let points_scanned = portfolio.len();
    portfolio.truncate(limit);

    Json(serde_json::json!({
        "from": from.to_string(),
        "to": to.to_string(),
        "malo_count": portfolio.len(),
        "points_scanned": points_scanned,
        // The register scan hit its cap, so the ranking is over what was
        // scanned rather than over the whole portfolio. Reported rather than
        // implied.
        "truncated": truncated,
        "spans_tiers": spans_tiers,
        "portfolio": portfolio
            .into_iter()
            .map(|(malo_id, total_kwh, read_count)| {
                serde_json::json!({
                    "malo_id": malo_id,
                    "total_kwh": total_kwh.to_string(),
                    "read_count": read_count,
                })
            })
            .collect::<Vec<_>>(),
        "projection": "Bezug, billable qualities only, one register set per point \
                       (domain::register)",
    }))
    .into_response()
}

/// A DataFusion `Decimal128` rendered into JSON, back as a `Decimal`.
///
/// `to_json` runs the batch through arrow's `ArrayWriter`, which renders a
/// `Decimal128` as a JSON **number**, not a string. Both forms are accepted here
/// because the writer's choice is not edmd's contract, and a number is parsed
/// through its decimal *text* rather than `as_f64`, so nothing is rounded twice.
///
/// **One precision bound is worth stating.** `serde_json` backs a number with an
/// `f64` unless `arbitrary_precision` is on, so the round trip is exact only
/// while the value fits f64's ~15–17 significant digits. `NUMERIC(18,5)` can
/// hold 18, so a figure above roughly 10¹⁰ kWh — ten TWh at a single measuring
/// point — could lose its last digits here. Real per-MaLo portfolio totals are
/// eight or nine significant digits, so this is a documented ceiling rather than
/// a live hazard; the exact path for bulk figures is the Arrow IPC one, which
/// carries `Decimal128(18,5)` unchanged.
fn decimal_from_json(v: &serde_json::Value) -> Option<rust_decimal::Decimal> {
    match v {
        serde_json::Value::String(s) => s.parse().ok(),
        serde_json::Value::Number(n) => n.to_string().parse().ok(),
        _ => None,
    }
}

/// A DataFusion timestamp rendered into JSON, back as an instant.
fn json_instant(v: &serde_json::Value) -> Option<OffsetDateTime> {
    let s = v.as_str()?;
    OffsetDateTime::parse(s, &time::format_description::well_known::Rfc3339)
        .ok()
        .or_else(|| {
            // DataFusion renders a timestamp without a zone; it is UTC.
            let fmt = time::macros::format_description!(
                "[year]-[month]-[day]T[hour]:[minute]:[second][optional [.[subsecond]]]"
            );
            time::PrimitiveDateTime::parse(s, &fmt)
                .ok()
                .map(time::PrimitiveDateTime::assume_utc)
        })
}

/// A UTC instant as the `TimestampMicrosecond` literal the storage schema binds
/// A UTC instant as the `TimestampMicrosecond` literal the storage schema binds
/// its interval bounds as (`col::FROM` / `col::TO`).
pub(crate) fn ts_param(t: OffsetDateTime) -> datafusion::scalar::ScalarValue {
    datafusion::scalar::ScalarValue::TimestampMicrosecond(
        Some((t.unix_timestamp_nanos() / 1_000) as i64),
        Some("UTC".into()),
    )
}

/// `"true"` / `"false"` for a boolean header value.
fn bool_str(b: bool) -> &'static str {
    if b { "true" } else { "false" }
}

/// Serialise meterstore's own `RecordBatch`es to an Arrow IPC stream.
///
/// The schema is passed explicitly so a zero-row result still yields a valid,
/// self-describing stream (schema message + no batches) rather than empty bytes.
/// meterstore's Arrow is the workspace Arrow (one unified 58.x), so its batches
/// write through edmd's `StreamWriter` without a copy.
fn batches_to_arrow_ipc(
    schema: &arrow::datatypes::SchemaRef,
    batches: &[arrow::record_batch::RecordBatch],
) -> anyhow::Result<Vec<u8>> {
    use arrow::ipc::writer::StreamWriter;
    let mut buf = Vec::new();
    let mut writer = StreamWriter::try_new(&mut buf, schema)?;
    for batch in batches {
        writer.write(batch)?;
    }
    writer.finish()?;
    Ok(buf)
}

/// `GET /api/v1/archive/timeseries/{malo_id}?from=RFC3339&to=RFC3339&limit=N`
///
/// Raw time-series export from the Iceberg cold tier.
/// Returns up to `limit` archived reads in chronological order.
#[utoipa::path(
    get,
    path = "/api/v1/archive/timeseries/{malo_id}",
    tag = "archive",
    params(("malo_id" = String, Path, description = "11-digit Marktlokations-ID"), ArchiveOlapParams),
    responses(
        (status = 200, description = "OK", body = serde_json::Value),
        (status = 401, description = "No or unverifiable token", body = mako_service::ApiError),
        (status = 403, description = "Cedar refused the action", body = mako_service::ApiError),
        (status = 500, description = "Internal error, with an `error_id` the log carries", body = mako_service::ApiError),
    )
)]
pub(crate) async fn get_archive_timeseries(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    State(state): State<HandlerState>,
    Path(malo_id): Path<String>,
    Query(params): Query<ArchiveOlapParams>,
) -> impl IntoResponse {
    let resource_tenant = state.tenant.as_str();
    if let Err(e) = enforcer.check(&claims.principal(), "read-archive-olap", resource_tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }

    let (from, to) = match read_window(params.from.as_deref(), params.to.as_deref()) {
        Ok(w) => w,
        Err(refusal) => return refusal.into_response(),
    };
    let query = match parse_malo(&malo_id).and_then(|m| open_series(state.repo.store(), m)) {
        Ok(q) => q,
        Err(refusal) => return refusal.into_response(),
    };

    let query = match query.column_eq(
        TENANT_COL,
        datafusion::scalar::ScalarValue::Utf8(Some(state.tenant.clone())),
    ) {
        Ok(q) => q,
        Err(e) => {
            return ApiError::internal(
                anyhow::Error::from(e).context("series read could not be scoped to the tenant"),
            )
            .into_response();
        }
    };
    let (Ok(start), Ok(end)) = (as_timestamp(from), as_timestamp(to)) else {
        return ApiError::bad_request("range outside the metering calendar").into_response();
    };
    match query.range(start, end).collect().await {
        Ok(Some(series)) if !series.intervals.is_empty() => {
            let rows: Vec<serde_json::Value> = series
                .intervals
                .iter()
                .map(|i| {
                    serde_json::json!({
                        "dtm_from": i.from().to_string(),
                        "dtm_to": i.to().to_string(),
                        "quantity_kwh": i.value().to_string(),
                        "quality": i.quality().as_str(),
                        "obis_code": i.obis().map(|o| o.to_string()),
                    })
                })
                .collect();
            Json(serde_json::json!({ "malo_id": malo_id, "rows": rows })).into_response()
        }
        Ok(_) => ApiError::NotFound.into_response(),
        Err(e) => ApiError::internal(anyhow::Error::from(e).context(format!(
            "archive timeseries query failed (malo_id {malo_id})"
        )))
        .into_response(),
    }
}

// ── Analytical SQL endpoint ─────────────────────────────────────────────────────
//
// Runs read-only SQL across both tiers in meterstore's DataFusion session over
// the version-resolved relation (`store.resolved_table()`). Results come back as
// JSON rows (default) or an Arrow IPC stream (`format: "arrow_ipc"`), and carry
// the tier provenance meterstore computed the answer against.
//
// The catalog binds the tenant below the projection. The billing session
// isolates the interval table from register and ESA data.
//
// The value column is `value` and the interval start is `from` (a reserved word,
// so quote it). Example:
//   POST /api/v1/query/sql
//   {"sql": "SELECT malo_id, SUM(\"value\") AS total_kwh
//            FROM meter_reads
//            WHERE \"from\" >= '2026-01-01' AND \"from\" < '2026-02-01'
//            GROUP BY malo_id ORDER BY total_kwh DESC LIMIT 10"}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SqlQueryRequest {
    sql: String,
    /// Maximum rows to return; 10 000 is the default and the ceiling.
    #[serde(default = "default_sql_limit")]
    limit: usize,
    /// Output format: "json" (default) or "arrow_ipc".
    #[serde(default)]
    format: SqlOutputFormat,
}

pub(crate) fn default_sql_limit() -> usize {
    10_000
}

#[derive(serde::Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SqlOutputFormat {
    #[default]
    Json,
    ArrowIpc,
}

#[utoipa::path(
    post,
    path = "/api/v1/query/sql",
    tag = "archive",
    request_body(content = serde_json::Value, description = "A `SqlQueryRequest`"),
    responses(
        (status = 200, description = "OK", body = serde_json::Value),
        (status = 400, description = "Malformed request", body = mako_service::ApiError),
        (status = 401, description = "No or unverifiable token", body = mako_service::ApiError),
        (status = 403, description = "Cedar refused the action", body = mako_service::ApiError),
        (status = 422, description = "Refused on its content; `sql_timeout` when the statement ran too long", body = mako_service::ApiError),
        (status = 500, description = "Internal error, with an `error_id` the log carries", body = mako_service::ApiError),
        (status = 503, description = "`store_busy`: repeat the request", body = mako_service::ApiError),
    )
)]
pub(crate) async fn post_sql_query(
    claims: Claims,
    Extension(enforcer): Extension<Arc<CedarEnforcer>>,
    State(state): State<HandlerState>,
    Json(req): Json<SqlQueryRequest>,
) -> impl IntoResponse {
    let resource_tenant = state.tenant.as_str();
    // Caller-supplied SQL runs against the archive tier, so it is gated by the
    // archive capability, not the generic hot-tier read action.
    if let Err(e) = enforcer.check(&claims.principal(), "read-archive-olap", resource_tenant) {
        return ApiError::forbidden(e.to_string()).into_response();
    }

    // Reject obviously dangerous SQL (allow only SELECT/WITH/SHOW).
    let sql_upper = req.sql.trim().to_uppercase();
    if !sql_upper.starts_with("SELECT")
        && !sql_upper.starts_with("WITH")
        && !sql_upper.starts_with("SHOW")
        && !sql_upper.starts_with("DESCRIBE")
    {
        return ApiError::bad_request("Only SELECT/WITH/SHOW/DESCRIBE queries are allowed")
            .into_response();
    }

    // Three relations are out of bounds for caller-supplied SQL.
    //
    // Explain the refusal before DataFusion reports an unknown relation.
    let store = state.repo.store();
    let typ2 = state.typ2_repo.store();
    let forbidden = [
        (
            store.raw_table(),
            "the raw versioned relation double-counts corrections",
        ),
        (
            typ2.raw_table(),
            "ESA Typ-2 values are non-authoritative and unreachable from a billing query",
        ),
        (
            typ2.resolved_table(),
            "ESA Typ-2 values are non-authoritative and unreachable from a billing query",
        ),
    ];
    if let Some((relation, why)) = forbidden
        .iter()
        .find(|(name, _)| sql_upper.contains(&name.to_uppercase()))
    {
        return ApiError::forbidden(format!(
            "query references `{relation}`: {why}; query `{}` instead",
            store.resolved_table()
        ))
        .into_response();
    }

    let limit = req.limit.min(default_sql_limit());
    let answer = tokio::time::timeout(SQL_TIMEOUT, async {
        // A statement that does not plan is the caller's; one that fails while
        // it runs is not, and its text can name the warehouse.
        let (plan, rows) = store.stream(&req.sql).await.map_err(|e| {
            if e.is_retryable() {
                store_busy(e)
            } else {
                ApiError::bad_request(e.to_string())
            }
        })?;
        let (batches, truncated) = first_rows(rows, limit).await.map_err(|e| {
            let e = meterstore::Error::from(e);
            if e.is_retryable() {
                store_busy(e)
            } else {
                ApiError::internal(anyhow::Error::from(e).context("SQL execution failed"))
            }
        })?;
        sql_answer(&plan, &batches, truncated, req.format)
    })
    .await;
    match answer {
        Ok(Ok(response)) => response,
        Ok(Err(e)) => e.into_response(),
        Err(_) => ApiError::unprocessable(format!(
            "the statement ran longer than {} s; narrow its period",
            SQL_TIMEOUT.as_secs()
        ))
        .with_code("sql_timeout")
        .into_response(),
    }
}

/// How long one caller-supplied statement may plan and run.
const SQL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

fn store_busy(e: meterstore::Error) -> ApiError {
    tracing::warn!(error = %e, "caller-supplied SQL met a busy store");
    ApiError::unavailable("the meter store is busy; repeat the request").with_code("store_busy")
}

/// The first `limit` rows of `rows`, and whether there were more. Reading stops
/// there: a statement without a `LIMIT` must not load the archive into memory.
async fn first_rows<E>(
    rows: impl futures::Stream<Item = Result<arrow::record_batch::RecordBatch, E>>,
    limit: usize,
) -> Result<(Vec<arrow::record_batch::RecordBatch>, bool), E> {
    use futures::TryStreamExt as _;
    let mut rows = std::pin::pin!(rows);
    let mut batches = Vec::new();
    let mut left = limit;
    while let Some(batch) = rows.try_next().await? {
        if batch.num_rows() > left {
            batches.push(batch.slice(0, left));
            return Ok((batches, true));
        }
        left -= batch.num_rows();
        batches.push(batch);
    }
    Ok((batches, false))
}

/// The statement's rows as JSON, or as the Arrow IPC stream an analytical
/// client asks for, whose binary body leaves the provenance to headers.
fn sql_answer(
    plan: &meterstore::QueryDescription,
    batches: &[arrow::record_batch::RecordBatch],
    truncated: bool,
    format: SqlOutputFormat,
) -> ApiResult<axum::response::Response> {
    if format == SqlOutputFormat::ArrowIpc {
        let bytes = batches_to_arrow_ipc(&plan.schema(), batches)
            .map_err(|e| ApiError::internal(e.context("SQL result Arrow IPC")))?;
        return Ok((
            [
                ("content-type", "application/vnd.apache.arrow.stream"),
                ("x-meterstore-spans-tiers", bool_str(plan.spans_tiers())),
                (
                    "x-meterstore-touched-hot-tier",
                    bool_str(plan.touched_hot_tier()),
                ),
                ("x-edmd-truncated", bool_str(truncated)),
            ],
            bytes,
        )
            .into_response());
    }
    let rows =
        rows_to_json(batches).map_err(|e| ApiError::internal(e.context("SQL result JSON")))?;
    Ok(Json(serde_json::json!({
        "row_count": rows.len(),
        "truncated": truncated,
        "spans_tiers": plan.spans_tiers(),
        "touched_hot_tier": plan.touched_hot_tier(),
        "rows": rows,
    }))
    .into_response())
}

/// Each row as a JSON object, a decimal as its exact text: a JSON number reads
/// back as a float and loses digits of a settlement figure.
fn rows_to_json(
    batches: &[arrow::record_batch::RecordBatch],
) -> anyhow::Result<Vec<serde_json::Value>> {
    use arrow::datatypes::{DataType, Field, Schema};
    use arrow::record_batch::RecordBatch;
    let mut writer = arrow::json::ArrayWriter::new(Vec::new());
    for batch in batches.iter().filter(|b| b.num_rows() > 0) {
        let mut fields = Vec::with_capacity(batch.num_columns());
        let mut columns = Vec::with_capacity(batch.num_columns());
        for (field, column) in batch.schema().fields().iter().zip(batch.columns()) {
            if field.data_type().is_decimal() {
                columns.push(arrow::compute::cast(column, &DataType::Utf8)?);
                fields.push(Field::new(
                    field.name(),
                    DataType::Utf8,
                    field.is_nullable(),
                ));
            } else {
                columns.push(column.clone());
                fields.push(field.as_ref().clone());
            }
        }
        writer.write(&RecordBatch::try_new(
            Arc::new(Schema::new(fields)),
            columns,
        )?)?;
    }
    writer.finish()?;
    Ok(serde_json::from_slice(&writer.into_inner())?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use arrow::array::{Decimal128Array, StringArray};
    use arrow::datatypes::{DataType, Field, Schema};
    use arrow::record_batch::RecordBatch;

    fn batch() -> RecordBatch {
        RecordBatch::try_new(
            Arc::new(Schema::new(vec![
                Field::new("malo_id", DataType::Utf8, false),
                Field::new("value", DataType::Decimal128(18, 6), false),
            ])),
            vec![
                Arc::new(StringArray::from(vec!["51238696012"; 3])),
                Arc::new(
                    Decimal128Array::from(vec![123_456_789_012_345_678_i128; 3])
                        .with_precision_and_scale(18, 6)
                        .unwrap(),
                ),
            ],
        )
        .unwrap()
    }

    /// The stream never ends, so reading past the cap hangs the test.
    #[tokio::test]
    async fn a_statement_without_a_limit_is_read_only_up_to_the_cap() {
        let endless = futures::stream::repeat_with(|| Ok::<_, std::convert::Infallible>(batch()));
        let (batches, truncated) =
            tokio::time::timeout(std::time::Duration::from_secs(5), first_rows(endless, 7))
                .await
                .expect("reading stops at the cap")
                .unwrap();
        assert_eq!(batches.iter().map(RecordBatch::num_rows).sum::<usize>(), 7);
        assert!(truncated);
    }

    #[tokio::test]
    async fn a_result_that_fits_is_whole() {
        let two = futures::stream::iter([Ok::<_, std::convert::Infallible>(batch()), Ok(batch())]);
        let (batches, truncated) = first_rows(two, 6).await.unwrap();
        assert_eq!(batches.iter().map(RecordBatch::num_rows).sum::<usize>(), 6);
        assert!(!truncated);
    }

    #[test]
    fn a_decimal_reaches_json_digit_for_digit() {
        let rows = rows_to_json(&[batch()]).unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0]["value"], "123456789012.345678");
        assert_eq!(rows[0]["malo_id"], "51238696012");
        assert!(rows_to_json(&[]).unwrap().is_empty());
    }
}
