//! The Sperr-/Entsperrauftrag tools and prompts of processd's MCP server
//! (NB role) — a third tool router and prompt router on
//! [`crate::mcp_server::ProcessdMcpHandler`].
//!
//! **Read-only by construction**, like every MCP surface on this platform: a
//! model drives it, so the mutating decision stays with an operator on the REST
//! API. Answering an order is `PUT /api/v1/sperr-orders/{id}/answer`.
//!
//! ## Tools (4)
//!
//! | Tool | Description |
//! |---|---|
//! | `list_sperr_orders`   | The queue — what is due first on top; filter by next step, status, MaLo or "due today" |
//! | `get_sperr_order`     | One order, with its ORDERS provenance and IFTSTA state |
//! | `get_sperr_stats`     | Counters, including outstanding and stuck IFTSTA |
//! | `list_due_orders`     | Pending the orders the field team may carry out now |
//!
//! ## Prompts (2)
//!
//! | Prompt | Description |
//! |---|---|
//! | `execute-sperrung` | Recording a field execution and tracking its report to makod |
//! | `iftsta-sweep`     | Finding and clearing outstanding Auftragsstatus messages |
//!
//! ## Deadlines
//!
//! Three clocks, from BK6-24-174 GPKE Teil 2 Kap. 3.5.1.2 / 3.5.2.2:
//!
//! | Clock | Frist | Owner |
//! |---|---|---|
//! | ORDRSP 19116/19117 answering the order | spätester ÜT ist der 1. WT nach dem ÜT | this module (`antwort_faellig_at`), escalated by `makod` |
//! | The **physical act** | 6 WT nach dem frühestmöglichen Sperrtermin | this module (`ausfuehrung_faellig_am`) |
//! | IFTSTA 21039 | 1. WT nach dem Abschluss des Sperrauftrags | this module (`iftsta_faellig_am`) |
//!
//! The field team also works to the Lieferant's own `DTM+203 Ausführungsdatum`
//! or `DTM+469 frühestes Startdatum` — that is when the LF wanted the work done,
//! not when the Festlegung requires it, and both are reported separately.

use rmcp::{
    ErrorData as McpError, handler::server::wrapper::Parameters, model::*, prompt, prompt_router,
    schemars, tool, tool_router,
};
use schemars::JsonSchema;
use serde::Deserialize;

