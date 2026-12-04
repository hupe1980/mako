//! `processd` configuration.
//!
//! Loaded by [`mako_service::load_config`]: `processd.toml` first (path from
//! `PROCESSD_CONFIG`, default `./processd.toml`), then `PROCESSD_*` environment
//! variables with `__` as the section separator, then any `*_FILE` variable read
//! from a file. The file is optional — a container can be configured entirely
//! from the environment:
//!
//! ```text
//! PROCESSD_DATABASE__URL=postgres://processd:secret@postgres/processd
//! PROCESSD_IDENTITY__TENANT=stadtwerke-musterstadt
//! PROCESSD_MAKOD__API_KEY_FILE=/run/secrets/makod-api-key
//! ```
//!
//! Individual values may additionally use the `"env:VAR_NAME"` indirection;
//! [`resolve_env`] / [`resolve_env_secret`] resolve those, and every secret
//! field is resolved in `main` before use.
//!
//! # Minimal `processd.toml`
//!
//! ```toml
//! [http]
//! addr = "0.0.0.0:8580"
//!
//! [database]
//! url = "env:DATABASE_URL"
//!
//! [identity]
//! tenant                 = "stadtwerke-musterstadt"
//! nb_mp_ids              = ["9900357000004", "9800357000004"]  # one per Sparte
//! lf_mp_ids              = ["9900357000028", "9800357000028"]
//! msb_mp_ids             = ["9900357000035", "9800357000035"]
//! verbundene_lieferanten = ["9912345000005"]
//!
//! [makod]
//! url     = "http://makod:8080"
//! api_key = "env:MAKOD_API_KEY"
//!
//! [marktd]
//! url     = "http://marktd:8180"
//! api_key = "env:MARKTD_API_KEY"
//!
//! [webhook]
//! inbound_secret = "env:INBOUND_WEBHOOK_SECRET"
//!
//! [nb]
//! auto_accept = false   # true: dispatch bestaetigen automatically on Accept
//!
//! [lf]
//! auto_respond = true
//!
//! [msb]
//! auto_accept       = false   # true: dispatch the MSB-Wechsel Bestätigung
//! auto_preisanfrage = true    # false: the REQOTE goes to the approval queue
//!
//! # [oidc]                # omit to disable auth (dev mode only)
//! # issuer   = "https://login.microsoftonline.com/{tenant-id}/v2.0"
//! # audience = "api://mako-processd"
//! ```

use serde::Deserialize;

// ── Top-level ─────────────────────────────────────────────────────────────────

/// Full `processd.toml` configuration.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Isolated local review installation. Starts only the review router.
    #[serde(default)]
    pub shadow_review: Option<crate::shadow::Settings>,
    pub http: HttpConfig,
    pub database: DatabaseConfig,
    pub identity: IdentityConfig,
    pub makod: Option<MakodConfig>,
    pub marktd: Option<MarktdConfig>,
    /// `vertragd`, when this deployment runs the contract layer.
    ///
    /// Optional because a pure NB deployment has no contracts of its own. Both
    /// the LF and the MSB module read it — the split is by *kind of fact*, not
    /// by role: supply and market state come from `marktd`, contract state from
    /// `vertragd`.
    #[serde(default)]
    pub vertragd: Option<VertragdConfig>,
    #[serde(default)]
    pub webhook: WebhookConfig,
    #[serde(default)]
    pub nb: NbConfig,
    #[serde(default)]
    pub lf: LfConfig,
    #[serde(default)]
    pub msb: MsbConfig,

    /// `[esa]` — the answers an MSB owes an Energieserviceanbieter.
    #[serde(default)]
    pub esa: EsaConfig,
    #[serde(default)]
    pub eog: EogConfig,
    /// `[obs]` — the process read model's `de.mako.obs.*` producers.
    #[serde(default)]
    pub obs: ObsConfig,
    /// `[sperr]` — the Sperr-/Entsperrauftrag queue's ERP notices (NB role).
    #[serde(default)]
    pub sperr: SperrConfig,
    /// `[subscriptions]` — the webhook endpoints every plain CloudEvent on
    /// `event_outbox` fans out to, registered at `/api/v1/webhooks/endpoints`;
    /// `[sperr] erp_webhook_url` is the endpoint `default`.
    #[serde(default)]
    pub subscriptions: mako_service::subscriptions::SubscriptionsConfig,
    /// `[policy]` — processd's operator readings.
    #[serde(default)]
    pub policy: ProcessdPolicy,
    /// OIDC token verification for the HTTP API. Without it every request is
    /// admitted with synthetic dev-admin claims, which is a posture
    /// [`Self::check_auth_posture`] refuses to start in.
    #[serde(default)]
    pub oidc: Option<OidcConfig>,
    /// MCP server authentication. Supports OIDC + API-key fallback, or dev mode.
    /// See `[mcp]` in TOML — e.g. `api_key = "env:PROCESSD_MCP_API_KEY"`.
    #[serde(default)]
    pub mcp: mako_service::mcp_auth::McpAuthConfig,

    /// Start without HTTP token verification and without inbound webhook
    /// signing (dev/test only).
    ///
    /// Both doors decide what this operator answers a market partner, lead to
    /// the process read model, and queue physical disconnections, so the
    /// posture is asked for by name.
    #[serde(default)]
    pub allow_insecure_no_auth: bool,
}

