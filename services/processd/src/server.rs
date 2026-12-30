//! Axum router and startup logic for `processd`.

use std::sync::Arc;
use std::time::Duration;

use axum::{Router, routing::post};
use mako_markt::makod_client::MakodClient;
use secrecy::SecretString;
use tracing::info;

use mako_service::{ServiceContext, cedar::CedarEnforcer, oidc::OidcVerifier};

#[cfg(any(feature = "role-nb-strom", feature = "role-nb-gas"))]
use crate::pg::PgAnmeldungRepository;
use crate::pg::PgApprovalQueue;
use crate::{handler::handle_webhook, mcp_server::ProcessdMcpState};

// ── Approval-queue action endpoints ───────────────────────────────────────────

/// HTTP method of a [`QueueRoute`].
///
/// An enum rather than a string so `QueueRoute::request` matches exhaustively:
/// a method the loopback client cannot issue is a compile error, not a 405 in
/// production.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueueMethod {
    /// `POST`.
    Post,
}

impl QueueMethod {
    /// The axum routing-function name, as it appears in the router source.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Post => "post",
        }
    }
}

/// One approval-queue action endpoint: the method and path template the router
/// mounts it under.
///
/// The loopback call the MCP `approve_queue_entry` / `reject_queue_entry` and
/// Klärfall tools make is built from it. `#[utoipa::path]` takes only a
/// literal, so the handler's attribute spells the path again; a loopback path
/// that matches no route answers every call with 404, so the served document
/// is held to every constant (`openapi::tests`, `mcp_route_contract`).
#[derive(Debug, Clone, Copy)]
pub struct QueueRoute {
    /// The HTTP method the router mounts this path under.
    pub method: QueueMethod,
    /// The axum path template, `{id}` included.
    pub path_template: &'static str,
}

impl QueueRoute {
    /// The concrete path for one queue entry.
    #[must_use]
    pub fn path_for(self, id: uuid::Uuid) -> String {
        self.path_template.replace("{id}", &id.to_string())
    }

    /// Start the loopback request for this endpoint against `up`.
    pub(crate) fn request(
        self,
        up: &mako_service::http::Upstream,
        id: uuid::Uuid,
    ) -> reqwest::RequestBuilder {
        let path = self.path_for(id);
        match self.method {
            QueueMethod::Post => up.post(&path),
        }
    }
}

/// `POST /api/v1/queue/{id}/approve` — claim the entry and dispatch its command.
pub const QUEUE_APPROVE: QueueRoute = QueueRoute {
    method: QueueMethod::Post,
    path_template: "/api/v1/queue/{id}/approve",
};

/// `POST /api/v1/queue/{id}/reject` — claim the entry and dispatch its refusal.
pub const QUEUE_REJECT: QueueRoute = QueueRoute {
    method: QueueMethod::Post,
    path_template: "/api/v1/queue/{id}/reject",
};

/// `POST /api/v1/klaerfaelle/{id}/assign` — take a case, or release it.
pub const KLAERFALL_ASSIGN: QueueRoute = QueueRoute {
    method: QueueMethod::Post,
    path_template: "/api/v1/klaerfaelle/{id}/assign",
};

/// `POST /api/v1/klaerfaelle/{id}/resolve` — close a case without a message.
pub const KLAERFALL_RESOLVE: QueueRoute = QueueRoute {
    method: QueueMethod::Post,
    path_template: "/api/v1/klaerfaelle/{id}/resolve",
};

/// `POST /api/v1/klaerfaelle/{id}/dispatch` — „korrigieren & senden": send the
/// case's correcting command through the Freigabe decision path.
pub const KLAERFALL_DISPATCH: QueueRoute = QueueRoute {
    method: QueueMethod::Post,
    path_template: "/api/v1/klaerfaelle/{id}/dispatch",
};

// ── Module state bundles ───────────────────────────────────────────────────────

/// State bundle for the NB module.
#[cfg(any(feature = "role-nb-strom", feature = "role-nb-gas"))]
pub struct NbState {
    pub config: crate::nb_module::NbModuleConfig,
    pub reader: mako_markt::marktd_client::MarktdClient,
    /// The EEG-/KWKG-Register reader, when one is configured.
    pub einsd: Option<crate::einsd_client::EinsdClient>,
    pub makod: MakodClient,
    pub repo: PgAnmeldungRepository,
    pub queue: PgApprovalQueue,
    /// Anmeldung decisions waiting on an LFA's answer to a 55010 — GPKE Teil 2
    /// Kap. 2.1.2 SD Lieferbeginn Nr. 1 Prüfschritt 4 makes the NB's answer
    /// two-phase whenever the Marktlokation is already assigned.
    pub pending: crate::pg::abmeldeanfrage::PgAbmeldeanfrageRepository,
}

/// State bundle for the LF module.
#[cfg(any(feature = "role-lf-strom", feature = "role-lf-gas"))]
pub struct LfState {
    pub config: crate::lf_module::LfModuleConfig,
    pub reader: mako_markt::marktd_client::MarktdClient,
    pub makod: MakodClient,
    pub queue: PgApprovalQueue,
}

// ── Shared application state ──────────────────────────────────────────────────

#[derive(Clone)]
pub struct ProcessdState {
    pub inbound_secret: Arc<Option<SecretString>>,
    #[cfg(any(feature = "role-nb-strom", feature = "role-nb-gas"))]
    pub nb: Option<Arc<NbState>>,
    #[cfg(any(feature = "role-lf-strom", feature = "role-lf-gas"))]
    pub lf: Option<Arc<LfState>>,
    /// Shared `MakodClient` for REST handlers that dispatch commands.
    /// Approve/reject approval-queue entries require dispatching to makod.
    pub makod: MakodClient,
    pub tenant: String,
    /// This deployment's own MP-IDs, by Marktrolle (`[identity]`).
    pub identitaet: crate::config::Identitaet,
    /// Market data for the checks owned by this deployment.
    pub marktd: Arc<mako_markt::marktd_client::MarktdClient>,
    /// When `true`, an `Accept` MSB-Wechsel verdict dispatches the Bestätigung
    /// itself; when `false` it goes to the approval queue.
    pub msb_auto_accept: bool,
    /// `[esa]` — how much of the WiM Teil 2 Kap. 4 answer runs without an
    /// operator. Serving an ESA itself is mandatory (§34 Abs. 2 S. 2 Nr. 10
    /// MsbG); these only gate the automation.
    pub esa_auto_accept: bool,
    pub esa_auto_reject: bool,
    pub esa_accept_after_bindungsfrist: bool,
    /// `vertragd`, when this deployment runs the contract layer.
    ///
    /// Read by the LF and the MSB module alike: the split is by kind of fact,
    /// not by role — supply and market state come from `marktd`, contract state
    /// from `vertragd`.
    pub vertragd_url: Option<String>,
    pub vertragd_api_key: Option<SecretString>,
    /// Shared PG pool — used by the EoG module and REST case queries.
    pub pool: sqlx::PgPool,
    /// EoG gap-closure config (§36/§38 EnWG).
    #[cfg(any(feature = "role-nb-strom", feature = "role-nb-gas"))]
    pub eog: Arc<crate::eog_module::EogModuleConfig>,
    /// NB Neuanlage (`E_0608`) — the case log and its 60-Werktage Prüflauf.
    #[cfg(any(feature = "role-nb-strom", feature = "role-nb-gas"))]
    pub neuanlage: Arc<crate::neuanlage_module::NeuanlageModuleConfig>,
    /// The process read model every `de.mako.engine.*` event is projected into.
    pub obs: crate::obs::project::ObsState,
    /// `marktd`, whose event feed (`GET /api/v1/events`) the read model is
    /// rebuilt from.
    pub marktd_replay: mako_service::http::Upstream,
}

/// The read-model handlers mount on the shared router and read their own state.
impl axum::extract::FromRef<ProcessdState> for crate::obs::project::ObsState {
    fn from_ref(state: &ProcessdState) -> Self {
        state.obs.clone()
    }
}

// ── RunConfig ─────────────────────────────────────────────────────────────────

pub struct RunConfig {
    pub inbound_secret: Option<SecretString>,
    pub makod_url: String,
    pub makod_api_key: SecretString,
    pub marktd_url: String,
    pub marktd_api_key: SecretString,
    /// `[identity]` — this deployment's own MP-IDs, by Marktrolle.
    pub identitaet: crate::config::Identitaet,
    pub tenant: String,
    pub nb_auto_accept: bool,
    pub nb_gas_bearbeitungsfrist_wt: u32,
    /// See [`crate::config::NbConfig::einsd_url`].
    pub nb_einsd_url: Option<String>,
    pub nb_einsd_api_key: Option<SecretString>,
    pub lf_auto_respond: bool,
    /// This supplier's Bilanzkreise, by Regelzone and regime — a 55607
    /// Zustimmung must name one (GPKE Teil 2 Kap. 2.4.2.2 Nr. 2).
    pub lf_bilanzkreise: Vec<crate::config::BilanzkreisEintrag>,
    /// See [`crate::config::LfConfig::grundversorgungs_netzgebiete`].
    pub lf_grundversorgungs_netzgebiete: Vec<String>,
    /// See [`crate::config::LfConfig::eog_auto_respond`].
    pub lf_eog_auto_respond: bool,
    /// See [`crate::config::LfConfig::eog_versorgungsart`].
    pub lf_eog_versorgungsart: Option<String>,
    /// See [`crate::config::LfConfig::eog_abrechnungsintervall_monate`].
    pub lf_eog_abrechnungsintervall_monate: Option<u8>,
    /// `vertragd`, when this deployment runs the contract layer.
    ///
    /// Read by the LF and the MSB module alike: the split is by kind of fact,
    /// not by role — supply and market state come from `marktd`, contract state
    /// from `vertragd`. `None` leaves every contract fact unknown, and each
    /// decision that reaches one escalates.
    pub vertragd_url: Option<String>,
    pub vertragd_api_key: Option<SecretString>,
    /// See [`ProcessdState::msb_auto_accept`].
    pub msb_auto_accept: bool,
    /// See [`ProcessdState::esa_auto_accept`].
    pub esa_auto_accept: bool,
    /// See [`ProcessdState::esa_auto_reject`].
    pub esa_auto_reject: bool,
    /// See [`ProcessdState::esa_accept_after_bindungsfrist`].
    pub esa_accept_after_bindungsfrist: bool,
    /// EoG gap-closure automation (§36/§38 EnWG) — see `[eog]` in TOML.
    pub eog_auto_activate: bool,
    pub eog_default_transaktionsgrund: String,
    pub eog_warn_days_before_expiry: u32,
    pub eog_notify_webhook_url: Option<String>,
    pub eog_notify_webhook_secret: Option<String>,
    /// Every operator MP-ID, for the read model's § 7a Abs. 5 EnWG evidence.
    /// Every affiliated Lieferant — `[identity] verbundene_lieferanten` and `lf_mp_ids`.
    pub verbundene_lieferanten: Vec<String>,
    /// `[obs]` — the read model's `de.mako.obs.*` producers.
    pub obs_outbound_url: Option<String>,
    pub obs_outbound_secret: Option<SecretString>,
    pub obs_worker: crate::config::ObsConfig,
    /// `[sperr]` — the ERP webhook the `de.mako.sperr.*` notices are delivered to.
    pub sperr_erp_webhook_url: Option<String>,
    pub sperr_erp_hmac_secret: Option<SecretString>,
    /// `[policy] msb_vorlauf_lesart` — the Sperrtermin reading an order view
    /// states its earliest date under.
    pub sperr_msb_vorlauf_lesart: mako_service::policy::Policy<crate::config::MsbVorlaufLesart>,
    pub oidc: OidcVerifier,
    pub cedar: Arc<CedarEnforcer>,
    /// MCP server auth config (API-key fallback + optional per-named-key identity).
    pub mcp: mako_service::mcp_auth::McpAuthConfig,
    /// `[subscriptions]` — the webhook endpoints the outbox fans out to.
    pub subscriptions: mako_service::subscriptions::SubscriptionsConfig,
}

// ── Router assembly ─────────────────────────────────────────────────────────────

