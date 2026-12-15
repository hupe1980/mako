//! The read-model tools and prompts of processd's MCP server.
//!
//! A second tool router and prompt router on
//! [`crate::mcp_server::ProcessdMcpHandler`], so the one `/mcp` door serves
//! them under the same authentication and the same per-tool Cedar actions as
//! every other processd tool.
//!
//! ## Tools (8)
//!
//! | Tool | Description |
//! |---|---|
//! | `get_process`             | Read a process projection by UUID |
//! | `list_open_processes`     | Open processes by Frist, a keyset page at a time |
//! | `count_open_processes`    | How many are open, and how many Fristen end today |
//! | `list_overdue_processes`  | Processes past their business Antwortfrist |
//! | `get_kpi_report`          | Per-PID KPIs for a calendar month |
//! | `get_parity_report`       | § 7a Abs. 5 EnWG affiliate vs third-party parity |
//! | `get_process_stp_rate`    | Completions over processes that ended |
//! | `list_processes_by_family`| Drill into one family (gpke/wim/geli-gas/…) |
//!
//! Every tool goes through [`crate::obs::pg::PgProcessProjectionRepository`] where one
//! exists, so this surface and the REST one cannot answer differently.

// ── Timestamps on the wire ────────────────────────────────────────────────────

/// Render an instant as RFC 3339, the way every consumer expects to read one.
///
/// `time::OffsetDateTime`'s **derived** `Serialize` produces a nine-element
/// array — `[2027,15,8,0,0,0,0,0,0]` is year 2027, ordinal day 15, 08:00:00 UTC.
/// That is `time`'s internal component order, it is documented nowhere a
/// consumer would look, and dropping one into a `json!` silently ships it.
///
/// It reached the MCP surface here, which is the worst place for it: these tools
/// are read by operators and by agents reasoning about regulatory deadlines. An
/// agent asked whether a Frist has passed was being handed an undocumented
/// integer array and expected to do arithmetic on it.
///
/// A formatting failure yields `null` rather than a fabricated instant. A
/// timestamp a consumer cannot read must not look like one it can.
fn rfc3339(t: time::OffsetDateTime) -> Option<String> {
    use time::format_description::well_known::Rfc3339;
    t.format(&Rfc3339).ok()
}

/// [`rfc3339`] for an optional instant.
fn rfc3339_opt(t: Option<time::OffsetDateTime>) -> Option<String> {
    t.and_then(rfc3339)
}

/// Open processes past their business Antwortfrist, as `list_overdue_processes`
/// returns them.
#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
pub struct OverdueProcesses {
    /// Most urgent first.
    pub overdue: Vec<ProcessRow>,
    /// How many rows `overdue` holds.
    pub count: usize,
    /// At least `limit` were waiting: `count` is a floor, not the total.
    pub saturated: bool,
    /// The most rows one call returns.
    pub limit: i64,
}

/// What `get_kpi_report` returns for one PID and calendar month.
#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
pub struct KpiReportView {
    /// BDEW Prüfidentifikator.
    pub pid: u32,
    /// First day of the month, `YYYY-MM-DD`.
    #[schemars(extend("format" = "date"))]
    pub period_from: String,
    /// Last day of the month, `YYYY-MM-DD`.
    #[schemars(extend("format" = "date"))]
    pub period_to: String,
    /// Processes started in the month.
    pub total_initiated: u64,
    pub total_completed: u64,
    pub total_rejected: u64,
    pub total_failed: u64,
    pub total_cancelled: u64,
    /// The GPKE / GeLi Gas Lieferantenwechsel reporting its own Antwortfrist
    /// lapse — not an APERAK delivery window.
    pub antwortfrist_abgelaufen: u64,
    /// Processes past their business Antwortfrist (`deadline_at`) without
    /// closing, or closed after it.
    pub frist_breached: u64,
    /// The denominator of `frist_compliance_rate`: a small one means the
    /// month is mostly unmeasured, which a rate near 1.0 hides.
    pub with_published_frist: u64,
    /// `1 − frist_breached / with_published_frist`; `None` when nothing in
    /// the month carries a published Frist — never 0.
    pub frist_compliance_rate: Option<f64>,
    /// Mean hours from start to end; `None` when nothing has closed.
    pub avg_cycle_time_hours: Option<f64>,
    /// 95th-percentile hours from start to end; `None` when nothing has closed.
    pub p95_cycle_time_hours: Option<f64>,
    /// How the processes that ended in the month were handled, by their most
    /// human actor — counts always, shares only from 20 ended processes, and
    /// the definition the figure is read by.
    pub eingriff: crate::obs::domain::EingriffReport,
    pub note: &'static str,
}

const KPI_NOTE: &str = "frist_breached is the business Antwortfrist measured against \
deadline_at; antwortfrist_abgelaufen counts processes the GPKE / GeLi Gas supplier-change \
workflow reported as past its Antwortfrist. Neither measures an APERAK delivery window. Null \
rates mean nothing measurable in the bucket, not perfect performance.";

impl From<crate::obs::domain::KpiReport> for KpiReportView {
    fn from(r: crate::obs::domain::KpiReport) -> Self {
        Self {
            pid: r.pid,
            period_from: r.period_from.to_string(),
            period_to: r.period_to.to_string(),
            total_initiated: r.total_initiated,
            total_completed: r.total_completed,
            total_rejected: r.total_rejected,
            total_failed: r.total_failed,
            total_cancelled: r.total_cancelled,
            antwortfrist_abgelaufen: r.total_antwortfrist_abgelaufen,
            frist_breached: r.total_frist_breached,
            with_published_frist: r.total_with_frist,
            frist_compliance_rate: r.frist_compliance_rate,
            avg_cycle_time_hours: r.avg_cycle_time_hours,
            p95_cycle_time_hours: r.p95_cycle_time_hours,
            eingriff: r.eingriff,
            note: KPI_NOTE,
        }
    }
}

/// What `get_process_stp_rate` returns: processes started in the window,
/// by how they ended.
#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
pub struct ProcessStpRate {
    /// The window, in days back from now.
    pub days: i32,
    pub total_started: i64,
    /// `completed + rejected + failed + cancelled` — the denominator.
    pub ended: i64,
    pub completed: i64,
    pub rejected: i64,
    pub failed: i64,
    pub cancelled: i64,
    /// Initiated or running.
    pub in_flight: i64,
    /// A lapsed Antwortfrist the workflow reported: not an ending, the
    /// answer can still arrive.
    pub antwortfrist_abgelaufen: i64,
    /// Past their business Antwortfrist without closing, or closed after it.
    pub frist_breached: i64,
    /// `completed / ended`, rounded to four places; `None` when nothing
    /// ended in the window — no rate, not a zero one.
    pub stp_rate: Option<f64>,
    pub note: &'static str,
}

