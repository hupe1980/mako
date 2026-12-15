//! HTTP client factory with mTLS and retry support.
//!
//! All EDI-Energy API-Webdienste **must** use mutual TLS with an EMT.API
//! certificate issued by SM-PKI.  This module provides a typed configuration
//! struct and a builder function that produce a properly configured
//! [`reqwest::Client`].
//!
//! For local / integration testing, [`TlsConfig::insecure`] creates a client
//! that skips certificate verification — **never use in production**.

#[cfg(feature = "client")]
use reqwest::Client;

#[cfg(feature = "client")]
use crate::error::Error;

// ── TLS configuration ─────────────────────────────────────────────────────────

/// TLS configuration for the `reqwest::Client`.
#[derive(Default, Clone)]
pub struct TlsConfig {
    /// PEM-encoded PKCS#8 private key for the client (mTLS identity).
    pub client_key_pem: Option<String>,
    /// PEM-encoded X.509 certificate chain for the client (mTLS identity).
    pub client_cert_pem: Option<String>,
    /// Exclusive server trust anchors. Each entry must contain at least one PEM certificate.
    /// An empty list selects the platform roots.
    pub root_ca_pems: Vec<String>,
    /// When `true`, accept any server certificate regardless of validity.
    ///
    /// **Testing only.** Setting this in production is a security vulnerability.
    pub accept_invalid_certs: bool,
}

impl std::fmt::Debug for TlsConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TlsConfig")
            .field("has_client_identity", &self.client_cert_pem.is_some())
            .field("root_ca_count", &self.root_ca_pems.len())
            .field("accept_invalid_certs", &self.accept_invalid_certs)
            .finish_non_exhaustive()
    }
}

impl TlsConfig {
    /// Create a configuration with no certificates — for local / mock testing.
    pub fn insecure() -> Self {
        Self {
            accept_invalid_certs: true,
            ..Default::default()
        }
    }

    /// Create a configuration from PEM strings.
    ///
    /// `root_ca_pems` must contain the SM-PKI sub-CA certificates used to
    /// validate server certificates in the energy market.
    pub fn from_pem(
        client_cert_pem: impl Into<String>,
        client_key_pem: impl Into<String>,
        root_ca_pems: Vec<String>,
    ) -> Self {
        Self {
            client_cert_pem: Some(client_cert_pem.into()),
            client_key_pem: Some(client_key_pem.into()),
            root_ca_pems,
            accept_invalid_certs: false,
        }
    }
}

// ── Retry configuration ───────────────────────────────────────────────────────

/// Retry policy for idempotent HTTP requests.
///
/// The spec mandates that all electricity API services are idempotent
/// (`initialTransactionId` is the idempotency key).  Retries should use
/// exponential back-off with jitter.
#[derive(Debug, Clone)]
pub struct RetryPolicy {
    /// Maximum number of retry attempts (excluding the initial attempt).
    pub max_retries: u32,
    /// Base delay between retries in milliseconds.
    pub base_delay_ms: u64,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_retries: 3,
            base_delay_ms: 500,
        }
    }
}

// ── Builder ───────────────────────────────────────────────────────────────────

/// Build a [`reqwest::Client`] from the given [`TlsConfig`].
///
/// The resulting client uses `rustls` and enables HTTP/1.1 + HTTP/2.
///
/// # Errors
///
/// Returns [`Error::Transport`] if:
/// - The mTLS identity PEM bytes are malformed.
/// - A configured trust entry is empty or contains an invalid certificate.
/// - The `reqwest` builder fails to initialise.
#[cfg(feature = "client")]
pub fn build_client(config: &TlsConfig) -> Result<Client, Error> {
    if config.client_cert_pem.is_some() != config.client_key_pem.is_some() {
        return Err(Error::Transport(
            "mTLS requires both certificate and private key".into(),
        ));
    }
    let mut builder = Client::builder()
        .use_rustls_tls()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .no_proxy()
        .danger_accept_invalid_certs(config.accept_invalid_certs)
        .timeout(std::time::Duration::from_secs(10));

    if !config.root_ca_pems.is_empty() {
        let mut roots = Vec::new();
        for (index, pem) in config.root_ca_pems.iter().enumerate() {
            let bundle = reqwest::Certificate::from_pem_bundle(pem.as_bytes())
                .map_err(|e| Error::Transport(format!("root_ca_pems[{index}]: {e}")))?;
            if bundle.is_empty() {
                return Err(Error::Transport(format!(
                    "root_ca_pems[{index}]: no PEM certificates"
                )));
            }
            roots.extend(bundle);
        }
        builder = builder.tls_certs_only(roots);
    }

    // Attach mTLS client identity.
    if let (Some(cert_pem), Some(key_pem)) = (&config.client_cert_pem, &config.client_key_pem) {
        // reqwest::Identity::from_pem accepts a combined PEM buffer
        // (certificate chain followed by private key, or vice versa).
        let combined = format!("{cert_pem}\n{key_pem}");
        let identity = reqwest::Identity::from_pem(combined.as_bytes())
            .map_err(|e| Error::Transport(format!("mTLS identity PEM: {e}")))?;
        builder = builder.identity(identity);
    }

    builder.build().map_err(|e| Error::Transport(e.to_string()))
}

#[cfg(all(test, feature = "client"))]
mod tests {
    use super::*;

    #[test]
    fn every_supplied_trust_entry_must_contain_a_certificate() {
        let root = include_str!("../../tests/fixtures/control-measures/transport-root.pem");
        for invalid in [
            "",
            "# no active certificates",
            "-----BEGIN CERTIFICATE-----\n!\n-----END CERTIFICATE-----",
        ] {
            let config = TlsConfig {
                root_ca_pems: vec![root.into(), invalid.into()],
                ..TlsConfig::default()
            };
            assert!(
                matches!(build_client(&config), Err(Error::Transport(message)) if message.contains("root_ca_pems[1]"))
            );
        }
    }

    #[tokio::test]
    async fn refuses_plain_http_and_incomplete_identity() {
        let config = TlsConfig::default();
        assert!(
            build_client(&config)
                .unwrap()
                .get("http://localhost/")
                .send()
                .await
                .unwrap_err()
                .is_builder()
        );
        let partial = TlsConfig {
            client_cert_pem: Some(String::new()),
            ..config
        };
        assert!(build_client(&partial).is_err());
    }
}