/// Build the `processd` domain router and spawn its background workers.
///
/// The [`mako_service::run`] lifecycle owns the pool, migrations, infra routes
/// (health / metrics / trace), bind and graceful serve; this only assembles the
/// domain [`Router`], self-registers with `marktd`, and spawns the approval-queue
/// expiry + §38 EnWG Ersatzversorgung timer workers on `ctx.shutdown`.
pub async fn build_router(cfg: RunConfig, ctx: ServiceContext) -> anyhow::Result<Router> {
    let pool = ctx.pool().clone();

    info!("processd: running");

    let http = ctx.http.clone();

    // makod grants this key `ActOnBehalf`: a module's own answer is then the
    // system's act, and an approval names its person per dispatch
    // (`post_command_on_behalf`).
    let makod = MakodClient::new(&cfg.makod_url, cfg.makod_api_key.clone());

    // ── NB module state ───────────────────────────────────────────────────
    #[cfg(any(feature = "role-nb-strom", feature = "role-nb-gas"))]
    let nb_state: Option<Arc<NbState>> = {
        let nb_config = crate::nb_module::NbModuleConfig {
            marktd_url: cfg.marktd_url.clone(),
            marktd_api_key: cfg.marktd_api_key.clone(),
            identitaet: cfg.identitaet.clone(),
            verbundene_lieferanten: cfg.verbundene_lieferanten.iter().cloned().collect(),
            tenant: cfg.tenant.clone(),
            auto_accept: cfg.nb_auto_accept,
            gas_bearbeitungsfrist_wt: cfg.nb_gas_bearbeitungsfrist_wt,
        };
        let einsd = cfg.nb_einsd_url.as_ref().map(|url| {
            crate::einsd_client::EinsdClient::new(url, cfg.nb_einsd_api_key.clone(), http.clone())
        });
        Some(Arc::new(NbState {
            config: nb_config,
            einsd,
            reader: mako_markt::marktd_client::MarktdClient::new(
                &cfg.marktd_url,
                cfg.marktd_api_key.clone(),
                http.clone(),
            ),
            makod: makod.clone(),
            repo: PgAnmeldungRepository::new(pool.clone()),
            queue: PgApprovalQueue::new(pool.clone()),
            pending: crate::pg::abmeldeanfrage::PgAbmeldeanfrageRepository::new(pool.clone()),
        }))
    };

    // ── LF module state ───────────────────────────────────────────────────
    #[cfg(any(feature = "role-lf-strom", feature = "role-lf-gas"))]
    let lf_state: Option<Arc<LfState>> = {
        let lf_config = crate::lf_module::LfModuleConfig {
            marktd_url: cfg.marktd_url.clone(),
            marktd_api_key: cfg.marktd_api_key.clone(),
            vertragd_url: cfg.vertragd_url.clone(),
            vertragd_api_key: cfg.vertragd_api_key.clone(),
            identitaet: cfg.identitaet.clone(),
            tenant: cfg.tenant.clone(),
            auto_respond: cfg.lf_auto_respond,
            bilanzkreise: cfg.lf_bilanzkreise.clone(),
            grundversorgungs_netzgebiete: cfg.lf_grundversorgungs_netzgebiete.clone(),
            eog_auto_respond: cfg.lf_eog_auto_respond,
            eog_versorgungsart: cfg.lf_eog_versorgungsart.clone(),
            eog_abrechnungsintervall_monate: cfg.lf_eog_abrechnungsintervall_monate,
        };
        Some(Arc::new(LfState {
            config: lf_config,
            reader: mako_markt::marktd_client::MarktdClient::new(
                &cfg.marktd_url,
                cfg.marktd_api_key.clone(),
                http.clone(),
            ),
            makod: makod.clone(),
            queue: PgApprovalQueue::new(pool.clone()),
        }))
    };

    // ── Background: expire stale approval queue entries ───────────────────
    //
    // Deliberately not role-gated: the NB, LF and MSB modules all enqueue, so
    // every role build needs its entries to reach `Expired` — that status is the
    // operator's reconciliation surface.
    {
        let expiry_pool = pool.clone();
        let expiry_shutdown = ctx.shutdown.clone();
        let delivery_client = makod.clone();
        let tenant = cfg.tenant.clone();
        tokio::spawn(async move {
            let queue = PgApprovalQueue::new(expiry_pool.clone());
            #[cfg(feature = "role-nb-strom")]
            let automatic_notices =
                crate::pg::abmeldeanfrage::PgAbmeldeanfrageRepository::new(expiry_pool.clone());
            let mut interval = tokio::time::interval(Duration::from_secs(60));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    _ = interval.tick() => {
                        match queue.expire_stale().await {
                            Ok(n) if n > 0 => {
                                    // REGULATORY WARNING: an expired entry is a market
                                    // message whose *business* answer Frist has run out —
                                    // 24 h GPKE, 3/5/7/1 WT WiM, 10 WT GeLi Gas. (The
                                    // 45-minute APERAK clock is makod's.) Reconcile via
                                    // GET /api/v1/queue?status=Expired.
                                    tracing::warn!(
                                        expired = n,
                                        "processd: {n} approval queue entries expired past their \
                                         business answer Frist — operator must reconcile"
                                    );
                            }
                            Err(e) => {
                                tracing::warn!(error = %e, "processd: approval queue expiry failed");
                            }
                            _ => {}
                        }
                        tokio::select! {
                            _ = expiry_shutdown.cancelled() => break,
                            result = rest::recover_approved_notices(&queue, &expiry_pool, &tenant, &delivery_client) => {
                                if let Err(error) = result {
                                    tracing::warn!(%error, "processd: approval delivery sweep interrupted");
                                }
                            }
                        }
                        #[cfg(feature = "role-nb-strom")]
                        tokio::select! {
                            _ = expiry_shutdown.cancelled() => break,
                            result = crate::nb_module::recover_automatic_notices(
                                &automatic_notices, &tenant, &delivery_client
                            ) => {
                                if let Err(error) = result {
                                    tracing::warn!(%error, "processd: automatic incumbent notice sweep interrupted");
                                }
                            }
                        }
                    }
                    _ = expiry_shutdown.cancelled() => break,
                }
            }
        });
    }

    // ── Process read model ─────────────────────────────────────────────────
    //
    // § 7a Abs. 5 EnWG: the affiliated Lieferanten, the same list the NB
    // module decides on.
    let obs_state = crate::obs::project::ObsState {
        repo: crate::obs::pg::PgProcessProjectionRepository::new(pool.clone()),
        tenant: cfg.tenant.clone(),
        verbundene_lieferanten: Arc::new(cfg.verbundene_lieferanten.iter().cloned().collect()),
    };
    if let Some(outbound_url) = cfg.obs_outbound_url.clone() {
        use secrecy::ExposeSecret as _;
        let rt = crate::obs::worker::WorkerRuntime {
            pool: pool.clone(),
            client: Arc::new(http.clone()),
            outbound_url: Arc::new(outbound_url),
            outbound_secret: cfg
                .obs_outbound_secret
                .as_ref()
                .map(|s| mako_service::webhook::signing_key(s.expose_secret()))
                .transpose()?
                .map(Arc::from),
            tenant: cfg.tenant.clone(),
            deadline_sweep_secs: cfg.obs_worker.deadline_sweep_secs,
            deadline_warn_hours: cfg.obs_worker.deadline_warn_hours,
            parity_sweep_secs: cfg.obs_worker.parity_sweep_secs,
            parity_threshold_pp: cfg.obs_worker.parity_threshold_pp,
            parity_window_days: cfg.obs_worker.parity_window_days,
        };
        crate::obs::worker::spawn_deadline_sweep(rt.clone(), ctx.shutdown.clone());
        crate::obs::worker::spawn_parity_sweep(rt, ctx.shutdown.clone());
        info!("processd obs: de.mako.obs.* sweep producers started");
    } else {
        tracing::warn!(
            "processd obs: [obs] outbound_url not set — de.mako.obs.deadline.approaching and \
             de.mako.obs.stp.parity.alert producers are disabled"
        );
    }

    // What an order of the field owes makod is an outbox command committed with
    // its outcome; this delivers it.
    #[cfg(any(
        feature = "role-nb-strom",
        feature = "role-nb-gas",
        feature = "role-msb"
    ))]
    tokio::spawn(
        crate::makod_worker(
            pool.clone(),
            cfg.makod_url.clone(),
            cfg.makod_api_key.clone(),
        )
        .run(ctx.shutdown.clone()),
    );

    // ── Sperr-/Entsperrauftrag queue (NB role) ─────────────────────────────
    #[cfg(any(feature = "role-nb-strom", feature = "role-nb-gas"))]
    let sperr_extensions = {
        // A dead-lettered or overdue IFTSTA leaves the Lieferant waiting; this
        // announces it.
        tokio::spawn(crate::sperr::worker::run(
            pool.clone(),
            cfg.tenant.clone(),
            ctx.shutdown.clone(),
        ));
        // `sperr::events` enqueues into `event_outbox` inside the same
        // transaction as the state change; the subscription module below
        // delivers it to the ERP and every registered endpoint.
        if cfg.sperr_erp_webhook_url.is_none() {
            tracing::warn!(
                "processd sperr: no [sperr] erp_webhook_url — the de.mako.sperr.* notices reach \
                 only the endpoints registered at /api/v1/webhooks/endpoints"
            );
        }
        (
            axum::Extension(crate::sperr::Tenant(cfg.tenant.clone())),
            axum::Extension(crate::sperr::Lesart(cfg.sperr_msb_vorlauf_lesart)),
            axum::Extension(crate::sperr::Makod(makod.clone())),
        )
    };

    // ── Webhook subscriptions on `event_outbox` ────────────────────────────
    //
    // Every plain CloudEvent processd commits fans out to the endpoints an
    // operator registers and to the endpoint `default`, `[sperr]
    // erp_webhook_url`. Rows enqueued for a named target (the §38 EnWG notice,
    // `EOG_NOTIFY_TARGET`) and outbox commands (the IFTSTA 21039) are not
    // fanned out; their own workers above deliver them.
    let subs = mako_service::subscriptions::Subscriptions::new(
        pool.clone(),
        <crate::Processd as mako_service::Daemon>::NAME,
        cfg.tenant.clone(),
        cfg.subscriptions.clone(),
    )
    .with_default_endpoint(
        cfg.sperr_erp_webhook_url.clone(),
        cfg.sperr_erp_hmac_secret.clone(),
    );
    subs.spawn(ctx.shutdown.clone());

    // ── Assemble shared handler state ──────────────────────────────────────
    let marktd_for_state = Arc::new(mako_markt::marktd_client::MarktdClient::new(
        &cfg.marktd_url,
        cfg.marktd_api_key.clone(),
        mako_service::http::default_client(),
    ));
    let state = ProcessdState {
        inbound_secret: Arc::new(cfg.inbound_secret),
        #[cfg(any(feature = "role-nb-strom", feature = "role-nb-gas"))]
        nb: nb_state,
        #[cfg(any(feature = "role-lf-strom", feature = "role-lf-gas"))]
        lf: lf_state,
        makod: makod.clone(),
        tenant: cfg.tenant.clone(),
        identitaet: cfg.identitaet.clone(),
        marktd: marktd_for_state,
        msb_auto_accept: cfg.msb_auto_accept,
        esa_auto_accept: cfg.esa_auto_accept,
        esa_auto_reject: cfg.esa_auto_reject,
        esa_accept_after_bindungsfrist: cfg.esa_accept_after_bindungsfrist,
        vertragd_url: cfg.vertragd_url.clone(),
        vertragd_api_key: cfg.vertragd_api_key.clone(),
        pool: pool.clone(),
        #[cfg(any(feature = "role-nb-strom", feature = "role-nb-gas"))]
        eog: Arc::new(crate::eog_module::EogModuleConfig {
            auto_activate: cfg.eog_auto_activate,
            default_transaktionsgrund: cfg.eog_default_transaktionsgrund.clone(),
            warn_days_before_expiry: cfg.eog_warn_days_before_expiry,
            notify_webhook_url: cfg.eog_notify_webhook_url.clone(),
        }),
        #[cfg(any(feature = "role-nb-strom", feature = "role-nb-gas"))]
        neuanlage: Arc::new(crate::neuanlage_module::NeuanlageModuleConfig {
            identitaet: cfg.identitaet.clone(),
            tenant: cfg.tenant.clone(),
            auto_accept: cfg.nb_auto_accept,
        }),
        obs: obs_state.clone(),
        marktd_replay: mako_service::http::Upstream::new(
            "marktd",
            &cfg.marktd_url,
            Some(cfg.marktd_api_key.clone()),
            http.clone(),
        ),
    };

    // ── Background: E_0608 Neuanlage Prüflauf (daily) ─────────────────────
    //
    // A regulatory obligation, not housekeeping: GPKE Teil 2 Kap. 2.2.2 and
    // `E_0608` Prüfschritte 110/590 have the NB re-attempt identification of a
    // newly commissioned Marktlokation **every day** for 60 Werktage before it
    // may answer `A07` / `A16`. A pass that does not run is a Prüfung the NB
    // owes and did not make.
    #[cfg(any(feature = "role-nb-strom", feature = "role-nb-gas"))]
    {
        let pruflauf_pool = pool.clone();
        let pruflauf_makod = makod.clone();
        let pruflauf_cfg = crate::neuanlage_module::NeuanlageModuleConfig {
            identitaet: cfg.identitaet.clone(),
            tenant: cfg.tenant.clone(),
            auto_accept: cfg.nb_auto_accept,
        };
        let pruflauf_shutdown = ctx.shutdown.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(86_400));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    _ = interval.tick() => {
                        match crate::neuanlage_module::run_pruflauf(
                            &pruflauf_cfg, &pruflauf_pool, &pruflauf_makod,
                        ).await {
                            Ok(n) if n > 0 => tracing::info!(
                                evaluated = n,
                                "processd Neuanlage: E_0608 Prüflauf pass complete"
                            ),
                            Err(e) => tracing::warn!(
                                error = %e, "processd Neuanlage: Prüflauf pass failed"
                            ),
                            _ => {}
                        }
                    }
                    _ = pruflauf_shutdown.cancelled() => break,
                }
            }
        });
    }

    // ── Background: §38 EnWG Ersatzversorgung 3-month timer (daily) ────────
    #[cfg(any(feature = "role-nb-strom", feature = "role-nb-gas"))]
    {
        let timer_pool = pool.clone();
        let timer_cfg = crate::eog_module::EogModuleConfig {
            auto_activate: cfg.eog_auto_activate,
            default_transaktionsgrund: cfg.eog_default_transaktionsgrund.clone(),
            warn_days_before_expiry: cfg.eog_warn_days_before_expiry,
            notify_webhook_url: cfg.eog_notify_webhook_url.clone(),
        };
        let timer_tenant = cfg.tenant.clone();
        let timer_shutdown = ctx.shutdown.clone();
        if let Some(url) = cfg.eog_notify_webhook_url.clone() {
            tokio::spawn(
                mako_service::outbox::OutboxWorker::for_target(
                    pool.clone(),
                    crate::eog_module::EOG_NOTIFY_TARGET,
                    url,
                    cfg.eog_notify_webhook_secret
                        .clone()
                        .map(secrecy::SecretString::from),
                )
                .run(ctx.shutdown.clone()),
            );
        }
        tokio::spawn(async move {
            // First sweep shortly after startup, then daily.
            let mut interval = tokio::time::interval(Duration::from_secs(86_400));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    _ = interval.tick() => {
                        match crate::eog_module::sweep_ersatzversorgung_timer(
                            &timer_pool, &timer_cfg, &timer_tenant,
                        ).await {
                            Ok((warned, expired)) if warned + expired > 0 => {
                                tracing::warn!(
                                    warned, expired,
                                    "processd EoG: §38 timer sweep — operator review via \
                                     GET /api/v1/eog?status=expiring|expired"
                                );
                            }
                            Err(e) => tracing::warn!(error = %e, "processd EoG: timer sweep failed"),
                            _ => {}
                        }
                    }
                    _ = timer_shutdown.cancelled() => break,
                }
            }
        });
    }

    // ── Background: Prometheus gauge sampling ──────────────────────────────
    crate::metrics::spawn_sampler(pool.clone(), cfg.tenant.clone(), ctx.shutdown.clone());

    // ── MCP state ──────────────────────────────────────────────────────────
    let mcp_state = Arc::new(ProcessdMcpState {
        pool: pool.clone(),
        tenant: cfg.tenant.clone(),
        auth: mako_service::mcp_auth::McpAuth::from_auth_config_oidc(
            &cfg.mcp,
            cfg.oidc.clone(),
            Some(cfg.cedar.clone()),
            &cfg.tenant,
        ),
        makod: makod.clone(),
        makod_url: cfg.makod_url.clone(),
        makod_api_key: cfg.makod_api_key.clone(),
        policy: ctx.einrichtung.policy.clone(),
    });

    // ── Router ─────────────────────────────────────────────────────────────
    // Infra routes (`/health/live`, `/health/ready`, `/metrics`, trace) are
    // owned by `mako_service::run`. processd's own metrics register on the same
    // Prometheus registry (see `crate::metrics`), so they are served from that
    // one `/metrics` rather than a second endpoint of its own.
    let (api, doc) = crate::openapi::api(&subs).split_for_parts();
    let app = api
        .route("/webhook", post(handle_webhook))
        .with_state(state)
        .merge(crate::obs::router(obs_state))
        .merge(mako_service::openapi::serve_with_mcp(
            doc.clone(),
            include_str!("../mcp.snapshot.json"),
        ))
        // Read-only: GET /admin/einrichtung (Cedar `read-config`) and
        // GET /api/v1/policy (Cedar `read-policy`), from the boot report.
        .merge(mako_service::setup::router(ctx.einrichtung.clone()));
    #[cfg(any(
        feature = "role-nb-strom",
        feature = "role-nb-gas",
        feature = "role-msb"
    ))]
    let app = app.layer(axum::Extension(crate::feld::handlers::Tenant(
        cfg.tenant.clone(),
    )));
    // The Sperrauftrag routes read the tenant and the Sperrtermin reading.
    #[cfg(any(feature = "role-nb-strom", feature = "role-nb-gas"))]
    let app = app
        .layer(sperr_extensions.0)
        .layer(sperr_extensions.1)
        .layer(sperr_extensions.2);
    let app = app
        .layer(axum::Extension(mako_service::oidc::ExpectedTenant(
            cfg.tenant.clone(),
        )))
        .layer(axum::Extension(cfg.oidc.clone()))
        .layer(axum::Extension(cfg.cedar.clone()))
        .layer(axum::Extension(pool.clone()))
        .layer(axum::extract::DefaultBodyLimit::max(2 * 1024 * 1024));
    let mcp = crate::mcp_server::router(mcp_state, &app, &doc)?;
    Ok(app.merge(mcp))
}

// ── REST handlers ──────────────────────────────────────────────────────────────

/// The supply request bodies another service sends: `vertragd` builds its
/// Lieferbeginn, Lieferende and Kündigung tasks to these, and its contract test reads each
/// body through them as the handler's [`mako_service::Json`] does.
pub use rest::{
    EndSupplyGasRequest, EndSupplyRequest, KuendigungGasRequest, KuendigungRequest,
    StartSupplyGasRequest, StartSupplyRequest, transaktionsgruende_44001,
};

/// The Berlin business date captured for one submission.
#[derive(Clone, Copy)]
pub struct SubmissionDay(pub time::Date);

impl<S: Send + Sync> axum::extract::FromRequestParts<S> for SubmissionDay {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        _state: &S,
    ) -> Result<Self, Self::Rejection> {
        Ok(parts
            .extensions
            .get::<Self>()
            .copied()
            .unwrap_or_else(|| Self(mako_fristen::heute())))
    }
}

/// The `SG4 STS+7` DE 9013 codes `start-supply` admits — the 55001 column's
/// `E01` and `E03` (UTILMD AHB Strom 2.2 Kap. 8.2, S. 73).
pub const TRANSAKTIONSGRUENDE_55001: &[&str] = mako_gpke::lf_anmeldung::ANMELDUNG_GRUENDE;

pub(crate) mod rest {
    use std::sync::Arc;

    use axum::{
        Extension,
        extract::{Path, State},
        http::StatusCode,
        response::IntoResponse,
    };
    use mako_service::{ApiError, ApiResult, Json};

    use mako_service::{cedar::CedarEnforcer, oidc::Claims};
    use sqlx::PgPool;

    use crate::{
        pg::{PgAnmeldungRepository, PgApprovalQueue},
        server::ProcessdState,
    };

    // ── Request bodies ────────────────────────────────────────────────────────
    //
    // Each body is a typed struct read through `mako_service::Json`, which
    // refuses a key the struct does not declare: a misspelt `malo_id` is a 422
    // naming the key, never a request read as if the field were absent. A
    // mandatory field is a non-`Option`, so leaving it out is serde's 422; an
    // empty string is the handler's `MISSING_*` refusal.

    /// `PUT /api/v1/neuanlage/{id}/identifikation`.
    #[derive(Debug, serde::Deserialize, utoipa::ToSchema)]
    pub struct NeuanlageIdentifikationRequest {
        /// The Marktlokation the NB identified for this Neuanlage.
        pub malo_id: String,
        /// Findings for the identified location from the NB’s records.
        pub inspection: Option<crate::pg::NeuanlageInspection>,
    }

    /// `POST /api/v1/start-supply` — GPKE Lieferbeginn (Strom, 55001).
    ///
    /// The Lieferant's contract facts the Anmeldung carries (UTILMD AHB Strom
    /// 2.2 Kap. 8.2), each Muss there. The Kunde's are `Option` so that the
    /// handler names every missing one in one `422`
    /// (`ANMELDEDATEN_UNVOLLSTAENDIG`) instead of serde naming the first.
    #[derive(Debug, serde::Deserialize)]
    pub struct StartSupplyRequest {
        /// 11-digit Strom Marktlokations-ID.
        pub malo_id: String,
        /// Lieferbeginn, ISO-8601 date (`YYYY-MM-DD`).
        pub lieferbeginn_datum: String,
        /// `SG4 STS+7` DE 9013 — `E01` Ein-/Auszug (Umzug) or `E03` Wechsel,
        /// the two codes the 55001 column admits (UTILMD AHB Strom 2.2
        /// Kap. 8.2, S. 73), else `TRANSAKTIONSGRUND_UNZULAESSIG`.
        pub transaktionsgrund: String,
        /// `SG8 SEQ+Z79` Bilanzkreis; falls back to the single `standard`
        /// entry of the Strom fallback row of `[[lf.bilanzkreise]]`.
        #[serde(default)]
        pub bilanzkreis: Option<String>,
        /// `SG8 SEQ+Z01 SG10 CCI+++Z15`/`Z18` — Haushaltskunde gem. EnWG (S. 83).
        #[serde(default)]
        pub haushaltskunde: Option<bool>,
        /// `SG8 SEQ+Z75 SG10 CCI+Z61` Grundlage nach EnFG — `ZF9`, `ZG0`,
        /// `ZG1` (S. 85).
        #[serde(default)]
        pub enfg_grundlage: Option<String>,
        /// `SG10 CAV` Grund der Privilegierung nach EnFG, beside `ZF9` only.
        #[serde(default)]
        pub enfg_grund: Option<String>,
        /// `SG12 NAD+Z09` Kunde des LF with his `NAD+Z04`
        /// Korrespondenzanschrift (S. 86).
        #[serde(default)]
        pub kunde: Option<mako_markt::utilmd_stammdaten::Kunde>,
    }

