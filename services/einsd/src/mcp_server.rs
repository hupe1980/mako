//! MCP server for `einsd` — Einspeiser Registry + EEG/KWKG Settlement.
//!
//! ## Tools (19)
//!
//! | Tool | Description |
//! |---|---|
//! | `list_plants` | List EEG/KWKG plants (filterable by malo_id, erzeugungsart, status) |
//! | `get_plant` | Get a single plant by TechnischeRessource ID |
//! | `list_expiring` | Plants with Förderung ending within N days |
//! | `list_settlements` | Settlement history for a plant, corrections marked as such |
//! | `lookup_verguetungssatz` | Look up the applicable EEG/KWKG tariff rate (DB) |
//! | `lookup_statutory_rate` | Look up EEG rate from static tables (Solarpaket I 2024) |
//! | `trigger_settle` | Settle one plant for a month — the same path REST and the worker take |
//! | `list_unsettled_plants` | Plants not yet settled for a given month |
//! | `get_epex_monthly_price` | Look up stored EPEX Spot monthly average |
//! | `import_epex_monthly_price` | Store/update EPEX Spot monthly average price |
//! | `import_marktwert` | Store/update an Anlage 1 Nr. 3/4 Marktwert in its own series (ÜNB) |
//! | `get_compliance_status` | Every §52 Abs. 1 violation einsd derives, priced with the engine's Abs. 2/3/5 rules |
//! | `list_plants_without_mastr` | Plants not registered in MaStR (§52 Abs. 1 Nr. 11 EEG 2023) |
//! | `check_einspeiseverguetung_anspruch` | Plants >100 kW on an Einspeisevergütung model — no §21 Abs. 1 Satz 1 Nr. 1 claim |
//! | `check_sect44b_quota` | Check §44b biogas annual 45%-cap quota status |
//! | `get_settlement_state_history` | § 147 AO / GoBD audit trail of settlement state transitions |
//! | `get_marktwert` | Look up a stored Anlage 1 Marktwert in one of its two series |
//! | `get_aw_reduktionen` | What is cutting a plant's anzulegender Wert on a given day (§§53b–54) |
//! | `explain_settlement` | The stored receipt's positions, each with its legal basis |
//!
//! `get_plant`, `list_expiring`, `list_settlements`, `list_unsettled_plants`,
//! `list_plants_without_mastr` and `explain_settlement` are shared reads
//! (`crate::reads`): each calls the function its documented REST route calls,
//! declares that answer type as its output schema, and clears the route's
//! Cedar action. `mcp.snapshot.json` and `openapi.json` pin the two contracts.
//!
//! Money and energy cross this surface as exact decimals ([`DecimalArg`]), not
//! `f64`: a rate that reaches a legally binding Gutschrift must not have passed
//! through binary floating point on the way.
//!
//! ## Prompts (6)
//!
//! `register-eeg-plant`, `settle-monthly`, `check-foerderung-expiry`,
//! `ausschreibung-workflow`, `post-eeg-transition`, `anlagenerweiterung`

use std::sync::Arc;

use axum::{
    Router,
    middleware::{self, Next},
    response::IntoResponse,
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
use serde::Deserialize;
use sqlx::PgPool;
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
pub struct EinsdMcpState {
    pub pool: PgPool,
    pub tenant: String,
    pub auth: mako_service::mcp_auth::McpAuth,
    /// Needed to emit `de.mako.eeg.settlement.*` CloudEvents from `trigger_settle`.
    ///
    /// A settlement run through MCP creates the same payment obligation as one
    /// through REST, so it has to notify accountingd and the ERP the same way.
    pub cfg: std::sync::Arc<crate::config::EinsdConfig>,
    pub http_client: std::sync::Arc<reqwest::Client>,
}

// ── Money and quantity over the wire ──────────────────────────────────────────

/// A decimal quantity accepted as a JSON **string** or number.
///
/// EEG amounts are `rust_decimal::Decimal` and never `f64`: a rate on a legally
/// binding Gutschrift must not pass through binary floating point, and 0,1 ct/kWh
/// has no exact `f64`.
///
/// A string is the lossless form and what the schema asks for; a JSON number is
/// also accepted, parsed from its own decimal text rather than through `f64`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DecimalArg(pub rust_decimal::Decimal);

impl<'de> Deserialize<'de> for DecimalArg {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        use serde::de::Error as _;
        let v = serde_json::Value::deserialize(d)?;
        let text = match &v {
            serde_json::Value::String(s) => s.clone(),
            serde_json::Value::Number(n) => n.to_string(),
            other => {
                return Err(D::Error::custom(format!(
                    "expected a decimal as a string or number, got {other}"
                )));
            }
        };
        text.trim()
            .parse()
            .map(DecimalArg)
            .map_err(|e| D::Error::custom(format!("invalid decimal `{text}`: {e}")))
    }
}

impl JsonSchema for DecimalArg {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "Decimal".into()
    }
    fn json_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({
            "type": ["string", "number"],
            "description": "An exact decimal. Prefer a string (\"8.11\") — a JSON number \
                            is accepted but a client that formats it as a float may \
                            already have lost precision.",
        })
    }
}

impl From<DecimalArg> for rust_decimal::Decimal {
    fn from(d: DecimalArg) -> Self {
        d.0
    }
}

impl serde::Serialize for DecimalArg {
    /// Serialised as a string, for the same reason it is parsed from one.
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.0.to_string())
    }
}

impl std::fmt::Display for DecimalArg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

