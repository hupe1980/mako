//! MCP (Model Context Protocol) server for `makod`.
//!
//! Exposes process state and commands to LLM tooling via the MCP protocol
//! (<https://modelcontextprotocol.io>). Mounted at `/mcp` on the existing
//! `--http-addr` port — no separate TCP socket required.
//!
//! ## Authentication
//!
//! The `/mcp` path is protected by the same Cedar ABAC layer as every other
//! HTTP endpoint.  Every HTTP request (initial `POST /mcp` handshake and
//! subsequent SSE streams) must carry `Authorization: Bearer <token>`.
//! Unauthenticated requests are rejected with `401 Unauthorized` before they
//! reach the MCP session layer.
//!
//! ## Transport
//!
//! Uses the MCP Streamable HTTP transport (spec 2025-11-25): clients `POST`
//! to `/mcp` for JSON-RPC requests and `GET` to `/mcp` for SSE event streams.
//! This is compatible with Claude Desktop, VS Code Copilot, and any
//! MCP-capable client that supports Streamable HTTP.
//!
//! ## Tools
//!
//! | Tool | Description |
//! |---|---|
//! | `list_commands` | List commands available for this instance's configured Marktrollen |
//! | `submit_command` | Trigger a MaKo process command (same as `POST /api/v1/commands`) |
//! | `get_malo` | Read a cached Marktlokation record |
//! | `list_partners` | List all registered trading partners |
//! | `get_partner` | Get a specific trading partner by MP-ID |
//! | `get_health` | Query daemon health and uptime |
//! | `get_process` | Look up an active process by business key (malo_id, melo_id, or vorgang_id) |
//! | `get_process_history` | A process's events, oldest first, its market messages marked by direction and PID |
//! | `list_overdue_deadlines` | List processes with expired regulatory deadlines |
//!
//! ## Resources
//!
//! | URI template | Description |
//! |---|---|
//! | `malo://{malo_id}` | Marktlokation master-data record |
//! | `partner://{mp_id}` | Trading-partner record |
//!
//! ## Prompts
//!
//! | Prompt | Description |
//! |---|---|
//! | `gpke-lieferbeginn` | Step-by-step guide: GPKE Lieferbeginn (electricity supplier change) |
//! | `geli-lieferbeginn` | Step-by-step guide: GeLi Gas Lieferbeginn (gas supplier change) |
//! | `wim-geraetewechsel` | Step-by-step guide: WiM Gerätewechsel (meter device change) |
//! | `msb-preisanfrage` | Step-by-step guide: MSB Preisanfrage (REQOTE/QUOTES PIDs 35001/15001) |
//! | `wim-gas-anmeldung` | Step-by-step guide: WiM Gas MSB-Wechsel (GMSB Anmeldung approval) |
//! | `gpke-sperrung` | Step-by-step guide: the NB's side of a Sperr- or Entsperrauftrag, both Sparten |

use std::sync::Arc;

use axum::{
    Router,
    middleware::{self, Next},
    response::IntoResponse,
};
use mako_engine::deadline::DeadlineStore as _;
use mako_engine::store_slatedb::{SlateDbDeadlineStore, SlateDbStore};
use mako_engine::{ids::TenantId, partner::PartnerStore as _, store_slatedb::SlateDbPartnerStore};
use rmcp::{
    ErrorData as McpError, RoleServer, ServerHandler,
    handler::server::{
        router::{prompt::PromptRouter, tool::ToolRouter},
        wrapper::Parameters,
    },
    model::*,
    prompt, prompt_handler, prompt_router, schemars,
    service::{Peer, RequestContext},
    tool, tool_handler, tool_router,
    transport::streamable_http_server::StreamableHttpServerConfig,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;
use tracing::instrument;

use crate::cedar_authz::CedarAuthorizer;

/// Expired deadlines returned by one `list_overdue_deadlines` call.
const OVERDUE_PAGE: usize = 50;

/// Expired deadlines scanned before § 6a EnWG filtering is applied.
///
/// Wider than [`OVERDUE_PAGE`] because the authorization filter runs on the
/// scan result: in a combined-role deployment a page-sized scan could return
/// nothing but the other market role's deadlines, hiding the caller's own.
const OVERDUE_SCAN_WINDOW: usize = 400;
use crate::commands_api::{
    COMMAND_REGISTRY, CommandsApiState, DispatchOutcome, dispatch_command, validate_command,
};
use crate::malo_cache::SlateDbMaloCache;

// ── Shared state ──────────────────────────────────────────────────────────────

/// Shared state injected into each MCP handler instance.
pub struct MakodMcpState {
    /// Operator tenant — BDEW/DVGW Codenummer or MP-ID (data-isolation key).
    ///
    /// Single source of truth for tenant identity in this state struct.
    /// When `TenantId` (UUID) is needed for SlateDB operations, derive it
    /// inline: `TenantId::from_tenant(&self.tenant)`.
    pub tenant: String,
    /// Daemon version string (from `makod --version`).
    pub version: String,
    /// Cedar authorizer — authenticates incoming Bearer tokens.
    pub cedar: Arc<CedarAuthorizer>,
    /// Delegated-to state for command dispatch.
    pub commands: Arc<CommandsApiState>,
    /// MaLo master-data cache.
    pub malo_cache: Arc<SlateDbMaloCache>,
    /// Trading-partner store.
    pub partner_store: Arc<SlateDbPartnerStore>,
    /// Process registry — used by `get_process` to look up active processes by business key.
    pub process_store: Arc<SlateDbStore>,
    /// Deadline store — used by `list_overdue_deadlines` to surface expired process timers.
    pub deadline_store: SlateDbDeadlineStore,
    /// The policy report built at boot — what `get_policy` returns.
    pub policy: Arc<mako_service::policy::PolicyReport>,
    /// makod's report and the daemons `[[einrichtung.dienst]]` names — what
    /// `einrichtung_checkliste` asks, as `GET /admin/einrichtung/deployment`.
    pub einrichtung: Arc<crate::api::einrichtung_api::EinrichtungState>,
    /// `[format_impact]` and the operator's own MP-IDs — what
    /// `get_format_impact` reads; `None` unconfigured.
    pub format_impact: Option<Arc<crate::format_impact::FormatImpactState>>,
}

// ── Tool parameter types ───────────────────────────────────────────────────────

/// Parameters for `submit_command`.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct SubmitCommandParams {
    /// Dotted command name in the format `<domain>.<prozess>.<aktion>`.
    ///
    /// Use `list_commands` first to discover all available commands for this
    /// instance. Examples: `gpke.lieferbeginn.anmelden`,
    /// `wim.geraetewechsel.beauftragen`, `geli.lieferbeginn.anmelden`.
    ///
    /// **Single-role commands** (e.g. `gpke.lieferbeginn.anmelden` → always
    /// `LF`) do not need `marktrolle`. **Multi-role commands** (e.g.
    /// `wim.geraetewechsel.beauftragen` → `NB` or `MSB`) require it.
    #[schemars(example = "\"gpke.lieferbeginn.anmelden\"")]
    pub command: String,

    /// Marktrolle override — required only for multi-role commands.
    ///
    /// Permitted values: `LF`, `LFG`, `NB`, `GNB`, `MSB`, `BKV`, `ÜNB`.
    /// Omit for single-role commands.
    #[schemars(example = "\"NB\"")]
    pub marktrolle: Option<String>,

    /// Command-specific payload fields.
    ///
    /// | Command | Required fields |
    /// |---|---|
    /// | `gpke.lieferbeginn.anmelden` | `malo_id` (11-digit), `lieferbeginn_datum` (YYYY-MM-DD), `transaktionsgrund` (`E01` Ein-/Auszug, `E03` Wechsel), `bilanzkreis`, `haushaltskunde`, `enfg_grundlage` (`ZF9`/`ZG0`/`ZG1`, with `enfg_grund` beside `ZF9`), `kunde`, optional `transaktionsgrund_ergaenzung` (`ZW4` default, `ZAP`) — `mako_markt::commands::GpkeLieferbeginnAnmelden`, no other key |
    /// | `gpke.lieferende.anmelden` | `malo_id`, `lieferende_datum` (the `DTM+93`: the day after the last supplied day), `transaktionsgrund`, optional `transaktionsgrund_ergaenzung` (default: the MaLo's energy direction) |
    /// | `gpke.kuendigung.anmelden` | `malo_id`, `kuendigung_datum`, `lfa_mp_id` (the Altlieferant) |
    /// | `geli.lieferbeginn.anmelden` | `malo_id` (gas), `process_date` (YYYYMMDD), `transaktionsgrund`, `bilanzkreis`, `abrechnungsintervall_monate`, `haushaltskunde`, `netznutzungsvertrag`, `netznutzung_zahler`, `gemeinderabatt_prozent`, `kunde`, `ablesekarte` — `mako_markt::commands::GeliLieferbeginnAnmelden`, no other key |
    /// | `geli.lieferende.anmelden` | `malo_id` (gas), `process_date` (YYYYMMDD), `transaktionsgrund` — `mako_markt::commands::GeliLieferendeAnmelden`, no other key |
    /// | `geli.kuendigung.anmelden` | `malo_id` (gas), `process_date` (YYYYMMDD), `lfa_mp_id` (the Altlieferant) — `mako_markt::commands::GeliKuendigungAnmelden`, no other key |
    /// | `geli.stammdaten-aenderung.beantworten` | `process_id`, `antwort_code` (a code of the Antwort column's Codeliste — `E15` on a 44115) — `mako_markt::commands::GeliStammdatenAenderungBeantworten`, no other key |
    /// | `geli.stammdaten-aenderung.senden` | `malo_id` (gas), `pid` (44112, 44123, 44175, 44109 or 44120), `empfaenger_mp_id`, `aenderungsdatum` / `vertragsbeginn` (YYYYMMDD), `gruppen` (the changed groups on a 44112 / 44109, none otherwise); on a 44109 the LF's `abrechnungsintervall_monate`, `haushaltskunde`, `kunde`, on a 44120 its `bilanzkreis` — `mako_markt::commands::GeliStammdatenAenderungSenden`, no other key |
    /// | `wim.geraetewechsel.beauftragen` | `pid` (55039, 55042, 55051, 55168; Gas 44039, 44042, 44051, 44168), `melo_id`, `process_date` (YYYYMMDD), `receiver_mp_id`, optional `transaktionsgrund` (default `E03`); a Kündigung also `kunde` and optional `naechstmoeglich`, an Anmeldung `kunde` with its `anschrift` and `ablesekarte`, both optional `messlokationsadresse`, a Verpflichtungsanfrage `stammdaten` — no other key |
    /// | `mabis.abrechnung.einleiten` | `zeitreihe`, `mabis_zp_id`, `bilanzierungsmonat`, `version`, `biko_id`, `absender_mp_id` |
    #[schemars(
        example = "{\"malo_id\": \"51238696012\", \"lieferbeginn_datum\": \"2026-10-01\", \"transaktionsgrund\": \"E03\", \"bilanzkreis\": \"11XBK-LF-------9\", \"haushaltskunde\": true, \"enfg_grundlage\": \"ZG1\", \"kunde\": {\"nachname\": \"Mustermann\", \"anschrift\": {\"strasse\": \"Hauptstraße\", \"hausnummer\": \"1\", \"postleitzahl\": \"50667\", \"ort\": \"Köln\", \"landescode\": \"DE\"}}}"
    )]
    pub payload: serde_json::Value,

    /// Optional stable key identifying this business request.
    ///
    /// Supply the same value on a retry and the recorded response is replayed
    /// instead of the command running twice; the record lives for 24 hours.
    /// Reusing one key for a different command, role, actor or payload is refused. When
    /// omitted a random UUID is echoed back and no replay record is kept.
    pub idempotency_key: Option<String>,
}

/// Parameters for `einrichtung_vorschlag`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EinrichtungVorschlagParams {
    /// The setup interview's answers; every question is optional and an
    /// unanswered one is a gap in the proposal.
    pub antworten: mako_service::setup::Antworten,
}

/// Parameters for `rehearse_command`.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct RehearseCommandParams {
    /// Dotted command name — one of the rehearsable commands
    /// (`gpke.lieferbeginn.anmelden`, `gpke.lieferende.anmelden`,
    /// `gpke.kuendigung.anmelden`, `geli.lieferbeginn.anmelden`,
    /// `geli.lieferende.anmelden`, `geli.kuendigung.anmelden`).
    #[schemars(example = "\"geli.lieferbeginn.anmelden\"")]
    pub command: String,
    /// Marktrolle to rehearse as — required only for multi-role commands.
    pub marktrolle: Option<String>,
    /// The command's payload, exactly as `submit_command` takes it.
    pub payload: serde_json::Value,
}

/// Parameters for `get_malo`.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct GetMaloParams {
    /// 11-digit Marktlokations-ID.
    #[schemars(description = "11-digit Marktlokations-ID, e.g. \"10001234558\"")]
    pub malo_id: String,
}

/// Parameters for `get_format_impact`.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct GetFormatImpactParams {
    /// The candidate's directory name.
    #[schemars(
        description = "The candidate Formatversion's directory name, fv<yyyymmdd> or fv<yyyymmdd>_gas (e.g. fv20270401)"
    )]
    pub fv: String,
}

/// Parameters for `get_partner`.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct GetPartnerParams {
    /// Marktpartner-ID of the trading partner.
    #[schemars(description = "13-digit Global Location Number of the trading partner")]
    pub mp_id: String,
}

/// Parameters for `list_partners`.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct ListPartnersParams {
    /// Maximum number of partner records to return (1–500). Defaults to 100.
    ///
    /// Use together with `cursor` to page through large partner directories.
    #[schemars(description = "Maximum number of results to return (1-500, default 100)")]
    pub limit: Option<usize>,

    /// Opaque pagination cursor returned in the previous response.
    ///
    /// Pass the `next_cursor` value from the previous response to retrieve
    /// the next page. Omit or pass `null` to start from the beginning.
    #[schemars(description = "Pagination cursor from a previous list_partners response")]
    pub cursor: Option<String>,
}

/// Parameters for `get_process`.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct GetProcessParams {
    /// Business key identifying the process — typically the `malo_id` (11-digit)
    /// for GPKE and GeLi Gas workflows, the `melo_id` for WiM Strom workflows,
    /// or the `vorgang_id` for WiM Gas Stornierung.
    ///
    /// This is the same key you would pass in the `payload` field when submitting
    /// the initial `anmelden` command. The registry maps it to the internal process
    /// stream ID.
    #[schemars(
        description = "Business key: malo_id (GPKE/GeLi Gas), melo_id (WiM Strom), or vorgang_id (WiM Gas Stornierung)"
    )]
    pub business_key: String,
}

/// What `get_process` returns: every process the business key is correlated
/// with that the caller may read. Its JSON Schema is the tool's
/// `outputSchema`, and `mcp.snapshot.json` pins it for the Desk's generated
/// types.
#[derive(Debug, Serialize, JsonSchema)]
pub struct ProcessesView {
    /// The business key the caller passed.
    pub business_key: String,
    /// The processes indexed under the key — concurrent ones (a Lieferbeginn
    /// beside a Sperrung) and finished ones alike: the correlation index is
    /// append-only, so whether a process is still running is its own state,
    /// not the index's.
    pub processes: Vec<ProcessView>,
}

/// What `list_dead_letters` returns: the most recent page and how many dead
/// letters the store holds in all.
#[derive(Debug, Serialize, JsonSchema)]
pub struct DeadLetters {
    /// The most recent first, at most 20.
    pub dead_letters: Vec<DeadLetter>,
    /// Every dead letter the store holds — not the length of the page.
    pub gesamt: usize,
}

/// One message that permanently failed.
#[derive(Debug, Serialize, JsonSchema)]
pub struct DeadLetter {
    /// When it was rejected, RFC 3339 in UTC; `None` when the stored instant
    /// cannot be read as one.
    #[schemars(extend("format" = "date-time"))]
    pub rejected_at: Option<String>,
    /// The rejection category.
    pub reason_label: String,
    /// Stable dispatch refusal code, when supplied.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason_code: Option<String>,
    /// What went wrong, in the engine's words.
    pub reason_detail: String,
}

/// The stored instant when it is RFC 3339 — the form the engine records —
/// and `None` rather than a fabricated instant when it is not.
fn rfc3339(stored: String) -> Option<String> {
    time::OffsetDateTime::parse(&stored, &time::format_description::well_known::Rfc3339)
        .is_ok()
        .then_some(stored)
}

/// Dead letters `list_dead_letters` returns per call.
pub const DEAD_LETTER_PAGE: usize = 20;

impl DeadLetters {
    /// The most recent records first, beside the count of every one stored.
    fn of(page: Vec<mako_engine::store_slatedb::DeadLetterRecord>, gesamt: usize) -> Self {
        Self {
            dead_letters: page
                .into_iter()
                .map(|r| DeadLetter {
                    rejected_at: rfc3339(r.rejected_at),
                    reason_label: r.reason_label,
                    reason_code: r.reason_code,
                    reason_detail: r.reason_detail,
                })
                .collect(),
            gesamt,
        }
    }
}

/// Which process's history to read.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct GetProcessHistoryParams {
    /// The process id, as `get_process` returns it.
    pub process_id: String,
}

/// A process's history, oldest first, as `get_process_history` returns it.
#[derive(Debug, Serialize, JsonSchema)]
pub struct ProcessHistory {
    pub process_id: String,
    /// The workflow running the process.
    pub workflow_name: String,
    /// Format version governing this process.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub format_version: Option<String>,
    /// The Marktrolle the process acts in (`NB`, `LF`, `MSB`, …), where its
    /// spawn recorded one.
    pub rolle: Option<String>,
    /// Every event of the process, in the order it was recorded.
    pub eintraege: Vec<HistoryEntry>,
}

/// The addressed 21029 that a wMSB decision references.
#[derive(Debug, Serialize, JsonSchema)]
pub struct VorabinformationRef {
    /// Messlokation from LOC.
    pub melo_id: String,
    /// Original market transaction addressed to this party.
    pub market_reference: mako_service::market_reference::MarketReference,
}

impl VorabinformationRef {
    fn announcement(event: &mako_engine::envelope::EventEnvelope) -> Option<Self> {
        use mako_service::market_reference::Direction;
        use mako_wim::ersteinbau::{ErsteinbauEvent, WORKFLOW_NAME};
        if event.workflow_id.name.as_ref() != WORKFLOW_NAME
            || event.verlauf.as_ref()?.pid != Some(mako_wim::ersteinbau::VORABINFORMATION_PID)
        {
            return None;
        }
        let (melo, gmsb, recipient, direction, role, reference) =
            match event.decode::<ErsteinbauEvent>().ok()? {
                ErsteinbauEvent::VorabinformationEmpfangen {
                    melo_id,
                    gmsb,
                    wmsb,
                    referenz,
                    ..
                } => (melo_id, gmsb, wmsb, Direction::Inbound, "MSB", referenz),
                ErsteinbauEvent::VorabinformationGesendet {
                    melo_id,
                    gmsb,
                    wmsb,
                    message_ref,
                    ..
                } => (
                    melo_id,
                    gmsb,
                    wmsb,
                    Direction::Outbound,
                    "MSB",
                    mako_wim::geraetewechsel::IftstaReferenz {
                        dokumentennummer: message_ref.as_str().to_owned(),
                        vorgangsnummer: "1".into(),
                    },
                ),
                ErsteinbauEvent::InformationEmpfangen(info) => {
                    let role = match info.rolle {
                        mako_wim::ersteinbau::Informationsempfaenger::Lieferant { .. } => "LF",
                        mako_wim::ersteinbau::Informationsempfaenger::Netzbetreiber => "NB",
                    };
                    (
                        info.melo_id,
                        info.gmsb,
                        info.empfaenger,
                        Direction::Inbound,
                        role,
                        info.referenz,
                    )
                }
                _ => return None,
            };
        Some(Self {
            melo_id: melo.as_str().to_owned(),
            market_reference: crate::orchestrator::market_reference::announcement(
                direction,
                gmsb.as_str(),
                recipient.as_str(),
                role,
                &reference,
            ),
        })
    }
}

