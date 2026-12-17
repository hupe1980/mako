//! `edmd` configuration — loaded from `edmd.toml` + `env:` substitution.
//!
//! # Minimal `edmd.toml`
//!
//! ```toml
//! [http]
//! addr = "0.0.0.0:8380"
//!
//! [database]
//! url = "env:DATABASE_URL"
//!
//! [identity]
//! tenant = "stadtwerke-musterstadt"
//!
//! [marktd]
//! url     = "http://marktd:8180"
//! api_key = "env:EDMD_MARKTD_API_KEY"
//!
//! [webhook]
//! inbound_secret     = "env:EDMD_INBOUND_SECRET"
//! erp_webhook_url    = "http://erp:9000/hooks/edmd"
//! erp_webhook_secret = "env:EDMD_ERP_WEBHOOK_SECRET"  # signs outbound events
//!
//! # Cold tier. The `storage_uri` scheme picks the warehouse backend (file /
//! # memory / s3 / gs / abfss); meterstore owns tiering through its watermark.
//! # [archive]
//! # enabled     = true
//! # storage_uri = "s3://my-bucket/edmd/warehouse"
//! # region      = "eu-central-1"
//! # # access_key_id / secret_access_key optional — omit to use an instance role.
//!
//! # [oidc]
//! # issuer   = "https://login.microsoftonline.com/{tenant-id}/v2.0"
//! # audience = "api://mako-edmd"
//! ```

use anyhow::Context as _;
use serde::Deserialize;

// ── meterstore / cold-tier config ───────────────────────────────────────────

/// In-process meterstore configuration.
///
/// meterstore runs **in-process** inside edmd and reads no config of its own —
/// every knob it needs is supplied here, through the `[archive]` section of
/// `edmd.toml`. meterstore owns tiering and retention through its watermark (there
/// is no edmd archival worker); this section says *where* the cold tier lives and
/// *when/how* intervals settle into it.
///
/// ```toml
/// [archive]
/// enabled             = true
/// storage_uri         = "s3://my-bucket/edmd/warehouse"
/// region              = "eu-central-1"
/// settlement_lag_days = 7
/// # access_key_id / secret_access_key optional — omit to use an instance role.
/// ```
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArchiveConfig {
    /// Enable the cold tier. When `false`, meterstore runs hot-only against an
    /// in-memory warehouse. Default: `false`.
    #[serde(default)]
    pub enabled: bool,
    /// Warehouse root URI meterstore writes Iceberg data files under. The scheme
    /// selects the object-store backend:
    ///
    /// - `file://` — local filesystem
    /// - `memory://` — in-process (dev / hot-only)
    /// - `s3://` (and S3-compatible `minio://` / `r2://`) — credentials below or
    ///   the instance-role chain
    /// - `gs://` — Google Cloud Storage (ADC credentials)
    /// - `abfss://` — Azure Data Lake (managed identity)
    #[serde(default)]
    pub storage_uri: String,
    /// Days after an interval occurs before it is **settled** — eligible to move
    /// from the mutable hot PostgreSQL tier into the append-only cold Iceberg
    /// tier. Below this age a reading can still be corrected in place. Default: 7.
    #[serde(default = "archive_default_settlement_lag_days")]
    pub settlement_lag_days: u32,
    /// How far each archival sweep advances the tiering watermark, in days —
    /// and the cold-tier partition granularity, which is the same step.
    /// Default: 1.
    #[serde(default = "archive_default_step_days")]
    pub archival_step_days: u32,
    /// Target Parquet file size in the cold tier, in MiB. Default: 512.
    #[serde(default = "archive_default_cold_file_mib")]
    pub cold_file_target_mib: u32,
    /// How often meterstore's in-process maintenance loop runs a tiering cycle
    /// (archives settled windows hot → cold, checks the tier invariant), in
    /// seconds. Without it settled intervals never leave the hot tier. Default:
    /// 3600 (hourly).
    #[serde(default = "archive_default_maintenance_interval_secs")]
    pub maintenance_interval_secs: u32,
    /// How long a **DDL** statement waits for its lock before giving up, in
    /// seconds. Default: 3.
    ///
    /// PostgreSQL grants locks in arrival order, so a statement queued behind
    /// an `ACCESS EXCLUSIVE` lock blocks every reader and writer that arrives
    /// after it — whether or not those would have conflicted with each other.
    /// meterstore issues DDL on two schedules nobody picks the timing of:
    /// archival detaches a partition, and an append reaching past the
    /// pre-created frontier makes the one it needs. Timed out, the statement
    /// gives up having changed nothing — the archival cycle reports `deferred`
    /// and an append gets a retryable error. Untimed, the same contention is an
    /// ingest outage that reads as "the database is slow".
    ///
    /// Raise it where the hot table carries long transactions by design; every
    /// second added is a second the whole table can stall for. `0` restores
    /// PostgreSQL's own queue-behind-me behaviour.
    #[serde(default = "archive_default_ddl_lock_timeout_secs")]
    pub ddl_lock_timeout_secs: u32,
    /// Object-store region for an `s3://` warehouse (or `AWS_REGION`).
    #[serde(default)]
    pub region: Option<String>,
    /// S3-compatible endpoint override (MinIO, Ceph, R2, LocalStack). Its presence
    /// switches on path-style addressing.
    #[serde(default)]
    pub endpoint_url: Option<String>,
    /// S3 access key ID. Prefer `"env:AWS_ACCESS_KEY_ID"`; **omit entirely** to use
    /// the instance-role / IRSA credential chain — the recommended production path.
    #[serde(default)]
    pub access_key_id: Option<String>,
    /// S3 secret access key. Prefer `"env:AWS_SECRET_ACCESS_KEY"`; omit to use the
    /// credential chain. GCS (`gs://`) and Azure (`abfss://`) use their platform
    /// chains (ADC / managed identity) and need no keys here.
    #[serde(default)]
    pub secret_access_key: Option<String>,
}

