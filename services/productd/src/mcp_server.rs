//! MCP server for `productd` — Product & Tariff Catalog (LF role).
//!
//! ## Tools (16)
//!
//! | Tool | Description |
//! |---|---|
//! | `get_policy` | The operator policy and posture this deployment runs under |
//! | `list_products` | List products for an LF MP-ID |
//! | `get_product` | Get a single product with full Tarifpreisblatt JSONB |
//! | `get_product_history` | Full version history for a product (includes energiemix) |
//! | `resolve_product` | The version of a product code in force on a given day |
//! | `get_epex_price` | Get EPEX day-ahead 15-min MTU prices for a date |
//! | `list_angebote` | List B2B quotations (Angebote) — filter by status |
//! | `get_angebot` | Fetch a single Angebot with enriched positions and variants |
//! | `get_angebot_summary` | Summarise an Angebot in plain text for sales staff |
//! | `check_41a_epex_status` | Check if EPEX D-1 prices are current (§41a compliance) |
//! | `get_product_energiemix` | Get §42 EnWG Energiemix disclosure for a product |
//! | `validate_tariff_config` | Validate Tarifpreisblatt JSONB before PUT (same logic as REST) |
//! | `explain_invoice_position` | Explain how a preistyp maps to a billing output + formula |
//! | `get_comparison_feed` | Retrieve the § 41c comparison portal feed (proxies the REST endpoint) |
//! | `list_webhook_endpoints` | The webhook endpoints, as `GET /api/v1/webhooks/endpoints` answers |
//! | `list_webhook_deliveries` | One endpoint's deliveries, as `GET /api/v1/webhooks/endpoints/{id}/deliveries` answers |
//!
//! ## Prompts (3)
//!
//! | Prompt | Description |
//! |---|---|
//! | `configure-41a-tariff` | Step-by-step: configure a §41a EPEX dynamic tariff product |
//! | `assign-product` | Where a MaLo→product assignment is made (vertragd), and productd's part in it |
//! | `create-b2b-quotation` | Step-by-step: create a formal B2B Angebot for a C&I customer |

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
use serde::Deserialize;
use sqlx::PgPool;
use std::sync::Arc;

#[derive(Clone)]
pub struct ProductdMcpState {
    pub pool: PgPool,
    pub tenant: String,
    /// The configured Lieferant MP-ID the catalogue sells under.
    pub lf_mp_id: String,
    pub auth: mako_service::mcp_auth::McpAuth,
    /// The posture report the runner built at boot, served by `get_policy`.
    pub policy: Arc<mako_service::policy::PolicyReport>,
}

// ── Parameter types ───────────────────────────────────────────────────────────

