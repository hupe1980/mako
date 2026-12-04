//! MCP (Model Context Protocol) server for `marktd`.
//!
//! Exposes master data reads to LLM tooling via the MCP Streamable HTTP
//! transport (spec 2025-11-25).  Mounted at `/mcp` on the existing HTTP port.
//!
//! ## Authentication
//!
//! Every request requires `Authorization: Bearer <token>` (OIDC JWT).
//! The principal is checked against Cedar policy action `use-mcp`.
//!
//! ## Read-only by construction
//!
//! `use-mcp` is one blanket gate over the whole MCP surface — it cannot tell a
//! read tool from a destructive one, so any principal allowed to use MCP at all
//! would be allowed to use every tool here. Every tool is therefore a read. A
//! shared read (`crate::reads`) also clears the Cedar action of its REST twin
//! (`tool_action`).
//! Nothing on this surface writes, and nothing dispatches a market message.
//! PRICAT (re-)dispatch is REST-only (`POST /api/v1/pricat/{nb_mp_id}/dispatch`,
//! Cedar `dispatch-pricat`, NB role): sending PRICAT 27003 to every LF
//! counterparty is not something an LLM tool call should reach through a
//! blanket gate.
//!
//! ## Tools
//!
//! | Tool | Description |
//! |---|---|
//! | `get_malo`                        | Read a MaLo record by 11-digit ID |
//! | `list_malo`                       | List MaLos with optional filters |
//! | `get_melo`                        | Read a MeLo record |
//! | `get_melo_standorteigenschaften`  | Read BO4E Standorteigenschaften for a MeLo |
//! | `list_partners`                   | List registered trading partners |
//! | `get_partner`                     | Read a single partner by MP-ID |
//! | `partner_namen`                   | Names of up to 200 partners by MP-ID, typed (`PartnerNamen`) |
//! | `get_preisblatt`                  | Read the current PreisblattNetznutzung for an NB |
//! | `get_versorgungsstatus`           | Read the current VersorgungsStatus for a MaLo |
//! | `get_versorgungsstatus_history`   | Supply-state change history, paged — shared read, typed (`VersorgungsStatusHistorie`) |
//! | `get_versorgung_at`               | Point-in-time VersorgungsStatus — shared read, typed (`VersorgungsStatusResponse`) |
//! | `get_lokationsbuendel`            | The Lokationsbündel on a Stichtag — shared read, typed (`Lokationsbuendel`) |
//! | `get_rollenzuordnung`          | Read active role assignments for a MaLo |
//! | `get_nb_contract`                 | Read the NB contract for a MaLo |
//! | `get_correlation`                 | Correlate process ID or ERP order ref |
//! | `list_pricat_versions`            | List available PRICAT versions for an NB |
//! | `get_nb_energiemix`               | Read §42 EnWG Energiemix for an NB |
//! | `list_referenzreihen`             | The Referenzreihen catalogue with each series' newest value |
//! | `get_referenzwert`                | One Referenzreihe value as known at `stand`, or `referenzwert_fehlt` |
//! | `get_technische_ressource`        | Read a TechnischeRessource (TR) record |
//! | `get_steuerbare_ressource`        | Read a SteuerbareRessource (SR) + §14a config |

use std::sync::Arc;

use axum::{
    Router,
    middleware::{self, Next},
};
use rmcp::{
    ErrorData as McpError, ServerHandler,
    handler::server::{
        router::{prompt::PromptRouter, tool::ToolRouter},
        wrapper::Parameters,
    },
    model::*,
    prompt, prompt_handler, prompt_router, schemars, tool, tool_handler, tool_router,
    transport::streamable_http_server::StreamableHttpServerConfig,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use tokio_util::sync::CancellationToken;

// ── Shared state ──────────────────────────────────────────────────────────────

/// State injected into each MCP session.
#[derive(Clone)]
pub struct MdmdMcpState {
    pub pool: PgPool,
    pub tenant: String,
    pub auth: mako_service::mcp_auth::McpAuth,
    /// The operator policy and posture the runner built at boot.
    pub policy: mako_service::policy::PolicyReport,
    /// The webhook endpoints and deliveries the two webhook tools read.
    pub subscriptions: mako_service::subscriptions::Subscriptions,
}

/// A page of the webhook endpoints.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct ListWebhookEndpointsParams {
    /// Rows per page, 1–200; 50 when absent.
    pub limit: Option<u32>,
    /// The `next_cursor` of the previous page.
    pub cursor: Option<String>,
}

/// A page of one endpoint's deliveries.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct ListWebhookDeliveriesParams {
    /// The endpoint's id.
    pub endpoint_id: String,
    /// `all` (default), `pending`, `delivered` or `failed`.
    pub status: Option<String>,
    /// Rows per page, 1–200; 50 when absent.
    pub limit: Option<u32>,
    /// The `next_cursor` of the previous page.
    pub cursor: Option<String>,
}

/// An `ApiError` from the subscription reads as the MCP error of its status.
fn api_to_mcp(e: &mako_service::ApiError) -> McpError {
    let text = e.to_string();
    if e.status().is_client_error() {
        McpError::invalid_params(text, None)
    } else {
        McpError::internal_error(text, None)
    }
}

// ── Tool parameters ───────────────────────────────────────────────────────────