/// Hand-written to keep the object-store credentials out of the log, matching
/// what `meterstore::WarehouseAuth` does with the same two values. Presence is
/// printed — it decides whether the credential chain is used — the values are
/// not: an access key id is not a secret alone, but the pair in one line is.
impl std::fmt::Debug for ArchiveConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ArchiveConfig")
            .field("enabled", &self.enabled)
            .field("storage_uri", &self.storage_uri)
            .field("settlement_lag_days", &self.settlement_lag_days)
            .field("archival_step_days", &self.archival_step_days)
            .field("cold_file_target_mib", &self.cold_file_target_mib)
            .field("maintenance_interval_secs", &self.maintenance_interval_secs)
            .field("ddl_lock_timeout_secs", &self.ddl_lock_timeout_secs)
            .field("region", &self.region)
            .field("endpoint_url", &self.endpoint_url)
            .field("access_key_id", &self.access_key_id.is_some())
            .field("secret_access_key", &self.secret_access_key.is_some())
            .finish()
    }
}

/// `[privacy]` — the key that keeps an Article 17 erasure erased.
///
/// An erasure destroys the mapping between a MaLo and its pseudonymous
/// reference. Without a suppression key that is all it does, so the next
/// delivery for the same MaLo registers a fresh mapping and the linkage is back
/// — a replaying broker, a reprocessing job on an old offset or a nightly import
/// from a system that never learned is enough. The key lets an erasure record a
/// tombstone (`HMAC(key, identifier)`) that later registrations are refused
/// against, without keeping the identifier it was computed from.
///
/// ```toml
/// [privacy]
/// erasure_secret          = "env:EDMD_ERASURE_SECRET"
/// retired_erasure_secrets = ["env:EDMD_ERASURE_SECRET_2025"]
/// ```
///
/// **The key cannot be recovered and cannot be dropped.** A tombstone is a MAC
/// over an identifier that no longer exists anywhere, so a lost or replaced key
/// silently stops recognising every erasure recorded under it. Rotation is
/// therefore additive: move the outgoing key to `retired_erasure_secrets` and
/// put the new one in `erasure_secret`. Retired keys stay for as long as the
/// erasures they recorded must stay suppressed — indefinitely, under Art. 17.
#[derive(Clone, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct PrivacyConfig {
    /// The key new tombstones are written under. At least 32 bytes.
    /// Supports `"env:VAR_NAME"`.
    #[serde(default)]
    pub erasure_secret: Option<String>,
    /// Keys that wrote earlier tombstones and are still checked on every
    /// registration. Refused without `erasure_secret` — a ring of retired keys
    /// alone is a half-finished rotation in which nothing records new erasures.
    #[serde(default)]
    pub retired_erasure_secrets: Vec<String>,
}

/// Hand-written: these are the one secret whose loss cannot be repaired by
/// rotating it, so it must not reach a log. Presence and ring size are printed
/// because they decide whether suppression is enforced at all.
impl std::fmt::Debug for PrivacyConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PrivacyConfig")
            .field("erasure_secret", &self.erasure_secret.is_some())
            .field(
                "retired_erasure_secrets",
                &self.retired_erasure_secrets.len(),
            )
            .finish()
    }
}

fn archive_default_settlement_lag_days() -> u32 {
    7
}
fn archive_default_step_days() -> u32 {
    1
}
fn archive_default_cold_file_mib() -> u32 {
    512
}
fn archive_default_maintenance_interval_secs() -> u32 {
    3_600
}
fn archive_default_ddl_lock_timeout_secs() -> u32 {
    3
}