impl Config {
    /// Refuse to start in a posture that leaves the market answer open.
    ///
    /// The two mechanisms are checked together because each guards a different
    /// door into the same daemon: OIDC guards the REST and MCP surfaces, and
    /// the inbound HMAC guards `POST /webhook`, the one route no bearer token
    /// ever reaches — and the one that decides a Bestätigung or an Ablehnung.
    ///
    /// # Errors
    ///
    /// When either is unconfigured and `allow_insecure_no_auth` is not set.
    pub fn check_auth_posture(&self) -> anyhow::Result<()> {
        if self.allow_insecure_no_auth {
            tracing::warn!(
                "processd: allow_insecure_no_auth is set — the decision queues, the approval \
                 routes, the process read model and the Sperrauftrag queue are served to any \
                 caller, and POST /webhook answers market partners from unsigned events"
            );
            return Ok(());
        }
        let mut fehlt = Vec::new();
        if self.oidc.is_none() {
            fehlt.push(
                "[oidc] — without it every REST and MCP route is admitted with dev claims: \
                 the pending decision queues, and the approval routes that confirm or reject \
                 an Anmeldung, a Kündigung or a Messstellenbetreiber-Wechsel in this \
                 operator's name; the process read model with its counterparties and \
                 Marktlokationen, the list of breached Antwortfristen, and the § 7a Abs. 5 \
                 EnWG Gleichbehandlung report; and the Sperrauftrag routes that schedule a \
                 physical disconnection and dispatch IFTSTA 21039"
                    .to_owned(),
            );
        }
        if self.webhook.inbound_secret.is_none() {
            fehlt.push(
                "webhook.inbound_secret — without it POST /webhook accepts any unsigned body, \
                 and a forged de.mako.engine.process.initiated makes this operator answer a market \
                 partner over a process nobody started, queues a physical disconnection, or \
                 closes an open process in the read model"
                    .to_owned(),
            );
        }
        // The endpoint `default` signs only when it has a secret, so a configured ERP
        // webhook without one ships every de.mako.sperr.* notice unsigned — a
        // disconnection announcement the receiver cannot tell from a forged one.
        if self.sperr.erp_webhook_url.is_some() && self.sperr.erp_hmac_secret.is_none() {
            fehlt.push(
                "sperr.erp_hmac_secret — sperr.erp_webhook_url is configured, and without the \
                 secret every de.mako.sperr.* notice, including the ones announcing a physical \
                 disconnection, reaches the ERP unsigned"
                    .to_owned(),
            );
        }
        anyhow::ensure!(
            fehlt.is_empty(),
            "processd refuses to start: {}. Configure them, or set \
             allow_insecure_no_auth = true to accept an unauthenticated deployment.",
            fehlt.join("; ")
        );
        Ok(())
    }
}

impl mako_service::ServiceConfig for Config {
    fn database(&self) -> Option<&mako_service::config::DatabaseConfig> {
        Some(&self.database)
    }
    fn bind_addr(&self) -> String {
        self.http.addr.clone()
    }
    fn oidc(&self) -> Option<&mako_service::oidc::OidcConfig> {
        self.oidc.as_ref()
    }
}

// ── HTTP ──────────────────────────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HttpConfig {
    #[serde(default = "default_http_addr")]
    pub addr: String,
}

fn default_http_addr() -> String {
    "0.0.0.0:8580".to_owned()
}

impl Default for HttpConfig {
    fn default() -> Self {
        Self {
            addr: default_http_addr(),
        }
    }
}

// ── Database ──────────────────────────────────────────────────────────────────

/// PostgreSQL config — shared struct from `mako-service`.
pub use mako_service::config::DatabaseConfig;

// ── Identity ──────────────────────────────────────────────────────────────────

/// `[identity]` — who this deployment is: its tenant and the MP-IDs of each
/// Marktrolle it acts in.
///
/// One list per role, because each Marktrolle — and each Sparte — has its own
/// MP-ID: „Marktteilnehmer benötigen für jede Marktrolle Marktfunktion im
/// Strom- bzw. Gasmarkt eine gesonderte Codenummer." (Allgemeine Festlegungen
/// 6.1d Kap. 2.13, S. 17). A list names at most one BDEW-Codenummer (`99…`,
/// Strom) and one DVGW-Codenummer (`98…`, Gas). A role this deployment does
/// not act in keeps its list empty.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IdentityConfig {
    /// Tenant identifier — data-isolation key written to every database row.
    /// Typically the operator's BDEW- or DVGW-Codenummer, but any stable unique
    /// string is valid. Required and non-empty; it is never derived from an
    /// MP-ID.
    pub tenant: String,
    /// The Netzbetreiber's MP-IDs. The NB, Neuanlage and EoG modules answer
    /// only what is addressed to one of these.
    #[serde(default)]
    pub nb_mp_ids: Vec<String>,
    /// The Lieferant's MP-IDs. The LF module reads „we supply" as an active
    /// assignment under one of these.
    #[serde(default)]
    pub lf_mp_ids: Vec<String>,
    /// The Messstellenbetreiber's MP-IDs. The MSB and ESA modules answer as
    /// the MSB of the message's Sparte.
    #[serde(default)]
    pub msb_mp_ids: Vec<String>,
    /// The MP-IDs of the affiliated Lieferanten of the operator's vertically
    /// integrated undertaking beyond its own `lf_mp_ids`, which are affiliated
    /// by definition ([`IdentityConfig::verbunden`]). An Anmeldung from one of
    /// them is the affiliate the § 7a Abs. 5 EnWG Gleichbehandlung evidence
    /// compares, and the NB module and the process read model both read it.
    ///
    /// Required, `[]` included: a deployment states that it has none rather
    /// than leaving the control off by omission.
    pub verbundene_lieferanten: Vec<String>,
}

/// The Marktrolle an MP-ID list of [`IdentityConfig`] belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EigeneRolle {
    Nb,
    Lf,
    Msb,
}

impl EigeneRolle {
    /// Every role, in `[identity]` order.
    pub const ALLE: [Self; 3] = [Self::Nb, Self::Lf, Self::Msb];