#[derive(Debug, Deserialize, JsonSchema)]
pub struct GetMaloParams {
    /// 11-digit Marktlokations-ID.
    #[schemars(example = "\"51238696781\"")]
    pub malo_id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct GetPreisblattParams {
    /// 13-digit GLN of the Netzbetreiber.
    #[schemars(example = "\"9904234560001\"")]
    pub nb_mp_id: String,
    /// Billing date in ISO 8601 format (YYYY-MM-DD).  Defaults to today.
    pub date: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct GetVersorgungsstatusParams {
    /// 11-digit Marktlokations-ID.
    #[schemars(example = "\"51238696781\"")]
    pub malo_id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ListPartnersParams {
    /// Maximum number of results (1–500, default 100).
    pub limit: Option<u32>,
    /// Pagination cursor (opaque string from previous response).
    pub cursor: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct GetNbContractParams {
    /// 11-digit Marktlokations-ID.
    #[schemars(example = "\"51238696781\"")]
    pub malo_id: String,
    /// Reference date (ISO 8601, YYYY-MM-DD).  Defaults to today.
    pub date: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct GetCorrelationParams {
    /// UUID of the `makod` workflow process (from `de.mako.engine.process.initiated` CloudEvents `process_id` extension).
    pub process_id: Option<String>,
    /// ERP-side order reference (from `erp_order_id` CloudEvents extension).
    /// Matches the reference set by the ERP when submitting a command.
    pub erp_order_id: Option<String>,
}

// ── MCP handler ───────────────────────────────────────────────────────────────

#[derive(Debug, Deserialize, JsonSchema)]
pub struct PricatParams {
    /// NB GLN (BDEW-Codenummer, 13 digits, starts with 99).
    /// For Gas: DVGW-Codenummer (starts with 98).
    pub nb_mp_id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ListMaloParams {
    /// Filter by Sparte: `STROM` or `GAS`.
    pub sparte: Option<String>,
    /// Filter by bilanzierungsmethode: `RLM`, `SLP`, `IMS`, `TLP_GEMEINSAM`, etc.
    pub bilanzierungsmethode: Option<String>,
    /// Filter by netzebene.
    pub netzebene: Option<String>,
    /// Maximum results (default 50, max 200).
    pub limit: Option<i64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct GetMeloParams {
    /// MeLo ID (DE + 31 alphanumeric characters).
    pub melo_id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct GetRollenzuordnungParams {
    /// 11-digit MaLo ID.
    pub malo_id: String,
    /// Reference date (YYYY-MM-DD). Defaults to today.
    pub date: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct GetVersorgungsStatusHistoryParams {
    /// 11-digit MaLo ID.
    pub malo_id: String,
    /// Zero-based page index (default 0).
    pub page: Option<u32>,
    /// Page size (default 50, at most 500).
    pub size: Option<u32>,
}

/// `get_lokationsbuendel`'s arguments.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct GetLokationsbuendelParams {
    /// 11-digit MaLo ID.
    pub malo_id: String,
    /// The date the bündel is resolved for (YYYY-MM-DD). Required: a bündel
    /// changes over time, and „today" is a choice the caller makes.
    pub stichtag: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct GetNbEnergiemixParams {
    /// 13-digit NB MP-ID.
    pub nb_mp_id: String,
    /// Calendar year (defaults to most recent available).
    pub year: Option<i16>,
}

/// `list_referenzreihen` takes no argument.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct ListReferenzreihenParams {}

/// `get_referenzwert`'s arguments.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct GetReferenzwertParams {
    /// The series key, e.g. `kav_grenzpreis_strom` (see `list_referenzreihen`).
    pub reihe: String,
    /// The calendar year.
    pub jahr: i32,
    /// The month (1–12), for a monthly series.
    pub monat: Option<u8>,
    /// The dimension value (`spot`, `wind_an_land`, `wind_auf_see`, `solar` for
    /// the EEG Marktwerte); omitted for a series without one.
    pub dim: Option<String>,
    /// RFC 3339 instant the read is as of — what was known then. Defaults to now.
    pub stand: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct GetTechnischeRessourceParams {
    /// TechnischeRessource ID (from `marktd` PUT endpoint).
    pub tr_id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct GetSteuerbareRessourceParams {
    /// SteuerbareRessource ID.
    pub sr_id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct GetPartnerParams {
    /// 13-digit BDEW/DVGW MP-ID (Marktpartner-ID).
    pub mp_id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct GetMeloStandorteigenschaftenParams {
    /// MeLo-ID (DE + 31 alphanumeric characters).
    pub melo_id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct GetVersorgungAtParams {
    /// 11-digit MaLo ID.
    pub malo_id: String,
    /// Reference date (YYYY-MM-DD).  Returns the supply status valid on that date.
    pub at: String,
}

/// `partner_namen`' arguments.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct PartnerNamenParams {
    /// The 13-digit MP-IDs to name, at most 200.
    pub mp_ids: Vec<String>,
}

/// One Marktpartner's name.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct PartnerName {
    pub mp_id: String,
    /// The registered display name, else the BO4E Geschäftspartner's `name1`.
    pub name: String,
}

/// `partner_namen`' answer: the MP-IDs this registry knows a name for.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct PartnerNamen {
    pub partner: Vec<PartnerName>,
}

/// The name a person knows a partner by: its display name, else the
/// Geschäftspartner's `name1`; none when neither says anything.
fn partner_name(
    display_name: Option<String>,
    geschaeftspartner: &serde_json::Value,
) -> Option<String> {
    display_name.filter(|n| !n.trim().is_empty()).or_else(|| {
        geschaeftspartner["name1"]
            .as_str()
            .filter(|n| !n.trim().is_empty())
            .map(str::to_owned)
    })
}

#[derive(Clone)]
pub struct MdmdMcpHandler {
    state: Arc<MdmdMcpState>,
    #[expect(
        dead_code,
        reason = "rmcp's `#[tool_handler]` / `#[prompt_handler]` call `Self::tool_router()` / `Self::prompt_router()` per request; the stored router is never read"
    )]
    tool_router: ToolRouter<MdmdMcpHandler>,
    #[expect(
        dead_code,
        reason = "rmcp's `#[tool_handler]` / `#[prompt_handler]` call `Self::tool_router()` / `Self::prompt_router()` per request; the stored router is never read"
    )]
    prompt_router: PromptRouter<MdmdMcpHandler>,
}

#[tool_router]
impl MdmdMcpHandler {
    fn new(state: Arc<MdmdMcpState>) -> Self {
        Self {
            state,
            tool_router: Self::tool_router(),
            prompt_router: Self::prompt_router(),
        }
    }

    #[tool(
        description = "The operator policy and posture this marktd deployment runs under: each setting with its value, whether it was set or defaulted, and the primary source of the value. Read-only; a setting changes only by editing the config and restarting.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn get_policy(&self) -> Result<CallToolResult, McpError> {
        ContentBlock::json(serde_json::to_value(&self.state.policy).unwrap_or_default())
            .map(|b| CallToolResult::success(vec![b]))
            .map_err(|e| McpError::internal_error(e.message, None))
    }

    /// The agent twin of `GET /api/v1/webhooks/endpoints`.
    #[tool(
        description = "List the webhook endpoints marktd delivers its events to, a page ordered by name: url, event-type patterns, extension filters (marktsparte, marktrole), owner (`config` for the in-cluster receivers of [[subscriptions.endpoints]] — makod, processd, edmd, invoicd; `api` for one registered through REST), whether it is active and the last delivery status. Secrets are never listed. Page on `next_cursor`.",
        annotations(read_only_hint = true, open_world_hint = false),
        output_schema = rmcp::handler::server::tool::schema_for_output::<mako_service::page::Page<mako_service::subscriptions::Endpoint>>()
    )]
    async fn list_webhook_endpoints(
        &self,
        Parameters(p): Parameters<ListWebhookEndpointsParams>,
    ) -> Result<CallToolResult, McpError> {
        let page = mako_service::page::PageQuery {
            limit: p.limit,
            cursor: p.cursor,
        };
        let endpoints = self
            .state
            .subscriptions
            .list_endpoints(None, &page)
            .await
            .map_err(|e| api_to_mcp(&e))?;
        serde_json::to_value(endpoints)
            .map(CallToolResult::structured)
            .map_err(|e| McpError::internal_error(e.to_string(), None))
    }

    /// The agent twin of `GET /api/v1/webhooks/endpoints/{id}/deliveries`.
    #[tool(
        description = "List one webhook endpoint's deliveries, newest first: the CloudEvent id and type, attempts, the last HTTP status, latency and error, and whether it was delivered or dead-lettered. `status` narrows to `pending`, `delivered` or `failed` — `failed` is where a receiver that stopped taking marktd's events shows. Page on `next_cursor`.",
        annotations(read_only_hint = true, open_world_hint = false),
        output_schema = rmcp::handler::server::tool::schema_for_output::<mako_service::page::Page<mako_service::subscriptions::Delivery>>()
    )]
    async fn list_webhook_deliveries(
        &self,
        Parameters(p): Parameters<ListWebhookDeliveriesParams>,
    ) -> Result<CallToolResult, McpError> {
        use mako_service::subscriptions::DeliveryFilter;
        let status = match p.status.as_deref().unwrap_or("all") {
            "all" => DeliveryFilter::All,
            "pending" => DeliveryFilter::Pending,
            "delivered" => DeliveryFilter::Delivered,
            "failed" => DeliveryFilter::Failed,
            other => {
                return Err(McpError::invalid_params(
                    format!("status {other:?} is none of all, pending, delivered, failed"),
                    None,
                ));
            }
        };
        let page = mako_service::page::PageQuery {
            limit: p.limit,
            cursor: p.cursor,
        };
        let deliveries = self
            .state
            .subscriptions
            .list_deliveries(None, &p.endpoint_id, status, &page)
            .await
            .map_err(|e| api_to_mcp(&e))?;
        serde_json::to_value(deliveries)
            .map(CallToolResult::structured)
            .map_err(|e| McpError::internal_error(e.to_string(), None))
    }

    /// Read a Marktlokation (MaLo) record by its 11-digit ID.
    ///
    /// Returns the full MaLo record including address, Sparte, NB and MSB GLNs,
    /// and associated MeLo IDs.  Returns an error when the MaLo has not been
    /// registered with this instance.
    #[tool(
        description = "Read a Marktlokation (MaLo) record by 11-digit malo_id",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn get_malo(
        &self,
        Parameters(p): Parameters<GetMaloParams>,
    ) -> Result<CallToolResult, McpError> {
        let row = sqlx::query_as::<
            _,
            (
                String,            // malo_id
                String,            // sparte
                Option<String>,    // netzebene
                Option<String>,    // bilanzierungsmethode
                Option<String>,    // bilanzierungsgebiet
                Option<String>,    // gasqualitaet
                Option<String>,    // energierichtung
                Option<String>,    // regelzone
                Option<String>,    // fallgruppe
                i64,               // version
                serde_json::Value, // data (full BO4E MARKTLOKATION)
            ),
        >(
            r"SELECT malo_id, sparte, netzebene, bilanzierungsmethode,
                     bilanzierungsgebiet, gasqualitaet, energierichtung,
                     regelzone, fallgruppe, version, data
              FROM malo
              WHERE malo_id = $1",
        )
        .bind(&p.malo_id)
        .fetch_optional(&self.state.pool)
        .await
        .map_err(|e| McpError::internal_error(e.to_string(), None))?;

        match row {
            Some((
                malo_id,
                sparte,
                netzebene,
                bilanzierungsmethode,
                bilanzierungsgebiet,
                gasqualitaet,
                energierichtung,
                regelzone,
                fallgruppe,
                version,
                data,
            )) => ContentBlock::json(serde_json::json!({
                "malo_id": malo_id,
                "sparte": sparte,
                "netzebene": netzebene,
                "bilanzierungsmethode": bilanzierungsmethode,
                "bilanzierungsgebiet": bilanzierungsgebiet,
                "gasqualitaet": gasqualitaet,
                "energierichtung": energierichtung,
                "regelzone": regelzone,
                "fallgruppe": fallgruppe,
                "version": version,
                "data": data,
            }))
            .map(|b| CallToolResult::success(vec![b]))
            .map_err(|e| McpError::internal_error(e.message, None)),
            None => Ok(CallToolResult::error(vec![ContentBlock::text(format!(
                "malo_not_found: MaLo '{}' not found.",
                p.malo_id
            ))])),
        }
    }

    /// List registered trading partners (paginated, max 500).
    ///
    /// Returns partner records with GLN, name, AS4 endpoint URL, and
    /// configured market roles.  Use `limit` and `cursor` to page through
    /// large directories.
    #[tool(
        description = "List registered trading partners (paginated, max 500)",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn list_partners(
        &self,
        Parameters(p): Parameters<ListPartnersParams>,
    ) -> Result<CallToolResult, McpError> {
        let limit = p.limit.unwrap_or(100).clamp(1, 500) as i64;
        let offset: i64 = p
            .cursor
            .as_deref()
            .and_then(|c| c.parse().ok())
            .unwrap_or(0i64);

        let rows = sqlx::query_as::<
            _,
            (
                String,
                Option<String>,
                Option<Vec<String>>,
                serde_json::Value,
            ),
        >(
            r"SELECT mp_id, display_name, makoadresse, geschaeftspartner
              FROM partners WHERE tenant = $3
              ORDER BY mp_id
              LIMIT $1 OFFSET $2",
        )
        .bind(limit)
        .bind(offset)
        .bind(&self.state.tenant)
        .fetch_all(&self.state.pool)
        .await
        .map_err(|e| McpError::internal_error(e.to_string(), None))?;

        let partners: Vec<serde_json::Value> = rows
            .into_iter()
            .map(|(mp_id, display_name, makoadresse, geschaeftspartner)| {
                serde_json::json!({
                    "mp_id": mp_id,
                    "display_name": display_name,
                    "as4_endpoint": makoadresse.as_ref().and_then(|v| v.first()).cloned(),
                    "makoadresse": makoadresse,
                    "geschaeftspartner": geschaeftspartner,
                })
            })
            .collect();

        let next_cursor: Option<String> = if partners.len() == limit as usize {
            Some((offset + limit).to_string())
        } else {
            None
        };

        ContentBlock::json(serde_json::json!({
            "partners": partners,
            "next_cursor": next_cursor,
        }))
        .map(|b| CallToolResult::success(vec![b]))
        .map_err(|e| McpError::internal_error(e.message, None))
    }

    /// Read the current PreisblattNetznutzung for a Netzbetreiber.
    ///
    /// Returns the price sheet used by `invoicd` to validate INVOIC billing
    /// plausibility (§ 147 AO / GoBD).  Pass `date` to retrieve the sheet valid
    /// on a specific billing date (default: today).
    #[tool(
        description = "Read the PreisblattNetznutzung (NNE price sheet) for an NB GLN",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn get_preisblatt(
        &self,
        Parameters(p): Parameters<GetPreisblattParams>,
    ) -> Result<CallToolResult, McpError> {
        let date = p
            .date
            .as_deref()
            .and_then(|s| {
                time::Date::parse(s, time::macros::format_description!("[year]-[month]-[day]")).ok()
            })
            .unwrap_or_else(crate::handlers::malo::today_berlin);

        // `preisblaetter` is keyed on nb_mp_id (the NB's own MP-ID) — it has no
        // `tenant` column; single-tenant isolation is enforced at the Cedar
        // layer, not here. The column list matches the table: the JSONB payload
        // is `data`, not `preisblatt`.
        // Same validity window as the REST / invoicd read path
        // (`pg::preisblatt::find_for_date`): half-open `[valid_from, valid_to)`
        // with NULL = open-started / open-ended.
        let row = sqlx::query_as::<_, (uuid::Uuid, Option<time::Date>, serde_json::Value)>(
            r"SELECT id, valid_from, data
              FROM preisblaetter
              WHERE nb_mp_id = $1
                AND (valid_from IS NULL OR valid_from <= $2)
                AND (valid_to   IS NULL OR valid_to   >  $2)
              ORDER BY valid_from DESC NULLS LAST
              LIMIT 1",
        )
        .bind(&p.nb_mp_id)
        .bind(date)
        .fetch_optional(&self.state.pool)
        .await
        .map_err(|e| McpError::internal_error(e.to_string(), None))?;

        match row {
            Some((id, valid_from, preisblatt)) => ContentBlock::json(serde_json::json!({
                "id": id,
                "nb_mp_id": p.nb_mp_id,
                "valid_from": valid_from.map(|d| d.to_string()),
                "preisblatt": preisblatt,
            }))
            .map(|b| CallToolResult::success(vec![b]))
            .map_err(|e| McpError::internal_error(e.message, None)),
            None => Ok(CallToolResult::error(vec![ContentBlock::text(format!(
                "preisblatt_not_found: No price sheet for NB '{}' valid on '{date}'.",
                p.nb_mp_id
            ))])),
        }
    }

    /// Read the VersorgungsStatus (supply status) for a Marktlokation.
    ///
    /// Returns the current delivery status (`Beliefert`, `Unbeliefert`, etc.),
    /// active LF and MSB GLNs, and the delivery start/end dates.
    /// This is the authoritative source for automated LFA E_0624 responses
    /// and process routing in `makod`.
    #[tool(
        description = "Read the VersorgungsStatus (delivery status) for a MaLo by 11-digit malo_id",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn get_versorgungsstatus(
        &self,
        Parameters(p): Parameters<GetVersorgungsstatusParams>,
    ) -> Result<CallToolResult, McpError> {
        let row = sqlx::query_as::<
            _,
            (
                String,               // malo_id
                String,               // lieferstatus
                serde_json::Value,    // zuordnungen
                Option<time::Date>,   // lieferende
                Option<String>,       // msb_mp_id
                String,               // nb_mp_id
                i64,                  // version
                time::OffsetDateTime, // updated_at
            ),
        >(
            // Who supplies the Marktlokation is the `lf_zuordnung` list — a
            // tranchierte one is held by several LFA at once — so it comes back
            // whole.
            r#"SELECT v.malo_id, v.lieferstatus,
                      COALESCE((
                          SELECT jsonb_agg(jsonb_build_object(
                                     'lf_mp_id',         z.lf_mp_id,
                                     'prozent',          z.prozent::text,
                                     'tranche_id',       z.tranche_id,
                                     'status',           z.status,
                                     'zuordnungsbeginn', to_char(z.zuordnungsbeginn, 'YYYY-MM-DD'),
                                     'zuordnungsende',   to_char(z.zuordnungsende, 'YYYY-MM-DD')
                                 ) ORDER BY z.status, z.lf_mp_id)
                          FROM lf_zuordnung z
                          WHERE z.malo_id = v.malo_id AND z.tenant = v.tenant
                      ), '[]'::jsonb) AS zuordnungen,
                      v.lieferende, v.msb_mp_id, v.nb_mp_id,
                      v.version, v.updated_at
               FROM versorgungsstatus v
               WHERE v.tenant = $1 AND v.malo_id = $2"#,
        )
        .bind(&self.state.tenant)
        .bind(&p.malo_id)
        .fetch_optional(&self.state.pool)
        .await
        .map_err(|e| McpError::internal_error(e.to_string(), None))?;

        match row {
            Some((
                malo_id,
                lieferstatus,
                zuordnungen,
                lieferende,
                msb_mp_id,
                nb_mp_id,
                version,
                updated_at,
            )) => ContentBlock::json(serde_json::json!({
                "malo_id": malo_id,
                "lieferstatus": lieferstatus,
                "zuordnungen": zuordnungen,
                "lieferende": lieferende.map(|d| d.to_string()),
                "msb_mp_id": msb_mp_id,
                "nb_mp_id": nb_mp_id,
                "version": version,
                "updated_at": updated_at,
            }))
            .map(|b| CallToolResult::success(vec![b]))
            .map_err(|e| McpError::internal_error(e.message, None)),
            None => Ok(CallToolResult::error(vec![ContentBlock::text(format!(
                "versorgungsstatus_not_found: No VersorgungsStatus for MaLo '{}' in tenant '{}'.",
                p.malo_id, self.state.tenant
            ))])),
        }
    }

    /// Read the active NB network contract for a Marktlokation.
    ///
    /// Returns netzebene, bilanzierungsmethode (RLM/SLP), billing_schedule
    /// (MONTHLY/QUARTERLY/ANNUALLY), and validity period.  `invoicd` uses this
    /// to validate billing-cycle plausibility (§ 147 AO / GoBD).  Pass `date` to
    /// retrieve the contract valid on a specific billing date; defaults to today.
    #[tool(
        description = "Read the active NB network contract for a MaLo (netzebene, billing_schedule, RLM/SLP)",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn get_nb_contract(
        &self,
        Parameters(p): Parameters<GetNbContractParams>,
    ) -> Result<CallToolResult, McpError> {
        let date = p
            .date
            .as_deref()
            .and_then(|s| {
                time::Date::parse(s, time::macros::format_description!("[year]-[month]-[day]")).ok()
            })
            .unwrap_or_else(crate::handlers::malo::today_berlin);

        let row = sqlx::query_as::<
            _,
            (
                String,             // contract_id
                String,             // malo_id
                String,             // nb_mp_id
                String,             // sparte
                String,             // netzebene
                String,             // bilanzierungsmethode
                String,             // billing_schedule
                String,             // netznutzer_mp_id
                String,             // netznutzer_typ
                time::Date,         // valid_from
                Option<time::Date>, // valid_to
                i64,                // version
            ),
        >(
            r#"
            SELECT contract_id, malo_id, nb_mp_id, sparte,
                   netzebene, bilanzierungsmethode, billing_schedule,
                   netznutzer_mp_id, netznutzer_typ,
                   valid_from, valid_to, version
            FROM nb_contracts
            WHERE tenant = $1
              AND malo_id = $2
              AND valid_from <= $3
              AND (valid_to IS NULL OR valid_to > $3)
            ORDER BY valid_from DESC
            LIMIT 1
            "#,
        )
        .bind(&self.state.tenant)
        .bind(&p.malo_id)
        .bind(date)
        .fetch_optional(&self.state.pool)
        .await
        .map_err(|e| McpError::internal_error(e.to_string(), None))?;

        match row {
            Some((
                contract_id,
                malo_id,
                nb_mp_id,
                sparte,
                netzebene,
                bilanzierungsmethode,
                billing_schedule,
                netznutzer_mp_id,
                netznutzer_typ,
                valid_from,
                valid_to,
                version,
            )) => ContentBlock::json(serde_json::json!({
                "contract_id": contract_id,
                "malo_id": malo_id,
                "nb_mp_id": nb_mp_id,
                "sparte": sparte,
                "netzebene": netzebene,
                "bilanzierungsmethode": bilanzierungsmethode,
                "billing_schedule": billing_schedule,
                "netznutzer_mp_id": netznutzer_mp_id,
                "netznutzer_typ": netznutzer_typ,
                "valid_from": valid_from.to_string(),
                "valid_to": valid_to.map(|d| d.to_string()),
                "version": version,
            }))
            .map(|b| CallToolResult::success(vec![b]))
            .map_err(|e| McpError::internal_error(e.message, None)),
            None => Ok(CallToolResult::error(vec![ContentBlock::text(format!(
                "nb_contract_not_found: No active NB contract for MaLo '{}' on '{date}'.",
                p.malo_id
            ))])),
        }
    }

    /// Look up a process correlation record.
    ///
    /// Provide either `process_id` (the UUID from `de.mako.engine.process.initiated`
    /// CloudEvents `process_id` extension) or `erp_order_id` (the ERP-side work-
    /// order reference).  Returns workflow name, BDEW PID, MaLo, current status
    /// (`RUNNING` / `COMPLETED` / `FAILED`), and timing.
    ///
    /// Typical use: an ERP integration polls `get_correlation` after submitting
    /// a command via `makod` to confirm the process has reached `COMPLETED`.
    #[tool(
        description = "Get a process correlation record by process_id UUID or erp_order_id string",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn get_correlation(
        &self,
        Parameters(p): Parameters<GetCorrelationParams>,
    ) -> Result<CallToolResult, McpError> {
        type CorrelationRow = (
            uuid::Uuid,                   // process_id
            Option<String>,               // workflow_name
            Option<i32>,                  // pid
            Option<String>,               // malo_id
            Option<String>,               // erp_order_id
            String,                       // status
            time::OffsetDateTime,         // initiated_at
            Option<time::OffsetDateTime>, // completed_at
        );
        const COLS: &str = r#"SELECT process_id, workflow_name, pid, malo_id,
                   erp_order_id, status, initiated_at, completed_at
            FROM process_correlation"#;

        let row: Option<CorrelationRow> = if let Some(ref pid_str) = p.process_id {
            let id = pid_str
                .parse::<uuid::Uuid>()
                .map_err(|_| McpError::invalid_params("process_id must be a valid UUID", None))?;
            sqlx::query_as::<_, CorrelationRow>(mako_service::sql::dynamic(format!(
                "{COLS} WHERE process_id = $1"
            )))
            .bind(id)
            .fetch_optional(&self.state.pool)
            .await
            .map_err(|e| McpError::internal_error(e.to_string(), None))?
        } else if let Some(ref erp_id) = p.erp_order_id {
            sqlx::query_as::<_, CorrelationRow>(mako_service::sql::dynamic(format!(
                "{COLS} WHERE erp_order_id = $1 ORDER BY initiated_at DESC LIMIT 1"
            )))
            .bind(erp_id)
            .fetch_optional(&self.state.pool)
            .await
            .map_err(|e| McpError::internal_error(e.to_string(), None))?
        } else {
            return Err(McpError::invalid_params(
                "provide either process_id or erp_order_id",
                None,
            ));
        };

        match row {
            Some((
                process_id,
                workflow_name,
                pid,
                malo_id,
                erp_order_id,
                status,
                initiated_at,
                completed_at,
            )) => ContentBlock::json(serde_json::json!({
                "process_id": process_id,
                "workflow_name": workflow_name,
                "pid": pid,
                "malo_id": malo_id,
                "erp_order_id": erp_order_id,
                "status": status,
                "initiated_at": initiated_at,
                "completed_at": completed_at,
            }))
            .map(|b| CallToolResult::success(vec![b]))
            .map_err(|e| McpError::internal_error(e.message, None)),
            None => Ok(CallToolResult::error(vec![ContentBlock::text(
                "correlation_not_found: No process correlation record found for the given identifier."
                    .to_owned(),
            )])),
        }
    }
    #[tool(
        description = "List PRICAT (Preisblatt) version history for an NB MP-ID. \
Shows all PRICAT 27003 versions with valid_from/valid_to dates, dispatch_state (pending/queued/done/error), and source. \
Use after a tariff change to verify the new PRICAT was dispatched to all LF counterparties.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn list_pricat_versions(
        &self,
        Parameters(p): Parameters<PricatParams>,
    ) -> Result<CallToolResult, McpError> {
        use crate::pg::PgPriCatRepository;
        let repo = PgPriCatRepository::new(self.state.pool.clone());
        match repo.list_versions(&p.nb_mp_id, &self.state.tenant).await {
            Ok(versions) => {
                let out: Vec<serde_json::Value> = versions
                    .iter()
                    .map(|v| {
                        serde_json::json!({
                            "id": v.id,
                            "nb_mp_id": v.nb_mp_id,
                            "valid_from": v.valid_from,
                            "valid_to": v.valid_to,
                            "dispatch_state": format!("{:?}", v.dispatch_state),
                            "source": format!("{:?}", v.source),
                            "created_at": v.created_at,
                        })
                    })
                    .collect();
                ContentBlock::json(serde_json::json!({
                    "nb_mp_id": p.nb_mp_id,
                    "version_count": out.len(),
                    "versions": out,
                }))
                .map(|b| CallToolResult::success(vec![b]))
                .map_err(|e| McpError::internal_error(e.message, None))
            }
            Err(e) => Err(McpError::internal_error(e.to_string(), None)),
        }
    }