/// A registered or fired deadline retained with its originating event.
#[derive(Debug, Serialize, JsonSchema)]
pub struct HistoryDeadline {
    /// Identifier shared by registration and firing.
    pub id: String,
    /// The rule chosen by this workflow.
    pub label: String,
    /// The due instant fixed at registration.
    #[schemars(extend("format" = "date-time"))]
    pub due_at: String,
    /// Whether this event records the deadline being acted on.
    pub fired: bool,
}

/// The incumbent and exclusive Gastag boundary on an issued 44037.
#[derive(Debug, Serialize, JsonSchema)]
pub struct GasAssignmentEnd {
    pub recipient: String,
    #[schemars(extend("format" = "date"))]
    pub effective_end: String,
    pub delivery: Option<crate::as4_evidence::DeliveryLeg>,
}

impl GasAssignmentEnd {
    #[must_use = "only the addressed notice may carry this receipt"]
    fn from_event(
        event: &mako_engine::envelope::EventEnvelope,
        delivery: Option<crate::as4_evidence::DeliveryLeg>,
    ) -> Result<Self, mako_engine::error::EngineError> {
        use mako_engine::error::EngineError;
        use mako_geli_gas::lieferbeginn::{BEENDIGUNG_PID, GasSupplierChangeEvent};
        let invalid = || EngineError::store("invalid Gas assignment-end notice");
        let GasSupplierChangeEvent::MeldungGesendet {
            pid: BEENDIGUNG_PID,
            payload,
            ..
        } = event.decode().map_err(|_| invalid())?
        else {
            return Err(invalid());
        };
        let recipient = payload["receiver"]
            .as_str()
            .filter(|r| !r.is_empty())
            .ok_or_else(invalid)?;
        let end = payload["process_date"].as_str().ok_or_else(invalid)?;
        let end = time::Date::parse(
            end,
            time::macros::format_description!("[year]-[month]-[day]"),
        )
        .map_err(|_| invalid())?;
        if delivery.as_ref().is_some_and(|leg| {
            leg.cause_event_id != event.event_id
                || leg.recipient != recipient
                || leg.pid != BEENDIGUNG_PID
        }) {
            return Err(EngineError::store(
                "receipt does not match the Gas assignment-end notice",
            ));
        }
        Ok(Self {
            recipient: recipient.to_owned(),
            effective_end: end.to_string(),
            delivery,
        })
    }
}

/// Receiver-side admission of an FMS Control Measures order, in ingress transcript v1.
#[derive(Debug, Serialize, JsonSchema)]
pub struct ControlAdmission {
    version: u8,
    #[schemars(extend("format" = "uuid"))]
    order_reference: String,
    resource: String,
    operation: AdmittedControl,
    #[schemars(extend("format" = "date-time"))]
    received_at: String,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "lowercase")]
enum AdmittedControl {
    Limit { watts: u32 },
    Release,
}

impl ControlAdmission {
    fn from_event(event: &mako_engine::envelope::EventEnvelope) -> Option<Self> {
        use mako_wim::steuerungsauftrag::{LocationId, SteuerungsauftragEvent, WORKFLOW_NAME};
        use time::format_description::well_known::Rfc3339;
        if event.workflow_id.name.as_ref() != WORKFLOW_NAME {
            return None;
        }
        let (reference, resource, operation) = match event.decode().ok()? {
            SteuerungsauftragEvent::KonfigurationReceived {
                tx_id,
                location_id: LocationId::Sr(sr),
                max_power_kw,
                ..
            } => {
                let kw = rust_decimal::Decimal::from_str_exact(&max_power_kw).ok()?;
                let watts = kw.checked_mul(rust_decimal::Decimal::from(1000))?;
                if !watts.fract().is_zero() || watts > rust_decimal::Decimal::from(999_999_999) {
                    return None;
                }
                (
                    tx_id,
                    sr,
                    AdmittedControl::Limit {
                        watts: watts.try_into().ok()?,
                    },
                )
            }
            SteuerungsauftragEvent::InitialZustandReceived {
                tx_id,
                location_id: LocationId::Sr(sr),
                ..
            } => (tx_id, sr, AdmittedControl::Release),
            _ => return None,
        };
        Some(Self {
            version: 1,
            order_reference: uuid::Uuid::parse_str(&reference).ok()?.to_string(),
            resource: resource.to_string(),
            operation,
            received_at: event.timestamp.format(&Rfc3339).ok()?,
        })
    }
}

/// One recorded event. `richtung`, `pid` and `message_ref` are present when the
/// event is a market message, as its workflow states it — never derived from
/// `event_type`, which is an identifier.
#[derive(Debug, Serialize, JsonSchema)]
pub struct HistoryEntry {
    /// 1-based position in the process's stream.
    pub sequence: u64,
    /// When the event was recorded, RFC 3339 in UTC.
    #[schemars(extend("format" = "date-time"))]
    pub recorded_at: Option<String>,
    /// Time of the underlying transport receipt.
    #[schemars(extend("format" = "date-time"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub received_at: Option<String>,
    /// Tenant-scoped AS4, REST or hosted receipt reference.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub receipt_key: Option<String>,
    /// Deadlines registered or acted on with this event.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub deadlines: Vec<HistoryDeadline>,
    /// The workflow's name for the event.
    pub event_type: String,
    /// `eingang` or `ausgang` for a market message.
    pub richtung: Option<String>,
    /// The message's Prüfidentifikator.
    pub pid: Option<u32>,
    /// The message reference recorded by the workflow.
    pub message_ref: Option<String>,
    /// Original market document, transaction when present, and addressed parties.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub market_reference: Option<mako_service::market_reference::MarketReference>,
    /// Committed MSB admission of a limit or release addressed to an SR.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub control_admission: Option<ControlAdmission>,
    /// Displaced assignment on an outgoing Strom 55038 or Gas 44038.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub displaced_assignment: Option<crate::erp_adapter::DisplacedSupplier>,
    /// Signed receipt or local recipient commit for this individual displacement notice.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub displacement_delivery: Option<crate::as4_evidence::DeliveryLeg>,
    /// Committed Gas assignment end and the receipt for this specific notice.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gas_assignment_end: Option<GasAssignmentEnd>,
    /// Received 21029 identification from the original addressed announcement.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vorabinformation: Option<VorabinformationRef>,
    /// DE 9013 — the code the answer gives (`A02`, `E15`, `Z12`, …).
    pub antwortcode: Option<String>,
    /// DE 1131 — the Codeliste or Entscheidungsbaum that defines the code
    /// (`E_0622`, `S_0090`).
    pub codeliste: Option<String>,
    /// The BDEW's wording for the code in that list, from the catalogue.
    /// `None` when the list does not publish the code — never another tree's
    /// meaning.
    pub bedeutung: Option<String>,
    /// Who caused the event, as a class: `system`, `freigabe` (a person
    /// approved a proposal unchanged), `freigabe-geaendert` (after changing
    /// it) or `person`. Never the principal — who it was is the audit log's.
    #[schemars(extend("enum" = ["system", "freigabe", "freigabe-geaendert", "person"]))]
    pub akteur: String,
    /// The message passed between two of the deployment's own Marktrollen —
    /// its own NB and its own LF, say — delivered in-process.
    pub intern: bool,
}

/// What kind of deadline a label is: a delivery window `mako_fristen` owns
/// (`aperak`, `contrl`) or one the workflow registered (`prozess`).
fn deadline_art(label: &str) -> &'static str {
    if mako_fristen::discharges_delivery_window("APERAK", label) {
        "aperak"
    } else if mako_fristen::discharges_delivery_window("CONTRL", label) {
        "contrl"
    } else {
        "prozess"
    }
}

/// A process's events as `get_process_history` answers them: what the
/// workflow stamped, nothing read off the event type.
fn history(process_id: &str, events: &[mako_engine::envelope::EventEnvelope]) -> ProcessHistory {
    use time::format_description::well_known::Rfc3339;
    ProcessHistory {
        process_id: process_id.to_owned(),
        workflow_name: events
            .first()
            .map(|e| e.workflow_id.name.as_ref().to_owned())
            .unwrap_or_default(),
        format_version: events
            .first()
            .map(|e| e.workflow_id.format_version.to_string()),
        rolle: None,
        eintraege: events
            .iter()
            .map(|e| HistoryEntry {
                sequence: e.sequence_number,
                recorded_at: e.timestamp.format(&Rfc3339).ok(),
                received_at: e.received_at.and_then(|at| at.format(&Rfc3339).ok()),
                receipt_key: e.receipt_key.as_deref().map(str::to_owned),
                deadlines: e
                    .deadlines
                    .iter()
                    .filter_map(|d| {
                        Some(HistoryDeadline {
                            id: d.id.to_string(),
                            label: d.label.to_string(),
                            due_at: d.due_at.format(&Rfc3339).ok()?,
                            fired: d.fired,
                        })
                    })
                    .collect(),
                event_type: e.event_type.to_string(),
                richtung: e.verlauf.as_ref().map(|v| {
                    match v.richtung {
                        mako_engine::envelope::Richtung::Eingang => "eingang",
                        mako_engine::envelope::Richtung::Ausgang => "ausgang",
                    }
                    .to_owned()
                }),
                pid: e.verlauf.as_ref().and_then(|v| v.pid),
                message_ref: e.verlauf.as_ref().and_then(|v| v.message_ref.clone()),
                market_reference: crate::orchestrator::market_reference::received_order_event(e),
                displaced_assignment: if e.workflow_id.name.as_ref()
                    == mako_gpke::wechselprozesse::WORKFLOW_NAME
                    && e.event_type.as_ref() == "SupplierChangeAufhebungGesendet"
                {
                    serde_json::from_value(e.payload["data"].clone()).ok()
                } else if e.workflow_id.name.as_ref() == mako_geli_gas::WORKFLOW_NAME
                    && e.event_type.as_ref() == "GasSupplierChangeMeldungGesendet"
                {
                    crate::erp_adapter::DisplacedSupplier::from_gas_notice(e)
                } else {
                    None
                },
                control_admission: ControlAdmission::from_event(e),
                gas_assignment_end: None,
                displacement_delivery: None,
                vorabinformation: VorabinformationRef::announcement(e),
                antwortcode: e.antwort.as_ref().map(|a| a.code.clone()),
                codeliste: e.antwort.as_ref().and_then(|a| a.codeliste.clone()),
                bedeutung: e.antwort.as_ref().and_then(|a| {
                    let liste = a.codeliste.as_deref()?;
                    mako_pruefung::codes::lies(liste, &a.code).map(|c| c.bedeutung.to_owned())
                }),
                akteur: e.akteur.klasse().as_str().to_owned(),
                intern: e.intern,
            })
            .collect(),
    }
}

/// One process under a business key, with the deadlines pending on it.
#[derive(Debug, Serialize, JsonSchema)]
pub struct ProcessView {
    /// The process's event stream.
    pub stream_id: String,
    /// The workflow running the process.
    pub workflow_name: String,
    /// The process identifier within its workflow.
    pub process_id: String,
    /// The Marktrolle the process acts in (`NB`, `LF`, `MSB`, …), where its
    /// spawn recorded one.
    pub rolle: Option<String>,
    /// The deadlines registered on the process's stream.
    pub deadlines: Vec<DeadlineView>,
}

/// One deadline pending on a process.
#[derive(Debug, Serialize, JsonSchema)]
pub struct DeadlineView {
    /// The deadline's identifier.
    pub deadline_id: String,
    /// The label its workflow declares in `DEADLINE_LABELS`.
    pub label: String,
    /// `aperak` or `contrl` for a delivery window — the labels
    /// `mako_fristen` owns — and `prozess` for every deadline the workflow
    /// itself registered.
    pub art: String,
    /// When the deadline fires, RFC 3339 in UTC.
    #[schemars(extend("format" = "date-time"))]
    pub due_at: Option<String>,
}

/// The processes a business key names. A process is indexed under its
/// business key in the correlation index when it starts — from an inbound
/// message or a command alike — while the registry holds process ids only, so
/// the index answers a MaLo-, MeLo- or Vorgangsnummer and the registry a
/// process id.
///
/// A Marktlokation names the Netzbetreiber's own EoG process too, which is
/// indexed apart from the bare MaLo so that on a deployment that is NB and LF
/// at once the E/G's process on the same Marktlokation is a different one:
/// [`mako_gpke::eog_nb_anfrage_key`] (Strom) and
/// [`mako_geli_gas::gnb_anfrage_key`] (Gas). An invoice's document number
/// names the Rechnungssteller's and the Rechnungsempfänger's process apart
/// ([`crate::ingest_dispatcher::rechnungssteller_key`],
/// [`crate::ingest_dispatcher::rechnungsempfaenger_key`]). A lookup lists both
/// sides.
async fn processes_named(
    registry: &impl mako_engine::registry::ProcessRegistry,
    tenant: TenantId,
    key: &mako_engine::registry::RegistryKey,
) -> Result<Vec<mako_engine::ids::ProcessIdentity>, mako_engine::error::EngineError> {
    let mut correlated = registry.lookup_correlated(tenant, key.as_str()).await?;
    for initiator_key in [
        mako_gpke::eog_nb_anfrage_key(key.as_str()),
        mako_geli_gas::gnb_anfrage_key(key.as_str()),
        crate::ingest_dispatcher::rechnungssteller_key(key.as_str()),
        crate::ingest_dispatcher::rechnungsempfaenger_key(key.as_str()),
    ] {
        for identity in registry.lookup_correlated(tenant, &initiator_key).await? {
            if !correlated
                .iter()
                .any(|known| known.process_id == identity.process_id)
            {
                correlated.push(identity);
            }
        }
    }
    if !correlated.is_empty() {
        return Ok(correlated);
    }
    Ok(registry.lookup(tenant, key).await?.into_iter().collect())
}

/// Workflow name used when a tool reads across every workflow at once.
///
/// `ReadProcess` carries the workflow in its Cedar context so a VIU deployment
/// can scope a principal to one arm (§ 6a EnWG). A cross-workflow listing has no
/// single workflow to name, so it is evaluated against this wildcard: an
/// unscoped grant permits it, a `context.workflow like "gpke-*"` grant does not.
const ANY_WORKFLOW: &str = "*";

// ── MCP handler ───────────────────────────────────────────────────────────────

/// MCP server handler — one instance per MCP session (clone-per-request).
#[derive(Clone)]
pub struct MakodMcpHandler {
    state: Arc<MakodMcpState>,
    #[expect(
        dead_code,
        reason = "used by the #[tool_router] macro-generated dispatch code"
    )]
    tool_router: ToolRouter<MakodMcpHandler>,
    #[expect(
        dead_code,
        reason = "used by the #[prompt_router] macro-generated dispatch code"
    )]
    prompt_router: PromptRouter<MakodMcpHandler>,
}

/// Extract the identity `mcp_auth_middleware` attached to the request.
///
/// Every tool that reads tenant data needs it, so the extraction lives here
/// rather than being repeated per tool.
fn caller(
    parts: &axum::http::request::Parts,
) -> Result<crate::cedar_authz::CallerIdentity, McpError> {
    parts
        .extensions
        .get::<crate::cedar_authz::CallerIdentity>()
        .cloned()
        .ok_or_else(|| {
            McpError::internal_error(
                "authenticated identity missing from request context".to_owned(),
                None,
            )
        })
}

#[tool_router]
impl MakodMcpHandler {
    #[must_use = "invalid tool authority must prevent startup"]
    pub(crate) fn validate_tools() -> anyhow::Result<()> {
        mako_service::mcp::read_tools::validate_authority(Self::tool_router().list_all())?;
        Ok(())
    }

    fn new(state: Arc<MakodMcpState>) -> Self {
        Self {
            state,
            tool_router: Self::tool_router(),
            prompt_router: Self::prompt_router(),
        }
    }

    /// Gate a tool on the same Cedar action its REST twin enforces.
    ///
    /// `UseMcp` authorizes the *transport* — reaching the endpoint at all. It
    /// has never been meant to carry the per-resource grants, which is why
    /// `submit_command` evaluates `SubmitCommand` and the process tools
    /// evaluate `ReadProcess`. The reads below were the gap: a principal
    /// holding only `UseMcp` could pull the MaLo cache and the entire partner
    /// directory through MCP while `GET /admin/partners` refused it — and the
    /// shipped least-privilege policy grants `mcp-agent` `AdminMaloRead`
    /// precisely because the author expected this check to exist.
    fn require_malo_read(&self, parts: &axum::http::request::Parts) -> Result<(), McpError> {
        let identity = caller(parts)?;
        if self.state.cedar.authorize_malo(
            &identity,
            crate::cedar_authz::MakoAction::AdminMaloRead,
            &crate::cedar_authz::MaloResource {
                tenant: &self.state.tenant,
                malo_id: None,
            },
        ) {
            Ok(())
        } else {
            Err(McpError::invalid_request(
                "Cedar policy denied AdminMaloRead".to_owned(),
                None,
            ))
        }
    }

    /// Gate a tool on `AdminEinrichtung` — the action `GET /api/v1/policy`
    /// enforces.
    fn require_einrichtung(&self, parts: &axum::http::request::Parts) -> Result<(), McpError> {
        let identity = caller(parts)?;
        if self
            .state
            .cedar
            .authorize_einrichtung(&identity, &self.state.tenant)
        {
            Ok(())
        } else {
            Err(McpError::invalid_request(
                "Cedar policy denied AdminEinrichtung".to_owned(),
                None,
            ))
        }
    }

    /// Gate a tool on `ReadFormatImpact` — the action
    /// `GET /api/v1/format-candidates/{fv}/impact` enforces.
    fn require_format_impact(&self, parts: &axum::http::request::Parts) -> Result<(), McpError> {
        let identity = caller(parts)?;
        if self
            .state
            .cedar
            .authorize_format_impact(&identity, &self.state.tenant)
        {
            Ok(())
        } else {
            Err(McpError::invalid_request(
                "Cedar policy denied ReadFormatImpact".to_owned(),
                None,
            ))
        }
    }

    /// Gate a tool on `AdminPartnerRead` — the action `GET /admin/partners`
    /// enforces.
    fn require_partner_read(&self, parts: &axum::http::request::Parts) -> Result<(), McpError> {
        let identity = caller(parts)?;
        if self.state.cedar.authorize_partner(
            &identity,
            crate::cedar_authz::MakoAction::AdminPartnerRead,
            &crate::cedar_authz::PartnerResource {
                tenant: &self.state.tenant,
                mp_id: None,
            },
        ) {
            Ok(())
        } else {
            Err(McpError::invalid_request(
                "Cedar policy denied AdminPartnerRead".to_owned(),
                None,
            ))
        }
    }

    /// The Marktrolle the process acts in, as its spawn recorded it.
    async fn rolle_des_prozesses(
        &self,
        tenant: TenantId,
        process_id: mako_engine::ids::ProcessId,
    ) -> Result<Option<Box<str>>, McpError> {
        use mako_engine::registry::ProcessRegistry as _;
        Ok(self
            .state
            .process_store
            .as_process_registry()
            .lookup(
                tenant,
                &mako_engine::registry::RegistryKey::from_process(process_id),
            )
            .await
            .map_err(|e| McpError::internal_error(e.to_string(), None))?
            .and_then(|i| i.rolle))
    }