/// A tool that takes no arguments.
///
/// **Not `serde_json::Value`.** Its JSON Schema is the empty schema — no
/// `type` — and the MCP specification requires a tool's `inputSchema` to have
/// root type `object`. `rmcp` asserts that while building the router, so a
/// single argument-less tool declared as `Parameters<serde_json::Value>`
/// panics the whole service at startup. Nothing else catches it: the router is
/// built in `main`, and no test starts the binary.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct NoParams {}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ResolveProductParams {
    pub lf_mp_id: String,
    pub product_code: String,
    /// ISO date; defaults to today.
    pub as_of: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct CustomerProductParams {
    pub malo_id: String,
    pub lf_mp_id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct GetAngebotParams {
    /// UUID of the Angebot.
    pub id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ValidateTariffConfigParams {
    /// LF MP-ID (BDEW Codenummer) owning this product.
    pub lf_mp_id: String,
    /// Product category: STROM|GAS|WAERME|WASSER|SOLAR|EEG|EINSPEISUNG|WAERMEPUMPE|WALLBOX|HEMS|EMOBILITY|ENERGIEDIENSTLEISTUNG|BUNDLE|SHARING
    pub category: String,
    /// Full Tarifpreisblatt JSONB payload to validate.
    pub data: serde_json::Value,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ExplainInvoicePositionParams {
    /// LF MP-ID.
    pub lf_mp_id: String,
    /// Product code to look up.
    pub product_code: String,
    /// The preistyp to explain (e.g. GRUNDPREIS, ARBEITSPREIS_EINTARIF, LEISTUNGSPREIS).
    pub preistyp: String,
}

// ── MCP handler ────────────────────────────────────────────────────────────────

#[derive(Clone)]
pub struct ProductdMcpHandler {
    state: Arc<ProductdMcpState>,
    tool_router: ToolRouter<ProductdMcpHandler>,
    #[expect(
        dead_code,
        reason = "rmcp's `#[tool_handler]` / `#[prompt_handler]` call `Self::tool_router()` / `Self::prompt_router()` per request; the stored router is never read"
    )]
    prompt_router: PromptRouter<ProductdMcpHandler>,
}

#[tool_router]
impl ProductdMcpHandler {
    fn new(
        state: Arc<ProductdMcpState>,
        api: &Router,
        doc: &utoipa::openapi::OpenApi,
    ) -> anyhow::Result<Self> {
        let mut tool_router = Self::tool_router();
        mako_service::mcp::read_tools::register(&mut tool_router, api, doc)?;
        Ok(Self {
            state,
            tool_router,
            prompt_router: Self::prompt_router(),
        })
    }

    #[tool(
        description = "The operator policy and posture this productd deployment runs under: each entry with its value and whether it was set or defaulted. Read-only; a setting changes only by editing the config and restarting.",
        meta = mako_service::mcp::read_meta(),
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn get_policy(&self) -> Result<CallToolResult, McpError> {
        ContentBlock::json(serde_json::to_value(&*self.state.policy).unwrap_or_default())
            .map(|b| CallToolResult::success(vec![b]))
            .map_err(|e| McpError::internal_error(e.message, None))
    }

    // ── Product catalog ───────────────────────────────────────────────────────

    #[tool(
        description = "Resolve a product version: the definition of `product_code` that is in \
                       force on `as_of` (default today). Which product a MaLo is billed on is a \
                       contract fact and lives in vertragd — ask `vertragd/get_malo_produkt` for \
                       that, then this for the prices.",
        meta = mako_service::mcp::read_meta(),
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn resolve_product(
        &self,
        Parameters(p): Parameters<ResolveProductParams>,
    ) -> Result<CallToolResult, McpError> {
        let as_of = match p.as_of.as_deref() {
            Some(s) => Some(
                time::Date::parse(s, &time::format_description::well_known::Iso8601::DEFAULT)
                    .map_err(|_| McpError::invalid_params("as_of must be YYYY-MM-DD", None))?,
            ),
            None => None,
        };
        let row = crate::pg::fetch_product(
            &self.state.pool,
            &p.lf_mp_id,
            &self.state.tenant,
            &p.product_code,
            as_of,
        )
        .await
        .map_err(|e| McpError::internal_error(e.to_string(), None))?;
        ContentBlock::json(serde_json::json!({
            "lf_mp_id": p.lf_mp_id,
            "product_code": p.product_code,
            "as_of": p.as_of,
            "product": row,
            "hinweis": if row.is_none() {
                "Keine Version dieses Produkts ist an diesem Tag gültig —                  valid_from/valid_to prüfen."
            } else {
                "Beide Grenzen werden angewandt: ein zurückgezogenes Produkt bepreist                  die Vergangenheit weiter, aber keinen neuen Zeitraum."
            },
        }))
        .map(|b| CallToolResult::success(vec![b]))
        .map_err(|e| McpError::internal_error(e.message, None))
    }

    // ── Angebot (B2B Quotation, B4) ───────────────────────────────────────────

    #[tool(
        description = "Summarise an Angebot (B2B quotation) for sales staff review. \
Returns a concise plain-text summary: customer, products, Jahreskosten (netto/brutto), \
Varianten comparison table, validity window, and next-action instructions. \
Use before sending an Angebot to a C&I customer to verify correctness.",
        meta = mako_service::mcp::read_meta(),
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn get_angebot_summary(
        &self,
        Parameters(p): Parameters<GetAngebotParams>,
    ) -> Result<CallToolResult, McpError> {
        use crate::pg::fetch_angebot;
        let id: uuid::Uuid =
            p.id.parse()
                .map_err(|_| McpError::invalid_params("id must be a valid UUID", None))?;
        let a = match fetch_angebot(&self.state.pool, id, &self.state.tenant).await {
            Ok(Some(a)) => a,
            Ok(None) => {
                return Err(McpError::invalid_params(
                    format!("Angebot {id} not found"),
                    None,
                ));
            }
            Err(e) => return Err(McpError::internal_error(e.to_string(), None)),
        };

        let customer = a.interessent_name.as_deref().unwrap_or_else(|| {
            a.customer_id
                .map(|_| "existing customer")
                .unwrap_or("unknown")
        });

        let pos_count = a.positionen.as_array().map(|v| v.len()).unwrap_or(0);
        let var_count = a.varianten.as_array().map(|v| v.len()).unwrap_or(0);

        let summary = format!(
            "Angebot {nr} ({status})\n\
             Customer: {customer}\n\
             Products: {pos_count} position(s)\n\
             Jahreskosten netto: {netto} EUR\n\
             Jahreskosten brutto: {brutto} EUR (inkl. USt)\n\
             Variants: {var_count}\n\
             Valid until: {gueltig}\n\
             Lieferbeginn: {lb}\n\
             Laufzeit: {laufzeit} Monate\n\
             ---\n\
             Next actions:\n\
             - Review: GET /api/v1/angebote/{id}\n\
             - Send: POST /api/v1/angebote/{id}/versenden\n\
             - Accept: POST /api/v1/angebote/{id}/annehmen  {{ gewaehlte_variante: 0 }}\n\
             - Decline: POST /api/v1/angebote/{id}/ablehnen",
            nr = a.angebotsnummer,
            status = a.status,
            netto = a
                .jahreskosten_netto_eur
                .map(|d| d.to_string())
                .unwrap_or_else(|| "—".to_owned()),
            brutto = a
                .jahreskosten_brutto_eur
                .map(|d| d.to_string())
                .unwrap_or_else(|| "—".to_owned()),
            gueltig = a.gueltig_bis,
            lb = a
                .lieferbeginn
                .map(|d| d.to_string())
                .unwrap_or_else(|| "TBD".to_owned()),
            laufzeit = a.laufzeit_monate,
            id = a.id,
        );

        Ok(CallToolResult::success(vec![ContentBlock::text(summary)]))
    }

    #[tool(
        description = "Check §41a EnWG EPEX Day-Ahead import status. Returns the latest date for \
                       which EPEX prices are imported and whether tomorrow's prices are already \
                       available. Critical for §41a compliance: D-1 prices must be imported before \
                       billing can proceed for dynamic tariff customers.",
        meta = mako_service::mcp::read_meta(),
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn check_41a_epex_status(
        &self,
        Parameters(_): Parameters<NoParams>,
    ) -> Result<CallToolResult, McpError> {
        use crate::pg::fetch_epex_latest_date;

        let latest = fetch_epex_latest_date(&self.state.pool)
            .await
            .map_err(|e| McpError::internal_error(e.to_string(), None))?;

        // The delivery day an EPEX series is keyed on is a Europe/Berlin
        // calendar date, so it comes from the one calendar the platform counts
        // business dates in rather than off the UTC clock.
        let today_de = mako_fristen::heute();
        let tomorrow_de = today_de.next_day().unwrap_or(today_de);

        let status = match latest {
            None => "CRITICAL: No EPEX prices in database. §41a dynamic tariff billing is \
                 impossible. Import prices via PUT /api/v1/epex-prices/{date}."
                .to_owned(),
            Some(d) if d >= tomorrow_de => {
                format!(
                    "OK: EPEX prices are current. Latest date: {d}. \
                     Tomorrow ({tomorrow_de}) is covered. §41a billing can proceed.",
                )
            }
            Some(d) if d == today_de => {
                format!(
                    "WARNING: EPEX prices available through today ({d}) but tomorrow \
                     ({tomorrow_de}) is missing. Day-Ahead prices for tomorrow are \
                     typically published by EPEX SPOT at ~13:00 CET. If it is after \
                     14:00 CET, trigger import immediately.",
                )
            }
            Some(d) => {
                let gap = (today_de - d).whole_days();
                format!(
                    "CRITICAL: EPEX prices are {gap} day(s) stale! Latest: {d}, \
                     today: {today_de}. §41a dynamic tariff customers cannot be \
                     billed. Immediate action required.",
                )
            }
        };

        Ok(CallToolResult::success(vec![ContentBlock::text(status)]))
    }

    #[tool(
        description = "Validate a Tarifpreisblatt JSONB payload BEFORE submitting it via PUT. \
                       Runs the same BO4E schema validation as the REST endpoint: checks _typ, \
                       sparte, tariftyp, kundentypen, registeranzahl, berechnungsparameter enums, \
                       and the 30-value preistyp whitelist. Returns 'VALID' with field summary, \
                       or structured errors per invalid field. Use to prevent 422 rejections.",
        meta = mako_service::mcp::read_meta(),
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn validate_tariff_config(
        &self,
        Parameters(p): Parameters<ValidateTariffConfigParams>,
    ) -> Result<CallToolResult, McpError> {
        // Single-source of truth: run the EXACT validation the PUT endpoint
        // runs (`crate::handlers::normalize_tarifpreisblatt`), so config that
        // this tool blesses cannot be rejected by the write path and vice
        // versa.
        let category = p.category.to_uppercase();
        match crate::handlers::normalize_tarifpreisblatt(&category, p.data.clone()) {
            Ok(_) => Ok(CallToolResult::success(vec![ContentBlock::text(format!(
                "VALID: category={category}. The payload passes the same validation as \
                 PUT /api/v1/products/{{lf}}/{{code}} (preistyp whitelist, _typ/_version, \
                 scalar preisstaffeln, sparte↔category, BO4E Tarifpreisblatt roundtrip)."
            ))])),
            Err(e) => Ok(CallToolResult::success(vec![ContentBlock::text(format!(
                "INVALID: {e}"
            ))])),
        }
    }

    #[tool(
        description = "Explain how a specific tariff preistyp position maps to a billingd \
                       invoice output. Given a product_code and preistyp, returns the billing \
                       formula, which billing engine method it invokes, the BO4E Rechnungsposition \
                       type it produces, and the applicable regulatory basis (e.g. §3 StromStG). \
                       For EPEX-linked products (dyn_source=epex-spot-day-ahead) shows which \
                       15-min EPEX prices are required and how §41a iMSys guard applies.",
        meta = mako_service::mcp::read_meta(),
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn explain_invoice_position(
        &self,
        Parameters(p): Parameters<ExplainInvoicePositionParams>,
    ) -> Result<CallToolResult, McpError> {
        use crate::pg::fetch_product;

        let product = match fetch_product(
            &self.state.pool,
            &p.lf_mp_id,
            &self.state.tenant,
            &p.product_code,
            None,
        )
        .await
        {
            Ok(Some(pr)) => pr,
            Ok(None) => {
                return Err(McpError::resource_not_found(
                    format!("product {}/{} not found", p.lf_mp_id, p.product_code),
                    None,
                ));
            }
            Err(e) => return Err(McpError::internal_error(e.to_string(), None)),
        };

        let preistyp = p.preistyp.to_uppercase();
        let is_dynamic = product.dyn_source.as_deref() == Some("epex-spot-day-ahead");

        let explanation = match preistyp.as_str() {
            "GRUNDPREIS" => "GRUNDPREIS: Fixed base charge, priced per day.\n\
                 Formula: grundpreis_ct_per_day / 100 × prorate_days = EUR\n\
                 (the rate is per DAY, so the period length enters exactly once)\n\
                 energy-billing: ElectricityProvider::bill() → grundpreis_position()\n\
                 BO4E output: Rechnungsposition { preistyp: Grundpreis }\n\
                 Legal basis emitted on the position: §41 EnWG (supply-contract content).\n\
                 Note: §10 StromGVV is Vertragsstrafe, not the Grundpreis — in \
                 Grundversorgung the price term is §5 StromGVV.".to_owned(),
            "ARBEITSPREIS_EINTARIF" => "ARBEITSPREIS_EINTARIF: Single-rate consumption charge.\n\
                 Formula: arbeitspreis_ct_per_kwh / 100 × billable_kwh = EUR\n\
                 Graduated products (block_tiers) go through billing::Tariff::Graduated instead.\n\
                 energy-billing: ElectricityProvider::bill()\n\
                 BO4E: Rechnungsposition { preistyp: ArbeitspreisEintarif }\n\
                 §41a guard: If dyn_source=epex-spot-day-ahead, customer MaLo MUST have iMSys=true or BillingError.".to_owned(),
            "ARBEITSPREIS_HT" | "ARBEITSPREIS_NT" => format!(
                "{preistyp}: Dual-rate (HT/NT) consumption charge.\n\
                 Formula: arbeitspreis_{{ht,nt}}_ct_per_kwh / 100 × kwh_in_that_band = EUR\n\
                 energy-billing: ElectricityProvider::bill(), one position per register\n\
                 Selected only when the METER reports both registers AND the PRODUCT \
                 prices both bands; a half-priced Zweitarif is refused by validate_warnings.\n\
                 Requires ZaehlzeitRegister TOU definition from marktd GET /zaehler/{{id}}/zaehlzeitdefinitionen."
            ),
            "LEISTUNGSPREIS" => "LEISTUNGSPREIS: Demand charge (RLM/C&I only).\n\
                 Formula: leistungspreis_strom_ct_per_kw_month / 100 × billed_months × spitzenleistung_kw = EUR\n\
                 (the rate is per kW and MONTH, so it prorates to the billed period)\n\
                 energy-billing: ElectricityProvider::bill()\n\
                 Source: edmd MeterBillingPeriod.spitzenleistung_kw\n\
                 Legal basis emitted on the position: §41 EnWG.".to_owned(),
            "EEG_VERGUETUNG" => "EEG_VERGUETUNG: Feed-in tariff credit (negative billing position).\n\
                 Formula: -(kwh × verguetungssatz_ct / 100) = EUR credit\n\
                 einsd settlement, or energy-billing's Einspeisung provider\n\
                 Legal: §21 EEG 2023".to_owned(),
            pt if is_dynamic => format!(
                "{pt} on dynamic tariff (dyn_source=epex-spot-day-ahead):\n\
                 Formula: EPEX_Spot[q] × kwh[q] / 100 for each 15-min MTU q\n\
                 Requires: productd epex_prices for each day in billing period\n\
                 §41a guard: Customer MaLo must have iMSys=true (billingd enforces)\n\
                 Missing EPEX prices → BillingError (billingd does NOT fall back silently)"
            ),
            pt => format!(
                "{pt}: mako-extended preistyp.\n\
                 See VALID_PREISTYPEN in productd handlers.rs for full billing formula documentation.\n\
                 Product category: {}, dyn_source: {:?}",
                product.category,
                product.dyn_source.as_deref().unwrap_or("none")
            ),
        };

        Ok(CallToolResult::success(vec![ContentBlock::text(
            explanation,
        )]))
    }
}

// ── Prompts ────────────────────────────────────────────────────────────────────

#[prompt_router]
impl ProductdMcpHandler {
    #[prompt(
        name = "configure-41a-tariff",
        description = "Step-by-step: configure a §41a EPEX dynamic tariff product for iMSys customers"
    )]
    async fn configure_41a_tariff_prompt(&self) -> Vec<PromptMessage> {
        vec![
            PromptMessage::new_text(
                Role::User,
                "How do I configure a §41a EPEX dynamic tariff for iMSys customers?",
            ),
            PromptMessage::new_text(
                Role::Assistant,
                "§ 41a Abs. 2 EnWG obliges every Stromlieferant, since 1 January 2025, to offer a dynamic tariff to a Letztverbraucher with an iMSys.\n\n\
                 Steps:\n\n\
                 1. Create the product in productd:\n\
                    PUT /api/v1/products/{lf_mp_id}/STROM-EPEX-01\n\
                    {\n\
                      \"category\": \"STROM\",\n\
                      \"name\": \"Dynamischer Stromtarif §41a\",\n\
                      \"data\": {\n\
                        \"dynamic_epex\": true,\n\
                        \"grundpreis_ct_per_day\": \"5.0\",\n\
                        \"tarifpreise\": [{ \"preistyp\": \"GRUNDPREIS\", ... }]\n\
                      }\n\
                    }\n\n\
                 2. Import EPEX D-1 prices daily, once EPEX has published the day-ahead auction:\n\
                    PUT /api/v1/epex-prices/YYYY-MM-DD\n\
                    { \"prices\": [ct_h0, ct_h1, ..., ct_h23] }  -- 24 values\n\n\
                 3. Put iMSys-eligible MaLos on it via vertragd:\n\
                    POST vertragd /api/v1/vertraege/{id}/tarifwechsel\n\
                    { \"komp_id\": \"…\", \"new_product_code\": \"STROM-EPEX-01\", \"wirksamkeit\": \"YYYY-MM-DD\",\n\
                      \"initiator\": \"LIEFERANT\", \"preise\": [{ \"bezeichnung\": \"Arbeitspreis\", … }] }\n\n\
                 4. billingd auto-detects dynamic_epex=true:\n\
                    - Fetches 15-min Lastgang from edmd\n\
                    - Joins each 15-min interval against the EPEX price for that MTU\n\
                    - NNE from marktd (PreisblattNetznutzung) added as pass-through\n\n\
                 5. Verify: use get_epex_price to check prices are imported for upcoming dates.",
            ),
        ]
    }

    #[prompt(
        name = "assign-product",
        description = "Step-by-step: put a delivery point on a tariff product"
    )]
    async fn assign_product_prompt(&self) -> Vec<PromptMessage> {
        vec![
            PromptMessage::new_text(Role::User, "How do I assign a tariff product to a MaLo?"),
            PromptMessage::new_text(
                Role::Assistant,
                "Not here. Which product a MaLo is on is a contract fact — agreeing it is a \
                 Tarifwechsel under § 41 Abs. 5 EnWG — so it lives in vertragd:\n\n\
                 POST vertragd /api/v1/vertraege/{vertrag_id}/tarifwechsel\n\
                 { \"komp_id\": \"…\", \"new_product_code\": \"STROM-SLP-01\",\n\
                   \"wirksamkeit\": \"2026-01-01\", \"initiator\": \"KUNDE\" }\n\n\
                 `initiator` says who is changing the tariff. LIEFERANT owes the § 41 Abs. 5 \
                 notice and must carry `preise` (the Umfang of the change); KUNDE is an agreed \
                 switch and carries no Sonderkündigungsrecht.\n\n\
                 vertragd enforces the Preisgarantie and the § 41 Abs. 5 notice period, and \
                 writes a valid-time slice. A future wirksamkeit is simply a slice that \
                 starts then.\n\n\
                 productd's part is the catalogue: `list_products` to pick a code, \
                 `resolve_product` to see what it costs on a given day.\n\
                 Verify the assignment with vertragd `get_malo_produkt { malo_id }`.",
            ),
        ]
    }

    #[prompt(
        name = "create-b2b-quotation",
        description = "Step-by-step: create a formal B2B Angebot (quotation) for a C&I or RLM customer"
    )]
    async fn create_b2b_quotation_prompt(&self) -> Vec<PromptMessage> {
        vec![
            PromptMessage::new_text(
                Role::User,
                "How do I create a formal B2B price quotation for a C&I customer?",
            ),
            PromptMessage::new_text(
                Role::Assistant,
                "The B2B Angebot workflow (B4) — step by step:\n\n\
                 ## 1. Create the Angebot (draft)\n\
                 POST /api/v1/angebote\n\
                 {\n\
                   \"customer_id\": \"<UUID from vertragd>\",   -- or use interessent_name for prospects\n\
                   \"gueltig_bis\": \"2026-08-25\",            -- today + 14 days if omitted\n\
                   \"lieferbeginn\": \"2027-01-01\",\n\
                   \"laufzeit_monate\": 24,\n\
                   \"positionen\": [{\n\
                     \"product_code\": \"STROM-RLM-2027\",\n\
                     \"sparte\": \"STROM\",\n\
                     \"jahresverbrauch_kwh\": \"1500000\",       -- 1500 MWh/year\n\
                     \"leistung_kw\": \"500\",                   -- for Leistungspreis\n\
                     \"nne_arbeitspreis_ct_per_kwh\": \"1.20\",  -- from marktd /preisblaetter\n\
                     \"nne_grundpreis_eur_per_year\": \"2400\",\n\
                     \"ka_ct_per_kwh\": \"0.11\"\n\
                   }],\n\
                   \"varianten\": [\n\
                     { \"label\": \"12 Monate Festpreis\", \"laufzeit_monate\": 12, \"rabatt_pct\": null },\n\
                     { \"label\": \"24 Monate mit 3% Treuerabatt\", \"laufzeit_monate\": 24, \"rabatt_pct\": \"3.0\" }\n\
                   ]\n\
                 }\n\n\
                 Returns: { id, angebotsnummer, jahreskosten_netto_eur, jahreskosten_brutto_eur }\n\n\
                 ## 2. Review the quotation\n\
                 get_angebot_summary { id }\n\
                 -- verify pricing, NNE pass-through, Varianten comparison\n\n\
                 ## 3. Send to customer\n\
                 POST /api/v1/angebote/{id}/versenden\n\
                 -- transitions ANGELEGT → VERSANDT\n\
                 -- also available: PUT /api/v1/angebote/{id} to update pricing before sending\n\n\
                 ## 4. Customer accepts (digital acceptance)\n\
                 POST /api/v1/angebote/{id}/annehmen\n\
                 { \"gewaehlte_variante\": 1 }  -- index into varianten array (0 = base offer)\n\
                 -- Enqueues de.mako.tarif.angebot.angenommen with the acceptance → ERP/vertragd creates Rahmenvertrag\n\n\
                 ## 5. Contract creation (automated via ERP webhook)\n\
                 -- ERP receives de.mako.tarif.angebot.angenommen with positionen + chosen variant\n\
                 -- Creates Rahmenvertrag + N x Versorgungsvertrag in vertragd\n\
                 -- Returns rahmenvertrag_id → productd links the Angebot when the delivery completes\n\n\
                 ## Key facts\n\
                 - Angebot expires automatically after gueltig_bis (background worker)\n\
                 - jahreskosten includes NNE + KA if supplied in positionen\n\
                 - Varianten side-by-side comparison: different laufzeit/rabatt/products\n\
                 - the customer is bound from annehmen; a B2B customer is no Verbraucher, so no Widerrufsrecht applies (§ 312g Abs. 1 BGB grants it to the Verbraucher)\n\
                 - NNE data source: marktd GET /api/v1/preisblaetter/{nb_mp_id}",
            ),
        ]
    }
}