    /// `POST /api/v1/start-supply-gas` — GeLi Gas Lieferbeginn (44001).
    ///
    /// The Lieferant's contract facts the Anmeldung NN carries (UTILMD AHB Gas
    /// 1.2 Kap. 5.6), each Muss there. They are `Option` so that the handler
    /// names every missing one in one `422` (`ANMELDEDATEN_UNVOLLSTAENDIG`)
    /// instead of serde naming the first; only the Bilanzkreis has a source
    /// beside the request.
    #[derive(Debug, serde::Deserialize)]
    pub struct StartSupplyGasRequest {
        /// Gas-MaLo-ID — `SG5 LOC+172`.
        pub malo_id: String,
        /// Lieferbeginn, `YYYYMMDD` (gesetzliche deutsche Zeit).
        pub process_date: String,
        /// `SG4 STS+7` DE 9013 — a code the 44001 column admits (`E01`
        /// Ein-/Auszug, `E02` Einzug in Neuanlage, `E03` Wechsel, `ZD2`
        /// Lieferbeginn und Abmeldung aus der Ersatzversorgung).
        #[serde(default)]
        pub transaktionsgrund: Option<String>,
        /// `SG10 CCI+Z19` Bilanzkreis; falls back to the single `standard`
        /// entry of the Gas fallback row of `[[lf.bilanzkreise]]`.
        #[serde(default)]
        pub bilanzkreis: Option<String>,
        /// `SG6 DTM+Z20` Abrechnungsintervall des LF in Monaten (1, 3, 6, 12).
        #[serde(default)]
        pub abrechnungsintervall_monate: Option<u8>,
        /// `SG10 CCI+++Z15`/`Z18` — Haushaltskunde gem. EnWG.
        #[serde(default)]
        pub haushaltskunde: Option<bool>,
        /// `SG10 CAV+Z74` Netznutzungsvertrag.
        #[serde(default)]
        pub netznutzungsvertrag: Option<mako_markt::utilmd_stammdaten::Netznutzungsvertrag>,
        /// `SG10 CAV+Z73` Zahlung der Netznutzung.
        #[serde(default)]
        pub netznutzung_zahler: Option<mako_markt::utilmd_stammdaten::NetznutzungZahler>,
        /// `SG9 QTY+Z16` Gemeinderabatt in Prozent.
        #[serde(default)]
        pub gemeinderabatt_prozent: Option<rust_decimal::Decimal>,
        /// `SG12 NAD+Z09` Kunde des LF with his `NAD+Z04`
        /// Korrespondenzanschrift.
        #[serde(default)]
        pub kunde: Option<mako_markt::utilmd_stammdaten::Kunde>,
        /// `SG12 NAD+Z05` Name und Adresse für die Ablesekarte.
        #[serde(default)]
        pub ablesekarte: Option<mako_markt::utilmd_stammdaten::Kunde>,
    }

    /// `POST /api/v1/end-supply` — GPKE Lieferende (Strom, 55004).
    #[derive(Debug, serde::Deserialize, utoipa::ToSchema)]
    pub struct EndSupplyRequest {
        /// 11-digit Strom Marktlokations-ID.
        pub malo_id: String,
        /// `SG4 DTM+93`, ISO-8601 date: the day the supply ends at its
        /// Tagesbeginn, one after the last supplied day.
        pub lieferende_datum: String,
        /// `SG4 STS+7` DE 9013 — Muss on the Abmeldung 55004 (UTILMD AHB Strom
        /// 2.2 Kap. 5.4); makod holds it against the column's codes. The
        /// Lokationsart Ergänzung is the MaLo's own, which makod reads.
        pub transaktionsgrund: String,
    }

    /// `POST /api/v1/end-supply-gas` — GeLi Gas Lieferende (44004).
    ///
    /// The fields `makod`'s `geli.lieferende.anmelden` reads
    /// (`mako_markt::commands::GeliLieferendeAnmelden`): the Marktlokation, the
    /// `YYYYMMDD` `process_date` and the Transaktionsgrund the 44004 column makes
    /// Muss (`SG4 STS+7`, UTILMD AHB Gas 1.2 Kap. 5.5).
    #[derive(Debug, serde::Deserialize, utoipa::ToSchema)]
    pub struct EndSupplyGasRequest {
        /// Gas-MaLo-ID — `SG5 LOC+172`.
        pub malo_id: String,
        /// `SG4 DTM+93`, `YYYYMMDD`: the day the supply ends at its
        /// Tagesbeginn (06:00), one after the last supplied Gastag.
        pub process_date: String,
        /// `SG4 STS+7` DE 9013 — makod holds it against the column's codes.
        pub transaktionsgrund: String,
    }

    /// `POST /api/v1/kuendigung` — the Kündigung 55016, LFN → LFA (GPKE Teil 2
    /// Kap. 1.2).
    #[derive(Debug, serde::Deserialize, utoipa::ToSchema)]
    pub struct KuendigungRequest {
        /// 11-digit Strom Marktlokations-ID — the only identification the
        /// 55016 carries (GPKE Teil 2 Kap. 1.2.2 Nr. 1, S. 9).
        pub malo_id: String,
        /// The previous supplier's MP-ID — `NAD+MR`.
        pub lfa_mp_id: String,
        /// „Ende zum", ISO-8601 date — `SG4 DTM+93`: the day the contract ends
        /// at its Tagesbeginn, one after its last day.
        pub kuendigung_datum: String,
    }

    /// `POST /api/v1/kuendigung-gas` — the Kündigung 44016, LFN → LFA (GeLi
    /// Gas Anlage Kap. 3.1). The body `makod`'s `geli.kuendigung.anmelden`
    /// reads (`mako_markt::commands::GeliKuendigungAnmelden`).
    #[derive(Debug, serde::Deserialize, utoipa::ToSchema)]
    pub struct KuendigungGasRequest {
        /// Gas-MaLo-ID — `SG5 LOC+172`.
        pub malo_id: String,
        /// The previous supplier's MP-ID — `NAD+MR`.
        pub lfa_mp_id: String,
        /// „Ende zum", `YYYYMMDD` — `SG4 DTM+93`: the day the contract ends at
        /// its Tagesbeginn, one after its last day.
        pub process_date: String,
    }

    /// Authorize `action` for the caller, or produce the `403`.
    ///
    /// processd does not merely report decisions, it makes them: approving a
    /// queue entry dispatches the market answer, and `start-supply` /
    /// `end-supply` commit the operator to a market position. Every route below
    /// therefore takes a `Claims` extractor (which is what authenticates the
    /// request — there is no global auth middleware) and passes through here.
    fn authorize(
        enforcer: &CedarEnforcer,
        claims: &Claims,
        action: &'static str,
        tenant: &str,
    ) -> ApiResult<()> {
        enforcer
            .check(&claims.principal(), action, tenant)
            .map_err(|_| ApiError::forbidden(format!("{action} denied for this principal")))
    }

    /// A `422` whose `code` names the refusal for a machine reader, beside the
    /// sentence for a human one.
    fn refuse(code: &'static str, detail: impl Into<String>) -> ApiError {
        refuse_with(code, detail, serde_json::json!({}))
    }

    fn require_supply_malo(value: &str) -> ApiResult<()> {
        if value.is_empty() {
            return Err(refuse("MISSING_MALO_ID", "malo_id is required"));
        }
        value
            .parse::<mako_markt::domain::MaloId>()
            .map(|_| ())
            .map_err(|e| refuse("INVALID_MALO_ID", format!("Invalid malo_id: {e}")))
    }

    /// [`refuse`] with further machine-readable keys beside `code`.
    fn refuse_with(
        code: &'static str,
        detail: impl Into<String>,
        mut extra: serde_json::Value,
    ) -> ApiError {
        if let Some(obj) = extra.as_object_mut() {
            obj.insert("code".into(), code.into());
        }
        ApiError::unprocessable_with(detail, extra)
    }

    /// What an NB route answers in a build without the NB role: `501`, because
    /// the route exists and this build does not serve it — a retry against the
    /// same build cannot succeed, and a `404` would read as a missing record.
    ///
    /// The route stays mounted so the Cedar decision is still the first answer
    /// a caller gets; past it, the build has nothing to serve.
    #[cfg(not(any(feature = "role-nb-strom", feature = "role-nb-gas")))]
    fn nb_role_not_compiled_in() -> ApiError {
        tracing::debug!("processd: NB route called in a build without the NB role");
        ApiError::not_implemented(
            "this processd build carries no NB role (role-nb-strom / role-nb-gas); \
             the route answers only in an NB build",
        )
    }

    /// The principal to record as the deciding operator.
    ///
    /// § 20 Abs. 1 EnWG parity evidence and the GoBD trail both need to say
    /// *who* decided, so this is the principal's `sub`, never a fixed label.
    /// Who this queue decision is recorded against.
    ///
    /// Always the authenticated principal. When the request also asserts an
    /// `X-Decided-By` — which processd's own MCP surface sets from the identity
    /// its middleware verified, because an MCP tool body cannot read the token
    /// itself — both are recorded, as `asserted (via principal)`.
    ///
    /// Recording **both** is what makes the assertion safe to honour without a
    /// separate on-behalf-of grant: the route already requires `decide-queue`,
    /// so the header cannot widen anyone's authority, and because the
    /// authenticated principal is never dropped, an operator cannot use it to
    /// attribute their own decision to somebody else. Replacing the principal
    /// with the assertion is what would make this forgeable.
    ///
    /// A duplicated header is an error, not a first-wins: two values mean two
    /// claims about who decided, and this is § 20 Abs. 1 EnWG parity evidence.
    fn decided_by(claims: &Claims, headers: &axum::http::HeaderMap) -> String {
        let principal = claims.principal().sub;
        match mako_service::headers::single_str(headers, "X-Decided-By") {
            Ok(Some(asserted)) if !asserted.trim().is_empty() => {
                format!("{} (via {principal})", asserted.trim())
            }
            _ => principal,
        }
    }

    /// Turn a failed `makod` command dispatch into an [`ApiError`].
    ///
    /// A `MakodConflict` (makod's `invalid_state` — the command is not legal in
    /// the process's current state) is a caller error at 409: repeating it will
    /// fail identically, and callers such as `vertragd` retry on 5xx, so
    /// reporting it as a gateway failure would earn three pointless retries and
    /// a component parked in `ANGELEGT` with a misleading "processd
    /// unreachable" trail. A `MakodRefused` is the caller's to correct, at 422
    /// with makod's words. Everything else is `makod` failing, a 502 whose
    /// text is logged and not echoed.
    pub(crate) fn makod_dispatch_error(e: mako_markt::error::MdmError) -> ApiError {
        match e {
            mako_markt::error::MdmError::MakodConflict { kind, detail } => {
                ApiError::conflict(format!("makod refused the command ({kind}): {detail}"))
            }
            e @ mako_markt::error::MdmError::MakodRefused { .. } => {
                let code = e.error_code();
                ApiError::unprocessable(e.to_string()).with_code(code)
            }
            other => ApiError::upstream("makod", anyhow::Error::new(other)),
        }
    }