    // ── New tools ──────────────────────────────────────────────────────────

    #[tool(
        description = "List Marktlokationen with optional filters: sparte (STROM/GAS), bilanzierungsmethode (RLM/SLP/IMS), netzebene. Returns up to 200 MaLos.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn list_malo(
        &self,
        Parameters(p): Parameters<ListMaloParams>,
    ) -> Result<CallToolResult, McpError> {
        let limit = p.limit.unwrap_or(50).clamp(1, 200);
        let rows = sqlx::query(
            r"SELECT malo_id, sparte, netzebene, bilanzierungsmethode,
                     bilanzierungsgebiet, gasqualitaet, energierichtung, fallgruppe
              FROM malo
              WHERE ($1::text IS NULL OR sparte = $1)
                AND ($2::text IS NULL OR bilanzierungsmethode = $2)
                AND ($3::text IS NULL OR netzebene = $3)
              ORDER BY malo_id
              LIMIT $4",
        )
        .bind(&p.sparte)
        .bind(&p.bilanzierungsmethode)
        .bind(&p.netzebene)
        .bind(limit)
        .fetch_all(&self.state.pool)
        .await
        .map_err(|e| McpError::internal_error(e.to_string(), None))?;

        use sqlx::Row as _;
        let malos: Vec<serde_json::Value> = rows.iter().map(|r| serde_json::json!({
            "malo_id": r.try_get::<String,_>("malo_id").ok(),
            "sparte": r.try_get::<String,_>("sparte").ok(),
            "netzebene": r.try_get::<Option<String>,_>("netzebene").ok().flatten(),
            "bilanzierungsmethode": r.try_get::<Option<String>,_>("bilanzierungsmethode").ok().flatten(),
            "bilanzierungsgebiet": r.try_get::<Option<String>,_>("bilanzierungsgebiet").ok().flatten(),
            "gasqualitaet": r.try_get::<Option<String>,_>("gasqualitaet").ok().flatten(),
            "energierichtung": r.try_get::<Option<String>,_>("energierichtung").ok().flatten(),
            "fallgruppe": r.try_get::<Option<String>,_>("fallgruppe").ok().flatten(),
        })).collect();

        ContentBlock::json(serde_json::json!({ "count": malos.len(), "malos": malos }))
            .map(|b| CallToolResult::success(vec![b]))
            .map_err(|e| McpError::internal_error(e.message, None))
    }

    #[tool(
        description = "Read a Messlokation (MeLo) record by ID. Returns netzebene_messung, regelzone, standorteigenschaften, and the full BO4E data.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn get_melo(
        &self,
        Parameters(p): Parameters<GetMeloParams>,
    ) -> Result<CallToolResult, McpError> {
        let row = sqlx::query(
            r"SELECT melo_id, malo_id, netzebene_messung, regelzone,
                     standorteigenschaften, data, version
              FROM melo WHERE melo_id = $1",
        )
        .bind(&p.melo_id)
        .fetch_optional(&self.state.pool)
        .await
        .map_err(|e| McpError::internal_error(e.to_string(), None))?;

        use sqlx::Row as _;
        match row {
            Some(r) => ContentBlock::json(serde_json::json!({
                "melo_id": r.try_get::<String,_>("melo_id").ok(),
                "malo_id": r.try_get::<Option<String>,_>("malo_id").ok().flatten(),
                "netzebene_messung": r.try_get::<Option<String>,_>("netzebene_messung").ok().flatten(),
                "regelzone": r.try_get::<Option<String>,_>("regelzone").ok().flatten(),
                "standorteigenschaften": r.try_get::<Option<serde_json::Value>,_>("standorteigenschaften").ok().flatten(),
                "version": r.try_get::<i64,_>("version").ok(),
                "data": r.try_get::<serde_json::Value,_>("data").ok(),
            }))
            .map(|b| CallToolResult::success(vec![b]))
            .map_err(|e| McpError::internal_error(e.message, None)),
            None => Ok(CallToolResult::error(vec![ContentBlock::text(format!(
                "melo_not_found: MeLo '{}' not found.", p.melo_id
            ))])),
        }
    }

    #[tool(
        description = "Get temporal role assignments (Rollenzuordnung) for a MaLo: NB, MSB, LF with valid_from/valid_to dates. Essential for GPKE/GeLi process routing.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn get_rollenzuordnung(
        &self,
        Parameters(p): Parameters<GetRollenzuordnungParams>,
    ) -> Result<CallToolResult, McpError> {
        let date = p
            .date
            .as_deref()
            .and_then(|s| {
                time::Date::parse(s, time::macros::format_description!("[year]-[month]-[day]")).ok()
            })
            .unwrap_or_else(crate::handlers::malo::today_berlin);

        let rows = sqlx::query(
            r"SELECT zuordnungstyp, rollencodenummer, valid_from, valid_to
              FROM rollenzuordnungen
              WHERE malo_id = $1
                AND valid_from <= $2
                AND (valid_to IS NULL OR valid_to > $2)
              ORDER BY zuordnungstyp",
        )
        .bind(&p.malo_id)
        .bind(date)
        .fetch_all(&self.state.pool)
        .await
        .map_err(|e| McpError::internal_error(e.to_string(), None))?;

        use sqlx::Row as _;
        let assignments: Vec<serde_json::Value> = rows.iter().map(|r| serde_json::json!({
            "zuordnungstyp": r.try_get::<String,_>("zuordnungstyp").ok(),
            "rollencodenummer": r.try_get::<String,_>("rollencodenummer").ok(),
            "valid_from": r.try_get::<time::Date,_>("valid_from").ok().map(|d| d.to_string()),
            "valid_to": r.try_get::<Option<time::Date>,_>("valid_to").ok().flatten().map(|d| d.to_string()),
        })).collect();

        ContentBlock::json(serde_json::json!({
            "malo_id": p.malo_id,
            "reference_date": date.to_string(),
            "count": assignments.len(),
            "assignments": assignments,
        }))
        .map(|b| CallToolResult::success(vec![b]))
        .map_err(|e| McpError::internal_error(e.message, None))
    }

    /// The shared read behind `GET /api/v1/versorgung/{malo_id}/history`.
    #[tool(
        description = "Get VersorgungsStatus change history for a MaLo, newest first, paged (page, size). Shows all supply state transitions with the instant each became active — useful for investigating Lieferbeginn/Lieferende timing.",
        annotations(read_only_hint = true, open_world_hint = false),
        output_schema = rmcp::handler::server::tool::schema_for_output::<crate::reads::VersorgungsStatusHistorie>()
    )]
    async fn get_versorgungsstatus_history(
        &self,
        Parameters(p): Parameters<GetVersorgungsStatusHistoryParams>,
    ) -> Result<CallToolResult, McpError> {
        mako_service::mcp::answer(
            crate::reads::versorgungsstatus_history(
                &self.state.pool,
                &self.state.tenant,
                &p.malo_id,
                p.page.unwrap_or(0),
                p.size.unwrap_or(50),
            )
            .await,
        )
    }

    /// The shared read behind `GET /api/v1/malos/{id}/lokationsbuendel`.
    #[tool(
        description = "The Lokationsbündel of a MaLo on a Stichtag (YYYY-MM-DD): every object (MaLo, MeLo, NeLo, Technische/Steuerbare Ressource) with its lokationsbuendelObjektcode, the edges valid that day, the lokationsbuendelcode(s), the Zähler of its MeLos and the NB's Angaben (ÜNB, Netznutzungsabrechnungspositionen, OBIS Verwendungszwecke, Wertegranularität). A code's Bezeichnung is in GET /api/v1/lokationsbuendelstrukturen.",
        annotations(read_only_hint = true, open_world_hint = false),
        output_schema = rmcp::handler::server::tool::schema_for_output::<crate::reads::Lokationsbuendel>()
    )]
    async fn get_lokationsbuendel(
        &self,
        Parameters(p): Parameters<GetLokationsbuendelParams>,
    ) -> Result<CallToolResult, McpError> {
        mako_service::mcp::answer(
            crate::reads::lokationsbuendel(
                &self.state.pool,
                &self.state.tenant,
                &p.malo_id,
                &p.stichtag,
            )
            .await,
        )
    }

    #[tool(
        description = "Get the §42 EnWG annual Energiemix (grid-area renewable mix) for a Netzbetreiber. Used by LF for Reststrommix disclosure on customer bills.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn get_nb_energiemix(
        &self,
        Parameters(p): Parameters<GetNbEnergiemixParams>,
    ) -> Result<CallToolResult, McpError> {
        let record = crate::pg::PgNbEnergiemixRepository::new(self.state.pool.clone())
            .find(&self.state.tenant, &p.nb_mp_id, p.year)
            .await
            .map_err(|e| McpError::internal_error(e.to_string(), None))?;

        match record {
            Some(r) => ContentBlock::json(serde_json::json!({
                "nb_mp_id": r.nb_mp_id,
                "gueltig_fuer": r.gueltig_fuer,
                "energiemix": r.energiemix,
                "eeg_einspeisung_kwh": r.eeg_einspeisung_kwh,
                "gesamtentnahme_kwh": r.gesamtentnahme_kwh,
                "updated_at": r.updated_at.to_string(),
            }))
            .map(|b| CallToolResult::success(vec![b]))
            .map_err(|e| McpError::internal_error(e.message, None)),
            None => Ok(CallToolResult::error(vec![ContentBlock::text(format!(
                "nb_energiemix_not_found: No Energiemix for NB '{}'. Use PUT /api/v1/energiemix/{{nb_mp_id}} to publish.",
                p.nb_mp_id
            ))])),
        }
    }

    #[tool(
        description = "List the Referenzreihen — every published figure billing reads (KAV Grenzpreis basis, EEG Marktwerte, day-ahead price) with its unit, period, publisher, legal anchor, publication rule, licence and newest stored value.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn list_referenzreihen(
        &self,
        Parameters(_): Parameters<ListReferenzreihenParams>,
    ) -> Result<CallToolResult, McpError> {
        let katalog = crate::referenzreihen::katalog(&self.state.pool)
            .await
            .map_err(|_| McpError::internal_error("referenzreihen read failed", None))?;
        ContentBlock::json(serde_json::json!({ "referenzreihen": katalog }))
            .map(|b| CallToolResult::success(vec![b]))
            .map_err(|e| McpError::internal_error(e.message, None))
    }

    #[tool(
        description = "Get the value of one Referenzreihe for a calendar year (or year and month), as known at `stand`. A missing value is answered `referenzwert_fehlt` with the series, the period and the publication rule — never a zero.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn get_referenzwert(
        &self,
        Parameters(p): Parameters<GetReferenzwertParams>,
    ) -> Result<CallToolResult, McpError> {
        use crate::referenzreihen::{reihe_of, wert_fuer};
        use mako_markt::referenzreihen::Zeitraum;
        let refusal = |e: mako_service::ApiError| match e.code() {
            Some(code) => Ok(CallToolResult::error(vec![ContentBlock::text(format!(
                "{code}: {e}"
            ))])),
            None => Err(McpError::internal_error("referenzwert read failed", None)),
        };
        let reihe = match reihe_of(&p.reihe) {
            Ok(r) => r,
            Err(e) => return refusal(e),
        };
        let stand = match p.stand.as_deref() {
            None => None,
            Some(s) => {
                match time::OffsetDateTime::parse(s, &time::format_description::well_known::Rfc3339)
                {
                    Ok(t) => Some(t),
                    Err(_) => {
                        return Ok(CallToolResult::error(vec![ContentBlock::text(format!(
                            "stand_ungueltig: {s:?} is not an RFC 3339 instant"
                        ))]));
                    }
                }
            }
        };
        let zeitraum = match p.monat {
            None => Zeitraum::Jahr { jahr: p.jahr },
            Some(monat) => Zeitraum::Monat {
                jahr: p.jahr,
                monat,
            },
        };
        match wert_fuer(
            &self.state.pool,
            reihe,
            zeitraum,
            p.dim.as_deref().unwrap_or_default(),
            stand,
        )
        .await
        {
            Ok(w) => ContentBlock::json(serde_json::to_value(&w).unwrap_or_default())
                .map(|b| CallToolResult::success(vec![b]))
                .map_err(|e| McpError::internal_error(e.message, None)),
            Err(e) => refusal(e),
        }
    }

    #[tool(
        description = "Get a TechnischeRessource (smart meter, generation unit) by TR-ID. Returns device type, installed capacity, commissioning date, and §14a EnWG steuerkanal info.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn get_technische_ressource(
        &self,
        Parameters(p): Parameters<GetTechnischeRessourceParams>,
    ) -> Result<CallToolResult, McpError> {
        let row = sqlx::query(
            r"SELECT tr_id, malo_id, melo_id, nutzung, verbrauchsart, ist_fernschaltbar, data, version, updated_at
              FROM technische_ressourcen
              WHERE tr_id = $1 AND tenant = $2",
        )
        .bind(&p.tr_id)
        .bind(&self.state.tenant)
        .fetch_optional(&self.state.pool)
        .await
        .map_err(|e| McpError::internal_error(e.to_string(), None))?;

        use sqlx::Row as _;
        match row {
            Some(r) => ContentBlock::json(serde_json::json!({
                "tr_id": r.try_get::<String,_>("tr_id").ok(),
                "malo_id": r.try_get::<Option<String>,_>("malo_id").ok().flatten(),
                "melo_id": r.try_get::<Option<String>,_>("melo_id").ok().flatten(),
                "nutzung": r.try_get::<Option<String>,_>("nutzung").ok().flatten(),
                "verbrauchsart": r.try_get::<Option<String>,_>("verbrauchsart").ok().flatten(),
                "ist_fernschaltbar": r.try_get::<Option<bool>,_>("ist_fernschaltbar").ok().flatten(),
                "version": r.try_get::<i64,_>("version").ok(),
                "updated_at": r.try_get::<time::OffsetDateTime,_>("updated_at").ok().map(|t| t.to_string()),
                "data": r.try_get::<serde_json::Value,_>("data").ok(),
            }))
            .map(|b| CallToolResult::success(vec![b]))
            .map_err(|e| McpError::internal_error(e.message, None)),
            None => Ok(CallToolResult::error(vec![ContentBlock::text(format!(
                "tr_not_found: TechnischeRessource '{}' not found.", p.tr_id
            ))])),
        }
    }

    #[tool(
        description = "Get a SteuerbareRessource (controllable load, §14a EnWG) by SR-ID, including all Konfigurationsprodukte (produktcode per Codeliste der Konfigurationen 1.4 Kap. 4.1–4.3).",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn get_steuerbare_ressource(
        &self,
        Parameters(p): Parameters<GetSteuerbareRessourceParams>,
    ) -> Result<CallToolResult, McpError> {
        let row = sqlx::query(
            r"SELECT sr_id, malo_id, melo_id, data, konfigurationsprodukte, version, updated_at
              FROM steuerbare_ressourcen
              WHERE sr_id = $1 AND tenant = $2",
        )
        .bind(&p.sr_id)
        .bind(&self.state.tenant)
        .fetch_optional(&self.state.pool)
        .await
        .map_err(|e| McpError::internal_error(e.to_string(), None))?;

        use sqlx::Row as _;
        match row {
            Some(r) => ContentBlock::json(serde_json::json!({
                "sr_id": r.try_get::<String,_>("sr_id").ok(),
                "malo_id": r.try_get::<Option<String>,_>("malo_id").ok().flatten(),
                "melo_id": r.try_get::<Option<String>,_>("melo_id").ok().flatten(),
                "version": r.try_get::<i64,_>("version").ok(),
                "updated_at": r.try_get::<time::OffsetDateTime,_>("updated_at").ok().map(|t| t.to_string()),
                "data": r.try_get::<serde_json::Value,_>("data").ok(),
                "konfigurationsprodukte": r.try_get::<Option<serde_json::Value>,_>("konfigurationsprodukte").ok().flatten(),
            }))
            .map(|b| CallToolResult::success(vec![b]))
            .map_err(|e| McpError::internal_error(e.message, None)),
            None => Ok(CallToolResult::error(vec![ContentBlock::text(format!(
                "sr_not_found: SteuerbareRessource '{}' not found.", p.sr_id
            ))])),
        }
    }

    /// Name many Marktpartner in one read — a list of invoices or messages
    /// titles its rows by who sent them without one call per row.
    #[tool(
        description = "Names of up to 200 Marktpartner by MP-ID, in one read: the registered display name, else the BO4E Geschaeftspartner's name1. MP-IDs the registry does not know, or knows no name for, are left out.",
        annotations(read_only_hint = true, open_world_hint = false),
        output_schema = rmcp::handler::server::tool::schema_for_output::<PartnerNamen>()
    )]
    async fn partner_namen(
        &self,
        Parameters(p): Parameters<PartnerNamenParams>,
    ) -> Result<CallToolResult, McpError> {
        if p.mp_ids.len() > 200 {
            return Err(McpError::invalid_params(
                format!("at most 200 MP-IDs per call, {} given", p.mp_ids.len()),
                None,
            ));
        }
        let rows = sqlx::query_as::<_, (String, Option<String>, serde_json::Value)>(
            r"SELECT mp_id, display_name, geschaeftspartner
              FROM partners
              WHERE mp_id = ANY($1) AND tenant = $2
              ORDER BY mp_id",
        )
        .bind(&p.mp_ids)
        .bind(&self.state.tenant)
        .fetch_all(&self.state.pool)
        .await
        .map_err(|e| McpError::internal_error(e.to_string(), None))?;
        let partner = rows
            .into_iter()
            .filter_map(|(mp_id, display_name, gp)| {
                Some(PartnerName {
                    name: partner_name(display_name, &gp)?,
                    mp_id,
                })
            })
            .collect();
        Ok(CallToolResult::structured(
            serde_json::to_value(PartnerNamen { partner })
                .map_err(|e| McpError::internal_error(e.to_string(), None))?,
        ))
    }

    /// Read a single trading partner by its 13-digit MP-ID.
    ///
    /// Returns display name, AS4 endpoints (`makoadresse`), the BO4E
    /// `Geschaeftspartner`, the recorded EDI agreement (`edi_zustimmung`,
    /// `edi_extrahierbar`; `null` = not recorded), roles, and
    /// the applicable EDIFACT identification scheme (BDEW `293`, DVGW `332`,
    /// or GS1 `9`).
    #[tool(
        description = "Read a single trading partner (Marktpartner) by 13-digit MP-ID",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn get_partner(
        &self,
        Parameters(p): Parameters<GetPartnerParams>,
    ) -> Result<CallToolResult, McpError> {
        // One read path with REST: the typed repository decodes every column,
        // so a TEXT[] like `makoadresse` cannot quietly come back as null.
        let Ok(mp_id) = mako_markt::domain::MarktpartnerId::try_from(p.mp_id.as_str()) else {
            return Ok(CallToolResult::error(vec![ContentBlock::text(format!(
                "invalid_mp_id: '{}' is not a 13-digit MP-ID.",
                p.mp_id
            ))]));
        };
        match crate::pg::PgPartnerRepository::new(
            self.state.pool.clone(),
            self.state.tenant.clone(),
        )
        .find(&mp_id)
        .await
        .map_err(|e| McpError::internal_error(e.to_string(), None))?
        {
            Some(partner) => ContentBlock::json(
                serde_json::to_value(&partner)
                    .map_err(|e| McpError::internal_error(e.to_string(), None))?,
            )
            .map(|b| CallToolResult::success(vec![b]))
            .map_err(|e| McpError::internal_error(e.message, None)),
            None => Ok(CallToolResult::error(vec![ContentBlock::text(format!(
                "partner_not_found: Marktpartner '{}' not found.",
                p.mp_id
            ))])),
        }
    }

    /// Read the BO4E `Standorteigenschaften` for a Messlokation.
    ///
    /// `Standorteigenschaften` carries the Strom/Gas location properties
    /// required for Redispatch 2.0 `NetworkConstraintDocument` cross-references
    /// (`StandorteigenschaftenStrom`: regelzone EIC, bilanzierungsgebietEic) and
    /// Gas billing zone routing (`StandorteigenschaftenGas`: druckstufe).
    ///
    /// Returns 404-style error when the MeLo is unknown or has no Standorteigenschaften
    /// yet (populated by a PUT).
    #[tool(
        description = "Read BO4E Standorteigenschaften for a MeLo (needed for Redispatch 2.0 and Gas zone routing)",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn get_melo_standorteigenschaften(
        &self,
        Parameters(p): Parameters<GetMeloStandorteigenschaftenParams>,
    ) -> Result<CallToolResult, McpError> {
        let row = sqlx::query(
            r"SELECT melo_id, malo_id, standorteigenschaften, netzebene_messung, regelzone
              FROM melo
              WHERE melo_id = $1",
        )
        .bind(&p.melo_id)
        .fetch_optional(&self.state.pool)
        .await
        .map_err(|e| McpError::internal_error(e.to_string(), None))?;

        use sqlx::Row as _;
        match row {
            Some(r) => {
                let se = r
                    .try_get::<Option<serde_json::Value>, _>("standorteigenschaften")
                    .ok()
                    .flatten();
                match se {
                    Some(v) => ContentBlock::json(serde_json::json!({
                        "melo_id": r.try_get::<String, _>("melo_id").ok(),
                        "malo_id": r.try_get::<Option<String>, _>("malo_id").ok().flatten(),
                        "netzebene_messung": r.try_get::<Option<String>, _>("netzebene_messung").ok().flatten(),
                        "regelzone": r.try_get::<Option<String>, _>("regelzone").ok().flatten(),
                        "standorteigenschaften": v,
                    }))
                    .map(|b| CallToolResult::success(vec![b]))
                    .map_err(|e| McpError::internal_error(e.message, None)),
                    None => Ok(CallToolResult::error(vec![ContentBlock::text(format!(
                        "standorteigenschaften_not_found: MeLo '{}' has no Standorteigenschaften yet.", p.melo_id
                    ))])),
                }
            }
            None => Ok(CallToolResult::error(vec![ContentBlock::text(format!(
                "melo_not_found: MeLo '{}' not found.",
                p.melo_id
            ))])),
        }
    }

    /// Read the VersorgungsStatus valid on a specific reference date — the
    /// shared read behind `GET /api/v1/versorgung/{malo_id}?at=`.
    ///
    /// Use this for point-in-time supply-state queries (e.g. for billing period
    /// reconstruction or gap analysis).  For the current state use
    /// `get_versorgungsstatus` instead.
    #[tool(
        description = "Read the VersorgungsStatus for a MaLo as it stood at the end of a German calendar day (YYYY-MM-DD), from the history log",
        annotations(read_only_hint = true, open_world_hint = false),
        output_schema = rmcp::handler::server::tool::schema_for_output::<crate::reads::VersorgungsStatusResponse>()
    )]
    async fn get_versorgung_at(
        &self,
        Parameters(p): Parameters<GetVersorgungAtParams>,
    ) -> Result<CallToolResult, McpError> {
        mako_service::mcp::answer(
            crate::reads::versorgung(
                &self.state.pool,
                &self.state.tenant,
                &p.malo_id,
                Some(&p.at),
            )
            .await,
        )
    }
}