// ── ServerHandler ─────────────────────────────────────────────────────────────

#[tool_handler(router = self.tool_router)]
#[prompt_handler]
impl ServerHandler for ProductdMcpHandler {
    /// The revisions every mako MCP server speaks, not the SDK's set.
    fn supported_protocol_versions(
        &self,
    ) -> std::borrow::Cow<'static, [rmcp::model::ProtocolVersion]> {
        mako_service::mcp::supported_revisions()
    }

    fn get_info(&self) -> ServerConfig {
        InitializeResult::new(
            ServerCapabilities::builder().enable_tools().enable_prompts().build(),
        )
        .with_server_info(Implementation::new("productd", env!("CARGO_PKG_VERSION")))
        .with_instructions(
            "productd MCP -- Product & Tariff Catalog (LF role).\n\
             Single source of truth for retail products the LF sells to end customers.\n\
             Categories: STROM/GAS/WAERME/WASSER/SOLAR/EEG/EINSPEISUNG/WAERMEPUMPE/WALLBOX/HEMS/EMOBILITY/ENERGIEDIENSTLEISTUNG/BUNDLE/SHARING.\n\
             Also manages EPEX Spot day-ahead prices for §41a dynamic tariffs (iMSys, mandatory since Jan 2025).\n\
             B2B Angebote (formal quotations) for C&I/RLM customers: lifecycle ANGELEGT→VERSANDT→ANGENOMMEN/ABGELEHNT/ABGELAUFEN.\n\n\
             Key tools:\n\
             - list_products: survey the tariff catalog\n\
             - resolve_product: what a product code costs on a given day\n\
             - get_epex_price: verify D-1 EPEX prices are imported\n\
             - list_angebote: see open B2B quotations\n\
             - get_angebot_summary: human-readable quotation summary for sales review\n\n\
             Role: LF only. NB network tariffs (PreisblattNetznutzung) are in marktd.",
        )
    }
}