const PROCESS_STP_NOTE: &str = "stp_rate = completed / (completed + rejected + failed + cancelled). \
antwortfrist_abgelaufen is a lapsed Antwortfrist the supplier-change workflow reported and is \
not an ending — the answer can still arrive. No regulatory STP target exists.";

/// One open process with its Frist.
#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
pub struct ProcessRow {
    pub process_id: String,
    /// BDEW Prüfidentifikator.
    pub pid: u32,
    pub family: String,
    pub state: String,
    pub malo_id: Option<String>,
    /// The counterparty's MP-ID.
    pub partner_mp_id: Option<String>,
    /// RFC 3339 in UTC.
    #[schemars(extend("format" = "date-time"))]
    pub started_at: Option<String>,
    /// When the Antwortfrist ended, RFC 3339 in UTC.
    #[schemars(extend("format" = "date-time"))]
    pub deadline_at: Option<String>,
    /// The Festlegung the deadline came from.
    pub deadline_source: Option<String>,
    /// Recipient-specific responsibility for the business answer.
    pub answer_context: crate::obs::domain::AnswerContext,
    pub market_reference: Option<mako_service::market_reference::MarketReference>,
    /// When the recorded business answer occurred, RFC 3339.
    #[schemars(extend("format" = "date-time"))]
    pub answered_at: Option<String>,
}

use rmcp::{
    ErrorData as McpError, handler::server::wrapper::Parameters, model::*, prompt, prompt_router,
    schemars, tool, tool_router,
};
use schemars::JsonSchema;
use serde::Deserialize;

use crate::mcp_server::ProcessdMcpHandler;

// ── Tool parameters ───────────────────────────────────────────────────────────

impl From<&crate::obs::domain::ProcessProjection> for ProcessRow {
    fn from(p: &crate::obs::domain::ProcessProjection) -> Self {
        Self {
            process_id: p.process_id.to_string(),
            pid: p.pid,
            family: p.family.clone(),
            state: p.state.as_str().to_owned(),
            malo_id: p.malo_id.clone(),
            partner_mp_id: p.partner_mp_id.clone(),
            started_at: rfc3339(p.started_at),
            deadline_at: rfc3339_opt(p.deadline_at),
            deadline_source: p.deadline_source.clone(),
            answer_context: p.answer_context,
            market_reference: p.market_reference.clone(),
            answered_at: rfc3339_opt(p.answered_at),
        }
    }
}