impl Default for ArchiveConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            storage_uri: String::new(),
            settlement_lag_days: archive_default_settlement_lag_days(),
            archival_step_days: archive_default_step_days(),
            cold_file_target_mib: archive_default_cold_file_mib(),
            maintenance_interval_secs: archive_default_maintenance_interval_secs(),
            ddl_lock_timeout_secs: archive_default_ddl_lock_timeout_secs(),
            region: None,
            endpoint_url: None,
            access_key_id: None,
            secret_access_key: None,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub http: HttpConfig,
    pub database: DatabaseConfig,
    pub identity: IdentityConfig,
    pub marktd: MarktdConfig,
    #[serde(default)]
    pub webhook: WebhookConfig,
    /// `[subscriptions]` — the outbound webhook endpoints integrators register
    /// on edmd's own `event_outbox` (`/api/v1/webhooks/*`, `/api/v1/events`).
    #[serde(default)]
    pub subscriptions: mako_service::subscriptions::SubscriptionsConfig,
    #[serde(default)]
    pub oidc: Option<OidcConfig>,
    /// MCP server authentication. Supports OIDC + API-key fallback, or dev mode.
    /// See `[mcp]` in TOML — e.g. `api_key = "env:EDMD_MCP_API_KEY"`.
    #[serde(default)]
    pub mcp: mako_service::mcp_auth::McpAuthConfig,
    /// Cold-tier warehouse for meterstore's Iceberg history. Disabled by default.
    #[serde(default)]
    pub archive: ArchiveConfig,
    /// Erasure suppression keys. See [`PrivacyConfig`].
    #[serde(default)]
    pub privacy: PrivacyConfig,
    /// Request rate limits, global and per tenant. See `[rate_limit]` in TOML.
    #[serde(default)]
    pub rate_limit: mako_service::RateLimitConfig,
    /// Kafka ingest consumer. Disabled unless the section is present with
    /// `enabled = true`. See [`KafkaIngestConfig`].
    #[serde(default)]
    pub kafka_ingest: Option<KafkaIngestConfig>,
    /// § 60 Abs. 1 MsbG confirmation loop for estimated/substituted readings.
    #[serde(default)]
    pub confirmation: ConfirmationConfig,
    /// §14a SMGW/CLS compliance sweep thresholds. See [`SmgwConfig`].
    #[serde(default)]
    pub smgw: SmgwConfig,
    /// Delivery surveillance — which measuring points have gone quiet. See
    /// [`SurveillanceConfig`].
    #[serde(default)]
    pub surveillance: SurveillanceConfig,
    /// Start without token verification.
    ///
    /// With `[oidc]` absent the verifier admits every request as `dev-admin`
    /// holding every market role, which satisfies every Cedar policy — including
    /// GDPR erasure and the SQL query endpoint. That posture must be asked for
    /// by name rather than reached by leaving a section out.
    #[serde(default)]
    pub allow_insecure_no_auth: bool,
    /// `[policy]` — the operator readings this deployment runs under.
    #[serde(default)]
    pub policy: EdmdPolicy,
}

/// `[policy]` — edmd's operator settings.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EdmdPolicy {
    /// How an Art. 17 DSGVO erasure removes a subject's readings.
    #[serde(default)]
    pub physische_loeschung: mako_service::policy::Policy<PhysischeLoeschung>,
}

mako_service::policy_choice! {
    /// How an Art. 17 DSGVO erasure removes a subject's readings — the data
    /// protection officer's reading.
    ///
    /// Physical removal serves Art. 17 most literally and can collide with the
    /// § 147 Abs. 1 AO duty to keep the same values as Buchungsbelege, which
    /// Art. 17 Abs. 3 lit. b DSGVO exempts. Until the DPO settles which
    /// direction cannot breach, the default is the erasure edmd performs.
    pub enum PhysischeLoeschung {
        key: "physische_loeschung",
        doc: "@/docs/services/edmd.md#policy-physische-loeschung",
        default: tightening(Nein, "the erasure edmd performs: the subject mapping is destroyed and a tombstone refuses re-linking, while the § 147 Abs. 1 AO Buchungsbelege survive unattributable"),
        options: {
            /// Destroy the subject mapping in both tiers and record a
            /// suppression tombstone; the readings stay, attributable to no one.
            Nein = "false" => "Art. 17 Abs. 1 DSGVO durch Aufhebung des Personenbezugs (Zuordnung zerstört, Tombstone gegen Neuverknüpfung); Art. 17 Abs. 3 lit. b DSGVO i. V. m. § 147 Abs. 1 AO für die Buchungsbelege",
            /// Remove erased rows physically from the cold tier as well. This
            /// build performs no such removal, so the value is refused at startup.
            Ja = "true" => "Art. 17 Abs. 1 DSGVO in der Lesart physischer Entfernung der gelöschten Datensätze aus beiden Speicherebenen",
        }
    }
}

