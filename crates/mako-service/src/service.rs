//! The daemon lifecycle runner — the SDK owns startup → serve → shutdown so a
//! service `main` shrinks to *config type + routes + workers*.
//!
//! Every mako daemon repeats the same spine: init tracing, load config, connect
//! a tuned `PostgreSQL` pool, run migrations, wire a shutdown token, assemble the
//! infra routes (health / metrics / tracing), bind, and serve with graceful
//! shutdown. [`run`] owns all of it; a daemon implements [`Daemon`] (its config
//! type, name, how to build its domain router + workers) and its `main` becomes:
//!
//! ```rust,no_run
//! # use mako_service::service::{Daemon, ServiceConfig, ServiceContext};
//! # use mako_service::config::DatabaseConfig;
//! # use axum::Router;
//! # #[derive(serde::Deserialize)]
//! # struct MyConfig { database: DatabaseConfig, http_addr: String }
//! # impl ServiceConfig for MyConfig {
//! #     fn database(&self) -> Option<&DatabaseConfig> { Some(&self.database) }
//! #     fn bind_addr(&self) -> String { self.http_addr.clone() }
//! # }
//! struct MyService;
//! impl Daemon for MyService {
//!     type Config = MyConfig;
//!     const NAME: &'static str = "myservice";
//!     const VERSION: &'static str = env!("CARGO_PKG_VERSION");
//!
//!     async fn build(cfg: std::sync::Arc<MyConfig>, ctx: ServiceContext) -> anyhow::Result<Router> {
//!         // spawn workers on ctx.shutdown; build the domain router with ctx.pool …
//!         Ok(Router::new())
//!     }
//! }
//!
//! #[tokio::main]
//! async fn main() -> anyhow::Result<()> {
//!     mako_service::service::run::<MyService>().await
//! }
//! ```
//!
//! What the runner does NOT own is deliberately left to [`Daemon::build`]:
//! domain routes, background workers, and any service-specific wiring (OIDC
//! verifier, MCP auth, event-bus). Those need the daemon's own config and state,
//! so they belong with the daemon — the runner owns only the universal spine.

use std::sync::Arc;

use anyhow::Context as _;
use serde::de::DeserializeOwned;
use sqlx::PgPool;
use tokio_util::sync::CancellationToken;

use crate::config::DatabaseConfig;

/// A daemon's config exposes the shared blocks the runner needs.
///
/// Implement it on the service's own `Config` struct (which embeds
/// [`DatabaseConfig`] under `[database]` and carries a bind address), so the
/// runner can build the pool and bind the listener without knowing the rest of
/// the config shape.
pub trait ServiceConfig: DeserializeOwned + Send + Sync + 'static {
    /// The `[database]` block (URL + pool tuning), or `None` for a stateless
    /// daemon (no pool is connected, no migrations run, readiness is
    /// [`Daemon::ready`] alone).
    fn database(&self) -> Option<&DatabaseConfig>;
    /// The socket address to bind, e.g. `"0.0.0.0:8580"` — owned so a service may
    /// format it from a port field.
    fn bind_addr(&self) -> String;
    /// The `[oidc]` block, when the daemon has one: the runner adds its
    /// findings ([`crate::oidc::OidcConfig::befunde`]) to every readiness report,
    /// so the demo sign-in is reported wherever it is on.
    #[cfg(feature = "oidc")]
    fn oidc(&self) -> Option<&crate::oidc::OidcConfig> {
        None
    }
}

/// Resolved infrastructure handed to [`Daemon::build`]. `http` and the (optional)
/// pool are cheap to clone (`Arc`-backed); `shutdown` is the token every
/// background worker should observe.
#[derive(Clone)]
pub struct ServiceContext {
    /// The tuned `PostgreSQL` pool (`application_name` = the service name), or
    /// `None` for a stateless daemon. Use [`ServiceContext::pool`] when the
    /// daemon has a database.
    pub pool: Option<PgPool>,
    /// The shared inter-service HTTP client (timeouts + no-redirect SSRF guard).
    pub http: reqwest::Client,
    /// Cancelled on SIGINT/SIGTERM — pass `.clone()` to every worker.
    pub shutdown: CancellationToken,
    /// The report the runner built from the loaded config at boot — the
    /// findings, the policy and the identities. Serve it with
    /// [`crate::setup::router`].
    pub einrichtung: Arc<crate::setup::Einrichtung>,
}

impl ServiceContext {
    /// The pool, for a daemon that has a database.
    ///
    /// # Panics
    ///
    /// Panics if this daemon's [`ServiceConfig::database`] returned `None` — a
    /// DB-less daemon must not reach for a pool.
    #[must_use]
    pub fn pool(&self) -> &PgPool {
        self.pool
            .as_ref()
            .expect("ServiceContext::pool(): this daemon's ServiceConfig::database() is None")
    }
}

/// A further port a daemon serves besides [`ServiceConfig::bind_addr`] — an
/// AS4 endpoint, a partner API — returned by [`Daemon::listeners`].
///
/// The runner binds it, merges `/health/*` into it before any of its own
/// layers (so a probe on that port is neither authenticated nor
/// rate-limited), serves it on the shutdown token every port shares, and joins
/// it with the main port.
pub struct Listener {
    /// What the port is for, as logged at bind.
    pub name: &'static str,
    /// The socket address to bind.
    pub addr: String,
    /// The port's router, with the daemon's own layers already applied.
    pub router: axum::Router,
}