/// One page of open processes, as `list_open_processes` returns it.
#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
pub struct OpenProcesses {
    /// The earliest Frist first; those without one last.
    pub prozesse: Vec<ProcessRow>,
    /// Pass as `nach` for the next page; absent on the last.
    pub weiter: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ListOpenProcessesParams {
    /// Prüfidentifikatoren to keep (any when empty).
    #[serde(default)]
    pub pids: Vec<u32>,
    /// MaLo-IDs to keep, at most 200 (any when empty). `pids` or `malos`
    /// names at least one.
    #[serde(default)]
    pub malos: Vec<String>,
    /// The `weiter` of the previous page.
    pub nach: Option<String>,
    /// Rows per page, 1–200 (default 50).
    pub limit: Option<u32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct CountOpenProcessesParams {
    /// Prüfidentifikatoren to keep (any when empty).
    #[serde(default)]
    pub pids: Vec<u32>,
    /// MaLo-IDs to keep, at most 200 (any when empty). `pids` or `malos`
    /// names at least one.
    #[serde(default)]
    pub malos: Vec<String>,
}

/// What `count_open_processes` counts — over the whole filter, not a page.
#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
pub struct OpenProcessCount {
    /// Open processes the filter keeps.
    pub offen: i64,
    /// Of those, the ones whose Frist ends from now to the end of the
    /// Europe/Berlin day; a Frist already past is `list_overdue_processes`'.
    pub heute_faellig: i64,
    /// The earliest of those Fristen, RFC 3339 in UTC.
    #[schemars(extend("format" = "date-time"))]
    pub heute_frueheste: Option<String>,
}

/// The filter `list_open_processes` and `count_open_processes` share: one
/// of the two lists named, `malos` capped.
fn check_open_filter(pids: &[u32], malos: &[String]) -> Result<(), McpError> {
    if pids
        .iter()
        .any(|pid| super::domain::database_pid(*pid).is_err())
    {
        return Err(McpError::invalid_params(
            "PID exceeds the supported integer range",
            None,
        ));
    }
    if pids.is_empty() && malos.is_empty() {
        return Err(McpError::invalid_params("name pids, malos or both", None));
    }
    if malos.len() > 200 {
        return Err(McpError::invalid_params(
            "malos holds at most 200 MaLo-IDs",
            None,
        ));
    }
    Ok(())
}

/// `weiter` is the last row's Frist (empty for none) and id: opaque to a
/// caller, which only hands it back.
fn encode_cursor(c: &crate::obs::repository::OpenCursor) -> String {
    format!(
        "{}~{}",
        c.frist.and_then(rfc3339).unwrap_or_default(),
        c.process_id
    )
}

fn decode_cursor(s: &str) -> Option<crate::obs::repository::OpenCursor> {
    use time::format_description::well_known::Rfc3339;
    let (frist, id) = s.split_once('~')?;
    let frist = if frist.is_empty() {
        None
    } else {
        Some(time::OffsetDateTime::parse(frist, &Rfc3339).ok()?)
    };
    Some(crate::obs::repository::OpenCursor {
        frist,
        process_id: id.parse().ok()?,
    })
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct GetProcessParams {
    /// UUID of the process projection.
    pub process_id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct GetKpiReportParams {
    /// Prüfidentifikator (e.g. 55001 for GPKE Lieferbeginn).
    pub pid: u32,
    /// Billing month in `YYYY-MM` format (default: current month).
    pub period: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct GetParityReportParams {
    /// Rolling window in days (default: 90).
    pub days: Option<u32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct GetProcessStpRateParams {
    /// Rolling window in days (default: 30).
    pub days: Option<u32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListByFamilyParams {
    /// Exact original BGM document number.
    pub document: Option<String>,
    /// Original transaction within the given document.
    pub transaction: Option<String>,
    pub answer_context: Option<crate::obs::domain::AnswerContext>,
    /// Process family — one of the families the projection writes.
    #[schemars(schema_with = "family_schema")]
    pub family: String,
    /// Optional state filter — one of the process states.
    #[schemars(schema_with = "state_schema")]
    pub state: Option<String>,
    /// Maximum results (default: 50, max: 500).
    pub limit: Option<u32>,
}

/// The `family` enum, generated from [`crate::obs::project::FAMILIES`] — the list
/// `derive_family` is swept against — so the schema an agent filters by names
/// every family the projection writes and nothing else.
fn family_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
    schemars::json_schema!({
        "type": "string",
        "enum": crate::obs::project::FAMILIES,
        "description": "Process family — one of the families the projection writes.",
    })
}

/// The `state` enum, generated from [`ProcessState::ALL`] in its wire
/// spelling, so the documented values and the accepted ones are one list.
///
/// [`ProcessState::ALL`]: crate::obs::domain::ProcessState::ALL
fn state_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
    use crate::obs::domain::ProcessState;
    let states: Vec<serde_json::Value> = ProcessState::ALL
        .into_iter()
        .map(|st| serde_json::Value::from(st.as_str()))
        .chain(std::iter::once(serde_json::Value::Null))
        .collect();
    schemars::json_schema!({
        "type": ["string", "null"],
        "enum": states,
        "description": "Optional state filter — one of the process states.",
    })
}

// ── MCP tools ─────────────────────────────────────────────────────────────────

#[tool_router(router = obs_tool_router, vis = "pub(crate)")]
impl ProcessdMcpHandler {
    /// Read a process projection by UUID.
    ///
    /// The full read-model entry: PID, family, state, counterparty, timestamps,
    /// the business Antwortfrist and the Festlegung it came from, and the
    /// Antwortcode the counterparty answered with, worded within its list.
    #[tool(
        description = "Read a process projection by UUID. `antwort_code` is the Antwortcode the \
                       counterparty's answer carried and `antwort_codeliste` the tree or \
                       Codeliste it named; `bedeutung` is the BDEW's wording of that code in \
                       that list, absent when the list is unknown. Quote `bedeutung`; never \
                       translate a code yourself. `erc_code` is the APERAK error code, not the \
                       answer's.",
        meta = mako_service::mcp::read_meta(),
        annotations(read_only_hint = true, open_world_hint = false),
        output_schema = rmcp::handler::server::tool::schema_for_output::<ProcessProjectionView>()
    )]
    async fn get_process(
        &self,
        Parameters(p): Parameters<GetProcessParams>,
    ) -> Result<CallToolResult, McpError> {
        let process_id: uuid::Uuid = p
            .process_id
            .parse()
            .map_err(|_| McpError::invalid_params("process_id is not a valid UUID", None))?;

        let repo = crate::obs::pg::PgProcessProjectionRepository::new(self.state.pool.clone());
        let found = repo
            .get(process_id, &self.state.tenant)
            .await
            .map_err(|e| McpError::internal_error(e.to_string(), None))?;

        match found {
            Some(r) => Ok(CallToolResult::structured(
                serde_json::to_value(ProcessProjectionView::from(&r))
                    .map_err(|e| McpError::internal_error(e.to_string(), None))?,
            )),
            None => Ok(CallToolResult::error(vec![ContentBlock::text(format!(
                "process_not_found: No process projection for id '{}'.",
                p.process_id
            ))])),
        }
    }

    /// Processes past their **business Antwortfrist**.
    ///
    /// A process in `state = antwortfrist_abgelaufen` is still listed: that state is the
    /// Lieferantenwechsel's own report that this same Antwortfrist lapsed, it
    /// is not terminal, and the answer is still owed.
    ///
    /// Processes with **no published Frist carry no deadline** and are therefore
    /// absent: unknown, never measured against an instant nobody can cite.
    ///
    /// Every row carries `deadline_source`, the Fundstelle the instant came
    /// from, so a caller can name the Festlegung rather than assert a number.
    #[tool(
        description = "Processes past their business Antwortfrist, most urgent first. Each row \
                       carries deadline_source, the Festlegung the deadline came from. \
                       `saturated` means at least the cap was waiting, never that the cap was \
                       all there was.",
        meta = mako_service::mcp::read_meta(),
        annotations(read_only_hint = true, open_world_hint = false),
        output_schema = rmcp::handler::server::tool::schema_for_output::<OverdueProcesses>()
    )]
    async fn list_overdue_processes(&self) -> Result<CallToolResult, McpError> {
        use crate::obs::repository::ProcessProjectionRepository as _;

        let repo = crate::obs::pg::PgProcessProjectionRepository::new(self.state.pool.clone());
        let rows = repo
            .overdue_processes(time::OffsetDateTime::now_utc(), &self.state.tenant)
            .await
            .map_err(|e| McpError::internal_error(e.to_string(), None))?;

        let saturated =
            i64::try_from(rows.len()).unwrap_or(i64::MAX) >= crate::obs::pg::OVERDUE_LIMIT;
        let overdue: Vec<ProcessRow> = rows.iter().map(ProcessRow::from).collect();

        Ok(CallToolResult::structured(
            serde_json::to_value(OverdueProcesses {
                count: overdue.len(),
                overdue,
                saturated,
                limit: crate::obs::pg::OVERDUE_LIMIT,
            })
            .map_err(|e| McpError::internal_error(e.to_string(), None))?,
        ))
    }

    /// Open processes with one of `pids`, the earliest Frist first — the
    /// worklist read. A keyset page: `weiter` hands back where it ended, so a
    /// page costs one index range however many processes are open.
    #[tool(
        description = "Open processes with one of the given PIDs and/or on one of the given MaLos \
                       (up to 200), the earliest business Frist \
                       first and those without one last, a page at a time (`nach` = the previous \
                       page's `weiter`). Each row carries deadline_source.",
        meta = mako_service::mcp::read_meta(),
        annotations(read_only_hint = true, open_world_hint = false),
        output_schema = rmcp::handler::server::tool::schema_for_output::<OpenProcesses>()
    )]
    async fn list_open_processes(
        &self,
        Parameters(p): Parameters<ListOpenProcessesParams>,
    ) -> Result<CallToolResult, McpError> {
        use crate::obs::repository::ProcessProjectionRepository as _;

        check_open_filter(&p.pids, &p.malos)?;
        let after = match p.nach.as_deref() {
            Some(c) => Some(
                decode_cursor(c)
                    .ok_or_else(|| McpError::invalid_params("nach is not a weiter", None))?,
            ),
            None => None,
        };
        let limit = i64::from(p.limit.unwrap_or(50).clamp(1, 200));
        let repo = crate::obs::pg::PgProcessProjectionRepository::new(self.state.pool.clone());
        let mut rows = repo
            .open_processes(
                &self.state.tenant,
                &p.pids,
                &p.malos,
                after.as_ref(),
                limit + 1,
            )
            .await
            .map_err(|e| McpError::internal_error(e.to_string(), None))?;
        let mehr = rows.len() > usize::try_from(limit).unwrap_or(usize::MAX);
        rows.truncate(usize::try_from(limit).unwrap_or(usize::MAX));
        let weiter = if mehr {
            rows.last().map(|l| {
                encode_cursor(&crate::obs::repository::OpenCursor {
                    frist: l.deadline_at,
                    process_id: l.process_id,
                })
            })
        } else {
            None
        };
        Ok(CallToolResult::structured(
            serde_json::to_value(OpenProcesses {
                prozesse: rows.iter().map(ProcessRow::from).collect(),
                weiter,
            })
            .map_err(|e| McpError::internal_error(e.to_string(), None))?,
        ))
    }

    /// How many open processes `list_open_processes` would page through, and
    /// how many of their Fristen end before the Berlin day does — one
    /// aggregate, so the Desk's Lage never counts a page.
    #[tool(
        description = "Counts the open processes with one of the given PIDs and/or on one of \
                       the given MaLos (up to 200): `offen` in total, `heute_faellig` whose Frist \
                       ends between now and the end of the Europe/Berlin day, and the earliest \
                       of those. Overdue ones are list_overdue_processes'.",
        meta = mako_service::mcp::read_meta(),
        annotations(read_only_hint = true, open_world_hint = false),
        output_schema = rmcp::handler::server::tool::schema_for_output::<OpenProcessCount>()
    )]
    async fn count_open_processes(
        &self,
        Parameters(p): Parameters<CountOpenProcessesParams>,
    ) -> Result<CallToolResult, McpError> {
        use crate::obs::repository::ProcessProjectionRepository as _;

        check_open_filter(&p.pids, &p.malos)?;
        let now = time::OffsetDateTime::now_utc();
        let ende = mako_fristen::berlin_midnight(
            mako_fristen::berlin_date(now)
                .next_day()
                .ok_or_else(|| McpError::internal_error("no day after today", None))?,
        );
        let repo = crate::obs::pg::PgProcessProjectionRepository::new(self.state.pool.clone());
        let n = repo
            .count_open_processes(&self.state.tenant, &p.pids, &p.malos, now, ende)
            .await
            .map_err(|e| McpError::internal_error(e.to_string(), None))?;
        Ok(CallToolResult::structured(
            serde_json::to_value(OpenProcessCount {
                offen: n.offen,
                heute_faellig: n.faellig,
                heute_frueheste: n.frueheste.and_then(rfc3339),
            })
            .map_err(|e| McpError::internal_error(e.to_string(), None))?,
        ))
    }

    /// Process KPIs for a Prüfidentifikator and calendar month.
    ///
    /// `frist_breached` counts processes that passed their *business*
    /// Antwortfrist, measured by the projection against `deadline_at`. `antwortfrist_abgelaufen`
    /// counts processes whose current state is `antwortfrist_abgelaufen`: the
    /// `de.mako.engine.antwortfrist.abgelaufen` event that `gpke-supplier-change` and
    /// `geli-gas-supplier-change` emit when *their* Antwortfrist lapses
    /// unanswered. Neither number measures an APERAK or CONTRL delivery
    /// window — no such lapse reaches the read model.
    ///
    /// `pid` — BDEW Prüfidentifikator (e.g. 55001 for the GPKE Lieferbeginn).
    /// `period` — `YYYY-MM` (default: current month).
    #[tool(
        description = "Process KPIs for a PID and calendar month (YYYY-MM). frist_breached is \
                       the business Antwortfrist measured against deadline_at; antwortfrist_abgelaufen \
                       counts the supplier-change workflows' own Antwortfrist-lapse reports. \
                       Neither measures an APERAK delivery window. Rates are null when the \
                       bucket contains nothing measurable — never 0.",
        meta = mako_service::mcp::read_meta(),
        annotations(read_only_hint = true, open_world_hint = false),
        output_schema = rmcp::handler::server::tool::schema_for_output::<KpiReportView>()
    )]
    async fn get_kpi_report(
        &self,
        Parameters(p): Parameters<GetKpiReportParams>,
    ) -> Result<CallToolResult, McpError> {
        use crate::obs::repository::ProcessProjectionRepository as _;

        let (from, to) = month_bounds(p.period.as_deref())?;
        let repo = crate::obs::pg::PgProcessProjectionRepository::new(self.state.pool.clone());
        // The repository owns the query, so this tool and `GET /obs/kpis`
        // cannot drift. An inline copy that bounds the period with
        // `started_at <= <last day at 00:00>` silently drops every process
        // started on the last day of the month.
        match repo.kpi_report(p.pid, from, to, &self.state.tenant).await {
            Ok(report) => serde_json::to_value(KpiReportView::from(report))
                .map(CallToolResult::structured)
                .map_err(|e| McpError::internal_error(e.to_string(), None)),
            Err(crate::obs::error::ObsError::NoKpiData { .. }) => {
                Ok(CallToolResult::error(vec![ContentBlock::text(format!(
                    "no_data: no process with PID {} started between {from} and {to}.",
                    p.pid
                ))]))
            }
            Err(e) => Err(McpError::internal_error(e.to_string(), None)),
        }
    }

    /// § 7a Abs. 5 EnWG Gleichbehandlung parity report.
    ///
    /// Compares how the operator's network arm treated Lieferanten inside its
    /// own vertically integrated undertaking against third-party Lieferanten,
    /// over the processes the network arm actually answers.
    ///
    /// **`gap_pp` is `affiliate − third_party`.** Positive means the affiliate
    /// fared better, which is the concern. The convention is
    /// `ParityComparison`'s, shared with the REST report and the CloudEvent.
    ///
    /// **No BNetzA threshold exists** for this figure — what counts as a gap
    /// worth explaining is the operator's judgement, configured in
    /// `[obs] parity_threshold_pp`.
    #[tool(
        description = "§ 7a Abs. 5 EnWG parity: affiliate vs third-party Lieferanten completion \
                       rates over the processes the network arm answers. gap_pp = affiliate − \
                       third_party in percentage points; positive means the affiliate fared \
                       better. Null when either group is below the minimum sample — an \
                       unstatable gap, not a zero one. No regulatory threshold exists.",
        meta = mako_service::mcp::read_meta(),
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn get_parity_report(
        &self,
        Parameters(p): Parameters<GetParityReportParams>,
    ) -> Result<CallToolResult, McpError> {
        use crate::obs::domain::{PARITY_MIN_SAMPLE, ParityComparison, ParityGroup};
        use sqlx::Row;

        let days = i32::try_from(p.days.unwrap_or(90)).unwrap_or(90);
        let rows = sqlx::query(
            r"SELECT initiator_is_affiliate,
                     COUNT(*) AS total,
                     COUNT(*) FILTER (WHERE state = 'completed') AS completed,
                     COUNT(*) FILTER (WHERE state = 'rejected')  AS rejected,
                     COUNT(*) FILTER (
                         WHERE deadline_at IS NOT NULL
                           AND deadline_at < COALESCE(completed_at, now())
                     ) AS frist_breached
              FROM process_projections
              WHERE tenant = $1
                AND pid = ANY($3::bigint[])
                AND started_at >= now() - make_interval(days => $2::int)
              GROUP BY initiator_is_affiliate",
        )
        .bind(&self.state.tenant)
        .bind(days)
        .bind(crate::obs::worker::parity_pids())
        .fetch_all(&self.state.pool)
        .await
        .map_err(|e| McpError::internal_error(e.to_string(), None))?;

        let (mut affiliate, mut third_party) = (ParityGroup::default(), ParityGroup::default());
        for row in &rows {
            let g = ParityGroup {
                total: row.try_get("total").unwrap_or(0),
                completed: row.try_get("completed").unwrap_or(0),
                rejected: row.try_get("rejected").unwrap_or(0),
                frist_breached: row.try_get("frist_breached").unwrap_or(0),
            };
            if row
                .try_get::<bool, _>("initiator_is_affiliate")
                .unwrap_or(false)
            {
                affiliate = g;
            } else {
                third_party = g;
            }
        }
        let c = ParityComparison::new(affiliate, third_party);

        ContentBlock::json(serde_json::json!({
            "days": days,
            "affiliate": c.affiliate,
            "third_party": c.third_party,
            "gap_pp": c.gap_pp,
            "favours": c.favours(),
            "min_sample": PARITY_MIN_SAMPLE,
            "gap_convention": "affiliate − third_party, percentage points. Positive means the \
                               affiliate fared better.",
            "note": "gap_pp is null when either group has fewer than min_sample processes — the \
                     gap is unstatable, not zero. No BNetzA publication sets a numeric parity \
                     limit; the operator's escalation threshold is [obs] parity_threshold_pp. \
                     Basis: § 7a Abs. 5 EnWG Gleichbehandlungsbericht, filed by 31 March for the \
                     preceding calendar year.",
        }))
        .map(|b| CallToolResult::success(vec![b]))
        .map_err(|e| McpError::internal_error(e.message, None))
    }

    /// Rolling STP (Straight-Through Processing) rate across all families.
    ///
    /// The denominator is processes that **ended** — completed, rejected, cancelled or
    /// failed. An `antwortfrist_abgelaufen` is not an ending: the Antwortfrist lapsed and
    /// the answer can still arrive, so counting it as a terminal failure
    /// understates the rate for as long as the process stays open.
    #[tool(
        description = "Rolling STP rate over processes that ended in the last N days. \
                       Denominator is completed + rejected + failed + cancelled; in-flight and \
                       antwortfrist_abgelaufen processes are reported separately because neither has \
                       ended. Null when nothing ended in the window. No regulatory target \
                       exists — compare against your own operating goal.",
        meta = mako_service::mcp::read_meta(),
        annotations(read_only_hint = true, open_world_hint = false),
        output_schema = rmcp::handler::server::tool::schema_for_output::<ProcessStpRate>()
    )]
    async fn get_process_stp_rate(
        &self,
        Parameters(p): Parameters<GetProcessStpRateParams>,
    ) -> Result<CallToolResult, McpError> {
        use sqlx::Row;
        let days = i32::try_from(p.days.unwrap_or(30)).unwrap_or(30);
        let row = sqlx::query(
            r"SELECT
                COUNT(*) AS total,
                COUNT(*) FILTER (WHERE state = 'completed')      AS completed,
                COUNT(*) FILTER (WHERE state = 'rejected')       AS rejected,
                COUNT(*) FILTER (WHERE state = 'failed')         AS failed,
                COUNT(*) FILTER (WHERE state = 'cancelled') AS cancelled,
                COUNT(*) FILTER (WHERE state = 'antwortfrist_abgelaufen') AS antwortfrist_abgelaufen,
                COUNT(*) FILTER (WHERE state IN ('initiated','running')) AS in_flight,
                COUNT(*) FILTER (
                    WHERE deadline_at IS NOT NULL
                      AND deadline_at < COALESCE(completed_at, now())
                ) AS frist_breached
              FROM process_projections
              WHERE tenant = $1
                AND started_at >= now() - make_interval(days => $2::int)",
        )
        .bind(&self.state.tenant)
        .bind(days)
        .fetch_one(&self.state.pool)
        .await
        .map_err(|e| McpError::internal_error(e.to_string(), None))?;

        let n = |name: &str| -> i64 { row.try_get(name).unwrap_or(0) };
        let (completed, rejected, failed) = (n("completed"), n("rejected"), n("failed"));
        let cancelled = n("cancelled");
        let ended = completed + rejected + failed + cancelled;
        #[expect(
            clippy::cast_precision_loss,
            reason = "a count or ratio reported as a float, never a money amount"
        )]
        // Null, not 0.0: a window in which nothing ended has no rate, and a zero
        // reads as "everything failed".
        let stp_rate =
            (ended > 0).then(|| ((completed as f64 / ended as f64) * 10_000.0).round() / 10_000.0);

        serde_json::to_value(ProcessStpRate {
            days,
            total_started: n("total"),
            ended,
            completed,
            rejected,
            failed,
            cancelled,
            in_flight: n("in_flight"),
            antwortfrist_abgelaufen: n("antwortfrist_abgelaufen"),
            frist_breached: n("frist_breached"),
            stp_rate,
            note: PROCESS_STP_NOTE,
        })
        .map(CallToolResult::structured)
        .map_err(|e| McpError::internal_error(e.to_string(), None))
    }

    #[tool(
        description = "List one family, newest first. Filter by state, answer_context, original document and transaction. A transaction requires its document.",
        meta = mako_service::mcp::read_meta(),
        annotations(read_only_hint = true, open_world_hint = false),
        output_schema = rmcp::handler::server::tool::schema_for_output::<FamilyProcesses>()
    )]
    async fn list_processes_by_family(
        &self,
        Parameters(p): Parameters<ListByFamilyParams>,
    ) -> Result<CallToolResult, McpError> {
        use crate::obs::domain::{ObsQuery, ProcessState};
        use crate::obs::repository::ProcessProjectionRepository as _;

        // An unknown state is refused rather than ignored: dropping the filter
        // returns every row, which reads as "the filter matched everything".
        let state = match p.state.as_deref() {
            None => None,
            Some(s) => Some(ProcessState::from_str_exact(s).ok_or_else(|| {
                McpError::invalid_params(
                    format!(
                        "unknown state `{s}` — one of {:?}",
                        ProcessState::ALL.map(ProcessState::as_str)
                    ),
                    None,
                )
            })?),
        };

        // An unknown family is refused for the same reason: it matches no row,
        // and an empty list reads as "nothing in this family".
        if !crate::obs::project::FAMILIES.contains(&p.family.as_str()) {
            return Err(McpError::invalid_params(
                format!(
                    "unknown family `{}` — one of {:?}",
                    p.family,
                    crate::obs::project::FAMILIES
                ),
                None,
            ));
        }

        let limit = p.limit.unwrap_or(50).clamp(1, 500);
        let repo = crate::obs::pg::PgProcessProjectionRepository::new(self.state.pool.clone());
        let query = ObsQuery {
            state,
            family: Some(p.family.clone()),
            tenant: Some(self.state.tenant.clone()),
            document: p.document,
            transaction: p.transaction,
            answer_context: p.answer_context,
            limit: limit + 1,
            ..ObsQuery::default()
        };
        query
            .validate()
            .map_err(|e| McpError::invalid_params(e.to_string(), None))?;
        let rows = repo
            .query(&query)
            .await
            .map_err(|e| McpError::internal_error(e.to_string(), None))?;
        let processes: Vec<_> = rows
            .iter()
            .take(limit as usize)
            .map(ProcessProjectionView::from)
            .collect();
        serde_json::to_value(FamilyProcesses {
            family: p.family,
            state_filter: p.state,
            count: processes.len(),
            saturated: rows.len() > processes.len(),
            limit,
            processes,
        })
        .map(CallToolResult::structured)
        .map_err(|e| McpError::internal_error(e.to_string(), None))
    }
}