impl Config {
    /// Every finding that keeps edmd from running as documented: no `[oidc]`
    /// without `allow_insecure_no_auth`, and `[policy] physische_loeschung =
    /// true`, which this build cannot honour.
    pub fn validate(&self) -> Vec<mako_service::Befund> {
        use mako_service::findings::{Befund, Bereich};
        let mut out = Vec::new();
        let tenant = &self.identity.tenant;
        if tenant.trim().is_empty() || tenant.chars().any(char::is_control) {
            out.push(Befund::blockiert(
                "identity.tenant",
                "The meterstore registry namespace must be nonblank and contain no control characters.",
            ).bereich(Bereich::Zugriff));
        }
        // `OidcVerifier::disabled` admits every caller as `dev-admin` with all
        // roles, so an omitted `[oidc]` section leaves the whole API — GDPR
        // erasure and `POST /api/v1/query/sql` included — open to anyone who can
        // reach the port.
        if self.oidc.is_none() && !self.allow_insecure_no_auth {
            out.push(
                Befund::blockiert(
                    "oidc",
                    "no [oidc] section configured. Without it every request is admitted as \
                     `dev-admin` with all market roles and every Cedar check passes. \
                     Configure [oidc], or set allow_insecure_no_auth = true to accept an \
                     unauthenticated deployment.",
                )
                .bereich(Bereich::Zugriff),
            );
        }
        // An enabled cold tier on an in-memory warehouse archives settled
        // intervals out of PostgreSQL into the process, and the next restart
        // loses them.
        let storage = self.archive.storage_uri.trim();
        if self.archive.enabled && (storage.is_empty() || storage.starts_with("memory:")) {
            out.push(Befund::blockiert(
                "archive.storage_uri",
                "[archive] enabled = true needs a persistent storage_uri (file://, s3://, \
                 gs://, abfss://). On an in-memory warehouse archival moves settled \
                 intervals out of PostgreSQL into the process, and a restart loses them. \
                 Set storage_uri, or enabled = false to run hot-only.",
            ));
        }
        if self.policy.physische_loeschung.get() == PhysischeLoeschung::Ja {
            out.push(
                Befund::blockiert(
                    "policy.physische_loeschung",
                    "[policy] physische_loeschung = true selects physical removal of erased \
                     rows from the cold tier, and this build removes none: every Art. 17 \
                     erasure would report a deletion it did not perform. Set \
                     physische_loeschung = false (the subject mapping is destroyed and a \
                     tombstone refuses re-linking).",
                )
                .referenz_auf::<PhysischeLoeschung>(),
            );
        }
        if let Some(kafka) = self.kafka_ingest.as_ref().filter(|k| k.enabled) {
            for (path, value) in [
                ("kafka_ingest.bootstrap_servers", &kafka.bootstrap_servers),
                ("kafka_ingest.topic", &kafka.topic),
                ("kafka_ingest.group_id", &kafka.group_id),
            ] {
                if value.trim().is_empty() {
                    out.push(Befund::blockiert(
                        path,
                        "Set a nonempty value for Kafka ingest.",
                    ));
                }
            }
            if kafka.poll_ms == 0 {
                out.push(Befund::blockiert(
                    "kafka_ingest.poll_ms",
                    "Set a positive poll timeout in milliseconds.",
                ));
            }
            if kafka.message_key().is_err() {
                out.push(Befund::blockiert(
                    "kafka_ingest.message_hmac_secret",
                    "Configure a nonempty Standard Webhooks signing key.",
                ));
            }
        }
        if let Some(publisher) = &self.smgw.imsys {
            use secrecy::ExposeSecret as _;
            if publisher.source.trim().is_empty() {
                out.push(Befund::blockiert(
                    "smgw.imsys.source",
                    "Set the trusted imsys CloudEvents source.",
                ));
            }
            if resolve_env_secret(publisher.signing_secret.expose_secret())
                .ok()
                .and_then(|key| mako_service::webhook::signing_key(key.expose_secret()).ok())
                .is_none()
            {
                out.push(Befund::blockiert(
                    "smgw.imsys.signing_secret",
                    "Configure a dedicated Standard Webhooks signing key.",
                ));
            }
        }
        out
    }

    /// The policy and posture edmd runs under — logged, exported, recorded
    /// and served by the runner and `GET /api/v1/policy`.
    #[must_use]
    pub fn policy_report(&self) -> mako_service::policy::PolicyReport {
        mako_service::policy::PolicyReport::new()
            .with(&self.policy.physische_loeschung)
            .posture_flag("allow_insecure_no_auth", self.allow_insecure_no_auth)
            .posture_presence("oidc", self.oidc.is_some(), true)
            // Without the key an erasure destroys the mapping and nothing more:
            // the next delivery for the same MaLo re-links it.
            .posture_presence(
                "privacy.erasure_secret",
                self.privacy.erasure_secret.is_some(),
                true,
            )
            .posture_presence(
                "webhook.inbound_secret",
                self.webhook.inbound_secret.is_some(),
                true,
            )
    }
}