    /// The `[identity]` key holding this role's MP-IDs.
    #[must_use]
    pub const fn schluessel(self) -> &'static str {
        match self {
            Self::Nb => "nb_mp_ids",
            Self::Lf => "lf_mp_ids",
            Self::Msb => "msb_mp_ids",
        }
    }
}

impl IdentityConfig {
    /// Every affiliated Lieferant: `verbundene_lieferanten` and this
    /// deployment's own `lf_mp_ids`, each once.
    #[must_use]
    pub fn verbunden(&self) -> Vec<String> {
        let mut out = self.verbundene_lieferanten.clone();
        for lf in &self.lf_mp_ids {
            if !out.contains(lf) {
                out.push(lf.clone());
            }
        }
        out
    }

    /// The MP-IDs configured for `rolle`.
    #[must_use]
    pub fn mp_ids(&self, rolle: EigeneRolle) -> &[String] {
        match rolle {
            EigeneRolle::Nb => &self.nb_mp_ids,
            EigeneRolle::Lf => &self.lf_mp_ids,
            EigeneRolle::Msb => &self.msb_mp_ids,
        }
    }

    /// The typed identity the modules check against.
    #[must_use]
    pub fn identitaet(&self) -> Identitaet {
        Identitaet {
            nb: self.nb_mp_ids.clone(),
            lf: self.lf_mp_ids.clone(),
            msb: self.msb_mp_ids.clone(),
        }
    }
}

/// This deployment's own MP-IDs, by Marktrolle.
///
/// Each module asks only its own role's list: a message addressed to the
/// Lieferant's code is not the Netzbetreiber's, however the two are deployed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Identitaet {
    pub nb: Vec<String>,
    pub lf: Vec<String>,
    pub msb: Vec<String>,
}

impl Identitaet {
    /// Whether `mp_id` is one of the Netzbetreiber's.
    #[must_use]
    pub fn is_nb(&self, mp_id: &str) -> bool {
        self.nb.iter().any(|id| id == mp_id)
    }

    /// Whether `mp_id` is one of the Lieferant's.
    #[must_use]
    pub fn is_lf(&self, mp_id: &str) -> bool {
        self.lf.iter().any(|id| id == mp_id)
    }

    /// Whether `mp_id` is one of the Messstellenbetreiber's.
    #[must_use]
    pub fn is_msb(&self, mp_id: &str) -> bool {
        self.msb.iter().any(|id| id == mp_id)
    }

    /// Whether a message naming `empfaenger` as its Netzbetreiber is this
    /// deployment's to answer. An empty recipient is ours only when this
    /// deployment acts as a Netzbetreiber at all.
    #[must_use]
    pub fn nb_adressiert(&self, empfaenger: &str) -> bool {
        if empfaenger.is_empty() {
            !self.nb.is_empty()
        } else {
            self.is_nb(empfaenger)
        }
    }

    /// The Netzbetreiber's MP-ID in `sparte`, when exactly one is configured.
    #[must_use]
    pub fn nb_fuer(&self, sparte: mako_markt::domain::Sparte) -> Option<&str> {
        eine_fuer(&self.nb, sparte)
    }

    /// The Lieferant's MP-ID in `sparte`, when exactly one is configured.
    #[must_use]
    pub fn lf_fuer(&self, sparte: mako_markt::domain::Sparte) -> Option<&str> {
        eine_fuer(&self.lf, sparte)
    }

    /// The Messstellenbetreiber's MP-ID in `sparte`, when exactly one is
    /// configured.
    #[must_use]
    pub fn msb_fuer(&self, sparte: mako_markt::domain::Sparte) -> Option<&str> {
        eine_fuer(&self.msb, sparte)
    }
}

/// The one MP-ID of `ids` whose coding authority belongs to `sparte` — a
/// BDEW-Codenummer (`99…`) for Strom, a DVGW-Codenummer (`98…`) for Gas
/// (BDEW-AWH Identifikatoren V1.2 Kap. 2.2). `None` when there is none or more
/// than one: a caller that cannot tell which code is its own refuses rather
/// than borrowing another.
fn eine_fuer(ids: &[String], sparte: mako_markt::domain::Sparte) -> Option<&str> {
    let mut passend = ids.iter().filter(|id| {
        id.parse::<mako_markt::domain::MarktpartnerId>()
            .is_ok_and(|mp| match sparte {
                mako_markt::domain::Sparte::Strom => mp.is_bdew(),
                mako_markt::domain::Sparte::Gas => mp.is_dvgw(),
            })
    });
    let eine = passend.next()?;
    passend.next().is_none().then_some(eine.as_str())
}

// ── makod connection ──────────────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MakodConfig {
    /// `makod` base URL.  Example: `http://makod:8080`
    pub url: String,
    /// Bearer token / API key.  Use `"env:MAKOD_API_KEY"`.
    pub api_key: String,
}

// ── marktd connection ─────────────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MarktdConfig {
    /// `marktd` base URL.  Example: `http://marktd:8180`
    pub url: String,
    /// Bearer token / API key.  Use `"env:MARKTD_API_KEY"`.
    pub api_key: String,
}

/// `vertragd` connection details.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VertragdConfig {
    /// `vertragd` base URL. Example: `http://vertragd:9780`
    pub url: String,
    /// Bearer token / API key. Use `"env:VERTRAGD_API_KEY"`.
    pub api_key: String,
}

// ── Inbound webhook ───────────────────────────────────────────────────────────

#[derive(Debug, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct WebhookConfig {
    /// HMAC-SHA256 secret for verifying inbound webhooks from `marktd`.
    /// Must match the `secret` of processd's endpoint in marktd's
    /// `[[subscriptions.endpoints]]`.
    /// Leave unset to disable signature verification (dev only).
    /// Use `"env:INBOUND_WEBHOOK_SECRET"`.
    pub inbound_secret: Option<String>,
}

// ── What marktd delivers ──────────────────────────────────────────────────────