/// A bounded search for original market transactions.
#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
pub struct FamilyProcesses {
    pub family: String,
    pub state_filter: Option<String>,
    pub count: usize,
    /// Another matching row exists beyond the limit.
    pub saturated: bool,
    pub limit: u32,
    pub processes: Vec<ProcessProjectionView>,
}

/// One projection, as every tool on this surface renders it.
///
/// One type so a field added to the read-model reaches all of them, and so
/// two tools cannot disagree about what `state` is called.
#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
pub struct ProcessProjectionView {
    pub process_id: String,
    /// BDEW Prüfidentifikator.
    pub pid: u32,
    pub family: String,
    pub workflow_name: String,
    pub state: String,
    pub malo_id: Option<String>,
    /// The counterparty's MP-ID.
    pub partner_mp_id: Option<String>,
    pub mdm_role: Option<String>,
    /// When the business Antwortfrist ends, RFC 3339 in UTC.
    #[schemars(extend("format" = "date-time"))]
    pub deadline_at: Option<String>,
    /// The Festlegung the deadline came from.
    pub deadline_source: Option<String>,
    /// Recipient-specific responsibility for the business answer.
    pub answer_context: crate::obs::domain::AnswerContext,
    pub market_reference: Option<mako_service::market_reference::MarketReference>,
    /// When the recorded business answer occurred, RFC 3339.
    #[schemars(extend("format" = "date-time"))]
    pub answered_at: Option<String>,
    pub deadline_risk: String,
    /// RFC 3339 in UTC.
    #[schemars(extend("format" = "date-time"))]
    pub started_at: Option<String>,
    /// RFC 3339 in UTC.
    #[schemars(extend("format" = "date-time"))]
    pub last_event_at: Option<String>,
    /// The APERAK error code, set only when an APERAK refused a message.
    pub erc_code: Option<String>,
    /// The Antwortcode the counterparty's business answer carried
    /// (`STS+E01` on a UTILMD, `AJT` on an ORDRSP).
    pub antwort_code: Option<String>,
    /// The tree or Codeliste that answer named for its code.
    pub antwort_codeliste: Option<String>,
    /// The BDEW's wording of `antwort_code` within `antwort_codeliste`;
    /// absent when the answer named no list or the list does not publish the
    /// code. Quote it — a code means something only within its tree.
    pub bedeutung: Option<String>,
    pub initiator_is_affiliate: bool,
}

