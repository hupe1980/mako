//! Configuration for `portald`.
//!
//! # Authentication model
//!
//! `portald` does **not** verify customer JWTs itself. Every portal request
//! carries the customer's `Authorization: Bearer` header, which is forwarded
//! verbatim to `vertragd GET /api/v1/kunden/authenticate?malo_id=…`. `vertragd`
//! owns the OIDC verifier, the customer record and the customer↔MaLo mapping,
//! so it is the only place that can answer "may this identity read this
//! delivery point". A second verifier here could only ever disagree with it,
//! and a portal that disagrees about ownership discloses one customer's
//! consumption, invoices and balance to another.
//!
//! There is deliberately no `oidc_issuer` / `oidc_audience` here: `portald`
//! verifies no tokens, and a key suggesting otherwise misstates where the trust
//! boundary is.
//!
//! # Minimal `portald.toml`
//!
//! ```toml
//! port   = 9480
//! tenant = "stadtwerke-musterstadt"
//!
//! # Required: the authorization authority. Without it portald cannot decide
//! # who owns a MaLo, and refuses to start (see `allow_insecure_no_auth`).
//! vertragd_url     = "http://vertragd:9780"
//! vertragd_api_key = "env:PORTALD_VERTRAGD_SERVICE_KEY"
//!
//! edmd_url        = "http://edmd:8380"
//! billingd_url    = "http://billingd:9280"
//! accountingd_url = "http://accountingd:9380"
//! einsd_url       = "http://einsd:9180"
//! marktd_url      = "http://marktd:8180"
//! outputd_url     = "http://outputd:9880"
//! ```

use secrecy::{ExposeSecret as _, SecretString};
use serde::Deserialize;

/// Runtime configuration loaded from `portald.toml` or `PORTALD_*` env vars.
// No `deny_unknown_fields`: `mako_service::load_config` surfaces the
// `PORTALD_CONFIG` path variable as a stray `config` key, which would otherwise
// make every deployment that points at its config via that variable fail.
#[derive(Debug, Clone, Deserialize)]
pub struct PortaldConfig {
    /// `[http]` — the listen address. Defaults to every interface on `9480`.
    #[serde(default = "default_http")]
    pub http: mako_service::config::HttpConfig,

    /// Operator tenant identifier (BDEW-Codenummer).
    pub tenant: String,

    /// `vertragd` base URL — **the authorization authority**.
    ///
    /// Every portal route resolves `(customer token, malo_id) → customer_id`
    /// through `GET /api/v1/kunden/authenticate` here, and the self-service
    /// write routes proxy to it. Absent, the service refuses to start unless
    /// [`Self::allow_insecure_no_auth`] is set.
    pub vertragd_url: Option<String>,
    /// Service credential for `vertragd`, sent as `X-Api-Key`.
    ///
    /// Never as `Authorization` — that header carries the **customer's** token
    /// and is what `vertragd` decides ownership from. Overwriting it with a
    /// service credential authorises every MaLo for every caller.
    pub vertragd_api_key: Option<SecretString>,

    /// `edmd` base URL — `GET /api/v1/lastgang/{malo_id}`, `/billing-period/{malo_id}`
    pub edmd_url: Option<String>,
    /// Bearer token for `edmd` API.
    pub edmd_api_key: Option<SecretString>,

    /// `billingd` base URL — `GET /api/v1/billing?malo_id=…`
    pub billingd_url: Option<String>,
    /// Bearer token for `billingd` API.
    pub billingd_api_key: Option<SecretString>,

    /// `accountingd` base URL — `GET /api/v1/accounts/{malo_id}/…`
    pub accountingd_url: Option<String>,
    /// Bearer token for `accountingd` API.
    pub accountingd_api_key: Option<SecretString>,

    /// `einsd` base URL — `GET /api/v1/anlagen?malo_id=…`
    pub einsd_url: Option<String>,
    /// Bearer token for `einsd` API.
    pub einsd_api_key: Option<SecretString>,

    /// `marktd` base URL — `GET /api/v1/versorgung/{malo_id}`
    pub marktd_url: Option<String>,
    /// Bearer token for `marktd` API.
    pub marktd_api_key: Option<SecretString>,

    /// `outputd` base URL — the customer's **document inbox**:
    /// `GET /api/v1/documents?malo_id=…` and the stored bytes of each one.
    ///
    /// Distinct from `billingd_url`, which lists billing *records* — what was
    /// calculated, drafts included. This lists what the customer was actually
    /// sent, which is what an inbox shows and what a § 41f EnWG dispute asks
    /// about.
    pub outputd_url: Option<String>,
    /// Bearer token for `outputd`.
    pub outputd_api_key: Option<SecretString>,