// ── Parameter types ───────────────────────────────────────────────────────────

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ListPlantsParams {
    pub malo_id: Option<String>,
    pub erzeugungsart: Option<String>,
    pub status: Option<String>,
    /// Max results (default 50, max 200).
    pub limit: Option<u32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct GetPlantParams {
    pub tr_id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ListExpiringParams {
    /// Horizon in days (default 180).
    pub days: Option<u32>,
    /// At most this many plants (default 50, at most 200).
    pub limit: Option<u32>,
    /// The `weiter` of the previous page.
    pub nach: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ListSettlementsParams {
    pub tr_id: String,
    /// Abrechnungsjahr to filter on, e.g. 2026. Omit for every year.
    pub year: Option<i16>,
    /// Abrechnungsmonat to filter on, 1-12. Omit for every month.
    pub month: Option<i16>,
    /// Max results (default 24, max 200).
    pub limit: Option<u32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct LookupParams {
    pub erzeugungsart: String,
    pub leistung_kwp: DecimalArg,
    /// ISO-8601 commissioning date YYYY-MM-DD.
    pub inbetriebnahme: String,
    /// UEBERSCHUSS (default) | VOLLEINSPEISUNG (§48 Abs. 2a bonus) | KWK_ZUSCHLAG.
    /// The two solar forms differ by several ct/kWh.
    pub verguetungsform: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct TriggerSettleParams {
    pub tr_id: String,
    pub billing_year: i16,
    pub billing_month: i16,
    /// Override kWh. When absent, fetched from edmd.
    pub einspeisemenge_kwh: Option<DecimalArg>,
    /// Override the market reference ct/kWh. When absent, the stored monthly
    /// average is used (a Anlage 1 Marktwert may still supersede it).
    pub epex_avg_ct_kwh: Option<DecimalArg>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ListUnsettledParams {
    pub billing_year: i16,
    pub billing_month: i16,
    /// At most this many plants (default 50, at most 200).
    pub limit: Option<u32>,
    /// The `weiter` of the previous page.
    pub nach: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct EpexPriceMcpParams {
    pub billing_year: i16,
    pub billing_month: i16,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ImportEpexPriceParams {
    pub billing_year: i16,
    pub billing_month: i16,
    /// Monthly average EPEX Spot Day-Ahead price in ct/kWh.
    pub avg_ct_kwh: DecimalArg,
    /// Source description (e.g. "netztransparenz.de", "smard.de", "manual").
    pub source: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct LookupStatutoryRateParams {
    /// Technology: SOLAR_AUFDACH | SOLAR_FREIFLAECHE | WIND_ONSHORE | BIOMASSE | KWKG
    pub erzeugungsart: String,
    /// Installed capacity in kWp (or kW_el for KWKG).
    pub leistung_kwp: DecimalArg,
    /// EEG law year: 2017, 2021, 2023, or 2024 (Solarpaket I).
    pub eeg_year: i16,
    /// Inbetriebnahme date (`YYYY-MM-DD`) — **required for solar**. The §49
    /// degression steps on 1 February and 1 August, so a year alone does not
    /// determine a solar rate.
    pub inbetriebnahme: Option<String>,
    /// VOLLEINSPEISUNG or UEBERSCHUSSEINSPEISUNG (solar only; default: UEBERSCHUSS).
    pub messkonzept: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ImportMarktwertParams {
    pub billing_year: i16,
    /// `MONATSMARKTWERT` (Anlage 1 Nr. 3) or `JAHRESMARKTWERT` (Nr. 4).
    pub art: String,
    /// Required for a Monatsmarktwert; must be absent for a Jahresmarktwert,
    /// which is one figure per year.
    pub billing_month: Option<i16>,
    /// Technology type matching erzeugungsart column values, e.g. WIND_ONSHORE,
    /// SOLAR_AUFDACH, SOLAR_FREIFLAECHE, BIOMASSE, BIOGAS, WASSERKRAFT, or DEFAULT.
    pub erzeugungsart: String,
    /// The energieträgerspezifische Marktwert in ct/kWh, published by the ÜNB at
    /// netztransparenz.de.
    pub avg_ct_kwh: DecimalArg,
    /// An ÜNB running estimate rather than the binding figure. Only a
    /// Jahresmarktwert can be one; it is ignored for a Monatsmarktwert.
    #[serde(default)]
    pub vorlaeufig: bool,
    /// Source description (e.g. "netztransparenz.de", "manual").
    pub source: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct MarktwertLookupParams {
    pub billing_year: i16,
    /// `MONATSMARKTWERT` or `JAHRESMARKTWERT`.
    pub art: String,
    /// The month, for a Monatsmarktwert. Omitted for a Jahresmarktwert.
    pub billing_month: Option<i16>,
    /// Technology type or DEFAULT.
    pub erzeugungsart: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct AwReduktionenParams {
    /// TechnischeRessource ID of the plant.
    pub tr_id: String,
    /// Date to evaluate, ISO 8601 (`YYYY-MM-DD`). Defaults to today.
    pub on: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SettlementStateHistoryParams {
    /// TechnischeRessource ID of the plant.
    pub tr_id: String,
    /// Max results (default 50, max 200).
    pub limit: Option<u32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ExplainSettlementParams {
    /// TechnischeRessource ID of the plant.
    pub tr_id: String,
    /// Billing year (e.g. 2026).
    pub billing_year: i16,
    /// Billing month 1–12.
    pub billing_month: i16,
    /// Receipt whose positions to show; omit for the latest in the period.
    #[schemars(with = "Option<String>", extend("format" = "uuid"))]
    pub receipt_id: Option<uuid::Uuid>,
}

// ── Output types ──────────────────────────────────────────────────────────────
//
// The shared reads' answers live in `crate::reads`, beside the REST routes that
// serve the same types.

pub use crate::reads::{
    Abrechnungen, AbrechnungsErklaerung, Abrechnungsposition, AnlageOhneMastr, AnlageZeile,
    AnlagenOhneMastr, AuslaufendeAnlagen, UnabgerechneteAnlagen,
};

// ── Handler ───────────────────────────────────────────────────────────────────

#[derive(Clone)]
pub struct EinsdMcpHandler {
    state: Arc<EinsdMcpState>,
    #[expect(
        dead_code,
        reason = "rmcp's `#[tool_handler]` / `#[prompt_handler]` call `Self::tool_router()` / `Self::prompt_router()` per request; the stored router is never read"
    )]
    tool_router: ToolRouter<EinsdMcpHandler>,
    #[expect(
        dead_code,
        reason = "rmcp's `#[tool_handler]` / `#[prompt_handler]` call `Self::tool_router()` / `Self::prompt_router()` per request; the stored router is never read"
    )]
    prompt_router: PromptRouter<EinsdMcpHandler>,
}

#[tool_router]
impl EinsdMcpHandler {
    #[must_use = "invalid tool authority must prevent startup"]
    pub(crate) fn validate_tools() -> anyhow::Result<()> {
        mako_service::mcp::read_tools::validate_authority(Self::tool_router().list_all())?;
        Ok(())
    }

    fn new(state: Arc<EinsdMcpState>) -> Self {
        Self {
            state,
            tool_router: Self::tool_router(),
            prompt_router: Self::prompt_router(),
        }
    }

    #[tool(
        description = "The operator policy and posture this einsd deployment runs under: each [policy] setting (e.g. sect52_aufrechnung) with its value, whether it was set or defaulted, and the primary source of the value. Read-only; a setting changes only by editing the config and restarting.",
        meta = mako_service::mcp::read_meta(),
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn get_policy(&self) -> Result<CallToolResult, McpError> {
        ContentBlock::json(serde_json::to_value(self.state.cfg.policy_report()).unwrap_or_default())
            .map(|b| CallToolResult::success(vec![b]))
            .map_err(|e| McpError::internal_error(e.message, None))
    }

    #[tool(
        description = "List EEG/KWKG plants. Filter by malo_id, erzeugungsart (SOLAR/WIND_ONSHORE/KWKG/etc.), or status (aktiv/abgemeldet/foerderung_beendet/repowered).",
        meta = mako_service::mcp::read_meta(),
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn list_plants(
        &self,
        Parameters(params): Parameters<ListPlantsParams>,
    ) -> Result<CallToolResult, McpError> {
        use crate::pg::{AnlagenQuery, list_anlagen};
        let q = AnlagenQuery {
            malo_id: params.malo_id,
            erzeugungsart: params.erzeugungsart,
            settlement_model: None,
            status: params.status,
            limit: Some(i64::from(params.limit.unwrap_or(50).min(200))),
        };
        match list_anlagen(&self.state.pool, &self.state.tenant, &q).await {
            Ok(p) => ContentBlock::json(serde_json::to_value(p).unwrap_or_default())
                .map(|b| CallToolResult::success(vec![b]))
                .map_err(|e| McpError::internal_error(e.message, None)),
            Err(e) => Err(McpError::internal_error(e.to_string(), None)),
        }
    }

    #[tool(
        description = "Get a single EEG/KWKG plant by TechnischeRessource ID (tr_id). Returns all fields including settlement model, Vergütungssatz, Förderendedatum, and KWKG data.",
        meta = mako_service::mcp::read_meta(),
        annotations(read_only_hint = true, open_world_hint = false),
        output_schema = rmcp::handler::server::tool::schema_for_output::<crate::pg::AnlageRow>()
    )]
    async fn get_plant(
        &self,
        Parameters(params): Parameters<GetPlantParams>,
    ) -> Result<CallToolResult, McpError> {
        mako_service::mcp::answer(
            crate::reads::get_plant(&self.state.pool, &self.state.tenant, &params.tr_id).await,
        )
    }

    #[tool(
        description = "List plants whose EEG/KWKG Foerderung ends within the given days (default 180). Use to trigger early notification and plan Post-EEG transitions. `gesamt` counts every match; page with `nach` = the previous page's `weiter`.",
        meta = mako_service::mcp::read_meta(),
        annotations(read_only_hint = true, open_world_hint = false),
        output_schema = rmcp::handler::server::tool::schema_for_output::<AuslaufendeAnlagen>()
    )]
    async fn list_expiring(
        &self,
        Parameters(params): Parameters<ListExpiringParams>,
    ) -> Result<CallToolResult, McpError> {
        let q = crate::reads::HorizonQuery {
            days: params.days.map(|d| i32::try_from(d).unwrap_or(i32::MAX)),
            limit: params.limit,
            nach: params.nach,
        };
        mako_service::mcp::answer(
            crate::reads::list_expiring(&self.state.pool, &self.state.tenant, &q).await,
        )
    }

    #[tool(
        description = "Monthly settlement history for a plant, optionally narrowed to one Abrechnungsjahr and/or Abrechnungsmonat. Returns settlement amount, kWh, status, due date, Gutschrift number and immutable rated-charge lines for each receipt.",
        meta = mako_service::mcp::read_meta(),
        annotations(read_only_hint = true, open_world_hint = false),
        output_schema = rmcp::handler::server::tool::schema_for_output::<Abrechnungen>()
    )]
    async fn list_settlements(
        &self,
        Parameters(params): Parameters<ListSettlementsParams>,
    ) -> Result<CallToolResult, McpError> {
        let q = crate::reads::SettlementsQuery {
            year: params.year,
            month: params.month,
            limit: params.limit.map(i64::from),
        };
        mako_service::mcp::answer(
            crate::reads::list_settlements(&self.state.pool, &self.state.tenant, &params.tr_id, &q)
                .await,
        )
    }

    #[tool(
        description = "Look up the applicable EEG or KWKG Verguetungssatz (tariff rate ct/kWh) for a commissioning date and capacity. The rate is fixed at commissioning for the full 20-year Foerderdauer.",
        meta = mako_service::mcp::read_meta(),
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn lookup_verguetungssatz(
        &self,
        Parameters(params): Parameters<LookupParams>,
    ) -> Result<CallToolResult, McpError> {
        use crate::pg::lookup_verguetungssatz;
        let kwp = params.leistung_kwp.into();
        match lookup_verguetungssatz(
            &self.state.pool,
            &params.erzeugungsart,
            params.verguetungsform.as_deref().unwrap_or("UEBERSCHUSS"),
            kwp,
            &params.inbetriebnahme,
        )
        .await
        {
            Ok(rate) => ContentBlock::json(serde_json::json!({
                "erzeugungsart": params.erzeugungsart,
                "leistung_kwp": params.leistung_kwp,
                "inbetriebnahme": params.inbetriebnahme,
                "verguetungssatz_ct_kwh": rate,
                "foerderendedatum_approx": format!("~20 years from {}", params.inbetriebnahme),
            }))
            .map(|b| CallToolResult::success(vec![b]))
            .map_err(|e| McpError::internal_error(e.message, None)),
            Err(e) => Err(McpError::internal_error(e.to_string(), None)),
        }
    }

    // ── Settlement ────────────────────────────────────────────────────────────

    #[tool(
        description = "Trigger monthly EEG/KWKG settlement for one plant. Idempotent. \
        Runs the same path as the REST endpoint and the monthly worker, so the amount does \
        not depend on which one triggered it: Einspeisemenge from edmd, market price from the \
        store, and the §51/§51a figures derived from the ¼h feed-in against the EPEX spot \
        curve, unless supplied. Emits de.mako.eeg.verguetung.berechnet or \
        de.mako.eeg.marktpraemie.berechnet. KWKG hour-limit enforcement is automatic.",
        meta = mako_service::mcp::approval_meta(),
        annotations(read_only_hint = false)
    )]
    async fn trigger_settle(
        &self,
        Parameters(params): Parameters<TriggerSettleParams>,
    ) -> Result<CallToolResult, McpError> {
        // The same path REST, batch and the worker take, so an agent settling a
        // plant gets the identical amount — edmd auto-fetch and §51 included.
        let result = crate::settle::settle_by_tr_id(
            &self.state.pool,
            &self.state.cfg,
            &self.state.http_client,
            &params.tr_id,
            params.billing_year,
            params.billing_month,
            crate::settle::SettleRequest {
                einspeisemenge_kwh: params.einspeisemenge_kwh.map(Into::into),
                epex_avg_ct_kwh: params.epex_avg_ct_kwh.map(Into::into),
                ..Default::default()
            },
        )
        .await
        .map_err(|e| {
            // A state-aid refusal is the plant's or period's state, not a fault.
            if crate::settle::is_refusal(&e) {
                McpError::invalid_params(format!("{e:#}"), None)
            } else {
                McpError::internal_error(format!("{e:#}"), None)
            }
        })?
        .ok_or_else(|| {
            McpError::invalid_params(format!("plant {} not found", params.tr_id), None)
        })?;

        ContentBlock::json(serde_json::to_value(&result).unwrap_or_default())
            .map(|b| CallToolResult::success(vec![b]))
            .map_err(|e| McpError::internal_error(e.message, None))
    }

    #[tool(
        description = "List active plants NOT yet settled for the given billing month. \
        Use to preview before POST /api/v1/settle/{year}/{month} batch run. `gesamt` counts every \
        match; page with `nach` = the previous page's `weiter`.",
        meta = mako_service::mcp::read_meta(),
        annotations(read_only_hint = true, open_world_hint = false),
        output_schema = rmcp::handler::server::tool::schema_for_output::<UnabgerechneteAnlagen>()
    )]
    async fn list_unsettled_plants(
        &self,
        Parameters(params): Parameters<ListUnsettledParams>,
    ) -> Result<CallToolResult, McpError> {
        mako_service::mcp::answer(
            crate::reads::list_unsettled_plants(
                &self.state.pool,
                &self.state.tenant,
                params.billing_year,
                params.billing_month,
                &crate::reads::PageQuery {
                    limit: params.limit,
                    nach: params.nach,
                },
            )
            .await,
        )
    }

    // ── EPEX price ────────────────────────────────────────────────────────────

    #[tool(
        description = "Look up the stored EPEX Spot Day-Ahead monthly average price (ct/kWh). \
        Read for a DIREKTVERMARKTUNG plant on the Monatsmarktwert whose Energietraeger has no own series.",
        meta = mako_service::mcp::read_meta(),
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn get_epex_monthly_price(
        &self,
        Parameters(params): Parameters<EpexPriceMcpParams>,
    ) -> Result<CallToolResult, McpError> {
        use crate::pg::fetch_epex_price;
        match fetch_epex_price(&self.state.pool, params.billing_year, params.billing_month).await {
            Ok(Some(price)) => ContentBlock::json(serde_json::json!({
                "billing_year": params.billing_year,
                "billing_month": params.billing_month,
                "avg_ct_kwh": price,
            }))
            .map(|b| CallToolResult::success(vec![b]))
            .map_err(|e| McpError::internal_error(e.message, None)),
            Ok(None) => Ok(CallToolResult::success(vec![ContentBlock::text(format!(
                "No EPEX price stored for {:04}-{:02}. \
                 Use import_epex_monthly_price or PUT /api/v1/epex-monthly/{}/{:02}. \
                 Source: netztransparenz.de or smard.de.",
                params.billing_year,
                params.billing_month,
                params.billing_year,
                params.billing_month,
            ))])),
            Err(e) => Err(McpError::internal_error(e.to_string(), None)),
        }
    }

    #[tool(
        description = "Store or update the EPEX Spot Day-Ahead monthly average price (ct/kWh). \
        Read for DIREKTVERMARKTUNG plants on the Monatsmarktwert; POST_EEG_SPOT settles on the Jahresmarktwert. Idempotent.",
        meta = mako_service::mcp::approval_meta(),
        annotations(read_only_hint = false)
    )]
    async fn import_epex_monthly_price(
        &self,
        Parameters(params): Parameters<ImportEpexPriceParams>,
    ) -> Result<CallToolResult, McpError> {
        use crate::pg::upsert_epex_price;
        let avg = params.avg_ct_kwh.into();
        let source = params.source.as_deref().unwrap_or("mcp-import");
        match upsert_epex_price(
            &self.state.pool,
            params.billing_year,
            params.billing_month,
            avg,
            source,
        )
        .await
        {
            Ok(()) => Ok(CallToolResult::success(vec![ContentBlock::text(format!(
                "EPEX price {avg:.4} ct/kWh stored for {:04}-{:02} (source: {source}).",
                params.billing_year, params.billing_month,
            ))])),
            Err(e) => Err(McpError::internal_error(e.to_string(), None)),
        }
    }

    /// Look up the statutory EEG feed-in tariff rate for a plant without DB access.
    ///
    /// Uses the built-in `eeg_billing::rates` static tables (reference starting rates).
    /// For precise quarterly-degressioned rates, use `lookup_verguetungssatz` (DB-backed).
    ///
    /// Returns the rate in ct/kWh for the given technology, installed capacity, EEG year,
    /// and metering concept (Volleinspeisung vs. Überschusseinspeisung).
    #[tool(
        description = "Look up the statutory EEG feed-in tariff (ct/kWh) from the built-in \
            rate tables. Use erzeugungsart: SOLAR_AUFDACH | SOLAR_FREIFLAECHE | WIND_ONSHORE \
            | BIOMASSE | KWKG. messkonzept: VOLLEINSPEISUNG | UEBERSCHUSSEINSPEISUNG (solar only). \
            Solar requires inbetriebnahme (YYYY-MM-DD): the §49 degression steps on 1 Feb \
            and 1 Aug, so a year alone does not determine a solar rate. For the stored \
            per-plant rate use lookup_verguetungssatz.",
        meta = mako_service::mcp::read_meta(),
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn lookup_statutory_rate(
        &self,
        Parameters(params): Parameters<LookupStatutoryRateParams>,
    ) -> Result<CallToolResult, McpError> {
        use eeg_billing::rates;

        let kwp = params.leistung_kwp.into();

        let volleinspeisung = params
            .messkonzept
            .as_deref()
            .map(|s| s.to_uppercase() == "VOLLEINSPEISUNG")
            .unwrap_or(false);

        // Parse to the typed enum so the routing shares one canonical vocabulary
        // with `eeg_billing::rates::lookup_rate_for` — no divergent string match.
        let art = eeg_billing::ErzeugungsArt::from_db_str(&params.erzeugungsart.to_uppercase())
            .map_err(|_| {
                McpError::invalid_params(
                    format!(
                        "unknown erzeugungsart: {}. Use e.g. SOLAR_AUFDACH, WIND_ONSHORE, BIOMASSE, KWKG",
                        params.erzeugungsart
                    ),
                    None,
                )
            })?;

        let result = if art.is_solar() {
            // §49 degresses on 1 February and 1 August, so the solar tables are
            // keyed by Inbetriebnahme rather than by law year.
            let ibn = params
                .inbetriebnahme
                .as_deref()
                .ok_or_else(|| {
                    McpError::invalid_params(
                        "inbetriebnahme (YYYY-MM-DD) is required for solar: the §49 degression steps twice a year, so eeg_year alone does not determine the rate",
                        None,
                    )
                })
                .and_then(|s| {
                    time::Date::parse(
                        s,
                        &time::format_description::well_known::Iso8601::DATE,
                    )
                    .map_err(|_| {
                        McpError::invalid_params(
                            format!("invalid inbetriebnahme {s}; expected YYYY-MM-DD"),
                            None,
                        )
                    })
                })?;

            // Solar splits by Messkonzept (Überschuss vs Volleinspeisung + bonus).
            let table = if volleinspeisung {
                rates::solar_pv_volleinspeisung_lookup(ibn).ok_or_else(|| {
                    McpError::invalid_params(
                        format!("no Volleinspeisung rates for Inbetriebnahme {ibn}; use einsd DB lookup_verguetungssatz"),
                        None,
                    )
                })?
            } else {
                rates::solar_pv_ueberschuss_lookup(ibn).ok_or_else(|| {
                    McpError::invalid_params(
                        format!("no Überschusseinspeisung rates for Inbetriebnahme {ibn}; use einsd DB lookup_verguetungssatz"),
                        None,
                    )
                })?
            };
            table.rate_for(kwp)
        } else if art == eeg_billing::ErzeugungsArt::Kwk {
            // § 7 KWKG prices per Leistungsanteil and its ladder depends on
            // whether the KWK-Strom is fed into a Netz der allgemeinen
            // Versorgung, so it is not a capacity-keyed table lookup. Answering
            // one band's rate here would understate every plant above 50 kW.
            return Err(McpError::invalid_params(
                "KWKG has no capacity-keyed statutory rate: § 7 pays per \
                 Leistungsanteil and § 7 Abs. 2 applies a lower ladder where the \
                 KWK-Strom is not fed into a Netz der allgemeinen Versorgung. \
                 Register the plant with kwk_anlagenart and kwk_verwendung and \
                 the settlement derives the Zuschlag from § 7.",
                None,
            ));
        } else {
            // Non-solar technologies share the exhaustive enum-keyed router.
            rates::lookup_rate_for(art, kwp, params.eeg_year)
        };

        match result {
            Ok(rate) => {
                let rate_ct = rate.to_decimal() * rust_decimal::Decimal::from(100u32);
                Ok(CallToolResult::success(vec![ContentBlock::text(format!(
                    "Statutory rate for {erzeugungsart} {kwp} kWp (EEG {eeg_year}{ms}): \
                    {rate_ct:.2} ct/kWh ({rate} EUR/kWh).\n\
                    Note: this is the statutory table rate. Use lookup_verguetungssatz for the \
                    rate actually stored against a plant.",
                    erzeugungsart = params.erzeugungsart,
                    eeg_year = params.eeg_year,
                    ms = if volleinspeisung {
                        ", Volleinspeisung"
                    } else {
                        ""
                    },
                ))]))
            }
            Err(e) => Err(McpError::invalid_params(e.to_string(), None)),
        }
    }

    #[tool(
        description = "Check §52 EEG 2023 compliance for a plant: every Abs. 1 violation \
        einsd can derive (§9 Steuerbarkeit, §10b Direktvermarktungspflicht, §21c \
        Wechselmeldung, MaStR), the Pflichtzahlung the settlement engine would charge for \
        them (Abs. 2/3 rates, Abs. 5 cap), and the KWKG hour-limit position.",
        meta = mako_service::mcp::read_meta(),
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn get_compliance_status(
        &self,
        Parameters(p): Parameters<GetPlantParams>,
    ) -> Result<CallToolResult, McpError> {
        let Some(anlage) = crate::pg::fetch_anlage(&self.state.pool, &self.state.tenant, &p.tr_id)
            .await
            .map_err(|e| McpError::internal_error(format!("{e:#}"), None))?
        else {
            return Err(McpError::invalid_params(
                format!("plant {} not found", p.tr_id),
                None,
            ));
        };

        let today = mako_fristen::heute();
        // A plant with no calendar Förderende — a KWK plant, § 8 KWKG — is
        // never past one: its Zuschlag ends on Vollbenutzungsstunden.
        let foerderung_aktiv = anlage.foerderendedatum.is_none_or(|ende| ende >= today);
        let heute_monatserster = today.replace_day(1).unwrap_or(today);

        // The same detector the settlement uses, so the report and the payment
        // agree — including the Abs. 3 reduced rate, the Abs. 5 cap and §9.
        let aufzeichnungen = crate::pg::list_pflichtverstoesse(
            &mut *self
                .state
                .pool
                .acquire()
                .await
                .map_err(|e| McpError::internal_error(e.to_string(), None))?,
            &self.state.tenant,
            &anlage.tr_id,
        )
        .await
        .map_err(|e| McpError::internal_error(e.to_string(), None))?;
        let verstoesse = crate::sect52::derive_pflichtverstoesse(
            &anlage,
            &aufzeichnungen,
            crate::sect52::Sect52Context {
                billing_date: heute_monatserster,
                ausfallverguetung: crate::pg::ausfallverguetung_nutzung(
                    &mut *self
                        .state
                        .pool
                        .acquire()
                        .await
                        .map_err(|e| McpError::internal_error(e.to_string(), None))?,
                    &anlage.tr_id,
                    &self.state.tenant,
                    i16::try_from(heute_monatserster.year()).unwrap_or(0),
                    heute_monatserster.month() as i16,
                )
                .await
                .map_err(|e| McpError::internal_error(format!("{e:#}"), None))?,
            },
        );

        // §52 Abs. 2/3 rates and the Abs. 5 cap — one month's exposure, priced by
        // the same module the settlement charges from.
        let monatlich = crate::sect52::monatliche_exposition(&verstoesse, anlage.leistung_kwp);

        let sect9_pflicht = eeg_billing::settlement_state::sect9_pflicht(anlage.sect9_anlage());

        let eeg_2023_regime = anlage.eeg_gesetz >= 2023;
        let kwk_max_kwh = anlage
            .kwk_foerderdauer_h
            .map(|h| rust_decimal::Decimal::from(h) * anlage.leistung_kwp);

        ContentBlock::json(serde_json::json!({
            "tr_id": anlage.tr_id,
            "compliance_ok": verstoesse.is_empty(),
            "foerderung_aktiv": foerderung_aktiv,
            "mastr": {
                "registriert": anlage.mastr_registriert,
                "nummer": anlage.mastr_nummer,
                // ISO 8601, not `time::Date`'s derived `[year, ordinal]` array —
                // see the note in processd's read-model MCP tools. A date a consumer cannot
                // read must not look like one it can.
                "datum": anlage.mastr_datum.map(|d| d.to_string()),
            },
            "sect9": {
                "erfuellung": {
                    "fernsteuerbarkeit": anlage.sect9_fernsteuerbarkeit,
                    "begrenzung_60": anlage.sect9_begrenzung_60,
                },
                "pflicht": {
                    "fernsteuerbarkeit": sect9_pflicht.fernsteuerbarkeit,
                    "begrenzung_60": sect9_pflicht.begrenzung_60,
                },
            },
            "pflichtverstoesse": verstoesse.iter().map(|v| serde_json::json!({
                "typ": v.typ.as_db_str(),
                "nummer": v.typ.nummer(),
                // Including the §52 Abs. 4 tail: Nr. 7 +3, Nr. 9 +1, Nr. 12 +6,
                // and Nr. 10 the whole calendar year.
                "monate": v.monate_des_verstosses,
                "nachtraeglich_erfuellt": v.nachtraeglich_erfuellt,
                "technischer_defekt": v.technischer_defekt,
            })).collect::<Vec<_>>(),
            "pflichtzahlung": {
                "monatlich_eur": monatlich.to_string(),
                "regime": if eeg_2023_regime {
                    "§52 Abs. 2 EEG 2023: 10 €/kW/Monat, auf 2 € reduziert bei Nachholung (Abs. 3),                      gedeckelt auf 10 €/kW (Abs. 5), verrechenbar mit der Vergütung (Abs. 6)"
                } else {
                    "EEG ≤2021 via §100: der Verstoß mindert die Vergütung selbst, es gibt keine                      separate Pflichtzahlung — monatlich_eur ist hier nicht anwendbar"
                },
                "anwendbar": eeg_2023_regime,
            },
            "kwkg_stundenkontingent": kwk_max_kwh.map(|max| {
                let verbraucht = anlage.kwk_strom_kwh_gesamt.unwrap_or_default();
                serde_json::json!({
                    "max_kwh": max.to_string(),
                    "verbraucht_kwh": verbraucht.to_string(),
                    "verbleibend_kwh": (max - verbraucht).max(rust_decimal::Decimal::ZERO).to_string(),
                    "erschoepft": verbraucht >= max,
                    "basis": "§8 KWKG — Vollbenutzungsstunden × installierte Leistung",
                })
            }),
            "recommended_action": if verstoesse.is_empty() {
                "No action required".to_owned()
            } else {
                format!(
                    "Resolve {} open §52 Abs. 1 violation(s); each further calendar month adds to the charge.",
                    verstoesse.len()
                )
            },
        }))
        .map(|b| CallToolResult::success(vec![b]))
        .map_err(|e| McpError::internal_error(e.message, None))
    }

    #[tool(
        description = "List plants not registered in MaStR (Marktstammdatenregister). §52 Abs. 1 Nr. 11 EEG 2023 charges 10 €/kW/month for them; a plant under the pre-2023 regime instead loses its Vergütung entirely and owes no Pflichtzahlung, so its monthly_penalty_eur is null and it is excluded from the total. `gesamt` and the total cover every match; page with `nach` = the previous page's `weiter`.",
        meta = mako_service::mcp::read_meta(),
        annotations(read_only_hint = true, open_world_hint = false),
        output_schema = rmcp::handler::server::tool::schema_for_output::<AnlagenOhneMastr>()
    )]
    async fn list_plants_without_mastr(
        &self,
        Parameters(params): Parameters<crate::reads::PageQuery>,
    ) -> Result<CallToolResult, McpError> {
        mako_service::mcp::answer(
            crate::reads::list_plants_without_mastr(&self.state.pool, &self.state.tenant, &params)
                .await,
        )
    }

    /// List active plants that have **no §21 Abs. 1 Satz 1 Nr. 1 claim**: the
    /// Einspeisevergütung mit gesetzlich bestimmtem anzulegenden Wert exists only
    /// „für Strom aus Anlagen mit einer installierten Leistung von bis zu 100
    /// Kilowatt", and these are assigned to it above that.
    ///
    /// This is **not** a §52 Pflichtverstoß. Nr. 4 charges a breach of §10b — the
    /// Abruf- und Fernsteuerbarkeit a plant *in* Direktvermarktung owes — and such
    /// a plant is not in one. Nothing is owed to the Netzbetreiber; nothing is owed
    /// to the operator either, which is the whole finding.
    #[tool(
        name = "check_einspeiseverguetung_anspruch",
        description = "List active plants above 100 kW assigned to the Einspeisevergütung. §21 Abs. 1 Satz 1 Nr. 1 EEG 2023 grants that claim only up to 100 kW, so the settlement answers kein_anspruch and the operator is paid nothing until the Veräußerungsform is changed. It is not a §52 penalty case.",
        meta = mako_service::mcp::read_meta(),
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn check_einspeiseverguetung_anspruch(&self) -> Result<CallToolResult, McpError> {
        // Exactly the predicate `calculate_settlement` refuses on, so the report
        // and the settlement cannot tell an operator different things about the
        // same plant.
        let rows = sqlx::query_as::<_, crate::pg::AnlageRow>(
            r"SELECT * FROM eeg_anlagen
              WHERE tenant = $1
                AND status = 'aktiv'
                AND leistung_kwp > $2
                AND settlement_model = $3
                AND foerderendedatum >= heute()
              ORDER BY leistung_kwp DESC",
        )
        .bind(&self.state.tenant)
        .bind(eeg_billing::direktverm::DIREKTVERMARKTUNG_PFLICHT_KW)
        .bind(crate::models::VERGUETUNG)
        .fetch_all(&self.state.pool)
        .await
        .map_err(|e| McpError::internal_error(e.to_string(), None))?;

        // A plant commissioned before 2016 falls under the EEG 2014 staging, which
        // mako's regulatory corpus does not carry; the settlement pays it rather
        // than refusing on an unsourced threshold, so the report must not claim it
        // has no Anspruch either.
        let (ohne_anspruch, ungeklaert): (Vec<_>, Vec<_>) = rows.iter().partition(|a| {
            eeg_billing::direktverm::direktvermarktungspflicht(a.leistung_kwp, a.inbetriebnahme)
                == Some(true)
        });

        let render = |a: &&crate::pg::AnlageRow| {
            serde_json::json!({
                "tr_id": a.tr_id,
                "malo_id": a.malo_id,
                "erzeugungsart": a.erzeugungsart,
                "leistung_kwp": a.leistung_kwp.to_string(),
                "inbetriebnahme": a.inbetriebnahme.to_string(),
                "eeg_gesetz": a.eeg_gesetz,
                "current_settlement_model": a.settlement_model,
                "foerderendedatum": a.foerderendedatum.map(|d| d.to_string()),
                "required_action": "Assign a Veräußerungsform that pays: POST /api/v1/anlagen/{tr_id}/switch-veraeusserungsform with DIREKTVERMARKTUNG (§20 Marktprämie) or AUSFALLVERGUETUNG (§21 Abs. 1 Satz 1 Nr. 3), which enforces the §21b/§21c timing.",
            })
        };

        ContentBlock::json(serde_json::json!({
            "ohne_anspruch_count": ohne_anspruch.len(),
            "compliant": ohne_anspruch.is_empty(),
            "ohne_anspruch": ohne_anspruch.iter().map(render).collect::<Vec<_>>(),
            "ungeklaert": ungeklaert.iter().map(render).collect::<Vec<_>>(),
            "legal_basis": "§21 Abs. 1 Satz 1 Nr. 1 EEG 2023 grants the Einspeisevergütung mit gesetzlich bestimmtem anzulegenden Wert only bis zu 100 Kilowatt. Above it the plant must take a Direktvermarktung (§20 / §21a) or the Ausfallvergütung (§21 Abs. 1 Satz 1 Nr. 3); the settlement answers kein_anspruch until it does.",
            "not_a_penalty": "§52 Abs. 1 Nr. 4 charges a breach of §10b — the Abruf- und Fernsteuerbarkeit a plant *in* Direktvermarktung owes above 25 kW. A plant on the Einspeisevergütung is not in one and breaches nothing.",
            "ungeklaert_note": "Plants commissioned before 2016-01-01 fall under the EEG 2014 staging, which is outside mako's regulatory corpus. They are listed separately and are still settled.",
        }))
        .map(|b| CallToolResult::success(vec![b]))
        .map_err(|e| McpError::internal_error(e.message, None))
    }

    /// §44b Abs. 1 EEG 2023 — the annual Biogas quota for one plant.
    #[tool(
        name = "check_sect44b_quota",
        description = "§44b Abs. 1 EEG 2023: the annual Biogas quota for a plant and how much of \
        it is left. The quota is the share of the calendar year's generation whose \
        Bemessungsleistung equals 45 % of the installed capacity — 0,45 × kW × the §3 Nr. 6 \
        hours of that year, which is 8 784 in a leap year and is shortened for a plant that \
        first generated during it. Applies to BIOGAS above 100 kW except a §44 plant; a plant with a \
        Zuschlag nach §39 only until the Commission's approval of §44b Abs. 1 Satz 3 is recorded \
        (§101 Abs. 2 EEG 2023: the Fassung of 24.02.2025 until then).",
        meta = mako_service::mcp::read_meta(),
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn check_sect44b_quota(
        &self,
        Parameters(p): Parameters<GetPlantParams>,
    ) -> Result<CallToolResult, McpError> {
        use rust_decimal::Decimal;

        let Some(anlage) = crate::pg::fetch_anlage(&self.state.pool, &self.state.tenant, &p.tr_id)
            .await
            .map_err(|e| McpError::internal_error(format!("{e:#}"), None))?
        else {
            return Ok(CallToolResult::error(vec![ContentBlock::text(format!(
                "Plant '{}' not found",
                p.tr_id
            ))]));
        };

        // The same predicate the settlement uses, for the current month.
        let heute = mako_fristen::heute();
        let periode = crate::pg::abrechnungsmonat(
            i16::try_from(heute.year()).unwrap_or(i16::MAX),
            i16::from(u8::from(heute.month())),
        )
        .map_err(|e| McpError::internal_error(format!("{e:#}"), None))?;
        match crate::pg::sect44b_quote_gilt_fuer(&anlage, periode) {
            Ok(true) => {}
            Ok(false) => {
                return ContentBlock::json(serde_json::json!({
                    "tr_id": p.tr_id,
                    "applicable": false,
                    "reason": "§44b Abs. 1 Satz 1 reaches Strom aus Biogas above 100 kW, and \
                               Satz 3 exempts a §44 plant — and, once the Commission's approval \
                               is recorded, a plant with a Zuschlag nach §39 (§101 Abs. 2)",
                }))
                .map(|b| CallToolResult::success(vec![b]))
                .map_err(|e| McpError::internal_error(e.message, None));
            }
            Err(e) => {
                return Ok(CallToolResult::error(vec![ContentBlock::text(
                    e.to_string(),
                )]));
            }
        }
        let jahr = mako_fristen::heute().year();
        // The quota comes from the engine, in Decimal, against the §3 Nr. 6 hours
        // of *this* year — not a flat 8 760, which would disagree with the
        // settlement in every leap year and in a plant's first year.
        let kontingent = eeg_billing::sect44b_jahreskontingent_kwh(
            anlage.leistung_kwp,
            jahr,
            Some(anlage.inbetriebnahme),
        );
        let ytd = if anlage.biogas_quota_ytd_year == i16::try_from(jahr).ok() {
            anlage.biogas_quota_kwh_ytd
        } else {
            Decimal::ZERO
        };
        let verbleibend = (kontingent - ytd).max(Decimal::ZERO);
        let ausschoepfung = if kontingent > Decimal::ZERO {
            (ytd / kontingent * Decimal::from(100)).min(Decimal::from(100))
        } else {
            Decimal::ZERO
        };

        ContentBlock::json(serde_json::json!({
            "tr_id": p.tr_id,
            "applicable": true,
            "leistung_kwp": anlage.leistung_kwp.to_string(),
            "quota_year": jahr,
            "bemessungsstunden": eeg_billing::bemessungsleistung_stunden(
                jahr,
                Some(anlage.inbetriebnahme),
            )
            .map(|h| h.to_string()),
            "annual_quota_kwh": kontingent.to_string(),
            "ytd_fed_in_kwh": ytd.to_string(),
            "remaining_quota_kwh": verbleibend.to_string(),
            "exhaustion_pct": billing::Rounding::HalfAwayFromZero.round(ausschoepfung, 1).to_string(),
            "alert": if ausschoepfung >= Decimal::from(90) {
                "CRITICAL: the quota is over 90 % used — further kWh are paid at the Marktwert, or nothing at all on a Marktprämie"
            } else if ausschoepfung >= Decimal::from(75) {
                "WARNING: the quota is over 75 % used"
            } else {
                "OK"
            },
            "legal_basis": "§44b Abs. 1 i.V.m. §3 Nr. 6 EEG 2023",
        }))
        .map(|b| CallToolResult::success(vec![b]))
        .map_err(|e| McpError::internal_error(e.message, None))
    }

    #[tool(
        name = "import_marktwert",
        description = "Store or update an energieträgerspezifischer Marktwert published by the ÜNB \
(netztransparenz.de). Anlage 1 EEG 2023 defines TWO series and they are not interchangeable: \
art='MONATSMARKTWERT' (Nr. 3) needs a billing_month and is final when published; \
art='JAHRESMARKTWERT' (Nr. 4) takes no month and may be vorlaeufig, because the binding figure \
exists only once the year is over. Which series a plant settles on follows its Inbetriebnahme or \
Zuschlag date (Nr. 2), never the operator: before 01.01.2023 the Monatsmarktwert, otherwise the \
Jahresmarktwert. erzeugungsart is SOLAR, WIND_ONSHORE or WIND_OFFSHORE for the Nr. 3.3/4.3 values \
(one SOLAR figure for every Bauform; SOLAR_* is refused), a Nr. 3.2 technology (BIOMASSE, BIOGAS, \
WASSERKRAFT, etc.), or 'DEFAULT' for the spot mean, which Wind and Solar plants never read.",
        meta = mako_service::mcp::approval_meta(),
        annotations(read_only_hint = false)
    )]
    async fn import_marktwert(
        &self,
        Parameters(params): Parameters<ImportMarktwertParams>,
    ) -> Result<CallToolResult, McpError> {
        let Some(serie) = eeg_billing::Marktwertserie::from_db_str(&params.art) else {
            return Err(McpError::invalid_params(
                "art must be MONATSMARKTWERT (Anlage 1 Nr. 3) or JAHRESMARKTWERT (Nr. 4)",
                None,
            ));
        };
        let monat_passt = match serie {
            eeg_billing::Marktwertserie::Monatsmarktwert => {
                params.billing_month.is_some_and(|m| (1..=12).contains(&m))
            }
            eeg_billing::Marktwertserie::Jahresmarktwert => params.billing_month.is_none(),
        };
        if !monat_passt {
            return Err(McpError::invalid_params(
                "a MONATSMARKTWERT needs a billing_month of 1-12; a JAHRESMARKTWERT has none",
                None,
            ));
        }
        let avg = params.avg_ct_kwh.into();
        let source = params.source.as_deref().unwrap_or("manual");
        match crate::pg::upsert_marktwert(
            &self.state.pool,
            crate::pg::MarktwertImport {
                year: params.billing_year,
                serie,
                month: params.billing_month,
                erzeugungsart: &params.erzeugungsart,
                avg_ct_kwh: avg,
                vorlaeufig: params.vorlaeufig,
                source,
            },
        )
        .await
        {
            Ok(()) => Ok(CallToolResult::success(vec![ContentBlock::text(format!(
                "{} stored: {} {}{} = {:.4} ct/kWh (source: {}{}). It applies to every \
                 Direktvermarktung plant whose vintage puts it on this series.",
                serie.as_db_str(),
                params.billing_year,
                params.erzeugungsart,
                params
                    .billing_month
                    .map_or_else(String::new, |m| format!(" month {m}")),
                params.avg_ct_kwh,
                source,
                if params.vorlaeufig {
                    ", vorläufig"
                } else {
                    ""
                },
            ))])),
            Err(e) => Err(McpError::internal_error(e.to_string(), None)),
        }
    }

    #[tool(
        name = "get_marktwert",
        description = "Look up a stored energieträgerspezifischer Marktwert. art is \
MONATSMARKTWERT (Anlage 1 Nr. 3, needs billing_month) or JAHRESMARKTWERT (Nr. 4, no month). \
Returns NOT_FOUND when no row exists — a settlement then falls back to the generic EPEX average \
within the same series and is PriceMissing if that is absent too. It never substitutes the other \
series. Use 'DEFAULT' as erzeugungsart to check the generic fallback row.",
        meta = mako_service::mcp::read_meta(),
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn get_marktwert_tool(
        &self,
        Parameters(params): Parameters<MarktwertLookupParams>,
    ) -> Result<CallToolResult, McpError> {
        let Some(serie) = eeg_billing::Marktwertserie::from_db_str(&params.art) else {
            return Err(McpError::invalid_params(
                "art must be MONATSMARKTWERT or JAHRESMARKTWERT",
                None,
            ));
        };
        match crate::pg::fetch_marktwert_single(
            &self.state.pool,
            params.billing_year,
            serie,
            params.billing_month,
            &params.erzeugungsart,
        )
        .await
        {
            Ok(Some((avg_ct_kwh, vorlaeufig))) => ContentBlock::json(serde_json::json!({
                "billing_year": params.billing_year,
                "art": serie.as_db_str(),
                "billing_month": params.billing_month,
                "erzeugungsart": params.erzeugungsart,
                "avg_ct_kwh": avg_ct_kwh,
                "vorlaeufig": vorlaeufig,
                "legal_basis": "Anlage 1 Nr. 2-4 EEG 2023 (ÜNB-published, series keyed on the plant's vintage)",
            }))
            .map(|b| CallToolResult::success(vec![b]))
            .map_err(|e| McpError::internal_error(e.message, None)),
            Ok(None) => Ok(CallToolResult::success(vec![ContentBlock::text(format!(
                "No {} stored for {} {} — settlements fall back to EPEX within the same series.",
                serie.as_db_str(),
                params.billing_year,
                params.erzeugungsart
            ))])),
            Err(e) => Err(McpError::internal_error(e.to_string(), None)),
        }
    }

    #[tool(
        name = "get_aw_reduktionen",
        description = "Explain why a plant's anzulegender Wert is cut on a given date. Lists every \
active sect. 53b / 53c / 54 EEG 2023 reduction with its statutory amount. Use this FIRST when an \
operator asks why a Gutschrift is smaller than expected: these cuts apply silently and shrink the \
payment without changing the Einspeisemenge or the tariff table. sect. 53b = Regionalnachweis \
(sect. 79a), fixed 0.1 ct/kWh, only where the AW is gesetzlich bestimmt (never a tender award). \
sect. 53c = Stromsteuerbefreiung for grid-transited electricity, capped at the sect. 3 StromStG \
rate of the supply year (2.05 ct/kWh, 0.1 in 2027). sect. 54 = solar first-segment auction defects (0.3 / 0.3 / 2.5 ct/kWh, \
or AW to zero). All of them cut the AW BEFORE the settlement formula, and the gleitende \
Marktpraemie is floored at zero, so a cut can reduce the payment to zero but never below it.",
        meta = mako_service::mcp::read_meta(),
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn get_aw_reduktionen(
        &self,
        Parameters(params): Parameters<AwReduktionenParams>,
    ) -> Result<CallToolResult, McpError> {
        let on = match params.on.as_deref() {
            Some(s) => time::Date::parse(s, &time::format_description::well_known::Iso8601::DATE)
                .map_err(|e| {
                McpError::invalid_params(format!("invalid date `{s}`: {e}"), None)
            })?,
            None => mako_fristen::heute(),
        };
        let v =
            crate::pg::aw_reduktionen_am(&self.state.pool, &self.state.tenant, &params.tr_id, on)
                .await
                .map_err(|e| McpError::internal_error(e.to_string(), None))?;
        ContentBlock::json(v)
            .map(|b| CallToolResult::success(vec![b]))
            .map_err(|e| McpError::internal_error(e.message, None))
    }

    #[tool(
        name = "get_settlement_state_history",
        description = "Fetch the § 147 AO / GoBD audit trail of settlement state transitions for a plant \
(tr_id). Returns all state changes (Active → Reduced → Suspended → PostEeg → Ended) with \
effective dates and transition reasons. Required for BNetzA regulatory audit and §20 EnWG \
compliance reporting.",
        meta = mako_service::mcp::read_meta(),
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn get_settlement_state_history(
        &self,
        Parameters(params): Parameters<SettlementStateHistoryParams>,
    ) -> Result<CallToolResult, McpError> {
        let limit = params.limit.unwrap_or(50).min(200);
        let rows = sqlx::query(
            "SELECT id, from_state, to_state, effective_from, reason, notes, recorded_at \
              FROM settlement_state_transitions \
             WHERE tr_id = $1 AND tenant = $2 \
             ORDER BY effective_from DESC, recorded_at DESC \
             LIMIT $3",
        )
        .bind(&params.tr_id)
        .bind(&self.state.tenant)
        .bind(i64::from(limit))
        .fetch_all(&self.state.pool)
        .await
        .map_err(|e| McpError::internal_error(e.to_string(), None))?;

        let items: Vec<serde_json::Value> = rows
            .iter()
            .map(|r| {
                use sqlx::Row as _;
                serde_json::json!({
                    "id": r.try_get::<String, _>("id").unwrap_or_default(),
                    "from_state": r.try_get::<String, _>("from_state").unwrap_or_default(),
                    "to_state": r.try_get::<String, _>("to_state").unwrap_or_default(),
                    "effective_from": r.try_get::<time::Date, _>("effective_from").map(|d| d.to_string()).unwrap_or_default(),
                    "reason": r.try_get::<String, _>("reason").unwrap_or_default(),
                    "notes": r.try_get::<Option<String>, _>("notes").unwrap_or(None),
                    "recorded_at": r.try_get::<time::OffsetDateTime, _>("recorded_at").map(|t| t.to_string()).unwrap_or_default(),
                })
            })
            .collect();

        ContentBlock::json(serde_json::json!({
            "tr_id": params.tr_id,
            "total": items.len(),
            "transitions": items,
            "legal_basis": "§ 147 AO / GoBD: audit trail of settlement state transitions (Buchungsbelege, 8-year retention).",
        }))
        .map(|b| CallToolResult::success(vec![b]))
        .map_err(|e| McpError::internal_error(e.message, None))
    }

    #[tool(
        description = "Explain a specific monthly settlement calculation: why was this EUR amount \
             computed, which reductions applied, and what is the full position trace. Returns all \
             SettlePosition entries (description, legal_basis, kWh, rate_ct_kwh, EUR) for the \
             settlement receipt. Essential for operator audits, BNetzA inspections, and dispute \
             resolution. A month with no receipt is refused as settlement_not_found.",
        meta = mako_service::mcp::read_meta(),
        annotations(read_only_hint = true, open_world_hint = false),
        output_schema = rmcp::handler::server::tool::schema_for_output::<AbrechnungsErklaerung>()
    )]
    async fn explain_settlement(
        &self,
        Parameters(params): Parameters<ExplainSettlementParams>,
    ) -> Result<CallToolResult, McpError> {
        mako_service::mcp::answer(
            crate::reads::explain_settlement(
                &self.state.pool,
                &self.state.tenant,
                &params.tr_id,
                params.billing_year,
                params.billing_month,
                params.receipt_id,
            )
            .await,
        )
    }
}