/// The union of the CloudEvent types processd's modules read — the
/// `event_types` processd's endpoint in marktd's `[[subscriptions.endpoints]]`
/// must name.
///
/// - `PROCESS_INITIATED` drives the NB/LF/MSB STP modules, opens a Sperrauftrag
///   for ORDERS 17115/17117 and opens a row in the process read model;
/// - subsequent engine lifecycle events advance that row;
/// - the versorgung events drive the EoG gap-closure automation (§38 EnWG) —
///   CHANGED closes a case once regular supply resumes.
#[must_use]
pub fn read_event_types() -> Vec<String> {
    [
        mako_events::mako::PROCESS_INITIATED,
        mako_events::mako::PROCESS_ANSWERED,
        mako_events::mako::PROCESS_DELIVERED,
        mako_events::mako::PROCESS_COMPLETED,
        mako_events::mako::PROCESS_FAILED,
        mako_events::mako::APERAK_ACCEPTED,
        mako_events::mako::APERAK_REJECTED,
        mako_events::mako::ANTWORTFRIST_ABGELAUFEN,
        mako_events::markt::VERSORGUNG_GAP_DETECTED,
        mako_events::markt::VERSORGUNG_EOG_BEGONNEN,
        mako_events::markt::VERSORGUNG_CHANGED,
    ]
    .map(str::to_owned)
    .to_vec()
}

// ── NB module ─────────────────────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NbConfig {
    /// When `true`, `processd` dispatches `bestaetigen` automatically on `Accept`.
    ///
    /// When `false` (default), decisions are written to `anmeldung_decisions` but
    /// `bestaetigen` is NOT dispatched — operator must approve via
    /// `POST /api/v1/queue/{id}/approve`.  Activate only after verifying grid
    /// record and partner coverage (STP target ≥ 95 %).
    #[serde(default)]
    pub auto_accept: bool,

    /// Gas Bearbeitungsfrist (Werktage) added to the 6-week retroactive
    /// Anmeldung window (AWH GeLi Gas 2.0 Kap. 2.2). The AWH quantifies it only
    /// for the Ersatz-/Grundversorgung (3 WT); the same value is the default
    /// here. Override when the operator's AWH reading differs. Defaults to `3`.
    #[serde(default = "default_gas_bearbeitungsfrist_wt")]
    pub gas_bearbeitungsfrist_wt: u32,

    /// Base URL of the `einsd` EEG-/KWKG-Register, for the one fact an
    /// Anmeldung erzeugender Marktlokation needs and the UTILMD cannot carry:
    /// the **bestehende** Veräußerungsform (`E_0622` Prüfschritt 400 / 600).
    ///
    /// Without it every 55077 escalates — the § 20 EnWG-safe outcome, since
    /// `E_0622` chooses between six published Vorlauffristen and none of them
    /// is a defensible default.
    #[serde(default)]
    pub einsd_url: Option<String>,

    /// Bearer token for [`Self::einsd_url`].
    #[serde(default)]
    pub einsd_api_key: Option<String>,
}

fn default_gas_bearbeitungsfrist_wt() -> u32 {
    mako_fristen::vorlauf::GAS_BEARBEITUNGSFRIST_WT_DEFAULT
}

impl Default for NbConfig {
    fn default() -> Self {
        Self {
            auto_accept: false,
            gas_bearbeitungsfrist_wt: default_gas_bearbeitungsfrist_wt(),
            einsd_url: None,
            einsd_api_key: None,
        }
    }
}

// ── EoG module (§36/§38 EnWG gap closure) ─────────────────────────────────────

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EogConfig {
    /// When `true`, a detected supply gap dispatches `gpke.eog.anmelden`
    /// (UTILMD 55013) automatically. Requires a Grundversorger Feststellung
    /// in marktd (`PUT /api/v1/grundversorger/{nb_mp_id}`).
    #[serde(default)]
    pub auto_activate: bool,
    /// SG4 STS Transaktionsgrund for automatic Anmeldungen (default `ZT6`).
    #[serde(default = "default_eog_transaktionsgrund")]
    pub default_transaktionsgrund: String,
    /// Days before the §38 Abs. 4 3-month maximum at which the warning fires.
    #[serde(default = "default_eog_warn_days")]
    pub warn_days_before_expiry: u32,
    /// Webhook for `de.mako.markt.versorgung.ersatz-auslaufend` CloudEvents.
    #[serde(default)]
    pub notify_webhook_url: Option<String>,
    /// HMAC-SHA256 secret for signing the outbound `notify_webhook_url`
    /// CloudEvents (Standard Webhooks). Supports `"env:VAR_NAME"`,
    /// which `main` resolves before use — an unresolved reference would sign
    /// with the ASCII bytes of the literal `env:VAR_NAME` and every receiver
    /// verifying the signature would reject the event.
    ///
    /// Leave unset only in dev.
    #[serde(default)]
    pub notify_webhook_secret: Option<String>,
}

fn default_eog_transaktionsgrund() -> String {
    "ZT6".to_owned()
}
fn default_eog_warn_days() -> u32 {
    14
}

impl Default for EogConfig {
    fn default() -> Self {
        Self {
            auto_activate: false,
            default_transaktionsgrund: default_eog_transaktionsgrund(),
            warn_days_before_expiry: default_eog_warn_days(),
            notify_webhook_url: None,
            notify_webhook_secret: None,
        }
    }
}

// ── obs module (process read model) ───────────────────────────────────────────