#[prompt_router]
impl MdmdMcpHandler {
    #[prompt(
        name = "lookup-malo",
        description = "Step-by-step: query and interpret a Marktlokation record"
    )]
    async fn lookup_malo_prompt(&self) -> Vec<PromptMessage> {
        vec![
            PromptMessage::new_text(
                Role::User,
                "How do I look up and interpret a Marktlokation (MaLo) in marktd?",
            ),
            PromptMessage::new_text(
                Role::Assistant,
                "1. Use `get_malo` with the 11-digit malo_id.\n                 2. Key fields to check:\n                    - netzebene: BO4E Netzebene — HSS/HSP/MSP/NSP, the *_UMSP transformation levels, or HD/MD/ND for Gas; determines NNE tariff tier\n                    - bilanzierungsgebiet: Bilanzierungsgebiet-EIC (required for UTILMD)\n                    - energierichtung: EINSP (Einspeisung — feeds the grid, a generating MaLo) or AUSSP (Ausspeisung — draws from it, a consuming MaLo)\n                    - sparte: STROM or GAS\n                    - gasqualitaet: H_GAS or L_GAS (Gas only)\n\n                 3. Use `get_versorgungsstatus` to check if the MaLo is currently supplied.\n                 4. Use `get_nb_contract` to find the active network contract (billing_schedule, RLM/SLP).",
            ),
        ]
    }

    #[prompt(
        name = "investigate-supply-gap",
        description = "Step-by-step: investigate a supply gap or VersorgungsStatus anomaly"
    )]
    async fn investigate_supply_gap_prompt(&self) -> Vec<PromptMessage> {
        vec![
            PromptMessage::new_text(
                Role::User,
                "A MaLo shows an unexpected VersorgungsStatus. How do I investigate?",
            ),
            PromptMessage::new_text(
                Role::Assistant,
                "1. `get_versorgungsstatus` — compare current vs expected status.\n\
                 2. `get_versorgungsstatus_history` — see all transitions with timestamps.\n\
                 3. `get_correlation` with erp_order_id — find the triggering process.\n\
                 4. `get_rollenzuordnung` — verify NB/MSB/LF role assignments are current.\n\
                 5. Status Unbeliefert means no active Liefervertrag — check:\n\
                    - Was UTILMD 55001 (Lieferbeginn) sent and APERAK received?\n\
                    - Was 55002 (NB-Bestätigung Anmeldung) received from NB?\n\
                    - Did processd update VersorgungsStatus on process.completed?\n\
                 6. Fix: re-trigger via processd POST /api/v1/start-supply.",
            ),
        ]
    }

    #[prompt(
        name = "versorgungswechsel-tracking",
        description = "Track a Lieferantenwechsel (supplier switch) end-to-end across marktd + makod"
    )]
    async fn versorgungswechsel_prompt(&self) -> Vec<PromptMessage> {
        vec![
            PromptMessage::new_text(
                Role::User,
                "How do I track a Lieferantenwechsel (GPKE supplier switch) end-to-end?",
            ),
            PromptMessage::new_text(
                Role::Assistant,
                "## GPKE Lieferantenwechsel Tracking (UTILMD 55001–55009)\n\n\
                 1. `get_malo` — confirm malo_id, sparte=STROM, bilanzierungsgebiet (needed for UTILMD)\n\
                 2. `get_versorgungsstatus` — check lf_mp_id_next and lf_next_lieferbeginn\n\
                    - lf_mp_id_next set = Anmeldung in flight (55001 received by NB)\n\
                    - lf_mp_id set = Beliefert (55002 Bestätigung received)\n\
                 3. `get_correlation` by process_id — see workflow_name=gpke-supplier-change, status=RUNNING/COMPLETED\n\
                 4. `get_versorgungsstatus_history` — review full transition timeline\n\
                 5. `get_rollenzuordnung` — verify new LF role assignment valid_from matches Lieferbeginn\n\
                 6. `get_nb_contract` — confirm NB contract valid_from ≤ Lieferbeginn\n\n\
                 GPKE deadlines: the APERAK within 45 minutes; the NB's answer 55002/55003 by the Frist `mako_fristen::antwort` catalogues for 55001 (makod `get_process` shows it).\n\
                 APERAK 45-min deadline is enforced by makod automatically.",
            ),
        ]
    }

    #[prompt(
        name = "grid-topology",
        description = "Investigate grid topology: MaLo → MeLo → NeLo → rollenzuordnung chains"
    )]
    async fn grid_topology_prompt(&self) -> Vec<PromptMessage> {
        vec![
            PromptMessage::new_text(
                Role::User,
                "How do I understand the grid topology for a MaLo in marktd?",
            ),
            PromptMessage::new_text(
                Role::Assistant,
                "## Grid Topology Investigation\n\n\
                 1. `get_malo` — start with malo_id; check sparte, netzebene, bilanzierungsgebiet, regelzone\n\
                 2. `get_rollenzuordnung` — temporal role chain:\n\
                    - NB (or GNB for Gas): grid operator\n\
                    - MSB: Messstellenbetreiber (meter operator)\n\
                    - LF/LFG: active supplier\n\
                 3. `get_melo` — get the MeLo linked to this MaLo:\n\
                    - netzebene_messung: where the meter is physically connected\n\
                    - standorteigenschaften: for Redispatch 2.0 Stammdaten\n\
                    - regelzone: for MABIS IFTSTA routing (→ ÜNB)\n\
                 4. For §14a EnWG steuerbare Ressourcen: `get_steuerbare_ressource`\n\
                 5. For MSB device info: `get_technische_ressource` (smart meter, generation unit)\n\
                 6. lokationszuordnungen (the graph edges): GET /api/v1/malos/{id}/lokationen\n\
                    returns BFS-traversal of all linked MaLo/MeLo/NeLo nodes.",
            ),
        ]
    }
}