    /// Gate a cross-workflow process read on `ReadProcess`.
    ///
    /// The listing spans every workflow and every role, so it is evaluated
    /// against the wildcard workflow name and no role. A policy that scopes a
    /// principal to one Marktrolle (`context.rolle == "LF"`) or one arm
    /// (`context.workflow like "gpke-sperrung*"`) therefore denies the
    /// unfiltered listing outright — the intended § 6a EnWG answer: such a
    /// principal must not receive a cross-workflow view, and there is nothing
    /// meaningful to filter it down to.
    fn require_any_process_read(&self, parts: &axum::http::request::Parts) -> Result<(), McpError> {
        let identity = caller(parts)?;
        if self.state.cedar.authorize_process_read(
            &identity,
            &crate::cedar_authz::ProcessResource {
                tenant: &self.state.tenant,
                workflow: ANY_WORKFLOW,
                rolle: None,
            },
        ) {
            Ok(())
        } else {
            Err(McpError::invalid_request(
                "Cedar policy denied ReadProcess across workflows".to_owned(),
                None,
            ))
        }
    }

    /// List all MaKo commands available for this instance's configured Marktrollen.
    ///
    /// Returns a filtered list of commands with their Marktrolle(n), primary
    /// Prüfidentifikator (PID), and whether a `marktrolle` override is required
    /// at dispatch time. Call this before `submit_command` to discover what is
    /// available and what payload fields are expected.
    ///
    /// IFTSTA sink commands (`*.empfangen`) are excluded — those are driven by
    /// inbound EDIFACT messages, not by ERP/LLM initiations.
    #[tool(
        description = "List all MaKo commands available for this instance (filtered to configured Marktrollen). Call this before submit_command to discover what you can submit.",
        meta = mako_service::mcp::read_meta(),
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    #[instrument(skip(self))]
    async fn list_commands(&self) -> Result<CallToolResult, McpError> {
        let configured = &self.state.commands.configured_marktrollen;

        let commands: Vec<serde_json::Value> = COMMAND_REGISTRY
            .iter()
            .filter(|d| {
                !d.name.ends_with(".empfangen")
                    && d.permitted_roles
                        .iter()
                        .any(|r| configured.iter().any(|c| c == r.as_code()))
            })
            .map(|d| {
                let effective_roles: Vec<&str> = d
                    .permitted_roles
                    .iter()
                    .filter(|r| configured.iter().any(|c| c == r.as_code()))
                    .map(|r| r.as_code())
                    .collect();
                serde_json::json!({
                    "command": d.name,
                    "marktrolle": if effective_roles.len() == 1 {
                        serde_json::json!(effective_roles[0])
                    } else {
                        serde_json::json!(effective_roles)
                    },
                    "pid": d.primary_pid.map_or(serde_json::Value::Null, |p| serde_json::json!(p.as_u32())),
                    "multi_role": effective_roles.len() > 1,
                })
            })
            .collect();

        ContentBlock::json(serde_json::json!({
            "configured_marktrollen": configured,
            "commands": commands,
        }))
        .map(|block| CallToolResult::success(vec![block]))
        .map_err(|e| McpError::internal_error(e.message, None))
    }