/// A mako daemon. The SDK ([`run`]) owns the lifecycle; the implementor supplies
/// the config type, the service name, and how to build the domain router +
/// workers from resolved infrastructure.
pub trait Daemon: Send + 'static {
    /// The service's config type (implements [`ServiceConfig`]).
    type Config: ServiceConfig;

    /// Service name — the config prefix (`NAME.toml` / `NAME_…` env vars), the
    /// tracing target, and the pool's `application_name`.
    const NAME: &'static str;

    /// The application package version reported at startup and by the setup API.
    const VERSION: &'static str;

    /// Apply schema (`sqlx::migrate!`, `outbox::ensure_schema`, …) before the
    /// router is built. Only called when the daemon has a database. `pool` is
    /// connected as the migration role — `[database] migration_url` when set,
    /// `url` otherwise — so the runtime role needs no DDL. Default: nothing.
    ///
    /// # Errors
    ///
    /// Return an error to abort startup (a service that cannot migrate must not
    /// start serving).
    fn migrate(
        _cfg: &Self::Config,
        _pool: &PgPool,
    ) -> impl std::future::Future<Output = anyhow::Result<()>> + Send {
        async { Ok(()) }
    }

    /// An extra readiness check beyond the built-in DB ping (a queue depth, a
    /// downstream probe via `ctx.http`, …). Default: always ready. For a daemon
    /// with a database, `/health/ready` returns 200 only when the DB ping **and**
    /// this both pass; for a stateless daemon this is the sole readiness signal.
    fn ready(_ctx: &ServiceContext) -> impl std::future::Future<Output = bool> + Send {
        async { true }
    }

    /// One extra `tracing` layer, installed before the filter and the formatter.
    ///
    /// The seam for a daemon that embeds a library which *emits* metrics without
    /// choosing an exporter. `agentplane` publishes its whole instrument
    /// catalogue as `tracing` events on a dedicated target and leaves the bridge
    /// to its embedder — so `agentd` returns a layer here that turns those
    /// events into Prometheus series on the same registry `GET /metrics` serves.
    /// Without it the plane's counters are emitted and collected by nobody,
    /// which reads on a dashboard exactly like a plane where nothing happens.
    ///
    /// Called once, before the config is loaded, so it takes no arguments and
    /// must not need any. Default: no extra layer.
    fn tracing_layer() -> Option<crate::ExtraLayer> {
        None
    }

    /// Every finding about a config that loads but cannot behave as
    /// documented — values that contradict each other, a removed key, a posture
    /// that must be asked for by name, a certificate about to expire. Default:
    /// none.
    ///
    /// Return **every** finding, not the first: a config with two defects
    /// reports both. Each names the setting's path, and where a document fixes
    /// the rule, the document ([`crate::findings::Befund`]). A
    /// [`crate::findings::Schwere::Blockiert`] refuses the boot; a
    /// [`crate::findings::Schwere::Warnung`] is logged at every boot. The runner
    /// calls it from `--check-config`, `--print-config` and before
    /// [`Daemon::build`] at boot, from one place, and serves the same list at
    /// `GET /admin/einrichtung`, so what refuses a boot and what an operator is
    /// shown cannot disagree. Never refuse with an error value here —
    /// `cargo xtask check-config-findings` refuses a `bail!` or `anyhow!` in a
    /// `validate`.
    fn validate(_cfg: &Self::Config) -> Vec<crate::findings::Befund> {
        Vec::new()
    }

    /// The identities this config acts as, for the deployment checklist's
    /// cross-daemon comparison. Default: none.
    fn parteien(_cfg: &Self::Config) -> Vec<crate::setup::Partei> {
        Vec::new()
    }

    /// The operator policy and posture this config runs under. Default: none.
    ///
    /// The runner logs it at startup (`info` per setting, `warn` per insecure
    /// posture and per setting past its review date), exports it as
    /// `mako_policy_info`, prints it from `--print-config` and, for a daemon
    /// with a database, appends every changed value to `service_policy_log`.
    /// A daemon that reports a policy setting serves the same report at
    /// `GET /api/v1/policy` through [`crate::policy::router`].
    fn policy(_cfg: &Self::Config) -> crate::policy::PolicyReport {
        crate::policy::PolicyReport::default()
    }

    /// Further ports besides [`ServiceConfig::bind_addr`], built after
    /// [`Daemon::build`]. Default: none.
    ///
    /// # Errors
    ///
    /// Return an error to abort startup.
    fn listeners(
        _cfg: Arc<Self::Config>,
        _ctx: ServiceContext,
    ) -> impl std::future::Future<Output = anyhow::Result<Vec<Listener>>> + Send {
        async { Ok(Vec::new()) }
    }

    /// Routes for the operations listener, beside `/metrics`: the gauges a
    /// daemon reads from its store at scrape time. They carry no token, so they
    /// never belong in [`Daemon::build`], whose port is public;
    /// `cargo xtask check-runner-routes` holds that. Default: none.
    fn operations(_cfg: &Arc<Self::Config>, _ctx: &ServiceContext) -> axum::Router {
        axum::Router::new()
    }

    /// Build the domain [`axum::Router`] and spawn background workers on
    /// `ctx.shutdown`. The runner merges this with the infra routes (health,
    /// metrics, tracing) — do not add those here.
    ///
    /// # Errors
    ///
    /// Return an error to abort startup.
    fn build(
        cfg: Arc<Self::Config>,
        ctx: ServiceContext,
    ) -> impl std::future::Future<Output = anyhow::Result<axum::Router>> + Send;
}