// ── Prompts ───────────────────────────────────────────────────────────────────
//
// These are instructions a model acts on, so a wrong one is worse than none.
// Every statutory claim below is anchored: Anlage 1 defines the
// Managementprämie as `MP = AW − MW` and nothing else (§20 EEG 2023 has no
// Absätze), §22 is the Ausschreibung provision and resets no 20-year clock,
// §21 Abs. 1 imposes no twelve-month advance notice, and §28a is not about
// MaStR maintenance.

#[prompt_router]
impl EinsdMcpHandler {
    #[prompt(
        name = "register-eeg-plant",
        description = "Register a new EEG/KWKG feed-in plant, with the fields each settlement model needs"
    )]
    async fn register_eeg_plant_prompt(&self) -> Vec<PromptMessage> {
        vec![
            PromptMessage::new_text(Role::User, "I need to register a new EEG feed-in plant."),
            PromptMessage::new_text(
                Role::Assistant,
                "## EEG/KWKG plant registration — POST /api/v1/anlagen\n\n\
                 ### Always\n\
                 - tr_id (TechnischeRessource ID from marktd), malo_id, optional melo_id\n\
                 - inbetriebnahme (YYYY-MM-DD), leistung_kwp, eeg_gesetz (year, 0 for KWKG)\n\
                 - erzeugungsart — there is no generic SOLAR: the §48 rate depends on the\n\
                   Bauform, so pick SOLAR_AUFDACH | SOLAR_FREIFLAECHE | SOLAR_AGRIPV |\n\
                   SOLAR_MIETERSTROM | SOLAR_STECKER | WIND_ONSHORE | WIND_OFFSHORE |\n\
                   BIOMASSE | BIOMASSE_HOLZ | BIOGAS | BIOMETHAN | KLAERGAS | GRUBENGAS |\n\
                   DEPONIEGAS | WASSERKRAFT | GEOTHERMIE | GEZEITEN | KWKG\n\
                 - verguetungsform: UEBERSCHUSS (default) | VOLLEINSPEISUNG | KWK_ZUSCHLAG.\n\
                   The two solar forms differ by the §48 Abs. 2a bonus, so the rate lookup\n\
                   cannot answer without it.\n\
                 - sect9_fernsteuerbarkeit / sect9_begrenzung_60, both booleans, plus\n\
                   wechselrichterleistung_va. § 9 Abs. 2 Satz 1 is staged: ab 100 kW the\n\
                   ferngesteuerte Reduzierung alone (Nr. 1); ab 25 kW bis unter 100 kW that\n\
                   **und** — bei Einspeisevergütung oder Mieterstromzuschlag — die\n\
                   60-%-Begrenzung (Nr. 2 lit. a und b); unter 25 kW die Begrenzung allein,\n\
                   und nur von geförderten Anlagen und KWK-Anlagen (Nr. 3). A Steckersolar-\n\
                   gerät bis 2 kW und 800 VA is out of scope. Whatever the obligation names\n\
                   and the plant does not carry is a §52 Abs. 1 Nr. 1 breach at\n\
                   10 €/kW/Monat.\n\
                 - settlement_model, one of twelve (see the server instructions).\n\n\
                 ### Per model\n\
                 - DIREKTVERMARKTUNG: direktverm_aw_ct + direktverm_mp_id\n\
                 - AUSSCHREIBUNG: zuschlagswert_ct, ausschreibungs_zuschlag_id, gebotstermin, plus\n\
                   zuschlag_erloeschen_datum where a §36e/§37e/§39e deadline applies —\n\
                   from that date the plant has no award left to settle against\n\
                 - AUSFALLVERGUETUNG: register the plant's **ordinary** rate. The engine\n\
                   applies the §53 Abs. 3 −20 %; supplying a pre-reduced rate double-counts it\n\
                 - MIETERSTROM: mieter_zuschlag_ct (§21 Abs. 3)\n\
                 - KWKG_ZUSCHLAG: kwk_anlagenart (NEU | MODERNISIERT | NACHGERUESTET)\n\
                   plus kwk_verwendung, and kwk_kostenanteil for a modernisierte or\n\
                   nachgerüstete Anlage — §8 Abs. 1–3 derives the Vollbenutzungsstunden\n\
                   from those; kwk_foerderdauer_h overrides them\n\
                   A plant in Dauerbetrieb after 31.12.2026 is settled only with\n\
                   ausschreibungs_zuschlag_id (§6 Abs. 1 Satz 1 Nr. 1 lit. b KWKG) or\n\
                   kwk_bimschg_genehmigung / kwk_verbindliche_bestellung dated by then (lit. c)\n\
                 - FLEXIBILITAET: flex_leistung_kw + flex_praemie_ct_kwh (§50b)\n\n\
                 ### Derived for you\n\
                 - foerderendedatum: §25 Abs. 1 — 20 years extended to 31 December of the\n\
                   twentieth year for a statutory AW, the exact anniversary for a tender\n\
                   award. A KWK plant has no statutory calendar end (§8 measures it in\n\
                   Vollbenutzungsstunden), so the column holds the latest year in which\n\
                   those hours could still be running under the §8 Abs. 4 annual caps\n\
                 - the §51 Negativpreisregel version, from the commissioning **date**\n\n\
                 Call lookup_verguetungssatz (erzeugungsart + verguetungsform + kWp + date)\n\
                 for the applicable rate before registering.",
            ),
        ]
    }

    #[prompt(
        name = "settle-monthly",
        description = "Run the monthly EEG/KWKG settlement and read the result"
    )]
    async fn settle_monthly_prompt(&self) -> Vec<PromptMessage> {
        vec![
            PromptMessage::new_text(Role::User, "How do I run the monthly EEG/KWKG settlement?"),
            PromptMessage::new_text(
                Role::Assistant,
                "## Monthly EEG/KWKG settlement\n\n\
                 1. Import the market reference: import_marktwert, in the series the plant's\n\
                    vintage puts it on (Anlage 1 Nr. 2,\n\
                    technology-specific, published by the ÜNB) — it takes precedence over\n\
                    the generic import_epex_monthly_price.\n\
                 2. Load the EPEX day-ahead curve (PUT /api/v1/epex-spot) so §51 can be\n\
                    derived. Without it the plant is paid in full for a month §51 may well\n\
                    have excluded, and the run logs that it skipped.\n\
                 3. list_unsettled_plants (year, month) to preview.\n\
                 4. POST /api/v1/settle/{year}/{month} (dry_run first), or trigger_settle\n\
                    for one plant. Both take the same path as the monthly worker, so the\n\
                    amount does not depend on which one you use.\n\
                 5. explain_settlement (tr_id, year, month) to read the positions back,\n\
                    each with the provision that produced it.\n\n\
                 ## Formulas\n\
                 VERGUETUNG          kwh × verguetungssatz_ct / 100\n\
                 AUSFALLVERGUETUNG   kwh × (verguetungssatz_ct × 0,8) / 100  (§53 Abs. 3)\n\
                 MIETERSTROM / GGV   kwh × (verguetungssatz_ct + mieter_zuschlag_ct) / 100\n\
                 DIREKTVERMARKTUNG   max(0, AW − Marktwert) × kwh / 100\n\
                 AUSSCHREIBUNG       the same, on the tender-awarded AW\n\
                 POST_EEG_SPOT       kwh × (min(Jahresmarktwert, 10 ct) − published deduction) / 100\n\
                 KWKG_ZUSCHLAG       kwh × kwk_ct / 100, capped by the kWh hour limit\n\
                 FLEXIBILITAET       kwh × (verguetungssatz_ct + flex_praemie_ct) / 100\n\
                 FLEXIBILITAET_ZUSCHLAG  kW × rate_eur_per_kw / 12 — a capacity payment\n\
                 EIGENVERBRAUCH / SONSTIGE_DIREKTVERMARKTUNG  EUR 0\n\n\
                 There is **no additive Managementprämie**. Anlage 1 Nr. 3.1.2 defines the\n\
                 Marktprämie as `AW − Marktwert`, floored at zero, with the marketing cost\n\
                 already inside the AW.\n\n\
                 ## What else lands on the receipt\n\
                 §51 reduces the eligible kWh; §§53b–54 cut the AW before the formula;\n\
                 §52 Abs. 1 violations are charged separately as a Pflichtzahlung and are\n\
                 never netted into settlement_eur; §13a EnWG curtailment is added on top.\n\n\
                 CloudEvents: de.mako.eeg.verguetung.berechnet and de.mako.eeg.marktpraemie.berechnet\n\
                 carry the Gutschrift number, the USt and the bank details accountingd needs\n\
                 for the pain.001. Only a `calculated` run emits one.",
            ),
        ]
    }

    #[prompt(
        name = "check-foerderung-expiry",
        description = "Find plants nearing their Förderende and plan the transition"
    )]
    async fn check_foerderung_expiry_prompt(&self) -> Vec<PromptMessage> {
        vec![
            PromptMessage::new_text(
                Role::User,
                "Which plants are approaching their Förderungsende?",
            ),
            PromptMessage::new_text(
                Role::Assistant,
                "## Förderende pipeline\n\n\
                 list_expiring (days=365) for the annual view, (days=180) for the urgent one.\n\
                 A background worker emits de.mako.eeg.anlage.foerderung-auslaufend **once per\n\
                 plant** inside the 180-day window — not once per sweep — and a repowering\n\
                 re-arms it.\n\n\
                 The EEG sets no advance-notice period for this; it is an operational\n\
                 courtesy and a commercial deadline, not a statutory one.\n\n\
                 Two things move the effective end date, and neither changes the stored\n\
                 foerderendedatum:\n\
                 - §51a: quarter-hours §51 reduced to null extend the Vergütungszeitraum.\n\
                   Before the Solarspitzengesetz the claim existed only for\n\
                   ausschreibungspflichtige Anlagen.\n\
                 - §36e/§37e/§39e: a lapsed Zuschlag ends the settlement early.\n\n\
                 ## Options at the end\n\
                 A. POST_EEG_SPOT — §23b EEG 2023: the Jahresmarktwert, at most 10 ct/kWh,\n\
                    less the published deduction (§53 Abs. 4). Up to 100 kW, no onshore wind,\n\
                    and only with verguetungsanspruch_ende_2020 = true.\n\
                 B. EIGENVERBRAUCH — self-consumption, no grid payment.\n\
                 C. DIREKTVERMARKTUNG — a new Direktvermarkter and AW. Use\n\
                    POST /switch-veraeusserungsform, which enforces the §21b/§21c timing.\n\
                 D. Vollrepowering — a fresh Inbetriebnahme (§3 Nr. 30) restarts §25.\n\
                    POST /api/v1/anlagen/{tr_id}/repowering. Only for a full replacement of\n\
                    the generator; partial repowering leaves the original date governing.",
            ),
        ]
    }

    #[prompt(
        name = "ausschreibung-workflow",
        description = "Register and settle a BNetzA Ausschreibungsanlage (§22 EEG 2023)"
    )]
    async fn ausschreibung_workflow_prompt(&self) -> Vec<PromptMessage> {
        vec![
            PromptMessage::new_text(
                Role::User,
                "How do I register and settle a BNetzA Ausschreibungsanlage?",
            ),
            PromptMessage::new_text(
                Role::Assistant,
                "## Ausschreibungsanlage — §22 EEG 2023\n\n\
                 §22 is the *wettbewerbliche Ermittlung der Marktprämie*: the BNetzA\n\
                 determines both who is entitled and the anzulegender Wert. Above the\n\
                 technology threshold a plant must tender — Wind an Land above 750 kW\n\
                 (§22 Abs. 2), Solaranlagen des ersten Segments above 1 MW (§22 Abs. 3).\n\n\
                 1. POST /api/v1/anlagen:\n\
                    settlement_model: AUSSCHREIBUNG\n\
                    zuschlagswert_ct: the awarded AW in ct/kWh\n\
                    gebotstermin: the awarded round for §51 (required for tendered onshore wind, §36i, and there not after zuschlag_datum); zuschlag_datum: the award notification\n\
                    ausschreibungs_zuschlag_id: the BNetzA Zuschlag reference\n\
                    zuschlag_erloeschen_datum: the §36e/§37e/§39e deadline, if one applies\n\
                    ist_innovationsausschreibung / ist_buergerenergie where they apply\n\n\
                 2. Settlement is the ordinary gleitende Marktprämie on the awarded AW:\n\
                    max(0, AW − Marktwert) × kwh / 100. No Managementprämie is added.\n\
                    Import the Anlage 1 Marktwert first.\n\n\
                 3. Reductions that apply to tender plants specifically:\n\
                    §54 — the four defects of the Solar-erstes-Segment auction, recorded via\n\
                    POST /aw-reduktionen/sect54-defekt and cutting the AW before the formula.\n\
                    §53b does **not** apply: it reaches only a gesetzlich bestimmter AW.\n\
                    §51b — a Biogas Ausschreibungsanlage settles at zero whenever the market\n\
                    reference is ≤ 2 ct/kWh, and §51/§51a do not apply to it at all.\n\n\
                 4. Compliance: a plant that fails to register in MaStR owes the §52 Abs. 1\n\
                    Nr. 11 Pflichtzahlung of 10 €/kW/Monat — under EEG 2023 the Vergütung\n\
                    keeps flowing alongside it. Confirm with\n\
                    POST /api/v1/anlagen/{tr_id}/mastr-registrierung, which stops the clock.",
            ),
        ]
    }

    #[prompt(
        name = "post-eeg-transition",
        description = "Plan and execute the transition after the Förderdauer ends"
    )]
    async fn post_eeg_transition_prompt(&self) -> Vec<PromptMessage> {
        vec![
            PromptMessage::new_text(
                Role::User,
                "How do I transition a plant after its 20-year EEG Förderung ends?",
            ),
            PromptMessage::new_text(
                Role::Assistant,
                "## Post-EEG transition\n\n\
                 1. Pipeline: list_expiring (days=365).\n\
                 2. Check the **effective** end first: §51a may have extended it, and the\n\
                    plant keeps being paid through the extension. The stored\n\
                    foerderendedatum is the statutory one and does not move.\n\n\
                 ## Options\n\
                 A. POST_EEG_SPOT — §23b EEG 2023: the Jahresmarktwert, at most 10 ct/kWh,\n\
                    less the published deduction (§53 Abs. 4), until 31.12.2032. Record\n\
                    verguetungsanspruch_ende_2020 first; without it the model is refused.\n\
                    PUT /api/v1/anlagen/{tr_id} settlement_model=POST_EEG_SPOT\n\
                 B. EIGENVERBRAUCH — self-consumption, no grid payment.\n\
                    Notify the NB via UTILMD (GPKE Lieferende).\n\
                 C. DIREKTVERMARKTUNG — a new Direktvermarkter contract.\n\
                    POST /switch-veraeusserungsform enforces §21b Abs. 1 Satz 2 (a change\n\
                    takes effect only on the first of a month) and §21c Abs. 1 Satz 1 (the NB\n\
                    must be told before the start of the\n\
                    preceding calendar month, so the earliest reachable date is the first of\n\
                    the month after next). An unnotified switch is §52 Abs. 1 Nr. 9.\n\
                 D. Vollrepowering — §3 Nr. 30 i.V.m. §25: a fresh Inbetriebnahme restarts\n\
                    the Förderdauer, and the §51 regime is re-derived from the new date, so a\n\
                    plant repowered after 25.02.2025 falls under the Solarspitzengesetz rules.\n\
                    POST /api/v1/anlagen/{tr_id}/repowering {repowering_datum, leistung_kwp_neu}\n\
                 E. Zusammenlegung — §24, and only where the statute actually fuses the two;\n\
                    the endpoint answers 422 naming the rule that decided. It does not reset\n\
                    the parent's foerderendedatum.\n\n\
                 Keep the Marktstammdatenregister current after any change: the duty is the\n\
                 MaStRV i.V.m. §71 EEG, and the breach is §52 Abs. 1 Nr. 11.",
            ),
        ]
    }

    #[prompt(
        name = "anlagenerweiterung",
        description = "Model a §24 EEG Anlagenerweiterung or Zusammenlegung with capacity blocks"
    )]
    async fn anlagenerweiterung_prompt(&self) -> Vec<PromptMessage> {
        vec![
            PromptMessage::new_text(
                Role::User,
                "How do I handle an Anlagenerweiterung (§24 EEG) where a plant gets \
                 additional capacity with a newer, lower EEG rate?",
            ),
            PromptMessage::new_text(
                Role::Assistant,
                "## §24 EEG 2023 — several plants treated as one\n\n\
                 §24 Abs. 1 Satz 1 deems plants one Anlage for the size-dependent rules —\n\
                 the tariff band, the tender threshold and the §51 size test — when **all**\n\
                 of the following hold, and none of the Sätze 2–5 carve-outs applies:\n\
                 1. the same Grundstück, Gebäude or Betriebsgelände, or unmittelbare\n\
                    räumliche Nähe;\n\
                 2. the same Energieträger (gleichartige erneuerbare Energien);\n\
                 3. a claim that depends on size at all;\n\
                 4. commissioning within twelve consecutive calendar months.\n\n\
                 Ownership is deliberately not a criterion — Satz 1 says *unabhängig von den\n\
                 Eigentumsverhältnissen*. The carve-outs matter: building solar behind\n\
                 different Netzverknüpfungspunkte is not one plant (Satz 4), and biogas from\n\
                 the same Biogaserzeugungsanlage is fused regardless of Satz 1 (Satz 2).\n\n\
                 ### Two ways to model it\n\
                 **A. Zusammenlegung** — one surviving entity.\n\
                   POST /api/v1/anlagen/{child_tr_id}/zusammenlegen {parent_tr_id}\n\
                   The endpoint evaluates §24 Abs. 1 in full and answers 422 naming the rule\n\
                   that decided, rather than merging on request: a merge the statute does not\n\
                   support moves the survivor into a tariff band it never qualified for, for\n\
                   the rest of its Förderdauer, and nothing downstream can tell that apart\n\
                   from a legitimate merge. The parent's foerderendedatum is not reset.\n\n\
                 **B. Capacity blocks** — keep each block's own rate and Förderende.\n\
                   The settlement allocates the month's kWh proportionally by capacity,\n\
                   applies each block's own §51 regime (a block added after 25.02.2025 is\n\
                   governed by the Solarspitzengesetz even when the primary block is not),\n\
                   and drops a block whose Förderende has passed. The §51 **size** test runs\n\
                   on the aggregated capacity — §51 Abs. 2 Satz 2 applies §24 to it — so\n\
                   splitting a plant into blocks cannot buy the exemption.\n\n\
                 Use lookup_statutory_rate for the band the combined capacity lands in.",
            ),
        ]
    }
}

