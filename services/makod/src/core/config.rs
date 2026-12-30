//! `makod.toml` — TOML configuration file support.
//!
//! Every setting that can be passed via a CLI flag or environment variable can
//! also be placed in a TOML file and supplied with `--config <FILE>` (or
//! `MAKOD_CONFIG=<FILE>`). The `cli_fields_are_reachable_from_toml` guard test
//! in `main.rs` keeps that promise honest: a new CLI flag that `apply_config_file`
//! never reads fails the build.
//!
//! **Precedence (highest → lowest)**
//!
//! 1. CLI flags (e.g. `--log-level debug`)
//! 2. Environment variables (e.g. `MAKOD_LOG_LEVEL=debug`)
//! 3. Config file (e.g. `makod.toml` `[logging] level = "debug"`)
//! 4. Built-in defaults
//!
//! ## Secrets
//!
//! Every field carrying key material or a shared secret has a `*_file`
//! companion that reads the value from disk at startup. Prefer the file form in
//! production: a value passed as a CLI flag is visible in `ps` output, and a
//! value passed by environment variable is visible to anything that can read
//! `/proc/<pid>/environ` or a container inspection API.
//!
//! | Inline | File companion |
//! |---|---|
//! | `webdienste.client_cert_pem` | `webdienste.client_cert_pem_file` |
//! | `webdienste.client_key_pem` | `webdienste.client_key_pem_file` |
//! | `webdienste.signing_key_pem` | `webdienste.signing_key_pem_file` |
//! | `http.auth_keys` | `http.auth_keys_file` |
//! | `erp.webhook_secret` | `erp.webhook_secret_file` |
//! | `erp.previous_webhook_secret` | `erp.previous_webhook_secret_file` |
//! | `marktd.api_key` | `marktd.api_key_file` |
//! | `marktd.webhook_secret` | `marktd.webhook_secret_file` |
//!
//! AS4 key material and certificates are files only: `[party.as4]` names each
//! MP-ID's signing, encryption and TLS pairs, `[as4]` the SM-PKI root and the
//! CRL signer, `[[as4.partner]]` each partner's certificates.
//!
//! ## Minimal example
//!
//! ```toml
//! [logging]
//! level  = "info"
//! format = "json"
//!
//! [storage]
//! backend = "s3"
//!
//! [storage.s3]
//! bucket = "my-makod-bucket"
//! prefix = "makod"
//!
//! # The tenant, the roles this instance plays, and one Marktpartner-ID per
//! # role (Allgemeine Festlegungen 6.1d Kap. 2.13):
//! [deployment]
//! tenant = "stadtwerke-musterstadt"
//! rollen = ["nb-strom", "lf-strom"]
//!
//! [[party]]
//! mp_id   = "9900000000001"
//! roles   = ["NB"]
//! primary = true
//!
//! [[party]]
//! mp_id = "9900000000002"
//! roles = ["LF"]
//!
//! [party.as4]
//! signing_cert_pem_file    = "/etc/makod/9900000000001/signing.cert.pem"
//! signing_key_pem_file     = "/etc/makod/9900000000001/signing.key.pem"
//! encryption_cert_pem_file = "/etc/makod/9900000000001/encryption.cert.pem"
//! encryption_key_pem_file  = "/etc/makod/9900000000001/encryption.key.pem"
//! tls_cert_pem_file        = "/etc/makod/9900000000001/tls.cert.pem"
//! tls_key_pem_file         = "/etc/makod/9900000000001/tls.key.pem"
//!
//! [http]
//! addr      = "0.0.0.0:8080"
//! auth_keys = ["erp-prod=<token>"]
//!
//! [as4]
//! addr                  = "0.0.0.0:4080"
//! message_id_domain     = "as4.stadtwerke-musterstadt.de"
//! trust_anchor_pem_file = "/etc/makod/sm-pki-root.pem"
//! crl_signer_pem_file   = "/etc/makod/sm-pki-ccrl-s-root.pem"
//!
//! [[as4.partner]]
//! mp_id                    = "9900000000002"
//! endpoint                 = "https://partner-a.example/as4/inbox"
//! encryption_cert_pem_file = "/etc/makod/partners/9900000000002.enc.pem"
//! signing_cert_pem_files   = ["/etc/makod/partners/9900000000002.sig.pem"]
//! ```
//!
//! ## Notes
//!
//! - Unknown keys are **rejected** — a typo in a field name is an error, not
//!   silently ignored.
//! - Supplying both an inline field and its `*_file` companion is an error;
//!   the two would otherwise disagree silently.

use std::path::{Path, PathBuf};

use serde::Deserialize;

// ── Top-level ─────────────────────────────────────────────────────────────────

/// Root of `makod.toml`.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigFile {
    pub development: Option<DevelopmentConfig>,
    pub logging: Option<LoggingConfig>,
    pub otel: Option<OtelConfig>,
    pub storage: Option<StorageConfig>,
    pub http: Option<HttpConfig>,
    pub authz: Option<AuthzConfig>,
    pub oidc: Option<OidcConfig>,
    pub webdienste: Option<WebdiensteConfig>,
    pub engine: Option<EngineConfig>,
    pub as4: Option<As4Config>,
    pub erp: Option<ErpConfig>,
    pub marktd: Option<MarktdConfig>,
    pub maloid: Option<MaloIdConfig>,
    /// `[deployment]` — the roles this instance plays. Required.
    pub deployment: Option<DeploymentConfig>,
    /// `[[party]]` — one entry per BDEW market-participant identity.
    ///
    /// The single source of truth for operator identity — at least one entry is
    /// required. An operator holding **multiple Marktpartner-IDs** (e.g. separate
    /// BDEW registrations for NB, LF, and MSB roles) lists one entry per identity.
    /// The first entry marked `primary = true` (or the first entry in document
    /// order when none is marked) becomes the storage partition key and the
    /// default EDIFACT sender MP-ID fallback.
    ///
    /// Example:
    /// ```toml
    /// [[party]]
    /// mp_id   = "9900001000001"
    /// roles   = ["NB"]
    /// primary = true
    ///
    /// [[party]]
    /// mp_id = "9900001000002"
    /// roles = ["LF"]
    /// ```
    pub party: Option<Vec<PartyConfig>>,
    /// `[policy]` — the operator readings this deployment runs under.
    #[serde(default)]
    pub policy: MakodPolicy,
    /// `[einrichtung]` — the deployment's other daemons, whose
    /// `GET /admin/einrichtung` `GET /admin/einrichtung/deployment` folds into
    /// one checklist.
    pub einrichtung: Option<EinrichtungConfig>,
    /// `[format_impact]` — where the candidate Formatversionen and the
    /// operator's interchange archive are, for
    /// `GET /api/v1/format-candidates/{fv}/impact`. Absent: the route answers
    /// `format_impact_not_configured`.
    pub format_impact: Option<crate::format_impact::FormatImpactConfig>,
    /// `[redispatch_eiv]` — the settings an Einsatzverantwortlicher
    /// (`eiv-strom`) runs under.
    pub redispatch_eiv: Option<RedispatchEivConfig>,
}