#[tool_handler]
#[prompt_handler]
impl ServerHandler for MdmdMcpHandler {
    /// The revisions every mako MCP server speaks, not the SDK's set.
    fn supported_protocol_versions(
        &self,
    ) -> std::borrow::Cow<'static, [rmcp::model::ProtocolVersion]> {
        mako_service::mcp::supported_revisions()
    }

    fn get_info(&self) -> ServerConfig {
        InitializeResult::new(ServerCapabilities::builder().enable_tools().enable_prompts().build())
            .with_server_info(Implementation::new("marktd", env!("CARGO_PKG_VERSION")))
            .with_instructions(
                "# marktd — Master Data Management\n\
             \n\
             Provides MaLo/MeLo master data, trading partner registry, NNE price sheets, supply status, and grid topology.\n\
             \n\
             ## Tools (22)\n\
             - `get_malo` — read a MaLo by 11-digit ID (sparte, netzebene, bilanzierungsmethode, regelzone, full BO4E data)\n\
             - `list_malo` — list/filter MaLos by sparte, bilanzierungsmethode, netzebene\n\
             - `get_melo` — read a MeLo by ID (netzebene_messung, regelzone, standorteigenschaften)\n\
             - `get_melo_standorteigenschaften` — Redispatch 2.0 site properties for a MeLo\n\
             - `list_partners` — list registered trading partners (MP-ID, AS4 endpoint, Geschaeftspartner)\n\
             - `get_partner` — read a single trading partner by MP-ID\n\
             - `partner_namen` — names of up to 200 partners by MP-ID, in one read\n\
             - `get_preisblatt` — read the PreisblattNetznutzung for an NB (used by invoicd for § 147 AO / GoBD)\n\
             - `get_versorgungsstatus` — read VersorgungsStatus (Beliefert/Unbeliefert/…) for a MaLo\n\
             - `get_versorgungsstatus_history` — full supply state transition history for a MaLo\n\
             - `get_versorgung_at` — point-in-time VersorgungsStatus for a MaLo on a given date\n\
             - `get_lokationsbuendel` — the Lokationsbündel of a MaLo on a Stichtag (objects, edges, Zähler, NB Angaben)\n\
             - `get_rollenzuordnung` — temporal NB/MSB/LF role assignments for a MaLo\n\
             - `get_nb_contract` — active NB network contract (netzebene, billing_schedule, RLM/SLP)\n\
             - `get_correlation` — look up a process correlation by process_id or erp_order_id\n\
             - `list_pricat_versions` — PRICAT 27003 version history for an NB\n\
             - `get_nb_energiemix` — §42 EnWG annual grid-area renewable mix for an NB\n\
             - `list_referenzreihen` — published figures billing reads, with source, licence and newest value\n\
             - `get_referenzwert` — one Referenzreihe value as known at `stand`, or `referenzwert_fehlt`\n\
             - `get_technische_ressource` — smart meter / generation unit by TR-ID\n\
             - `get_steuerbare_ressource` — §14a EnWG controllable load + Konfigurationsprodukte by SR-ID\n\
             \n\
             ## Prompts (4)\n\
             `lookup-malo`, `investigate-supply-gap`, `versorgungswechsel-tracking`, `grid-topology`\n\
             \n\
             All access is scoped to this deployment's tenant. Cross-tenant access is denied by Cedar ABAC.\n\
             § 6a EnWG Informatorisches Unbundling: LF actors must not access NB-private endpoints.",
            )
    }
}