use crate::mcp_server::ProcessdMcpHandler;
use crate::sperr::model::OrderStatus;

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ListSperrParams {
    /// Filter by status: `pending`, `rejected`, `executed`, `failed`, `cancelled`.
    pub status: Option<String>,
    /// Only orders whose next step this is.
    pub schritt: Option<crate::sperr::model::Schritt>,
    /// Filter to one Marktlokation.
    pub malo_id: Option<String>,
    /// Only orders the field team may carry out now: confirmed, no Stornierung
    /// waiting, and the requested date (`DTM+203` or `DTM+469`) has arrived or
    /// the order names none.
    #[serde(default)]
    pub due: bool,
    /// Maximum results (default 50).
    pub limit: Option<i64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct GetSperrParams {
    /// UUID of the Sperrung order.
    pub id: String,
}

#[tool_router(router = sperr_tool_router, vis = "pub(crate)")]
impl ProcessdMcpHandler {
    #[tool(
        description = "List Sperr-/Entsperraufträge, the one whose next step is due first on top. `schritt` says what an order waits for (stornierung, antwort, ausfuehrung, bericht; null once it is over) and `schritt_faellig_at` until when. Filter by schritt, by status (pending/rejected/executed/failed/cancelled), by malo_id, and/or due=true for the orders the field team may carry out now. saturated=true: more orders match than were returned. A pending order of the Lieferant with beantwortet_at null still owes its answer by antwort_faellig_at; one with storno_eingegangen_at set and storno_beantwortet_at null is held back until the Stornierung is answered. ausfuehrung_faellig_am is the end of the 6-Werktage execution window.",
        meta = mako_service::mcp::read_meta(),
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn list_sperr_orders(
        &self,
        Parameters(p): Parameters<ListSperrParams>,
    ) -> Result<CallToolResult, McpError> {
        use crate::sperr::pg::list_orders_pg;
        let status = match p
            .status
            .as_deref()
            .map(str::parse::<OrderStatus>)
            .transpose()
        {
            Ok(s) => s,
            Err(e) => return Err(McpError::invalid_params(e, None)),
        };
        match list_orders_pg(
            &self.state.pool,
            &self.state.tenant,
            &crate::sperr::pg::Auswahl {
                status,
                schritt: p.schritt,
                malo_id: p.malo_id.as_deref(),
                external_ref: None,
                due: p.due,
            },
            p.limit.unwrap_or(50).clamp(1, 1000),
        )
        .await
        {
            Ok(seite) => ContentBlock::json(serde_json::json!({
                "count": seite.orders.len(),
                "orders": seite.orders,
                "saturated": seite.saturated,
            }))
            .map(|b| CallToolResult::success(vec![b]))
            .map_err(|e| McpError::internal_error(e.message, None)),
            Err(e) => Err(McpError::internal_error(e.to_string(), None)),
        }
    }

    #[tool(
        description = "Get a single Sperrung/Entsperrung order by UUID. Returns its answer and Stornierung (antwortcode, angenommen, storno_code and their Fristen), execution timestamps, iftsta_ref (makod process ID or local closure), iftsta_dispatched_at, and associated ORDERS process_id.",
        meta = mako_service::mcp::read_meta(),
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn get_sperr_order(
        &self,
        Parameters(p): Parameters<GetSperrParams>,
    ) -> Result<CallToolResult, McpError> {
        use crate::sperr::pg::fetch_order_pg;
        let Ok(id) = p.id.parse::<uuid::Uuid>() else {
            return Err(McpError::invalid_params("id must be a valid UUID", None));
        };
        match fetch_order_pg(&self.state.pool, id, &self.state.tenant).await {
            Ok(Some(order)) => ContentBlock::json(serde_json::to_value(order).unwrap_or_default())
                .map(|b| CallToolResult::success(vec![b]))
                .map_err(|e| McpError::internal_error(e.message, None)),
            Ok(None) => Err(McpError::invalid_params(
                format!("order {id} not found"),
                None,
            )),
            Err(e) => Err(McpError::internal_error(e.to_string(), None)),
        }
    }

    #[tool(
        description = "Aggregate counters: pending/rejected/executed/failed/cancelled; antwort_offen (the Lieferant waits for an answer), antwort_ueberfaellig (of those, past the 1st Werktag) and stornierung_offen (a Stornierung waits, the order is held back); overdue_pending (past the date the Lieferant asked for) and frist_ueberschritten (past the 6-Werktage window of GPKE Teil 2 Kap. 3.5.1.2 Nr. 1 — the regulatory one); iftsta_outstanding (terminal orders awaiting command acceptance by makod), iftsta_ueberfaellig (of those, past the 1-Werktag window after completion) and iftsta_stuck (its outbox command was dead-lettered, needs a human).",
        meta = mako_service::mcp::read_meta(),
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn get_sperr_stats(&self) -> Result<CallToolResult, McpError> {
        use crate::sperr::pg::stats_pg;
        match stats_pg(&self.state.pool, &self.state.tenant).await {
            Ok(s) => ContentBlock::json(serde_json::json!({
                "total":              s.total,
                "pending":            s.pending,
                "rejected":           s.rejected,
                "antwort_offen":        s.antwort_offen,
                "antwort_ueberfaellig": s.antwort_ueberfaellig,
                "stornierung_offen":    s.stornierung_offen,
                "executed":           s.executed,
                "failed":             s.failed,
                "cancelled":          s.cancelled,
                "overdue_pending":      s.overdue_pending,
                "frist_ueberschritten": s.frist_ueberschritten,
                "iftsta_outstanding":   s.iftsta_outstanding,
                "iftsta_ueberfaellig":  s.iftsta_ueberfaellig,
                "iftsta_stuck":         s.iftsta_stuck,
                "health": {
                    // Outstanding on its own is normal for a few seconds after an
                    // execution — the outbox is delivering. Stuck is not: the
                    // command was dead-lettered.
                    "iftsta_ok": s.iftsta_stuck == 0,
                    "note": if s.iftsta_stuck > 0 {
                        "Field reports are dead-lettered. Check each recorded process ID and the last error from makod."
                    } else if s.iftsta_outstanding > 0 {
                        "Field reports await makod."
                    } else {
                        "No field reports await makod."
                    },
                },
            }))
            .map(|b| CallToolResult::success(vec![b]))
            .map_err(|e| McpError::internal_error(e.message, None)),
            Err(e) => Err(McpError::internal_error(e.to_string(), None)),
        }
    }

    #[tool(
        description = "The field-dispatch list: orders that are confirmed to the Lieferant, have no Stornierung waiting, and whose day has come. `soll_am` is the Lieferant's DTM+203 Ausführungsdatum (a date they require, `soll_um` its hour) or DTM+469 frühestes Startdatum (execute at the next opportunity, not before); null for an Entsperrauftrag, which is due at once. `treffpunkt` is where the technician goes.",
        meta = mako_service::mcp::read_meta(),
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn list_due_orders(&self) -> Result<CallToolResult, McpError> {
        use sqlx::Row;
        let rows = sqlx::query(mako_service::sql::dynamic(format!(
            r"SELECT s.id::TEXT, s.malo_id, s.lf_mp_id, s.sparte, s.order_type, s.arbeitszeit,
                     COALESCE(s.ausfuehrung_am, s.fruehestens_am) AS soll_am,
                     s.ausfuehrung_um AS soll_um,
                     s.ausfuehrung_am IS NOT NULL                 AS ist_fixtermin,
                     (heute() - COALESCE(s.ausfuehrung_am, s.fruehestens_am))::INT AS tage_offen,
                     s.treffpunkt_strasse, s.treffpunkt_plz, s.treffpunkt_ort,
                     s.treffpunkt_hinweis, s.hinweis
              FROM sperr_orders s
              WHERE s.tenant = $1 AND s.status = 'pending' AND {due}
              ORDER BY soll_am ASC NULLS FIRST, s.created_at",
            due = crate::sperr::pg::DUE,
        )))
        .bind(&self.state.tenant)
        .fetch_all(&self.state.pool)
        .await
        .map_err(|e| McpError::internal_error(e.to_string(), None))?;

        let due: Vec<serde_json::Value> = rows
            .iter()
            .map(|r| {
                serde_json::json!({
                    "id":            r.try_get::<String, _>("id").unwrap_or_default(),
                    "malo_id":       r.try_get::<String, _>("malo_id").unwrap_or_default(),
                    "lf_mp_id":      r.try_get::<String, _>("lf_mp_id").unwrap_or_default(),
                    "sparte":        r.try_get::<String, _>("sparte").unwrap_or_default(),
                    "order_type":    r.try_get::<String, _>("order_type").unwrap_or_default(),
                    "arbeitszeit":   r.try_get::<Option<String>, _>("arbeitszeit").unwrap_or(None),
                    "soll_am":       r.try_get::<Option<time::Date>, _>("soll_am")
                        .unwrap_or(None).map(|d| d.to_string()),
                    "soll_um":       r.try_get::<Option<time::OffsetDateTime>, _>("soll_um")
                        .unwrap_or(None)
                        .and_then(|t| t.format(&time::format_description::well_known::Rfc3339).ok()),
                    "ist_fixtermin": r.try_get::<bool, _>("ist_fixtermin").unwrap_or(false),
                    "tage_offen":    r.try_get::<Option<i32>, _>("tage_offen").unwrap_or(None),
                    "treffpunkt": {
                        "strasse": r.try_get::<Option<String>, _>("treffpunkt_strasse").unwrap_or(None),
                        "plz":     r.try_get::<Option<String>, _>("treffpunkt_plz").unwrap_or(None),
                        "ort":     r.try_get::<Option<String>, _>("treffpunkt_ort").unwrap_or(None),
                        "hinweis": r.try_get::<Option<String>, _>("treffpunkt_hinweis").unwrap_or(None),
                    },
                    "hinweis":       r.try_get::<Option<String>, _>("hinweis").unwrap_or(None),
                })
            })
            .collect();

        ContentBlock::json(serde_json::json!({
            "count": due.len(),
            "due_orders": due,
            "note": "ist_fixtermin=true means the Lieferant named a specific date \
                     (DTM+203); a Gerichtsvollzieher may have set it. Otherwise the date \
                     is a DTM+469 earliest-start and the order runs at the next opportunity. An \
                     order without soll_am is an Entsperrauftrag, due at once.",
        }))
        .map(|b| CallToolResult::success(vec![b]))
        .map_err(|e| McpError::internal_error(e.message, None))
    }
}

#[prompt_router(router = "sperr_prompt_router", vis = "pub(crate)")]
impl ProcessdMcpHandler {
    #[prompt(
        name = "execute-sperrung",
        description = "Record a field execution and check that makod accepted its report"
    )]
    async fn execute_sperrung_prompt(&self) -> Vec<PromptMessage> {
        vec![
            PromptMessage::new_text(
                Role::User,
                "The field team carried out a Sperrung. How do I confirm it?",
            ),
            PromptMessage::new_text(
                Role::Assistant,
                "Find the order with `list_due_orders` and match its MaLo and Treffpunkt. An order that is missing there is unanswered (`antwort_offen`), held by a Stornierung, or not due. Record a completed visit at `PUT /api/v1/sperr-orders/{id}/execute` with its actual RFC 3339 time, the matching EBD code and any field note. Use `/fail` for an unsuccessful visit and supply the reason. A 204 closes an operator-created order locally. A 202 body identifies a queued report, another attempt or a conflict after withdrawal. `get_sperr_order` shows when makod accepts a queued report.",
            ),
        ]
    }

    #[prompt(
        name = "iftsta-sweep",
        description = "Find field reports awaiting delivery to makod"
    )]
    async fn iftsta_sweep_prompt(&self) -> Vec<PromptMessage> {
        vec![
            PromptMessage::new_text(
                Role::User,
                "Check whether makod accepted each terminal field report.",
            ),
            PromptMessage::new_text(
                Role::Assistant,
                "Use `get_sperr_stats` to count outstanding or dead-lettered field reports to makod. Read `iftsta_last_error` and the original process ID from `list_sperr_orders` or `get_sperr_order`. Check the addressed NB process and requeue the dead letter with its original idempotency key after resolving the cause.",
            ),
        ]
    }
}