// ── ServerHandler ─────────────────────────────────────────────────────────────

#[tool_handler]
#[prompt_handler]
impl ServerHandler for EinsdMcpHandler {
    /// The revisions every mako MCP server speaks, not the SDK's set.
    fn supported_protocol_versions(
        &self,
    ) -> std::borrow::Cow<'static, [rmcp::model::ProtocolVersion]> {
        mako_service::mcp::supported_revisions()
    }

    fn get_info(&self) -> ServerConfig {
        InitializeResult::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_prompts()
                .build(),
        )
        .with_server_info(Implementation::new("einsd", env!("CARGO_PKG_VERSION")))
        .with_instructions(
            "einsd MCP — Einspeiser Registry + EEG/KWKG Settlement daemon (Netzbetreiber side).\n\n\
             ## Settlement models (13, one token each — no aliases)\n\
             VERGUETUNG (§21 Abs. 1) | AUSFALLVERGUETUNG (§21 Abs. 1 Satz 1 Nr. 3, AW −20 %) |\n\
             UNENTGELTLICHE_ABNAHME (§21 Abs. 1 Satz 1 Nr. 2, claim zero) |\n\
             MIETERSTROM (§21 Abs. 3) | GGV (§42b EnWG) | DIREKTVERMARKTUNG (§20 gleitende\n\
             Marktprämie) | AUSSCHREIBUNG (§22) | SONSTIGE_DIREKTVERMARKTUNG (§21a) |\n\
             POST_EEG_SPOT | EIGENVERBRAUCH | KWKG_ZUSCHLAG (§7 KWKG) |\n\
             FLEXIBILITAET (§50b) | FLEXIBILITAET_ZUSCHLAG (§50a, capacity-based)\n\n\
             ## Tools (19)\n\
             Registry: list_plants, get_plant, list_expiring, list_settlements, list_unsettled_plants\n\
             Rates: lookup_verguetungssatz (DB), lookup_statutory_rate (static tables)\n\
             Market data: get_epex_monthly_price, import_epex_monthly_price,\n\
             get_marktwert, import_marktwert\n\
             Settlement: trigger_settle\n\
             Compliance: get_compliance_status, list_plants_without_mastr,\n\
             check_einspeiseverguetung_anspruch, check_sect44b_quota\n\
             Audit: explain_settlement, get_settlement_state_history, get_aw_reduktionen\n\n\
             Money and energy cross this surface as exact decimals — send them as strings\n\
             (\"8.11\"). They end up on a §14 UStG Gutschrift and must not pass through f64.\n\n\
             ## Rules worth knowing before you act\n\
             §51 Negativpreisregel is keyed on the plant's **Inbetriebnahmedatum**, not its\n\
             eeg_gesetz year: the Solarspitzengesetz rewrote it on 25.02.2025, mid-year and\n\
             inside the EEG 2023 range. A plant from 2024 has the staged 4-3-2-1-hour rule\n\
             and a 400 kW exemption; one from mid-2025 loses payment from the first negative\n\
             quarter-hour above 100 kW (2 kW pending the BNetzA Festlegung).\n\
             §51a extends the Vergütungszeitraum for what §51 took — but before the\n\
             Solarspitzengesetz only for ausschreibungspflichtige Anlagen.\n\
             §20/Anlage 1: the Marktprämie is `max(0, AW − Marktwert)`. There is **no**\n\
             additive Managementprämie.\n\
             §9 Steuerbarkeit is staged by capacity; the 25–100 kW band may satisfy it with\n\
             the 60 % Leistungsbegrenzung, and charging those plants §52 Abs. 1 Nr. 1 is wrong.\n\
             §52 Abs. 1 violations are a Pflichtzahlung *alongside* the Vergütung under EEG\n\
             2023 (Abs. 2 10 €/kW, Abs. 3 2 € on remedy, Abs. 5 cap); under the pre-2023\n\
             regime the breach reduces the Vergütung itself and no Pflichtzahlung exists.\n\
             §44b caps a Biogas plant above 100 kW at 45 % Bemessungsleistung — measured\n\
             against the actual hours of the calendar year (8 784 in a leap year), less the\n\
             hours before first generation.\n\
             §13a EnWG curtailment is compensated as a separate position and is not touched\n\
             by §51 — those kWh were never fed in.\n\n\
             Workflow: lookup_verguetungssatz → POST /api/v1/anlagen → import_marktwert\n\
             → PUT /api/v1/epex-spot (so §51 can be derived) → trigger_settle or\n\
             POST /api/v1/settle/{y}/{m} → explain_settlement.",
        )
    }
}