    /// `POST /api/v1/obs/rebuild` — replay `marktd`'s event feed into the
    /// process read model through the projection function the webhook calls.
    ///
    /// Runs inline and answers with what it read; the projection is idempotent,
    /// so a rebuild interrupted by a dropped connection is finished by sending
    /// it again.
    #[utoipa::path(
        post,
        path = "/api/v1/obs/rebuild",
        tag = "obs",
        responses(
            (status = 200, description = "What the rebuild read, and the oldest event marktd's retention still held", body = serde_json::Value),
            (status = 403, description = "Cedar `rebuild-projection` refused", body = ApiError),
            (status = 502, description = "marktd's event feed did not answer", body = ApiError),
        ),
    )]
    pub async fn rebuild_projection(
        State(state): State<ProcessdState>,
        Extension(enforcer): Extension<Arc<CedarEnforcer>>,
        claims: Claims,
    ) -> ApiResult<Json<serde_json::Value>> {
        authorize(&enforcer, &claims, "rebuild-projection", &state.tenant)?;
        let report = crate::obs::rebuild::rebuild(
            &state.obs,
            &state.marktd_replay,
            crate::obs::rebuild::PAGE_LIMIT,
        )
        .await
        .map_err(|e| match e {
            crate::obs::rebuild::RebuildError::Upstream(_) => ApiError::upstream("marktd", e),
            other => ApiError::internal(other),
        })?;
        Ok(Json(serde_json::json!({ "rebuilt": report })))
    }

    #[utoipa::path(
        get,
        path = "/api/v1/decisions",
        tag = "decisions",
        extensions(("x-mcp" = json!({"tool":"list_decisions","level":"read","manual":true}))),
        responses(
            (status = 200, description = "The latest NB Anmeldung decisions", body = serde_json::Value),
            (status = 403, description = "Cedar `read-decisions` refused", body = ApiError),
        ),
    )]
    pub async fn list_decisions(
        State(state): State<ProcessdState>,
        Extension(pool): Extension<PgPool>,
        Extension(enforcer): Extension<Arc<CedarEnforcer>>,
        claims: Claims,
    ) -> ApiResult<Json<serde_json::Value>> {
        authorize(&enforcer, &claims, "read-decisions", &state.tenant)?;
        let repo = PgAnmeldungRepository::new(pool);
        let records = repo
            .list(&state.tenant, 100)
            .await
            .map_err(ApiError::internal)?;
        Ok(Json(
            serde_json::to_value(records).map_err(ApiError::internal)?,
        ))
    }

    /// `GET /api/v1/klaerfaelle` — the open Klärfälle, the earliest due date
    /// first (`crate::klaerfall`).
    #[utoipa::path(
        get,
        path = "/api/v1/klaerfaelle",
        tag = "klaerfaelle",
        params(crate::klaerfall::ListKlaerfaelleParams),
        extensions(("x-mcp" = json!({"tool":"list_klaerfaelle","level":"read","manual":true}))),
        responses(
            (status = 200, description = "Role-visible open cases a page at a time (`nach` = the previous page's `weiter`), or the original case of the requested process", body = serde_json::Value),
            (status = 400, description = "Invalid case-list query", body = ApiError),
            (status = 403, description = "Cedar `read-case` refused", body = ApiError),
        ),
    )]
    pub async fn list_klaerfaelle(
        State(state): State<ProcessdState>,
        Extension(pool): Extension<PgPool>,
        Extension(enforcer): Extension<Arc<CedarEnforcer>>,
        claims: Claims,
        query: Result<
            axum::extract::Query<crate::klaerfall::ListKlaerfaelleParams>,
            axum::extract::rejection::QueryRejection,
        >,
    ) -> ApiResult<Json<crate::klaerfall::Klaerfaelle>> {
        authorize(&enforcer, &claims, "read-case", &state.tenant)?;
        let axum::extract::Query(q) = query.map_err(|_| {
            ApiError::bad_request("invalid case filter").with_code("invalid_case_filter")
        })?;
        // Kept to the caller's own Marktrollen: an LF reads no case
        // of the NB side.
        crate::klaerfall::list(
            &pool,
            &state.tenant,
            &claims.principal().roles,
            &q,
            time::OffsetDateTime::now_utc(),
        )
        .await
        .map(Json)
        .map_err(|e| match e {
            crate::klaerfall::ListError::Cursor => {
                ApiError::bad_request(e.to_string()).with_code("invalid_case_filter")
            }
            crate::klaerfall::ListError::Database(e) => ApiError::internal(e),
        })
    }

    /// Reconstruct the NB's reply evidence as it was observable at the requested instant.
    #[utoipa::path(get,path="/api/v1/switches/{id}/briefing",tag="nb",
        params(("id"=String,Path,description="Original Anmeldung process UUID"),("as_of"=String,Query,description="RFC 3339 observation cutoff")),
        extensions(("x-mcp" = json!({"tool":"get_switch_briefing","level":"read","manual":true}))),
        responses((status=200,description="NB inquiry evidence visible at the cutoff",body=crate::briefing::CaseBriefing),(status=404,description="No visible inquiry at that instant",body=ApiError)))]
    pub async fn get_switch_briefing(
        State(state): State<ProcessdState>,
        Extension(enforcer): Extension<Arc<CedarEnforcer>>,
        claims: Claims,
        Path(id): Path<String>,
        query: Result<
            axum::extract::Query<crate::briefing::AsOf>,
            axum::extract::rejection::QueryRejection,
        >,
    ) -> ApiResult<Json<crate::briefing::CaseBriefing>> {
        authorize(&enforcer, &claims, "read-case", &state.tenant)?;
        let as_of = query
            .map_err(|_| {
                ApiError::bad_request("as_of must be an RFC 3339 instant")
                    .with_code("invalid_as_of")
            })?
            .as_of;
        Ok(Json(
            crate::briefing::read(
                &state.pool,
                &state.tenant,
                &claims.principal().roles,
                case_id(&id)?,
                as_of,
            )
            .await?,
        ))
    }

    /// The body of `POST /api/v1/klaerfaelle/{id}/assign`.
    #[derive(Debug, serde::Deserialize, utoipa::ToSchema)]
    #[serde(deny_unknown_fields)]
    pub struct AssignKlaerfallRequest {
        /// Who takes the case; absent or null releases it.
        #[serde(default)]
        pub assignee: Option<String>,
    }

    /// The body of `POST /api/v1/klaerfaelle/{id}/resolve`.
    #[derive(Debug, serde::Deserialize, utoipa::ToSchema)]
    #[serde(deny_unknown_fields)]
    pub struct ResolveKlaerfallRequest {
        /// Why the case closes without a market message.
        pub begruendung: String,
    }

    /// The body of `POST /api/v1/klaerfaelle/{id}/dispatch`.
    #[derive(Debug, Default, serde::Deserialize, serde::Serialize)]
    #[serde(deny_unknown_fields)]
    pub struct DispatchKlaerfallRequest {
        /// The command to send; absent sends the case's proposal. Another
        /// command of the allowed set needs `begruendung`.
        #[serde(default)]
        pub befehl: Option<String>,
        /// The reason for sending another command than the proposal.
        #[serde(default)]
        pub begruendung: Option<String>,
        /// What the decision states beside the Freigabe's frozen answer — the
        /// body the approve/reject routes read.
        #[serde(default)]
        pub antwort: crate::pg::approval::OperatorAnswer,
    }

    fn case_id(id: &str) -> ApiResult<uuid::Uuid> {
        id.parse()
            .map_err(|_| ApiError::bad_request("the Klärfall id is not a UUID"))
    }

    /// The case the caller may read, or `404` — another role's case reads as
    /// absent.
    async fn visible_case(
        pool: &PgPool,
        tenant: &str,
        id: uuid::Uuid,
        claims: &Claims,
    ) -> ApiResult<crate::klaerfall::KlaerfallAkte> {
        crate::klaerfall::get(
            pool,
            tenant,
            id,
            &claims.principal().roles,
            time::OffsetDateTime::now_utc(),
            None,
        )
        .await
        .map_err(ApiError::internal)?
        .ok_or(ApiError::NotFound)
    }

    fn case_closed(akte: &crate::klaerfall::KlaerfallAkte) -> ApiError {
        if let Some(id) = akte.klaerfall.delivery_approval_id {
            return ApiError::conflict_with(
                "approval_delivery_pending",
                "approved delivery is pending",
                serde_json::json!({"approval_id": id}),
            );
        }
        ApiError::conflict_with(
            "case_closed",
            format!(
                "Klärfall {} is {}",
                akte.klaerfall.id,
                akte.klaerfall.zustand.as_str()
            ),
            serde_json::json!({
                "zustand": akte.klaerfall.zustand,
                "decided_by": akte.klaerfall.decided_by,
            }),
        )
    }

    /// `GET /api/v1/klaerfaelle/{id}` — one case with its history.
    #[utoipa::path(
        get,
        path = "/api/v1/klaerfaelle/{id}",
        tag = "klaerfaelle",
        params(("id" = String, Path, description = "The Klärfall id (UUID)")),
        extensions(("x-mcp" = json!({"tool":"get_klaerfall","level":"read","manual":true}))),
        responses(
            (status = 200, description = "The case with its history", body = serde_json::Value),
            (status = 403, description = "Cedar `read-case` refused", body = ApiError),
            (status = 404, description = "No such case the caller may read", body = ApiError),
        ),
    )]
    pub async fn get_klaerfall(
        State(state): State<ProcessdState>,
        Extension(pool): Extension<PgPool>,
        Extension(enforcer): Extension<Arc<CedarEnforcer>>,
        claims: Claims,
        Path(id): Path<String>,
    ) -> ApiResult<Json<crate::klaerfall::KlaerfallAkte>> {
        authorize(&enforcer, &claims, "read-case", &state.tenant)?;
        let id = case_id(&id)?;
        let case = crate::klaerfall::get(
            &pool,
            &state.tenant,
            id,
            &claims.principal().roles,
            time::OffsetDateTime::now_utc(),
            Some(&state.makod),
        )
        .await
        .map_err(ApiError::internal)?
        .ok_or(ApiError::NotFound)?;
        Ok(Json(case))
    }

    /// `POST /api/v1/klaerfaelle/{id}/assign` — take the case, or release it;
    /// journaled against the authenticated principal.
    #[utoipa::path(
        post,
        path = "/api/v1/klaerfaelle/{id}/assign",
        tag = "klaerfaelle",
        params(("id" = String, Path, description = "The Klärfall id (UUID)")),
        request_body = AssignKlaerfallRequest,
        extensions(("x-mcp" = json!({"tool":"assign_klaerfall","level":"act-with-approval"}))),
        responses(
            (status = 200, description = "The case", body = serde_json::Value),
            (status = 403, description = "Cedar `assign-case` refused", body = ApiError),
            (status = 404, description = "No such case the caller may read", body = ApiError),
            (status = 409, description = "`case_closed`", body = ApiError),
        ),
    )]
    pub async fn assign_klaerfall(
        State(state): State<ProcessdState>,
        Extension(pool): Extension<PgPool>,
        Extension(enforcer): Extension<Arc<CedarEnforcer>>,
        claims: Claims,
        headers: axum::http::HeaderMap,
        Path(id): Path<String>,
        Json(body): Json<AssignKlaerfallRequest>,
    ) -> ApiResult<Json<crate::klaerfall::KlaerfallAkte>> {
        authorize(&enforcer, &claims, "assign-case", &state.tenant)?;
        let id = case_id(&id)?;
        let akte = visible_case(&pool, &state.tenant, id, &claims).await?;
        let assignee = body
            .assignee
            .as_deref()
            .map(str::trim)
            .filter(|a| !a.is_empty());
        if !crate::klaerfall::assign(
            &pool,
            &state.tenant,
            id,
            assignee,
            &decided_by(&claims, &headers),
        )
        .await
        .map_err(ApiError::internal)?
        {
            return Err(case_closed(&akte));
        }
        Ok(Json(visible_case(&pool, &state.tenant, id, &claims).await?))
    }

    /// `POST /api/v1/klaerfaelle/{id}/resolve` — close the case without a
    /// market message; the reason is required and journaled.
    #[utoipa::path(
        post,
        path = "/api/v1/klaerfaelle/{id}/resolve",
        tag = "klaerfaelle",
        params(("id" = String, Path, description = "The Klärfall id (UUID)")),
        request_body = ResolveKlaerfallRequest,
        extensions(("x-mcp" = json!({"tool":"resolve_klaerfall","level":"act-with-approval"}))),
        responses(
            (status = 200, description = "The closed case", body = serde_json::Value),
            (status = 403, description = "Cedar `resolve-case` refused", body = ApiError),
            (status = 404, description = "No such case the caller may read", body = ApiError),
            (status = 409, description = "`case_closed`", body = ApiError),
            (status = 422, description = "`begruendung_required`", body = ApiError),
        ),
    )]
    pub async fn resolve_klaerfall(
        State(state): State<ProcessdState>,
        Extension(pool): Extension<PgPool>,
        Extension(enforcer): Extension<Arc<CedarEnforcer>>,
        claims: Claims,
        headers: axum::http::HeaderMap,
        Path(id): Path<String>,
        Json(body): Json<ResolveKlaerfallRequest>,
    ) -> ApiResult<Json<crate::klaerfall::KlaerfallAkte>> {
        authorize(&enforcer, &claims, "resolve-case", &state.tenant)?;
        let id = case_id(&id)?;
        let begruendung = body.begruendung.trim();
        if begruendung.is_empty() {
            return Err(refuse(
                "begruendung_required",
                "a case closed without a market message needs a begruendung",
            ));
        }
        let akte = visible_case(&pool, &state.tenant, id, &claims).await?;
        if !crate::klaerfall::resolve(
            &pool,
            &state.tenant,
            id,
            begruendung,
            &decided_by(&claims, &headers),
        )
        .await
        .map_err(ApiError::internal)?
        {
            return Err(case_closed(&akte));
        }
        Ok(Json(visible_case(&pool, &state.tenant, id, &claims).await?))
    }

    /// `POST /api/v1/klaerfaelle/{id}/dispatch` — „korrigieren & senden".
    ///
    /// Sends the case's correcting command ([`crate::klaerfall::korrektur`])
    /// through the Freigabe decision path: a pending Freigabe is decided by the
    /// approve/reject route itself; an answer the counterparty refused is
    /// re-sent from the decided Freigabe with the same checks —
    /// `decision_body`, the code against the tree, the body shown, and makod's
    /// pre-send check, whose refusal comes back in place. Another command than
    /// the proposal needs a `begruendung`; a command outside the Freigabe's
    /// approve/reject pair is refused. The caller needs `dispatch-case` and the
    /// command's own authority — `decide-queue` in the Marktrolle the Freigabe
    /// owes the answer as. The proposal, the command sent and the reason are
    /// journaled against the authenticated principal.
    #[utoipa::path(
        post,
        path = "/api/v1/klaerfaelle/{id}/dispatch",
        tag = "klaerfaelle",
        params(("id" = String, Path, description = "The Klärfall id (UUID)")),
        request_body = serde_json::Value,
        extensions(("x-mcp" = json!({"tool":"dispatch_klaerfall","level":"act-with-approval"}))),
        responses(
            (status = 200, description = "The case after the correcting command went out", body = serde_json::Value),
            (status = 403, description = "Cedar `dispatch-case` or `decide-queue` refused", body = ApiError),
            (status = 404, description = "No such case the caller may read", body = ApiError),
            (status = 409, description = "`case_closed`", body = ApiError),
            (status = 422, description = "A refusal naming the rule that decided (`no_correction`, makod's pre-send check)", body = ApiError),
            (status = 502, description = "makod did not answer", body = ApiError),
        ),
    )]
    pub async fn dispatch_klaerfall(
        State(state): State<ProcessdState>,
        Extension(pool): Extension<PgPool>,
        Extension(enforcer): Extension<Arc<CedarEnforcer>>,
        claims: Claims,
        headers: axum::http::HeaderMap,
        Path(id): Path<String>,
        Json(body): Json<DispatchKlaerfallRequest>,
    ) -> ApiResult<axum::response::Response> {
        use axum::response::IntoResponse as _;
        authorize(&enforcer, &claims, "dispatch-case", &state.tenant)?;
        // The request a key is bound to: the case and the body as read.
        let request = serde_json::to_vec(&body).map_err(ApiError::internal)?;
        let scope = format!("klaerfall/{id}/dispatch");
        Ok(
            crate::idempotency::once(&pool, &state.tenant, &headers, &scope, &request, || async {
                dispatch_klaerfall_once(
                    &state,
                    pool.clone(),
                    &enforcer,
                    &claims,
                    &headers,
                    &id,
                    body,
                )
                .await
                .into_response()
            })
            .await,
        )
    }

    /// One dispatch of a Klärfall, after `dispatch-case` was checked.
    async fn dispatch_klaerfall_once(
        state: &ProcessdState,
        pool: PgPool,
        enforcer: &Arc<CedarEnforcer>,
        claims: &Claims,
        headers: &axum::http::HeaderMap,
        id: &str,
        body: DispatchKlaerfallRequest,
    ) -> ApiResult<Json<crate::klaerfall::KlaerfallAkte>> {
        let id = case_id(id)?;
        let akte = visible_case(&pool, &state.tenant, id, claims).await?;
        if akte.klaerfall.zustand != crate::klaerfall::Zustand::Open
            || akte.klaerfall.delivery_approval_id.is_some()
        {
            return Err(case_closed(&akte));
        }
        let befehl = crate::klaerfall::waehle_befehl(
            akte.klaerfall.korrektur.as_ref(),
            body.befehl.as_deref(),
            body.begruendung.as_deref(),
        )
        .map_err(|r| refuse(r.code(), r.to_string()))?;
        let Some(entry) = crate::klaerfall::freigabe(&pool, &state.tenant, id)
            .await
            .map_err(ApiError::internal)?
        else {
            return Err(refuse(
                "no_correction",
                crate::klaerfall::DispatchRefusal::NoCorrection.to_string(),
            ));
        };
        // The command's own authority: deciding a Freigabe, in the role the
        // answer is owed as.
        authorize(enforcer, claims, "decide-queue", &state.tenant)?;
        if !crate::klaerfall::darf_senden(&claims.principal().roles, entry.marktrolle.as_deref()) {
            return Err(ApiError::forbidden(format!(
                "{befehl} is answered as {}; the caller does not hold that role",
                entry.marktrolle.as_deref().unwrap_or("a market role")
            )));
        }
        let vorgeschlagen = akte
            .klaerfall
            .korrektur
            .as_ref()
            .map_or_else(|| befehl.clone(), |k| k.befehl.clone());
        let begruendung = body
            .begruendung
            .as_deref()
            .map(str::trim)
            .filter(|b| !b.is_empty());
        let by = decided_by(claims, headers);
        let approve = entry.approve_command.as_deref() == Some(befehl.as_str());

        if entry.dispatch_due_at.is_some()
            || (entry.status != crate::pg::approval::QueueStatus::Pending
                && !akte
                    .klaerfall
                    .origins
                    .iter()
                    .any(|origin| origin == crate::klaerfall::Herkunft::Aperak.as_str()))
        {
            return Err(super::unclaimable(entry.id, Some(&entry)));
        }

        // A pending Freigabe is decided by its own route, which closes the
        // case with the journal.
        if entry.status == crate::pg::approval::QueueStatus::Pending {
            let antwort = serde_json::to_vec(&body.antwort).map_err(ApiError::internal)?;
            decide_queue_entry(
                state,
                claims,
                pool.clone(),
                &entry.id.to_string(),
                Entscheidung {
                    approve,
                    decided_by: &by,
                    body: &antwort,
                    begruendung,
                },
            )
            .await?;
            return Ok(Json(visible_case(&pool, &state.tenant, id, claims).await?));
        }

        // An answer the counterparty refused: re-sent from the decided
        // Freigabe, through the same checks a decision runs.
        let frozen = if approve {
            entry.answer_payload.as_ref()
        } else {
            entry.reject_payload.as_ref()
        };
        let payload = crate::pg::approval::decision_body(&entry, &befehl, frozen, &body.antwort)
            .and_then(|b| {
                crate::pg::approval::check_operator_code(&entry, approve, &body.antwort).map(|()| b)
            })
            .map_err(|r| refuse(crate::entscheidungsprobe::refusal_code(&r), r.to_string()))?;
        crate::entscheidungsprobe::gezeigter_koerper(&body.antwort, &befehl, &payload)?;
        let akteur = entry.akteur_der_entscheidung(&befehl, &payload, &by);
        crate::entscheidungsprobe::makod_prueft(
            &state.makod,
            &mako_markt::makod_client::ForwardCommand {
                marktrolle: entry.marktrolle.clone(),
                command: befehl.clone(),
                malo_id: entry.command_malo_id(&befehl),
                melo_id: None,
                payload: payload.clone(),
            },
        )
        .await?;
        if !crate::klaerfall::claim_dispatch(
            &pool,
            &state.tenant,
            id,
            crate::klaerfall::Dispatch {
                akteur: &by,
                vorgeschlagen: &vorgeschlagen,
                befehl: &befehl,
                begruendung,
            },
        )
        .await
        .map_err(ApiError::internal)?
        {
            return Err(case_closed(&akte));
        }
        let cmd = mako_markt::makod_client::ForwardCommand {
            marktrolle: entry.marktrolle.clone(),
            command: befehl.clone(),
            malo_id: entry.command_malo_id(&befehl),
            melo_id: None,
            payload,
        };
        let akteur =
            serde_json::to_value(&akteur).map_err(|e| ApiError::internal(anyhow::Error::new(e)))?;
        if let Err(e) = state
            .makod
            .post_command_on_behalf(&format!("processd-klaerfall-{id}"), &cmd, &akteur)
            .await
        {
            tracing::warn!(%id, error = %e, "processd: Klärfall dispatch failed — reopening the case");
            if let Err(e) = crate::klaerfall::release_dispatch(&pool, &state.tenant, id).await {
                tracing::error!(%id, error = %e, "processd: failed to reopen the Klärfall");
            }
            return Err(makod_dispatch_error(e));
        }
        tracing::info!(%id, command = %befehl, "processd: Klärfall dispatched");
        Ok(Json(visible_case(&pool, &state.tenant, id, claims).await?))
    }

    #[utoipa::path(
        get,
        path = "/api/v1/queue",
        tag = "queue",
        extensions(("x-mcp" = json!({"tool":"list_pending_approvals","level":"read","manual":true}))),
        params(crate::freigabe::ListQueueParams),
        responses(
            (status = 200, description = "One page of the queue, the earliest `expires_at` first; `status` defaults to `Pending`", body = crate::freigabe::Freigaben),
            (status = 400, description = "`invalid_queue_filter`: a parameter does not parse", body = ApiError),
            (status = 403, description = "Cedar `read-queue` refused", body = ApiError),
        ),
    )]
    pub async fn list_queue(
        State(state): State<ProcessdState>,
        Extension(pool): Extension<PgPool>,
        Extension(enforcer): Extension<Arc<CedarEnforcer>>,
        claims: Claims,
        query: Result<
            axum::extract::Query<crate::freigabe::ListQueueParams>,
            axum::extract::rejection::QueryRejection,
        >,
    ) -> ApiResult<Json<crate::freigabe::Freigaben>> {
        use crate::freigabe::ListQueueError;
        authorize(&enforcer, &claims, "read-queue", &state.tenant)?;
        let invalid = |m: String| ApiError::bad_request(m).with_code("invalid_queue_filter");
        let axum::extract::Query(params) = query.map_err(|e| invalid(e.body_text()))?;
        crate::freigabe::list_queue(&PgApprovalQueue::new(pool), &state.tenant, &params)
            .await
            .map(Json)
            .map_err(|e| match e {
                ListQueueError::Invalid(_) => invalid(e.to_string()),
                ListQueueError::Database(e) => ApiError::internal(e),
            })
    }

    /// `GET /api/v1/eog?status=…` — EoG gap-closure case log (§36/§38 EnWG).
    #[utoipa::path(
        get,
        path = "/api/v1/eog",
        tag = "nb",
        params(("status" = Option<String>, Query, description = "Narrow to one case status, e.g. `expiring` or `expired`")),
        responses(
            (status = 200, description = "The EoG case log (§§ 36, 38 EnWG)", body = serde_json::Value),
            (status = 403, description = "Cedar `read-eog` refused", body = ApiError),
            (status = 501, description = "This build carries no NB role", body = ApiError),
        ),
    )]
    pub async fn list_eog_cases(
        State(state): State<ProcessdState>,
        Extension(pool): Extension<PgPool>,
        Extension(enforcer): Extension<Arc<CedarEnforcer>>,
        claims: Claims,
        axum::extract::Query(q): axum::extract::Query<std::collections::HashMap<String, String>>,
    ) -> ApiResult<Json<serde_json::Value>> {
        authorize(&enforcer, &claims, "read-eog", &state.tenant)?;
        #[cfg(any(feature = "role-nb-strom", feature = "role-nb-gas"))]
        {
            let rows = crate::eog_module::list_cases(
                &pool,
                &state.tenant,
                q.get("status").map(String::as_str),
            )
            .await
            .map_err(ApiError::internal)?;
            Ok(Json(
                serde_json::to_value(rows).map_err(ApiError::internal)?,
            ))
        }
        #[cfg(not(any(feature = "role-nb-strom", feature = "role-nb-gas")))]
        {
            let _ = (pool, state, q);
            Err(nb_role_not_compiled_in())
        }
    }

    /// `GET /api/v1/neuanlage` — the `E_0608` case log.
    ///
    /// `?status=offen` is what an operator watches: those are the Neuanlagen
    /// whose Marktlokation the NB has not identified yet, each with the
    /// `letzter_pruefungstag` its refusal only becomes admissible after.
    #[utoipa::path(
        get,
        path = "/api/v1/neuanlage",
        tag = "nb",
        params(("status" = Option<String>, Query, description = "Narrow to one case status, e.g. `offen`")),
        responses(
            (status = 200, description = "The `E_0608` Neuanlage case log", body = serde_json::Value),
            (status = 403, description = "Cedar `read-neuanlage` refused", body = ApiError),
            (status = 501, description = "This build carries no NB role", body = ApiError),
        ),
    )]
    pub async fn list_neuanlage_cases(
        State(state): State<ProcessdState>,
        Extension(pool): Extension<PgPool>,
        Extension(enforcer): Extension<Arc<CedarEnforcer>>,
        claims: Claims,
        axum::extract::Query(q): axum::extract::Query<std::collections::HashMap<String, String>>,
    ) -> ApiResult<Json<serde_json::Value>> {
        authorize(&enforcer, &claims, "read-neuanlage", &state.tenant)?;
        #[cfg(any(feature = "role-nb-strom", feature = "role-nb-gas"))]
        {
            let rows = crate::pg::neuanlage::list_cases(
                &pool,
                &state.tenant,
                q.get("status").map(String::as_str),
                200,
            )
            .await
            .map_err(ApiError::internal)?;
            Ok(Json(
                serde_json::to_value(rows).map_err(ApiError::internal)?,
            ))
        }
        #[cfg(not(any(feature = "role-nb-strom", feature = "role-nb-gas")))]
        {
            let _ = (pool, state, q);
            Err(nb_role_not_compiled_in())
        }
    }

    /// `PUT /api/v1/neuanlage/{id}/identifikation` — record the Marktlokation.
    ///
    /// A Neuanlage carries address and device data, not a MaLo-ID: the NB
    /// matches it against its own NIS/GIS, the same source that provisions
    /// `malo_grid`. This is where that answer arrives, from an operator or an
    /// ERP integration. The next Prüflauf pass then walks `E_0608` with it.
    #[utoipa::path(
        put,
        path = "/api/v1/neuanlage/{id}/identifikation",
        tag = "nb",
        params(("id" = uuid::Uuid, Path, description = "The Neuanlage case id")),
        request_body = NeuanlageIdentifikationRequest,
        responses(
            (status = 204, description = "Recorded; the next Prüflauf walks `E_0608` with it"),
            (status = 403, description = "Cedar `identify-neuanlage` refused", body = ApiError),
            (status = 404, description = "No open case with that id", body = ApiError),
            (status = 422, description = "Invalid MaLo-ID or incomplete inspection fields", body = ApiError),
            (status = 501, description = "This build carries no NB role", body = ApiError),
        ),
    )]
    pub async fn set_neuanlage_identifikation(
        State(state): State<ProcessdState>,
        Extension(pool): Extension<PgPool>,
        Extension(enforcer): Extension<Arc<CedarEnforcer>>,
        claims: Claims,
        Path(id): Path<uuid::Uuid>,
        Json(body): Json<NeuanlageIdentifikationRequest>,
    ) -> ApiResult<StatusCode> {
        authorize(&enforcer, &claims, "identify-neuanlage", &state.tenant)?;
        #[cfg(any(feature = "role-nb-strom", feature = "role-nb-gas"))]
        {
            let malo_id = body.malo_id.as_str();
            if malo_id.is_empty() {
                return Err(refuse(
                    "MISSING_MALO_ID",
                    "\"malo_id\" must name the Marktlokation the NB identified \
                     for this Neuanlage",
                ));
            }
            if malo_id.parse::<mako_markt::domain::MaloId>().is_err() {
                return Err(refuse(
                    "INVALID_MALO_ID",
                    "malo_id must be a valid Marktlokation identifier",
                ));
            }
            // No open case with that id in this tenant: absent or already decided.
            if crate::pg::neuanlage::set_identifikation(
                &pool,
                id,
                &state.tenant,
                malo_id,
                body.inspection.as_ref(),
            )
            .await
            .map_err(ApiError::internal)?
            {
                Ok(StatusCode::NO_CONTENT)
            } else {
                Err(ApiError::NotFound)
            }
        }
        #[cfg(not(any(feature = "role-nb-strom", feature = "role-nb-gas")))]
        {
            let _ = (pool, state, id, body.malo_id, body.inspection);
            Err(nb_role_not_compiled_in())
        }
    }

    /// Close the `operator_decision` Klärfall of a decided Freigabe: dispatched
    /// with the proposal and the command sent, or resolved where the decision
    /// sends no market message. Repeating the close preserves the original journal entry.
    async fn close_freigabe_case(
        pool: &PgPool,
        tenant: &str,
        entry: &crate::pg::approval::ApprovalQueueEntry,
        decided_by: &str,
        command: Option<&str>,
        begruendung: Option<&str>,
    ) -> Result<(), sqlx::Error> {
        let closed = async {
            let Some(case) = crate::klaerfall::freigabe_case(pool, tenant, entry.id).await? else {
                return Ok::<(), sqlx::Error>(());
            };
            match command {
                Some(befehl) => {
                    let vorgeschlagen = entry
                        .approve_command
                        .as_deref()
                        .or(entry.reject_command.as_deref())
                        .unwrap_or(befehl);
                    crate::klaerfall::claim_dispatch(
                        pool,
                        tenant,
                        case,
                        crate::klaerfall::Dispatch {
                            akteur: decided_by,
                            vorgeschlagen,
                            befehl,
                            begruendung,
                        },
                    )
                    .await?;
                }
                None => {
                    crate::klaerfall::resolve(
                        pool,
                        tenant,
                        case,
                        begruendung.unwrap_or("the Freigabe was decided without a market message"),
                        decided_by,
                    )
                    .await?;
                }
            }
            Ok(())
        }
        .await;
        closed.inspect_err(|e| {
            tracing::error!(
                process_id = %entry.process_id,
                error = %e,
                "processd: the Freigabe was decided but its Klärfall stays open"
            );
        })
    }

    /// Drain due approvals with their original operator attribution after a process restart.
    pub(super) async fn recover_approved_notices(
        queue: &PgApprovalQueue,
        pool: &PgPool,
        tenant: &str,
        client: &mako_markt::makod_client::MakodClient,
    ) -> Result<(), sqlx::Error> {
        for _ in 0..32 {
            let Some(entry) = queue.next_dispatch(tenant).await? else {
                break;
            };
            if let Err(error) = deliver_approved_notice(queue, pool, &entry, client).await {
                let reason = crate::pg::approval::DeliveryFailure::from_error(&error);
                tracing::warn!(id = %entry.id, ?reason, "processd: approval delivery awaits retry");
                queue.dispatch_failed(&entry, reason).await?;
            }
        }
        Ok(())
    }

    async fn deliver_approved_notice(
        queue: &PgApprovalQueue,
        pool: &PgPool,
        entry: &crate::pg::approval::ApprovalQueueEntry,
        client: &mako_markt::makod_client::MakodClient,
    ) -> anyhow::Result<StatusCode> {
        use anyhow::{Context as _, ensure};
        use mako_markt::makod_client::ForwardCommand;

        let pending = entry
            .approved_dispatch
            .as_ref()
            .context("approval has no pending delivery")?;
        let answer = entry
            .approve_command
            .as_deref()
            .context("approval has no confirmation command")?;
        let actor = serde_json::to_value(&pending.actor)?;
        let command = |name: &str, payload: &serde_json::Value| ForwardCommand {
            command: name.to_owned(),
            marktrolle: entry.marktrolle.clone(),
            malo_id: entry.command_malo_id(name),
            melo_id: None,
            payload: payload.clone(),
        };

        if entry.confirmation_accepted_at.is_none() {
            let ack = client
                .resume_command(
                    &format!("processd-queue-approve-{}", entry.id),
                    &command(answer, &pending.answer),
                    Some(&actor),
                )
                .await?;
            ensure!(
                ack.process_id == entry.process_id,
                "confirmation acknowledged a different parent"
            );
            anyhow::ensure!(
                queue.answer_dispatched(entry).await?,
                "confirmation delivery lease was reclaimed"
            );
        }
        let notice = entry
            .followup_command
            .as_deref()
            .context("approval has no notice command")?;
        let body = entry
            .followup_payload
            .as_ref()
            .context("approval has no frozen notice body")?;
        match client
            .resume_command(
                &format!("processd-queue-followup-{}", entry.id),
                &command(notice, body),
                Some(&actor),
            )
            .await
        {
            Ok(_) => {}
            Err(mako_markt::error::MdmError::ConfirmationReceiptPending) => {
                return Ok(StatusCode::ACCEPTED);
            }
            Err(error) => return Err(error.into()),
        }
        close_freigabe_case(
            pool,
            &entry.tenant,
            entry,
            &pending.actor.principal,
            Some(answer),
            pending.begruendung.as_deref(),
        )
        .await?;
        ensure!(
            queue.notice_dispatched(entry).await?,
            "notice delivery lease was reclaimed"
        );
        Ok(StatusCode::NO_CONTENT)
    }

    /// What a person decided on a queue entry.
    struct Entscheidung<'a> {
        approve: bool,
        decided_by: &'a str,
        /// The request body: nothing, or an `OperatorAnswer`.
        body: &'a [u8],
        begruendung: Option<&'a str>,
    }

    /// Check a pending entry's decision, claim it, dispatch its market command,
    /// release the claim on failure.
    ///
    /// Every check runs **before** the claim, so a refused decision leaves
    /// the entry pending and marks nothing: processd's own (the body from the
    /// frozen answer and what the person states, the Antwortcode against the
    /// entry's Entscheidungsbaum, the body the person was shown), then makod's
    /// pre-send check on exactly the message the decision dispatches
    /// ([`crate::entscheidungsprobe::makod_prueft`]). A body that check
    /// refuses — or that makod did not check — is never approved, whoever
    /// proposed it.
    ///
    /// The claim then comes before the dispatch. Dispatching before the
    /// `status = 'Pending'` guard let a terminal entry re-send its market
    /// command, and let operator A approving while operator B rejected send
    /// both an einwilligung and an ablehnen (different idempotency keys) while
    /// the DB recorded one decision.
    async fn decide_queue_entry(
        state: &ProcessdState,
        claims: &Claims,
        pool: PgPool,
        id_str: &str,
        decision: Entscheidung<'_>,
    ) -> ApiResult<StatusCode> {
        let Entscheidung {
            approve,
            decided_by,
            body,
            begruendung,
        } = decision;
        let Ok(id) = id_str.parse::<uuid::Uuid>() else {
            return Err(ApiError::bad_request("the queue entry id is not a UUID"));
        };
        // The operator's answer, when the entry does not carry one. An empty
        // body is no answer; anything else must be exactly an
        // `OperatorAnswer` — an unknown key is refused, not dropped.
        let operator: crate::pg::approval::OperatorAnswer =
            if body.iter().all(u8::is_ascii_whitespace) {
                crate::pg::approval::OperatorAnswer::default()
            } else {
                match serde_json::from_slice(body) {
                    Ok(a) => a,
                    Err(e) => {
                        return Err(ApiError::unprocessable(format!("decision body: {e}")));
                    }
                }
            };
        let queue = PgApprovalQueue::new(pool.clone());
        let target = if approve {
            crate::pg::approval::QueueStatus::Approved
        } else {
            crate::pg::approval::QueueStatus::Rejected
        };

        // Nothing pending to decide: absent (404), or decided by somebody
        // first — 409 naming who and when, so the person who lost the race
        // sees whose answer went out instead of a missing page.
        let found = queue
            .find_by_id(id, &state.tenant)
            .await
            .map_err(ApiError::internal)?;
        if let Some(entry) = &found
            && !crate::klaerfall::darf_senden(
                &claims.principal().roles,
                entry.marktrolle.as_deref(),
            )
        {
            return Err(ApiError::forbidden(format!(
                "this Freigabe is answered as {}; the caller does not hold that role",
                entry.marktrolle.as_deref().unwrap_or("a market role")
            )));
        }
        let Some(entry) = found.filter(|e| e.status == crate::pg::approval::QueueStatus::Pending)
        else {
            let found = queue
                .find_by_id(id, &state.tenant)
                .await
                .map_err(ApiError::internal)?;
            return Err(super::unclaimable(id, found.as_ref()));
        };

        // Every enqueuing module resolves both commands from the trigger PID at
        // enqueue time, so a stored `None` means "this decision has no market
        // message" — never "derive one from the PID here". A guess would answer
        // the wrong process, to the wrong counterparty, with a valid message.
        let stored = entry.decision_command(approve).map_err(|refusal| {
            ApiError::precondition_failed(refusal.to_string())
                .with_code(crate::entscheidungsprobe::refusal_code(&refusal))
        })?;
        let Some(command) = stored else {
            if queue
                .claim(id, &state.tenant, target, decided_by, None)
                .await
                .map_err(ApiError::internal)?
                .is_none()
            {
                let found = queue
                    .find_by_id(id, &state.tenant)
                    .await
                    .map_err(ApiError::internal)?;
                return Err(super::unclaimable(id, found.as_ref()));
            }
            tracing::info!(%id, pid = entry.pid, approve, "processd: queue entry decided without a market message");
            let _ =
                close_freigabe_case(&pool, &state.tenant, &entry, decided_by, None, begruendung)
                    .await;
            return Ok(StatusCode::NO_CONTENT);
        };

        // The body the command needs: frozen at enqueue where the answer was
        // known then, otherwise stated by the operator now. Refused here
        // rather than sent and refused by `makod`.
        let frozen = if approve {
            entry.answer_payload.as_ref()
        } else {
            entry.reject_payload.as_ref()
        };
        // The body first — a frozen answer refuses an edit before any code is
        // judged — then the stated code against the tree the entry was decided
        // in: a code means something only inside its tree.
        let payload = crate::pg::approval::decision_body(&entry, command, frozen, &operator)
            .and_then(|body| {
                crate::pg::approval::check_operator_code(&entry, approve, &operator).map(|()| body)
            })
            .map_err(|refusal| ApiError::unprocessable(refusal.to_string()))?;
        // The person approved the body they were shown, or nothing.
        crate::entscheidungsprobe::gezeigter_koerper(&operator, command, &payload)?;
        // Actor identity travels in the authenticated Mako-Akteur header.
        let akteur = entry.akteur_der_entscheidung(command, &payload, decided_by);
        // What goes out, fingerprinted as the proposal was: agentd reads a
        // proposal's fate off it.
        let gesendet = crate::pg::approval::vorschlag_sha256(command, &payload);

        // makod's pre-send check on the message itself, before anything is
        // marked decided.
        crate::entscheidungsprobe::makod_prueft(
            &state.makod,
            &mako_markt::makod_client::ForwardCommand {
                marktrolle: entry.marktrolle.clone(),
                command: command.to_owned(),
                malo_id: entry.command_malo_id(command),
                melo_id: None,
                payload: payload.clone(),
            },
        )
        .await?;

        // The checks passed; claim it. Losing the race to another decision
        // is the same 409 as finding it decided.
        let pending = (approve && entry.followup_command.is_some()).then(|| {
            crate::pg::approval::ApprovedDispatch {
                answer: payload.clone(),
                actor: akteur.clone(),
                begruendung: begruendung.map(str::to_owned),
            }
        });
        let Some(claimed) = queue
            .claim_for_dispatch(
                id,
                &state.tenant,
                target,
                decided_by,
                Some(&gesendet),
                pending.as_ref(),
            )
            .await
            .map_err(ApiError::internal)?
        else {
            let found = queue
                .find_by_id(id, &state.tenant)
                .await
                .map_err(ApiError::internal)?;
            return Err(super::unclaimable(id, found.as_ref()));
        };
        if claimed.approved_dispatch.is_some() {
            return match deliver_approved_notice(&queue, &pool, &claimed, &state.makod).await {
                Ok(status) => Ok(status),
                Err(error) => {
                    let reason = crate::pg::approval::DeliveryFailure::from_error(&error);
                    tracing::warn!(%id, ?reason, "processd: decision recorded, market delivery awaits retry");
                    if let Err(error) = queue.dispatch_failed(&claimed, reason).await {
                        tracing::error!(%id, %error, "processd: could not record delivery failure");
                    }
                    Ok(StatusCode::ACCEPTED)
                }
            };
        }

        // The key names the queue entry, not a role — the NB, LF and MSB all
        // enqueue here. The UUID makes it unique; the prefix is what an
        // operator reads in makod's idempotency log.
        let verb = if approve { "approve" } else { "reject" };
        let cmd = mako_markt::makod_client::ForwardCommand {
            marktrolle: entry.marktrolle.clone(),
            command: command.to_owned(),
            malo_id: entry.command_malo_id(command),
            melo_id: None,
            payload,
        };
        // makod records who decided, not processd's service identity: the
        // `Mako-Akteur` header carries the approving person and whether the
        // proposal went out unchanged.
        let akteur =
            serde_json::to_value(&akteur).map_err(|e| ApiError::internal(anyhow::Error::new(e)))?;
        if let Err(e) = state
            .makod
            .post_command_on_behalf(&format!("processd-queue-{verb}-{id}"), &cmd, &akteur)
            .await
        {
            tracing::warn!(
                %id,
                process_id = %entry.process_id,
                error = %e,
                "processd: makod dispatch failed for decided queue entry — releasing the claim"
            );
            // Back to Pending so the operator can retry; leaving it decided
            // would record a decision the market never saw.
            if let Err(e) = queue.unclaim(id, &state.tenant).await {
                tracing::error!(%id, error = %e, "processd: failed to release the queue claim");
            }
            return Err(makod_dispatch_error(e));
        }

        tracing::info!(%id, process_id = %entry.process_id, command, "processd: queue entry {verb}d — command dispatched");
        let _ = close_freigabe_case(
            &pool,
            &state.tenant,
            &entry,
            decided_by,
            Some(command),
            begruendung,
        )
        .await;

        Ok(StatusCode::NO_CONTENT)
    }

    /// Approve an approval-queue entry: claim it, then dispatch its command.
    ///
    /// A held answer uses its frozen facts. Supply the missing fields listed on an
    /// escalation. A gMSB confirmation also requires the assigned Messlokation master data.
    ///
    /// `expires_at` carries the *business* answer Frist of the queued process,
    /// read from `mako_fristen::antwort`, less an hour of headroom. Operators
    /// must act before it.
    #[utoipa::path(
        post,
        path = "/api/v1/queue/{id}/approve",
        tag = "queue",
        params(("id" = String, Path, description = "The approval-queue entry id (UUID)")),
        request_body = Option<crate::pg::approval::OperatorAnswer>,
        extensions(("x-mcp" = json!({"tool":"approve_queue_entry","level":"act-with-approval"}))),
        responses(
            (status = 202, description = "Approval persisted, delivery of the confirmation or dependent notice is pending"),
            (status = 204, description = "Claimed and dispatched"),
            (status = 403, description = "Cedar `decide-queue` refused, or the caller does not hold the Marktrolle the entry is answered as", body = ApiError),
            (status = 404, description = "No such entry", body = ApiError),
            (status = 409, description = "`already_decided`, naming who decided", body = ApiError),
            (status = 415, description = "`json_required`", body = ApiError),
            (status = 422, description = "A refusal naming the rule that decided", body = ApiError),
            (status = 502, description = "makod did not answer", body = ApiError),
        ),
    )]
    pub async fn approve_queue_entry(
        State(state): State<ProcessdState>,
        Extension(pool): Extension<PgPool>,
        Extension(enforcer): Extension<Arc<CedarEnforcer>>,
        claims: Claims,
        headers: axum::http::HeaderMap,
        Path(id_str): Path<String>,
        body: axum::body::Bytes,
    ) -> ApiResult<axum::response::Response> {
        use axum::response::IntoResponse as _;
        authorize(&enforcer, &claims, "decide-queue", &state.tenant)?;
        // A decision changes the market: only `application/json`, which a
        // cross-site form cannot send without a CORS preflight, even on an
        // empty body.
        mako_service::json::nur_json(&headers)?;
        let by = decided_by(&claims, &headers);
        let scope = format!("queue/{id_str}/approve");
        Ok(
            crate::idempotency::once(&pool, &state.tenant, &headers, &scope, &body, || async {
                decide_queue_entry(
                    &state,
                    &claims,
                    pool.clone(),
                    &id_str,
                    Entscheidung {
                        approve: true,
                        decided_by: &by,
                        body: &body,
                        begruendung: None,
                    },
                )
                .await
                .into_response()
            })
            .await,
        )
    }

    /// Reject an approval-queue entry: claim it, then dispatch its refusal.
    ///
    /// The operator supplies the refusal code. The entry fixes the addressed order.
    #[utoipa::path(
        post,
        path = "/api/v1/queue/{id}/reject",
        tag = "queue",
        params(("id" = String, Path, description = "The approval-queue entry id (UUID)")),
        request_body = Option<crate::pg::approval::OperatorAnswer>,
        extensions(("x-mcp" = json!({"tool":"reject_queue_entry","level":"act-with-approval"}))),
        responses(
            (status = 204, description = "Claimed and its refusal dispatched"),
            (status = 403, description = "Cedar `decide-queue` refused, or the caller does not hold the Marktrolle the entry is answered as", body = ApiError),
            (status = 404, description = "No such entry", body = ApiError),
            (status = 409, description = "`already_decided`, naming who decided", body = ApiError),
            (status = 415, description = "`json_required`", body = ApiError),
            (status = 422, description = "A refusal naming the rule that decided", body = ApiError),
            (status = 502, description = "makod did not answer", body = ApiError),
        ),
    )]
    pub async fn reject_queue_entry(
        State(state): State<ProcessdState>,
        Extension(pool): Extension<PgPool>,
        Extension(enforcer): Extension<Arc<CedarEnforcer>>,
        claims: Claims,
        headers: axum::http::HeaderMap,
        Path(id_str): Path<String>,
        body: axum::body::Bytes,
    ) -> ApiResult<axum::response::Response> {
        use axum::response::IntoResponse as _;
        authorize(&enforcer, &claims, "decide-queue", &state.tenant)?;
        mako_service::json::nur_json(&headers)?;
        let by = decided_by(&claims, &headers);
        let scope = format!("queue/{id_str}/reject");
        Ok(
            crate::idempotency::once(&pool, &state.tenant, &headers, &scope, &body, || async {
                decide_queue_entry(
                    &state,
                    &claims,
                    pool.clone(),
                    &id_str,
                    Entscheidung {
                        approve: false,
                        decided_by: &by,
                        body: &body,
                        begruendung: None,
                    },
                )
                .await
                .into_response()
            })
            .await,
        )
    }

    /// The Bilanzkreis an Anmeldung carries — see
    /// [`crate::lf_module::anmeldung_bilanzkreis`].
    ///
    /// Both Anmeldungen need one — UTILMD AHB Strom 2.2 Kap. 5.3 makes the
    /// `SG8 SEQ+Z79` Produktpaket Muss on a 55001, AHB Gas 1.2 makes
    /// `SG10 CCI+Z19` Muss on a 44001 — and a deployment that lists exactly one
    /// has already made the choice MaBiS Kap. 10.2.1 leaves to the supplier.
    ///
    /// Without the LF module compiled in only the caller's counts: the
    /// endpoints stay reachable so the Cedar `initiate-supply` denial is the
    /// answer a caller gets, not a 404, and there is no `[[lf.bilanzkreise]]`.
    #[cfg(any(feature = "role-lf-strom", feature = "role-lf-gas"))]
    fn anmeldung_bilanzkreis(
        state: &ProcessdState,
        requested: Option<String>,
        sparte: mako_markt::domain::Sparte,
    ) -> Option<String> {
        crate::lf_module::anmeldung_bilanzkreis(
            requested.as_deref(),
            state
                .lf
                .as_ref()
                .map_or(&[][..], |lf| &lf.config.bilanzkreise),
            sparte,
        )
    }

    #[cfg(not(any(feature = "role-lf-strom", feature = "role-lf-gas")))]
    fn anmeldung_bilanzkreis(
        _state: &ProcessdState,
        requested: Option<String>,
        _sparte: mako_markt::domain::Sparte,
    ) -> Option<String> {
        requested.filter(|s| !s.is_empty())
    }

    /// `POST /api/v1/start-supply` — ERP initiates a GPKE Lieferbeginn (Strom SLP).
    ///
    /// Validates the LFW24 Mindestvorlauffrist and dispatches
    /// `gpke.lieferbeginn.anmelden` to `makod`.
    ///
    /// ## Request body (JSON)
    ///
    /// | Field               | Type   | Required | Notes |
    /// |---------------------|--------|----------|-------|
    /// | `malo_id`           | string | ✓        | 11-digit Strom Marktlokations-ID |
    /// | `lieferbeginn_datum` | string | ✓        | ISO-8601 date (YYYY-MM-DD) |
    /// | `transaktionsgrund` | string | ✓        | `SG4 STS+7` DE 9013, `E01` Ein-/Auszug (Umzug) or `E03` Wechsel — the column makes it Muss (UTILMD AHB Strom 2.2 Kap. 8.2, S. 73). The Strom date rule is identical for both (LFW24) |
    /// | `bilanzkreis`       | string | —        | `SG8 SEQ+Z79`; without it the single `standard` entry of `[[lf.bilanzkreise]]` |
    /// | `haushaltskunde`    | bool   | ✓        | `SG8 SEQ+Z01 SG10 CCI+++Z15`/`Z18` (S. 83) |
    /// | `enfg_grundlage`    | string | ✓        | `SG8 SEQ+Z75 CCI+Z61` — `ZF9`, `ZG0`, `ZG1` (S. 85) |
    /// | `enfg_grund`        | string | with `ZF9` | `SG10 CAV` — `ZU5` … `ZV3` |
    /// | `kunde`             | object | ✓        | `SG12 NAD+Z09`/`Z04` — name and Korrespondenzanschrift (S. 86) |
    ///
    /// A missing Kunde fact is `ANMELDEDATEN_UNVOLLSTAENDIG`, one the column
    /// cannot carry `ANMELDEDATEN_UNGUELTIG`.
    ///
    /// ## LFW24 Vorlauffrist (BK6-22-024, consolidated in BK6-24-174 GPKE Teil 2)
    ///
    /// SD "Lieferbeginn" Prozessschritt 1: "Unverzüglich nach Vorliegen des
    /// Anmeldegrundes, jedoch **spätester ÜT ist der Tag vor dem letzten WT vor
    /// dem Zuordnungsbeginn**." The Frist is day-granular (ÜT = calendar day of
    /// the AS4 receipt) — there is **no time-of-day cutoff**.
    ///
    /// - Earliest Lieferbeginn for a submission today: the calendar day **after
    ///   the next Werktag** after today (Berlin date).
    /// - Retroactive dates (`lieferbeginn_datum` < today Berlin) are always rejected.
    #[utoipa::path(
        post,
        path = "/api/v1/start-supply",
        tag = "supply",
        request_body = serde_json::Value,
        responses(
            (status = 202, description = "makod opened the Anmeldung (55001)", body = serde_json::Value),
            (status = 403, description = "Cedar `initiate-supply` refused", body = ApiError),
            (status = 409, description = "makod refused the command in the process's state", body = ApiError),
            (status = 422, description = "A refusal naming the rule that decided (`MISSING_MALO_ID`, `ANMELDEDATEN_UNVOLLSTAENDIG`, …)", body = ApiError),
            (status = 502, description = "makod did not answer", body = ApiError),
        ),
    )]
    pub async fn start_supply(
        State(state): State<ProcessdState>,
        Extension(enforcer): Extension<Arc<CedarEnforcer>>,
        claims: Claims,
        super::SubmissionDay(today_berlin): super::SubmissionDay,
        Json(body): Json<StartSupplyRequest>,
    ) -> ApiResult<axum::response::Response> {
        authorize(&enforcer, &claims, "initiate-supply", &state.tenant)?;
        use mako_fristen::{self as fristen, HolidayCalendar};

        // `transaktionsgrund` is the `SG4 STS+7` Transaktionsgrund, Muss on
        // the 55001. Under LFW24 the Strom date rule is
        // Transaktionsgrund-independent, so it does not alter the validation
        // below.
        let StartSupplyRequest {
            malo_id,
            lieferbeginn_datum: lieferbeginn_str,
            transaktionsgrund,
            bilanzkreis,
            haushaltskunde,
            enfg_grundlage,
            enfg_grund,
            kunde,
        } = body;

        require_supply_malo(&malo_id)?;
        if lieferbeginn_str.is_empty() {
            return Err(refuse(
                "MISSING_LIEFERBEGINN",
                "\"lieferbeginn_datum\" is required (ISO-8601 date, e.g. \"2026-10-01\")",
            ));
        }
        // `SG4 STS+7` DE 9013 — a code the 55001 column admits, case and all.
        let zulaessig = super::TRANSAKTIONSGRUENDE_55001;
        if !zulaessig.contains(&transaktionsgrund.as_str()) {
            return Err(refuse_with(
                "TRANSAKTIONSGRUND_UNZULAESSIG",
                format!(
                    "\"transaktionsgrund\" {transaktionsgrund:?} is not a code the 55001 column \
                     admits in SG4 STS+7 (UTILMD AHB Strom 2.2 Kap. 8.2, S. 73): {}",
                    zulaessig.join(", ")
                ),
                serde_json::json!({ "zulaessig": zulaessig }),
            ));
        }

        // The Kunde's facts — the Gruppenzuordnung, the Grundlage nach EnFG
        // and the Kunde des Lieferanten — are Muss on a 55001 (UTILMD AHB
        // Strom 2.2 Kap. 8.2, S. 83–86); every missing one is named at once.
        let mut fehlend: Vec<String> = Vec::new();
        if haushaltskunde.is_none() {
            fehlend.push("haushaltskunde (SG10 CCI+++Z15/Z18)".to_owned());
        }
        if enfg_grundlage.is_none() {
            fehlend.push("enfg_grundlage (SG8 SEQ+Z75 CCI+Z61)".to_owned());
        }
        if kunde.is_none() {
            fehlend.push("kunde (SG12 NAD+Z09/Z04)".to_owned());
        }
        let (Some(haushaltskunde), Some(enfg_grundlage), Some(kunde)) =
            (haushaltskunde, enfg_grundlage, kunde)
        else {
            return Err(refuse_with(
                "ANMELDEDATEN_UNVOLLSTAENDIG",
                format!(
                    "the Anmeldung 55001 makes these Muss (UTILMD AHB Strom 2.2 Kap. 8.2) and \
                     the request does not state them: {}",
                    fehlend.join("; ")
                ),
                serde_json::json!({ "fehlend": fehlend }),
            ));
        };

        // `SG8 SEQ+Z79` Produktpaket — **Muss** on a 55001 (UTILMD AHB Strom
        // 2.2 Kap. 5.3): „ohne die Angabe eines für den LF gültigen
        // Bilanzkreises [kann] der NB den LF der Marktlokation bzw. Tranche
        // nicht zuordnen". `makod` refuses an Anmeldung without one, so the
        // caller learns here rather than from a rejected command.
        //
        // A deployment that lists exactly one Bilanzkreis for the Marktlokation's
        // Bilanzierungsgebiet may leave it out and let the configuration decide;
        // otherwise it is the caller's to name, because MaBiS Kap. 10.2.1 grants the
        // Zuordnungsermächtigung per (ZRT, BG, BK, LF) and the supplier picks
        // among those.
        let bilanzkreis =
            anmeldung_bilanzkreis(&state, bilanzkreis, mako_markt::domain::Sparte::Strom);
        let Some(bilanzkreis) = bilanzkreis else {
            return Err(refuse(
                "MISSING_BILANZKREIS",
                "\"bilanzkreis\" is required: the UTILMD AHB Strom 2.2 Kap. 5.3 makes the SG8 SEQ+Z79 Produktpaket with Produkt-Code 9991000002082 (Bilanzkreis) a Muss on PID 55001, and without a Bilanzkreis valid for this LF the NB cannot assign the Marktlokation. Configure [[lf.bilanzkreise]] with a single `standard` entry to have it filled in automatically.",
            ));
        };

        // makod's door type, held to what the column can carry before the
        // dispatch.
        let anmeldung = mako_markt::commands::GpkeLieferbeginnAnmelden {
            malo_id: malo_id.clone(),
            lieferbeginn_datum: lieferbeginn_str.clone(),
            transaktionsgrund,
            transaktionsgrund_ergaenzung: None,
            bilanzkreis,
            haushaltskunde,
            enfg_grundlage,
            enfg_grund,
            kunde,
            // processd asks for no product beside the Bilanzkreis.
            produktpaket: None,
        };
        let maengel = anmeldung.maengel();
        if !maengel.is_empty() {
            return Err(refuse_with(
                "ANMELDEDATEN_UNGUELTIG",
                format!(
                    "the Anmeldung 55001 cannot carry these values (UTILMD AHB Strom 2.2 \
                     Kap. 8.2): {}",
                    maengel.join("; ")
                ),
                serde_json::json!({ "maengel": maengel }),
            ));
        }

        let lieferbeginn = match time::Date::parse(
            &lieferbeginn_str,
            time::macros::format_description!("[year]-[month]-[day]"),
        ) {
            Ok(d) => d,
            Err(_) => {
                return Err(refuse(
                    "INVALID_DATE",
                    format!(
                        "\"lieferbeginn_datum\" is not a valid ISO-8601 date: {lieferbeginn_str:?}"
                    ),
                ));
            }
        };

        // ── LFW24 Vorlauffrist validation ─────────────────────────────────────
        //
        // Source: BK6-24-174 GPKE Teil 2 (Lesefassung), SD "Lieferbeginn"
        // Prozessschritt 1 (the LFW24 rules of BK6-22-024, in force since
        // 2025-06-06): "Unverzüglich nach Vorliegen des Anmeldegrundes, jedoch
        // spätester ÜT ist der Tag vor dem letzten WT vor dem Zuordnungsbeginn."
        // The Frist is day-granular — there is no time-of-day cutoff. Inverted:
        // the earliest Zuordnungsbeginn is the calendar day after the next
        // Werktag after the submission day (German local date).

        if lieferbeginn < today_berlin {
            return Err(refuse(
                "RETROACTIVE_DATE",
                format!(
                    "Retroactive Lieferbeginn is forbidden. Requested: {lieferbeginn}, today (Berlin): {today_berlin}"
                ),
            ));
        }

        // Earliest allowed Lieferbeginn: the calendar day after the next
        // Werktag after today (the Werktag in between is the NB's processing
        // day — its answer is due 11:00 Uhr des 1. WT nach dem ÜT).
        let base = fristen::vorlauf::fruehester_lieferbeginn(
            fristen::Sparte::Strom,
            true,
            today_berlin,
            HolidayCalendar::BdewMaKo,
        )
        .ok_or_else(|| {
            refuse(
                "INVALID_DATE",
                "The supply start lies outside the supported calendar".to_owned(),
            )
        })?;

        if lieferbeginn < base {
            return Err(refuse_with(
                "VORLAUFFRIST_VIOLATION",
                format!(
                    "LFW24 Mindestvorlauffrist not met. \
                         Earliest allowed Lieferbeginn: {base}. \
                         Requested: {lieferbeginn}. \
                         (Spätester ÜT ist der Tag vor dem letzten WT vor dem \
                         Zuordnungsbeginn — BK6-24-174 GPKE Teil 2, SD Lieferbeginn)"
                ),
                serde_json::json!({ "earliest_lieferbeginn": base.to_string(),
                    "berlin_date": today_berlin.to_string(),
                    "cutoff_rule": "spätester ÜT = Tag vor dem letzten WT vor dem Zuordnungsbeginn (day-granular, no time-of-day cutoff)" }),
            ));
        }

        // ── Dispatch to makod ─────────────────────────────────────────────────
        let idempotency_key = format!("processd-start-supply-{malo_id}-{lieferbeginn}");
        let cmd = mako_markt::makod_client::ForwardCommand {
            marktrolle: Some("LF".to_owned()),
            command: mako_markt::commands::GPKE_LIEFERBEGINN_ANMELDEN.to_owned(),
            malo_id: Some(malo_id.clone()),
            melo_id: None,
            // makod's door type, every field Muss on the 55001 but the
            // Ergänzung.
            payload: serde_json::to_value(mako_markt::commands::GpkeLieferbeginnAnmelden {
                lieferbeginn_datum: lieferbeginn.to_string(),
                ..anmeldung
            })
            .map_err(ApiError::internal)?,
        };
        match state.makod.post_command(&idempotency_key, &cmd).await {
            Ok(accepted) => Ok((
                StatusCode::ACCEPTED,
                axum::Json(serde_json::json!({
                    "process_id": accepted.process_id,
                    "command": mako_markt::commands::GPKE_LIEFERBEGINN_ANMELDEN,
                    "malo_id": malo_id,
                    "lieferbeginn_datum": lieferbeginn.to_string(),
                    "status": "initiated",
                    "vorlauffrist": {
                        "earliest_allowed": base.to_string(),
                        "berlin_date_at_submission": today_berlin.to_string(),
                    }
                })),
            )
                .into_response()),
            Err(e) => Err(makod_dispatch_error(e)),
        }
    }

    /// The `SG4 STS+7` DE 9013 codes the 44001 column admits, read from the
    /// UTILMD Gas profile in force today — the profile the pre-send gate holds
    /// the message against.
    ///
    /// Read, never typed here: a code list beside the profile is a second
    /// authority that drifts from it with the next format version.
    pub fn transaktionsgruende_44001(tag: time::Date) -> Vec<String> {
        use edi_energy::{MessageType, ReleaseRegistry, ReleaseTrack};
        let Some(profile) = ReleaseRegistry::global().profile_for_date_and_track(
            MessageType::Utilmd,
            tag,
            ReleaseTrack::Gas,
        ) else {
            return Vec::new();
        };
        let Some(af) = profile.anwendungsfall(44_001) else {
            return Vec::new();
        };
        let mut codes: Vec<String> = profile
            .structure
            .layouts
            .iter()
            .filter(|l| {
                l.tag == "STS"
                    && l.leaves()
                        .next()
                        .is_some_and(|(_, _, e)| e.codes.iter().any(|c| c.code == "7"))
            })
            .flat_map(|l| af.element_rules(&l.nr))
            .filter(|r| r.de == "9013" && r.occurrence == 0)
            .flat_map(|r| r.operands.iter().filter_map(|o| o.code.clone()))
            .collect();
        codes.sort();
        codes.dedup();
        codes
    }

    /// `POST /api/v1/start-supply-gas` — ERP initiates a GeLi Gas Lieferbeginn (Gas 44001).
    ///
    /// Dispatches `geli.lieferbeginn.anmelden` to `makod` with the body
    /// [`mako_markt::commands::GeliLieferbeginnAnmelden`].
    ///
    /// ## Request body (JSON) — [`StartSupplyGasRequest`]
    ///
    /// | Field | Required | Segment (UTILMD AHB Gas 1.2 Kap. 5.6) |
    /// |---|---|---|
    /// | `malo_id` | ✓ | `SG5 LOC+172` under `IMD++Z36+Z12` |
    /// | `process_date` | ✓ | `SG4 DTM+92`, `YYYYMMDD` |
    /// | `transaktionsgrund` | ✓ | `SG4 STS+7` — a code the column admits, else `TRANSAKTIONSGRUND_UNZULAESSIG` |
    /// | `bilanzkreis` | config | `SG10 CCI+Z19`; else the single `standard` `[[lf.bilanzkreise]]` entry |
    /// | `abrechnungsintervall_monate` | ✓ | `SG6 DTM+Z20` |
    /// | `haushaltskunde` | ✓ | `SG10 CCI+++Z15`/`Z18` |
    /// | `netznutzungsvertrag`, `netznutzung_zahler` | ✓ | `CCI+++Z88` `CAV+Z74`/`CAV+Z73` |
    /// | `gemeinderabatt_prozent` | ✓ | `SG8 SEQ+Z12 QTY+Z16` |
    /// | `kunde` | ✓ | `SG12 NAD+Z09`, `NAD+Z04` |
    /// | `ablesekarte` | ✓ | `SG12 NAD+Z05` |
    ///
    /// Every missing fact is named in one `422` `ANMELDEDATEN_UNVOLLSTAENDIG`
    /// (`fehlend`), every malformed one in `ANMELDEDATEN_UNGUELTIG`
    /// (`maengel`). There is no Gas equivalent of API-Webdienste Strom — the
    /// ERP must supply the Gas-MaLo-ID upfront.
    ///
    /// ## Mindestvorlauffrist
    ///
    /// A Wechsel (`E03`) requires ten full Werktage between submission and supply
    /// (AWH GeLi Gas 1.2 ch. 1.7, pp. 16–17 and ch. 2.5.2 step 1). An Einzug
    /// proceeds with a `vorlauffrist_hinweis` on the GNB’s possible correction
    /// for hourly balancing (ch. 5.2, p. 122).
    #[utoipa::path(
        post,
        path = "/api/v1/start-supply-gas",
        tag = "supply",
        request_body = serde_json::Value,
        responses(
            (status = 202, description = "makod opened the Anmeldung (44001)", body = serde_json::Value),
            (status = 403, description = "Cedar `initiate-supply` refused", body = ApiError),
            (status = 409, description = "makod refused the command in the process's state", body = ApiError),
            (status = 422, description = "A refusal naming the rule that decided", body = ApiError),
            (status = 502, description = "makod did not answer", body = ApiError),
        ),
    )]
    pub async fn start_supply_gas(
        State(state): State<ProcessdState>,
        Extension(enforcer): Extension<Arc<CedarEnforcer>>,
        claims: Claims,
        super::SubmissionDay(today_berlin): super::SubmissionDay,
        Json(body): Json<StartSupplyGasRequest>,
    ) -> ApiResult<axum::response::Response> {
        authorize(&enforcer, &claims, "initiate-supply", &state.tenant)?;
        let StartSupplyGasRequest {
            malo_id,
            process_date,
            transaktionsgrund,
            bilanzkreis,
            abrechnungsintervall_monate,
            haushaltskunde,
            netznutzungsvertrag,
            netznutzung_zahler,
            gemeinderabatt_prozent,
            kunde,
            ablesekarte,
        } = body;
        // Validate mandatory Gas fields before forwarding.
        require_supply_malo(&malo_id)?;
        if process_date.is_empty() {
            return Err(refuse(
                "MISSING_PROCESS_DATE",
                "\"process_date\" is required (Lieferbeginn date, YYYYMMDD in CET/CEST)",
            ));
        }
        // An unreadable date cannot be held against the Mindestvorlauffrist,
        // so it is refused rather than forwarded unchecked.
        let Ok(lieferbeginn) = time::Date::parse(
            &process_date,
            time::macros::format_description!("[year][month][day]"),
        ) else {
            return Err(refuse(
                "INVALID_DATE",
                format!("\"process_date\" is not a YYYYMMDD date: {process_date:?}"),
            ));
        };

        // Every fact the 44001 column makes Muss and only the contract states.
        // A missing one is named, never filled in.
        let mut fehlend = Vec::new();
        let mut need = |v: bool, name: &str| {
            if !v {
                fehlend.push(name.to_owned());
            }
        };
        need(transaktionsgrund.is_some(), "transaktionsgrund (SG4 STS+7)");
        need(
            abrechnungsintervall_monate.is_some(),
            "abrechnungsintervall_monate (SG6 DTM+Z20)",
        );
        need(
            haushaltskunde.is_some(),
            "haushaltskunde (SG10 CCI+++Z15/Z18)",
        );
        need(
            netznutzungsvertrag.is_some(),
            "netznutzungsvertrag (SG10 CAV+Z74)",
        );
        need(
            netznutzung_zahler.is_some(),
            "netznutzung_zahler (SG10 CAV+Z73)",
        );
        need(
            gemeinderabatt_prozent.is_some(),
            "gemeinderabatt_prozent (SG9 QTY+Z16)",
        );
        need(kunde.is_some(), "kunde (SG12 NAD+Z09/Z04)");
        need(ablesekarte.is_some(), "ablesekarte (SG12 NAD+Z05)");
        let (
            Some(transaktionsgrund),
            Some(abrechnungsintervall_monate),
            Some(haushaltskunde),
            Some(netznutzungsvertrag),
            Some(netznutzung_zahler),
            Some(gemeinderabatt_prozent),
            Some(kunde),
            Some(ablesekarte),
        ) = (
            transaktionsgrund,
            abrechnungsintervall_monate,
            haushaltskunde,
            netznutzungsvertrag,
            netznutzung_zahler,
            gemeinderabatt_prozent,
            kunde,
            ablesekarte,
        )
        else {
            return Err(refuse_with(
                "ANMELDEDATEN_UNVOLLSTAENDIG",
                format!(
                    "the Anmeldung NN 44001 makes these Muss (UTILMD AHB Gas 1.2 Kap. 5.6) and \
                     the request does not state them: {}",
                    fehlend.join("; ")
                ),
                serde_json::json!({ "fehlend": fehlend }),
            ));
        };

        // `SG4 STS+7` DE 9013 — a code the column admits, case and all: `e03`
        // is no code, and reading it as an Einzug would skip the binding
        // Vorlauffrist below.
        let zulaessig = transaktionsgruende_44001(today_berlin);
        if !zulaessig.contains(&transaktionsgrund) {
            return Err(refuse_with(
                "TRANSAKTIONSGRUND_UNZULAESSIG",
                format!(
                    "\"transaktionsgrund\" {transaktionsgrund:?} is not a code the 44001 column \
                     admits in SG4 STS+7 (UTILMD AHB Gas 1.2 Kap. 5.6, S. 45): {}",
                    zulaessig.join(", ")
                ),
                serde_json::json!({ "zulaessig": zulaessig }),
            ));
        }

        // `SG10 CCI+Z19` DE 7037 — **Muss** on a 44001 (UTILMD AHB Gas 1.2).
        // GeLi Gas states the Bilanzkreis in one segment; the Strom `SG8
        // SEQ+Z79` Produktpaket does not exist here. `makod` refuses an
        // Anmeldung without one, so the caller learns at the edge.
        let bilanzkreis =
            anmeldung_bilanzkreis(&state, bilanzkreis, mako_markt::domain::Sparte::Gas);
        let Some(bilanzkreis) = bilanzkreis else {
            return Err(refuse(
                "MISSING_BILANZKREIS",
                "\"bilanzkreis\" is required: UTILMD AHB Gas 1.2 marks SG10 CCI+Z19 (Bilanzkreis) a Muss on PID 44001, and without it the GNB has no balancing circle to assign the Marktlokation to. Configure [[lf.bilanzkreise]] with a single `standard` entry to have it filled in automatically.",
            ));
        };

        let anmeldung = mako_markt::commands::GeliLieferbeginnAnmelden {
            malo_id: malo_id.clone(),
            process_date: process_date.clone(),
            transaktionsgrund: transaktionsgrund.clone(),
            bilanzkreis,
            abrechnungsintervall_monate,
            haushaltskunde,
            netznutzungsvertrag,
            netznutzung_zahler,
            gemeinderabatt_prozent,
            kunde,
            ablesekarte,
        };
        let maengel = anmeldung.maengel();
        if !maengel.is_empty() {
            return Err(refuse_with(
                "ANMELDEDATEN_UNGUELTIG",
                format!(
                    "the Anmeldung NN 44001 cannot carry these values (UTILMD AHB Gas 1.2 \
                     Kap. 5.6): {}",
                    maengel.join("; ")
                ),
                serde_json::json!({ "maengel": maengel }),
            ));
        }

        // AWH GeLi Gas 1.2, ch. 1.7, pp. 16–17 and ch. 2.5.2 step 1, pp. 38–39.
        // Only the Wechsel needs ten full Werktage between receipt and supply.
        if transaktionsgrund == "E03" {
            let fruehestens = mako_fristen::vorlauf::fruehester_lieferbeginn(
                mako_fristen::Sparte::Gas,
                true,
                today_berlin,
                mako_fristen::HolidayCalendar::BdewMaKo,
            )
            .ok_or_else(|| {
                refuse(
                    "INVALID_DATE",
                    "The supply start lies outside the supported calendar",
                )
            })?;
            if lieferbeginn < fruehestens {
                return Err(refuse_with(
                    "VORLAUFFRIST_VIOLATION",
                    format!(
                        "The earliest Gas Lieferantenwechsel on this submission day starts on {fruehestens}. Requested: {lieferbeginn}."
                    ),
                    serde_json::json!({ "earliest_lieferbeginn": fruehestens.to_string(),
                        "berlin_date": today_berlin.to_string(), "transaktionsgrund": transaktionsgrund }),
                ));
            }
        }
        // AWH GeLi Gas 1.2 ch. 5.2, p. 122 ties this correction to hourly balancing.
        let vorlauf_hinweis = matches!(transaktionsgrund.as_str(), "E01" | "E02").then_some(
            "Bei Stundenbilanzierung kann der GNB den Termin für den Einzug anpassen. Prüfe das bestätigte Datum."
        );

        // Forward to makod `geli.lieferbeginn.anmelden`.
        //
        // The key carries the Lieferbeginn as well as the MaLo, matching the
        // Strom sibling above and the Lieferende key below. A MaLo can legitimately
        // have more than one Lieferbeginn over its life (move-out then move-back-in,
        // or a corrected date after a GNB rejection), so a MaLo-only key would name
        // two genuinely different commands identically.
        let idempotency_key = format!("processd-start-supply-gas-{malo_id}-{process_date}");
        let cmd = mako_markt::makod_client::ForwardCommand {
            // `geli.lieferbeginn.anmelden` is licensed to the **Gas** supplier;
            // the generic `LF` fails makod's role check.
            marktrolle: Some("LFG".to_owned()),
            command: mako_markt::commands::GELI_LIEFERBEGINN_ANMELDEN.to_owned(),
            malo_id: Some(malo_id.clone()),
            melo_id: None,
            // The body `dispatch_geli_lf_anmeldung` reads, typed on both sides.
            payload: serde_json::to_value(&anmeldung).map_err(|e| ApiError::Internal(e.into()))?,
        };
        match state.makod.post_command(&idempotency_key, &cmd).await {
            Ok(accepted) => Ok((
                StatusCode::ACCEPTED,
                axum::Json(serde_json::json!({
                    "process_id": accepted.process_id,
                    "command": mako_markt::commands::GELI_LIEFERBEGINN_ANMELDEN,
                    "malo_id": malo_id,
                    "status": "initiated",
                    // The GNB's answer window, not the supplier's own 10 WT
                    // Vorlauffrist — two different clocks (Kap. 3.2.3).
                    "message": format!(
                        "GeLi Gas Lieferbeginn (PID 44001) initiated — GNB-Antwort {}",
                        mako_fristen::antwort::antwort_obligation(44_001)
                            .map_or_else(String::new, |o| format!("{} ({})", o.frist.beschreibung(), o.source)),
                    ),
                    "vorlauffrist_hinweis": vorlauf_hinweis
                })),
            )
                .into_response()),
            Err(e) => Err(makod_dispatch_error(e)),
        }
    }

    /// `POST /api/v1/end-supply` — ERP initiates a GPKE Lieferende (Strom).
    ///
    /// Forwards to makod `gpke.lieferende.anmelden` (PID 55004 Abmeldung). The notice
    /// period that governs *when* a Lieferende is valid is enforced upstream
    /// in `vertragd` (§ 20 Abs. 1 StromGVV/GasGVV in der Grundversorgung, sonst
    /// vertraglich); this endpoint validates only that the
    /// mandatory fields are present.
    #[utoipa::path(
        post,
        path = "/api/v1/end-supply",
        tag = "supply",
        request_body = EndSupplyRequest,
        responses(
            (status = 202, description = "makod opened the Abmeldung (55004)", body = serde_json::Value),
            (status = 403, description = "Cedar `initiate-supply` refused", body = ApiError),
            (status = 409, description = "makod refused the command in the process's state", body = ApiError),
            (status = 422, description = "A refusal naming the missing field", body = ApiError),
            (status = 502, description = "makod did not answer", body = ApiError),
        ),
    )]
    pub async fn end_supply(
        State(state): State<ProcessdState>,
        Extension(enforcer): Extension<Arc<CedarEnforcer>>,
        claims: Claims,
        Json(body): Json<EndSupplyRequest>,
    ) -> ApiResult<axum::response::Response> {
        authorize(&enforcer, &claims, "initiate-supply", &state.tenant)?;
        let EndSupplyRequest {
            malo_id,
            lieferende_datum,
            transaktionsgrund,
        } = body;
        if malo_id.is_empty() {
            return Err(refuse("MISSING_MALO_ID", "\"malo_id\" is required"));
        }
        if lieferende_datum.is_empty() {
            return Err(refuse(
                "MISSING_LIEFERENDE",
                "\"lieferende_datum\" is required (ISO-8601 date)",
            ));
        }
        if transaktionsgrund.trim().is_empty() {
            return Err(refuse(
                "MISSING_TRANSAKTIONSGRUND",
                "\"transaktionsgrund\" is required — SG4 STS+7 is Muss on the Abmeldung 55004",
            ));
        }
        let payload = serde_json::json!({
            "malo_id": malo_id,
            "lieferende_datum": lieferende_datum,
            "transaktionsgrund": transaktionsgrund.trim(),
        });
        end_supply_inner(
            state,
            Lieferende {
                command: mako_markt::commands::GPKE_LIEFERENDE_ANMELDEN,
                key_prefix: "processd-end-supply",
                marktrolle: "LF",
                malo_id,
                date_key: "lieferende_datum",
                date: lieferende_datum,
                payload,
            },
        )
        .await
    }

    /// `POST /api/v1/end-supply-gas` — ERP initiates a GeLi Gas Lieferende (44004).
    ///
    /// Forwards to makod `geli.lieferende.anmelden`, which is licensed to the
    /// **Gas** supplier (`LFG`) and reads the Marktlokation, the `YYYYMMDD`
    /// `process_date` and the Transaktionsgrund. For a Wechsel (`E03`), the
    /// earliest exclusive DTM+93 end follows the seventh Werktag. A late
    /// request returns the usable `process_date` in the 422 `earliest_possible`
    /// field (AWH GeLi Gas 1.2 ch. 1.7, pp. 16–17).
    #[utoipa::path(
        post,
        path = "/api/v1/end-supply-gas",
        tag = "supply",
        request_body = EndSupplyGasRequest,
        responses(
            (status = 202, description = "makod opened the Lieferende (44004)", body = serde_json::Value),
            (status = 403, description = "Cedar `initiate-supply` refused", body = ApiError),
            (status = 409, description = "makod refused the command in the process's state", body = ApiError),
            (status = 422, description = "An invalid request or an E03 end before the earliest exclusive DTM+93 boundary", body = ApiError),
            (status = 502, description = "makod did not answer", body = ApiError),
        ),
    )]
    pub async fn end_supply_gas(
        State(state): State<ProcessdState>,
        Extension(enforcer): Extension<Arc<CedarEnforcer>>,
        claims: Claims,
        super::SubmissionDay(today_berlin): super::SubmissionDay,
        Json(body): Json<EndSupplyGasRequest>,
    ) -> ApiResult<axum::response::Response> {
        authorize(&enforcer, &claims, "initiate-supply", &state.tenant)?;
        let EndSupplyGasRequest {
            malo_id,
            process_date,
            transaktionsgrund,
        } = body;
        require_supply_malo(&malo_id)?;
        if process_date.is_empty() {
            return Err(refuse(
                "MISSING_PROCESS_DATE",
                "\"process_date\" is required (Lieferende date, YYYYMMDD in CET/CEST)",
            ));
        }
        let format = time::macros::format_description!("[year][month][day]");
        let end = time::Date::parse(&process_date, format).map_err(|_| {
            refuse(
                "INVALID_DATE",
                format!("process_date is not a YYYYMMDD date: {process_date:?}"),
            )
        })?;
        if transaktionsgrund.trim().is_empty() {
            return Err(refuse(
                "MISSING_TRANSAKTIONSGRUND",
                "\"transaktionsgrund\" is required — SG4 STS+7 is Muss on the Abmeldung 44004",
            ));
        }
        if transaktionsgrund.trim() == "E03" {
            let outside_calendar = || {
                refuse(
                    "INVALID_DATE",
                    "The assignment end lies outside the supported calendar",
                )
            };
            let earliest = mako_fristen::vorlauf::gas_wechsel_fruehestes_zuordnungsende(
                today_berlin,
                mako_fristen::HolidayCalendar::BdewMaKo,
            )
            .ok_or_else(outside_calendar)?;
            if end < earliest {
                return Err(refuse_with(
                    "VORLAUFFRIST_VIOLATION",
                    format!(
                        "The earliest exclusive DTM+93 end for this Gas Wechsel is {earliest}. Requested: {end}."
                    ),
                    serde_json::json!({
                        "field": "process_date",
                        "earliest_possible": earliest.format(format).map_err(|_| outside_calendar())?,
                        "berlin_date": today_berlin.to_string(),
                    }),
                ));
            }
        }
        // The fields `dispatch_geli_lf_anmeldung` reads, and no others.
        let payload = serde_json::json!({
            "malo_id": malo_id,
            "process_date": process_date,
            "transaktionsgrund": transaktionsgrund.trim(),
        });
        end_supply_inner(
            state,
            Lieferende {
                command: mako_markt::commands::GELI_LIEFERENDE_ANMELDEN,
                key_prefix: "processd-end-supply-gas",
                // `geli.lieferende.anmelden` is licensed to the Gas supplier
                // alone; the generic `LF` fails makod's role check.
                marktrolle: "LFG",
                malo_id,
                date_key: "process_date",
                date: process_date,
                payload,
            },
        )
        .await
    }
    /// One Lieferende, validated and ready to forward to `makod`.
    struct Lieferende {
        command: &'static str,
        key_prefix: &'static str,
        marktrolle: &'static str,
        malo_id: String,
        /// The key the date travels under in the `202` answer.
        date_key: &'static str,
        date: String,
        payload: serde_json::Value,
    }

    /// `POST /api/v1/kuendigung` — the Lieferant terminates the customer's
    /// contract with the previous supplier on their behalf (55016).
    ///
    /// Forwards to makod `gpke.kuendigung.anmelden`. The previous supplier
    /// answers 55017 / 55018 „spätester ÜT ist der 1. WT nach dem ÜT"
    /// (GPKE Teil 2 Kap. 1.2.2 Nr. 2, S. 9). The Vollmacht is held by the
    /// caller, not sent (GPKE Teil 1 Kap. 5, S. 25).
    #[utoipa::path(
        post,
        path = "/api/v1/kuendigung",
        tag = "supply",
        request_body = KuendigungRequest,
        responses(
            (status = 202, description = "makod opened the Kündigung (55016)", body = serde_json::Value),
            (status = 403, description = "Cedar `initiate-supply` refused", body = ApiError),
            (status = 409, description = "makod refused the command in the process's state", body = ApiError),
            (status = 422, description = "A refusal naming the missing field", body = ApiError),
            (status = 502, description = "makod did not answer", body = ApiError),
        ),
    )]
    pub async fn kuendigung(
        State(state): State<ProcessdState>,
        Extension(enforcer): Extension<Arc<CedarEnforcer>>,
        claims: Claims,
        Json(body): Json<KuendigungRequest>,
    ) -> ApiResult<axum::response::Response> {
        authorize(&enforcer, &claims, "initiate-supply", &state.tenant)?;
        let KuendigungRequest {
            malo_id,
            lfa_mp_id,
            kuendigung_datum,
        } = body;
        kuendigung_pflichtfelder(&malo_id, &lfa_mp_id, &kuendigung_datum, "kuendigung_datum")?;
        let payload = serde_json::json!({
            "malo_id": malo_id,
            "lfa_mp_id": lfa_mp_id.trim(),
            "kuendigung_datum": kuendigung_datum,
        });
        end_supply_inner(
            state,
            Lieferende {
                command: mako_markt::commands::GPKE_KUENDIGUNG_ANMELDEN,
                key_prefix: "processd-kuendigung",
                marktrolle: "LF",
                malo_id,
                date_key: "kuendigung_datum",
                date: kuendigung_datum,
                payload,
            },
        )
        .await
    }

    /// `POST /api/v1/kuendigung-gas` — the Gas twin (44016). The previous
    /// supplier answers „spätestens jedoch bis zum Ablauf des 3. Werktages nach
    /// Eingang der Kündigung" (GeLi Gas Anlage Kap. 3.1, S. 7).
    #[utoipa::path(
        post,
        path = "/api/v1/kuendigung-gas",
        tag = "supply",
        request_body = KuendigungGasRequest,
        responses(
            (status = 202, description = "makod opened the Kündigung (44016)", body = serde_json::Value),
            (status = 403, description = "Cedar `initiate-supply` refused", body = ApiError),
            (status = 409, description = "makod refused the command in the process's state", body = ApiError),
            (status = 422, description = "A refusal naming the missing field", body = ApiError),
            (status = 502, description = "makod did not answer", body = ApiError),
        ),
    )]
    pub async fn kuendigung_gas(
        State(state): State<ProcessdState>,
        Extension(enforcer): Extension<Arc<CedarEnforcer>>,
        claims: Claims,
        Json(body): Json<KuendigungGasRequest>,
    ) -> ApiResult<axum::response::Response> {
        authorize(&enforcer, &claims, "initiate-supply", &state.tenant)?;
        let KuendigungGasRequest {
            malo_id,
            lfa_mp_id,
            process_date,
        } = body;
        kuendigung_pflichtfelder(&malo_id, &lfa_mp_id, &process_date, "process_date")?;
        let payload = serde_json::to_value(mako_markt::commands::GeliKuendigungAnmelden {
            malo_id: malo_id.clone(),
            process_date: process_date.clone(),
            lfa_mp_id: lfa_mp_id.trim().to_owned(),
        })
        .map_err(|e| ApiError::Internal(e.into()))?;
        end_supply_inner(
            state,
            Lieferende {
                command: mako_markt::commands::GELI_KUENDIGUNG_ANMELDEN,
                key_prefix: "processd-kuendigung-gas",
                // `geli.kuendigung.anmelden` is licensed to the Gas supplier.
                marktrolle: "LFG",
                malo_id,
                date_key: "process_date",
                date: process_date,
                payload,
            },
        )
        .await
    }

    /// The three facts every Kündigung names.
    fn kuendigung_pflichtfelder(
        malo_id: &str,
        lfa_mp_id: &str,
        datum: &str,
        datum_key: &str,
    ) -> ApiResult<()> {
        if malo_id.is_empty() {
            return Err(refuse("MISSING_MALO_ID", "\"malo_id\" is required"));
        }
        // The shape here; makod holds the MP-ID to its check digit.
        let lfa = lfa_mp_id.trim();
        if lfa.len() != 13 || !lfa.bytes().all(|b| b.is_ascii_digit()) {
            return Err(refuse(
                "INVALID_LFA_MP_ID",
                "\"lfa_mp_id\" must be the previous supplier's 13-digit MP-ID",
            ));
        }
        if datum.is_empty() {
            return Err(refuse(
                "MISSING_KUENDIGUNGSDATUM",
                format!("\"{datum_key}\" is required — SG4 DTM+93 „Ende zum\""),
            ));
        }
        Ok(())
    }

    /// Shared Lieferende dispatch for Strom and Gas.
    async fn end_supply_inner(
        state: ProcessdState,
        lieferende: Lieferende,
    ) -> ApiResult<axum::response::Response> {
        let Lieferende {
            command,
            key_prefix,
            marktrolle,
            malo_id,
            date_key,
            date,
            payload,
        } = lieferende;
        // Idempotent on (malo, date): a redelivered Kündigung must not open a
        // second Lieferende process at makod.
        let idempotency_key = format!("{key_prefix}-{malo_id}-{date}");
        let cmd = mako_markt::makod_client::ForwardCommand {
            marktrolle: Some(marktrolle.to_owned()),
            command: command.to_owned(),
            malo_id: Some(malo_id.clone()),
            melo_id: None,
            payload,
        };
        match state.makod.post_command(&idempotency_key, &cmd).await {
            Ok(accepted) => Ok((
                StatusCode::ACCEPTED,
                axum::Json(serde_json::json!({
                    "process_id": accepted.process_id,
                    "command": command,
                    "malo_id": malo_id,
                    date_key: date,
                    "status": "initiated",
                })),
            )
                .into_response()),
            Err(e) => Err(makod_dispatch_error(e)),
        }
    }
}