/// Explicit opt-in to a persistent simulated business clock.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DevelopmentConfig {
    pub clock: String,
    #[serde(default)]
    pub as4_routes: std::collections::BTreeMap<String, std::net::SocketAddr>,
}

/// `[redispatch_eiv]` — the Einsatzverantwortliche's own windows.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RedispatchEivConfig {
    /// Minutes within which the EIV answers an activation in the
    /// Aufforderungsfall with the Rückmeldung zur Umsetzbarkeit.
    ///
    /// No published document fixes this window: BK6-23-241 Tenorziffer 7
    /// leaves the bundesweit einheitliche Prozessbeschreibungen to the ÜNB, and
    /// they are not published. So it is the operator's value, agreed with its
    /// anweisende Netzbetreiber, and an `eiv-strom` deployment without it does
    /// not start — a default would answer to a window nobody agreed.
    pub abruf_antwortfenster_minuten: Option<u32>,
}

impl RedispatchEivConfig {
    /// The configured answer window, when it is set and positive.
    #[must_use]
    pub fn abruf_antwortfenster(&self) -> Option<time::Duration> {
        self.abruf_antwortfenster_minuten
            .filter(|m| *m > 0)
            .map(|m| time::Duration::minutes(i64::from(m)))
    }
}

/// `[einrichtung]` — the daemons of this deployment the readiness checklist
/// asks.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EinrichtungConfig {
    /// `[[einrichtung.dienst]]` — one entry per daemon.
    #[serde(default)]
    pub dienst: Vec<EinrichtungDienst>,
}

/// `[[einrichtung.dienst]]` — one daemon the checklist asks for its report.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EinrichtungDienst {
    /// The daemon's name, e.g. `"processd"`.
    pub name: String,
    /// Its base URL, e.g. `"http://processd:8590"`.
    pub url: String,
    /// A bearer credential its Cedar `read-config` admits.
    pub api_key: Option<String>,
    /// A file holding `api_key`. Preferred over the inline form.
    pub api_key_file: Option<PathBuf>,
}

/// `[policy]` — makod's operator settings.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MakodPolicy {
    /// `[policy.as4]`.
    #[serde(default)]
    pub as4: As4Policy,
    /// `[policy.ingest]`.
    #[serde(default)]
    pub ingest: IngestPolicy,
}

/// `[policy.ingest]` — the ingest door's operator settings.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IngestPolicy {
    /// What a follow-up no process takes is answered with.
    #[serde(default)]
    pub unbekannter_vorgang: mako_service::policy::Policy<UnbekannterVorgang>,
}

/// `[policy.as4]` — the AS4 inbox's operator settings.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct As4Policy {
    /// Whether a sender that is not a configured `[[as4.partner]]` is served.
    #[serde(default)]
    pub unbekannte_absender: mako_service::policy::Policy<UnbekannteAbsender>,
}

impl MakodPolicy {
    /// The policy makod runs under — logged at startup and by `--check`.
    #[must_use]
    pub fn report(&self) -> mako_service::policy::PolicyReport {
        mako_service::policy::PolicyReport::new()
            .with(&self.as4.unbekannte_absender)
            .with(&self.ingest.unbekannter_vorgang)
    }
}

mako_service::policy_choice! {
    /// Whether the AS4 inbox serves a sender that is not a configured partner.
    ///
    /// BDEW AS4-Profil 1.2 accepts any sender whose SM-PKI certificate carries
    /// the claimed MP-ID (Kap. 2.3.2) and lets a receiver reject certificates by
    /// that MP-ID as a whitelist (Kap. 2.3.7). Which of the two a deployment runs
    /// is the operator's choice.
    pub enum UnbekannteAbsender {
        key: "as4.unbekannte_absender",
        doc: "@/docs/services/makod.md#policy-as4-unbekannte-absender",
        default: tightening(NurKonfigurierte, "a sender the operator has not configured is never acted on: a forged or misrouted Abmeldung from an SM-PKI certificate holder is refused rather than processed, and the operator admits a new partner by configuring it"),
        options: {
            /// Only senders listed in `[[as4.partner]]`: any other is refused
            /// before dispatch and answered `EBMS:0202`.
            NurKonfigurierte = "nur_konfigurierte" => "a receiver may reject certificates by the MP-ID in the OU as a whitelist, here the operator's partner master data (BDEW AS4-Profil 1.2 Kap. 2.3.7, S. 19)",
            /// Any sender whose verified SM-PKI certificate carries the claimed
            /// MP-ID in its OU.
            BdewOuZulassen = "bdew_ou_zulassen" => "any eb:From PartyId matching the certificate, whose OU carries the MP-ID, is accepted (BDEW AS4-Profil 1.2 Kap. 2.3.2, S. 16; Regelungen zum Übertragungsweg für AS4 2.6 Kap. 5.2, S. 6)",
        }
    }
}