/// Bind the operations socket on loopback unless the deployment selects an address.
///
/// # Errors
/// Returns an error for an invalid or unavailable `MAKO_OPERATIONS_ADDR`.
#[must_use = "the operations socket must be served"]
pub async fn operations_listener() -> anyhow::Result<tokio::net::TcpListener> {
    let addr = match std::env::var("MAKO_OPERATIONS_ADDR") {
        Ok(value) => value
            .parse::<std::net::SocketAddr>()
            .context("invalid MAKO_OPERATIONS_ADDR")?,
        Err(std::env::VarError::NotPresent) => std::net::SocketAddr::from(([127, 0, 0, 1], 0)),
        Err(error) => return Err(error).context("read MAKO_OPERATIONS_ADDR"),
    };
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .with_context(|| format!("bind operations socket {addr}"))?;
    tracing::info!(address=%listener.local_addr()?, "operations listener bound");
    Ok(listener)
}

/// Run a [`Daemon`]'s full lifecycle: init tracing, load config, connect a tuned
/// pool (with `application_name`), migrate, build the router + workers, mount the
/// infra routes, and serve with graceful SIGINT/SIGTERM shutdown.
///
/// # Errors
///
/// Propagates any startup failure (config, pool connect, migration, bind) and
/// the final serve error.
pub async fn run<D: Daemon>() -> anyhow::Result<()> {
    // Handled before tracing, config or a port: `--help` must print on a
    // machine with no config at all, and `--check` is the container
    // HEALTHCHECK, which binds nothing.
    match Mode::parse(std::env::args().skip(1)) {
        Ok(Mode::Help) => {
            print!("{}", usage(D::NAME));
            return Ok(());
        }
        Ok(Mode::PrintConfig) => return print_config::<D>(),
        Ok(Mode::CheckConfig { json }) => {
            let (out, bereit) = check_config::<D>(crate::load_config(D::NAME), json);
            print!("{out}");
            anyhow::ensure!(bereit, "{} config has blocking findings", D::NAME);
            return Ok(());
        }
        Ok(Mode::Check) => return health_check::<D>().await,
        Ok(Mode::Serve) => {}
        Err(arg) => {
            eprint!("{}", usage(D::NAME));
            anyhow::bail!("unknown argument {arg:?}");
        }
    }

    // Keep the tracing/OTel guard alive until serve returns (dropping it flushes
    // spans), so bind it to a name that lives for the whole function.
    let _guard = crate::init_tracing_from_env_with(D::NAME, D::tracing_layer());

    let cfg: D::Config = crate::load_config(D::NAME)?;
    serve::<D>(cfg, crate::shutdown::token()).await
}

/// Run the schema steps as the role that owns the schema.
///
/// With `[database] migration_url` set, a one-connection pool on it runs
/// [`Daemon::migrate`] and the `service_policy_log` DDL and is closed again, so
/// the runtime pool's role needs no `CREATE`; without it, `runtime` does both,
/// as a single-role deployment always has.
async fn migrate_as_owner<D: Daemon>(
    cfg: &D::Config,
    db: &DatabaseConfig,
    runtime: &PgPool,
    policy_schema: bool,
) -> anyhow::Result<()> {
    let owner = match &db.migration_url {
        Some(raw) => {
            let url = crate::config::resolve_env(raw).context("resolve database migration_url")?;
            let options: sqlx::postgres::PgConnectOptions =
                url.parse().context("parse database migration_url")?;
            Some(
                sqlx::postgres::PgPoolOptions::new()
                    .max_connections(1)
                    .acquire_timeout(std::time::Duration::from_secs(db.acquire_timeout_secs))
                    .connect_with(options.application_name(&format!("{}-migrate", D::NAME)))
                    .await
                    .context("connect the migration role")?,
            )
        }
        None => None,
    };
    let pool = owner.as_ref().unwrap_or(runtime);
    D::migrate(cfg, pool).await.context("run migrations")?;
    if policy_schema {
        crate::policy::ensure_schema(pool)
            .await
            .context("ensure service_policy_log schema")?;
    }
    if let Some(role) = crate::config::runtime_role(db)? {
        for grant in public_grants(&role) {
            sqlx::query(crate::sql::dynamic(grant))
                .execute(pool)
                .await
                .context("grant the runtime role the service schema")?;
        }
    }
    if let Some(owner) = owner {
        owner.close().await;
    }
    Ok(())
}

/// What a runtime role needs on the tables a migration role created in
/// `public`: data access, no DDL. A table that must stay append-only says so
/// with its own trigger, which holds against this grant.
fn public_grants(role: &str) -> [String; 4] {
    let r = format!("\"{}\"", role.replace('"', "\"\""));
    [
        format!("GRANT USAGE ON SCHEMA public TO {r}"),
        format!("GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA public TO {r}"),
        format!("GRANT USAGE, SELECT, UPDATE ON ALL SEQUENCES IN SCHEMA public TO {r}"),
        format!("GRANT EXECUTE ON ALL FUNCTIONS IN SCHEMA public TO {r}"),
    ]
}

/// Everything [`run`] does once the config is loaded: validate, report, pool,
/// migrations, `service_policy_log`, build, bind every port, serve until
/// `shutdown` is cancelled.
///
/// # Errors
///
/// As [`run`].
pub async fn serve<D: Daemon>(cfg: D::Config, shutdown: CancellationToken) -> anyhow::Result<()> {
    serve_bound::<D>(cfg, shutdown, operations_listener().await?).await
}