// ── Per-tool authorization ────────────────────────────────────────────────────

/// The Cedar action one mutating MCP tool requires — the same action its REST
/// twin enforces, or `None` for a read tool.
///
/// The blanket `use-mcp` gate the shared middleware applies sits in the **read**
/// permit of `einsd.cedar`, whose only condition is
/// `principal_tenant == resource_tenant`. It therefore admits a principal with
/// no market role at all — including an `[mcp] api_key` whose `api_key_roles`
/// is unset. Three tools on this surface are not reads:
///
/// - `trigger_settle` calls the same settlement core as
///   `POST /api/v1/settle/{year}/{month}` and produces the amount the
///   Netzbetreiber owes for the period,
/// - `import_marktwert` writes the Anlage 1 Marktwert series that prices every
///   kWh of the period,
/// - `import_epex_monthly_price` writes the EPEX monthly aggregate the § 51 and
///   Post-EEG paths price from.
///
/// Without the action below, those three are reachable over `/mcp` by a caller
/// the REST surface refuses with a 403 — the write permit holds them to NB, LF
/// or ÜNB.
///
/// The names are the **wire** tool names (the `name = "…"` of the `#[tool]`
/// attribute where one is given), because that is what a `tools/call` frame
/// carries.
pub fn mutating_tool_action(tool: &str) -> Option<&'static str> {
    Some(match tool {
        "trigger_settle" => "run-settlement",
        "import_marktwert" | "import_epex_monthly_price" => "write-marktdaten",
        _ => return None,
    })
}