/// `[kafka_ingest]` — high-throughput meter-reading intake from a Kafka topic.
///
/// ```toml
/// [kafka_ingest]
/// enabled           = true
/// bootstrap_servers = "kafka-1:9092,kafka-2:9092"
/// topic             = "edmd.meter-reads"
/// group_id          = "edmd-ingest"
/// ```
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KafkaIngestConfig {
    /// Enable the consumer. Default: `false`.
    #[serde(default)]
    pub enabled: bool,
    /// Comma-separated bootstrap servers.
    pub bootstrap_servers: String,
    /// Topic carrying the JSON batch documents.
    #[serde(default = "kafka_default_topic")]
    pub topic: String,
    /// Consumer group id.
    #[serde(default = "kafka_default_group")]
    pub group_id: String,
    /// Poll timeout in milliseconds.
    #[serde(default = "kafka_default_poll_ms")]
    pub poll_ms: u64,
    /// Standard Webhooks signing key or `env:VAR`. Without it, trust rests on the topic ACL.
    #[serde(default)]
    pub message_hmac_secret: Option<secrecy::SecretString>,
}

impl KafkaIngestConfig {
    #[must_use = "an invalid signing key must prevent consumption"]
    pub(crate) fn message_key(&self) -> anyhow::Result<Option<secrecy::SecretSlice<u8>>> {
        use secrecy::ExposeSecret as _;
        let Some(secret) = &self.message_hmac_secret else {
            return Ok(None);
        };
        let raw = resolve_env_secret(secret.expose_secret())?;
        anyhow::ensure!(
            !raw.expose_secret().trim().is_empty(),
            "blank Kafka signing key"
        );
        Ok(Some(
            mako_service::webhook::signing_key(raw.expose_secret())?.into(),
        ))
    }
}

fn kafka_default_topic() -> String {
    "edmd.meter-reads".to_owned()
}
fn kafka_default_group() -> String {
    "edmd-ingest".to_owned()
}
fn kafka_default_poll_ms() -> u64 {
    500
}

/// `edmd` is a [`mako_service::Daemon`], so the runner owns the lifecycle:
/// tracing, the tuned pool with `application_name = edmd`, migrations, a real
/// DB-ping readiness probe, the `/metrics` and `/health/*` routes, and graceful
/// shutdown on **`SIGTERM`** as well as `SIGINT` — Kubernetes and systemd send
/// `SIGTERM`, and a process watching only Ctrl-C cuts in-flight ingest requests
/// off at the end of the termination grace period.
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

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HttpConfig {
    #[serde(default = "default_http_addr")]
    pub addr: String,
}

fn default_http_addr() -> String {
    "0.0.0.0:8380".to_owned()
}

impl Default for HttpConfig {
    fn default() -> Self {
        Self {
            addr: default_http_addr(),
        }
    }
}

/// PostgreSQL config — shared struct from `mako-service`.
pub use mako_service::config::DatabaseConfig;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IdentityConfig {
    /// Tenant identifier written to every DB row and used in Cedar resource checks.
    pub tenant: String,
    /// This deployment's own Messstellenbetreiber MP-ID (BDEW-Codenummer). It is
    /// the version-scope operator of readings edmd produces itself — Zählerstände,
    /// completed Ablesungen, SMGW Typ-2 pushes — which carry no `sender_mp_id`.
    /// Unset, such a reading is refused; the tenant never stands in for it.
    #[serde(default)]
    pub own_mp_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MarktdConfig {
    /// `marktd` base URL.  Example: `http://marktd:8180`
    pub url: String,
    /// Bearer token / API key.  Use `"env:EDMD_MARKTD_API_KEY"`.
    pub api_key: String,
}

#[derive(Debug, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct WebhookConfig {
    /// HMAC-SHA256 secret for verifying inbound webhooks from `marktd`.
    /// Use `"env:EDMD_INBOUND_SECRET"`.
    pub inbound_secret: Option<String>,
    /// ERP webhook URL for outbound CloudEvents (`de.mako.messwert.reading.direct.stored`,
    /// `de.mako.messwert.reading.quality.warning`): the webhook endpoint `default`.
    /// Omit to deliver only to the endpoints registered under
    /// `/api/v1/webhooks/endpoints`.
    pub erp_webhook_url: Option<String>,
    /// Shared secret for signing **outbound** CloudEvents with an
    /// Standard Webhooks headers over the body, so the ERP receiver
    /// can authenticate every edmd-originated event (the counterpart to
    /// `inbound_secret`). Omit to send unsigned, trusting the transport.
    /// Use `"env:EDMD_ERP_WEBHOOK_SECRET"`.
    pub erp_webhook_secret: Option<String>,
}

/// `[confirmation]` — § 60 Abs. 1 MsbG estimated-reading confirmation loop.
///
/// Every stored ESTIMATED/SUBSTITUTED interval opens an obligation to
/// replace it with a plausibilised real value. The daily worker marks
/// obligations older than `deadline_weeks` as UEBERFAELLIG and emits
/// `de.mako.messwert.reading.confirmation.overdue`. No statute fixes the deadline —
/// the 8-week default aligns with the MaBiS Bilanzkreisabrechnung
/// correction window.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfirmationConfig {
    /// Whether the overdue-escalation worker runs. Default: true — the
    /// tracking table is always populated; only the escalation is optional.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Weeks until an unreplaced estimate counts as overdue. Default: 8.
    #[serde(default = "default_confirmation_deadline_weeks")]
    pub deadline_weeks: i64,
}