impl From<&crate::obs::domain::ProcessProjection> for ProcessProjectionView {
    fn from(p: &crate::obs::domain::ProcessProjection) -> Self {
        Self {
            process_id: p.process_id.to_string(),
            pid: p.pid,
            family: p.family.clone(),
            workflow_name: p.workflow_name.clone(),
            state: p.state.as_str().to_owned(),
            malo_id: p.malo_id.clone(),
            partner_mp_id: p.partner_mp_id.clone(),
            mdm_role: p.mdm_role.clone(),
            deadline_at: rfc3339_opt(p.deadline_at),
            deadline_source: p.deadline_source.clone(),
            answer_context: p.answer_context,
            market_reference: p.market_reference.clone(),
            answered_at: rfc3339_opt(p.answered_at),
            deadline_risk: p.deadline_risk.as_str().to_owned(),
            started_at: rfc3339(p.started_at),
            last_event_at: rfc3339(p.last_event_at),
            erc_code: p.erc_code.clone(),
            antwort_code: p.antwort_code.clone(),
            antwort_codeliste: p.antwort_codeliste.clone(),
            bedeutung: p.bedeutung().map(str::to_owned),
            initiator_is_affiliate: p.initiator_is_affiliate,
        }
    }
}

/// First and last day of a `YYYY-MM` period, or of the current month.
fn month_bounds(period: Option<&str>) -> Result<(time::Date, time::Date), McpError> {
    use time::{Date, Month};

    let today = mako_fristen::heute();
    let (year, month_u8) = match period {
        Some(p) => {
            let (y, m) = p
                .split_once('-')
                .ok_or_else(|| McpError::invalid_params("period must be YYYY-MM", None))?;
            (
                y.parse::<i32>()
                    .map_err(|_| McpError::invalid_params("invalid year in period", None))?,
                m.parse::<u8>()
                    .map_err(|_| McpError::invalid_params("invalid month in period", None))?,
            )
        }
        None => (today.year(), today.month() as u8),
    };

    let month = Month::try_from(month_u8)
        .map_err(|_| McpError::invalid_params("month out of range 1–12", None))?;
    let from = Date::from_calendar_date(year, month, 1)
        .map_err(|_| McpError::invalid_params("invalid date", None))?;
    // The last day of the month, as a *date*: bounding by a timestamp at
    // midnight would drop every process started on it.
    let next_month = if month_u8 == 12 {
        Date::from_calendar_date(year + 1, Month::January, 1)
    } else {
        Date::from_calendar_date(
            year,
            Month::try_from(month_u8 + 1).unwrap_or(Month::December),
            1,
        )
    }
    .map_err(|_| McpError::invalid_params("invalid date", None))?;
    let to = next_month.previous_day().unwrap_or(from);
    Ok((from, to))
}