    /// Submit a MaKo process command.
    ///
    /// Triggers a GPKE, GeLi Gas, WiM, or MABIS workflow command. The daemon
    /// resolves trading-partner MP-IDs from the MaLo cache and generates the
    /// outbound EDIFACT message automatically.
    ///
    /// On success returns `process_id`, effective `marktrolle`, and `status`
    /// (`"spawned"` for new processes, `"dispatched"` for existing ones).
    /// Use `next_steps` in the response for the applicable regulatory deadline.
    ///
    /// Common error prefixes: `malo_not_found`, `invalid_payload`,
    /// `duplicate_process`, `process_not_found`, `role_not_configured`,
    /// `engine_error`.
    #[tool(
        description = "Submit a MaKo process command (GPKE, GeLi Gas, WiM, MABIS). Use list_commands first to see what's available and what payload fields are required.",
        meta = mako_service::mcp::approval_meta(),
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = true
        )
    )]
    #[instrument(skip(self, client), fields(command = %p.command))]
    async fn submit_command(
        &self,
        Parameters(p): Parameters<SubmitCommandParams>,
        rmcp::handler::server::tool::Extension(parts): rmcp::handler::server::tool::Extension<
            axum::http::request::Parts,
        >,
        meta: RequestMetaObject,
        client: Peer<RoleServer>,
    ) -> Result<CallToolResult, McpError> {
        let progress_token = meta.get_progress_token();

        // ── Phase 1: validation (20 %) ────────────────────────────────────
        if let Some(ref token) = progress_token {
            let _ = client
                .notify_progress(
                    ProgressNotificationParam::new(token.clone(), 0.2)
                        .with_total(1.0)
                        .with_message(String::from("Validating command and Marktrolle...")),
                )
                .await;
        }

        let cmd_lower = p.command.to_lowercase();
        let asserted = p.marktrolle.as_deref().map(str::to_uppercase);

        let effective_role = validate_command(
            &cmd_lower,
            asserted.as_deref(),
            &self.state.commands.configured_marktrollen,
        )
        .map_err(|e| McpError::invalid_params(e.to_string(), None))?;

        // ── Per-command Cedar authorization ───────────────────────────────
        // Transport-level `UseMcp` grants access to the MCP endpoint; it does
        // NOT grant command submission. The same `SubmitCommand` action the
        // REST `/api/v1/commands` handler evaluates runs here, with the
        // identity the transport middleware authenticated.
        let identity = parts
            .extensions
            .get::<crate::cedar_authz::CallerIdentity>()
            .cloned()
            .ok_or_else(|| {
                McpError::internal_error(
                    "authenticated identity missing from request context".to_owned(),
                    None,
                )
            })?;
        if !self.state.cedar.authorize_command(
            &identity,
            &crate::cedar_authz::CommandResource {
                name: &cmd_lower,
                marktrolle: &effective_role,
                pid: crate::commands_api::command_primary_pid(&cmd_lower)
                    .map_or(0, mako_engine::types::Pruefidentifikator::as_u32),
                tenant: &self.state.commands.tenant_id.to_string(),
            },
        ) {
            return Err(McpError::invalid_request(
                format!("Cedar policy denied SubmitCommand for {cmd_lower:?}"),
                None,
            ));
        }

        // Same idempotency contract as `POST /api/v1/commands`, so the two
        // doors cannot answer a retry differently. The key stays *optional*
        // here — an interactive agent has no ERP order ID to supply — but when
        // one is given it is honoured: a repeat replays the recorded response,
        // and reuse for a different request is refused rather than answered
        // with the first command's `process_id`.
        let tenant = self.state.commands.tenant_id.to_string();
        // The MCP door names no other actor: its caller acted.
        let akteur = mako_engine::envelope::Akteur::Person {
            principal: identity.name.to_string(),
        };
        let _guard = match p.idempotency_key.as_deref() {
            Some(key) => Some(crate::commands_api::idempotency::lock(&tenant, key).await),
            None => None,
        };
        let fingerprint = crate::commands_api::idempotency::fingerprint(
            &cmd_lower,
            &effective_role,
            &akteur,
            &p.payload,
        );
        if let Some(key) = p.idempotency_key.as_deref() {
            use crate::commands_api::idempotency::{Lookup, lookup};
            match lookup(&self.state.commands.store, &tenant, key, &fingerprint).await {
                Ok(Lookup::Replay(body)) => {
                    return ContentBlock::json(body)
                        .map(|block| CallToolResult::success(vec![block]))
                        .map_err(|e| McpError::internal_error(e.message, None));
                }
                Ok(Lookup::Conflict) => {
                    return Err(McpError::invalid_request(
                        "idempotency_key_reuse: this key was already used for a different command, role, actor or payload"
                            .to_owned(),
                        None,
                    ));
                }
                Ok(Lookup::Fresh) => {}
                Err(e) => {
                    return Err(McpError::internal_error(
                        format!("idempotency lookup failed: {e}"),
                        None,
                    ));
                }
            }
        }
        let idempotency_key = p
            .idempotency_key
            .clone()
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());

        tracing::info!(
            command = %cmd_lower,
            marktrolle = %effective_role,
            idempotency_key = %idempotency_key,
            "MCP: submit_command",
        );

        // ── Phase 2: engine dispatch (80 %) ──────────────────────────────
        if let Some(ref token) = progress_token {
            let _ = client
                .notify_progress(
                    ProgressNotificationParam::new(token.clone(), 0.8)
                        .with_total(1.0)
                        .with_message(format!("Dispatching {cmd_lower} to EDIFACT engine...")),
                )
                .await;
        }

        match crate::commands_api::in_rolle(
            &effective_role,
            crate::commands_api::idempotency::in_request(
                &tenant,
                &idempotency_key,
                &fingerprint,
                dispatch_command(&self.state.commands, akteur, &cmd_lower, &p.payload),
            ),
        )
        .await
        {
            Ok(outcome) => {
                let (process_id, status) = match outcome {
                    DispatchOutcome::Spawned { process_id } => (process_id.to_string(), "spawned"),
                    DispatchOutcome::Dispatched { process_id } => {
                        (process_id.to_string(), "dispatched")
                    }
                };
                let body = serde_json::json!({
                    "idempotency_key": idempotency_key,
                    "command": cmd_lower,
                    "marktrolle": effective_role,
                    "process_id": process_id,
                    "status": status,
                    "next_steps": next_steps_hint(&cmd_lower),
                });
                if let Some(key) = p.idempotency_key.as_deref()
                    && let Err(e) = crate::commands_api::idempotency::record(
                        &self.state.commands.store,
                        &tenant,
                        key,
                        &fingerprint,
                        &body,
                    )
                    .await
                {
                    tracing::error!(
                        error = %e,
                        "MCP submit_command: idempotency record could not be written",
                    );
                }
                ContentBlock::json(body)
                    .map(|block| CallToolResult::success(vec![block]))
                    .map_err(|e| McpError::internal_error(e.message, None))
            }
            Err(e) => Ok(command_refusal(e)),
        }
    }

    /// Read a cached Marktlokation (MaLo) record.
    ///
    /// Returns the full `MaloIdentResultPositive` from the BDEW API-Webdienste
    /// Strom MaLo identification response. Returns an error if the MaLo is not
    /// in the cache — seed it first via `PUT /admin/malo/{malo_id}`.
    #[tool(
        description = "Read a cached Marktlokation (MaLo) record by its 11-digit ID",
        meta = mako_service::mcp::read_meta(),
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    #[instrument(skip(self), fields(malo_id = %p.malo_id))]
    async fn get_malo(
        &self,
        Parameters(p): Parameters<GetMaloParams>,
        rmcp::handler::server::tool::Extension(parts): rmcp::handler::server::tool::Extension<
            axum::http::request::Parts,
        >,
    ) -> Result<CallToolResult, McpError> {
        self.require_malo_read(&parts)?;
        match self.state.malo_cache.get(&p.malo_id).await {
            Ok(Some(record)) => ContentBlock::json(&record)
                .map(|block| CallToolResult::success(vec![block]))
                .map_err(|e| McpError::internal_error(e.message, None)),
            Ok(None) => Ok(CallToolResult::error(vec![ContentBlock::text(format!(
                "malo_not_found: MaLo '{}' is not in the cache. \
                 Seed it first via PUT /admin/malo/{}.",
                p.malo_id, p.malo_id
            ))])),
            Err(e) => Err(McpError::internal_error(
                format!("Cache read failed: {e}"),
                None,
            )),
        }
    }

    /// List all registered trading partners for this tenant.
    ///
    /// Returns a paginated array of partner records, each containing the MP-ID,
    /// AS4 endpoint URL, market roles, and communication channels. An empty
    /// array is returned when no partners have been registered yet.
    ///
    /// Use `limit` and `cursor` to page through large directories.
    #[tool(
        description = "List registered trading partners for this tenant (paginated, max 500)",
        meta = mako_service::mcp::read_meta(),
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    #[instrument(skip(self), fields(limit = ?p.limit, cursor = ?p.cursor))]
    async fn list_partners(
        &self,
        Parameters(p): Parameters<ListPartnersParams>,
        rmcp::handler::server::tool::Extension(parts): rmcp::handler::server::tool::Extension<
            axum::http::request::Parts,
        >,
    ) -> Result<CallToolResult, McpError> {
        self.require_partner_read(&parts)?;
        let limit = p.limit.unwrap_or(100).clamp(1, 500);

        match self
            .state
            .partner_store
            .list(TenantId::from_tenant(&self.state.tenant))
            .await
        {
            Ok(all_partners) => {
                // Decode the cursor as a base-10 offset index.
                let offset = p
                    .cursor
                    .as_deref()
                    .and_then(|c| c.parse::<usize>().ok())
                    .unwrap_or(0);

                let page: Vec<_> = all_partners.into_iter().skip(offset).take(limit).collect();
                let next_offset = offset + page.len();
                // Emit a cursor only when there may be more results.
                let next_cursor: Option<String> = if page.len() == limit {
                    Some(next_offset.to_string())
                } else {
                    None
                };

                ContentBlock::json(serde_json::json!({
                    "partners":    page,
                    "next_cursor": next_cursor,
                }))
                .map(|block| CallToolResult::success(vec![block]))
                .map_err(|e| McpError::internal_error(e.message, None))
            }
            Err(e) => Err(McpError::internal_error(
                format!("Partner store read failed: {e}"),
                None,
            )),
        }
    }

    /// Get a specific trading partner by MP-ID.
    ///
    /// Returns the full partner record including the AS4 inbox URL, market
    /// roles, and communication channel configuration. Returns an error if
    /// the partner is not registered.
    #[tool(
        description = "Get a trading partner record by Marktpartner-ID",
        meta = mako_service::mcp::read_meta(),
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    #[instrument(skip(self), fields(mp_id = %p.mp_id))]
    async fn get_partner(
        &self,
        Parameters(p): Parameters<GetPartnerParams>,
        rmcp::handler::server::tool::Extension(parts): rmcp::handler::server::tool::Extension<
            axum::http::request::Parts,
        >,
    ) -> Result<CallToolResult, McpError> {
        self.require_partner_read(&parts)?;
        let mp_id = mako_engine::types::MarktpartnerCode::new(p.mp_id.as_str());

        match self
            .state
            .partner_store
            .get(TenantId::from_tenant(&self.state.tenant), &mp_id)
            .await
        {
            Ok(Some(record)) => ContentBlock::json(&record)
                .map(|block| CallToolResult::success(vec![block]))
                .map_err(|e| McpError::internal_error(e.message, None)),
            Ok(None) => Ok(CallToolResult::error(vec![ContentBlock::text(format!(
                "partner_not_found: Partner '{}' is not registered. \
                 Register it via PUT /admin/partners/{}.",
                p.mp_id, p.mp_id
            ))])),
            Err(e) => Err(McpError::internal_error(
                format!("Partner store read failed: {e}"),
                None,
            )),
        }
    }

    /// Get daemon health and runtime status.
    ///
    /// Returns the daemon version, instance ID, MaLo cache statistics, and
    /// configured Marktrollen. Useful for verifying connectivity and checking
    /// the current operational state before submitting commands.
    #[tool(
        description = "Get makod health status, version, and MaLo cache statistics",
        meta = mako_service::mcp::read_meta(),
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    #[instrument(skip(self))]
    async fn get_health(&self) -> Result<CallToolResult, McpError> {
        let cache_stats = self.state.malo_cache.stats().await.ok();

        ContentBlock::json(serde_json::json!({
            "status": "ok",
            "version": self.state.version,
            "tenant_id": self.state.tenant,
            "configured_marktrollen": self.state.commands.configured_marktrollen,
            "malo_cache": cache_stats.map(|s| serde_json::json!({
                "count": s.count,
                "last_upsert": s.last_upsert,
            })),
        }))
        .map(|block| CallToolResult::success(vec![block]))
        .map_err(|e| McpError::internal_error(e.message, None))
    }

    /// The operator policy and posture this deployment runs under.
    #[tool(
        description = "The operator policy and posture this makod deployment runs under: each [policy] setting (e.g. as4.unbekannte_absender) with its value, whether it was set or defaulted and the primary source of the value, the declared deployment.rollen, and every allow_* posture. Read-only; a setting changes only by editing makod.toml and restarting.",
        meta = mako_service::mcp::read_meta(),
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    #[instrument(skip(self, parts))]
    async fn get_policy(
        &self,
        rmcp::handler::server::tool::Extension(parts): rmcp::handler::server::tool::Extension<
            axum::http::request::Parts,
        >,
    ) -> Result<CallToolResult, McpError> {
        self.require_einrichtung(&parts)?;
        ContentBlock::json(serde_json::to_value(&*self.state.policy).unwrap_or_default())
            .map(|block| CallToolResult::success(vec![block]))
            .map_err(|e| McpError::internal_error(e.message, None))
    }

    /// Which of the operator's own messages a candidate Formatversion would
    /// refuse — the read `GET /api/v1/format-candidates/{fv}/impact` serves.
    #[tool(
        description = "Which of the operator's own exchanged messages a candidate Formatversion (a Konsultationsfassung imported with `cargo xtask import-profiles --candidate`) would refuse that the binding release accepts: per message the PID, direction, counterparty and the candidate rule's text and location, read from the interchange archive under [format_impact] over its window. Only refusals the candidate adds are listed. Read-only; refused with format_impact_not_configured when [format_impact] is absent.",
        meta = mako_service::mcp::read_meta(),
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    #[instrument(skip(self, parts), fields(fv = %p.fv))]
    async fn get_format_impact(
        &self,
        Parameters(p): Parameters<GetFormatImpactParams>,
        rmcp::handler::server::tool::Extension(parts): rmcp::handler::server::tool::Extension<
            axum::http::request::Parts,
        >,
    ) -> Result<CallToolResult, McpError> {
        self.require_format_impact(&parts)?;
        let Some(state) = self.state.format_impact.clone() else {
            return Ok(CallToolResult::error(vec![ContentBlock::text(
                "format_impact_not_configured: no [format_impact] is configured — the report \
                 reads the candidates tree and the interchange archive it names",
            )]));
        };
        let today = mako_fristen::heute();
        let fv = p.fv;
        let result = tokio::task::spawn_blocking(move || {
            crate::format_impact::get_format_impact(&state, &fv, today)
        })
        .await
        .map_err(|e| McpError::internal_error(e.to_string(), None))?;
        match result {
            Ok(impact) => ContentBlock::json(&impact)
                .map(|block| CallToolResult::success(vec![block]))
                .map_err(|e| McpError::internal_error(e.message, None)),
            Err(e) => {
                let refusal = mako_service::ApiError::from(e);
                let code = refusal.code().unwrap_or("format_impact_refused").to_owned();
                Ok(CallToolResult::error(vec![ContentBlock::text(format!(
                    "{code}: {refusal}"
                ))]))
            }
        }
    }

    /// The deployment's readiness checklist — the value `GET
    /// /admin/einrichtung/deployment` serves, from the same function.
    #[tool(
        description = "The deployment's readiness checklist: every daemon named under [[einrichtung.dienst]] asked for its configuration findings, folded with makod's own into one item per area (identities, certificates, Bilanzierung, access, reachability, format coverage, configuration), each green, amber, red or unknown with the findings that colour it — path, reference and source. An unreachable daemon is unknown, not failing; an answer that is not a report is kept verbatim in `berichte`. Read-only.",
        meta = mako_service::mcp::read_meta(),
        annotations(read_only_hint = true, open_world_hint = false),
        output_schema = rmcp::handler::server::tool::schema_for_output::<mako_service::setup::Checkliste>()
    )]
    #[instrument(skip(self, parts))]
    async fn einrichtung_checkliste(
        &self,
        rmcp::handler::server::tool::Extension(parts): rmcp::handler::server::tool::Extension<
            axum::http::request::Parts,
        >,
    ) -> Result<CallToolResult, McpError> {
        self.require_einrichtung(&parts)?;
        let e = &self.state.einrichtung;
        let andere = mako_service::setup::abfragen(&e.http, &e.dienste).await;
        serde_json::to_value(crate::api::einrichtung_api::deployment(
            &e.aktuell(),
            andere,
        ))
        .map(CallToolResult::structured)
        .map_err(|err| McpError::internal_error(err.to_string(), None))
    }

    /// The configuration the setup interview's answers propose — the value
    /// `POST /admin/einrichtung/vorschlag` serves, from the same function.
    #[tool(
        description = "Propose the configuration a deployment's setup answers describe: one file per daemon (makod.toml, processd.toml), each line marked against what the daemons report as loaded (gleich, neu, weg) and naming the rule or document it satisfies, every unanswered fact a `# FEHLT:` gap, every refused answer (a Gas Rolle under a 99… BDEW-Codenummer, key material instead of a path) in `abgelehnt` with its rule, and `vorbelegt` — the answers the loaded configuration already gives. Holds no secret: certificates and keys are named by path. Read-only; nothing is written to any server.",
        meta = mako_service::mcp::read_meta(),
        annotations(read_only_hint = true, open_world_hint = false),
        output_schema = rmcp::handler::server::tool::schema_for_output::<mako_service::setup::Vorschlag>()
    )]
    #[instrument(skip(self, p, parts))]
    async fn einrichtung_vorschlag(
        &self,
        Parameters(p): Parameters<EinrichtungVorschlagParams>,
        rmcp::handler::server::tool::Extension(parts): rmcp::handler::server::tool::Extension<
            axum::http::request::Parts,
        >,
    ) -> Result<CallToolResult, McpError> {
        self.require_einrichtung(&parts)?;
        let e = &self.state.einrichtung;
        let andere = mako_service::setup::abfragen(&e.http, &e.dienste).await;
        let berichte = crate::api::einrichtung_api::berichte(&e.aktuell(), andere);
        serde_json::to_value(mako_service::setup::vorschlag(&p.antworten, &berichte))
            .map(CallToolResult::structured)
            .map_err(|err| McpError::internal_error(err.to_string(), None))
    }

    /// Look up the MaKo processes a business key names.
    ///
    /// Returns every process the key is correlated with — its stream, workflow
    /// and pending deadlines — so a MaLo with a running Lieferbeginn and a
    /// Sperrung answers both. The key is the one the process was indexed under
    /// when it started, whether from an inbound message or a command:
    /// - GPKE / GeLi Gas → `malo_id` (11-digit Marktlokations-ID) — both
    ///   sides of an EoG on a combined NB+LF deployment
    /// - WiM Strom → `melo_id` (Messlokations-ID)
    /// - WiM Gas Stornierung → `vorgang_id` (Vorgangsnummer from PID 44022)
    ///
    /// A process id is accepted too. Returns `process_not_found` when the key
    /// names no process the caller may read.
    #[tool(
        description = "Look up the MaKo processes a business key names (malo_id, melo_id, vorgang_id or a process id): each process's stream, workflow and pending deadlines.",
        meta = mako_service::mcp::read_meta(),
        annotations(read_only_hint = true, open_world_hint = false),
        output_schema = rmcp::handler::server::tool::schema_for_output::<ProcessesView>()
    )]
    #[instrument(skip(self), fields(business_key = %p.business_key))]
    async fn get_process(
        &self,
        Parameters(p): Parameters<GetProcessParams>,
        rmcp::handler::server::tool::Extension(parts): rmcp::handler::server::tool::Extension<
            axum::http::request::Parts,
        >,
    ) -> Result<CallToolResult, McpError> {
        use mako_engine::registry::RegistryKey;

        let key = RegistryKey::parse(&p.business_key)
            .map_err(|e| McpError::invalid_params(e.to_string(), None))?;
        let tenant = TenantId::from_tenant(&self.state.tenant);
        let internal =
            |e: mako_engine::error::EngineError| McpError::internal_error(e.to_string(), None);
        let identities = processes_named(
            &self.state.process_store.as_process_registry(),
            tenant,
            &key,
        )
        .await
        .map_err(internal)?;

        // § 6a EnWG Informatorisches Unbundling: process reads are scoped per
        // workflow, so a VIU deployment can deny an NB-scoped principal access
        // to LF process state. A process the caller may not read is left out,
        // and none at all answers like not-found, so the reply is no oracle.
        let caller = parts
            .extensions
            .get::<crate::cedar_authz::CallerIdentity>()
            .cloned()
            .ok_or_else(|| {
                McpError::internal_error(
                    "authenticated identity missing from request context".to_owned(),
                    None,
                )
            })?;
        let mut processes = Vec::new();
        for id in identities {
            if !self.state.cedar.authorize_process_read(
                &caller,
                &crate::cedar_authz::ProcessResource {
                    tenant: &self.state.tenant,
                    workflow: id.workflow_id.name.as_ref(),
                    rolle: id.rolle.as_deref(),
                },
            ) {
                continue;
            }
            // A store failure is an error, never „no deadlines": an empty list
            // reads as „nothing pending" on the screen a person acts from.
            let deadlines = self
                .state
                .deadline_store
                .for_stream(id.stream_id())
                .await
                .map_err(internal)?;
            processes.push(ProcessView {
                stream_id: id.stream_id().to_string(),
                workflow_name: id.workflow_id.name.as_ref().to_owned(),
                process_id: id.process_id.to_string(),
                rolle: id.rolle.as_deref().map(str::to_owned),
                deadlines: deadlines
                    .iter()
                    .map(|d| {
                        use time::format_description::well_known::Rfc3339;
                        DeadlineView {
                            deadline_id: d.deadline_id().to_string(),
                            label: d.label().to_owned(),
                            art: deadline_art(d.label()).to_owned(),
                            due_at: d.due_at().format(&Rfc3339).ok(),
                        }
                    })
                    .collect(),
            });
        }

        if processes.is_empty() {
            return Ok(CallToolResult::error(vec![ContentBlock::text(format!(
                "process_not_found: No process for business key '{}'.",
                p.business_key
            ))]));
        }
        serde_json::to_value(ProcessesView {
            business_key: p.business_key,
            processes,
        })
        .map(CallToolResult::structured)
        .map_err(|e| McpError::internal_error(e.to_string(), None))
    }

    /// A process's events, oldest first, with the market messages among them
    /// marked by direction and PID — the thread the Desk's Verlauf draws.
    #[tool(
        description = "A process's recorded events, oldest first (process_id from get_process). An event that is a market message carries richtung (eingang/ausgang), pid and message_ref, as its workflow states it.",
        meta = mako_service::mcp::read_meta(),
        annotations(read_only_hint = true, open_world_hint = false),
        output_schema = rmcp::handler::server::tool::schema_for_output::<ProcessHistory>()
    )]
    async fn get_process_history(
        &self,
        Parameters(p): Parameters<GetProcessHistoryParams>,
        rmcp::handler::server::tool::Extension(parts): rmcp::handler::server::tool::Extension<
            axum::http::request::Parts,
        >,
    ) -> Result<CallToolResult, McpError> {
        use mako_engine::event_store::EventStore as _;

        let not_found = || {
            CallToolResult::error(vec![ContentBlock::text(format!(
                "process_not_found: No process '{}'.",
                p.process_id
            ))])
        };
        let Ok(uuid) = uuid::Uuid::parse_str(p.process_id.trim()) else {
            return Err(McpError::invalid_params(
                "process_id is not a process id".to_owned(),
                None,
            ));
        };
        // The stream is derived from this deployment's tenant, so a process id
        // can name no other tenant's history.
        let tenant = TenantId::from_tenant(&self.state.tenant);
        let stream = mako_engine::ids::StreamId::for_process(
            tenant,
            &mako_engine::ids::ProcessId::from_uuid(uuid),
        );
        let events = self
            .state
            .process_store
            .load(&stream)
            .await
            .map_err(|e| McpError::internal_error(e.to_string(), None))?;
        let Some(first) = events.first() else {
            return Ok(not_found());
        };
        let caller = parts
            .extensions
            .get::<crate::cedar_authz::CallerIdentity>()
            .cloned()
            .ok_or_else(|| {
                McpError::internal_error(
                    "authenticated identity missing from request context".to_owned(),
                    None,
                )
            })?;
        // § 6a EnWG: the same decision as `get_process`, and a refusal answers
        // like not-found, so the reply is no oracle.
        let rolle = self.rolle_des_prozesses(tenant, first.process_id).await?;
        if !self.state.cedar.authorize_process_read(
            &caller,
            &crate::cedar_authz::ProcessResource {
                tenant: &self.state.tenant,
                workflow: first.workflow_id.name.as_ref(),
                rolle: rolle.as_deref(),
            },
        ) {
            return Ok(not_found());
        }
        let mut verlauf = history(p.process_id.trim(), &events);
        let ledger = crate::as4_evidence::As4Evidence::new(
            self.state.process_store.as_ref().clone(),
            tenant,
        );
        for (event, row) in events.iter().zip(&mut verlauf.eintraege) {
            use mako_geli_gas::lieferbeginn::BEENDIGUNG_PID;
            if let (Some(displaced), Some(pid)) = (&row.displaced_assignment, row.pid) {
                row.displacement_delivery = ledger
                    .displacement_delivery(
                        event.process_id,
                        pid,
                        event.event_id,
                        &displaced.supplier,
                    )
                    .await
                    .map_err(|e| McpError::internal_error(e.to_string(), None))?;
            } else if first.workflow_id.name.as_ref() == mako_geli_gas::WORKFLOW_NAME
                && row.pid == Some(BEENDIGUNG_PID)
                && row.richtung.as_deref() == Some("ausgang")
            {
                row.gas_assignment_end = Some(
                    ledger
                        .delivery_leg(event.process_id, BEENDIGUNG_PID)
                        .await
                        .and_then(|leg| GasAssignmentEnd::from_event(event, leg))
                        .map_err(|e| McpError::internal_error(e.to_string(), None))?,
                );
            }
        }
        verlauf.rolle = rolle.map(String::from);
        serde_json::to_value(verlauf)
            .map(CallToolResult::structured)
            .map_err(|e| McpError::internal_error(e.to_string(), None))
    }

    /// List deadlines whose instant has passed and that the deadline worker has
    /// not fired yet.
    ///
    /// Deadlines are never cancelled: each fires into its process, whose
    /// `window_open` decides whether the window is still open. An answered
    /// process therefore stays listed until its timer fires, and a non-empty
    /// result says the worker is behind or failing — not that a Frist was
    /// missed. A missed Frist is the process's own outcome, which processd's
    /// read model reports (`list_overdue_processes`).
    ///
    /// The label names the window: `aperak-*` the APERAK sending window,
    /// `contrl-*` the CONTRL delivery window, every other one the business
    /// Antwortfrist of its Prüfidentifikator — all resolved by `mako_fristen`.
    ///
    /// § 6a EnWG informatorisches Unbundling applies here exactly as it does to
    /// [`Self::get_process`]: each entry names a workflow and its timing, so an
    /// unfiltered listing would tell an NB-scoped principal in a combined-role
    /// (VIU) deployment which supply-side processes exist and which are missing
    /// their regulatory windows. Entries are filtered through the same
    /// `ReadProcess` decision, which the default policy permits for every
    /// authenticated principal — a single-role deployment sees no change.
    ///
    /// Filtering happens after the store scan, so the scan window
    /// ([`OVERDUE_SCAN_WINDOW`]) is deliberately wider than the returned page
    /// ([`OVERDUE_PAGE`]) — otherwise a window full of the other arm's
    /// deadlines would starve a filtered principal of its own.
    #[tool(
        description = "Deadlines whose instant has passed and that the deadline worker has not fired yet (up to 50). \
Deadlines are never cancelled, so an answered process is listed too until its timer fires: a non-empty \
list means the worker is behind or failing, not that a Frist was missed. Whether a process missed its \
Frist is its own outcome — processd `list_overdue_processes`.",
        meta = mako_service::mcp::read_meta(),
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    #[instrument(skip(self))]
    async fn list_overdue_deadlines(
        &self,
        rmcp::handler::server::tool::Extension(parts): rmcp::handler::server::tool::Extension<
            axum::http::request::Parts,
        >,
    ) -> Result<CallToolResult, McpError> {
        let result = self
            .state
            .deadline_store
            .due_now(OVERDUE_SCAN_WINDOW)
            .await
            .map_err(|e| McpError::internal_error(e.to_string(), None))?;

        let caller = parts
            .extensions
            .get::<crate::cedar_authz::CallerIdentity>()
            .cloned()
            .ok_or_else(|| {
                McpError::internal_error(
                    "authenticated identity missing from request context".to_owned(),
                    None,
                )
            })?;

        // A deadline names its workflow, not the role its process acts in:
        // that is on the process's identity.
        let mut visible: Vec<&mako_engine::deadline::Deadline> = Vec::new();
        for d in &result.deadlines {
            let rolle = self
                .rolle_des_prozesses(d.tenant_id(), d.process_id())
                .await?;
            if self.state.cedar.authorize_process_read(
                &caller,
                &crate::cedar_authz::ProcessResource {
                    tenant: &self.state.tenant,
                    workflow: d.workflow_id().name.as_ref(),
                    rolle: rolle.as_deref(),
                },
            ) {
                visible.push(d);
            }
        }

        // `has_more` must stay truthful after filtering: either the store had
        // more beyond the scan window, or filtering left more than one page.
        let has_more = result.has_more || visible.len() > OVERDUE_PAGE;

        let items: Vec<serde_json::Value> = visible
            .iter()
            .take(OVERDUE_PAGE)
            .map(|d| {
                use time::format_description::well_known::Rfc3339;
                let overdue_mins = (time::OffsetDateTime::now_utc() - d.due_at()).whole_minutes();
                serde_json::json!({
                    "deadline_id": d.deadline_id().to_string(),
                    "stream_id":   d.stream_id().to_string(),
                    "label":       d.label(),
                    "due_at":      d.due_at().format(&Rfc3339).ok(),
                    "overdue_by_mins": overdue_mins,
                })
            })
            .collect();

        ContentBlock::json(serde_json::json!({
            "overdue_count": items.len(),
            "has_more":      has_more,
            "alert":         !items.is_empty(),
            "items":         items,
            "note": "Each entry is a deadline not yet fired. The worker fires it into its \
                     process, which decides whether the window is still open.",
        }))
        .map(|block| CallToolResult::success(vec![block]))
        .map_err(|e| McpError::internal_error(e.message, None))
    }

    /// Return how many processes this makod instance has started for its
    /// tenant — finished ones included.
    ///
    /// Counts the tenant's event streams (`process/{tenant}/…`), one per
    /// process. Whether a process is still running is its own replayed state,
    /// which this count does not compute; use it for capacity planning, and
    /// `list_overdue_deadlines` for what needs attention.
    #[tool(
        meta = mako_service::mcp::read_meta(),
        annotations(read_only_hint = true, open_world_hint = false),
        description = "Return how many MaKo processes this instance has started for its tenant, finished ones included."
    )]
    async fn list_active_processes(&self) -> Result<CallToolResult, McpError> {
        use mako_engine::event_store::EventStore as _;
        let prefix = format!("process/{}/", TenantId::from_tenant(&self.state.tenant));
        let count = self
            .state
            .process_store
            .list_streams(Some(&prefix))
            .await
            .map_err(|e| McpError::internal_error(e.to_string(), None))?
            .len();
        ContentBlock::json(serde_json::json!({
            "process_count": count,
            "tenant": self.state.tenant,
            "note": "Processes started for this tenant, finished ones included — one event stream each.",
        }))
        .map(|block| CallToolResult::success(vec![block]))
        .map_err(|e| McpError::internal_error(e.message, None))
    }

    /// Report, per EDIFACT message type, whether today falls inside a
    /// format-version transition window.
    ///
    /// The question this answers is the one an operator has during the annual
    /// BDEW cutover: *are both the outgoing and incoming format versions
    /// dispatchable right now, or have we already switched?*
    #[tool(
        meta = mako_service::mcp::read_meta(),
        annotations(read_only_hint = true, open_world_hint = false),
        description = "Report per message type whether today is inside a BDEW format-version \
                       transition window, naming the outgoing and incoming releases. Use during \
                       the annual FV cutover to confirm both versions are dispatchable."
    )]
    async fn get_format_version_coverage(&self) -> Result<CallToolResult, McpError> {
        use edi_energy::registry::{ReleaseRegistry, TransitionState};

        let registry = ReleaseRegistry::global();
        let today = mako_fristen::heute();

        // Derived from the registry rather than a hardcoded list: `MessageType`
        // is `#[non_exhaustive]`, so an enumeration written here would silently
        // omit any type added upstream — and this tool would then report full
        // coverage while saying nothing about the new one.
        let mut message_types: Vec<edi_energy::MessageType> = registry
            .all_profiles()
            .iter()
            .map(|p| p.message_type())
            .collect();
        message_types.sort_by_key(|mt| mt.as_str());
        message_types.dedup();

        let mut types = Vec::new();
        let mut in_transition = 0_usize;
        for mt in message_types {
            let entry = match registry.transition_state(mt, today, None) {
                TransitionState::Stable { profile } => serde_json::json!({
                    "message_type": mt.to_string(),
                    "state":        "stable",
                    "release":      profile.release().as_str(),
                    "valid_from":   profile.valid_from().map(|d| d.to_string()),
                    "valid_until":  profile.valid_until().map(|d| d.to_string()),
                }),
                TransitionState::Transition { outgoing, incoming } => {
                    in_transition += 1;
                    serde_json::json!({
                        "message_type":     mt.to_string(),
                        "state":            "transition",
                        "outgoing_release": outgoing.release().as_str(),
                        "incoming_release": incoming.release().as_str(),
                        "note": "Both releases must be accepted inbound. Prefer the \
                                 incoming release for outbound.",
                    })
                }
                TransitionState::None => serde_json::json!({
                    "message_type": mt.to_string(),
                    "state":        "no_profile",
                    "note": "No profile is valid on this date — inbound messages of \
                             this type cannot be validated.",
                }),
            };
            types.push(entry);
        }

        ContentBlock::json(serde_json::json!({
            "as_of":                 today.to_string(),
            "receive_tolerance_days": registry.receive_tolerance_days(),
            "types_in_transition":   in_transition,
            "message_types":         types,
            "note": "Adapter coverage itself is enforced at startup — makod panics if a \
                     workflow lacks a MessageAdapter for any known format version, so a \
                     running instance always covers every release listed here. This tool \
                     reports which releases are *in force*, which is what changes daily \
                     during a cutover.",
        }))
        .map(|block| CallToolResult::success(vec![block]))
        .map_err(|e| McpError::internal_error(e.message, None))
    }

    /// Return outbox delivery status: total pending messages, oldest pending message age.
    ///
    /// Use for operational monitoring and incident triage ("are messages stuck in
    /// the outbox?").  A non-zero queue with old messages indicates a stalled
    /// outbox worker or unavailable trading partner.
    #[tool(
        meta = mako_service::mcp::read_meta(),
        annotations(read_only_hint = true, open_world_hint = false),
        description = "Return current AS4 outbox delivery status: pending count and age."
    )]
    async fn get_outbox_status(&self) -> Result<CallToolResult, McpError> {
        use mako_engine::outbox::OutboxStore as _;
        // pending_now gives a snapshot of up to 100 messages due for delivery now.
        let pending: Vec<mako_engine::outbox::OutboxMessage> = self
            .state
            .process_store
            .pending_now(100)
            .await
            .map_err(|e| McpError::internal_error(e.to_string(), None))?;
        let total_in_queue: usize = self
            .state
            .process_store
            .len()
            .await
            .map_err(|e| McpError::internal_error(e.to_string(), None))?;

        let now = time::OffsetDateTime::now_utc();
        let oldest_secs: i64 = pending
            .iter()
            .map(|m| (now - m.created_at).whole_seconds())
            .max()
            .unwrap_or(0);

        let alert = total_in_queue > 0 && oldest_secs > 300; // >5 min = potentially stuck
        ContentBlock::json(serde_json::json!({
            "pending_now_sample":    pending.len(),
            "total_in_queue":        total_in_queue,
            "oldest_pending_secs":   oldest_secs,
            "alert": alert,
            "tenant": self.state.tenant,
            "note": if alert {
                "⚠️ Messages have been in the outbox for more than 5 minutes — \
                 the outbox worker may be stalled or the recipient endpoint may be down. \
                 Check makod logs for AS4 delivery errors."
            } else {
                "Outbox is processing normally."
            },
        }))
        .map(|block| CallToolResult::success(vec![block]))
        .map_err(|e| McpError::internal_error(e.message, None))
    }

    /// Rehearse a command: its door up to the pre-send check, the verdict and
    /// the message it built, segment by segment with the MIG's names. Writes
    /// nothing — no process, no outbox entry, no idempotency record.
    #[tool(
        meta = mako_service::mcp::read_meta(),
        annotations(read_only_hint = true, open_world_hint = false),
        description = "Rehearse a MaKo command before go-live: run its door up to the pre-send AHB check and return the verdict (`urteil`, the door's own refusal in `grund`) and the message it built, each segment named as its format version's profile names the place. Nothing is queued, sent or stored. Only commands whose door checks before it writes are rehearsable.",
        output_schema = rmcp::handler::server::tool::schema_for_output::<crate::commands_api::probe::Probe>()
    )]
    #[instrument(skip(self), fields(command = %p.command))]
    async fn rehearse_command(
        &self,
        Parameters(p): Parameters<RehearseCommandParams>,
        rmcp::handler::server::tool::Extension(parts): rmcp::handler::server::tool::Extension<
            axum::http::request::Parts,
        >,
    ) -> Result<CallToolResult, McpError> {
        use crate::commands_api::probe::{ProbeRefusal, rehearse, zulassen};

        let command = p.command.to_lowercase();
        let refused = |r: ProbeRefusal| match r {
            ProbeRefusal::Engine(e) => McpError::internal_error(e, None),
            r => McpError::invalid_params(format!("{}: {}", r.code(), r.sentence()), None),
        };
        let marktrolle =
            zulassen(&self.state.commands, &command, p.marktrolle.as_deref()).map_err(&refused)?;
        let identity = parts
            .extensions
            .get::<crate::cedar_authz::CallerIdentity>()
            .cloned()
            .ok_or_else(|| {
                McpError::internal_error(
                    "authenticated identity missing from request context".to_owned(),
                    None,
                )
            })?;
        if !self.state.cedar.authorize_rehearsal(
            &identity,
            &crate::cedar_authz::CommandResource {
                name: &command,
                marktrolle: &marktrolle,
                pid: crate::commands_api::command_primary_pid(&command)
                    .map_or(0, mako_engine::types::Pruefidentifikator::as_u32),
                tenant: &self.state.commands.tenant_id.to_string(),
            },
        ) {
            return Err(McpError::invalid_request(
                format!("Cedar policy denied RehearseCommand for {command:?}"),
                None,
            ));
        }
        let probe = rehearse(&self.state.commands, &command, marktrolle, &p.payload)
            .await
            .map_err(refused)?;
        serde_json::to_value(probe)
            .map(CallToolResult::structured)
            .map_err(|e| McpError::internal_error(e.to_string(), None))
    }

    /// The most recent permanently-failed (dead-lettered) messages, and how
    /// many the store holds in all.
    ///
    /// A dead letter is an inbound message no workflow could take or an
    /// outbound one whose delivery was exhausted; each needs an operator,
    /// and `reason_label` says which. `gesamt` is
    /// the count of every record, so a reader never takes the page for the
    /// total.
    #[tool(
        meta = mako_service::mcp::read_meta(),
        annotations(read_only_hint = true, open_world_hint = false),
        description = "The 20 most recent permanently dead-lettered messages, the most recent first, and `gesamt`: how many dead letters the store holds in all.",
        output_schema = rmcp::handler::server::tool::schema_for_output::<DeadLetters>()
    )]
    async fn list_dead_letters(
        &self,
        rmcp::handler::server::tool::Extension(parts): rmcp::handler::server::tool::Extension<
            axum::http::request::Parts,
        >,
    ) -> Result<CallToolResult, McpError> {
        self.require_any_process_read(&parts)?;
        let store = &self.state.process_store;
        let (page, gesamt) = tokio::try_join!(
            store.list_dead_letters(DEAD_LETTER_PAGE),
            store.count_dead_letters(),
        )
        .map_err(|e| McpError::internal_error(e.to_string(), None))?;
        serde_json::to_value(DeadLetters::of(page, gesamt))
            .map(CallToolResult::structured)
            .map_err(|e| McpError::internal_error(e.to_string(), None))
    }
}