async fn serve_bound<D: Daemon>(
    cfg: D::Config,
    shutdown: CancellationToken,
    operations: tokio::net::TcpListener,
) -> anyhow::Result<()> {
    let einrichtung = Arc::new(validate_config::<D>(&cfg)?);
    let report = &einrichtung.policy;
    report.log(D::NAME, time::OffsetDateTime::now_utc());
    crate::policy::export_metric(D::NAME, report);
    let cfg = Arc::new(cfg);

    // Stateless daemons have no `[database]`: skip pool + migrations entirely.
    let pool: Option<PgPool> = if let Some(db) = cfg.database() {
        let url = crate::config::resolve_env(&db.url).context("resolve database url")?;
        let pool = db
            .connect(&url, D::NAME)
            .await
            .context("connect database pool")?;
        migrate_as_owner::<D>(&cfg, db, &pool, !report.is_empty()).await?;
        if !report.is_empty() {
            let changes = crate::policy::record(&pool, D::NAME, report)
                .await
                .context("record the policy report in service_policy_log")?;
            crate::policy::log_changes(D::NAME, &changes);
        }
        Some(pool)
    } else {
        None
    };

    let ctx = ServiceContext {
        pool,
        http: crate::http::default_client(),
        shutdown: shutdown.clone(),
        einrichtung: Arc::clone(&einrichtung),
    };
    // Keep a clone for the readiness probe and the further ports; `build`
    // consumes `ctx`.
    let ready_ctx = ctx.clone();

    let domain = D::build(Arc::clone(&cfg), ctx)
        .await
        .context("build service router")?;
    let extra = D::listeners(Arc::clone(&cfg), ready_ctx.clone())
        .await
        .context("build further listeners")?;

    let app = mount::<D>(domain, ready_ctx.clone());

    let mut ports = Vec::with_capacity(2 + extra.len());
    let probes = ready_ctx.clone();
    let ops = crate::ServiceBuilder::new()
        .merge(crate::health::operations_routes(move || {
            readiness::<D>(probes.clone())
        }))
        .merge(D::operations(&cfg, &ready_ctx))
        .with_metrics()
        .with_trace_layer()
        .build();
    ports.push(("operations", operations, ops));
    let addr = cfg.bind_addr();
    let listener = tokio::net::TcpListener::bind(&addr)
        .await
        .with_context(|| format!("bind {addr}"))?;
    ports.push(("http", listener, app));
    for l in extra {
        let listener = tokio::net::TcpListener::bind(&l.addr)
            .await
            .with_context(|| format!("bind {} ({})", l.addr, l.name))?;
        ports.push((l.name, listener, mount::<D>(l.router, ready_ctx.clone())));
    }
    serve_all(ports, shutdown).await
}

/// Serve every port on one shutdown token and join them all.
///
/// A port that fails cancels the token, so the others drain and stop rather
/// than leaving a daemon that answers on half its ports; the first error is
/// returned once every port has stopped.
async fn serve_all(
    ports: Vec<(&'static str, tokio::net::TcpListener, axum::Router)>,
    shutdown: CancellationToken,
) -> anyhow::Result<()> {
    let mut tasks = tokio::task::JoinSet::new();
    for (name, listener, app) in ports {
        let ct = shutdown.clone();
        tasks.spawn(async move {
            let r = crate::shutdown::serve(listener, app, ct.clone())
                .await
                .with_context(|| format!("serve the {name} port"));
            if r.is_err() {
                ct.cancel();
            }
            r
        });
    }
    let mut first_err = None;
    while let Some(joined) = tasks.join_next().await {
        let r = joined.map_err(anyhow::Error::from).and_then(|r| r);
        if let Err(e) = r
            && first_err.is_none()
        {
            first_err = Some(e);
        }
    }
    first_err.map_or(Ok(()), Err)
}

/// The report of `cfg`: [`Daemon::validate`], [`Daemon::policy`] and
/// [`Daemon::parteien`] — what `--check-config`, `GET /admin/einrichtung`,
/// `--print-config` and boot all read, from this one function.
#[must_use]
pub fn setup_report<D: Daemon>(cfg: &D::Config) -> crate::setup::Einrichtung {
    #[cfg(feature = "oidc")]
    let demo = crate::oidc::demo::admitted();
    #[cfg(not(feature = "oidc"))]
    let demo = false;
    setup_report_in::<D>(cfg, demo)
}

/// [`setup_report`] in a process that may (`demo`) or may not run the demo
/// sign-in.
#[cfg_attr(
    not(feature = "oidc"),
    expect(unused_variables, reason = "only the `[oidc]` findings read it")
)]
fn setup_report_in<D: Daemon>(cfg: &D::Config, demo: bool) -> crate::setup::Einrichtung {
    #[cfg_attr(
        not(feature = "oidc"),
        expect(unused_mut, reason = "only the `[oidc]` findings extend the list")
    )]
    let mut befunde = D::validate(cfg);
    #[cfg(feature = "oidc")]
    if let Some(oidc) = cfg.oidc() {
        befunde.extend(oidc.befunde("oidc", demo));
    }
    crate::setup::Einrichtung::neu(
        D::NAME,
        D::VERSION,
        befunde,
        D::policy(cfg),
        D::parteien(cfg),
    )
}

/// [`setup_report`], refused when a finding blocks and with every warning
/// logged — what `--print-config` and boot both run, so the two cannot
/// disagree.
///
/// # Errors
///
/// Every blocking finding, as a [`crate::findings::Verweigerung`].
pub fn validate_config<D: Daemon>(cfg: &D::Config) -> anyhow::Result<crate::setup::Einrichtung> {
    startbar::<D>(setup_report::<D>(cfg))
}

/// `e`, its findings logged, or the refusal its blocking ones amount to.
fn startbar<D: Daemon>(e: crate::setup::Einrichtung) -> anyhow::Result<crate::setup::Einrichtung> {
    crate::findings::log(D::NAME, &e.befunde);
    if e.bereit {
        Ok(e)
    } else {
        let blockiert = e
            .befunde
            .into_iter()
            .filter(crate::findings::Befund::ist_blockiert)
            .collect();
        Err(anyhow::Error::new(crate::findings::Verweigerung(blockiert))
            .context(format!("{} config is invalid", D::NAME)))
    }
}