mako_service::policy_choice! {
    /// What the ingest door answers a follow-up no process takes with.
    ///
    /// APERAK AHB 1.1 makes it a Zuordnungsfehler where the PID-Übersicht puts
    /// the assignment into the Verarbeitbarkeitsprüfung — right whenever
    /// makod's process store is the whole of the operator's Geschäftsvorfälle.
    /// During a cutover from another MaKo system, or beside a system the
    /// initiating messages leave through, the preceding Geschäftsvorfall exists
    /// at the operator and only makod does not hold it.
    pub enum UnbekannterVorgang {
        key: "ingest.unbekannter_vorgang",
        doc: "@/docs/services/makod.md#policy-ingest-unbekannter-vorgang",
        default: tightening(Z33, "the document's rule: a follow-up whose Geschäftsvorfall the receiver does not hold is refused at once, so the sender learns within the APERAK window rather than from a silent Frist lapse"),
        options: {
            /// Refuse with the Verarbeitbarkeitsfehlermeldung `Z33`.
            Z33 = "z33" => "where the Stelle der Zuordnungsprüfung is V, a failed assignment is reported by APERAK, code Z33 (APERAK AHB 1.1 Kap. 2.1.3, S. 14; Kap. 4.3, S. 43)",
            /// Record it as a dead letter for a person and send no APERAK.
            ZurPruefung = "zur_pruefung" => "a failure on the receiver's side obliges it to take the Übertragungsdatei into fristgerechte Verarbeitung (APERAK AHB 1.1 Kap. 1.3, S. 7)",
        }
    }
}

/// One `[[party]]` entry — a single BDEW market-participant identity.
///
/// One entry per Marktrolle and Sparte: „Marktteilnehmer benötigen für jede
/// Marktrolle Marktfunktion im Strom- bzw. Gasmarkt eine gesonderte
/// Codenummer" (Allgemeine Festlegungen 6.1d Kap. 2.13), so a utility that is
/// NB, LF and MSB holds three entries per Sparte. A sub-qualifier names its
/// role (`VNB` is an `NB`) and may share the entry.
///
/// ```toml
/// [[party]]
/// mp_id = "9900001000001"
/// roles = ["NB"]
/// ```
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PartyConfig {
    /// 13-digit BDEW-Codenummer, DVGW-Codenummer or GS1 GLN.
    /// Must be globally unique per entry.
    /// BDEW-Codenummern start with `99`, DVGW-Codenummern with `98`.
    /// Only GS1-issued 13-digit codes are true GLNs (Allgemeine Festlegungen Kap. 2.13).
    pub mp_id: String,
    /// BDEW Marktrollen this Marktpartner-ID is authorised for.
    ///
    /// Valid values: `NB`, `LF`, `MSB`, `GNB`, `LFG`, `gMSB`, `MGV`, `BKV`,
    /// `UNB`, `ANB`, `VNB`, `NMSB`, `AMSB`, `ESA`.
    pub roles: Vec<String>,
    /// The MP-ID a CONTRL is sent under for an interchange that names none of
    /// the own MP-IDs. At most one entry has `primary = true`; when none does,
    /// the first entry in document order is used.
    #[serde(default)]
    pub primary: bool,
    /// NAD DE 3055 agency code of this MP-ID.
    ///
    /// Derived from the Marktpartner-ID when omitted, by
    /// `edi_energy::AgencyCode::for_mp_id` (`99…` → `"293"`, `98…` → `"332"`,
    /// other 13-digit → `"9"`). Must be one of `"9"`, `"293"`, `"332"` — the
    /// MIGs' NAD code list; anything else is refused at startup.
    pub agency: Option<String>,
    /// `[party.as4]` — this MP-ID's AS4 key material. Every `[[party]]` needs
    /// one as soon as any does: a receiving MSH checks the signing
    /// certificate's OU against `eb:From`, so each MP-ID signs, decrypts and
    /// connects with its own key pairs.
    pub as4: Option<PartyAs4Config>,
}

/// `[party.as4]` — one MP-ID's three AS4 key pairs, as PEM files.
///
/// BDEW AS4-Profil 1.2 Kap. 2.3.4.4 (S. 17): different EC key pairs for signing,
/// encryption and TLS, issued by an SM-PKI CA, with the MP-ID in the subject —
/// in its OU (Regelungen zum Übertragungsweg für AS4 2.6 Kap. 5.2, S. 6). The
/// signing file holds the EMT.MAK leaf first, then the intermediates.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PartyAs4Config {
    /// Signing certificate chain (leaf first).
    pub signing_cert_pem_file: PathBuf,
    /// Signing private key.
    pub signing_key_pem_file: PathBuf,
    /// Encryption certificate; partners encrypt to it.
    pub encryption_cert_pem_file: PathBuf,
    /// Decryption private key.
    pub encryption_key_pem_file: PathBuf,
    /// TLS client certificate chain, presented to a partner MSH on every
    /// connection; an EC key. Required: unset, the boot is refused naming
    /// BDEW AS4-Profil 1.2 Kap. 2.2.6.1 (client authentication is required).
    pub tls_cert_pem_file: Option<PathBuf>,
    /// TLS private key. Required, as `tls_cert_pem_file`.
    pub tls_key_pem_file: Option<PathBuf>,
}

// ── Sections ─────────────────────────────────────────────────────────────────

/// `[deployment]` — the tenant and the Marktrollen this instance plays.
///
/// ```toml
/// [deployment]
/// tenant = "stadtwerke-musterstadt"
/// rollen = ["nb-strom", "msb-strom"]
/// ```
///
/// Selects the engine modules and is checked against `[[party]]`: each declared
/// role has exactly one MP-ID, and no MP-ID names an undeclared role
/// ([`crate::deployment::pruefe_rollen`]). Startup refuses without it.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeploymentConfig {
    /// Tenant identifier — data-isolation key written to every database row.
    /// Any stable unique string; never an MP-ID's stand-in, since each
    /// Marktrolle has its own (`[[party]]`).
    pub tenant: String,
    /// Role tokens: `lf-strom`, `lf-gas`, `nb-strom`, `nb-gas`, `msb-strom`,
    /// `msb-gas`, `esa-strom`, `bkv-strom`, `tk-gas`, `eiv-strom`.
    pub rollen: Vec<crate::deployment::Rolle>,
}