fn default_true() -> bool {
    true
}
fn default_confirmation_deadline_weeks() -> i64 {
    8
}

impl Default for ConfirmationConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            deadline_weeks: default_confirmation_deadline_weeks(),
        }
    }
}

/// `[smgw]` — §14a SMGW/CLS compliance sweep.
///
/// These were function parameters that every call site passed `30` and `2` to,
/// while the docs called them configurable. Now they are.
///
/// ```toml
/// [smgw]
/// cert_warning_days          = 30
/// comm_fault_threshold_hours = 2
/// sweep_interval_secs        = 86400
/// ```
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SmgwConfig {
    /// Trusted imsys publisher for gateway inventory updates.
    pub imsys: Option<ImsysPublisher>,
    /// Whether the daily compliance and certificate-expiry sweeps run.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// How far ahead of `valid_to` a certificate is reported as expiring.
    ///
    /// Not a statutory number: BSI TR-03109-4 binds certificate runtimes and the
    /// Root-CP fixes the renewal lead time. 30 days is a common operational
    /// choice, not a deadline the TR states.
    #[serde(default = "smgw_default_cert_warning_days")]
    pub cert_warning_days: i32,
    /// Hours of silence after which a gateway counts as a communication fault,
    /// which is what leaves the § 60 Abs. 1 MsbG delivery duty — and so the
    /// Ersatzwerte that discharge it — owing.
    #[serde(default = "smgw_default_comm_fault_hours")]
    pub comm_fault_threshold_hours: i64,
    /// Seconds between sweeps. Default: daily.
    #[serde(default = "default_daily_secs")]
    pub sweep_interval_secs: u64,
}

fn smgw_default_cert_warning_days() -> i32 {
    30
}
fn smgw_default_comm_fault_hours() -> i64 {
    2
}
fn default_daily_secs() -> u64 {
    86_400
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImsysPublisher {
    /// Exact CloudEvents source assigned to this deployment tenant.
    pub source: String,
    /// Dedicated Standard Webhooks signing key.
    pub signing_secret: secrecy::SecretString,
}

impl Default for SmgwConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            imsys: None,
            cert_warning_days: smgw_default_cert_warning_days(),
            comm_fault_threshold_hours: smgw_default_comm_fault_hours(),
            sweep_interval_secs: default_daily_secs(),
        }
    }
}

/// `[surveillance]` — delivery surveillance for measuring points that go quiet.
///
/// The V-rules can only judge data that arrived. A measuring point that stops
/// delivering produces no ingest, so no validation runs and no quality warning
/// fires: the failure is invisible until a settlement run comes up short. This
/// worker is the other half — it looks for the **absence** of data.
///
/// ```toml
/// [surveillance]
/// enabled            = true
/// silent_after_hours = 36     # RLM/iMSys: a day plus a retry window
/// min_coverage_pct   = 95.0
/// coverage_window_days = 7
/// ```
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SurveillanceConfig {
    /// Whether the sweep runs. Default: true — an MSB that does not notice a
    /// silent meter cannot meet its § 60 Abs. 1 MsbG delivery times.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Hours since a measuring point's newest interval **ended** after which it
    /// counts as overdue.
    ///
    /// Default 36: a daily delivery cadence plus a retry window, so an ordinary
    /// late batch does not raise an alarm but a missed day does.
    #[serde(default = "surveillance_default_silent_hours")]
    pub silent_after_hours: i64,
    /// Coverage below which a point is reported even though it is still
    /// delivering — a meter sending one interval an hour instead of four is not
    /// silent, but it is not billable either.
    #[serde(default = "surveillance_default_min_coverage")]
    pub min_coverage_pct: f64,
    /// The window coverage is measured over. Default: 7 days.
    #[serde(default = "surveillance_default_coverage_days")]
    pub coverage_window_days: i64,
    /// Seconds between sweeps. Default: hourly — a settlement deadline is
    /// measured in working days, so an hour of latency costs nothing and a
    /// daily sweep can miss most of one.
    #[serde(default = "surveillance_default_interval_secs")]
    pub sweep_interval_secs: u64,
    /// Maximum measuring points reported per sweep, so one broken head-end
    /// cannot emit a hundred thousand CloudEvents in a burst. The count of
    /// suppressed points is logged and carried on the summary.
    #[serde(default = "surveillance_default_max_events")]
    pub max_events_per_sweep: usize,
    /// Hours after which an **ESA Typ-2** subscription counts as overdue.
    ///
    /// Separate from [`Self::silent_after_hours`] because the two streams keep
    /// different clocks. A Typ-1 delivery serves Netznutzungs- and
    /// Bilanzkreisabrechnung; a Typ-2 delivery serves the ESA's own contract and
    /// its cadence comes from the ordered Messprodukt (*Codeliste der
    /// Konfigurationen* 1.4 Kap. 4.6) — the Rohdaten products publish
    /// „spätestens bis 9:30 Uhr" daily, the aufbereitete-Daten products defer to
    /// WiM Teil 2 Kap. 2.5.5. Default 36 h, the same daily-plus-retry shape.
    #[serde(default = "surveillance_default_silent_hours")]
    pub typ2_silent_after_hours: i64,
    /// Whether the ESA Typ-2 sweep runs at all. Default: true — an ESA that
    /// does not notice a stopped subscription has no other signal, since a
    /// Typ-2 value reaches no billing run that could come up short.
    #[serde(default = "default_true")]
    pub typ2_enabled: bool,
}