// ── Auth middleware ───────────────────────────────────────────────────────────

/// The Cedar action a `tools/call` must clear beyond `use-mcp`: a shared read
/// authorizes as its REST twin does, so a caller the policy keeps from
/// `GET /api/v1/versorgung/…` cannot read the same answer through MCP.
fn tool_action(body: &[u8]) -> Option<&'static str> {
    let v: serde_json::Value = serde_json::from_slice(body).ok()?;
    if v.get("method")?.as_str()? != "tools/call" {
        return None;
    }
    match v.get("params")?.get("name")?.as_str()? {
        "get_versorgung_at" | "get_versorgungsstatus_history" => Some("read-versorgungsstatus"),
        "get_lokationsbuendel" => Some("read-utilmd-stammdaten"),
        "list_webhook_endpoints" | "list_webhook_deliveries" => {
            Some(mako_service::subscriptions::MANAGE)
        }
        _ => None,
    }
}

async fn mcp_auth_middleware(
    axum::extract::State(state): axum::extract::State<Arc<MdmdMcpState>>,
    request: axum::extract::Request,
    next: Next,
) -> axum::response::Response {
    use axum::response::IntoResponse as _;
    const MAX_MCP_BODY: usize = 1024 * 1024;
    let (parts, body) = request.into_parts();
    let Ok(bytes) = axum::body::to_bytes(body, MAX_MCP_BODY).await else {
        return mako_service::ApiError::payload_too_large(format!(
            "MCP request body exceeds {MAX_MCP_BODY} bytes"
        ))
        .into_response();
    };
    if let Some(action) = tool_action(&bytes)
        && let Err(resp) = state.auth.authorize(&parts.headers, action)
    {
        return resp;
    }
    let request = axum::extract::Request::from_parts(parts, axum::body::Body::from(bytes));
    state.auth.authenticate(request, next).await
}