/// `[logging]` — controls log verbosity and format.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LoggingConfig {
    /// Minimum log level. One of: `trace`, `debug`, `info`, `warn`, `error`.
    /// Default: `info`.
    pub level: Option<String>,
    /// Log output format. One of: `pretty`, `compact`, `json`.
    /// Default: `pretty`.
    pub format: Option<String>,
}

/// `[otel]` — OpenTelemetry span export.
///
/// Setting `endpoint` enables OTLP export and switches the subscriber to the
/// structured JSON layer (`[logging] format` no longer applies). The
/// `OTEL_EXPORTER_OTLP_ENDPOINT` / `OTEL_SERVICE_NAME` environment variables
/// take precedence, so a deployment can keep telemetry entirely in the
/// orchestrator's environment.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OtelConfig {
    /// OTLP collector endpoint, e.g. `"http://otel-collector:4317"`.
    pub endpoint: Option<String>,
    /// `service.name` resource attribute. Default: `"makod"`.
    pub service_name: Option<String>,
}

/// `[storage]` — selects and configures the event-store backend.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StorageConfig {
    /// Object store backend. One of: `local`, `s3`, `gcs`, `azure`.
    /// Default: `local`.
    pub backend: Option<String>,

    /// Local filesystem path (only used when `backend = "local"`).
    /// When omitted, a volatile in-memory store is used — requires
    /// `allow_volatile = true` or `MAKOD_ALLOW_VOLATILE=1`.
    pub data_dir: Option<PathBuf>,

    /// Explicitly permit volatile (in-memory) mode.
    ///
    /// Set to `true` only in development, testing, or CI environments.
    /// **Never set this in production.**
    #[serde(default)]
    pub allow_volatile: bool,

    /// Per-stream event quota — a circuit breaker against runaway streams
    /// whose replay cost would grow without bound. `0` disables it.
    /// Default: 100 000.
    pub max_stream_events: Option<u64>,

    /// `[storage.s3]` — AWS S3 / S3-compatible settings.
    pub s3: Option<S3Config>,

    /// `[storage.gcs]` — Google Cloud Storage settings.
    pub gcs: Option<GcsConfig>,

    /// `[storage.azure]` — Azure Blob Storage settings.
    pub azure: Option<AzureConfig>,
}

/// `[storage.s3]`
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct S3Config {
    /// S3 bucket name (required when `backend = "s3"`).
    pub bucket: Option<String>,
    /// Key prefix within the bucket. Default: `"makod"`.
    pub prefix: Option<String>,
    /// Custom endpoint for MinIO or other S3-compatible stores.
    /// When the URL starts with `http://`, plain HTTP is permitted (dev only).
    pub endpoint: Option<String>,
}

/// `[storage.gcs]`
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GcsConfig {
    /// GCS bucket name (required when `backend = "gcs"`).
    pub bucket: Option<String>,
    /// Key prefix within the bucket. Default: `"makod"`.
    pub prefix: Option<String>,
}

/// `[storage.azure]`
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AzureConfig {
    /// Blob container name (required when `backend = "azure"`).
    pub container: Option<String>,
    /// Storage account name (required when `backend = "azure"`).
    pub account: Option<String>,
    /// Key prefix within the container. Default: `"makod"`.
    pub prefix: Option<String>,
}

/// `[http]` — REST API, MCP endpoint, and admin surfaces.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HttpConfig {
    /// TCP listen address, e.g. `"0.0.0.0:8080"`.
    pub addr: Option<std::net::SocketAddr>,
    /// Maximum request body in bytes for `POST /edifact` and the command API.
    /// Default: 10 MiB.
    pub max_body_bytes: Option<usize>,
    /// Named API keys as `"NAME=TOKEN"` pairs. Each maps a bearer token to a
    /// Cedar principal; the name appears in every audit log line.
    pub auth_keys: Option<Vec<String>>,
    /// File containing one `NAME=TOKEN` pair per line (`#` comments allowed).
    /// Preferred over `auth_keys` — tokens then never appear in the config file.
    pub auth_keys_file: Option<PathBuf>,
}

/// `[authz]` — Cedar ABAC policy loading.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuthzConfig {
    /// Directory of additional `*.cedar` policy files, loaded in name order.
    pub cedar_policy_dir: Option<PathBuf>,
    /// Add the built-in permit-all baseline, making every authenticated
    /// principal full admin. **Development only** — authorization is
    /// default-deny, and a baseline `permit` cannot be narrowed by an
    /// operator's own `permit` statements, only by a `forbid`.
    #[serde(default)]
    pub permit_all: bool,
    /// Principals granted Cedar `ActOnBehalf` — the services that may name a
    /// command's actor in the `Mako-Akteur` header (processd).
    #[serde(default)]
    pub act_on_behalf: Vec<String>,
}

/// `[oidc]` — OIDC/JWT bearer token authentication.
///
/// When configured, `makod` validates JWT bearer tokens issued by the given
/// OIDC provider. The `sub` claim becomes the Cedar principal name. API-key
/// authentication and OIDC can be enabled simultaneously.
///
/// ## Example
///
/// ```toml
/// [oidc]
/// issuer   = "https://login.microsoftonline.com/{tenant-id}/v2.0"
/// audience = "api://makod"
/// jwks_refresh_secs = 300
/// ```
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OidcConfig {
    /// OIDC issuer URL (e.g. `https://login.microsoftonline.com/{tenant}/v2.0`).
    pub issuer: Option<String>,

    /// Expected JWT `aud` claim.
    pub audience: Option<String>,

    /// JWKS background refresh interval in seconds. Default: 300.
    pub jwks_refresh_secs: Option<u64>,
}