/// `[obs]` — where the process read model's `de.mako.obs.*` events go, and how its
/// sweeps are tuned.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObsConfig {
    /// Outbound CloudEvent target for `de.mako.obs.deadline.approaching` and
    /// `de.mako.obs.stp.parity.alert`. In production this is the `marktd`
    /// event-ingest endpoint (`…/api/v1/mako/events`), whose fan-out delivers
    /// to the `agentd` subscribers. When `None` the sweep workers do not run.
    /// Use `"env:PROCESSD_OBS_OUTBOUND_URL"`.
    #[serde(default)]
    pub outbound_url: Option<String>,
    /// HMAC-SHA256 secret for signing the outbound `de.mako.obs.*` CloudEvents
    /// (Standard Webhooks). Must match the target's inbound secret.
    #[serde(default)]
    pub outbound_secret: Option<String>,
    /// Interval between deadline sweeps, seconds. Default 900 (15 min).
    #[serde(default = "default_deadline_sweep_secs")]
    pub deadline_sweep_secs: u64,
    /// A process is "approaching" its deadline when `deadline_at` is within this
    /// many hours of now. Default 24 (the Amber window).
    #[serde(default = "default_deadline_warn_hours")]
    pub deadline_warn_hours: i64,
    /// Interval between § 7a Abs. 5 EnWG parity sweeps, seconds. Default 86400 (daily).
    #[serde(default = "default_parity_sweep_secs")]
    pub parity_sweep_secs: u64,
    /// Completion-rate gap, in percentage points, at which
    /// `de.mako.obs.stp.parity.alert` fires. Default 5.0.
    ///
    /// **This is the operator's own escalation policy, not a regulatory limit.**
    /// The Bundesnetzagentur publishes no numeric parity threshold for this
    /// figure; the § 7a Abs. 5 EnWG Gleichbehandlungsbericht asks the
    /// Gleichbehandlungsbeauftragte to describe the measures taken.
    ///
    /// A gap over a group smaller than `obs::domain::PARITY_MIN_SAMPLE` is
    /// never alerted on, whatever this is set to.
    #[serde(default = "default_parity_threshold_pp")]
    pub parity_threshold_pp: f64,
    /// Look-back window for the parity computation, days. Default 90.
    #[serde(default = "default_parity_window_days")]
    pub parity_window_days: i32,
}

fn default_deadline_sweep_secs() -> u64 {
    900
}
fn default_deadline_warn_hours() -> i64 {
    24
}
fn default_parity_sweep_secs() -> u64 {
    86_400
}
fn default_parity_threshold_pp() -> f64 {
    5.0
}
fn default_parity_window_days() -> i32 {
    90
}

impl Default for ObsConfig {
    fn default() -> Self {
        Self {
            outbound_url: None,
            outbound_secret: None,
            deadline_sweep_secs: default_deadline_sweep_secs(),
            deadline_warn_hours: default_deadline_warn_hours(),
            parity_sweep_secs: default_parity_sweep_secs(),
            parity_threshold_pp: default_parity_threshold_pp(),
            parity_window_days: default_parity_window_days(),
        }
    }
}

// ── sperr module (Sperr-/Entsperrauftrag queue, NB role) ──────────────────────

/// `[sperr]` — where the Sperrauftrag queue's `de.mako.sperr.*` notices go.
///
/// The ORDERS ingest rides `[webhook]`, the IFTSTA 21039 dispatch rides
/// `[makod]`; only the ERP notification is the queue's own.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SperrConfig {
    /// ERP webhook the `de.mako.sperr.*` CloudEvents are delivered to — the
    /// webhook endpoint `default`.
    ///
    /// `sperr::events` enqueues all seven types into `event_outbox`
    /// transactionally, and the subscription module fans each out to this URL
    /// and to every endpoint registered at `/api/v1/webhooks/endpoints`.
    /// Without a URL and without a registered endpoint the Sperrung,
    /// Entsperrung and Ankündigung notices reach nobody, which is why startup
    /// says so.
    #[serde(default)]
    pub erp_webhook_url: Option<String>,
    /// HMAC secret the outbound `de.mako.sperr.*` deliveries are signed with.
    /// Required when `erp_webhook_url` is set. Use `"env:VAR_NAME"`.
    #[serde(default)]
    pub erp_hmac_secret: Option<String>,
}

// ── [policy] ──────────────────────────────────────────────────────────────────

/// `[policy]` — processd's operator settings.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProcessdPolicy {
    /// How far out the NB sets a Sperrtermin when the MSB has given no
    /// generelle Zustimmung.
    #[serde(default)]
    pub msb_vorlauf_lesart: mako_service::policy::Policy<MsbVorlaufLesart>,
}

impl ProcessdPolicy {
    /// The policy processd runs under.
    #[must_use]
    pub fn report(&self) -> mako_service::policy::PolicyReport {
        mako_service::policy::PolicyReport::new().with(&self.msb_vorlauf_lesart)
    }
}

mako_service::policy_choice! {
    /// How many Werktage out the NB sets a Sperrtermin when the MSB has given no
    /// generelle Zustimmung to Sperrung/Entsperrung by the NB.
    ///
    /// GPKE Teil 2 Kap. 3.5.1.2 Nr. 2 asks for a Sperrtermin that leaves the MSB
    /// „noch eine fristgerechte Antwort auf Anfrage vor dem Sperrtermin" and
    /// points at the Fristen of Nr. 3 and Nr. 4 without saying whether they add
    /// up. The six Werktage of `additiv` are that reading, not a figure the
    /// Festlegung states.
    pub enum MsbVorlaufLesart {
        key: "msb_vorlauf_lesart",
        doc: "@/docs/services/processd.md#policy-msb-vorlauf-lesart",
        default: tightening(Additiv, "the later of the two dates: it never cuts into the MSB's answer window, and a Sperrtermin set later than necessary delays a disconnection without breaching anyone's Frist"),
        options: {
            /// The Anfrage's 3 WT before the Sperrtermin (Nr. 3) and the MSB's
            /// 3 WT to answer it (Nr. 4) run one after the other: six Werktage.
            Additiv = "additiv" => "the Fristen of Nr. 3 and Nr. 4 that Nr. 2 points at run one after the other (BK6-24-174 Anlage 1b (GPKE Teil 2) Kap. 3.5.1.2 Nr. 2–4, S. 106–107)",
            /// The Anfrage leaves by the 3. WT before the Sperrtermin (Nr. 3),
            /// and the MSB's answer has to fall before it: three Werktage.
            Wortlaut = "wortlaut" => "only the Anfrage's own Frist before the Sperrtermin binds; the answer need only be possible before it (BK6-24-174 Anlage 1b (GPKE Teil 2) Kap. 3.5.1.2 Nr. 2–3, S. 106)",
        }
    }
}