/// The `--check-config` output for a load result, and whether it is ready.
///
/// A config that does not load reports each loader problem as a blocking
/// finding at its path, so the check names everything at once either way.
/// With `json`, the output is exactly what `GET /admin/einrichtung` serves.
#[must_use]
pub fn check_config<D: Daemon>(
    geladen: Result<D::Config, crate::ConfigError>,
    json: bool,
) -> (String, bool) {
    let e = match geladen {
        Ok(cfg) => setup_report::<D>(&cfg),
        Err(err) => crate::setup::Einrichtung::neu(
            D::NAME,
            D::VERSION,
            err.problems()
                .iter()
                .map(crate::findings::Befund::aus_config_problem)
                .collect(),
            crate::policy::PolicyReport::default(),
            Vec::new(),
        ),
    };
    let out = if json {
        let mut s = serde_json::to_string_pretty(&e).unwrap_or_default();
        s.push('\n');
        s
    } else {
        e.text()
    };
    (out, e.bereit)
}

async fn readiness<D: Daemon>(ctx: ServiceContext) -> bool {
    let db_ok = match &ctx.pool {
        Some(pool) => db_ready(pool).await,
        None => true,
    };
    db_ok && D::ready(&ctx).await
}

fn mount<D: Daemon>(domain: axum::Router, ready_ctx: ServiceContext) -> axum::Router {
    // Router::layer wraps only routes already merged. Observe the domain without exporting metrics on it.
    let app = crate::ServiceBuilder::new()
        .with_health(move || readiness::<D>(ready_ctx.clone()))
        .merge(domain)
        .with_trace_layer()
        .build();
    #[cfg(feature = "metrics")]
    let app = {
        crate::metrics::init_metrics();
        app.layer(axum::middleware::from_fn(
            crate::metrics::recording_middleware,
        ))
    };
    app
}

/// Build `D`'s router the way [`run`] does — [`Daemon::build`], then the infra
/// routes — without binding a port or reaching a database.
///
/// The startup test every daemon carries. A route axum refuses (a `/:id`
/// capture under axum 0.8), a merge collision with the runner's
/// `/health/*`, or a `build` that panics on its own config all fail here, in
/// `cargo test`, instead of when the container starts.
///
/// A daemon with a database gets a **lazy** pool on an address nothing listens
/// on: `build` may hand it to workers and routers, and a statement executed
/// against it fails fast instead of connecting. The shutdown token is cancelled
/// once the router is built, so the workers `build` spawned stop. The demo
/// sign-in is admitted as under `MAKO_DEMO=1`.
///
/// # Errors
///
/// Whatever [`Daemon::build`] refuses — a config that must not start.
#[cfg(feature = "testing")]
pub async fn build_for_test<D: Daemon>(cfg: D::Config) -> anyhow::Result<axum::Router> {
    let einrichtung = startbar::<D>(setup_report_in::<D>(&cfg, true))?;
    crate::policy::export_metric(D::NAME, &einrichtung.policy);
    let pool = match cfg.database() {
        Some(_) => Some(
            sqlx::postgres::PgPoolOptions::new()
                .acquire_timeout(std::time::Duration::from_millis(200))
                .connect_lazy("postgres://startup-test@127.0.0.1:1/startup-test")
                .context("lazy pool")?,
        ),
        None => None,
    };
    build_with::<D>(cfg, pool, einrichtung).await
}

/// [`build_for_test`] against a real database: [`Daemon::migrate`] runs on
/// `pool` first, as at boot.
///
/// For a daemon whose `build` itself reaches the database — one that connects
/// a store of its own from `[database] url` — and therefore cannot start on a
/// lazy pool. Point `cfg`'s `[database] url` at the same database.
///
/// # Errors
///
/// A failed migration, or whatever [`Daemon::build`] refuses.
#[cfg(feature = "testing")]
pub async fn build_for_test_on<D: Daemon>(
    cfg: D::Config,
    pool: PgPool,
) -> anyhow::Result<axum::Router> {
    let einrichtung = startbar::<D>(setup_report_in::<D>(&cfg, true))?;
    crate::policy::export_metric(D::NAME, &einrichtung.policy);
    let db = cfg
        .database()
        .context("build_for_test_on needs a [database] block")?;
    migrate_as_owner::<D>(&cfg, db, &pool, true).await?;
    build_with::<D>(cfg, Some(pool), einrichtung).await
}

#[cfg(feature = "testing")]
async fn build_with<D: Daemon>(
    cfg: D::Config,
    pool: Option<PgPool>,
    einrichtung: crate::setup::Einrichtung,
) -> anyhow::Result<axum::Router> {
    let shutdown = CancellationToken::new();
    let ctx = ServiceContext {
        pool,
        http: crate::http::default_client(),
        shutdown: shutdown.clone(),
        einrichtung: Arc::new(einrichtung),
    };
    let ready_ctx = ctx.clone();
    let domain = D::build(Arc::new(cfg), ctx).await;
    shutdown.cancel();
    Ok(mount::<D>(domain?, ready_ctx))
}

/// What the command line asks the runner to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// No argument: start the daemon.
    Serve,
    /// `--check`: probe the running instance's readiness.
    Check,
    /// `-h` / `--help`: print usage, read nothing.
    Help,
    /// `--print-config`: print the merged config layers, secrets redacted, check
    /// them as boot does, and print the policy report.
    PrintConfig,
    /// `--check-config [--json]`: print every finding, exit non-zero on a
    /// blocking one.
    CheckConfig {
        /// `--json`: the `GET /admin/einrichtung` body.
        json: bool,
    },
}