/// `[webdienste]` — the BDEW API-Webdienste Strom boundary, both directions.
///
/// The `addr` and the two trust declarations describe the **inbound** port this
/// daemon serves. The `client_*` fields describe the **outbound** identity it
/// presents when it calls somebody else's API-Webdienste — the Verzeichnisdienst
/// and the MaLo-ID service. They are one section because they are one boundary,
/// and a deployment may need either half alone: a daemon that only calls out
/// sets no `addr`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WebdiensteConfig {
    /// TCP listen address, e.g. `"0.0.0.0:8090"`.
    pub addr: Option<std::net::SocketAddr>,
    /// Serve the port without the bearer/OIDC + Cedar layer. Only acceptable
    /// behind a proxy that terminates mTLS against the BDEW PKI CA.
    #[serde(default)]
    pub allow_unauthenticated: bool,
    /// Take the calling Marktpartner's identity from the
    /// `x-mako-client-mp-id` request header.
    ///
    /// The BDEW API-Webdienste identify the caller by their mTLS client
    /// certificate, which a fronting proxy terminates and forwards in that
    /// header. The value decides whose name a § 14a Steuerungsauftrag or a WiM
    /// Anmeldung is placed in, so it is only evidence when a proxy sets it and
    /// **strips any copy the client sent**. `makod` cannot tell the two apart,
    /// which is why trusting it is a deployment declaration rather than a
    /// default: without this, the header is ignored and a handler that needs a
    /// caller refuses.
    ///
    /// Implied by [`Self::allow_unauthenticated`], which already declares that
    /// a proxy authenticates this port.
    #[serde(default)]
    pub trust_client_mp_id_header: bool,

    /// PEM X.509 certificate chain presented when calling an API-Webdienst.
    ///
    /// The EDI-Energy API-Webdienste authenticate their callers by mutual TLS
    /// with an EMT.API certificate from the BSI SM-PKI. Without an identity the
    /// TLS handshake completes only if the far side does not ask for one, so a
    /// deployment missing this does not fail locally — it is refused at the
    /// counterparty, which is the harder place to read it from.
    pub client_cert_pem: Option<String>,
    /// Path form of [`Self::client_cert_pem`] — keeps PEM out of the config.
    pub client_cert_pem_file: Option<PathBuf>,
    /// PEM PKCS#8 private key for [`Self::client_cert_pem`].
    pub client_key_pem: Option<String>,
    /// Path form of [`Self::client_key_pem`].
    pub client_key_pem_file: Option<PathBuf>,
    /// PEM PKCS#8 private key of the **EMT.API** certificate, for
    /// content-layer signing.
    ///
    /// Distinct from [`Self::client_key_pem`], which is the mTLS identity.
    /// Regelungen zum Übertragungsweg für API-Webdienste 1.2, Kap. 3.3 signs
    /// the URI, the RFC 8785 canonical body, the `creationDateTime`, the
    /// `transactionId` and any `initialTransactionId` (algorithms per
    /// TR-03116-3 Kap. 8 and 9), and carries the result in `X-BDEW-DIGEST` /
    /// `X-BDEW-SIGNATURE` — a layer above TLS, so the two are not substitutes.
    /// It applies to the Control Measures and MaLo Identification APIs; the
    /// Verzeichnisdienst uses JWS instead.
    pub signing_key_pem: Option<String>,
    /// Path form of [`Self::signing_key_pem`].
    pub signing_key_pem_file: Option<PathBuf>,
    /// PEM X.509 certificate of [`Self::signing_key_pem`], sent as
    /// `X-BDEW-CERT` with every signed request (same chapter). Required with
    /// the key.
    pub signing_cert_pem: Option<String>,
    /// Path form of [`Self::signing_cert_pem`].
    pub signing_cert_pem_file: Option<PathBuf>,

    /// PEM file with the SM-PKI root and the Sub-CAs that issue EMT.API
    /// signature certificates. The certificate that signed an inbound request
    /// (`X-BDEW-CERT`) must be issued by one of them; required with
    /// [`Self::addr`].
    pub signer_ca_pem_file: Option<PathBuf>,

    /// DEV/TEST ONLY. Call the API-Webdienste without a client identity.
    ///
    /// The counterparty refuses the call rather than this daemon, which is the
    /// harder place to read the failure from — hence the boot refusal this
    /// downgrades.
    #[serde(default)]
    pub allow_unauthenticated_client: bool,

    /// Server trust anchors for outbound API calls. Configured anchors replace platform roots.
    ///
    /// The SM-PKI roots. Needed when they are not in the host trust store,
    /// which they usually are not.
    pub client_root_ca_pem_files: Option<Vec<PathBuf>>,
}

/// `[engine]` — engine-level and worker settings.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EngineConfig {
    /// Maximum seconds to wait for the store to close after the shutdown
    /// signal. Default: 30.
    pub shutdown_timeout_secs: Option<u64>,
    /// Events between automatic workflow snapshots. Default: 100.
    pub snapshot_interval: Option<u64>,
    /// Deadline scheduler poll interval in seconds. Default: 30.
    pub deadline_poll_interval_secs: Option<u64>,
    /// Tokio worker threads. Defaults to the CPU count.
    pub worker_threads: Option<usize>,
    /// Marktrollen allow-list for the ERP command API. Defaults to the union of
    /// all `[[party]]` roles.
    pub marktrollen: Option<Vec<String>>,
}