// ── Router ────────────────────────────────────────────────────────────────────

/// Build the `/mcp` Axum router for `marktd`.
pub fn router(state: Arc<MdmdMcpState>, _shutdown: CancellationToken) -> Router {
    let config = StreamableHttpServerConfig::default()
        .with_sse_keep_alive(Some(std::time::Duration::from_secs(30)));

    let mcp_service = mako_service::mcp::service(
        {
            let state = state.clone();
            move || Ok(MdmdMcpHandler::new(state.clone()))
        },
        config,
    );

    Router::new()
        .route_service("/mcp", mcp_service)
        // `route_layer`: the auth runs on `/mcp` alone. A `layer` would also
        // wrap the fallback this router brings into the merge, so every
        // unrouted path of the service would answer 401 instead of 404.
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            mcp_auth_middleware,
        ))
}

#[cfg(test)]
mod contract_tests {
    use super::*;

    /// The served tool contract is the committed `mcp.snapshot.json`
    /// (`BLESS_MCP_SNAPSHOT=1` rewrites it); the Desk generates its types from it.
    #[test]
    fn the_tool_contract_matches_the_snapshot() {
        let tools: Vec<serde_json::Value> = MdmdMcpHandler::tool_router()
            .list_all()
            .iter()
            .map(serde_json::to_value)
            .collect::<Result<_, _>>()
            .expect("tools serialize");
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("mcp.snapshot.json");
        if let Err(e) = mako_service::mcp_snapshot::compare(&tools, &path) {
            panic!("{e}");
        }
    }