// ── Prompt argument types ─────────────────────────────────────────────────────

/// Arguments for the `gpke-lieferbeginn` prompt.
#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct GpkeLieferbeginnArgs {
    /// 11-digit Marktlokations-ID.
    pub malo_id: String,
    /// Supply start date (YYYY-MM-DD).
    pub lieferbeginn_datum: String,
}

/// The `gpke-lieferbeginn` prompt's text: the 55001 body it tells the model to
/// submit is a complete `mako_markt::commands::GpkeLieferbeginnAnmelden`, its
/// contract facts marked as examples the user replaces, on one `payload: `
/// line the prompt test reads back into the typed body.
fn gpke_lieferbeginn_text(malo_id: &str, lieferbeginn_datum: &str) -> String {
    let payload = serde_json::json!({
        "malo_id": malo_id,
        "lieferbeginn_datum": lieferbeginn_datum,
        "transaktionsgrund": "E03",
        "bilanzkreis": "11XBK-LF-------9",
        "haushaltskunde": true,
        "enfg_grundlage": "ZG1",
        "kunde": {
            "vorname": "Erika",
            "nachname": "Mustermann",
            "anschrift": {
                "strasse": "Hauptstraße", "hausnummer": "1",
                "postleitzahl": "50667", "ort": "Köln", "landescode": "DE"
            }
        }
    });
    format!(
        "I need to initiate a GPKE Lieferbeginn (electricity supplier change) \
         for MaLo {malo_id} starting {lieferbeginn_datum}.\n\
         \n\
         Please:\n\
         1. Call `get_malo` with malo_id=\"{malo_id}\" to verify the MaLo is \
            cached and show me the NB/MSB MP-IDs.\n\
         2. Ask me for the contract facts the Anmeldung 55001 makes Muss \
            (UTILMD AHB Strom 2.2 Kap. 8.2) — none has a default. The body below \
            shows each with an example value; replace every one with the \
            contract's: the transaktionsgrund (E01 Ein-/Auszug or E03 Wechsel), \
            the bilanzkreis, haushaltskunde, enfg_grundlage (ZF9/ZG0/ZG1, with \
            enfg_grund beside ZF9), the kunde with his Korrespondenzanschrift, and \
            transaktionsgrund_ergaenzung only for a ruhende Marktlokation (ZAP).\n\
         3. Call `submit_command` with command \"gpke.lieferbeginn.anmelden\" and \
            the body, which takes no other key:\n\
         payload: {payload}\n\
         4. Report the process_id and status.\n\
         5. Explain next steps — the answer Frist, a Bestätigung (PID 55002) or \
            Ablehnung (PID 55003):\n{frist}",
        frist = render_fristen(&[55_001]),
    )
}

/// Arguments for the `geli-lieferbeginn` prompt.
#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct GeliLieferbeginnArgs {
    /// 11-digit gas Marktlokations-ID.
    pub malo_id: String,
    /// Lieferbeginn (YYYYMMDD, gesetzliche deutsche Zeit) — the body's
    /// `process_date`.
    pub process_date: String,
}

/// The `geli-lieferbeginn` prompt's text: the 44001 body it tells the model to
/// submit is a complete `mako_markt::commands::GeliLieferbeginnAnmelden`, its
/// contract facts marked as examples the user replaces. The body's line starts
/// with `payload: ` and holds the JSON alone, so the prompt test reads it back
/// into the typed body.
fn geli_lieferbeginn_text(malo_id: &str, process_date: &str) -> String {
    let payload = serde_json::json!({
        "malo_id": malo_id,
        "process_date": process_date,
        "transaktionsgrund": "E03",
        "bilanzkreis": "THE0BFH000000001",
        "abrechnungsintervall_monate": 12,
        "haushaltskunde": true,
        "netznutzungsvertrag": "LIEFERANT_NB",
        "netznutzung_zahler": "LIEFERANT",
        "gemeinderabatt_prozent": "0",
        "kunde": {
            "vorname": "Erika",
            "nachname": "Mustermann",
            "anschrift": {
                "strasse": "Hauptstraße", "hausnummer": "1",
                "postleitzahl": "50667", "ort": "Köln", "landescode": "DE"
            }
        },
        "ablesekarte": {
            "vorname": "Erika",
            "nachname": "Mustermann",
            "anschrift": {
                "strasse": "Hauptstraße", "hausnummer": "1",
                "postleitzahl": "50667", "ort": "Köln", "landescode": "DE"
            }
        }
    });
    format!(
        "I need to initiate a GeLi Gas Lieferbeginn (gas supplier change) \
         for gas MaLo {malo_id} starting {process_date}.\n\
         \n\
         Please:\n\
         1. Call `get_malo` with malo_id=\"{malo_id}\" to verify the MaLo is \
            cached and show me the GNB MP-ID.\n\
         2. Ask me for the contract facts the Anmeldung 44001 makes Muss \
            (UTILMD AHB Gas 1.2 Kap. 5.6) — none has a default. The body below \
            shows each with an example value; replace every one with the \
            contract's: the transaktionsgrund, the bilanzkreis, \
            abrechnungsintervall_monate (1, 3, 6 or 12), haushaltskunde, \
            netznutzungsvertrag, netznutzung_zahler, gemeinderabatt_prozent, the \
            kunde with his Korrespondenzanschrift and the ablesekarte.\n\
         3. Call `submit_command` with command \"geli.lieferbeginn.anmelden\" and \
            the body, which takes no other key:\n\
         payload: {payload}\n\
         4. Report the process_id and status.\n\
         5. Explain next steps — the GNB's answer Frist (Saturday is not a \
            Werktag; nor Sunday or a gesetzlicher Feiertag; German local time):\n{frist}",
        frist = render_fristen(&[44_001]),
    )
}

/// Arguments for the `wim-geraetewechsel` prompt.
#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct WimGeraetewechselArgs {
    /// The order: 55039 Kündigung, 55042 Anmeldung, 55051 Ende, 55168
    /// Verpflichtungsanfrage; Gas 44039, 44042, 44051, 44168.
    pub pid: String,
    /// 33-character Messlokations-ID.
    pub melo_id: String,
    /// Requested execution date (YYYYMMDD, German local time).
    pub process_date: String,
    /// Marktpartner-ID of the counterparty: the MSBA on a Kündigung, the NB on
    /// an Anmeldung and an Ende, the gMSB on a Verpflichtungsanfrage.
    pub receiver_mp_id: String,
    /// Initiating Marktrolle: NB or MSB.
    pub marktrolle: String,
}

// ── Prompt router ─────────────────────────────────────────────────────────────

#[prompt_router]
impl MakodMcpHandler {
    #[prompt(
        name = "gpke-lieferbeginn",
        description = "Guided workflow: GPKE Lieferbeginn Strom (electricity supplier change)"
    )]
    async fn gpke_lieferbeginn_prompt(
        &self,
        Parameters(args): Parameters<GpkeLieferbeginnArgs>,
    ) -> Vec<PromptMessage> {
        vec![PromptMessage::new_text(
            Role::User,
            gpke_lieferbeginn_text(&args.malo_id, &args.lieferbeginn_datum),
        )]
    }

    #[prompt(
        name = "geli-lieferbeginn",
        description = "Guided workflow: GeLi Gas Lieferbeginn (gas supplier change)"
    )]
    async fn geli_lieferbeginn_prompt(
        &self,
        Parameters(args): Parameters<GeliLieferbeginnArgs>,
    ) -> Vec<PromptMessage> {
        vec![PromptMessage::new_text(
            Role::User,
            geli_lieferbeginn_text(&args.malo_id, &args.process_date),
        )]
    }

    #[prompt(
        name = "wim-geraetewechsel",
        description = "Guided workflow: WiM Gerätewechsel (meter device change)"
    )]
    async fn wim_geraetewechsel_prompt(
        &self,
        Parameters(args): Parameters<WimGeraetewechselArgs>,
    ) -> Vec<PromptMessage> {
        let pid = &args.pid;
        let melo_id = &args.melo_id;
        let date = &args.process_date;
        let receiver = &args.receiver_mp_id;
        let marktrolle = &args.marktrolle;
        vec![PromptMessage::new_text(
            Role::User,
            format!(
                "I need to send the WiM MSB-Wechsel order {pid} \
                 for MeLo {melo_id} on {date}, acting as {marktrolle}.\n\
                 \n\
                 Please:\n\
                 1. Ask me for the facts the order carries and never invent one: a Kündigung \
                    the Kunde (`kunde`), an Anmeldung the Kunde with its address and who \
                    receives the Ablesekarte (`ablesekarte`), a Verpflichtungsanfrage the \
                    Netzbetreiber's record (`stammdaten`), an Ende nothing more.\n\
                 2. Call `submit_command` with:\n\
                    - command: \"wim.geraetewechsel.beauftragen\"\n\
                    - marktrolle: \"{marktrolle}\"\n\
                    - payload: {{\"pid\": {pid}, \"melo_id\": \"{melo_id}\", \
                       \"process_date\": \"{date}\", \"receiver_mp_id\": \"{receiver}\", …}}\n\
                    A refusal names each missing fact.\n\
                 3. Report the process_id and status.\n\
                 4. Explain next steps — the answer Frist is the PID's:\n{frist}",
                frist = render_fristen(&[
                    55_039, 55_042, 55_051, 55_168, 44_039, 44_042, 44_051, 44_168
                ]),
            ),
        )]
    }
    #[prompt(
        name = "msb-preisanfrage",
        description = "Request and answer an equipment takeover quotation (REQOTE 35001 / QUOTES 15001)"
    )]
    async fn msb_preisanfrage_prompt(&self) -> Vec<PromptMessage> {
        vec![
            PromptMessage::new_text(
                Role::User,
                "How do I request a price quote from the existing MSB (aMSB) when switching meter operators?",
            ),
            PromptMessage::new_text(
                Role::Assistant,
                format!(
                    "The incoming MSB sends REQOTE 35001 with `wim.preisanfrage.anfragen` for the commissioned MeLo.\n\n\
                     The incumbent receives a request with its own process ID and answer window. {frist}\n\n\
                     Prepare QUOTES 15001 with the request document number in header RFF+AAV and the requested delivery point. \
                     Review the complete message in the Desk, or supply it in `nachricht` on `wim.preisanfrage.angebot-senden` with that process ID and location. \
                     Use `get_process` with the process ID to inspect the outcome.",
                    frist = render_fristen(&[35_001])
                ),
            ),
        ]
    }

    #[prompt(
        name = "wim-gas-anmeldung",
        description = "Guided workflow: WiM Gas MSB-Wechsel (GNB approves or rejects a GMSB Anmeldung request)"
    )]
    async fn wim_gas_anmeldung_prompt(&self) -> Vec<PromptMessage> {
        vec![
            PromptMessage::new_text(
                Role::User,
                "I received a WiM Gas MSB-Wechsel Anmeldung (UTILMD G PID 44042–44053) from the new GMSB. How do I respond?",
            ),
            PromptMessage::new_text(
                Role::Assistant,
                format!(
                    "**WiM Gas MSB-Wechsel Anmeldung (AWH WiM Gas 2.0)**\n\n\
                 The GNB (Gasnetzbetreiber) answers within the PID's Frist (Saturdays, Sundays and gesetzliche Feiertage are not Werktage; German local time CET/CEST):\n{frist}\n\n\
                 **Step 1 — Find the process:**\n\
                 Call `get_process` with the gas `malo_id` from the inbound UTILMD G.\n\
                 - If `processes` lists the MSB-Wechsel workflow → proceed to step 2.\n\
                 - If `process_not_found` → the AS4 message was not yet ingested; check the AS4 inbound log.\n\n\
                 **Step 2 — Check the deadline:**\n\
                 Inspect that process's `deadlines` in the get_process response.\n\
                 A pending `response-*` deadline is when the Frist ends — answer before it. One whose `due_at` has passed \
                 has not fired yet: the deadline worker is behind (`list_overdue_deadlines`).\n\n\
                 **Step 3 — Answer.** WiM Strom and Gas run on one engine, so the \
                 answer is the Sparte-neutral MSB-Wechsel command; the Gas tree is \
                 selected from the inbound PID, not from the command name.\n\
                 Call `submit_command` with:\n\
                 - command: \"wim.geraetewechsel.bestaetigen\" or \".ablehnen\"\n\
                 - marktrolle: \"NB\" (or \"GNB\")\n\
                 - payload: {{\"melo_id\": \"<Messlokation>\", \"antwortcode\": \"<code of the tree>\"}}\n\n\
                 A Bestätigung also carries your record of the Messlokation as `stammdaten`.\n\n\
                 **The codes of E_2002, the tree of the 44042:**\n{codes}\n\n\
                 **Note:** `processd` auto-STP handles this automatically when configured. Manual dispatch is only needed for escalated cases.",
                    codes = render_codes(mako_pruefung::codes::EBD_ANMELDUNG_MSB_GAS),
                    frist = render_fristen(&[44_042])
                ),
            ),
        ]
    }

    #[prompt(
        name = "gpke-sperrung",
        description = "Guided workflow: the NB answers a Sperr- or Entsperrauftrag, reports the act and answers a Stornierung (Strom and Gas)"
    )]
    async fn gpke_sperrung_prompt(&self) -> Vec<PromptMessage> {
        use mako_engine::sperrung_nb::Baeume;
        let frist = |pid| {
            mako_fristen::antwort::antwort_obligation(pid)
                .map(|o| o.frist.beschreibung())
                .unwrap_or_default()
        };
        let text = format!(
            "**Sperrprozess — the Netzbetreiber's side**\n\n\
             Strom: `gpke-sperrung` and `gpke.sperrung.…`, marktrolle `NB`. Gas:\n\
             `geli-gas-sperrung-nb` and `geli.sperrung.…`, marktrolle `GNB`.\n\n\
             `processd` keeps this queue and issues the three commands from its\n\
             `/api/v1/sperr-orders` routes. Call them here only when driving `makod`\n\
             without it.\n\n\
             **Step 1 — Find the process.** Call `get_process` with the `malo_id`; every\n\
             command below takes its `process_id` beside the `malo_id`.\n\n\
             **Step 2 — Answer the order** (`gpke.sperrung.beantworten`,\n\
             {frist_auftrag}):\n\
             `antwortcode`, with `bemerkung` where the code requires a reason and `kosten`\n\
             beside `A09` on a Sperrauftrag. The code decides between ORDRSP 19116 and\n\
             19117.\n\n\
             Sperrauftrag (Strom):\n{sperrauftrag}\n\
             Entsperrauftrag (Strom):\n{entsperrauftrag}\n\
             **Step 3 — Report the act** (`gpke.sperrung.ausfuehrung.melden`), one of:\n\
             - `ergebnis`: {{\"status\": \"executed\", \"completed_at\": \"<RFC 3339>\", \"code\": \"A07\"}}\n\
             - `ergebnis`: {{\"status\": \"failed\", \"code\": \"<A01–A06, A08>\", \"reason\": \"<why>\"}}\n\
             - `ergebnis`: {{\"status\": \"refused\", \"code\": \"A01\", \"reason\": \"<the MSB's reason>\"}}\n\n\
             An Entsperrung reports `A01` when done and `A02` when it failed. The IFTSTA\n\
             21039 goes to the LF, and after a success to the MSB as well.\n\n\
             **Step 4 — Answer a Stornierung** (`gpke.sperrung.stornierung.beantworten`,\n\
             {frist_storno}) with `antwortcode`:\n{stornierung}\n\
             The LF's own commands are `gpke.sperrung.beauftragen` (17115),\n\
             `gpke.entsperrung.beauftragen` (17117) and `gpke.sperrung.stornieren` (39000);\n\
             for Gas the same three under `geli.`, issued as `LFG`.\n\n\
             **Source:** GPKE Teil 2 Kap. 3.5 (BK6-24-174 Anlage 1b, S. 103–115); BDEW-AWH\n\
             Sperrprozesse Gas V1.0 Kap. 3.2–3.4; EBD 4.3 Kap. 6.12–6.14 and 18.2–18.4.",
            frist_auftrag = frist(mako_engine::sperrung_nb::SPERRAUFTRAG_PID),
            frist_storno = frist(mako_engine::sperrung_nb::STORNIERUNG_PID),
            sperrauftrag = render_codes(Baeume::STROM.sperrauftrag),
            entsperrauftrag = render_codes(Baeume::STROM.entsperrauftrag),
            stornierung = render_codes(Baeume::STROM.stornierung),
        );
        vec![
            PromptMessage::new_text(
                Role::User,
                "A Lieferant sent us a Sperrauftrag. How do I answer it and report the outcome?",
            ),
            PromptMessage::new_text(Role::Assistant, text),
        ]
    }
}