/// `[as4]` — AS4 / ebMS3 inbound and outbound transport.
///
/// `asx::Profile::bdew()` fixes every security setting; what remains to
/// configure is who the partners are, the SM-PKI trust and where to listen.
/// Each local MP-ID's key pairs are its `[party.as4]`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct As4Config {
    /// AS4 inbound listen address, e.g. `"0.0.0.0:4080"`. Each local MP-ID is
    /// served at `/as4/inbox/<MP-ID>`.
    pub addr: Option<std::net::SocketAddr>,

    /// The `id-right` of every `eb:MessageId` this deployment sends
    /// (`<outbox id>@<domain>`, RFC 2822 §3.6.4). A domain the operator
    /// controls.
    pub message_id_domain: Option<String>,

    /// The SM-PKI root certificate — the one trust anchor every partner and
    /// every local signer chains to.
    pub trust_anchor_pem_file: Option<PathBuf>,

    /// The SM-PKI CCRL-S(Root) certificate, which signs the indirect CRL of
    /// the Root-CA (BSI TR-03109-4 §4.2.1); `asx` checks it chains to the
    /// trust anchor and asserts `cRLSign`.
    pub crl_signer_pem_file: Option<PathBuf>,

    /// `[[as4.partner]]` — one entry per counterparty MP-ID.
    #[serde(default)]
    pub partner: Vec<As4PartnerConfig>,

    /// DEV/TEST ONLY. Start without AS4 key material and without an EDIFACT
    /// outbox webhook, so outbound EDIFACT is logged rather than sent.
    #[serde(default)]
    pub allow_no_signing: bool,

    /// Removed: refused at startup, naming the rule that settles it.
    #[serde(default)]
    pub lenient_receipts: Option<serde::de::IgnoredAny>,

    /// How many days before a certificate's expiry the configuration check
    /// warns about it — every `[party.as4]` and `[[as4.partner]]`
    /// certificate. An expired one blocks the boot whatever is set here.
    /// Default: 30; at least 14 — a successor is due 10 Werktage before the
    /// old certificate expires (Regelungen zum Übertragungsweg für AS4 2.6,
    /// Kap. 5.3, S. 6).
    pub zertifikat_warnfenster_tage: Option<u32>,
}

/// `[[as4.partner]]` — one AS4 counterparty.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct As4PartnerConfig {
    /// The partner's MP-ID.
    pub mp_id: String,
    /// NAD DE3055 agency of the MP-ID; derived from its prefix when omitted.
    pub agency: Option<String>,
    /// The partner's AS4 inbox, `https://` only. Omit for a partner mako only
    /// receives from.
    pub endpoint: Option<String>,
    /// The partner's encryption certificate — required with `endpoint`.
    pub encryption_cert_pem_file: Option<PathBuf>,
    /// Signing certificates pinned for the partner (several for a rollover).
    /// Without any, a message from it is verified against the SM-PKI chain and
    /// the MP-ID in the certificate's OU.
    #[serde(default)]
    pub signing_cert_pem_files: Vec<PathBuf>,
    /// Removed: refused at startup, naming the rule that settles it.
    #[serde(default)]
    pub quirks: Option<serde::de::IgnoredAny>,
    /// MP-IDs this partner may name as the interchange sender (`UNB`
    /// DE 0004) while it authenticates as itself — a Dienstleister sending on
    /// their behalf. Empty, the default: an interchange from this partner
    /// names the partner's own MP-ID in DE 0004 or is refused. Every entry is
    /// reported as a warning at startup.
    #[serde(default)]
    pub de0004_ausnahme: Vec<String>,
}

/// The refusal of the removed `as4.lenient_receipts` key.
pub const LENIENT_RECEIPTS_REMOVED: &str = "as4.lenient_receipts (MAKOD_AS4_LENIENT_RECEIPTS) is \
     removed: every synchronous eb:Receipt is verified, NonRepudiationInformation included — \
     Regelungen zum Übertragungsweg für AS4 2.6, Kap. 7.3 (S. 8): a transmission without an \
     NRR has failed.";

/// The refusal of the removed `[[as4.partner]] quirks` key.
pub const QUIRKS_REMOVED: &str = "is removed: every synchronous eb:Receipt is verified, \
     NonRepudiationInformation included — Regelungen zum Übertragungsweg für AS4 2.6, Kap. 7.3 \
     (S. 8): a transmission without an NRR has failed, so no partner may be configured to \
     deliver without one. Delete the key.";

/// `[erp]` — ERP / backend integration settings (BO4E contract).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ErpConfig {
    /// HTTP(S) URL to which ERP events are POSTed as CloudEvents.
    ///
    /// When set, `makod` starts an `OutboxErpWorker` that POSTs every outbox
    /// entry carrying a BO4E payload to this URL. When absent, ERP events are
    /// only logged.
    pub webhook_url: Option<String>,

    /// Shared secret for Standard Webhooks request signing.
    pub webhook_secret: Option<String>,

    /// Path to a file holding the webhook signing secret. Preferred over
    /// `webhook_secret`.
    pub webhook_secret_file: Option<PathBuf>,

    /// Optional second signing key during rotation.
    pub previous_webhook_secret: Option<String>,
    /// File alternative to the inline previous key.
    pub previous_webhook_secret_file: Option<PathBuf>,
    /// Exclusive RFC 3339 expiry for the previous key.
    pub previous_webhook_secret_until: Option<String>,

    /// URL that receives rendered outbound EDIFACT as CloudEvents when no AS4
    /// signing material is configured (development / ERP-side transport).
    pub edifact_outbox_webhook_url: Option<String>,

    /// § 20b EnWG Netzzugangsplattform endpoint — refused at startup: no
    /// platform interface is published, and requests reach the operator over
    /// the ERP webhook.
    pub netzzugang_endpoint_url: Option<String>,
}

/// `[marktd]` — master-data service: consent and Konfigurationsprodukt gates,
/// and the source the MaLo-Ident cache follows through the fan-out.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MarktdConfig {
    /// Base URL of the `marktd` instance, e.g. `"http://marktd:8180"`.
    pub url: Option<String>,
    /// API key for `marktd`.
    pub api_key: Option<String>,
    /// Path to a file holding the `marktd` API key. Preferred over `api_key`.
    pub api_key_file: Option<PathBuf>,
    /// Standard Webhooks secret `marktd` signs its deliveries to makod with —
    /// the `secret` of makod's endpoint in marktd's
    /// `[[subscriptions.endpoints]]`.
    pub webhook_secret: Option<String>,
    /// Path to a file holding `webhook_secret`. Preferred over the inline form.
    pub webhook_secret_file: Option<PathBuf>,
}