    fn tools() -> Vec<rmcp::model::Tool> {
        MdmdMcpHandler::tool_router().list_all()
    }

    fn zuordnung() -> crate::reads::Zuordnung {
        crate::reads::Zuordnung {
            lf_mp_id: "9900000000003".into(),
            prozent: "100".into(),
            tranche_id: None,
            status: crate::reads::Zuordnungsstatus::Aktiv,
            zuordnungsbeginn: Some("2026-01-01".into()),
            zuordnungsende: None,
            received_at: None,
            process_id: Some("0195f3c4-7a1e-7c3e-9d1f-2b3c4d5e6f70".into()),
        }
    }

    /// `get_versorgung_at` answers the type `GET /api/v1/versorgung/{malo_id}`
    /// documents, and a sample of it satisfies the declared schema.
    #[tokio::test]
    async fn get_versorgung_at_is_typed_and_shared_with_rest() {
        use mako_service::mcp::conformance::{assert_rest_twin, assert_structured_output};
        let sample = crate::reads::VersorgungsStatusResponse {
            unmeasured_applications: vec![],
            malo_id: "51238696012".into(),
            lieferstatus: crate::reads::Lieferstatus::Ersatzversorgung,
            zuordnungen: vec![zuordnung()],
            lf_mp_id: Some("9900000000003".into()),
            lf_mp_id_next: None,
            lf_next_lieferbeginn: None,
            lieferbeginn: Some("2026-01-01".into()),
            lieferende: None,
            msb_mp_id: None,
            nb_mp_id: "9900000000001".into(),
            eog_seit: Some("2026-10-01".into()),
            last_process_id: None,
            updated_at: "2026-10-01T04:12:00Z".into(),
            version: 3,
        };
        let tools = tools();
        assert_structured_output(
            &tools,
            "get_versorgung_at",
            &serde_json::to_value(sample).expect("serializes"),
        );
        assert_rest_twin(
            &tools,
            "get_versorgung_at",
            &crate::openapi::document(),
            "/api/v1/versorgung/{malo_id}",
        );
    }

    #[tokio::test]
    async fn get_versorgungsstatus_history_is_typed_and_shared_with_rest() {
        use mako_service::mcp::conformance::{assert_rest_twin, assert_structured_output};
        let sample = crate::reads::VersorgungsStatusHistorie {
            items: vec![crate::reads::VersorgungsStatusHistoryResponse {
                unmeasured_applications: vec![],
                id: 7,
                malo_id: "51238696012".into(),
                lieferstatus: crate::reads::Lieferstatus::Beliefert,
                zuordnungen: vec![zuordnung()],
                lieferende: None,
                msb_mp_id: Some("9900000000004".into()),
                nb_mp_id: "9900000000001".into(),
                last_process_id: None,
                version: 2,
                valid_from: "2025-12-31T23:00:00Z".into(),
            }],
            total: 1,
            page: 0,
            size: 50,
        };
        let tools = tools();
        assert_structured_output(
            &tools,
            "get_versorgungsstatus_history",
            &serde_json::to_value(sample).expect("serializes"),
        );
        assert_rest_twin(
            &tools,
            "get_versorgungsstatus_history",
            &crate::openapi::document(),
            "/api/v1/versorgung/{malo_id}/history",
        );
    }

    #[tokio::test]
    async fn get_lokationsbuendel_is_typed_and_shared_with_rest() {
        use crate::reads::{
            Angaben, Granularitaet, Kante, Lokationsbuendel, Nna, Obis, Objekt, Objekttyp,
            Register, Verfahren, Zaehler,
        };
        use mako_service::mcp::conformance::{assert_rest_twin, assert_structured_output};
        let melo = "DE00056266802AO6G56M11SN51G21M24S";
        let sample = Lokationsbuendel {
            malo_id: "51238696012".into(),
            stichtag: "2026-11-01".into(),
            energierichtung: Some("AUSSP".into()),
            lokationsbuendelcodes: vec!["9992000000026".into()],
            objekte: vec![
                Objekt {
                    typ: Objekttyp::Malo,
                    id: "51238696012".into(),
                    objektcode: Some("9992000001016".into()),
                },
                Objekt {
                    typ: Objekttyp::Melo,
                    id: melo.into(),
                    objektcode: None,
                },
            ],
            zuordnungen: vec![Kante {
                von_id: melo.into(),
                von_typ: Objekttyp::Melo,
                nach_id: "51238696012".into(),
                nach_typ: Objekttyp::Malo,
                valid_from: Some("2026-01-01".into()),
                valid_to: None,
            }],
            angaben: Some(Angaben {
                valid_from: "2026-01-01".into(),
                valid_to: None,
                uenb_mp_id: Some("9900000000002".into()),
                technische_einrichtungen: Some(false),
                standardlastprofil: Some("H0".into()),
                profilverfahren: Some(Verfahren::Synthetisch),
                nna_positionen: vec![Nna {
                    artikel_id: "9990001000053".into(),
                    zu_abschlag_prozent: "-2.5".into(),
                }],
                obis: vec![Obis {
                    obis_kennzahl: "1-0:1.8.0".into(),
                    verwendungszweck_nb: Some("Z84".into()),
                    verwendungszweck_lf: None,
                    verwendungszweck_uenb: None,
                    wertegranularitaet: Some(Granularitaet::Jaehrlich),
                }],
                register: vec![Register {
                    zaehler_id: "Z1".into(),
                    obis_kennzahl: "1-0:1.8.0".into(),
                    wertegranularitaet: Granularitaet::Monatlich,
                }],
            }),
            zaehler: vec![Zaehler {
                melo_id: melo.into(),
                zaehler_id: "Z1".into(),
                zaehlertyp_spezifikation: Some("MME_STANDARD".into()),
            }],
        };
        let tools = tools();
        assert_structured_output(
            &tools,
            "get_lokationsbuendel",
            &serde_json::to_value(sample).expect("serializes"),
        );
        assert_rest_twin(
            &tools,
            "get_lokationsbuendel",
            &crate::openapi::document(),
            "/api/v1/malos/{id}/lokationsbuendel",
        );
    }

    /// A shared read authorizes as its REST twin; every other tool needs only
    /// `use-mcp`.
    #[test]
    fn a_shared_read_authorizes_with_its_rest_action() {
        let call = |name: &str| {
            serde_json::to_vec(&serde_json::json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": name, "arguments": {} }
            }))
            .expect("serializes")
        };
        assert_eq!(
            tool_action(&call("get_versorgung_at")),
            Some("read-versorgungsstatus")
        );
        assert_eq!(
            tool_action(&call("get_versorgungsstatus_history")),
            Some("read-versorgungsstatus")
        );
        assert_eq!(
            tool_action(&call("get_lokationsbuendel")),
            Some("read-utilmd-stammdaten")
        );
        for tool in ["list_webhook_endpoints", "list_webhook_deliveries"] {
            assert_eq!(tool_action(&call(tool)), Some("manage-subscription"));
        }
        assert_eq!(tool_action(&call("get_malo")), None);
        assert_eq!(tool_action(br#"{"method":"tools/list"}"#), None);
    }

    /// `list_webhook_endpoints` and `list_webhook_deliveries` answer with the
    /// shape their REST twins document.
    #[tokio::test]
    async fn the_webhook_tools_are_twins_of_the_rest_reads() {
        let tools = tools();
        let doc = crate::openapi::document();
        mako_service::mcp::conformance::assert_rest_twin(
            &tools,
            "list_webhook_endpoints",
            &doc,
            "/api/v1/webhooks/endpoints",
        );
        mako_service::mcp::conformance::assert_rest_twin(
            &tools,
            "list_webhook_deliveries",
            &doc,
            "/api/v1/webhooks/endpoints/{id}/deliveries",
        );
    }

    /// A partner is named by its display name, else by its Geschäftspartner's
    /// `name1`; a blank one is no name, so the caller falls back to its own.
    #[test]
    fn a_partner_is_named_by_display_name_then_name1() {
        let gp = serde_json::json!({ "name1": "Stadtwerke Musterstadt" });
        assert_eq!(
            partner_name(Some("SWM Netz".to_owned()), &gp).as_deref(),
            Some("SWM Netz")
        );
        assert_eq!(
            partner_name(Some("  ".to_owned()), &gp).as_deref(),
            Some("Stadtwerke Musterstadt")
        );
        assert_eq!(partner_name(None, &serde_json::json!({})), None);
    }
}