// ── Auth middleware + router ──────────────────────────────────────────────────

async fn mcp_auth_middleware(
    axum::extract::State(state): axum::extract::State<Arc<ProductdMcpState>>,
    request: axum::extract::Request,
    next: Next,
) -> axum::response::Response {
    state.auth.authenticate(request, next).await
}

pub fn router(
    state: Arc<ProductdMcpState>,
    api: &Router,
    doc: &utoipa::openapi::OpenApi,
) -> anyhow::Result<Router> {
    let handler = ProductdMcpHandler::new(Arc::clone(&state), api, doc)?;
    let service = mako_service::mcp::service(
        move || Ok(handler.clone()),
        StreamableHttpServerConfig::default(),
    );
    Ok(Router::new()
        .route_service("/mcp", service)
        .route_layer(middleware::from_fn_with_state(state, mcp_auth_middleware)))
}

#[tokio::test]
async fn the_tool_contract_matches_the_snapshot() {
    let pool = sqlx::postgres::PgPoolOptions::new()
        .connect_lazy("postgres://unused@127.0.0.1:1/unused")
        .expect("a lazy pool opens no connection");
    let subs = mako_service::subscriptions::Subscriptions::new(
        pool,
        "productd",
        "9900357000004",
        mako_service::subscriptions::SubscriptionsConfig::default(),
    );
    let doc = crate::daemon::api(&subs).split_for_parts().1;
    let mut router = ProductdMcpHandler::tool_router();
    mako_service::mcp::read_tools::register(&mut router, &Router::new(), &doc).unwrap();
    let tools: Vec<_> = router
        .list_all()
        .into_iter()
        .map(|tool| serde_json::to_value(tool).unwrap())
        .collect();
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("mcp.snapshot.json");
    if let Err(e) = mako_service::mcp_snapshot::compare(&tools, &path) {
        panic!("{e}");
    }
}