impl Mode {
    /// The first recognised flag wins; an unrecognised one is refused rather
    /// than ignored, so `--chek` does not start a daemon. `--json` is a
    /// modifier of `--check-config` and refused anywhere else.
    fn parse(args: impl IntoIterator<Item = String>) -> Result<Self, String> {
        let mut mode = Self::Serve;
        let mut json = false;
        for arg in args {
            let next = match arg.as_str() {
                "-h" | "--help" => Self::Help,
                "--check" => Self::Check,
                "--print-config" => Self::PrintConfig,
                "--check-config" => Self::CheckConfig { json: false },
                "--json" => {
                    json = true;
                    continue;
                }
                _ => return Err(arg),
            };
            if mode == Self::Serve {
                mode = next;
            }
        }
        match mode {
            Self::CheckConfig { .. } => Ok(Self::CheckConfig { json }),
            _ if json => Err("--json".to_owned()),
            m => Ok(m),
        }
    }
}

/// The `--help` text: the flags, where the config comes from, and the env
/// prefix — everything needed to write a first config without reading source.
fn usage(name: &str) -> String {
    let prefix = crate::config::env_prefix(name);
    format!(
        "{name} — a mako service daemon

Usage: {name} [--check | --check-config [--json] | --print-config | --help]

Options:
  (none)          start the daemon
  --check         probe the running instance's /health/ready and exit 0 when ready
  --check-config  print every configuration finding — path, severity, source —
                  and exit non-zero on a blocking one; --json prints the body
                  GET /admin/einrichtung serves
  --print-config  print the merged file + environment config (secrets redacted),
                  report every missing, unknown or invalid key, run the
                  daemon's own validation and print the policy it runs under
  -h, --help      print this text

Configuration:
  file            ${prefix}CONFIG, else ./{name}.toml (absent: environment only)
  environment     {prefix}<KEY> overrides a key; nested keys join with `__`
                  ({prefix}DATABASE__URL sets [database] url)
  secrets         {prefix}<KEY>_FILE reads the value from a file;
                  a value \"env:VAR\" in the file reads it from VAR
  logging         {prefix}LOG_LEVEL, {prefix}LOG_FORMAT, RUST_LOG
"
    )
}

/// The `--print-config` path: the merged layers as TOML, then the same checks
/// startup runs — loading, [`Daemon::validate`] — and the policy report, so a
/// config can be validated without a database.
///
/// # Errors
///
/// Returns the [`ConfigError`](crate::ConfigError) when the config would not
/// load.
fn print_config<D: Daemon>() -> anyhow::Result<()> {
    print!("{}", crate::config::render_config(D::NAME, None)?);
    let cfg: D::Config = crate::load_config(D::NAME)?;
    let einrichtung = validate_config::<D>(&cfg)?;
    for b in &einrichtung.befunde {
        println!("# {}: {b}", b.schwere.as_str());
    }
    let report = &einrichtung.policy;
    if !report.is_empty() {
        println!("\n# The policy and posture this config runs under:");
        for line in report.lines(D::NAME) {
            println!("# {line}");
        }
    }
    Ok(())
}

/// The `--check` path: GET the running instance's `/health/ready` on loopback and
/// exit 0 (ready) or non-zero — the distroless-friendly container HEALTHCHECK
/// (no shell/curl in the image).
///
/// # Errors
///
/// Returns `Err` when the config cannot load or the instance is not ready.
async fn health_check<D: Daemon>() -> anyhow::Result<()> {
    let cfg: D::Config = crate::load_config(D::NAME)?;
    // Probe loopback regardless of the bind interface (0.0.0.0 → 127.0.0.1).
    let port = cfg
        .bind_addr()
        .rsplit(':')
        .next()
        .unwrap_or("8080")
        .to_owned();
    probe_readiness(port.parse().context("configured HTTP port")?).await
}

/// Probes the running service's HTTP readiness on the local port.
///
/// # Errors
///
/// Returns an error when the service is unreachable or reports an unhealthy status.
pub async fn probe_readiness(port: u16) -> anyhow::Result<()> {
    let url = format!("http://127.0.0.1:{port}/health/ready");
    let resp = crate::http::default_client()
        .get(&url)
        .send()
        .await
        .context("health-check request")?;
    anyhow::ensure!(
        resp.status().is_success(),
        "not ready: HTTP {}",
        resp.status()
    );
    Ok(())
}

/// A bounded `SELECT 1` liveness ping against the pool. `false` (not a hang) when
/// the DB is unreachable within 2 s, so a dead-DB pod is marked `NotReady` and
/// pulled from rotation instead of accepting traffic it cannot serve.
async fn db_ready(pool: &PgPool) -> bool {
    let ping = sqlx::query("SELECT 1").execute(pool);
    matches!(
        tokio::time::timeout(std::time::Duration::from_secs(2), ping).await,
        Ok(Ok(_))
    )
}

#[cfg(test)]
mod mode_tests {
    use super::{Mode, usage};

    fn parse(args: &[&str]) -> Result<Mode, String> {
        Mode::parse(args.iter().map(|a| (*a).to_owned()))
    }

    #[test]
    fn no_argument_serves() {
        assert_eq!(parse(&[]), Ok(Mode::Serve));
    }

    #[test]
    fn help_is_recognised_in_both_spellings() {
        assert_eq!(parse(&["--help"]), Ok(Mode::Help));
        assert_eq!(parse(&["-h"]), Ok(Mode::Help));
    }