    /// The Lieferant's MP-ID a self-service SEPA mandate is registered under —
    /// the `lf_mp_id` configured in `accountingd`. Required: the tenant is an
    /// isolation key, and „Für jede Sparte (Gas bzw. Strom) und jede Rolle hat
    /// ein Marktteilnehmer genau eine MP-ID" (Identifikatoren AWH V1.2 Kap. 2.1).
    pub lf_mp_id: String,

    /// Serve portal routes without resolving customer ownership.
    ///
    /// Intended for local development against stub upstreams. It must be named
    /// in the config rather than reached by omitting `vertragd_url`, so that
    /// serving one customer's ledger to another is always a decision someone
    /// wrote down. Every request is logged at `warn` in this mode.
    #[serde(default)]
    pub allow_insecure_no_auth: bool,

    /// How the public Rechnung-nachrechnen page addresses the reader: `sie`
    /// (the default) or `du`. Set it to the value of outputd's
    /// `[policy] anrede`, so the page speaks like the letter that links to it.
    #[serde(default)]
    pub nachrechnen_anrede: crate::nachrechnen::Anrede,

    /// Reverse proxies whose `X-Forwarded-For` the public Nachrechnen page's
    /// rate limit believes — their last entry only. Empty: the TCP peer is the
    /// client.
    #[serde(default)]
    pub trusted_proxies: Vec<std::net::IpAddr>,
}

impl PortaldConfig {
    /// Resolve every `env:VARNAME` indirection in the loaded config.
    ///
    /// Without this the placeholder is used verbatim: a documented
    /// `edmd_api_key = "env:PORTALD_EDMD_SERVICE_KEY"` is sent as the literal
    /// bearer token `env:PORTALD_EDMD_SERVICE_KEY`, so every upstream call 401s
    /// and the portal shows a customer an empty dashboard instead of a
    /// configuration failure.
    ///
    /// # Errors
    ///
    /// Fails when a referenced environment variable is unset.
    pub fn resolve_env_refs(&mut self) -> anyhow::Result<()> {
        use mako_service::config::resolve_env;
        for slot in [
            &mut self.vertragd_url,
            &mut self.edmd_url,
            &mut self.billingd_url,
            &mut self.accountingd_url,
            &mut self.einsd_url,
            &mut self.marktd_url,
            &mut self.outputd_url,
        ] {
            if let Some(v) = slot.as_deref() {
                *slot = Some(resolve_env(v)?);
            }
        }
        for slot in [
            &mut self.vertragd_api_key,
            &mut self.edmd_api_key,
            &mut self.billingd_api_key,
            &mut self.accountingd_api_key,
            &mut self.einsd_api_key,
            &mut self.marktd_api_key,
            &mut self.outputd_api_key,
        ]
        .into_iter()
        .flatten()
        {
            *slot = resolve_env(slot.expose_secret())?.into();
        }
        self.tenant = resolve_env(&self.tenant)?;
        self.lf_mp_id = resolve_env(&self.lf_mp_id)?;
        Ok(())
    }

    /// The MP-ID a self-service SEPA mandate is registered under.
    #[must_use]
    pub fn lf_mp_id(&self) -> &str {
        &self.lf_mp_id
    }
}

impl mako_service::ServiceConfig for PortaldConfig {
    /// `portald` is stateless — no pool, no migrations.
    fn database(&self) -> Option<&mako_service::config::DatabaseConfig> {
        None
    }
    fn bind_addr(&self) -> String {
        self.http.addr.clone()
    }
}

fn default_http() -> mako_service::config::HttpConfig {
    mako_service::config::HttpConfig::on_port(9480)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A configuration reaches logs through `Debug`; its keys do not.
    #[test]
    fn debug_does_not_expose_the_upstream_keys() {
        let mut cfg: PortaldConfig = toml::from_str(
            "tenant = \"t\"\nlf_mp_id = \"9900357000028\"\nedmd_api_key = \"hunter2\"\n",
        )
        .expect("config parses");
        cfg.resolve_env_refs().expect("no references");
        assert_eq!(
            cfg.edmd_api_key
                .as_ref()
                .map(secrecy::ExposeSecret::expose_secret),
            Some("hunter2")
        );
        assert!(!format!("{cfg:?}").contains("hunter2"));
    }
}