/// The answer to a decision on an entry that is no longer pending: absent is
/// 404; decided names who decided it, when, and how — the person who lost the
/// race sees whose answer went out.
fn unclaimable(
    id: uuid::Uuid,
    found: Option<&crate::pg::approval::ApprovalQueueEntry>,
) -> mako_service::ApiError {
    let Some(decided) = found else {
        return mako_service::ApiError::NotFound;
    };
    mako_service::ApiError::conflict_with(
        "already_decided",
        format!("Freigabe {id} is already {}", decided.status),
        serde_json::json!({
            "status": decided.status.to_string(),
            "decided_by": decided.decided_by,
            "decided_at": decided.decided_at.and_then(|t| {
                t.format(&time::format_description::well_known::Rfc3339).ok()
            }),
        }),
    )
}

#[cfg(test)]
mod unclaimable_tests {
    use super::unclaimable;
    use crate::pg::approval::{ApprovalQueueEntry, QueueStatus};
    use axum::response::IntoResponse as _;

    #[tokio::test]
    async fn an_entry_decided_first_by_somebody_else_is_a_409_naming_them() {
        let mut entry = ApprovalQueueEntry::pending(
            uuid::Uuid::nil(),
            55_001,
            None,
            crate::freigabe::ApprovalReasonCode::AcceptHeld.into(),
            time::macros::datetime!(2026-11-05 09:00 UTC),
            "t".into(),
            "test-regel",
        );
        entry.status = QueueStatus::Approved;
        entry.decided_by = Some("erika".into());
        entry.decided_at = Some(time::macros::datetime!(2026-11-05 08:15 UTC));
        let resp = unclaimable(entry.id, Some(&entry)).into_response();
        assert_eq!(resp.status(), axum::http::StatusCode::CONFLICT);
        let body = axum::body::to_bytes(resp.into_body(), 4096)
            .await
            .expect("body");
        let json: serde_json::Value = serde_json::from_slice(&body).expect("json");
        assert_eq!(json["code"], "already_decided");
        assert_eq!(json["decided_by"], "erika");
        assert_eq!(json["decided_at"], "2026-11-05T08:15:00Z");

        let absent = unclaimable(uuid::Uuid::nil(), None).into_response();
        assert_eq!(absent.status(), axum::http::StatusCode::NOT_FOUND);
    }
}