    #[test]
    fn check_and_print_config_are_recognised() {
        assert_eq!(parse(&["--check"]), Ok(Mode::Check));
        assert_eq!(parse(&["--print-config"]), Ok(Mode::PrintConfig));
        assert_eq!(
            parse(&["--check-config"]),
            Ok(Mode::CheckConfig { json: false })
        );
        assert_eq!(
            parse(&["--json", "--check-config"]),
            Ok(Mode::CheckConfig { json: true })
        );
        assert_eq!(
            parse(&["--print-config", "--json"]),
            Err("--json".to_owned())
        );
    }

    /// A typo must not start the daemon as though no flag were given.
    #[test]
    fn an_unknown_argument_is_refused() {
        assert_eq!(parse(&["--chek"]), Err("--chek".to_owned()));
    }

    #[test]
    fn usage_names_the_file_and_the_env_prefix() {
        let text = usage("netzbilanzd");
        assert!(text.contains("NETZBILANZD_CONFIG"), "{text}");
        assert!(text.contains("./netzbilanzd.toml"), "{text}");
        assert!(text.contains("NETZBILANZD_DATABASE__URL"), "{text}");
    }
}

#[cfg(test)]
mod listener_tests {
    use std::sync::Arc;

    use axum::Router;
    use axum::http::StatusCode;

    use super::{Daemon, Listener, ServiceConfig, ServiceContext};

    #[derive(serde::Deserialize)]
    struct Cfg {
        main: String,
        extra: String,
    }
    impl ServiceConfig for Cfg {
        fn database(&self) -> Option<&crate::config::DatabaseConfig> {
            None
        }
        fn bind_addr(&self) -> String {
            self.main.clone()
        }
    }

    struct TwoPorts;
    impl Daemon for TwoPorts {
        type Config = Cfg;
        const NAME: &'static str = "two-ports";
        const VERSION: &'static str = env!("CARGO_PKG_VERSION");
        async fn build(_cfg: Arc<Cfg>, _ctx: ServiceContext) -> anyhow::Result<Router> {
            Ok(Router::new())
        }
        fn operations(_cfg: &Arc<Cfg>, _ctx: &ServiceContext) -> Router {
            Router::new().route("/twoports/metrics", axum::routing::get(|| async { "x" }))
        }
        async fn listeners(cfg: Arc<Cfg>, _ctx: ServiceContext) -> anyhow::Result<Vec<Listener>> {
            // The daemon's own layer refuses every request it wraps: a health
            // probe that answers 200 on this port was merged outside it.
            let router = Router::new()
                .route("/api/x", axum::routing::get(|| async { "x" }))
                .layer(axum::middleware::from_fn(
                    |_req: axum::extract::Request, _next: axum::middleware::Next| async {
                        axum::response::IntoResponse::into_response(StatusCode::UNAUTHORIZED)
                    },
                ));
            Ok(vec![Listener {
                name: "partner",
                addr: cfg.extra.clone(),
                router,
            }])
        }
    }

    fn free_port() -> u16 {
        std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port()
    }

    /// A second listener is bound, served with an unauthenticated
    /// `/health/live`, and stops with the main port on shutdown.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_declared_listener_is_served_with_health_outside_its_layers() {
        let (main, extra) = (free_port(), free_port());
        let cfg = Cfg {
            main: format!("127.0.0.1:{main}"),
            extra: format!("127.0.0.1:{extra}"),
        };
        let ct = tokio_util::sync::CancellationToken::new();
        let operations = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ops = operations.local_addr().unwrap().port();
        let task = tokio::spawn(super::serve_bound::<TwoPorts>(cfg, ct.clone(), operations));
        let client = reqwest::Client::new();
        let get = |port: u16, path: &str| {
            let url = format!("http://127.0.0.1:{port}{path}");
            let client = client.clone();
            async move {
                for _ in 0..100 {
                    if let Ok(r) = client.get(&url).send().await {
                        return r.status().as_u16();
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                }
                panic!("{url} never answered");
            }
        };
        assert_eq!(get(extra, "/health/live").await, 200);
        super::probe_readiness(main).await.unwrap();
        assert_eq!(get(extra, "/api/x").await, 401);
        assert_eq!(get(main, "/health/live").await, 200);
        assert_eq!(get(main, "/metrics").await, 404);
        assert_eq!(get(extra, "/metrics").await, 401);
        assert_eq!(get(ops, "/api/x").await, 404);
        assert_eq!(get(ops, "/twoports/metrics").await, 200);
        assert_eq!(get(main, "/twoports/metrics").await, 404);
        for endpoint in ["/livez", "/readyz", "/metrics"] {
            assert_eq!(get(ops, endpoint).await, 200);
        }
        #[cfg(feature = "metrics")]
        {
            let metrics = client
                .get(format!("http://127.0.0.1:{ops}/metrics"))
                .send()
                .await
                .unwrap()
                .text()
                .await
                .unwrap();
            assert!(
                metrics
                    .lines()
                    .any(|line| line.starts_with("mako_http_requests_total{")
                        && line.contains("path=\"/api/x\""))
            );
        }
        ct.cancel();
        task.await.unwrap().unwrap();
    }
}

#[cfg(test)]
mod einrichtung_tests {
    use std::sync::Arc;

    use axum::Router;

    use super::{Daemon, ServiceConfig, ServiceContext};
    use crate::findings::{Befund, Schwere};

    #[derive(serde::Deserialize)]
    struct Cfg {
        von: u32,
        bis: u32,
        quelle: String,
    }
    impl ServiceConfig for Cfg {
        fn database(&self) -> Option<&crate::config::DatabaseConfig> {
            None
        }
        fn bind_addr(&self) -> String {
            "127.0.0.1:0".to_owned()
        }
    }