fn surveillance_default_silent_hours() -> i64 {
    36
}
fn surveillance_default_min_coverage() -> f64 {
    95.0
}
fn surveillance_default_coverage_days() -> i64 {
    7
}
fn surveillance_default_interval_secs() -> u64 {
    3_600
}
fn surveillance_default_max_events() -> usize {
    500
}

impl Default for SurveillanceConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            typ2_enabled: true,
            typ2_silent_after_hours: surveillance_default_silent_hours(),
            silent_after_hours: surveillance_default_silent_hours(),
            min_coverage_pct: surveillance_default_min_coverage(),
            coverage_window_days: surveillance_default_coverage_days(),
            sweep_interval_secs: surveillance_default_interval_secs(),
            max_events_per_sweep: surveillance_default_max_events(),
        }
    }
}

/// OIDC configuration — re-exported from `mako-service` (shared across all daemons).
pub use mako_service::oidc::OidcConfig;

/// `env:VARNAME` indirection — re-exported from `mako-service`, so every daemon
/// resolves a config reference the same way and reports a missing variable with
/// the same error.
pub use mako_service::config::{resolve_env, resolve_env_secret};

/// The erasure suppression key ring, current key first, `env:` references
/// resolved.
///
/// Empty when `[privacy]` names no key at all — suppression is then off, which
/// the store logs. Retired keys **without** a current one are refused rather
/// than accepted as a shorter ring: every erasure from then on would record no
/// tombstone, so the rotation that was started would silently stop protecting
/// anything new while looking configured.
pub fn erasure_key_ring(privacy: &PrivacyConfig) -> anyhow::Result<Vec<Vec<u8>>> {
    let Some(current) = privacy.erasure_secret.as_deref() else {
        if privacy.retired_erasure_secrets.is_empty() {
            return Ok(Vec::new());
        }
        anyhow::bail!(
            "[privacy] retired_erasure_secrets is set without erasure_secret — a ring of \
             retired keys records no new erasure. Put the current key in erasure_secret."
        );
    };
    let mut ring = vec![
        resolve_env(current)
            .context("privacy.erasure_secret")?
            .into_bytes(),
    ];
    for (i, retired) in privacy.retired_erasure_secrets.iter().enumerate() {
        ring.push(
            resolve_env(retired)
                .with_context(|| format!("privacy.retired_erasure_secrets[{i}]"))?
                .into_bytes(),
        );
    }
    Ok(ring)
}

#[cfg(test)]
mod tests {
    use super::ArchiveConfig;

    fn minimal(policy: serde_json::Value) -> super::Config {
        serde_json::from_value(serde_json::json!({
            "http": {"addr": "0.0.0.0:8380"},
            "database": {"url": "postgres://localhost/edmd"},
            "identity": {"tenant": "9900357000004"},
            "marktd": {"url": "http://localhost:8080", "api_key": "k"},
            "allow_insecure_no_auth": true,
            "policy": policy,
        }))
        .expect("the configuration parses")
    }

    /// A9: unset, the erasure is the tombstone suppression edmd performs, and
    /// the report says the value is the default; `true` — a physical removal
    /// this build does not perform — is refused rather than run as `false`.
    #[test]
    fn kafka_reports_all_invalid_settings_only_when_enabled() {
        let mut cfg = minimal(serde_json::json!({}));
        cfg.kafka_ingest = Some(
            serde_json::from_value(serde_json::json!({
                "bootstrap_servers": " ", "group_id": "", "topic": "", "poll_ms": 0,
                "message_hmac_secret": "whsec_bad!"
            }))
            .unwrap(),
        );
        assert!(cfg.validate().is_empty());
        let kafka = cfg.kafka_ingest.as_mut().unwrap();
        assert!(!format!("{kafka:?}").contains("whsec_bad!"));
        kafka.enabled = true;
        let paths: Vec<_> = cfg.validate().into_iter().map(|b| b.pfad).collect();
        assert_eq!(
            paths,
            [
                "kafka_ingest.bootstrap_servers",
                "kafka_ingest.topic",
                "kafka_ingest.group_id",
                "kafka_ingest.poll_ms",
                "kafka_ingest.message_hmac_secret"
            ]
        );
    }