/// `[maloid]` — BDEW MaLo-ID Identifikationsverfahren (API-Webdienste Strom).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MaloIdConfig {
    /// Counterparty MaLo-ID callback endpoints as `"MP-ID=URL"` pairs.
    pub partners: Option<Vec<String>>,
    /// Base URL of the BDEW Verzeichnisdienst used to resolve unknown
    /// counterparty endpoints.
    pub verzeichnisdienst_url: Option<String>,
    /// Each counterparty's EMT.API signature certificate as `"MP-ID=PATH"`
    /// pairs (a PEM file; repeat the MP-ID for a rollover). A Verzeichnisdienst
    /// record is used only when its signature verifies against one of these —
    /// the directory distributes no certificates (Regelungen zum
    /// Verzeichnisdienst 1.1, Kap. 1.6, S. 4).
    pub verzeichnisdienst_signing_certs: Option<Vec<String>>,
    /// The SM-PKI root certificate(s) (PEM) every `verzeichnisdienst_signing_certs`
    /// entry must chain to — required with them. Each entry's file holds the
    /// leaf first, then its Sub-CA.
    pub verzeichnisdienst_trust_anchor_pem_file: Option<PathBuf>,
}

// ── Loading ───────────────────────────────────────────────────────────────────

/// Read and parse the TOML config file at `path`.
///
/// # Errors
///
/// Returns an error if the file cannot be read or if the TOML is malformed /
/// contains unknown keys.
pub fn load(path: &Path) -> anyhow::Result<ConfigFile> {
    use anyhow::Context as _;
    let src = std::fs::read_to_string(path)
        .with_context(|| format!("reading config file: {}", path.display()))?;
    toml::from_str(&src).with_context(|| format!("parsing config file: {}", path.display()))
}

/// Resolve an inline value and its `*_file` companion into one value.
///
/// Supplying both is an error: the two would otherwise disagree silently and
/// the winner would be an implementation detail of field ordering.
///
/// An inline value carrying the `env:NAME` indirection is resolved through
/// [`mako_service::config::resolve_env`], the same convention every other
/// daemon gets from `mako_service::run`. makod assembles its own configuration
/// and so has to ask for it explicitly — and it is not cosmetic: an unresolved
/// `webhook_secret = "env:MAKOD_ERP_WEBHOOK_SECRET"` becomes the literal HMAC
/// key, and that literal is a constant published in this repository, so anyone
/// can forge a signed `de.mako.engine.process.*` event. A referenced-but-unset
/// variable fails here, at startup, rather than on the first request.
///
/// The `*_file` companion is read verbatim: a secret file's contents are the
/// secret, and `env:` is a convention of the TOML, not of the file.
///
/// # Errors
///
/// Returns an error when both forms are present, when the file cannot be read,
/// or when an `env:` reference names a variable that is not set.
pub fn either_inline_or_file(
    field: &str,
    inline: Option<String>,
    file: Option<&PathBuf>,
) -> anyhow::Result<Option<String>> {
    use anyhow::Context as _;
    match (inline, file) {
        (Some(_), Some(path)) => Err(anyhow::anyhow!(
            "config: {field} and {field}_file are both set ({}); provide exactly one",
            path.display()
        )),
        (Some(v), None) => Ok(Some(
            mako_service::config::resolve_env(&v)
                .with_context(|| format!("config: resolving {field}"))?,
        )),
        (None, Some(path)) => {
            Ok(Some(std::fs::read_to_string(path).with_context(|| {
                format!("config: reading {field}_file {}", path.display())
            })?))
        }
        (None, None) => Ok(None),
    }
}