/// Tools this build serves that carry no `read_only_hint`, by wire name.
///
/// Consulted only to decide whether an unmapped tool is a read (served) or a
/// write (refused). Adding a mutating tool without an entry in
/// [`mutating_tool_action`] must fail closed, since the failure mode of an
/// allowlist is the newest entry being the one it misses.
pub const MUTATING_TOOLS: &[&str] = &[
    "trigger_settle",
    "import_marktwert",
    "import_epex_monthly_price",
];

/// What a JSON-RPC frame asks for, as far as authorization is concerned.
enum McpCall {
    /// Not a `tools/call` — `initialize`, `tools/list`, a prompt — or a
    /// read-only tool with no REST twin. The blanket `use-mcp` gate is the
    /// whole check.
    ReadOnly,
    /// A `tools/call` for a mutating tool or a shared read, and the action
    /// its REST twin needs.
    Tool(&'static str),
    /// A `tools/call` naming a mutating tool with no entry in
    /// [`mutating_tool_action`].
    UnmappedMutation(String),
}

fn classify(body: &[u8]) -> McpCall {
    let Ok(v) = serde_json::from_slice::<serde_json::Value>(body) else {
        return McpCall::ReadOnly;
    };
    if v.get("method").and_then(serde_json::Value::as_str) != Some("tools/call") {
        return McpCall::ReadOnly;
    }
    let Some(name) = v
        .get("params")
        .and_then(|p| p.get("name"))
        .and_then(serde_json::Value::as_str)
    else {
        return McpCall::ReadOnly;
    };
    // A shared read clears its REST twin's action (`reads::tool_action`), so
    // the tool admits exactly the callers the route does.
    if let Some(action) = crate::reads::tool_action(name) {
        return McpCall::Tool(action);
    }
    match mutating_tool_action(name) {
        Some(action) => McpCall::Tool(action),
        None if MUTATING_TOOLS.contains(&name) => McpCall::UnmappedMutation(name.to_owned()),
        None => McpCall::ReadOnly,
    }
}

/// One MCP frame's size cap — the body must be buffered to read the tool name.
const MAX_MCP_BODY: usize = 1024 * 1024;

// ── Auth middleware + router ──────────────────────────────────────────────────

async fn mcp_auth_middleware(
    axum::extract::State(state): axum::extract::State<Arc<EinsdMcpState>>,
    request: axum::extract::Request,
    next: Next,
) -> axum::response::Response {
    // A `tools/call` for a mutating tool must clear the same Cedar write action
    // its REST twin enforces, not just `use-mcp`. Buffer the body to read the
    // tool name, authorize, then reconstruct the request for `authenticate`.
    let (parts, body) = request.into_parts();
    let bytes = match axum::body::to_bytes(body, MAX_MCP_BODY).await {
        Ok(b) => b,
        Err(_) => {
            return mako_service::ApiError::payload_too_large(format!(
                "MCP request body exceeds {MAX_MCP_BODY} bytes"
            ))
            .into_response();
        }
    };
    match classify(&bytes) {
        McpCall::ReadOnly => {}
        McpCall::Tool(action) => {
            if let Err(resp) = state.auth.authorize(&parts.headers, action) {
                return resp;
            }
        }
        McpCall::UnmappedMutation(name) => {
            tracing::warn!(tool = %name, "einsd: mutating MCP tool carries no Cedar action");
            return mako_service::error::ApiError::forbidden(format!(
                "403 Forbidden: MCP tool {name:?} mutates but carries no Cedar action, so \
                     it cannot be authorized — add it to `mutating_tool_action`"
            ))
            .into_response();
        }
    }
    let request = axum::extract::Request::from_parts(parts, axum::body::Body::from(bytes));
    state.auth.authenticate(request, next).await
}

/// Build the MCP `Router`. Merge into the main axum app at `/mcp`.
pub fn router(state: Arc<EinsdMcpState>, _shutdown: CancellationToken) -> Router {
    let handler = EinsdMcpHandler::new(Arc::clone(&state));
    let service = mako_service::mcp::service(
        move || Ok(handler.clone()),
        StreamableHttpServerConfig::default(),
    );
    Router::new()
        .route_service("/mcp", service)
        .route_layer(middleware::from_fn_with_state(state, mcp_auth_middleware))
}

#[cfg(test)]
mod contract_tests {
    use rust_decimal::dec;
    use serde::Serialize;
    use time::macros::{date, datetime};