    /// Two independent rules, each reporting its own finding.
    struct Zwei;
    impl Daemon for Zwei {
        type Config = Cfg;
        const NAME: &'static str = "zwei";
        const VERSION: &'static str = "7.2.1";
        fn validate(cfg: &Cfg) -> Vec<Befund> {
            let mut out = Vec::new();
            if cfg.von > cfg.bis {
                out.push(Befund::blockiert("bis", "`bis` liegt vor `von`"));
            }
            if cfg.quelle.trim().is_empty() {
                out.push(Befund::blockiert("quelle", "`quelle` ist leer"));
            }
            out
        }
        async fn build(_cfg: Arc<Cfg>, _ctx: ServiceContext) -> anyhow::Result<Router> {
            Ok(Router::new())
        }
    }

    fn zwei_defekte() -> Cfg {
        Cfg {
            von: 2,
            bis: 1,
            quelle: " ".to_owned(),
        }
    }

    /// A config with two defects reports both, not the first — in the
    /// boot refusal, in the report and in `--check-config`.
    #[test]
    fn a_config_with_two_defects_reports_both() {
        let e = super::setup_report::<Zwei>(&zwei_defekte());
        assert_eq!(e.version, "7.2.1");
        assert!(!e.bereit);
        let pfade: Vec<&str> = e.befunde.iter().map(|b| b.pfad.as_str()).collect();
        assert_eq!(pfade, ["bis", "quelle"]);
        let err = super::validate_config::<Zwei>(&zwei_defekte())
            .unwrap_err()
            .to_string();
        assert!(err.contains("zwei config is invalid"), "{err}");
        let chain = format!(
            "{:#}",
            super::validate_config::<Zwei>(&zwei_defekte()).unwrap_err()
        );
        assert!(
            chain.contains("[bis]") && chain.contains("[quelle]"),
            "{chain}"
        );
        let (text, bereit) = super::check_config::<Zwei>(Ok(zwei_defekte()), false);
        assert!(!bereit);
        assert!(
            text.contains("[bis]") && text.contains("[quelle]"),
            "{text}"
        );
    }

    /// A warning starts the daemon and is still reported.
    #[test]
    fn a_warning_does_not_block() {
        struct Warnt;
        impl Daemon for Warnt {
            type Config = Cfg;
            const NAME: &'static str = "warnt";
            const VERSION: &'static str = env!("CARGO_PKG_VERSION");
            fn validate(_cfg: &Cfg) -> Vec<Befund> {
                vec![Befund::warnung("x", "bald")]
            }
            async fn build(_cfg: Arc<Cfg>, _ctx: ServiceContext) -> anyhow::Result<Router> {
                Ok(Router::new())
            }
        }
        let e = super::validate_config::<Warnt>(&zwei_defekte()).expect("a warning starts");
        assert_eq!(e.befunde[0].schwere, Schwere::Warnung);
    }

    /// A config that does not load reports every loader problem as a
    /// finding at its path.
    #[test]
    fn a_config_that_does_not_load_reports_its_problems_as_findings() {
        let dir = std::env::temp_dir().join(format!("check-config-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("zwei.toml");
        std::fs::write(&file, "von = 1\nbis = \"x\"\nquelle = \"q\"\n").unwrap();
        let geladen = crate::load_config_file::<Cfg>("zwei", &file);
        std::fs::remove_dir_all(&dir).ok();
        let (json, bereit) = super::check_config::<Zwei>(geladen, true);
        assert!(!bereit);
        let e: crate::setup::Einrichtung = serde_json::from_str(&json).unwrap();
        assert!(e.befunde.iter().any(|b| b.pfad == "bis"), "{json}");
    }

    /// `--check-config --json` and `GET /admin/einrichtung` return the same
    /// findings for the same config.
    #[cfg(all(feature = "cedar", feature = "oidc"))]
    #[tokio::test]
    async fn check_config_json_and_the_route_agree() {
        use axum::Extension;
        use axum::body::Body;
        use axum::http::{Request, StatusCode};
        use tower::ServiceExt as _;

        let verifier = crate::oidc::OidcVerifier::from_jwks_for_testing(
            "https://idp.example",
            "svc",
            jsonwebtoken::jwk::JwkSet { keys: vec![] },
        )
        .with_service_keys(vec![crate::oidc::ServiceKey::new(
            secrecy::SecretString::from("k-1".to_owned()),
            "caller",
            "t1",
            vec!["NB".to_owned()],
            vec![],
        )]);
        let cedar = crate::cedar::CedarEnforcer::from_policy_str(
            r#"permit(principal, action == Action::"read-config", resource)
               when { context.principal_tenant == context.resource_tenant };"#,
        )
        .unwrap();
        let app = crate::setup::router(Arc::new(super::setup_report::<Zwei>(&zwei_defekte())))
            .layer(Extension(crate::oidc::ExpectedTenant("t1".to_owned())))
            .layer(Extension(Arc::new(cedar)))
            .layer(Extension(verifier));
        let call = |auth: Option<&str>| {
            let mut req = Request::get("/admin/einrichtung");
            if let Some(a) = auth {
                req = req.header("authorization", format!("Bearer {a}"));
            }
            app.clone().oneshot(req.body(Body::empty()).unwrap())
        };
        assert_eq!(call(None).await.unwrap().status(), StatusCode::UNAUTHORIZED);
        let ok = call(Some("k-1")).await.unwrap();
        assert_eq!(ok.status(), StatusCode::OK);
        let body = axum::body::to_bytes(ok.into_body(), 1 << 16).await.unwrap();
        let served: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let (json, _) = super::check_config::<Zwei>(Ok(zwei_defekte()), true);
        let printed: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(served, printed);
        assert_eq!(printed["befunde"].as_array().map(Vec::len), Some(2));
    }
}