    #[test]
    fn kafka_only_omission_disables_signing() {
        let mut cfg = minimal(serde_json::json!({}));
        cfg.kafka_ingest = Some(
            serde_json::from_value(serde_json::json!({
                "enabled": true, "bootstrap_servers": "localhost:9092"
            }))
            .unwrap(),
        );
        assert!(cfg.validate().is_empty());
        for key in ["", "  ", "env:EDMD_MISSING_TEST_KAFKA_KEY", "whsec_"] {
            cfg.kafka_ingest.as_mut().unwrap().message_hmac_secret = Some(key.into());
            assert!(
                cfg.validate()
                    .iter()
                    .any(|b| b.pfad == "kafka_ingest.message_hmac_secret")
            );
        }
    }

    #[test]
    fn registry_namespace_requires_a_stable_tenant() {
        let mut cfg = minimal(serde_json::json!({}));
        for tenant in ["", "  ", "north\nsouth"] {
            cfg.identity.tenant = tenant.into();
            assert!(cfg.validate().iter().any(|f| f.pfad == "identity.tenant"));
        }
    }

    #[test]
    fn physische_loeschung_defaults_to_false_and_true_is_refused() {
        let cfg = minimal(serde_json::json!({}));
        assert!(cfg.validate().is_empty(), "the default starts");
        let e = cfg.policy_report();
        let entry = e.get("physische_loeschung").expect("reported");
        assert_eq!(entry.value, "false");
        assert_eq!(entry.origin, mako_service::policy::Origin::Default);
        assert!(
            entry
                .quelle
                .as_deref()
                .is_some_and(|q| q.contains("Art. 17"))
        );

        let strict = minimal(serde_json::json!({"physische_loeschung": true}));
        let befunde = strict.validate();
        assert_eq!(befunde.len(), 1, "{befunde:?}");
        assert_eq!(befunde[0].pfad, "policy.physische_loeschung");
        assert!(befunde[0].text.contains("physische_loeschung = true"));
        assert_eq!(
            befunde[0].referenz.as_deref(),
            Some("@/docs/services/edmd.md#policy-physische-loeschung")
        );
    }

    /// An enabled cold tier needs a warehouse that outlives the process:
    /// archival moves settled intervals out of PostgreSQL, and on an in-memory
    /// warehouse a restart loses them.
    #[test]
    fn an_enabled_archive_on_an_in_memory_warehouse_is_refused() {
        for uri in ["", "memory://"] {
            let mut cfg = minimal(serde_json::json!({}));
            cfg.archive.enabled = true;
            cfg.archive.storage_uri = uri.to_owned();
            let pfade: Vec<String> = cfg.validate().into_iter().map(|b| b.pfad).collect();
            assert_eq!(pfade, ["archive.storage_uri"], "{uri:?}");
        }
        let mut cfg = minimal(serde_json::json!({}));
        cfg.archive.enabled = true;
        cfg.archive.storage_uri = "file:///var/lib/edmd/warehouse".to_owned();
        assert!(cfg.validate().is_empty());
    }

    /// A config with two defects reports both, not the first.
    #[test]
    fn two_defects_are_both_reported() {
        let mut cfg = minimal(serde_json::json!({"physische_loeschung": true}));
        cfg.allow_insecure_no_auth = false;
        let pfade: Vec<String> = cfg.validate().into_iter().map(|b| b.pfad).collect();
        assert_eq!(pfade, ["oidc", "policy.physische_loeschung"]);
    }

    /// Object-store credentials must not reach a log through `Debug`, and a
    /// field added later must not slip in unnoticed: the exhaustive
    /// destructuring below stops compiling when one appears.
    #[test]
    fn archive_config_debug_hides_object_store_credentials() {
        let cfg = ArchiveConfig {
            enabled: true,
            storage_uri: "s3://bucket/edmd".to_owned(),
            access_key_id: Some("AKIAEXAMPLE".to_owned()),
            secret_access_key: Some("s3cr3t-value".to_owned()),
            ..ArchiveConfig::default()
        };
        let ArchiveConfig {
            enabled: _,
            storage_uri: _,
            settlement_lag_days: _,
            archival_step_days: _,
            cold_file_target_mib: _,
            maintenance_interval_secs: _,
            ddl_lock_timeout_secs: _,
            region: _,
            endpoint_url: _,
            access_key_id: _,
            secret_access_key: _,
        } = &cfg;

        let rendered = format!("{cfg:?}");
        assert!(
            !rendered.contains("s3cr3t-value") && !rendered.contains("AKIAEXAMPLE"),
            "credentials must not appear in Debug output: {rendered}"
        );
        assert!(
            rendered.contains("s3://bucket/edmd"),
            "non-secret fields still print: {rendered}"
        );
    }
}