/// Parse a file of `NAME=TOKEN` lines into the CLI's repeatable-flag form.
///
/// Blank lines and `#` comments are skipped so the file can be annotated.
///
/// # Errors
///
/// Returns an error when the file cannot be read or a line has no `=`.
pub fn read_pairs_file(field: &str, path: &Path) -> anyhow::Result<Vec<String>> {
    use anyhow::Context as _;
    let src = std::fs::read_to_string(path)
        .with_context(|| format!("config: reading {field} {}", path.display()))?;
    let mut out = Vec::new();
    for (n, line) in src.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        anyhow::ensure!(
            line.contains('='),
            "config: {field} {}:{}: expected NAME=VALUE, got {line:?}",
            path.display(),
            n + 1,
        );
        out.push(line.to_owned());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The documented minimal example must actually parse — `deny_unknown_fields`
    /// turns a stale doc example into a config that refuses to start.
    #[test]
    fn documented_example_parses() {
        let src = r#"
[logging]
level  = "info"
format = "json"

[otel]
endpoint = "http://otel-collector:4317"

[storage]
backend = "s3"

[storage.s3]
bucket = "my-makod-bucket"
prefix = "makod"

[deployment]
tenant = "stadtwerke-musterstadt"
rollen = ["nb-strom", "lf-strom"]

[[party]]
mp_id = "9900000000001"
roles = ["NB"]

[[party]]
mp_id = "9900000000002"
roles = ["LF"]

[http]
addr      = "0.0.0.0:8080"
auth_keys = ["erp-prod=token"]

[party.as4]
signing_cert_pem_file    = "/etc/makod/9900000000001/signing.cert.pem"
signing_key_pem_file     = "/etc/makod/9900000000001/signing.key.pem"
encryption_cert_pem_file = "/etc/makod/9900000000001/encryption.cert.pem"
encryption_key_pem_file  = "/etc/makod/9900000000001/encryption.key.pem"
tls_cert_pem_file        = "/etc/makod/9900000000001/tls.cert.pem"
tls_key_pem_file         = "/etc/makod/9900000000001/tls.key.pem"

[as4]
addr                  = "0.0.0.0:4080"
message_id_domain     = "as4.stadtwerke-musterstadt.de"
trust_anchor_pem_file = "/etc/makod/sm-pki-root.pem"
crl_signer_pem_file   = "/etc/makod/sm-pki-ccrl-s-root.pem"

[[as4.partner]]
mp_id                    = "9900000000002"
endpoint                 = "https://partner-a.example/as4/inbox"
encryption_cert_pem_file = "/etc/makod/partners/9900000000002.enc.pem"
signing_cert_pem_files   = ["/etc/makod/partners/9900000000002.sig.pem"]

[policy.as4]
unbekannte_absender = "bdew_ou_zulassen"
"#;
        let cfg: ConfigFile = toml::from_str(src).expect("documented example parses");
        assert!(cfg.party.expect("party").iter().any(|p| p.as4.is_some()));
        assert_eq!(cfg.as4.expect("as4").partner.len(), 1);
        assert_eq!(
            cfg.policy.as4.unbekannte_absender.get(),
            UnbekannteAbsender::BdewOuZulassen
        );
        let deployment = cfg.deployment.expect("deployment");
        assert_eq!(deployment.rollen.len(), 2);
        assert_eq!(deployment.tenant, "stadtwerke-musterstadt");
        assert!(cfg.otel.expect("otel").endpoint.is_some());
    }

    /// Setting an inline secret and its file companion is a hard error rather
    /// than a silent precedence rule.
    #[test]
    fn inline_and_file_conflict_is_rejected() {
        let err = either_inline_or_file(
            "erp.webhook_secret",
            Some("inline".to_owned()),
            Some(&PathBuf::from("/dev/null")),
        )
        .expect_err("both forms must be rejected");
        assert!(err.to_string().contains("provide exactly one"), "{err}");
    }

    /// An `env:` indirection is resolved, not shipped as the value.
    ///
    /// The literal `env:NAME` is non-empty, so every emptiness check upstream
    /// passes it through. What makes it dangerous rather than merely broken is
    /// that the placeholder is a constant in this repository: shipped as an
    /// HMAC key it is a secret the whole world already holds.
    ///
    /// `PATH` stands in for the secret: the crate denies `unsafe_code` and
    /// `std::env::set_var` is unsafe, so the test reads a variable the process
    /// already has rather than weakening the lint for a fixture.
    #[test]
    fn an_env_indirection_is_resolved() {
        let expected = std::env::var("PATH").expect("PATH is set in a test process");
        let got = either_inline_or_file("erp.webhook_secret", Some("env:PATH".to_owned()), None)
            .expect("a set variable resolves");
        assert_eq!(got.as_deref(), Some(expected.as_str()));
        assert_ne!(
            got.as_deref(),
            Some("env:PATH"),
            "the literal must not ship"
        );
    }

    /// A referenced-but-unset variable fails at startup and names itself.
    #[test]
    fn an_unset_env_indirection_is_refused() {
        let err = either_inline_or_file(
            "erp.webhook_secret",
            Some("env:MAKOD_TEST_ENV_DEFINITELY_UNSET".to_owned()),
            None,
        )
        .expect_err("an unset variable must not become the literal");
        let msg = format!("{err:#}");
        assert!(msg.contains("MAKOD_TEST_ENV_DEFINITELY_UNSET"), "{msg}");
        assert!(msg.contains("erp.webhook_secret"), "{msg}");
    }

    /// A plain literal is untouched, so a config may mix both forms.
    #[test]
    fn a_literal_value_passes_through() {
        let got = either_inline_or_file("marktd.api_key", Some("plain".to_owned()), None)
            .expect("a literal resolves to itself");
        assert_eq!(got.as_deref(), Some("plain"));
    }

    #[test]
    fn pairs_file_skips_comments_and_blanks() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("keys");
        std::fs::write(&path, "# comment\n\nerp=token1\nci=token2\n").expect("write");
        let pairs = read_pairs_file("http.auth_keys_file", &path).expect("parse");
        assert_eq!(pairs, vec!["erp=token1", "ci=token2"]);
    }

    #[test]
    fn pairs_file_rejects_a_line_without_a_separator() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("keys");
        std::fs::write(&path, "no-separator-here\n").expect("write");
        let err = read_pairs_file("http.auth_keys_file", &path).expect_err("must reject");
        assert!(err.to_string().contains("expected NAME=VALUE"), "{err}");
    }

    #[test]
    fn the_removed_deployment_roles_key_is_refused() {
        // A second role declaration beside `[deployment] rollen` could widen
        // the PIDs registered inside the declared modules; there is none.
        assert!(toml::from_str::<ConfigFile>("[engine]\ndeployment_roles = [\"NB\"]\n").is_err());
    }

    #[test]
    fn an_einrichtung_dienst_and_the_warning_window_parse() {
        let cfg: ConfigFile = toml::from_str(
            "[as4]\nzertifikat_warnfenster_tage = 14\n\n\
             [[einrichtung.dienst]]\nname = \"processd\"\nurl = \"http://processd:8590\"\n",
        )
        .expect("parses");
        assert_eq!(
            cfg.as4.and_then(|a| a.zertifikat_warnfenster_tage),
            Some(14)
        );
        assert_eq!(
            cfg.einrichtung.expect("einrichtung").dienst[0].name,
            "processd"
        );
    }

    /// The removed `as4.lenient_receipts` and `[[as4.partner]] quirks` keys
    /// still parse, so startup can refuse them naming the rule instead of a
    /// generic unknown-field error.
    #[test]
    fn the_removed_receipt_keys_are_recognised() {
        let cfg: ConfigFile = toml::from_str(
            "[as4]\nlenient_receipts = true\n\n[[as4.partner]]\nmp_id = \"9900000000002\"\n\
             quirks = [\"receipt-without-non-repudiation\"]\n",
        )
        .expect("parses");
        let as4 = cfg.as4.expect("as4");
        assert!(as4.lenient_receipts.is_some());
        assert!(as4.partner[0].quirks.is_some());
        assert!(LENIENT_RECEIPTS_REMOVED.contains("Kap. 7.3"));
        assert!(!LENIENT_RECEIPTS_REMOVED.contains("quirks"));
    }
}