#[prompt_router(router = "obs_prompt_router", vis = "pub(crate)")]
impl ProcessdMcpHandler {
    #[prompt(
        name = "audit-kpi",
        description = "Step-by-step: read a PID's KPIs for a reporting period"
    )]
    async fn audit_kpi_prompt(&self) -> Vec<PromptMessage> {
        vec![
            PromptMessage::new_text(
                Role::User,
                "How do I generate BNetzA KPI data for regulatory reporting?",
            ),
            PromptMessage::new_text(Role::Assistant, audit_kpi_prompt_text()),
        ]
    }

    #[prompt(
        name = "investigate-aperak-violation",
        description = "Step-by-step: investigate an APERAK deadline violation"
    )]
    async fn investigate_aperak_violation_prompt(&self) -> Vec<PromptMessage> {
        vec![
            PromptMessage::new_text(
                Role::User,
                "A process shows an APERAK deadline violation. How do I investigate?",
            ),
            PromptMessage::new_text(Role::Assistant, aperak_prompt_text()),
        ]
    }
}

/// The APERAK windows as `mako_fristen` computes them, read back off the
/// `aperak_*` functions for a fixed arrival so the sentence cannot state a
/// window the engine does not apply.
struct AperakWindows {
    /// Minutes for a Strom UTILMD or ORDERS.
    strom_minutes: i64,
    /// Berlin hour on the Sunday after a Saturday arrival.
    strom_saturday_hour: u8,
    /// Berlin hour on the next Werktag for every other Strom message.
    strom_allgemein_hour: u8,
    /// Berlin hour on the next Werktag for a Gas Folgeprozess.
    gas_folge_hour: u8,
    /// Werktage for a Gas Initialprozess, to the end of the last.
    gas_initial_werktage: u32,
}