// ── LF module ─────────────────────────────────────────────────────────────────

/// The Bilanzkreise this supplier may assign generation to in one
/// Bilanzierungsgebiet.
///
/// A Lieferant is never in a single Bilanzkreis, and which ones it may use is
/// not its own decision alone: MaBiS (BK6-24-174 Anlage 3) Kap. 10.2.1 has the BKV grant
/// the Zuordnungsermächtigung „je **ZRT, BG, BK und LF**", so the admissible
/// set is keyed on the **Bilanzierungsgebiet** — finer than the Regelzone, and
/// the key `marktd` records on the Marktlokation.
///
/// Each regime is a list rather than a single value because the BKV may
/// authorise several BKs for the same (ZRT, BG, LF): the supplier then genuinely
/// chooses. One entry is an unambiguous deployment policy; several is a choice,
/// and a choice is an operator's to make.
///
/// Every row names its **Sparte**: a Strom Bilanzkreis is an EIC the ÜNB's
/// Bilanzkreisvertrag registers, a Gas one is the MGV's, and one supplier
/// serving both holds both kinds. A lookup reads the rows of the answer's
/// Sparte only, so a Strom 55014 never names the Gas Bilanzkreis and a Gas
/// 44014 never the Strom one.
#[derive(Debug, Clone, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BilanzkreisEintrag {
    /// `strom` or `gas` — the Sparte whose answers read this row.
    #[serde(deserialize_with = "sparte_von_text")]
    pub sparte: mako_markt::domain::Sparte,
    /// Bilanzierungsgebiet-EIC this row applies to, matched against `marktd`'s
    /// `malo.bilanzierungsgebiet`. Omit for the fallback row.
    #[serde(default)]
    pub bilanzierungsgebiet: Option<String>,
    /// EEG-Bilanzkreise (EIC) authorised for this Bilanzierungsgebiet.
    #[serde(default)]
    pub eeg: Vec<String>,
    /// KWKG-Bilanzkreise.
    #[serde(default)]
    pub kwkg: Vec<String>,
    /// Ordinary Bilanzkreise — directly marketed generation and
    /// Nicht-EEG-/Nicht-KWKG-Marktlokationen carry no regime BK.
    #[serde(default)]
    pub standard: Vec<String>,
}

impl BilanzkreisEintrag {
    /// A row of `sparte` for the fallback, listing nothing yet.
    #[must_use]
    pub const fn leer(sparte: mako_markt::domain::Sparte) -> Self {
        Self {
            sparte,
            bilanzierungsgebiet: None,
            eeg: Vec::new(),
            kwkg: Vec::new(),
            standard: Vec::new(),
        }
    }
}

/// `sparte = "strom"` / `"gas"` in any case.
fn sparte_von_text<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<mako_markt::domain::Sparte, D::Error> {
    let text = String::deserialize(d)?;
    text.parse().map_err(|_| {
        serde::de::Error::custom(format!(
            "sparte = {text:?} is neither \"strom\" nor \"gas\""
        ))
    })
}

/// Every `[[lf.bilanzkreise]]` row a lookup could not read unambiguously.
///
/// - Two rows for the same Sparte and Bilanzierungsgebiet (or two fallback rows
///   of one Sparte): the lookup takes the first, so the second is a setting
///   that does nothing.
/// - An `eeg` or `kwkg` list on a Gas row: the EEG and the KWKG remunerate
///   electricity, and the 55607 that reads those regimes is a Strom process.
///
/// Each offending row is its own finding at `lf.bilanzkreise[<i>]`.
#[must_use]
pub fn validate_bilanzkreise(rows: &[BilanzkreisEintrag]) -> Vec<mako_service::Befund> {
    use mako_markt::domain::Sparte;
    use mako_service::befund::{Befund, Bereich};
    let mut out = Vec::new();
    for (i, row) in rows.iter().enumerate() {
        let bg = row.bilanzierungsgebiet.as_deref().unwrap_or("(Fallback)");
        let pfad = format!("lf.bilanzkreise[{i}]");
        if let Some(j) = rows[..i].iter().position(|r| {
            r.sparte == row.sparte && r.bilanzierungsgebiet == row.bilanzierungsgebiet
        }) {
            out.push(
                Befund::blockiert(
                    pfad.clone(),
                    format!(
                        "[[lf.bilanzkreise]] rows {} and {} both name sparte {} and \
                         bilanzierungsgebiet {bg}: one row per Sparte and Bilanzierungsgebiet",
                        j + 1,
                        i + 1,
                        row.sparte
                    ),
                )
                .bereich(Bereich::Bilanzierung),
            );
        }
        if row.sparte == Sparte::Gas && !(row.eeg.is_empty() && row.kwkg.is_empty()) {
            out.push(
                Befund::blockiert(
                    pfad,
                    format!(
                        "[[lf.bilanzkreise]] row {} (sparte GAS, bilanzierungsgebiet {bg}) lists \
                         eeg or kwkg Bilanzkreise: those regimes remunerate electricity and are \
                         read by the Strom 55607 only — a Gas row lists `standard`",
                        i + 1
                    ),
                )
                .bereich(Bereich::Bilanzierung),
            );
        }
    }
    out
}