    use super::*;
    use crate::pg::{AnlageRow, SettlementReceipt};

    /// The served tool contract is the committed `mcp.snapshot.json`
    /// (`BLESS_MCP_SNAPSHOT=1` rewrites it); the Desk generates its types from it.
    #[test]
    fn the_tool_contract_matches_the_snapshot() {
        let tools: Vec<serde_json::Value> = EinsdMcpHandler::tool_router()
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

    /// `answer` satisfies the output schema `tool` declares.
    fn holds(tool: &str, answer: &impl Serialize) -> serde_json::Value {
        let value = serde_json::to_value(answer).expect("serializes");
        mako_service::mcp::conformance::assert_structured_output(
            &EinsdMcpHandler::tool_router().list_all(),
            tool,
            &value,
        );
        value
    }

    /// A rooftop plant with every optional field set where it can be, so the
    /// nullable and the set branch of each field are both exercised across
    /// the two samples.
    fn anlage(tr_id: &str, gesetzt: bool) -> AnlageRow {
        let d = gesetzt.then_some(date!(2026 - 01 - 15));
        let x = gesetzt.then_some(dec!(1.5));
        let t = gesetzt.then_some(datetime!(2026-01-15 10:00 UTC));
        AnlageRow {
            feed_in_contract: None,
            tr_id: tr_id.to_owned(),
            tenant: "9900357000004".to_owned(),
            malo_id: "51238696012".to_owned(),
            melo_id: gesetzt.then(|| "DE0001234567890123456789012345678".to_owned()),
            eeg_gesetz: 2023,
            inbetriebnahme: date!(2024 - 03 - 01),
            leistung_kwp: dec!(9.8),
            erzeugungsart: "SOLAR".to_owned(),
            verguetungssatz_ct: dec!(8.11),
            verguetungsform: "UEBERSCHUSS".to_owned(),
            foerderendedatum: Some(date!(2044 - 12 - 31)),
            settlement_model: "VERGUETUNG".to_owned(),
            direktvermarktung: false,
            direktverm_aw_ct: x,
            direktverm_mp_id: None,
            mieter_zuschlag_ct: x,
            ausschreibungs_zuschlag_id: None,
            ist_repowering: false,
            ursprungs_inbetriebnahme: d,
            repowering_datum: d,
            parent_tr_id: None,
            kwk_anlagenart: None,
            kwk_verwendung: None,
            kwk_bmwk_feststellung: false,
            kwk_bimschg_genehmigung: d,
            kwk_verbindliche_bestellung: d,
            kwk_kostenanteil: x,
            kwk_foerderdauer_h: gesetzt.then_some(30_000),
            kwk_strom_kwh_gesamt: x,
            kwk_kwh_jahr: x,
            kwk_kwh_jahr_year: gesetzt.then_some(2026),
            flex_leistung_kw: x,
            flex_praemie_ct_kwh: x,
            status: "aktiv".to_owned(),
            mastr_registriert: gesetzt,
            mastr_nummer: gesetzt.then(|| "SEE912345678901".to_owned()),
            mastr_datum: d,
            einspeiser_id: "e-1".to_owned(),
            notes: None,
            inbetriebnahme_typ: None,
            wind_guetegrad: x,
            wind_korrekturfaktor: x,
            wind_guetefaktor_reevaluations: gesetzt.then(|| serde_json::json!([])),
            fernsteuerbarkeit_datum: d,
            sect9_fernsteuerbarkeit: false,
            sect9_begrenzung_60: true,
            wechselrichterleistung_va: x,
            settlement_state: gesetzt.then(|| "Active".to_owned()),
            is_biogas_sect51b: false,
            zuschlagswert_ct: x,
            zuschlag_datum: d,
            gebotstermin: d,
            ist_innovationsausschreibung: false,
            ist_buergerenergie: false,
            zuschlag_erloeschen_datum: d,
            mastr_violation_start: d,
            speicher_option: "KEINE".to_owned(),
            last_veraeusserungsform_switch: d,
            negative_price_qh_gesamt: 0,
            capacity_blocks: None,
            biomasse_hauptbrennstoff: None,
            biomasse_guelle_anteil: x,
            biomasse_getreide_mais_anteil: x,
            biogas_quota_kwh_ytd: dec!(0),
            biogas_quota_ytd_year: None,
            imesys_rollout_datum: d,
            pilot_wind_basis: None,
            sect51_optin_erklaert_am: d,
            nulleinspeisung_erklaert_am: d,
            nulleinspeisung_beendet_am: d,
            verguetungsanspruch_ende_2020: gesetzt.then_some(true),
            veraeusserungsform_notification_sent_at: t,
            foerderung_alert_sent_at: t,
            created_at: datetime!(2024-03-01 09:00 UTC),
            updated_at: datetime!(2026-01-15 10:00 UTC),
        }
    }

    #[test]
    fn get_plant_answers_its_declared_schema() {
        let v = holds("get_plant", &anlage("TR-1", true));
        assert_eq!(v["inbetriebnahme"], "2024-03-01", "a date is YYYY-MM-DD");
        assert_eq!(v["leistung_kwp"], "9.8", "a decimal is a string");
        holds("get_plant", &anlage("TR-2", false));
    }

    fn zeile(tr_id: &str, foerderendedatum: Option<&str>) -> AnlageZeile {
        AnlageZeile {
            tr_id: tr_id.to_owned(),
            malo_id: "51238696012".to_owned(),
            erzeugungsart: "SOLAR".to_owned(),
            leistung_kwp: dec!(9.8),
            foerderendedatum: foerderendedatum.map(str::to_owned),
        }
    }

    #[test]
    fn list_expiring_answers_its_declared_schema() {
        holds(
            "list_expiring",
            &AuslaufendeAnlagen {
                horizon_days: 180,
                gesamt: 3,
                plants: vec![zeile("TR-1", Some("2044-12-31")), zeile("TR-2", None)],
                weiter: Some("TR-2".to_owned()),
            },
        );
    }

    #[test]
    fn list_unsettled_plants_answers_its_declared_schema() {
        holds(
            "list_unsettled_plants",
            &UnabgerechneteAnlagen {
                billing_year: 2026,
                billing_month: 10,
                gesamt: 1,
                plants: vec![zeile("TR-1", None)],
                weiter: None,
            },
        );
    }

    #[test]
    fn list_settlements_answers_its_declared_schema() {
        let original = SettlementReceipt {
            id: uuid::Uuid::nil(),
            tr_id: "TR-1".to_owned(),
            billing_year: 2026,
            billing_month: 9,
            settlement_model: "VERGUETUNG".to_owned(),
            einspeisemenge_kwh: Some(dec!(812.400)),
            settlement_eur: Some(dec!(65.88564)),
            status: "calculated".to_owned(),
            error_detail: None,
            payout_hold_reason: None,
            faelligkeitsdatum: Some(date!(2026 - 10 - 15)),
            settled_at: datetime!(2026-10-02 08:00 UTC),
            gutschrift_nummer: Some("GS-EEG-TR-1-2026-09".to_owned()),
            is_correction: false,
            correction_of: None,
            correction_reason: None,
            rated_charges: Vec::new(),
        };
        let abgelehnt = SettlementReceipt {
            id: uuid::Uuid::max(),
            tr_id: "TR-1".to_owned(),
            settlement_model: "VERGUETUNG".to_owned(),
            einspeisemenge_kwh: None,
            settlement_eur: None,
            status: "no_data".to_owned(),
            error_detail: Some("edmd has no Einspeisemenge for 2026-09".to_owned()),
            faelligkeitsdatum: None,
            gutschrift_nummer: None,
            is_correction: true,
            correction_of: Some(uuid::Uuid::nil()),
            correction_reason: Some("MSCONS-Korrektur".to_owned()),
            rated_charges: Vec::new(),
            ..original
        };
        let original = SettlementReceipt {
            id: uuid::Uuid::nil(),
            tr_id: "TR-1".to_owned(),
            billing_year: 2026,
            billing_month: 9,
            settlement_model: "VERGUETUNG".to_owned(),
            einspeisemenge_kwh: Some(dec!(812.400)),
            settlement_eur: Some(dec!(65.88564)),
            status: "calculated".to_owned(),
            error_detail: None,
            payout_hold_reason: None,
            faelligkeitsdatum: Some(date!(2026 - 10 - 15)),
            settled_at: datetime!(2026-10-02 08:00 UTC),
            gutschrift_nummer: Some("GS-EEG-TR-1-2026-09".to_owned()),
            is_correction: false,
            correction_of: None,
            correction_reason: None,
            rated_charges: Vec::new(),
        };
        let v = holds(
            "list_settlements",
            &Abrechnungen {
                tr_id: "TR-1".to_owned(),
                count: 2,
                saturated: false,
                settlements: vec![abgelehnt, original],
            },
        );
        assert_eq!(v["settlements"][0]["settled_at"], "2026-10-02T08:00:00Z");
    }

    #[test]
    fn list_plants_without_mastr_answers_its_declared_schema() {
        holds(
            "list_plants_without_mastr",
            &AnlagenOhneMastr {
                gesamt: 2,
                weiter: None,
                total_monthly_penalty_eur: dec!(98.0),
                plants: vec![
                    AnlageOhneMastr {
                        tr_id: "TR-1".to_owned(),
                        malo_id: "51238696012".to_owned(),
                        erzeugungsart: "SOLAR".to_owned(),
                        leistung_kwp: dec!(9.8),
                        eeg_gesetz: 2023,
                        monthly_penalty_eur: Some(dec!(98.0)),
                        regime: "§52 Abs. 1 Nr. 11 i.V.m. Abs. 2 EEG 2023: 10 €/kW/Monat"
                            .to_owned(),
                    },
                    AnlageOhneMastr {
                        tr_id: "TR-2".to_owned(),
                        malo_id: "51238696012".to_owned(),
                        erzeugungsart: "WIND_ONSHORE".to_owned(),
                        leistung_kwp: dec!(3000),
                        eeg_gesetz: 2017,
                        monthly_penalty_eur: None,
                        regime: "EEG ≤2021 via §100: Vergütung auf null — keine Pflichtzahlung"
                            .to_owned(),
                    },
                ],
                regulatory_note: "Register all plants.".to_owned(),
            },
        );
    }

    #[test]
    fn explain_settlement_answers_its_declared_schema() {
        // The stored `positions_json` shape parses into the typed position.
        let positions: Vec<Abrechnungsposition> = serde_json::from_value(serde_json::json!([{
            "description": "Einspeisevergütung",
            "legal_basis": "§21 EEG 2023",
            "kwh": "812.400",
            "rate_ct_kwh": "8.11",
            "eur": "65.88564"
        }]))
        .expect("the stored position shape parses");
        holds(
            "explain_settlement",
            &AbrechnungsErklaerung {
                tr_id: "TR-1".to_owned(),
                billing_year: 2026,
                billing_month: 9,
                settlement_model: "VERGUETUNG".to_owned(),
                status: "calculated".to_owned(),
                einspeisemenge_kwh: Some(dec!(812.400)),
                settlement_eur: Some(dec!(65.88564)),
                pflichtzahlung_eur: None,
                verlaengerungsanspruch_qh: 0,
                billing_days_fraction: Some(dec!(1)),
                settled_at: "2026-10-02T08:00:00Z".to_owned(),
                positions,
                interpretation: "Settlement for 2026/09".to_owned(),
            },
        );
    }

    /// Each shared read's tool and its REST twin: the tool's output schema
    /// (schemars) and the route's documented `200` (utoipa) are one shape.
    #[test]
    fn every_shared_read_answers_its_rest_twins_shape() {
        let doc = serde_json::to_value(crate::routes::openapi_document()).expect("serializes");
        let tools = EinsdMcpHandler::tool_router().list_all();
        for (tool, path) in [
            ("get_plant", "/api/v1/anlagen/{tr_id}"),
            ("list_expiring", "/api/v1/anlagen/foerderung-auslaufend"),
            ("list_plants_without_mastr", "/api/v1/anlagen/ohne-mastr"),
            ("list_settlements", "/api/v1/anlagen/{tr_id}/settlements"),
            (
                "explain_settlement",
                "/api/v1/anlagen/{tr_id}/settlements/{year}/{month}/erklaerung",
            ),
            (
                "list_unsettled_plants",
                "/api/v1/anlagen/unabgerechnet/{year}/{month}",
            ),
        ] {
            mako_service::mcp::conformance::assert_rest_twin(&tools, tool, &doc, path);
            assert!(
                crate::reads::tool_action(tool).is_some(),
                "{tool} is a shared read and authorizes with its REST twin's action"
            );
        }
    }

    /// The document `GET /api/v1/openapi.json` serves is the committed
    /// `openapi.json` (`BLESS_MCP_SNAPSHOT=1` rewrites it).
    #[test]
    fn the_openapi_document_matches_the_committed_one() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("openapi.json");
        mako_service::openapi::assert_committed(&crate::routes::openapi_document(), &path);
    }

    /// A shared read's `tools/call` clears the Cedar action its REST route
    /// checks, not just the blanket `use-mcp`; a tool with no twin does not.
    #[test]
    fn a_shared_read_tool_authorizes_with_its_rest_action() {
        let call = |name: &str| {
            serde_json::to_vec(&serde_json::json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": name, "arguments": {} }
            }))
            .expect("serializes")
        };
        for (tool, action) in [
            ("get_plant", "read-anlage"),
            ("list_expiring", "read-anlage"),
            ("list_plants_without_mastr", "read-anlage"),
            ("list_settlements", "read-settlement"),
            ("explain_settlement", "read-settlement"),
            ("list_unsettled_plants", "read-settlement"),
            ("trigger_settle", "run-settlement"),
        ] {
            match classify(&call(tool)) {
                McpCall::Tool(a) => assert_eq!(a, action, "{tool}"),
                _ => panic!("{tool} must clear {action}"),
            }
        }
        assert!(matches!(classify(&call("list_plants")), McpCall::ReadOnly));
    }
}