impl AperakWindows {
    fn from_mako_fristen() -> Self {
        use mako_fristen::HolidayCalendar;
        // Monday 2025-01-06 09:00 Berlin, and Saturday 2025-01-04 11:00 Berlin:
        // no holiday near either, so the arithmetic is the rule alone.
        let monday = time::macros::datetime!(2025-01-06 08:00 UTC);
        let saturday = time::macros::datetime!(2025-01-04 10:00 UTC);
        let berlin_hour = |due: time::OffsetDateTime| -> u8 {
            let day = mako_fristen::berlin_date(due);
            (0..24u8)
                .find(|h| {
                    mako_fristen::berlin_at(
                        day,
                        time::Time::from_hms(*h, 0, 0).unwrap_or(time::Time::MIDNIGHT),
                    ) == due
                })
                .unwrap_or(24)
        };
        let initial = mako_fristen::aperak_gas_initialprozess_due_at(monday);
        let start = mako_fristen::berlin_date(monday);
        let gas_initial_werktage = (1..=10u32)
            .find(|n| {
                mako_fristen::end_of_day_berlin(mako_fristen::add_werktage(
                    start,
                    *n,
                    HolidayCalendar::BdewMaKo,
                )) == initial
            })
            .unwrap_or(0);
        Self {
            strom_minutes: (mako_fristen::aperak_strom_due_at(monday) - monday).whole_minutes(),
            strom_saturday_hour: berlin_hour(mako_fristen::aperak_strom_due_at(saturday)),
            strom_allgemein_hour: berlin_hour(mako_fristen::aperak_strom_allgemein_due_at(monday)),
            gas_folge_hour: berlin_hour(mako_fristen::aperak_gas_folgeprozess_due_at(monday)),
            gas_initial_werktage,
        }
    }
}

/// The APERAK Frist in one sentence, rendered from [`AperakWindows`].
fn aperak_frist_sentence() -> String {
    let w = AperakWindows::from_mako_fristen();
    format!(
        "Strom UTILMD/ORDERS {} min after arrival (a Saturday arrival: Sunday {}:00), \
         every other Strom message the next Werktag {}:00; Gas the next Werktag {}:00 \
         for a Folgeprozess, the end of the {}. Werktag for an Initialprozess \
         (APERAK AHB 1.1 Kap. 2.3.1 / Kap. 2.4.1)",
        w.strom_minutes,
        w.strom_saturday_hour,
        w.strom_allgemein_hour,
        w.gas_folge_hour,
        w.gas_initial_werktage
    )
}

/// Representative Antwortfristen — GPKE Anmeldung, Gas Anmeldung, the four
/// WiM Strom PIDs — rendered from `mako_fristen::antwort`.
fn antwort_examples() -> String {
    [55_001, 44_001, 55_039, 55_042, 55_051, 55_168]
        .into_iter()
        .filter_map(mako_fristen::antwort::antwort_obligation)
        .map(|o| format!("{} {} → {}", o.trigger_pid, o.name, o.frist.beschreibung()))
        .collect::<Vec<_>>()
        .join("; ")
}

/// The `audit-kpi` prompt's answer.
fn audit_kpi_prompt_text() -> String {
    String::from(
        "1. Use `get_kpi_report` with a PID and a `YYYY-MM` period.\n\
         2. Read `total_initiated`, `total_completed`, `total_rejected`, `total_failed`, `total_cancelled`, \
         `antwortfrist_abgelaufen`, `frist_breached`, `frist_compliance_rate` and \
         `avg_cycle_time_hours`. `frist_breached` is the business Antwortfrist measured \
         against `deadline_at`; `antwortfrist_abgelaufen` counts the GPKE / GeLi Gas supplier-change \
         workflows' own Antwortfrist-lapse reports. Neither is an APERAK delivery window — \
         never report either as one.\n\
         3. No BNetzA threshold exists for these rates. Any target is the operator's own; \
         say whose it is.\n\
         4. Drill into breaches with `list_overdue_processes` for individual cases.",
    )
}

/// The `investigate-aperak-violation` prompt's answer.
fn aperak_prompt_text() -> String {
    format!(
        "1. Use `get_process` with the process_id to see the full projection.\n\
         2. The APERAK Frist: {}.\n\
         3. The read model does not measure it: no APERAK or CONTRL delivery-window lapse reaches \
         this read model, and `state = antwortfrist_abgelaufen` is a lapsed Antwortfrist. A missed \
         APERAK Frist is root-caused from makod's delivery-window alert and outbox.",
        aperak_frist_sentence()
    )
}

/// The read-model part of the server instructions an MCP client reads on
/// `initialize`; `crate::mcp_server` appends it to processd's own.
pub(crate) fn instructions() -> String {
    format!(
        "# Process read model\n\
             \n\
             CQRS read model over every `de.mako.engine.*` event. Antwortfrist monitoring and \
             process KPIs.\n\
             \n\
             ## Two deadline clocks, never one number\n\
             - **APERAK Frist** — the technical acknowledgement: {aperak}. The read model does not \
             measure it: no delivery-window lapse reaches this read model.\n\
             - **Antwortfrist** — the business answer, per inbound PID: {antwort}. Stored as \
             `deadline_at`, with `deadline_source` naming the Festlegung. `state = \
             antwortfrist_abgelaufen` is the GPKE / GeLi Gas Lieferantenwechsel reporting that this \
             window lapsed unanswered.\n\
             \n\
             They differ by orders of magnitude and fail for different reasons. Never report \
             one under the other's name.\n\
             \n\
             ## Tools (6)\n\
             - `get_process` — full projection by UUID\n\
             - `list_overdue_processes` — past their Antwortfrist, most urgent first\n\
             - `get_kpi_report(pid, period)` — per-PID KPIs for a `YYYY-MM` month\n\
             - `get_parity_report(days)` — § 7a Abs. 5 EnWG affiliate vs third-party; \
             `gap_pp` is affiliate − third_party, positive means the affiliate fared better\n\
             - `get_process_stp_rate(days)` — completions over processes that ended\n\
             - `list_processes_by_family(family, state, document, transaction, answer_context, limit)`\n\
             \n\
             ## Prompts (2)\n\
             - `audit-kpi` — read a period's KPIs without confusing the two clocks\n\
             - `investigate-aperak-violation` — root-cause a missed APERAK Frist\n\
             \n\
             ## Reading the answers honestly\n\
             - A **null** rate means nothing measurable in the bucket. It is not 0 and not \
             perfect performance.\n\
             - A missing `deadline_at` can indicate an informational leg, unresolved responsibility, \
             missing receipt time, or a process with no quantified window. Read `answer_context`.\n\
             - `saturated: true` means at least the cap was waiting — never that the cap was \
             all there was.\n\
             - **No BNetzA threshold exists** for STP rate, parity gap or compliance rate. \
             Any target is the operator's own; say whose it is.\n\
             \n\
             ## Process states\n\
             `initiated` → `running` → `completed` | `rejected` | `cancelled` | `failed`; `antwortfrist_abgelaufen` \
             is not terminal — the answer can still arrive after the Antwortfrist lapsed.",
        aperak = aperak_frist_sentence(),
        antwort = antwort_examples(),
    )
}