// The lookup is LF logic on a config type: `[[lf.bilanzkreise]]` is parsed in
// every build so the file shape stays role-independent, but only an LF build
// resolves a Bilanzkreis from it (§ 7 EnWG).
#[cfg(any(feature = "role-lf-strom", feature = "role-lf-gas"))]
impl BilanzkreisEintrag {
    pub(crate) fn candidates(&self, art: mako_pruefung::Bilanzkreisart) -> &[String] {
        match art {
            mako_pruefung::Bilanzkreisart::Eeg => &self.eeg,
            mako_pruefung::Bilanzkreisart::Kwkg => &self.kwkg,
            mako_pruefung::Bilanzkreisart::Standard => &self.standard,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LfConfig {
    /// When `true` (default), `processd` dispatches the resolved answer itself.
    ///
    /// `false` does **not** mean "nobody answers": the decision still runs and
    /// its outcome is queued for an operator with the Antwortfrist attached.
    #[serde(default = "default_lf_auto_respond")]
    pub auto_respond: bool,
    /// The Bilanzkreise this supplier may assign generation to, by
    /// Bilanzierungsgebiet and regime.
    ///
    /// A UTILMD 55607 Zustimmung must name one (GPKE Teil 2 Kap. 2.4.2.2 Nr. 2),
    /// and which ones are admissible is the BKV's grant, not the supplier's
    /// choice alone: MaBiS Kap. 10.2.1 issues the Zuordnungsermächtigung „je ZRT,
    /// BG, BK und LF".
    ///
    /// ```toml
    /// [[lf.bilanzkreise]]
    /// sparte = "strom"
    /// bilanzierungsgebiet = "11YN-BG-EON----A"
    /// eeg      = ["11XBK-EEG------Q"]
    /// kwkg     = ["11XBK-KWKG-----N"]
    /// standard = ["11XBK-STD------Y"]
    /// ```
    ///
    /// A row without a `bilanzierungsgebiet` is the fallback. Listing **one** BK
    /// for a regime is a deployment policy and answers automatically; listing
    /// several is a choice the supplier has to make, and escalates. Empty, every
    /// 55607 escalates with its 15:00-Uhr Frist attached — which is not the same
    /// as ignoring the message: the NB assigns the supplier either way
    /// (Prozessschritt 3), so the choice is between naming the Bilanzkreis and
    /// letting the NB use whichever one it has on file.
    #[serde(default)]
    pub bilanzkreise: Vec<BilanzkreisEintrag>,
    /// The Netzgebiete this supplier is Grund-/Ersatzversorger in, listed by
    /// the **Netzbetreiber's MP-ID**.
    ///
    /// `E_0615` Prüfschritt 20 („Befindet sich die Marktlokation im
    /// Grundversorgungsgebiet des Empfängers oder besteht für die Marktlokation
    /// eine vertragliche Vereinbarung zur Ersatzbelieferung?") is a fact about
    /// the deployment; no BDEW process transports it.
    ///
    /// ```toml
    /// [lf]
    /// grundversorgungs_netzgebiete = ["9900000000001"]
    /// ```
    ///
    /// Empty means unknown — every inbound 55013 / 44013 escalates with its
    /// Frist attached rather than refusing or accepting a statutory supply duty
    /// from an absent record.
    #[serde(default)]
    pub grundversorgungs_netzgebiete: Vec<String>,
    /// Whether a resolved `E_0615` / `E_3008` answer may leave unattended.
    ///
    /// Off by default even where [`Self::auto_respond`] is on: a Zustimmung
    /// accepts a § 36 / § 38 EnWG supply duty for a customer this supplier has
    /// no contract with, and an Ablehnung declines one. The walk runs either
    /// way and queues its outcome.
    #[serde(default)]
    pub eog_auto_respond: bool,
    /// `SG10 CCI+Z36` — which fallback supply an automatic `E_0615`
    /// Zustimmung (55014) states: `ZC9` (§ 38 Ersatzversorgung), `ZD0` (§ 36
    /// Grundversorgung) or `ZE3` (vertragliche Ersatzbelieferung). Those three
    /// are what DE 7037 publishes; the § 38a Übergangsversorgung is a `ZE3`
    /// carrying the Transaktionsgrund `ZZD`, not a fourth code here.
    ///
    /// The AHB marks it Muss on a 55014 and no Entscheidungsbaum produces it —
    /// it is a legal classification of the case. Without it an automatic
    /// Zustimmung is queued rather than dispatched, because the message would
    /// otherwise leave a Muss segment empty. The Gas 44014 carries no
    /// `CCI+Z36` (UTILMD AHB Gas 1.2 Kap. 5.9), so a Gas answer ignores it.
    #[serde(default)]
    pub eog_versorgungsart: Option<String>,
    /// `SG6 DTM+Z20` „Abrechnungsintervall des LF" — how many months apart this
    /// supplier bills an Ersatz-/Grundversorgung, which every Gas Bestätigung
    /// EoG 44014 states (UTILMD AHB Gas 1.2 Kap. 5.9, S. 78, Muss). The MSB
    /// derives the further Ablesetermine from it; UTILMD MIG Gas G1.2 S. 55
    /// admits `1`, `3`, `6` and `12`.
    ///
    /// A business fact of the operator — its own billing cadence — not a
    /// reading of law, so it is a plain setting rather than a `[policy]`
    /// choice. Required when `eog_auto_respond = true` in a build that answers
    /// Gas: startup refuses the config without it ([`Self::validate`]).
    #[serde(default)]
    pub eog_abrechnungsintervall_monate: Option<u8>,
}

impl LfConfig {
    /// Every finding about an `[lf]` section the LF answer path cannot run on:
    /// an ambiguous `[[lf.bilanzkreise]]` ([`validate_bilanzkreise`]), an
    /// `eog_versorgungsart` that is not a DE 7037 code `CCI+Z36` admits, an
    /// `eog_abrechnungsintervall_monate` outside the MIG's four entries or
    /// absent where `eog_auto_respond` would send a Gas 44014.
    #[must_use]
    pub fn validate(&self) -> Vec<mako_service::Befund> {
        use mako_markt::commands::ABRECHNUNGSINTERVALLE_MONATE;
        use mako_service::Befund;
        let mut out = validate_bilanzkreise(&self.bilanzkreise);
        if let Some(code) = &self.eog_versorgungsart
            && mako_gpke::Versorgungsart::from_code(code).is_none()
        {
            out.push(Befund::blockiert(
                "lf.eog_versorgungsart",
                format!(
                    "[lf] eog_versorgungsart = {code:?} is not one of ZC9, ZD0, ZE3 — the DE 7037 \
                     codes SG10 CCI+Z36 admits on a 55014"
                ),
            ));
        }
        match self.eog_abrechnungsintervall_monate {
            Some(n) if !ABRECHNUNGSINTERVALLE_MONATE.contains(&n) => out.push(
                Befund::blockiert(
                    "lf.eog_abrechnungsintervall_monate",
                    format!(
                        "[lf] eog_abrechnungsintervall_monate = {n} is not one of 1, 3, 6, 12 — \
                         the Abrechnungsintervall des LF in SG6 DTM+Z20"
                    ),
                )
                .quelle("UTILMD MIG Gas G1.2 S. 55"),
            ),
            None if self.eog_auto_respond && cfg!(feature = "role-lf-gas") => out.push(
                Befund::blockiert(
                    "lf.eog_abrechnungsintervall_monate",
                    "[lf] eog_auto_respond = true needs [lf] eog_abrechnungsintervall_monate \
                     (1, 3, 6 or 12): every Gas Bestätigung EoG 44014 states it in SG6 DTM+Z20",
                )
                .quelle("UTILMD AHB Gas 1.2 Kap. 5.9"),
            ),
            _ => {}
        }
        out
    }
}

fn default_lf_auto_respond() -> bool {
    true
}

impl Default for LfConfig {
    fn default() -> Self {
        Self {
            auto_respond: default_lf_auto_respond(),
            bilanzkreise: Vec::new(),
            grundversorgungs_netzgebiete: Vec::new(),
            eog_auto_respond: false,
            eog_versorgungsart: None,
            eog_abrechnungsintervall_monate: None,
        }
    }
}

// ── MSB module ─────────────────────────────────────────────────────────────────

/// MSB process automation configuration.
///
/// When `auto_preisanfrage = true` (default), `processd` automatically dispatches
/// a QUOTES response when a REQOTE Preisanfrage (PIDs 35001/35002/35004/35005)
/// arrives,
/// sourcing prices from the current `PreisblattMessung` in `marktd`.
///
/// If no active `PreisblattMessung` exists for the aMSB MP-ID, the auto-response
/// is skipped and the REQOTE is escalated to the operator.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MsbConfig {
    /// When `true`, an MSB-Wechsel `Accept` verdict dispatches the Bestätigung
    /// automatically. When `false` (default), it goes to the approval queue
    /// with its WiM Antwortfrist attached and an operator dispatches it.
    #[serde(default)]
    pub auto_accept: bool,

    /// When `true` (default), dispatch QUOTES automatically from
    /// `PreisblattMessung`. Set `false` to require operator approval — the
    /// REQOTE still lands in the approval queue with its Frist either way.
    #[serde(default = "default_msb_auto_preisanfrage")]
    pub auto_preisanfrage: bool,
}

fn default_msb_auto_preisanfrage() -> bool {
    true
}

impl Default for MsbConfig {
    fn default() -> Self {
        Self {
            auto_accept: false,
            auto_preisanfrage: default_msb_auto_preisanfrage(),
        }
    }
}

/// `[esa]` — the WiM Teil 2 Kap. 4 answers an MSB owes an Energieserviceanbieter.
///
/// Serving an ESA is a mandatory Zusatzleistung (§34 Abs. 2 S. 2 Nr. 10 MsbG),
/// so this is not an opt-in process; the flags decide only how much of the
/// answer runs without an operator.
#[derive(Debug, Clone, Default, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct EsaConfig {
    /// When `true`, a Zustimmungscode from `E_0254`/`E_0256`/`E_0257` is
    /// dispatched automatically. When `false` (default) it goes to the approval
    /// queue with its 2-Werktage Antwortfrist attached.
    #[serde(default)]
    pub auto_accept: bool,

    /// When `true`, a deterministic Ablehnungscode is dispatched automatically.
    ///
    /// Separate from `auto_accept` because the risks differ: a wrong
    /// Bestätigung commits the MSB to a delivery it may not be able to make, a
    /// wrong Ablehnung denies a §34-mandated Zusatzleistung. Default `false`.
    #[serde(default)]
    pub auto_reject: bool,

    /// Whether this MSB honours a Bestellung that arrived after its own
    /// Bindungsfrist.
    ///
    /// `E_0256` Prüfschritt 2 asks exactly this and leaves it to the MSB — it
    /// is a commercial decision, not a rule. `false` (default) answers `A01`.
    #[serde(default)]
    pub accept_after_bindungsfrist: bool,
}

// ── OIDC ──────────────────────────────────────────────────────────────────────

/// OIDC configuration — re-exported from `mako-service` (shared across all daemons).
pub use mako_service::oidc::OidcConfig;

// ── Loader + env resolution ───────────────────────────────────────────────────

/// `env:VARNAME` indirection — re-exported from `mako-service`, so every daemon
/// resolves a config reference the same way and reports a missing variable with
/// the same error.
pub use mako_service::config::{resolve_env, resolve_env_secret};