/// The Sperrauftrag part of the server instructions an MCP client reads on
/// `initialize`; `crate::mcp_server` appends it to processd's own.
pub(crate) fn instructions() -> &'static str {
    "# Sperr-/Entsperrauftrag queue (NB role)\n\
             Read-only: creating, executing and cancelling orders are REST \
             operations, because each has a physical or market effect.\n\n\
             ## What this queue does\n\
             The Lieferant's order is answered first (`PUT /answer`): a confirmed one is field work, a refused one is closed. A Stornierung holds it back until answered (`PUT /cancellation-answer`). A market-linked field report is queued to makod. Its dispatch timestamp records command acceptance.\n\n\
             ## Tools (4)\n\
             - `list_sperr_orders(schritt, status, malo_id, due, limit)` — the queue\n\
             - `get_sperr_order(id)` — one order, with ORDERS provenance and IFTSTA state\n\
             - `get_sperr_stats` — counters incl. iftsta_outstanding / iftsta_stuck\n\
             - `list_due_orders` — confirmed orders whose day has come, with the Treffpunkt\n\n\
             ## Prompts (2)\n\
             - `execute-sperrung` — confirming an execution and its IFTSTA\n\
             - `iftsta-sweep` — finding and clearing unreported outcomes\n\n\
             ## Timing\n\
             GPKE Teil 2 Kap. 3.5: the NB answers with an **ORDRSP am 1. Werktag nach \
             dem Übertragungstag** (`antwort_faellig_at`) and executes within \
             **6 Werktagen nach dem frühestmöglichen Sperrtermin**, then reports \
             via IFTSTA **am 1. Werktag nach Abschluss**. The Sperrtermin itself \
             comes from the Lieferant's DTM+203 Ausführungsdatum (fixed) or \
             DTM+469 frühestes Startdatum (earliest). A Sperrauftrag allows at most two attempts. \
             An Entsperrauftrag remains open for further visits as necessary."
}