#[cfg(test)]
mod instruction_tests {
    use super::*;

    /// The prompts the instructions list are the ones registered.
    #[test]
    fn the_listed_prompts_are_the_registered_ones() {
        let registered: std::collections::BTreeSet<String> =
            ProcessdMcpHandler::obs_prompt_router()
                .list_all()
                .into_iter()
                .map(|p| p.name.to_string())
                .collect();
        let text = instructions();
        let section = text
            .split("## Prompts")
            .nth(1)
            .and_then(|s| s.split("\n## ").next())
            .expect("a Prompts section");
        let listed: std::collections::BTreeSet<String> = section
            .lines()
            .filter_map(|l| l.trim().strip_prefix("- `"))
            .filter_map(|l| l.split('`').next())
            .map(str::to_owned)
            .collect();
        assert_eq!(listed, registered);
    }

    /// Every APERAK sentence the surface states is rendered from `mako_fristen`.
    #[test]
    fn the_aperak_sentences_follow_mako_fristen() {
        let sentence = aperak_frist_sentence();
        let w = AperakWindows::from_mako_fristen();
        assert_eq!(
            w.strom_minutes,
            mako_fristen::APERAK_STROM_UTILMD_ORDERS_MINUTES
        );
        assert_eq!(w.strom_saturday_hour, 12);
        assert_eq!(w.strom_allgemein_hour, 12);
        assert_eq!(w.gas_folge_hour, 12);
        assert_eq!(w.gas_initial_werktage, 3);
        assert!(sentence.contains(&format!("{} min", w.strom_minutes)));
        let prompt = aperak_prompt_text();
        for text in [instructions(), prompt] {
            assert!(
                text.contains(&sentence),
                "the APERAK sentence is the rendered one"
            );
            // The superseded edition, spelled so it is not itself a citation.
            let superseded = concat!("APERAK AHB 1", ".0");
            for wrong in ["weekday", "Mo–Fr", superseded, "3 Werktage, 12"] {
                assert!(!text.contains(wrong), "`{wrong}` in: {text}");
            }
        }
    }

    /// The audit prompt states no unsourced target and no mislabelled §.
    #[test]
    fn the_audit_prompt_carries_no_unsourced_target() {
        let text = audit_kpi_prompt_text();
        assert!(!text.contains("BNetzA targets"), "{text}");
        assert!(!text.contains("Qualitätsbericht"), "{text}");
    }
}

#[cfg(test)]
mod schema_tests {
    use super::*;
    use crate::obs::domain::ProcessState;

    /// `get_process` states the counterparty's code, the list it named and
    /// the wording read in that list — and no wording without the list.
    #[test]
    fn get_process_states_the_answer_and_its_wording() {
        use crate::obs::domain::{DeadlineRisk, ProcessProjection};
        let projection = |codeliste: Option<&str>| ProcessProjection {
            process_id: uuid::Uuid::nil(),
            pid: 55_003,
            family: "gpke".into(),
            workflow_name: "gpke-lf-anmeldung".into(),
            state: ProcessState::Completed,
            malo_id: None,
            partner_mp_id: None,
            mdm_role: None,
            answer_context: crate::obs::domain::AnswerContext::Unresolved,
            market_reference: None,
            eingriff: None,
            deadline_at: None,
            deadline_source: None,
            deadline_risk: DeadlineRisk::Unknown,
            started_at: time::OffsetDateTime::UNIX_EPOCH,
            last_event_at: time::OffsetDateTime::UNIX_EPOCH,
            erc_code: None,
            answered_at: Some(time::OffsetDateTime::UNIX_EPOCH),
            antwort_code: Some("A02".into()),
            antwort_codeliste: codeliste.map(str::to_owned),
            initiator_is_affiliate: false,
            tenant: "t".into(),
        };
        let worded = serde_json::to_value(ProcessProjectionView::from(&projection(Some("E_0622"))))
            .expect("serialises");
        assert_eq!(worded["antwort_code"], "A02");
        assert_eq!(worded["antwort_codeliste"], "E_0622");
        assert_eq!(
            worded["bedeutung"].as_str(),
            mako_pruefung::codes::lookup("E_0622", "A02").map(|c| c.bedeutung)
        );
        assert_eq!(worded["erc_code"], serde_json::Value::Null);

        let bare = serde_json::to_value(ProcessProjectionView::from(&projection(None)))
            .expect("serialises");
        assert_eq!(bare["antwort_code"], "A02");
        assert_eq!(bare["bedeutung"], serde_json::Value::Null);

        let schema = serde_json::to_value(schemars::schema_for!(ProcessProjectionView))
            .expect("schema serialises");
        for field in ["antwort_code", "antwort_codeliste", "bedeutung", "erc_code"] {
            assert!(
                schema["properties"].get(field).is_some(),
                "`{field}` in the schema"
            );
        }
    }

    fn params_schema() -> serde_json::Value {
        serde_json::to_value(schemars::schema_for!(ListByFamilyParams)).expect("schema serialises")
    }

    fn enum_of(schema: &serde_json::Value, field: &str) -> Vec<serde_json::Value> {
        schema["properties"][field]["enum"]
            .as_array()
            .unwrap_or_else(|| panic!("`{field}` carries an enum: {schema:#}"))
            .clone()
    }

    /// Every projected state is available as a filter under its wire spelling.
    #[test]
    fn the_state_filter_lists_exactly_the_process_states() {
        let listed: Vec<String> = enum_of(&params_schema(), "state")
            .into_iter()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect();
        let states: Vec<String> = ProcessState::ALL.map(|s| s.as_str().to_owned()).to_vec();
        assert_eq!(listed, states);
    }

    /// The documented families are exactly the ones the projection writes.
    #[test]
    fn the_family_parameter_lists_exactly_the_derived_families() {
        let listed: Vec<String> = enum_of(&params_schema(), "family")
            .into_iter()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect();
        assert_eq!(
            listed,
            crate::obs::project::FAMILIES.map(str::to_owned).to_vec()
        );
        for f in ["emob", "redispatch"] {
            assert!(listed.iter().any(|l| l == f), "{f} is a family");
        }
    }
}