#[tool_handler]
#[prompt_handler]
impl ServerHandler for MakodMcpHandler {
    /// The revisions every mako MCP server speaks, not the SDK's set.
    fn supported_protocol_versions(
        &self,
    ) -> std::borrow::Cow<'static, [rmcp::model::ProtocolVersion]> {
        mako_service::mcp::supported_revisions()
    }

    fn get_info(&self) -> ServerConfig {
        let configured = &self.state.commands.configured_marktrollen;

        let cmd_lines: String = COMMAND_REGISTRY
            .iter()
            .filter(|d| {
                !d.name.ends_with(".empfangen")
                    && d.permitted_roles
                        .iter()
                        .any(|r| configured.iter().any(|c| c == r.as_code()))
            })
            .map(|d| {
                let effective_roles: Vec<&str> = d
                    .permitted_roles
                    .iter()
                    .filter(|r| configured.iter().any(|c| c == r.as_code()))
                    .map(|r| r.as_code())
                    .collect();
                format!(
                    "  - `{}` (Marktrolle: {})",
                    d.name,
                    effective_roles.join("/")
                )
            })
            .collect::<Vec<_>>()
            .join("\n");

        let instructions = format!(
            "# makod v{ver} — MaKo/BDEW EDI@Energy process engine\n\
             \n\
             ## Instance\n\
             \n\
             Tenant: `{tenant}` | Marktrollen: {roles}\n\
             \n\
             ## Commands available on this instance\n\
             \n\
             {cmd_lines}\n\
             \n\
             Use `list_commands` for details (PID, multi-role flag, payload schema).\n\
             Use `submit_command` to execute. Always verify the MaLo is cached (`get_malo`) before\n\
             submitting GPKE or GeLi Gas commands.\n\
             \n\
             ## Regulatory deadlines\n\
             \n\
             The answer Frist runs per inbound PID (`mako_fristen::antwort`):\n\
             \n\
             {fristen}\n\
             \n\
             MaBiS has no Antwortfrist — the Clearingfenster of BK6-24-174 Anlage 3 \
             Kap. 3.10 Tabelle 2 bounds it. An INVOIC is answered against the \
             Zahlungsziel it carries (`SG8 DTM+265`).\n\
             \n\
             **Saturday is not a Werktag** (GPKE Teil 1 Kap. 2 and Kap. 7). A holiday observed in any single \
             Bundesland counts nationwide; 24.12. and 31.12. count as holidays. All deadlines in \
             gesetzlicher deutscher Zeit (CET/CEST).\n\
             \n\
             ## Error prefixes\n\
             \n\
             `malo_not_found` → seed via `PUT /admin/malo/{{id}}` | \
             `invalid_payload` → check required fields | \
             `duplicate_process` → active process exists | \
             `process_not_found` → initiate first | \
             `role_not_configured` → instance not started with that Marktrolle | \
             `invalid_state` → the process is not in the state the command needs | \
             `command_rejected` → the workflow refuses this command now | \
             `engine_error` → internal error\n\
             \n\
             ## Prompts\n\
             \n\
             Use the `gpke-lieferbeginn`, `geli-lieferbeginn`, `wim-geraetewechsel`,\n\
             `wim-gas-anmeldung`, `gpke-sperrung`, and `msb-preisanfrage` prompts\n\
             for guided step-by-step workflows with pre-filled instructions.",
            ver = self.state.version,
            tenant = self.state.tenant,
            fristen = render_fristen(&[
                55_001, 55_004, 55_007, 55_010, 55_016, 44_001, 44_004, 44_013, 55_039, 55_042,
                55_051, 55_168, 44_039, 44_042, 44_051, 44_168,
            ]),
            roles = configured.join(", "),
        );

        InitializeResult::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_resources()
                .enable_prompts()
                .enable_completions()
                .build(),
        )
        .with_server_info(Implementation::new("makod", &self.state.version))
        .with_instructions(instructions)
    }

    async fn list_resources(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, McpError> {
        // Static resources are empty; all data is accessed via URI templates.
        Ok(ListResourcesResult {
            resources: vec![],
            next_cursor: None,
            ..Default::default()
        })
    }

    async fn list_resource_templates(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListResourceTemplatesResult, McpError> {
        Ok(ListResourceTemplatesResult {
            resource_templates: vec![
                ResourceTemplate::new("malo://{malo_id}", "MaLo record")
                    .with_description(
                        "Marktlokation master-data record identified by its 11-digit ID. \
                         Contains NB/MSB MP-IDs, MeLo IDs, and address data resolved from \
                         the BDEW API-Webdienste Strom.",
                    )
                    .with_mime_type("application/json"),
                ResourceTemplate::new("partner://{mp_id}", "Trading partner")
                    .with_description(
                        "Trading-partner record identified by its Marktpartner-ID. \
                         Contains the AS4 inbox URL, market roles, and communication \
                         channel configuration.",
                    )
                    .with_mime_type("application/json"),
            ],
            next_cursor: None,
            ..Default::default()
        })
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, McpError> {
        let uri = request.uri.as_str();

        if let Some(malo_id) = uri.strip_prefix("malo://") {
            return match self.state.malo_cache.get(malo_id).await {
                Ok(Some(record)) => {
                    let json =
                        serde_json::to_string_pretty(&record).unwrap_or_else(|_| "{}".to_owned());
                    Ok(ReadResourceResult::new(vec![
                        ResourceContents::text(json, uri).with_mime_type("application/json"),
                    ])
                    .into())
                }
                Ok(None) => Err(McpError::resource_not_found(
                    format!("MaLo '{malo_id}' not in cache"),
                    None,
                )),
                Err(e) => Err(McpError::internal_error(
                    format!("Cache read failed: {e}"),
                    None,
                )),
            };
        }

        if let Some(mp_id_str) = uri.strip_prefix("partner://") {
            let mp_id = mako_engine::types::MarktpartnerCode::new(mp_id_str);
            return match self
                .state
                .partner_store
                .get(TenantId::from_tenant(&self.state.tenant), &mp_id)
                .await
            {
                Ok(Some(record)) => {
                    let json =
                        serde_json::to_string_pretty(&record).unwrap_or_else(|_| "{}".to_owned());
                    Ok(ReadResourceResult::new(vec![
                        ResourceContents::text(json, uri).with_mime_type("application/json"),
                    ])
                    .into())
                }
                Ok(None) => Err(McpError::resource_not_found(
                    format!("Partner '{mp_id_str}' not registered"),
                    None,
                )),
                Err(e) => Err(McpError::internal_error(
                    format!("Partner store read failed: {e}"),
                    None,
                )),
            };
        }

        Err(McpError::resource_not_found(
            format!("Unknown resource URI: {uri}"),
            None,
        ))
    }

    async fn complete(
        &self,
        request: CompleteRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CompleteResult, McpError> {
        let partial = request.argument.value.to_lowercase();

        let values: Vec<String> = match &request.r#ref {
            // Prompt argument completions
            Reference::Prompt(p) => match (p.name.as_str(), request.argument.name.as_str()) {
                ("wim-geraetewechsel", "marktrolle") => {
                    vec!["NB".into(), "MSB".into()]
                }
                ("gpke-lieferbeginn" | "geli-lieferbeginn", "command") | (_, "command") => {
                    // Suggest available command names from the static registry
                    COMMAND_REGISTRY
                        .iter()
                        .map(|d| d.name.to_string())
                        .filter(|name| name.to_lowercase().contains(&partial))
                        .collect()
                }
                _ => vec![],
            },
            // Resource URI template variable completions
            Reference::Resource(_) => vec![],
            // Future Reference variants (non_exhaustive enum)
            _ => vec![],
        };

        let completion = CompletionInfo::with_pagination(values, None, false)
            .map_err(|e| McpError::internal_error(e, None))?;
        Ok(CompleteResult::new(completion))
    }
}

// ── Auth middleware ───────────────────────────────────────────────────────────

/// Axum middleware that enforces Bearer token authentication and Cedar
/// `UseMcp` authorization on the `/mcp` path.
///
/// Any request without a valid `Authorization: Bearer <token>` header is
/// rejected with `401 Unauthorized`. Authenticated principals without the
/// `UseMcp` permission are rejected with `403 Forbidden`.
async fn mcp_auth_middleware(
    axum::extract::State(state): axum::extract::State<Arc<MakodMcpState>>,
    mut request: axum::extract::Request,
    next: Next,
) -> axum::response::Response {
    use crate::cedar_authz::McpResource;

    let identity = match state.cedar.authenticate(request.headers()) {
        Some(id) => id,
        None => {
            return mako_service::ApiError::Unauthorized.into_response();
        }
    };

    if !state.cedar.authorize_mcp(
        &identity,
        &McpResource {
            tenant: &state.tenant,
        },
    ) {
        return mako_service::ApiError::forbidden("UseMcp permission denied").into_response();
    }

    // Forward the authenticated identity to the tool handlers: rmcp injects
    // the request's `http::request::Parts` (including these extensions) into
    // the tool context, so `submit_command` can run the per-command Cedar
    // check with the same principal the transport authenticated.
    request.extensions_mut().insert(identity);

    next.run(request).await
}

// ── Router ────────────────────────────────────────────────────────────────────

/// Build an axum [`Router`] that serves the MCP Streamable HTTP transport at
/// `/mcp`.
///
/// The router is protected by the Cedar `CedarAuthorizer` middleware — every
/// HTTP request must carry a valid Bearer token.
///
/// The server holds no session (`mako_service::mcp::service`), so shutdown
/// needs no MCP-specific cleanup: a request ends with its answer, and the
/// server's graceful shutdown drains the ones in flight. `_shutdown` is not
/// handed to rmcp, whose token would answer them with an empty 500 instead.
///
/// # How to mount
///
/// ```rust,ignore
/// let http_app = existing_router
///     .merge(mcp_server::router(mcp_state, shutdown_token.clone()));
/// ```
pub fn router(state: Arc<MakodMcpState>, _shutdown: CancellationToken) -> Router {
    let config = StreamableHttpServerConfig::default()
        .with_sse_keep_alive(Some(std::time::Duration::from_secs(30)));

    let mcp_service = mako_service::mcp::service(
        {
            let state = state.clone();
            move || Ok(MakodMcpHandler::new(state.clone()))
        },
        config,
    );

    Router::new()
        .route_service("/mcp", mcp_service)
        .layer(middleware::from_fn_with_state(
            state.clone(),
            mcp_auth_middleware,
        ))
}

// ── Helpers ───────────────────────────────────────────────────────────────────
/// One answer obligation as a sentence, rendered from `mako_fristen::antwort`.
///
/// Every Frist the MCP surface states goes through here, so a sentence cannot
/// state a window the engine does not apply.
fn render_frist(o: &mako_fristen::antwort::AntwortObligation) -> String {
    format!(
        "{pid} {name}: the {who} answers {when} ({source})",
        pid = o.trigger_pid,
        name = o.name,
        who = o.answered_by,
        when = o.frist.beschreibung(),
        source = o.source,
    )
}

/// The rendered Fristen of `pids`, one per line; a PID the catalogue does not
/// know contributes nothing.
fn render_fristen(pids: &[u32]) -> String {
    pids.iter()
        .filter_map(|p| mako_fristen::antwort::antwort_obligation(*p))
        .map(render_frist)
        .collect::<Vec<_>>()
        .join("\n")
}

/// The answer codes `ebd` publishes, one per line with their Cluster and wording.
fn render_codes(ebd: &str) -> String {
    use mako_pruefung::codes::{Cluster, codes_im_cluster};
    [Cluster::Zustimmung, Cluster::Ablehnung]
        .into_iter()
        .flat_map(|cluster| codes_im_cluster(ebd, cluster))
        .map(|c| format!("- `{}` ({}): {}", c.code, c.cluster.label(), c.bedeutung))
        .collect::<Vec<_>>()
        .join("\n")
}

/// What to expect after a command succeeds: the answer Frist of every PID the
/// command waits on, rendered from `mako_fristen::antwort` ([`render_frist`]).
/// A PID the catalogue knows no Frist for gets none.
fn next_steps_hint(command: &str) -> String {
    const WIM_BEIDE: &[u32] = &[
        55_039, 55_042, 55_051, 55_168, 44_039, 44_042, 44_051, 44_168,
    ];
    let (lead, pids): (&str, &[u32]) = match command {
        "gpke.lieferbeginn.anmelden" => ("Anmeldung sent.", &[55_001]),
        "gpke.lieferende.anmelden" => ("Abmeldung sent.", &[55_004]),
        "gpke.kuendigung.anmelden" => ("Kündigung sent to the LFA.", &[55_016]),
        "geli.lieferbeginn.anmelden" => ("Anmeldung sent to the GNB.", &[44_001]),
        "geli.lieferende.anmelden" => ("Abmeldung sent to the GNB.", &[44_004]),
        "gpke.stornierung.initiieren" => {
            return "Stornierung (UTILMD 55022) sent. The receiver of the Anfrage answers with \
                    UTILMD 55023 (Bestätigung) or 55024 (Ablehnung); no answer Frist is \
                    catalogued for 55022."
                .to_owned();
        }
        "geli.stornierung.initiieren" => {
            return "Stornierung (UTILMD 44022) sent. The original recipient answers with UTILMD 44023 \
                    (Bestätigung) or 44024 (Ablehnung); no answer Frist is catalogued for \
                    44022."
                .to_owned();
        }
        "geli.datenabruf.anfragen" => {
            return "Datenabruf (ORDERS 17103) sent. The GNB answers with MSCONS 13007 or \
                    ORDRSP 19103; the answer window depends on the Zeitspanne and is registered \
                    with the process (GeLi Gas 3.0 Kap. 4.2)."
                .to_owned();
        }
        "gpke.sperrung.beantworten" | "geli.sperrung.beantworten" => {
            return "The order is answered with ORDRSP 19116 or 19117, as the code decides. A \
                    confirmed order still owes the act and its report."
                .to_owned();
        }
        "gpke.sperrung.ausfuehrung.melden" | "geli.sperrung.ausfuehrung.melden" => {
            return "The Auftragsstatus (IFTSTA 21039) goes to the LF, and after a success to the \
                    MSB as well."
                .to_owned();
        }
        "gpke.sperrung.stornierung.beantworten" | "geli.sperrung.stornierung.beantworten" => {
            return "The Stornierung is answered with ORDRSP 19128 or 19129, as the code decides. \
                    A 19128 withdraws the order."
                .to_owned();
        }
        "geli.sperrung.beauftragen" => (
            "Sperrauftrag sent to the GNB. After its answer the GNB executes within 6 \
             Werktage of the frühestmöglichen Sperrtermin (AWH Sperrprozesse Gas V1.0 \
             Kap. 3.2.2 Nr. 1) and reports via IFTSTA 21039.",
            &[17_115],
        ),
        "gpke.sperrung.beauftragen" => (
            "Sperrauftrag sent to the NB. After its answer the NB executes within the \
             window GPKE Teil 2 Kap. 3.5.1.2 Nr. 1 sets after the frühestmöglichen \
             Sperrtermin and reports via IFTSTA 21039.",
            &[17_115],
        ),
        "gpke.entsperrung.beauftragen" | "geli.entsperrung.beauftragen" => (
            "Entsperrauftrag sent to the NB, which reports the execution via IFTSTA 21039.",
            &[17_117],
        ),
        "gpke.sperrung.stornieren" | "geli.sperrung.stornieren" => (
            "Stornierung (ORDCHG 39000) sent. Only valid until the NB has executed.",
            &[39_000],
        ),
        "wim.geraetewechsel.beauftragen" => (
            "MSB-Wechsel order sent. The window is the PID's:",
            WIM_BEIDE,
        ),
        "wim.geraetewechsel.bestaetigen" | "wim.geraetewechsel.ablehnen" => (
            "MSB-Wechsel answer dispatched. The window is the inbound PID's, not the \
             command's:",
            WIM_BEIDE,
        ),
        "mabis.abrechnung.einleiten" | "mabis.abrechnung.daten-einreichen" => {
            return "A Prüfmitteilung has no Frist (BK6-24-174 Anlage 3 Kap. 9.8.2 Nr. 1 — the \
                    receiving party „kann\" answer). It is bounded by the clearing window of \
                    Kap. 3.10 Tabelle 2: 11.–30. WT for a BG-SZR, 13.–30. WT for a BK-SZR."
                .to_owned();
        }
        _ => {
            return "Engine accepted the command. Monitor the ERP webhook for status updates."
                .to_owned();
        }
    };
    format!("{lead}\n{}", render_fristen(pids))
}

pub(crate) fn command_refusal(error: crate::commands_api::DispatchError) -> CallToolResult {
    use crate::commands_api::{DispatchError, MarketSelection};
    match error {
        DispatchError::MarketReferenceMismatch {
            ambiguous,
            candidates,
        } => CallToolResult::structured_error(serde_json::json!(MarketSelection::new(
            ambiguous, candidates
        ))),
        DispatchError::OrderReferenceMismatch { open_orders } => CallToolResult::structured_error(
            serde_json::json!({"code":"order_reference_mismatch","open_orders":open_orders}),
        ),
        DispatchError::AmbiguousProcess {
            business_key,
            candidates,
        } => CallToolResult::structured_error(serde_json::json!({
            "code": "ambiguous_process",
            "business_key": business_key,
            "candidates": candidates,
        })),
        other => CallToolResult::error(vec![ContentBlock::text(dispatch_error_to_string(other))]),
    }
}

pub(crate) fn dispatch_error_to_string(e: crate::commands_api::DispatchError) -> String {
    use crate::commands_api::DispatchError;
    match e {
        DispatchError::MaloNotFound(id) => {
            format!(
                "malo_not_found: MaLo '{id}' is not in the cache. Seed it via PUT /admin/malo/{id}."
            )
        }
        DispatchError::InsufficientLeadTime {
            field,
            earliest_possible,
            source,
        } => {
            format!(
                "insufficient_lead_time: The earliest date for {field} is {earliest_possible} ({source})."
            )
        }
        DispatchError::NoticeWindowClosed { latest_send } => {
            format!("notice_window_closed: The last regular LF/NB sending day for this approved changeover was {latest_send}.")
        }
        DispatchError::SuspensionOutcome { code, detail } => format!("{code}: {detail}"),
        DispatchError::JointTrancheInformationUnresolved => format!("tranche_information_unresolved: {}", crate::commands_api::JOINT_TRANCHE_INFORMATION),
        DispatchError::ConfirmationReceiptPending => {
            "confirmation_receipt_pending: the originating confirmation awaits its positive AS4 receipt".into()
        }
        DispatchError::InvalidPayload(msg) => {
            format!("invalid_payload: {msg}")
        }
        DispatchError::MarketReferenceMismatch { ambiguous, candidates } => {
            serde_json::json!(crate::commands_api::MarketSelection::new(ambiguous,candidates)).to_string()
        }
        DispatchError::ProcessNotFound {
            business_key,
            workflow_name,
        } => {
            format!(
                "process_not_found: No active {workflow_name} process for '{business_key}'. \
                 Initiate via the corresponding anmelden command first."
            )
        }
        DispatchError::OrderReferenceMismatch { open_orders } => {
            format!("order_reference_mismatch: {}", serde_json::json!({"open_orders": open_orders}))
        }
        DispatchError::AmbiguousProcess {
            business_key,
            candidates,
        } => {
            format!(
                "ambiguous_process: {} open processes match '{business_key}'. Select one with process_id: {}",
                candidates.len(),
                serde_json::json!(candidates)
            )
        }
        DispatchError::DuplicateProcess {
            process_id,
            malo_id,
        } => {
            format!(
                "duplicate_process: An active process for MaLo '{malo_id}' (id: {process_id}) already exists."
            )
        }
        DispatchError::Engine(e) => {
            use mako_engine::error::WorkflowError as W;
            let code = match e.as_workflow_error() {
                Some(W::InvalidState { .. }) => "invalid_state",
                Some(W::CommandRejected { .. }) => "command_rejected",
                Some(W::ValidationFailed { .. }) => "invalid_payload",
                Some(W::NotImplemented { .. }) => "not_implemented",
                _ => "engine_error",
            };
            format!("{code}: {e}")
        }
        DispatchError::NotImplemented(cmd) => {
            format!("not_implemented: Command '{cmd}' is registered but not yet dispatchable.")
        }
        DispatchError::EdiUnzulaessig(msg) => format!("edi_unzulaessig: {msg}"),
        DispatchError::EsaStopPending => "esa_stop_pending: Retry the withdrawal for the outstanding orders.".into(),
        DispatchError::EsaConsentDenied(reason) => format!("esa_consent_denied: {reason}"),
        DispatchError::MarktdUnavailable(_) => "marktd_unavailable: marktd, which holds what \
             this command needs, did not answer — retry."
            .to_owned(),
        DispatchError::StammdatenUnvollstaendig { malo_id, fehlend } => format!(
            "stammdaten_unvollstaendig: marktd does not hold every Stammdatum the message for \
             MaLo '{malo_id}' carries — nothing is sent: {}",
            fehlend.join("; ")
        ),
        DispatchError::InvoicNichtDarstellbar { message, .. } => {
            format!("invoic_nicht_darstellbar: {message}")
        }
        DispatchError::DuplicateInvoice {
            process_id,
            invoice_ref,
        } => format!(
            "duplicate_invoice: Invoice '{invoice_ref}' was already issued by process {process_id}."
        ),
        DispatchError::Geprobt => {
            "rehearsed: the door stopped at its pre-send check and wrote nothing.".to_owned()
        }
    }
}

#[cfg(test)]
mod tool_inventory_tests {
    use super::MakodMcpHandler;

    /// Every MCP tool must evaluate a per-resource Cedar action, or be listed
    /// here with the reason it needs none.
    ///
    /// `UseMcp` authorizes the transport, not the data. Four tools once relied
    /// on it alone — `get_malo`, `list_partners`, `get_partner` and
    /// `list_dead_letters` — so a principal holding only `UseMcp` could read
    /// the MaLo cache, the whole partner directory and the § 147 AO
    /// dead-letter records that the equivalent REST routes refused it. The
    /// shipped least-privilege policy grants `mcp-agent` `AdminMaloRead` and
    /// withholds `AdminPartnerRead`, which is exactly the distinction the code
    /// was not making.
    #[test]
    fn every_tool_evaluates_a_cedar_action() {
        const SOURCE: &str = include_str!("mcp_server.rs");

        /// Tools that expose no tenant data and are therefore covered by the
        /// `UseMcp` transport grant alone.
        const TRANSPORT_ONLY: &[(&str, &str)] = &[
            (
                "list_commands",
                "static command catalogue for the configured Marktrollen",
            ),
            (
                "get_health",
                "daemon liveness; GET /health is public on every port",
            ),
            (
                "get_format_version_coverage",
                "the published BDEW release calendar",
            ),
            (
                "list_active_processes",
                "a bare count; names no process, MaLo or workflow",
            ),
            (
                "get_outbox_status",
                "aggregate queue depth and age; names no message",
            ),
        ];

        let exempt: std::collections::HashMap<&str, &str> =
            TRANSPORT_ONLY.iter().copied().collect();

        // Each tool body runs from its `async fn` to the next one; scan that
        // span for an authorization call.
        let bodies: Vec<(&str, &str)> = SOURCE
            .match_indices("    async fn ")
            .filter_map(|(start, _)| {
                let rest = &SOURCE[start + "    async fn ".len()..];
                let name = rest.split('(').next()?.trim();
                let end = rest.find("\n    /// ").unwrap_or(rest.len());
                Some((name, &rest[..end]))
            })
            .collect();

        let tools: std::collections::HashSet<String> = MakodMcpHandler::tool_router()
            .list_all()
            .into_iter()
            .map(|t| t.name.to_string())
            .collect();

        let mut ungated: Vec<&str> = Vec::new();
        for (name, body) in &bodies {
            if !tools.contains(*name) || exempt.contains_key(name) {
                continue;
            }
            let gated = body.contains("authorize_")
                || body.contains("require_malo_read")
                || body.contains("require_partner_read")
                || body.contains("require_einrichtung")
                || body.contains("require_format_impact")
                || body.contains("require_any_process_read");
            if !gated {
                ungated.push(name);
            }
        }
        assert!(
            ungated.is_empty(),
            "these MCP tools evaluate no per-resource Cedar action: {ungated:?}\n\
             Gate each on the action its REST twin enforces, or add it to \
             TRANSPORT_ONLY with the reason it exposes no tenant data."
        );

        // Keep the exemption list honest: an entry for a tool that no longer
        // exists hides a real gap behind a stale name.
        let stale: Vec<&str> = exempt
            .keys()
            .filter(|n| !tools.contains(**n))
            .copied()
            .collect();
        assert!(
            stale.is_empty(),
            "TRANSPORT_ONLY names unknown tools: {stale:?}"
        );
    }

    /// The published tool list is a documented contract, and the docs state a
    /// count. Pin both here: a tool added without updating
    /// `site/content/docs/services/makod.md` fails this test rather than
    /// shipping a page that undercounts what the server exposes.
    #[test]
    fn the_tool_inventory_matches_the_published_list() {
        let mut names: Vec<String> = MakodMcpHandler::tool_router()
            .list_all()
            .into_iter()
            .map(|t| t.name.to_string())
            .collect();
        names.sort();

        let mut expected = vec![
            "einrichtung_checkliste",
            "einrichtung_vorschlag",
            "get_format_impact",
            "get_format_version_coverage",
            "get_health",
            "get_malo",
            "get_outbox_status",
            "get_partner",
            "get_policy",
            "get_process",
            "get_process_history",
            "list_active_processes",
            "list_commands",
            "list_dead_letters",
            "list_overdue_deadlines",
            "list_partners",
            "rehearse_command",
            "submit_command",
        ];
        expected.sort_unstable();

        assert_eq!(
            names, expected,
            "MCP tool inventory changed — update the tool table and the count in \
             site/content/docs/services/makod.md to match"
        );
    }

    /// `get_process` declares what it returns, and what it returns is that
    /// shape: the schema's properties are exactly the keys of a serialized
    /// `ProcessesView`, so the Desk's generated type and the wire cannot differ.
    #[test]
    fn get_process_declares_its_output_schema() {
        let tool = MakodMcpHandler::tool_router()
            .list_all()
            .into_iter()
            .find(|t| t.name == "get_process")
            .expect("get_process is served");
        let schema = tool.output_schema.expect("get_process has an outputSchema");
        let mut declared: Vec<&String> = schema["properties"]
            .as_object()
            .expect("an object schema")
            .keys()
            .collect();
        declared.sort();

        let sample = serde_json::to_value(super::ProcessesView {
            business_key: "51238696012".into(),
            processes: vec![],
        })
        .expect("serializes");
        let mut sent: Vec<&String> = sample.as_object().expect("object").keys().collect();
        sent.sort();
        assert_eq!(declared, sent);
    }

    /// A process spawned by an inbound message is indexed under its MaLo in
    /// the correlation index and has no registry entry; `get_process` must
    /// find it there. Reading the registry alone answered `process_not_found`
    /// for every process ingest started.
    #[tokio::test]
    async fn a_process_is_found_by_the_business_key_it_was_indexed_under() {
        use mako_engine::ids::{ProcessId, ProcessIdentity, TenantId};
        use mako_engine::registry::{ProcessRegistry as _, RegistryKey};
        use mako_engine::version::WorkflowId;

        let store = mako_engine::store_slatedb::SlateDbStore::open_in_memory()
            .await
            .expect("store");
        let registry = store.as_process_registry();
        let tenant = TenantId::from_tenant("9900357000004");
        let process_id = ProcessId::new();
        let identity = ProcessIdentity::new(
            process_id,
            tenant,
            WorkflowId::new("gpke-supplier-change", "FV2026-04-01"),
        );
        registry
            .register_correlated(tenant, "51238696012", process_id, identity.clone())
            .await
            .expect("index");

        let by_malo = super::processes_named(
            &registry,
            tenant,
            &RegistryKey::parse("51238696012").expect("key"),
        )
        .await
        .expect("lookup");
        assert_eq!(by_malo, vec![identity]);

        let unknown = super::processes_named(
            &registry,
            tenant,
            &RegistryKey::parse("51238696782").expect("key"),
        )
        .await
        .expect("lookup");
        assert!(unknown.is_empty());
    }

    /// A lookup by MaLo lists both sides of an EoG on a deployment that is NB
    /// and LF at once: the E/G's process under the bare MaLo and the
    /// Netzbetreiber's own under its initiator key — `eog_nb_anfrage_key` for
    /// Strom, `gnb_anfrage_key` for Gas. Reading the bare MaLo alone hides the
    /// process the operator started.
    #[tokio::test]
    async fn a_lookup_by_malo_lists_the_netzbetreibers_own_process_too() {
        use mako_engine::ids::{ProcessId, ProcessIdentity, TenantId};
        use mako_engine::registry::{ProcessRegistry as _, RegistryKey};
        use mako_engine::version::WorkflowId;

        let store = mako_engine::store_slatedb::SlateDbStore::open_in_memory()
            .await
            .expect("store");
        let registry = store.as_process_registry();
        let tenant = TenantId::from_tenant("9900357000004");
        let malo = "51238696012";
        let mut expected = Vec::new();
        for (key, workflow) in [
            (malo.to_owned(), "gpke-eog"),
            (mako_gpke::eog_nb_anfrage_key(malo), "gpke-eog"),
            (malo.to_owned(), "geli-gas-supplier-change"),
            (
                mako_geli_gas::gnb_anfrage_key(malo),
                "geli-gas-supplier-change",
            ),
        ] {
            let process_id = ProcessId::new();
            let identity = ProcessIdentity::new(
                process_id,
                tenant,
                WorkflowId::new(workflow, "FV2026-04-01"),
            );
            registry
                .register_correlated(tenant, &key, process_id, identity.clone())
                .await
                .expect("index");
            expected.push(identity);
        }

        let mut found =
            super::processes_named(&registry, tenant, &RegistryKey::parse(malo).expect("key"))
                .await
                .expect("lookup");
        let id = |i: &ProcessIdentity| i.process_id.to_string();
        found.sort_by_key(id);
        expected.sort_by_key(id);
        assert_eq!(found, expected);
    }

    /// The history of a process stored in makod's own store marks the
    /// market messages its workflow stated — a GPKE Anmeldung in, the answer
    /// out — and leaves a state change unmarked.
    #[tokio::test]
    async fn a_process_history_marks_the_messages_its_workflow_stated() {
        use mako_engine::event_store::{
            AppendBatch, AtomicAppend as _, EventStore as _, ExpectedVersion,
        };
        use mako_engine::ids::{ProcessId, StreamId, TenantId};
        use mako_engine::types::{MaLo, MarktpartnerCode, MessageRef, Pruefidentifikator};
        use mako_engine::version::WorkflowId;
        use mako_engine::workflow::CommandContext;
        use mako_gpke::wechselprozesse::SupplierChangeEvent;

        let store = mako_engine::store_slatedb::SlateDbStore::open_in_memory()
            .await
            .expect("store");
        let tenant = TenantId::from_tenant("9900357000004");
        let process = ProcessId::new();
        let ctx = CommandContext::new(
            tenant,
            process,
            WorkflowId::new("gpke-supplier-change", "FV2026-04-01"),
        );
        let initiated = SupplierChangeEvent::Initiated {
            location_id: MaLo::new("51238696012"),
            new_supplier: MarktpartnerCode::new("9900000000001"),
            grid_operator: MarktpartnerCode::new("9900357000004"),
            document_date: "20261104".to_owned(),
            fixed_term: None,
            process_date: "20261201".to_owned(),
            transaktionsgrund: None,
            transaktionsgrund_ergaenzung: None,
            tranchengroesse_prozent: None,
            message_ref: MessageRef::new("UTILMD-1"),
            vorgangsnummer: String::new(),
            produktpaket_id: None,
            pruefidentifikator: Pruefidentifikator::const_new(55_001),
        };
        let answered = SupplierChangeEvent::AntwortGesendet {
            displacements: None,
            tranche: None,
            confirmation_digest: None,
            lfa_lieferende: None,
            response_pid: Some(Pruefidentifikator::const_new(55_002)),
            accepted: true,
            reason: None,
        };
        let stream = StreamId::for_process(tenant, &process);
        let mut events = [
            ctx.new_event(&initiated, mako_engine::envelope::Akteur::System)
                .expect("event"),
            ctx.new_event(&answered, mako_engine::envelope::Akteur::System)
                .expect("event"),
            ctx.new_event(
                &SupplierChangeEvent::Activated,
                mako_engine::envelope::Akteur::System,
            )
            .expect("event"),
        ];
        let received = time::macros::datetime!(2026-03-29 21:40 UTC);
        let id = mako_engine::ids::DeadlineId::new();
        let registration = mako_engine::envelope::DeadlineRecord {
            id,
            label: mako_fristen::APERAK_STROM_WINDOW_LABEL.into(),
            due_at: mako_fristen::aperak_strom_due_at(received),
            fired: false,
        };
        events[0].deadlines.push(registration);
        events[0].received_at = Some(received);
        events[0].receipt_key = Some("rest:history:0".into());
        store
            .append(AppendBatch::new(&stream, ExpectedVersion::Any, &events))
            .await
            .expect("append");

        let h = super::history(
            &process.to_string(),
            &store.load(&stream).await.expect("load"),
        );
        assert_eq!(h.workflow_name, "gpke-supplier-change");
        assert_eq!(h.format_version.as_deref(), Some("FV2026-04-01"));
        assert_eq!(
            h.eintraege[0].receipt_key.as_deref(),
            Some("rest:history:0")
        );
        assert_eq!(
            h.eintraege[0].received_at.as_deref(),
            Some("2026-03-29T21:40:00Z")
        );
        let [window] = h.eintraege[0].deadlines.as_slice() else {
            panic!("one delivery window")
        };
        assert_eq!(window.id, id.to_string());
        assert_eq!(window.due_at, "2026-03-29T22:25:00Z");
        assert!(!window.fired);
        assert_ne!(h.eintraege[0].received_at, h.eintraege[0].recorded_at);
        assert!(h.eintraege[1].receipt_key.is_none());
        let view = serde_json::to_value(&h).unwrap();
        assert!(view["eintraege"][0].get("payload").is_none());
        let marks: Vec<(Option<&str>, Option<u32>)> = h
            .eintraege
            .iter()
            .map(|e| (e.richtung.as_deref(), e.pid))
            .collect();
        assert_eq!(
            marks,
            vec![
                (Some("eingang"), Some(55_001)),
                (Some("ausgang"), Some(55_002)),
                (None, None)
            ]
        );
        assert_eq!(h.eintraege[0].message_ref.as_deref(), Some("UTILMD-1"));
    }

    /// An answer's entry names its code, the list that defines it and the
    /// BDEW's wording from that list — resolved through an `S_` Codeliste as
    /// well as an `E_` tree — and carries no wording for a code the list does
    /// not publish.
    #[test]
    fn an_answer_entry_reads_its_code_in_the_list_that_defines_it() {
        use mako_engine::envelope::{Antwortcode, EventEnvelope, NewEvent};
        use mako_engine::ids::{ConversationId, CorrelationId, ProcessId, StreamId, TenantId};
        use mako_engine::version::WorkflowId;

        let tenant = TenantId::new();
        let process = ProcessId::new();
        let (ebd, _, ablehnung) = mako_pruefung::codes::WIRE_CODELISTEN[0];
        let wim =
            mako_pruefung::codes::codes_im_cluster(ebd, mako_pruefung::codes::Cluster::Ablehnung)
                .next()
                .expect("the tree publishes an Ablehnung");
        let envelope = |antwort: Antwortcode| {
            EventEnvelope::from_new(
                NewEvent::new(
                    CorrelationId::new(),
                    None,
                    ConversationId::new(),
                    process,
                    tenant,
                    WorkflowId::new("gpke-lf-anmeldung", "FV2026-04-01"),
                    "LfAnmeldungAntwortReceived",
                    1,
                    serde_json::Value::Null,
                    mako_engine::envelope::Akteur::System,
                )
                .with_antwort(antwort),
                StreamId::for_process(tenant, &process),
                1,
                time::OffsetDateTime::UNIX_EPOCH,
            )
        };
        let h = super::history(
            &process.to_string(),
            &[
                envelope(Antwortcode::new("A02", Some("E_0622"))),
                envelope(Antwortcode::new(wim.code, Some(ablehnung))),
                envelope(Antwortcode::new("Z99", Some("E_0622"))),
            ],
        );
        let a02 = &h.eintraege[0];
        assert_eq!(
            (a02.antwortcode.as_deref(), a02.codeliste.as_deref()),
            (Some("A02"), Some("E_0622"))
        );
        assert_eq!(
            a02.bedeutung.as_deref(),
            mako_pruefung::codes::lookup("E_0622", "A02").map(|c| c.bedeutung)
        );
        assert!(a02.bedeutung.is_some(), "E_0622 publishes A02");
        assert_eq!(h.eintraege[1].bedeutung.as_deref(), Some(wim.bedeutung));
        assert_eq!(h.eintraege[2].antwortcode.as_deref(), Some("Z99"));
        assert_eq!(
            h.eintraege[2].bedeutung, None,
            "never another tree's wording"
        );
    }

    /// The wMSB command names the announcement by BGM and CNI; its UNH
    /// reference identifies the envelope and cannot substitute for either.
    #[test]
    fn control_admission_correlates_limit_and_release_at_the_receiver_clock() {
        use mako_engine::envelope::{Akteur, EventEnvelope, NewEvent};
        use mako_engine::ids::{ConversationId, CorrelationId, ProcessId, StreamId, TenantId};
        use mako_engine::version::WorkflowId;
        use mako_wim::steuerungsauftrag::WORKFLOW_NAME;
        use serde_json::json;
        let tenant = TenantId::new();
        let process = ProcessId::new();
        let reference = uuid::Uuid::new_v4();
        let resource = "C1137355923";
        let mut data = json!({
            "tx_id":reference, "sender_mp_id":"9900000000003",
            "location_id":{"type":"sr","id":resource},
            "execution_time_from":"2026-12-11T09:00:00Z", "max_power_kw":"7.560",
        });
        let admission = |kind: &str, data: &serde_json::Value| {
            let event = EventEnvelope::from_new(
                NewEvent::new(
                    CorrelationId::new(),
                    None,
                    ConversationId::new(),
                    process,
                    tenant,
                    WorkflowId::new(WORKFLOW_NAME, "FV2026-10-01"),
                    kind,
                    1,
                    json!({"type":kind,"data":data}),
                    Akteur::System,
                ),
                StreamId::for_process(tenant, &process),
                1,
                time::OffsetDateTime::UNIX_EPOCH,
            );
            serde_json::to_value(super::ControlAdmission::from_event(&event)).unwrap()
        };
        let mut expected = json!({"version":1,"order_reference":reference,"resource":resource,
            "operation":{"kind":"limit","watts":7560},"received_at":"1970-01-01T00:00:00Z"});
        assert_eq!(admission("KonfigurationReceived", &data), expected);
        data.as_object_mut().unwrap().remove("max_power_kw");
        expected["operation"] = json!({"kind":"release"});
        assert_eq!(admission("InitialZustandReceived", &data), expected);
        assert!(admission("EndantwortPositiv", &json!({"reference_id":reference})).is_null());
    }

    #[test]
    fn the_ersteinbau_history_carries_the_addressed_document_and_vorgang() {
        use mako_engine::envelope::{Akteur, EventEnvelope, NewEvent};
        use mako_engine::ids::{ConversationId, CorrelationId, ProcessId, StreamId, TenantId};
        use mako_engine::types::{MarktpartnerCode, MeLo, MessageRef};
        use mako_engine::version::WorkflowId;
        use mako_engine::workflow::EventPayload as _;
        use mako_wim::ersteinbau::{ErsteinbauEvent, WORKFLOW_NAME};
        let tenant = TenantId::new();
        let process = ProcessId::new();
        let announcement = ErsteinbauEvent::VorabinformationEmpfangen {
            melo_id: MeLo::new("DE0000000001234567890000000000001"),
            gmsb: MarktpartnerCode::new("9900000000003"),
            wmsb: MarktpartnerCode::new("9900000000001"),
            umstellungszeitpunkt: time::macros::date!(2026 - 12 - 01),
            message_ref: MessageRef::new("UNH-456"),
            referenz: mako_wim::geraetewechsel::IftstaReferenz {
                dokumentennummer: "BGM-123".into(),
                vorgangsnummer: "CNI-789".into(),
            },
        };
        let entry = EventEnvelope::from_new(
            NewEvent::new(
                CorrelationId::new(),
                None,
                ConversationId::new(),
                process,
                tenant,
                WorkflowId::new(WORKFLOW_NAME, "FV2026-04-01"),
                announcement.event_type(),
                1,
                serde_json::to_value(&announcement).unwrap(),
                Akteur::System,
            )
            .with_verlauf(announcement.verlauf().unwrap()),
            StreamId::for_process(tenant, &process),
            1,
            time::OffsetDateTime::UNIX_EPOCH,
        );
        let view = super::history(&process.to_string(), &[entry]);
        let row = &view.eintraege[0];
        assert_eq!(row.message_ref.as_deref(), Some("UNH-456"));
        let identity = row.vorabinformation.as_ref().unwrap();
        assert_eq!(identity.market_reference.document, "BGM-123");
        assert_eq!(
            identity.market_reference.transaction.as_deref(),
            Some("CNI-789")
        );
        assert_eq!(identity.market_reference.sender.id, "9900000000003");
        assert_eq!(identity.market_reference.receiver.id, "9900000000001");
        assert_eq!(identity.melo_id, "DE0000000001234567890000000000001");
    }

    #[test]
    fn blocking_order_history_separates_the_address_from_the_delivery() {
        use mako_engine::envelope::{Akteur, EventEnvelope, NewEvent};
        use mako_engine::ids::{ConversationId, CorrelationId, ProcessId, StreamId, TenantId};
        use mako_engine::types::{MaLo, MarktpartnerCode, MessageRef, Pruefidentifikator};
        use mako_engine::version::WorkflowId;
        use mako_engine::workflow::EventPayload as _;
        use mako_gpke::sperrung_msb::{AnfrageSperrung, SperrungMsbEvent, WORKFLOW_NAME};
        let tenant = TenantId::new();
        let process = ProcessId::new();
        let receipt = SperrungMsbEvent::AnfrageEingegangen {
            pid: Pruefidentifikator::new(17116).unwrap(),
            anfrage: AnfrageSperrung {
                content_digest: "digest".into(),
                netzbetreiber: MarktpartnerCode::new("9900357000004"),
                msb: MarktpartnerCode::new("9900357000028"),
                malo: MaLo::new("51238696012"),
                dokumentennummer: "BG-123".into(),
                message_ref: MessageRef::new("UNH-456"),
            },
        };
        let row = EventEnvelope::from_new(
            NewEvent::new(
                CorrelationId::new(),
                None,
                ConversationId::new(),
                process,
                tenant,
                WorkflowId::new(WORKFLOW_NAME, "FV2026-10-01"),
                receipt.event_type(),
                1,
                serde_json::to_value(&receipt).unwrap(),
                Akteur::System,
            )
            .with_verlauf(receipt.verlauf().unwrap()),
            StreamId::for_process(tenant, &process),
            1,
            time::OffsetDateTime::UNIX_EPOCH,
        );
        let view = super::history(&process.to_string(), &[row]);
        let entry = &view.eintraege[0];
        let reference = entry.market_reference.as_ref().unwrap();
        assert_eq!(entry.message_ref.as_deref(), Some("UNH-456"));
        assert_eq!(reference.document, "BG-123");
        assert_eq!(reference.transaction, None);
        assert!(reference.is_valid());
    }

    #[test]
    fn history_keeps_each_displaced_supplier_with_its_own_origin() {
        use mako_engine::{
            envelope::{Akteur, EventEnvelope},
            ids::{ProcessId, StreamId, TenantId},
            lf_vorgang::DisplacedSupplier,
            types::{MaLo, MarktpartnerCode},
            version::WorkflowId,
            workflow::CommandContext,
        };
        use mako_gpke::wechselprozesse::{SupplierChangeEvent, WORKFLOW_NAME};
        let tenant = TenantId::new();
        let process = ProcessId::new();
        let original = ProcessId::new();
        let ctx = CommandContext::new(
            tenant,
            process,
            WorkflowId::new(WORKFLOW_NAME, "FV2026-10-01"),
        );
        let events = [Some(original), None].map(|original_application| {
            let event = SupplierChangeEvent::AufhebungGesendet(DisplacedSupplier {
                supplier: MarktpartnerCode::new("9900001000002"),
                location: MaLo::new("51238696012"),
                tranche: false,
                start: "2026-12-01".into(),
                original_application,
            });
            EventEnvelope::from_new(
                ctx.new_event(&event, Akteur::System).unwrap(),
                StreamId::for_process(tenant, &process),
                1,
                time::OffsetDateTime::UNIX_EPOCH,
            )
        });
        let view = super::history(&process.to_string(), &events);
        let entries = serde_json::to_value(view.eintraege).unwrap();
        let first = &entries[0]["displaced_assignment"];
        assert_eq!(first["original_application"], serde_json::json!(original));
        let second = &entries[1]["displaced_assignment"];
        assert_eq!(second["supplier"], "9900001000002");
        assert!(second.get("original_application").is_none());
    }

    #[test]
    fn gas_notice_history_shows_the_addressed_assignment_even_when_the_origin_is_unknown() {
        use mako_engine::{
            envelope::{Akteur, EventEnvelope},
            ids::{ProcessId, StreamId, TenantId},
            version::WorkflowId,
            workflow::CommandContext,
        };
        let tenant = TenantId::new();
        let process = ProcessId::new();
        let origin = ProcessId::new();
        let ctx = CommandContext::new(
            tenant,
            process,
            WorkflowId::new(mako_geli_gas::WORKFLOW_NAME, "FV2026-10-01"),
        );
        for original_application in [Some(origin), None] {
            let notice = mako_geli_gas::GasSupplierChangeEvent::MeldungGesendet {
                pid: 44_038,
                original_application,
                payload: serde_json::json!({"receiver":"9870012345678","malo":"51238696012","process_date":"2026-12-01"}),
            };
            let event = EventEnvelope::from_new(
                ctx.new_event(&notice, Akteur::System).unwrap(),
                StreamId::for_process(tenant, &process),
                1,
                time::OffsetDateTime::UNIX_EPOCH,
            );
            let view = super::history(&process.to_string(), &[event]);
            let entry = serde_json::to_value(&view.eintraege[0].displaced_assignment).unwrap();
            assert_eq!(entry["supplier"], "9870012345678");
            assert_eq!(entry["location"], "51238696012");
            assert_eq!(entry["start"], "2026-12-01");
            assert_eq!(
                entry["original_application"],
                serde_json::json!(original_application)
            );
        }
    }

    #[test]
    fn gas_assignment_end_requires_the_addressed_notice_receipt() {
        use crate::as4_evidence::{DeliveryKind, DeliveryLeg};
        use mako_engine::envelope::{Akteur, EventEnvelope};
        use mako_engine::ids::{EventId, OutboxMessageId, ProcessId, StreamId, TenantId};
        use mako_engine::version::WorkflowId;
        use mako_engine::workflow::CommandContext;
        let tenant = TenantId::new();
        let process = ProcessId::new();
        let ctx = CommandContext::new(
            tenant,
            process,
            WorkflowId::new(mako_geli_gas::WORKFLOW_NAME, "FV2026-10-01"),
        );
        let event = mako_geli_gas::GasSupplierChangeEvent::MeldungGesendet {
            pid: 44_037,
            original_application: None,
            payload: serde_json::json!({"receiver":"9870012345678","process_date":"2026-12-01"}),
        };
        let row = EventEnvelope::from_new(
            ctx.new_event(&event, Akteur::System).unwrap(),
            StreamId::for_process(tenant, &process),
            1,
            time::OffsetDateTime::UNIX_EPOCH,
        );
        let pending = super::GasAssignmentEnd::from_event(&row, None).unwrap();
        assert_eq!(pending.effective_end, "2026-12-01");
        assert!(pending.delivery.is_none());
        let leg = DeliveryLeg {
            kind: DeliveryKind::Local,
            pid: 44_037,
            recipient: pending.recipient,
            outbox_id: OutboxMessageId::new(),
            cause_event_id: row.event_id,
            message_id: "UNH-1".into(),
            receipt_id: None,
            received_at: row.timestamp,
        };
        assert_eq!(
            super::GasAssignmentEnd::from_event(&row, Some(leg.clone()))
                .unwrap()
                .delivery,
            Some(leg.clone())
        );
        for wrong in [
            DeliveryLeg {
                cause_event_id: EventId::new(),
                ..leg.clone()
            },
            DeliveryLeg {
                recipient: "9807317000007".into(),
                ..leg.clone()
            },
            DeliveryLeg { pid: 44_002, ..leg },
        ] {
            assert!(super::GasAssignmentEnd::from_event(&row, Some(wrong)).is_err());
        }
    }

    /// Each entry names its actor's class — the Verlauf labels who acted —
    /// and never the principal behind it.
    #[test]
    fn a_history_entry_names_its_actors_class_and_no_principal() {
        use mako_engine::envelope::{Akteur, EventEnvelope, NewEvent, Vorschlag};
        use mako_engine::ids::{ConversationId, CorrelationId, ProcessId, StreamId, TenantId};
        use mako_engine::version::WorkflowId;

        let tenant = TenantId::new();
        let process = ProcessId::new();
        let envelope = |akteur: Akteur| {
            EventEnvelope::from_new(
                NewEvent::new(
                    CorrelationId::new(),
                    None,
                    ConversationId::new(),
                    process,
                    tenant,
                    WorkflowId::new("gpke-supplier-change", "FV2026-04-01"),
                    "AntwortGesendet",
                    1,
                    serde_json::Value::Null,
                    akteur,
                ),
                StreamId::for_process(tenant, &process),
                1,
                time::OffsetDateTime::UNIX_EPOCH,
            )
        };
        let h = super::history(
            &process.to_string(),
            &[
                envelope(Akteur::System),
                envelope(Akteur::Person {
                    principal: "erika.mustermann".into(),
                }),
                envelope(Akteur::Freigabe {
                    principal: "erika.mustermann".into(),
                    vorschlag: Vorschlag::Regel {
                        name: "nb-module".into(),
                    },
                    unveraendert: false,
                    dienst: "processd".into(),
                }),
            ],
        );
        let klassen: Vec<&str> = h.eintraege.iter().map(|e| e.akteur.as_str()).collect();
        assert_eq!(klassen, ["system", "person", "freigabe-geaendert"]);
        let wire = serde_json::to_string(&h).expect("json");
        assert!(!wire.contains("erika"), "{wire}");
    }

    /// A deadline's kind comes from the labels `mako_fristen` owns, never from
    /// a workflow's name for its own Frist.
    #[test]
    fn a_deadline_is_a_delivery_window_only_where_mako_fristen_says_so() {
        assert_eq!(
            super::deadline_art(mako_fristen::APERAK_STROM_WINDOW_LABEL),
            "aperak"
        );
        assert_eq!(
            super::deadline_art(mako_fristen::APERAK_GAS_INITIALPROZESS_LABEL),
            "aperak"
        );
        assert_eq!(
            super::deadline_art(mako_fristen::CONTRL_FRIST_LABEL),
            "contrl"
        );
        assert_eq!(super::deadline_art("gpke-antwortfrist"), "prozess");
        assert_eq!(
            super::deadline_art("esa-wertebestellung-bindungsfrist"),
            "prozess"
        );
    }

    /// The served tool contract is the committed `mcp.snapshot.json`
    /// (`BLESS_MCP_SNAPSHOT=1` rewrites it).
    #[test]
    fn the_tool_contract_matches_the_snapshot() {
        let tools: Vec<serde_json::Value> = MakodMcpHandler::tool_router()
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

    /// The tool answers the RFC 3339 instant the engine stores, and nothing
    /// for a string that is no RFC 3339 instant.
    #[test]
    fn a_dead_letter_instant_is_rfc3339() {
        assert_eq!(
            super::rfc3339("2026-11-07T09:15:30.25Z".to_owned()).as_deref(),
            Some("2026-11-07T09:15:30.25Z")
        );
        assert_eq!(
            super::rfc3339("2026-11-07 9:15:30.25 +00:00:00".to_owned()),
            None
        );
        assert_eq!(super::rfc3339("gestern".to_owned()), None);
    }
}

#[cfg(test)]
mod prompt_payload_tests {
    /// The `mako_markt::commands` constants a prompt may name whose body is
    /// typed, with the check that body runs: deserialize the prompt's
    /// `payload: ` line (refusing an unknown key) and return its `maengel()`.
    type Pruefung = fn(&str) -> Result<Vec<String>, String>;
    const TYPED: &[(&str, Pruefung)] = &[
        (mako_markt::commands::GPKE_LIEFERBEGINN_ANMELDEN, |line| {
            serde_json::from_str::<mako_markt::commands::GpkeLieferbeginnAnmelden>(line)
                .map(|b| b.maengel())
                .map_err(|e| e.to_string())
        }),
        (mako_markt::commands::GELI_LIEFERBEGINN_ANMELDEN, |line| {
            serde_json::from_str::<mako_markt::commands::GeliLieferbeginnAnmelden>(line)
                .map(|b| b.maengel())
                .map_err(|e| e.to_string())
        }),
    ];

    /// Each prompt text that submits a typed command, by the command.
    fn prompt_texts() -> Vec<(&'static str, String)> {
        vec![
            (
                mako_markt::commands::GPKE_LIEFERBEGINN_ANMELDEN,
                super::gpke_lieferbeginn_text("51238696012", "2026-10-01"),
            ),
            (
                mako_markt::commands::GELI_LIEFERBEGINN_ANMELDEN,
                super::geli_lieferbeginn_text("51238696012", "20261201"),
            ),
        ]
    }

    /// The body a prompt tells the model to submit is the command's typed
    /// body: read back from the prompt's own text, it deserializes — unknown
    /// keys refused — and states every Muss fact, so a prompt naming a
    /// renamed field or leaving one out fails here rather than as a `422` on
    /// the model's first submit.
    #[test]
    fn every_prompt_submits_its_commands_typed_body() {
        for (command, text) in prompt_texts() {
            let (_, pruefen) = TYPED
                .iter()
                .find(|(c, _)| *c == command)
                .unwrap_or_else(|| panic!("{command} has no typed body listed"));
            let line = text
                .lines()
                .find_map(|l| l.trim_start().strip_prefix("payload: "))
                .unwrap_or_else(|| panic!("{command}: the prompt states no payload line"));
            let maengel = pruefen(line).unwrap_or_else(|e| panic!("{command}: {e}: {line}"));
            assert!(maengel.is_empty(), "{command}: {maengel:?}");
        }
    }

    /// No prompt names a typed command without being read back above: every
    /// typed command spelled inside the `#[prompt_router]` impl has its text in
    /// [`prompt_texts`]. A new prompt for one fails here until it is.
    #[test]
    fn no_prompt_names_a_typed_command_unchecked() {
        let src = include_str!("mcp_server.rs");
        let start = src.find("#[prompt_router]").expect("the prompt router");
        let end = start + src[start..].find("\n}\n").expect("its impl closes");
        // The text functions sit outside the router; what it spells inline is
        // what nothing reads back.
        let router = &src[start..end];
        let checked: Vec<&str> = prompt_texts().iter().map(|(c, _)| *c).collect();
        for (command, _) in TYPED {
            if router.contains(&format!("\\\"{command}\\\"")) {
                assert!(
                    checked.contains(command),
                    "a prompt spells {command} inline — build its text in a function \
                     and add it to prompt_texts()"
                );
            }
        }
        // The text functions themselves name their command.
        for (command, text) in prompt_texts() {
            assert!(text.contains(command), "{command}");
        }
    }
}

#[cfg(test)]
mod next_steps_tests {
    use super::{next_steps_hint, render_frist};
    use mako_fristen::antwort::antwort_obligation;

    /// The PIDs whose answer each command waits for.
    const COVERED: &[(&str, &[u32])] = &[
        ("gpke.lieferbeginn.anmelden", &[55_001]),
        ("gpke.lieferende.anmelden", &[55_004]),
        ("gpke.kuendigung.anmelden", &[55_016]),
        ("geli.lieferbeginn.anmelden", &[44_001]),
        ("geli.lieferende.anmelden", &[44_004]),
        ("gpke.sperrung.beauftragen", &[17_115]),
        ("gpke.entsperrung.beauftragen", &[17_117]),
        ("gpke.sperrung.stornieren", &[39_000]),
        (
            "wim.geraetewechsel.beauftragen",
            &[
                55_039, 55_042, 55_051, 55_168, 44_039, 44_042, 44_051, 44_168,
            ],
        ),
        (
            "wim.geraetewechsel.bestaetigen",
            &[
                55_039, 55_042, 55_051, 55_168, 44_039, 44_042, 44_051, 44_168,
            ],
        ),
        (
            "wim.geraetewechsel.ablehnen",
            &[
                55_039, 55_042, 55_051, 55_168, 44_039, 44_042, 44_051, 44_168,
            ],
        ),
    ];

    /// Every Frist a hint states is the catalogue's, rendered.
    #[test]
    fn every_hint_states_the_catalogued_frist_of_each_pid_it_covers() {
        for (command, pids) in COVERED {
            let hint = next_steps_hint(command);
            for pid in *pids {
                let o = antwort_obligation(*pid)
                    .unwrap_or_else(|| panic!("{pid} has a catalogued obligation"));
                assert!(
                    hint.contains(&render_frist(o)),
                    "{command}: the hint must state {pid}'s Frist as the catalogue does\n{hint}"
                );
            }
        }
    }

    /// A command whose PID the catalogue knows no Frist for states none.
    #[test]
    fn an_uncatalogued_pid_gets_no_frist() {
        for (command, pid) in [
            ("geli.stornierung.initiieren", 44_022),
            ("gpke.stornierung.initiieren", 55_022),
            ("geli.datenabruf.anfragen", 17_103),
        ] {
            assert!(antwort_obligation(pid).is_none(), "{pid}");
            let hint = next_steps_hint(command);
            assert!(!hint.contains("Werktag"), "{command}: {hint}");
            assert!(
                !hint.contains("APERAK"),
                "{command}: the answers are UTILMD/ORDRSP: {hint}"
            );
        }
    }
}
