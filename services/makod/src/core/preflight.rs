//! Configuration preflight — everything decidable before a socket is opened.
//!
//! # Why this module exists
//!
//! `makod --check` promises deployment pipelines one thing: *exit 0 means this
//! configuration will start*. That promise only holds if every fatal
//! configuration error is discovered **before** the check-mode exit.
//!
//! A config naming an AS4 partner with no encryption certificate, a partner
//! endpoint on plain `http://`, or a syntactically invalid Cedar policy that
//! passes `--check` and then kills the real boot does so after the pipeline
//! has promoted the release.
//!
//! Everything that can be judged from the configuration alone lives here.
//! `main` runs [`pruefe`] before the `--check` exit and hands the resolved
//! values to the workers, so the check and the boot cannot diverge: they run the
//! same code and the boot consumes the check's own output.
//!
//! # What is deliberately *not* here
//!
//! Anything requiring the network or the store: OIDC discovery, the JWKS fetch,
//! socket binds, SlateDB opening. `--check` must be runnable from a CI runner
//! with no route to the identity provider. OIDC *arguments* are still validated
//! (an issuer without an audience is rejected); only the round-trip is deferred.

use std::collections::HashMap;

use crate::as4_clients::{As4Clients, As4Setup};
use mako_service::findings::{Befund, Bereich};

use crate::cedar_authz::{CedarAuthorizer, DefaultPolicy, NamedKey};

/// Whether `url` may be used as an outbound delivery destination.
///
/// `true` for HTTPS, and for `localhost` on any scheme so a development
/// instance can point at a local stub.
///
/// # Why this is one function
///
/// Three different paths can set a MaLo-ID callback address: the
/// `--maloid-partner` flag, a record discovered from the BDEW
/// Verzeichnisdienst, and `PUT /admin/partners/{mp_id}`. Only the first was
/// checked at all, and only for parseability — so an endpoint on plain
/// `http://` reached the store through either of the other two and `makod` then
/// posted a `MaloIdentResultPositive` to it: the Marktlokation, its postal
/// address and its NB/MSB assignment, in the clear (DSGVO Art. 32). A rule
/// enforced on one of three paths is not enforced.
#[must_use]
pub fn is_secure_endpoint(url: &reqwest::Url) -> bool {
    url.scheme() == "https" || url.host_str() == Some("localhost")
}

/// The `COM` DE 3155 qualifiers whose address is a URL `makod` **delivers to**.
///
/// The rules `As4::builder(..).build()` holds the AS4 key material to.
pub const AS4_BUILD_QUELLE: &str = "Regelungen zum Übertragungsweg für AS4 2.6, Kap. 1.3 (S. 3), \
     Kap. 2 (S. 4), Kap. 3 (S. 5), Kap. 5.2 (S. 6); BDEW AS4-Profil 1.2 Kap. 2.2.6.1 (S. 10), \
     Kap. 2.3.4.4 (S. 17)";

/// `AK`/`AS4` is the AS4 inbox, `AW` the API-Webdienste callback. Everything
/// else a `COM` segment can carry — `EM` e-mail, `TE` telephone, `FX` — is
/// contact data, not a delivery destination, and is stored as given.
pub const DELIVERY_CHANNEL_QUALIFIERS: &[&str] = &["AK", "AS4", "AW"];

/// `true` when `qualifier` names a channel `makod` delivers to, and `address`
/// is not a URL [`is_secure_endpoint`] accepts.
#[must_use]
pub fn is_insecure_delivery_channel(qualifier: &str, address: &str) -> bool {
    DELIVERY_CHANNEL_QUALIFIERS.contains(&qualifier)
        && !reqwest::Url::parse(address).is_ok_and(|u| is_secure_endpoint(&u))
}

/// Raw configuration values the preflight judges.
///
/// Borrowed from the parsed CLI struct in `main`. Kept as an explicit input
/// rather than `&Cli` because `Cli` belongs to the binary target and this module
/// is compiled into the library target as well.
pub struct PreflightInput<'a> {
    /// `[deployment] tenant`.
    pub tenant: &'a str,
    /// `[[party]]`, whose `[party.as4]` carry the AS4 key material.
    pub parties: &'a [crate::config::PartyConfig],
    /// The registry built from `parties` (agency per MP-ID).
    pub registry: &'a crate::party_registry::MpIdRegistry,
    /// `[as4]`.
    pub as4: &'a crate::config::As4Config,
    /// Explicit socket addresses for isolated development MSH and test CA hosts.
    pub development_routes: &'a [(String, std::net::SocketAddr)],
    /// `[policy]`.
    pub policy: &'a crate::config::MakodPolicy,
    /// `--as4-addr` is set, so the inbound transport will start.
    pub as4_inbound_enabled: bool,
    /// `--http-addr` is set.
    pub http_enabled: bool,
    /// `--api-webdienste-addr` is set.
    pub webdienste_enabled: bool,
    /// `--webdienste-allow-unauthenticated`.
    pub webdienste_allow_unauthenticated: bool,
    /// Whether an mTLS client certificate **and** key are configured for
    /// calling somebody else's API-Webdienste.
    pub webdienste_client_identity: bool,
    /// `--allow-unauthenticated-webdienste-client`.
    pub allow_unauthenticated_webdienste_client: bool,
    /// Whether `--webdienste-signing-key-pem` is configured.
    pub webdienste_signing_key: bool,
    /// `--webdienste-signer-ca`: the SM-PKI root and Sub-CAs an inbound content
    /// signature must be issued under.
    pub webdienste_signer_ca: Option<&'a std::path::Path>,
    /// `--allow-no-as4-signing`.
    pub allow_no_as4_signing: bool,
    /// `--edifact-outbox-webhook-url`.
    pub edifact_outbox_webhook_url: Option<&'a str>,
    pub erp_webhook_secret: Option<&'a str>,
    pub erp_previous_secret: Option<&'a str>,
    pub erp_previous_until: Option<&'a str>,
    pub marktd_webhook_secret: Option<&'a str>,
    /// `--erp-webhook-url`.
    pub erp_webhook_url: Option<&'a str>,
    /// `--netzzugang-endpoint-url`.
    pub netzzugang_endpoint_url: Option<&'a str>,
    /// `--maloid-partner MP-ID=URL` pairs.
    pub maloid_partner: &'a [String],
    /// `--verzeichnisdienst-url`.
    pub verzeichnisdienst_url: Option<&'a str>,
    /// `--verzeichnisdienst-signing-cert MP-ID=PATH` pairs.
    pub verzeichnisdienst_signing_cert: &'a [String],
    /// `--verzeichnisdienst-trust-anchor`: the SM-PKI root(s) they chain to.
    pub verzeichnisdienst_trust_anchor: Option<&'a std::path::Path>,
    /// `--marktd-url`.
    pub marktd_url: Option<&'a str>,
    /// `--marktd-api-key`.
    pub marktd_api_key: Option<&'a str>,
    /// `--auth-key NAME=TOKEN` pairs.
    pub auth_keys: &'a [String],
    /// Concatenated `*.cedar` policy text from `--cedar-policy-dir`.
    pub cedar_policies: Option<String>,
    /// `--cedar-permit-all`.
    pub cedar_permit_all: bool,
    /// `[authz] act_on_behalf` — the principals granted `ActOnBehalf`.
    pub act_on_behalf: &'a [String],
    /// `--oidc-issuer`.
    pub oidc_issuer: Option<&'a str>,
    /// `--oidc-audience`.
    pub oidc_audience: Option<&'a str>,
}

/// Validated configuration, consumed by the workers and the servers.
///
/// Producing one of these is the proof that the configuration is startable.
pub struct Preflight {
    /// Validated ERP keys shared by all outbound webhook workers.
    pub erp_keys: Option<mako_service::webhook::SigningKeys>,
    /// One AS4 client per local MP-ID, each `As4::builder(..).build()` run —
    /// `None` when AS4 is not configured.
    pub as4: Option<As4Clients>,
    /// MaLo-ID callback endpoints, keyed by counterparty Marktpartner-ID.
    pub maloid_partners: HashMap<String, reqwest::Url>,
    /// Verzeichnisdienst base URL.
    pub verzeichnisdienst_url: Option<reqwest::Url>,
    /// Each counterparty's EMT.API signature keys, against which its
    /// Verzeichnisdienst records are verified.
    pub verzeichnisdienst_signers:
        HashMap<String, Vec<energy_api::transport::jws::RecordVerifyingKey>>,
    /// The CAs an inbound API-Webdienste signature is checked against — `None`
    /// when the port is not served.
    pub webdienste_signers: Option<crate::transport::sm_pki::SignerTrust>,
    /// Parsed named API keys.
    pub auth_keys: Vec<NamedKey>,
    /// Cedar policy text supplied by the operator.
    pub cedar_policies: Option<String>,
    /// Which built-in baseline the authorizer runs with.
    pub cedar_default_policy: DefaultPolicy,
}

/// Whether an action constraint covers `MaKo::Action::"ActOnBehalf"`.
fn grants_act_on_behalf(constraint: &cedar_policy::ActionConstraint) -> bool {
    let is_it = |uid: &cedar_policy::EntityUid| {
        uid.type_name().to_string() == "MaKo::Action" && uid.id().unescaped() == "ActOnBehalf"
    };
    match constraint {
        cedar_policy::ActionConstraint::Any => true,
        cedar_policy::ActionConstraint::Eq(uid) => is_it(uid),
        cedar_policy::ActionConstraint::In(uids) => uids.iter().any(is_it),
    }
}

/// Validate the configuration and resolve it into ready-to-use values.
///
/// # Errors
///
/// Every fatal configuration error [`pruefe`] finds, one per line.
///
/// The tests' view of [`pruefe`]; startup reads the findings.
#[cfg(test)]
pub fn preflight(input: &PreflightInput<'_>) -> anyhow::Result<Preflight> {
    pruefe(input).map_err(|befunde| {
        anyhow::anyhow!(
            "{}",
            befunde
                .iter()
                .map(|b| b.text.as_str())
                .collect::<Vec<_>>()
                .join("\n")
        )
    })
}

/// Validate the configuration and resolve it into ready-to-use values,
/// reporting **every** fatal error as a [`Befund`] at its `makod.toml` path
/// rather than stopping at the first.
///
/// # Errors
///
/// Every finding, when there is one. Each would otherwise abort the real
/// boot, which is precisely why the check runs them all before `--check`
/// reports success.
#[expect(
    clippy::too_many_lines,
    reason = "one check per door, in boot order; splitting it scatters the order the module doc describes"
)]
pub fn pruefe(input: &PreflightInput<'_>) -> Result<Preflight, Vec<Befund>> {
    let mut out: Vec<Befund> = Vec::new();
    let zugriff =
        |pfad: &str, text: String| Befund::blockiert(pfad, text).bereich(Bereich::Zugriff);

    // ── Ingest transport ─────────────────────────────────────────────────────
    //
    // A daemon that can receive nothing is a misconfiguration, not a quiet
    // idle process — and it is caught here, before the workers are spawned.
    // Discovered afterwards the failure is racy and unreportable by `--check`.
    if !(input.as4_inbound_enabled || input.http_enabled) {
        out.push(
            Befund::blockiert(
                "http.addr",
                "No ingest transport configured: neither --as4-addr nor --http-addr is set. \
                 The engine could not receive any inbound message. Set at least one.",
            )
            .bereich(Bereich::Erreichbarkeit),
        );
    }

    // ── Authenticated ports need credentials ─────────────────────────────────
    let needs_auth =
        input.http_enabled || (input.webdienste_enabled && !input.webdienste_allow_unauthenticated);
    if needs_auth && input.auth_keys.is_empty() && input.oidc_issuer.is_none() {
        out.push(zugriff(
            "authz.auth_keys",
            "--auth-key / MAKOD_AUTH_KEYS or --oidc-issuer / MAKOD_OIDC_ISSUER is \
             required when --http-addr or --api-webdienste-addr is set.\n\
             These ports perform privileged operations (submitting commands, \
             API-Webdienste requests) and must not be \
             exposed unauthenticated.\n\
             Provide at least one named API key with --auth-key NAME=TOKEN \
             (e.g. --auth-key erp-prod=$(openssl rand -hex 32)), or configure \
             an OIDC issuer with --oidc-issuer <URL> --oidc-audience <AUD>."
                .to_owned(),
        ));
    }

    // ── OIDC arguments (no network round-trip) ───────────────────────────────
    if input.oidc_issuer.is_some() && input.oidc_audience.is_none() {
        out.push(zugriff(
            "oidc.audience",
            "--oidc-audience / MAKOD_OIDC_AUDIENCE is required when \
             --oidc-issuer / MAKOD_OIDC_ISSUER is set"
                .to_owned(),
        ));
    }
    if let Some(issuer) = input.oidc_issuer {
        match reqwest::Url::parse(issuer) {
            Err(e) => out.push(zugriff(
                "oidc.issuer",
                format!("--oidc-issuer: invalid URL {issuer:?}: {e}"),
            )),
            Ok(url) if !(url.scheme() == "https" || url.host_str() == Some("localhost")) => {
                out.push(zugriff(
                    "oidc.issuer",
                    format!(
                        "--oidc-issuer must use HTTPS (got {issuer:?}); bearer tokens would \
                         otherwise be validated against keys fetched over plaintext"
                    ),
                ));
            }
            Ok(_) => {}
        }
    }

    // ── Cedar ────────────────────────────────────────────────────────────────
    let parse_keys = || {
        input
            .auth_keys
            .iter()
            .map(|s| NamedKey::from_arg(s))
            .collect::<Result<Vec<_>, _>>()
    };
    let auth_keys = match parse_keys() {
        Ok(keys) => Some(keys),
        Err(e) => {
            out.push(zugriff("authz.auth_keys", e.to_string()));
            None
        }
    };
    // Default-deny, like every other service in the platform. The permit-all
    // baseline is an explicit development opt-in, because an operator's own
    // `permit` statements cannot narrow it — beside it, a least-privilege policy
    // set grants nothing it did not already grant.
    let cedar_default_policy = if input.cedar_permit_all {
        DefaultPolicy::PermitAll
    } else {
        DefaultPolicy::Deny
    };
    // Deny with no grants authorises nothing: every route answers 403 and the
    // deployment reads as broken rather than as unconfigured.
    if !(input.cedar_permit_all
        || input
            .cedar_policies
            .as_ref()
            .is_some_and(|p| !p.trim().is_empty()))
    {
        out.push(zugriff(
            "authz.cedar_policy_dir",
            "authorization is default-deny and no Cedar policies are configured, so every \
             request would be refused. Point --cedar-policy-dir (authz.cedar_policy_dir) at \
             a policy set — `services/makod/src/cedar/conservative.cedar` is the \
             least-privilege starting point — or pass --cedar-permit-all to run without \
             authorization (development only)."
                .to_owned(),
        ));
    }
    // Compile the policy set now. Building the real authorizer later needs an
    // OIDC verifier, which needs the network; the policy text does not, and a
    // policy that fails to parse is the failure this catches. `NamedKey` holds a
    // `SecretString` and is deliberately not `Clone`, so the throw-away
    // authorizer gets its own parse of the same arguments.
    if let Ok(keys) = parse_keys()
        && let Err(e) = CedarAuthorizer::new(
            keys,
            input.cedar_policies.clone(),
            None,
            Some(input.tenant.to_owned()),
            cedar_default_policy,
        )
    {
        out.push(zugriff(
            "authz.cedar_policy_dir",
            format!("Cedar policy set is invalid: {e}"),
        ));
    }

    // ── ActOnBehalf: only a named service ────────────────────────────────────
    //
    // `ActOnBehalf` lets a caller name another as a command's actor, so a
    // command it relays is recorded as a person's approval. Granted to an
    // OIDC subject or to every principal, any person's token could record an
    // approval in someone else's name — so the grant goes to a named service
    // key (`--auth-key NAME=…`) and to nothing broader.
    let key_names: Vec<&str> = input
        .auth_keys
        .iter()
        .filter_map(|k| k.split_once('=').map(|(n, _)| n.trim()))
        .collect();
    for name in input.act_on_behalf {
        if !key_names.contains(&name.as_str()) {
            out.push(zugriff(
                "authz.act_on_behalf",
                format!(
                    "[authz] act_on_behalf grants {name:?}, which is not a service key \
                     (--auth-key NAME=TOKEN names {}). ActOnBehalf records a relayed command \
                     as a person's approval; only a service makod issued a key to may hold it.",
                    if key_names.is_empty() {
                        "none".to_owned()
                    } else {
                        key_names.join(", ")
                    }
                ),
            ));
        }
    }
    if let Some(text) = input.cedar_policies.as_deref()
        && let Ok(set) = text.parse::<cedar_policy::PolicySet>()
    {
        // `[authz] act_on_behalf` writes grants of its own into the set; they
        // are no operator policy.
        let own: std::collections::HashSet<String> =
            crate::cedar_authz::with_act_on_behalf(None, input.act_on_behalf)
                .and_then(|text| text.parse::<cedar_policy::PolicySet>().ok())
                .map(|set| set.policies().map(ToString::to_string).collect())
                .unwrap_or_default();
        // Beside the baseline a `permit` restricts nobody: the policy set reads
        // as least privilege and every authenticated caller is admin.
        if input.cedar_permit_all
            && set.policies().any(|p| {
                p.effect() == cedar_policy::Effect::Permit
                    && !grants_act_on_behalf(&p.action_constraint())
                    && !own.contains(&p.to_string())
            })
        {
            out.push(zugriff(
                "authz.permit_all",
                "authz.permit_all is set beside a policy directory that grants permissions. \
                 The baseline allows every authenticated caller everything, so those grants \
                 restrict nobody; drop permit_all (--cedar-permit-all) to put them in force. \
                 Only `forbid` policies narrow the baseline."
                    .to_owned(),
            ));
        }
        for policy in set.policies() {
            if policy.effect() == cedar_policy::Effect::Permit
                && grants_act_on_behalf(&policy.action_constraint())
                && !matches!(
                    policy.principal_constraint(),
                    cedar_policy::PrincipalConstraint::Eq(_)
                )
            {
                out.push(zugriff(
                    "authz.cedar_policy_dir",
                    format!(
                        "Cedar policy {} grants ActOnBehalf to more than one named principal \
                         ({}). Grant it only as `principal == MaKo::Principal::\"<service>\"` \
                         — through [authz] act_on_behalf — so no person's token can record an \
                         approval in another's name.",
                        policy.id(),
                        policy
                            .to_string()
                            .split_whitespace()
                            .collect::<Vec<_>>()
                            .join(" ")
                    ),
                ));
            }
        }
    }

    // ── AS4 clients ──────────────────────────────────────────────────────────
    //
    // `As4::builder(Profile::bdew())…build()` per local MP-ID is the startup
    // check of the AS4 key material: every refusal is `asx::ErrorKind::Config`
    // naming the setting and the rule — a signer that does not chain to the
    // SM-PKI root, a certificate of the local or a partner triple without the
    // MP-ID in its OU or without exactly one URI subject alternative name
    // (Regelungen zum Übertragungsweg für AS4 2.6, Kap. 5.2), a partner
    // endpoint other than its encryption certificate's address (Kap. 2) or
    // on an IP address (Kap. 3), a TLS key that is not EC. Running it here is
    // what makes `--check` report the refusal instead of the first delivery.
    let as4_configured = input.parties.iter().any(|p| p.as4.is_some());
    let as4 = match As4Setup::from_config(
        input.as4,
        input.parties,
        input.registry,
        input.policy.as4.unbekannte_absender.get(),
    ) {
        Err(e) => {
            out.push(Befund::aus_fehler("as4", e).bereich(Bereich::Zertifikate));
            None
        }
        Ok(None) => None,
        Ok(Some(setup)) => match if input.development_routes.is_empty() {
            As4Clients::build(setup)
        } else {
            As4Clients::build_with_resolve(setup, input.development_routes.to_vec())
        } {
            Ok(clients) => Some(clients),
            Err(e) => {
                out.push(
                    Befund::aus_fehler("party.as4", e)
                        .bereich(Bereich::Zertifikate)
                        .quelle(AS4_BUILD_QUELLE),
                );
                None
            }
        },
    };
    if input.as4_inbound_enabled && !as4_configured {
        out.push(
            Befund::blockiert(
                "as4.addr",
                "--as4-addr is set but no [[party]] has [party.as4] key material, so there is no \
                 local MP-ID to serve: each MP-ID's inbox is /as4/inbox/<MP-ID>, served with its own \
                 signing, encryption and TLS key pairs",
            )
            .bereich(Bereich::Zertifikate),
        );
    }

    // ── API-Webdienste outbound: the identity this daemon calls under ────────
    //
    // The EDI-Energy API-Webdienste authenticate their callers by mutual TLS
    // with an EMT.API certificate from the BSI SM-PKI. Without one the TLS
    // handshake still completes locally — a client simply presents nothing —
    // and the call is refused at the counterparty. That is the worst place for
    // it to surface: the failure is a remote 4xx on a Frist rather than a line
    // of startup output, and it looks like the counterparty's outage.
    if (input.verzeichnisdienst_url.is_some() || !input.maloid_partner.is_empty())
        && !input.webdienste_client_identity
        && !input.allow_unauthenticated_webdienste_client
    {
        out.push(
            Befund::blockiert(
                "webdienste.client_cert_pem_file",
                "an API-Webdienst is configured (--verzeichnisdienst-url / --maloid-partner) but no \
                 mTLS client identity is: the EDI-Energy API-Webdienste authenticate callers by \
                 mutual TLS with an EMT.API certificate from the BSI SM-PKI, so every call would be \
                 refused by the counterparty.\n\
                 Set --webdienste-client-cert-pem and --webdienste-client-key-pem (or \
                 webdienste.client_cert_pem_file / client_key_pem_file in makod.toml), or pass \
                 --allow-unauthenticated-webdienste-client for dev/test.",
            )
            .bereich(Bereich::Zertifikate),
        );
    }

    // ── API-Webdienste: every interaction is signed ──────────────────────────
    //
    // Regelungen zum Übertragungsweg für API-Webdienste 1.2, Kap. 3.3: „Jede
    // API-Interaktion und der übertragene Payload wird signiert" (MUST). The
    // MaLo-ID callbacks this daemon sends — answering the `:8090` port, or
    // calling a configured partner — carry that signature only when a key is
    // configured, so a missing key is refused here rather than discovered as
    // unsigned traffic. The declared dev/test escape covers it as it covers
    // the missing mTLS identity.
    if (input.webdienste_enabled
        || !input.maloid_partner.is_empty()
        || input.verzeichnisdienst_url.is_some())
        && !input.webdienste_signing_key
        && !input.allow_unauthenticated_webdienste_client
    {
        out.push(
            Befund::blockiert(
                "webdienste.signing_key_pem_file",
                "an API-Webdienst is configured (--api-webdienste-addr / --maloid-partner / \
                 --verzeichnisdienst-url) but no content signing key is: every API-Webdienste \
                 interaction is signed (Regelungen zum Übertragungsweg für API-Webdienste 1.2, \
                 Kap. 3.3), and a request without the signature is one the counterparty may refuse.\n\
                 Set --webdienste-signing-key-pem (or webdienste.signing_key_pem_file in \
                 makod.toml) to the EMT.API key, or pass --allow-unauthenticated-webdienste-client \
                 for dev/test.",
            )
            .bereich(Bereich::Zertifikate)
            .quelle("Regelungen zum Übertragungsweg für API-Webdienste 1.2, Kap. 3.3"),
        );
    }

    // ── Outbound delivery path ───────────────────────────────────────────────
    //
    // Signing material drives the AS4 sender; the EDIFACT webhook is the
    // development substitute. With neither, outbound EDIFACT is logged and
    // rescheduled forever, which is a silent regulatory failure.
    if !(as4_configured || input.edifact_outbox_webhook_url.is_some() || input.allow_no_as4_signing)
    {
        out.push(
            Befund::blockiert(
                "party.as4",
                "AS4 is not configured (no [party.as4] key material) and no \
                 --edifact-outbox-webhook-url fallback is configured. \
                 Outbound EDIFACT delivery would silently fail for all messages. \
                 To suppress this error in non-production environments, pass \
                 --allow-no-as4-signing.",
            )
            .bereich(Bereich::Erreichbarkeit),
        );
    }

    // ── § 20b EnWG platform endpoint ─────────────────────────────────────────
    //
    // § 20b Abs. 3 EnWG leaves the platform's interface and the Zeitpunkt of
    // the data exchange to a BNetzA Festlegung nach § 29 Abs. 1, and none has
    // been issued. An endpoint configured now could only receive mako's
    // internal request JSON — a format nobody published — so it is refused;
    // requests reach the operator over the ERP webhook.
    if input.netzzugang_endpoint_url.is_some() {
        out.push(
            Befund::blockiert(
                "erp.netzzugang_endpoint_url",
                "--netzzugang-endpoint-url is set, but no § 20b EnWG platform interface is \
                 published (§ 20b Abs. 3 EnWG leaves it to a BNetzA Festlegung nach § 29 Abs. 1, \
                 and none is issued). Remove the setting: § 20b requests reach the operator as \
                 de.mako.engine.netzzugang.uebermittlungsbedarf CloudEvents on the ERP webhook.",
            )
            .bereich(Bereich::Erreichbarkeit)
            .quelle("§ 20b Abs. 3 EnWG"),
        );
    }

    // ── Outbound callback URLs ───────────────────────────────────────────────
    //
    // Every one of these is a delivery destination. An unparseable URL is not
    // discovered until the first message is due, and by then the failure shows
    // up as a delivery error on a regulated message rather than as the
    // configuration typo it is.
    for (flag, pfad, value) in [
        (
            "--edifact-outbox-webhook-url",
            "erp.edifact_outbox_webhook_url",
            input.edifact_outbox_webhook_url,
        ),
        (
            "--erp-webhook-url",
            "erp.webhook_url",
            input.erp_webhook_url,
        ),
        ("--marktd-url", "marktd.url", input.marktd_url),
    ] {
        let Some(raw) = value else { continue };
        let fehler = match reqwest::Url::parse(raw) {
            Err(e) => Some(format!("{flag}: invalid URL {raw:?}: {e}")),
            Ok(url) if !matches!(url.scheme(), "http" | "https") => Some(format!(
                "{flag}: expected an http(s) URL, got scheme {:?} in {raw:?}",
                url.scheme()
            )),
            Ok(url) if url.host_str().is_none() => {
                Some(format!("{flag}: URL has no host: {raw:?}"))
            }
            Ok(_) => None,
        };
        if let Some(text) = fehler {
            out.push(Befund::blockiert(pfad, text).bereich(Bereich::Erreichbarkeit));
        }
    }

    // ── MaLo-ID partner directory ────────────────────────────────────────────
    let mut maloid_partners = HashMap::new();
    for pair in input.maloid_partner {
        let Some((mp_id, url_str)) = pair.split_once('=') else {
            out.push(
                Befund::blockiert(
                    "maloid.partner",
                    format!("--maloid-partner: expected MP-ID=URL, got {pair:?}"),
                )
                .bereich(Bereich::Erreichbarkeit),
            );
            continue;
        };
        match reqwest::Url::parse(url_str.trim()) {
            Err(e) => out.push(
                Befund::blockiert(
                    "maloid.partner",
                    format!("--maloid-partner: invalid URL {url_str:?}: {e}"),
                )
                .bereich(Bereich::Erreichbarkeit),
            ),
            // An AS4 partner endpoint has to be HTTPS; this one carries the
            // Marktlokation's postal address and its NB/MSB assignment.
            Ok(url) if !is_secure_endpoint(&url) => out.push(
                Befund::blockiert(
                    "maloid.partner",
                    format!(
                        "--maloid-partner: the callback URL for {} must use HTTPS (got {url_str:?}). \
                         A MaLo-ID callback carries the Marktlokation's address and its NB/MSB \
                         assignment; it is not sent in the clear.",
                        mp_id.trim(),
                    ),
                )
                .bereich(Bereich::Erreichbarkeit),
            ),
            Ok(url) => {
                maloid_partners.insert(mp_id.trim().to_owned(), url);
            }
        }
    }

    let verzeichnisdienst_url = match input.verzeichnisdienst_url.map(reqwest::Url::parse) {
        None => None,
        Some(Ok(url)) => Some(url),
        Some(Err(e)) => {
            out.push(
                Befund::blockiert(
                    "webdienste.verzeichnisdienst_url",
                    format!(
                        "--verzeichnisdienst-url: invalid URL {:?}: {e}",
                        input.verzeichnisdienst_url.unwrap_or_default()
                    ),
                )
                .bereich(Bereich::Erreichbarkeit),
            );
            None
        }
    };

    // ── Verzeichnisdienst record signers ─────────────────────────────────────
    //
    // A record is the provider's statement, verified against its EMT.API
    // signature certificate (Regelungen zum Verzeichnisdienst 1.1, Kap. 2.2,
    // S. 6), which only the issuing Sub-CA distributes (Kap. 1.6, S. 4). A
    // certificate that does not load would leave that partner's records
    // refused at runtime, so it is refused here. A pinned certificate is used
    // only once it chains to the SM-PKI root (Kap. 3.2, S. 7: the CP governs
    // their validation) and names its MP-ID in the OU; the CP is not mirrored,
    // so the root is the operator's to configure, and without it every pinned
    // certificate is refused rather than trusted because a file says so.
    let mut verzeichnisdienst_signers: HashMap<String, Vec<_>> = HashMap::new();
    let anker = match input.verzeichnisdienst_trust_anchor {
        _ if input.verzeichnisdienst_signing_cert.is_empty() => Vec::new(),
        None => {
            out.push(
                Befund::blockiert(
                    "maloid.verzeichnisdienst_trust_anchor_pem_file",
                    "--verzeichnisdienst-signing-cert is set without \
                     --verzeichnisdienst-trust-anchor: a pinned EMT.API certificate is used only \
                     once it chains to the SM-PKI root, so name the root certificate",
                )
                .bereich(Bereich::Zertifikate)
                .quelle("Regelungen zum Verzeichnisdienst 1.1, Kap. 3.2 (S. 7)"),
            );
            Vec::new()
        }
        Some(pfad) => match std::fs::read_to_string(pfad)
            .map_err(|e| e.to_string())
            .and_then(|pem| crate::transport::sm_pki::pem_certificates(&pem))
        {
            Ok(anker) => anker,
            Err(e) => {
                out.push(
                    Befund::blockiert(
                        "maloid.verzeichnisdienst_trust_anchor_pem_file",
                        format!("{}: {e}", pfad.display()),
                    )
                    .bereich(Bereich::Zertifikate),
                );
                Vec::new()
            }
        },
    };
    let jetzt = std::time::SystemTime::now();
    for pair in input.verzeichnisdienst_signing_cert {
        let loaded = pair
            .split_once('=')
            .ok_or_else(|| format!("expected MP-ID=PATH, got {pair:?}"))
            .and_then(|(mp_id, path)| {
                let pem = std::fs::read_to_string(path.trim())
                    .map_err(|e| format!("{}: {e}", path.trim()))?;
                if !anker.is_empty() {
                    crate::transport::sm_pki::check_emt_api(&pem, mp_id.trim(), &anker, jetzt)
                        .map_err(|e| format!("{}: {e}", path.trim()))?;
                }
                crate::transport::webdienste::verifying_key_from_cert_pem(&pem)
                    .map(|key| (mp_id.trim().to_owned(), key))
                    .map_err(|e| format!("{}: {e}", path.trim()))
            });
        match loaded {
            Ok((mp_id, key)) => verzeichnisdienst_signers
                .entry(mp_id)
                .or_default()
                .push(key),
            Err(e) => out.push(
                Befund::blockiert(
                    "maloid.verzeichnisdienst_signing_certs",
                    format!("--verzeichnisdienst-signing-cert: {e}"),
                )
                .bereich(Bereich::Zertifikate),
            ),
        }
    }

    // ── Inbound content signatures ───────────────────────────────────────────
    //
    // A request carries its signer's leaf alone, and a signature that verifies
    // under a certificate anyone may have made proves nothing about its sender.
    let webdienste_signers = if input.webdienste_enabled {
        let loaded = input
            .webdienste_signer_ca
            .ok_or_else(|| {
                "--api-webdienste-addr is set without --webdienste-signer-ca \
                 (webdienste.signer_ca_pem_file): name the SM-PKI root and the Sub-CAs that \
                 issue EMT.API signature certificates, or any self-made certificate signs an \
                 inbound order"
                    .to_owned()
            })
            .and_then(|path| {
                std::fs::read_to_string(path)
                    .map_err(|e| e.to_string())
                    .and_then(|pem| crate::transport::sm_pki::SignerTrust::from_pem(&pem))
                    .map_err(|e| format!("--webdienste-signer-ca {}: {e}", path.display()))
            });
        match loaded {
            Ok(trust) => Some(trust),
            Err(e) => {
                out.push(
                    Befund::blockiert("webdienste.signer_ca_pem_file", e)
                        .bereich(Bereich::Zertifikate)
                        .quelle("Regelungen zum Übertragungsweg für API-Webdienste 1.2, Kap. 3.3"),
                );
                None
            }
        }
    } else {
        None
    };

    let previous = match (input.erp_previous_secret, input.erp_previous_until) {
        (None, None) => None,
        (Some(secret), Some(raw)) => {
            match time::OffsetDateTime::parse(raw, &time::format_description::well_known::Rfc3339) {
                Ok(until) if until.nanosecond() == 0 => Some((secret, until.unix_timestamp())),
                _ => {
                    out.push(zugriff(
                        "erp.previous_webhook_secret_until",
                        "Use an RFC 3339 timestamp with offset and whole seconds.".into(),
                    ));
                    None
                }
            }
        }
        _ => {
            out.push(zugriff(
                "erp.previous_webhook_secret_until",
                "Set the previous webhook key and its expiry together.".into(),
            ));
            None
        }
    };
    let erp_keys = match input.erp_webhook_secret {
        Some(current) => match mako_service::webhook::SigningKeys::new(current, previous) {
            Ok(keys) => Some(keys),
            Err(error) => {
                let field = match error {
                    mako_service::webhook::KeyError::Current => "erp.webhook_secret",
                    _ => "erp.previous_webhook_secret",
                };
                out.push(zugriff(field, error.to_string()));
                None
            }
        },
        None => {
            if input.edifact_outbox_webhook_url.is_some()
                || input.erp_webhook_url.is_some()
                || input.erp_previous_secret.is_some()
            {
                out.push(zugriff("erp.webhook_secret_file",
                    "There is no webhook signing secret. Set erp.webhook_secret_file to prevent unsigned ERP or EDIFACT deliveries.".into()));
            }
            None
        }
    };
    if let Some(inbound) = input.marktd_webhook_secret {
        let conflict = match &erp_keys {
            Some(keys) => keys.contains(inbound),
            None => mako_service::webhook::signing_key(inbound).map(|_| false),
        };
        match conflict {
            Ok(false) if !inbound.trim().is_empty() => {}
            Ok(true) => out.push(zugriff(
                "marktd.webhook_secret",
                "Use different keys for inbound marktd and outbound ERP deliveries.".into(),
            )),
            _ => out.push(zugriff(
                "marktd.webhook_secret",
                "Invalid marktd webhook signing key.".into(),
            )),
        }
    }

    if input.marktd_url.is_some() && input.marktd_webhook_secret.is_none() {
        out.push(zugriff(
            "marktd.webhook_secret_file",
            "Set marktd.webhook_secret_file to verify MaLo cache updates.".into(),
        ));
    }
    if input.marktd_url.is_some() && input.marktd_api_key.is_none_or(|k| k.trim().is_empty()) {
        // Credential failures disable the MSB's optional inbound checks and block ESA origination.
        out.push(zugriff(
            "marktd.api_key",
            "--marktd-url is set but no API key is configured. Set marktd.api_key_file in makod.toml \
             (preferred), marktd.api_key, or --marktd-api-key."
                .to_owned(),
        ));
    }

    match auth_keys {
        Some(auth_keys) if out.is_empty() => Ok(Preflight {
            erp_keys,
            as4,
            maloid_partners,
            verzeichnisdienst_url,
            verzeichnisdienst_signers,
            webdienste_signers,
            auth_keys,
            cedar_policies: input.cedar_policies.clone(),
            cedar_default_policy,
        }),
        _ => Err(out),
    }
}

/// Emit the non-fatal configuration warnings.
///
/// Separate from [`pruefe`] because these describe a *degraded* deployment
/// rather than an unstartable one — and because `--check` should report them
/// too, which is why they are not buried in the server-start branches.
pub fn warn_on_degraded_config(input: &PreflightInput<'_>, durable_store: bool) {
    if input.as4_inbound_enabled {
        if !durable_store {
            tracing::warn!(
                "AS4 inbox dedup storage is volatile (in-memory): duplicate detection \
                 is lost on restart. Set --data-dir / MAKOD_DATA_DIR to a persistent \
                 path to enable durable dedup (required for BDEW AS4 conformance)."
            );
        }
    } else {
        tracing::warn!(
            "AS4 inbound transport is NOT configured \
             (--as4-addr / MAKOD_AS4_ADDR unset). \
             BDEW EDIFACT messages cannot be received via the mandatory AS4 \
             transport. Set --as4-addr and [party.as4] key material for production."
        );
    }
    // Reachable only under `--allow-unauthenticated-webdienste-client`.
    if (input.webdienste_enabled
        || !input.maloid_partner.is_empty()
        || input.verzeichnisdienst_url.is_some())
        && !input.webdienste_signing_key
    {
        tracing::warn!(
            "--allow-unauthenticated-webdienste-client: no --webdienste-signing-key-pem, so \
             API-Webdienste requests leave UNSIGNED (Regelungen zum Übertragungsweg für \
             API-Webdienste 1.2, Kap. 3.3 requires a signature on every interaction). \
             Dev/test only."
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `Preflight` holds the AS4 clients and is deliberately not `Debug`, so
    /// `expect_err` is unavailable here.
    fn rejection(input: &PreflightInput<'_>) -> String {
        match preflight(input) {
            Ok(_) => panic!("configuration should have been rejected"),
            Err(e) => e.to_string(),
        }
    }

    /// The identity tables every fixture shares: one party, no AS4.
    struct Fixture {
        parties: Vec<crate::config::PartyConfig>,
        registry: crate::party_registry::MpIdRegistry,
        as4: crate::config::As4Config,
        policy: crate::config::MakodPolicy,
    }

    static FIXTURE: std::sync::LazyLock<Fixture> = std::sync::LazyLock::new(|| {
        let parties = vec![crate::config::PartyConfig {
            mp_id: "9900001000001".to_owned(),
            roles: vec!["NB".to_owned()],
            primary: true,
            agency: None,
            as4: None,
        }];
        Fixture {
            registry: crate::party_registry::MpIdRegistry::from_config(&parties)
                .expect("valid party"),
            parties,
            as4: crate::config::As4Config::default(),
            policy: crate::config::MakodPolicy::default(),
        }
    });

    fn base<'a>() -> PreflightInput<'a> {
        let f: &'static Fixture = &FIXTURE;
        PreflightInput {
            development_routes: &[],
            tenant: "stadtwerke-test",
            parties: &f.parties,
            registry: &f.registry,
            as4: &f.as4,
            policy: &f.policy,
            as4_inbound_enabled: false,
            http_enabled: true,
            webdienste_enabled: false,
            webdienste_allow_unauthenticated: false,
            webdienste_client_identity: false,
            allow_unauthenticated_webdienste_client: true,
            webdienste_signing_key: false,
            webdienste_signer_ca: None,
            allow_no_as4_signing: true,
            edifact_outbox_webhook_url: None,
            erp_webhook_secret: Some("outbound"),
            erp_previous_secret: None,
            erp_previous_until: None,
            marktd_webhook_secret: None,
            erp_webhook_url: None,
            netzzugang_endpoint_url: None,
            maloid_partner: &[],
            verzeichnisdienst_url: None,
            verzeichnisdienst_signing_cert: &[],
            verzeichnisdienst_trust_anchor: None,
            marktd_url: None,
            marktd_api_key: None,
            auth_keys: &[],
            cedar_policies: None,
            // The baseline, because these fixtures are about the other doors.
            // The authorization posture has its own tests below.
            cedar_permit_all: true,
            act_on_behalf: &[],
            oidc_issuer: None,
            oidc_audience: None,
        }
    }

    /// The AS4 address in the local party's certificates.
    const OWN_URL: &str = "https://makod.test.example/as4/inbox/9900001000001";
    /// The AS4 address in the partner's certificates, and its endpoint.
    const PARTNER_URL: &str = "https://partner.example/as4/inbox/9900001000002";

    /// AS4 key material on disk, issued by a test SM-PKI: one local party
    /// (`9900001000001`) and one partner (`9900001000002`), each certificate
    /// naming its AS4 address.
    struct As4Files {
        dir: tempfile::TempDir,
        ca: asx::testkit::pki::TestCa,
        party: asx::testkit::pki::TestParty,
        partner: asx::testkit::pki::TestParty,
    }

    impl As4Files {
        fn new() -> Self {
            let ca = asx::testkit::pki::TestCa::sm_pki();
            let party = ca.bdew_party_at("9900001000001", OWN_URL);
            let partner = ca.bdew_party_at("9900001000002", PARTNER_URL);
            let dir = tempfile::tempdir().expect("tempdir");
            let f = Self {
                dir,
                ca,
                party,
                partner,
            };
            let crl =
                f.ca.crl_signer("CCRL-S(Root)", asx::testkit::pki::KeyAlg::EcBrainpoolP256r1);
            f.write("root.pem", f.ca.cert_pem());
            f.write("ccrl-s.pem", crl.cert_pem());
            for (name, pair) in [
                ("sig", &f.party.signing),
                ("enc", &f.party.encryption),
                ("tls", &f.party.tls),
            ] {
                f.write(&format!("{name}.cert.pem"), &pair.cert_pem);
                f.write(&format!("{name}.key.pem"), &pair.key_pem);
            }
            f.write("partner.enc.pem", &f.partner.encryption.cert_pem);
            f.write("partner.sig.pem", &f.partner.signing.cert_pem);
            f
        }

        fn write(&self, name: &str, bytes: &[u8]) {
            std::fs::write(self.dir.path().join(name), bytes).expect("write");
        }

        fn path(&self, name: &str) -> std::path::PathBuf {
            self.dir.path().join(name)
        }

        fn party_as4(&self) -> crate::config::PartyAs4Config {
            crate::config::PartyAs4Config {
                signing_cert_pem_file: self.path("sig.cert.pem"),
                signing_key_pem_file: self.path("sig.key.pem"),
                encryption_cert_pem_file: self.path("enc.cert.pem"),
                encryption_key_pem_file: self.path("enc.key.pem"),
                tls_cert_pem_file: Some(self.path("tls.cert.pem")),
                tls_key_pem_file: Some(self.path("tls.key.pem")),
            }
        }

        fn as4(&self) -> crate::config::As4Config {
            crate::config::As4Config {
                addr: None,
                message_id_domain: Some("as4.test.example".to_owned()),
                trust_anchor_pem_file: Some(self.path("root.pem")),
                crl_signer_pem_file: Some(self.path("ccrl-s.pem")),
                partner: vec![crate::config::As4PartnerConfig {
                    mp_id: "9900001000002".to_owned(),
                    agency: None,
                    endpoint: Some(PARTNER_URL.to_owned()),
                    encryption_cert_pem_file: Some(self.path("partner.enc.pem")),
                    signing_cert_pem_files: vec![self.path("partner.sig.pem")],
                    quirks: None,
                    de0004_ausnahme: Vec::new(),
                }],
                allow_no_signing: false,
                lenient_receipts: None,
                zertifikat_warnfenster_tage: None,
            }
        }

        fn parties(&self) -> Vec<crate::config::PartyConfig> {
            vec![crate::config::PartyConfig {
                mp_id: "9900001000001".to_owned(),
                roles: vec!["NB".to_owned()],
                primary: true,
                agency: None,
                as4: Some(self.party_as4()),
            }]
        }
    }

    /// Run the preflight over `as4` and `parties`, with AS4 inbound on.
    fn as4_preflight(
        as4: &crate::config::As4Config,
        parties: &[crate::config::PartyConfig],
    ) -> anyhow::Result<Preflight> {
        let keys = vec!["erp=token".to_owned()];
        let registry =
            crate::party_registry::MpIdRegistry::from_config(parties).expect("valid parties");
        preflight(&PreflightInput {
            auth_keys: &keys,
            parties,
            registry: &registry,
            as4,
            as4_inbound_enabled: true,
            allow_no_as4_signing: false,
            ..base()
        })
    }

    fn as4_rejection(
        as4: &crate::config::As4Config,
        parties: &[crate::config::PartyConfig],
    ) -> String {
        match as4_preflight(as4, parties) {
            Ok(_) => panic!("configuration should have been rejected"),
            Err(e) => format!("{e:#}"),
        }
    }

    /// A complete AS4 configuration builds one client per party and serves
    /// as the outbound delivery path.
    #[test]
    fn a_complete_as4_configuration_builds_its_clients() {
        let f = As4Files::new();
        let checked = as4_preflight(&f.as4(), &f.parties()).expect("startable");
        let clients = checked.as4.expect("AS4 configured");
        assert!(clients.client("9900001000001").is_some());
        assert!(clients.partners().deliverable("9900001000002").is_some());
        assert_eq!(clients.message_id("3f2c0d0e"), "3f2c0d0e@as4.test.example");
    }

    /// `--as4-addr` with no local identity to serve is refused.
    #[test]
    fn an_as4_listener_without_party_keys_is_rejected() {
        let err = as4_rejection(&crate::config::As4Config::default(), &FIXTURE.parties);
        assert!(err.contains("[party.as4]"), "{err}");
    }

    /// Every party needs its own key pairs once one has them.
    #[test]
    fn a_party_without_its_keys_beside_one_with_them_is_rejected() {
        let f = As4Files::new();
        let mut parties = f.parties();
        parties.push(crate::config::PartyConfig {
            mp_id: "9900001000003".to_owned(),
            roles: vec!["LF".to_owned()],
            primary: false,
            agency: None,
            as4: None,
        });
        let err = as4_rejection(&f.as4(), &parties);
        assert!(
            err.contains("9900001000003") && err.contains("[party.as4]"),
            "{err}"
        );
    }

    /// The trust anchor, the CRL signer and the message-id domain are
    /// required; each refusal names its key.
    #[test]
    fn the_trust_settings_are_required() {
        let f = As4Files::new();
        for (key, as4) in [
            (
                "as4.trust_anchor_pem_file",
                crate::config::As4Config {
                    trust_anchor_pem_file: None,
                    ..f.as4()
                },
            ),
            (
                "as4.crl_signer_pem_file",
                crate::config::As4Config {
                    crl_signer_pem_file: None,
                    ..f.as4()
                },
            ),
            (
                "as4.message_id_domain",
                crate::config::As4Config {
                    message_id_domain: None,
                    ..f.as4()
                },
            ),
        ] {
            let err = as4_rejection(&as4, &f.parties());
            assert!(err.contains(key), "expected {key} in: {err}");
        }
    }

    /// The trust anchor is the SM-PKI root only: a signing certificate under
    /// another CA does not build, and the asx refusal reaches the operator.
    #[test]
    fn a_signer_outside_the_trust_anchor_is_rejected() {
        let f = As4Files::new();
        let other = asx::testkit::pki::TestCa::sm_pki();
        f.write("root.pem", other.cert_pem());
        let err = as4_rejection(&f.as4(), &f.parties());
        assert!(err.contains("does not build"), "{err}");
        assert!(err.contains("trust anchor"), "{err}");
    }

    /// A TLS key pair that is the signing key pair is refused (BDEW
    /// AS4-Profil 1.2 Kap. 2.3.4.4).
    #[test]
    fn a_tls_key_pair_equal_to_the_signing_key_pair_is_rejected() {
        let f = As4Files::new();
        let mut parties = f.parties();
        let keys = parties[0].as4.as_mut().expect("as4");
        keys.tls_cert_pem_file = Some(f.path("sig.cert.pem"));
        keys.tls_key_pem_file = Some(f.path("sig.key.pem"));
        let err = as4_rejection(&f.as4(), &parties);
        assert!(err.contains("does not build"), "{err}");
        assert!(err.contains("Kap. 2.3.4.4"), "{err}");
    }

    /// A partner endpoint without an encryption certificate could deliver
    /// nothing (Kap. 2.2.6.2.2), and a plaintext endpoint is refused.
    #[test]
    fn an_undeliverable_partner_is_rejected() {
        let f = As4Files::new();
        let mut as4 = f.as4();
        as4.partner[0].encryption_cert_pem_file = None;
        let err = as4_rejection(&as4, &f.parties());
        assert!(err.contains("no encryption certificate"), "{err}");

        let mut as4 = f.as4();
        as4.partner[0].endpoint = Some("http://partner.example/as4/inbox/9900001000002".to_owned());
        let err = as4_rejection(&as4, &f.parties());
        assert!(err.contains("is not https"), "{err}");
    }

    /// Without a TLS key pair no AS4 connection can be opened: the boot is
    /// refused naming BDEW AS4-Profil 1.2 Kap. 2.2.6.1 and the Zertifikatstripel
    /// of Regelungen zum Übertragungsweg für AS4 2.6, Kap. 1.3.
    #[test]
    fn a_party_without_its_tls_key_pair_is_rejected() {
        let f = As4Files::new();
        for (cert, key) in [(true, false), (false, true), (false, false)] {
            let mut parties = f.parties();
            let keys = parties[0].as4.as_mut().expect("as4");
            if !cert {
                keys.tls_cert_pem_file = None;
            }
            if !key {
                keys.tls_key_pem_file = None;
            }
            let err = as4_rejection(&f.as4(), &parties);
            assert!(
                err.contains("Kap. 2.2.6.1") && err.contains("Kap. 1.3"),
                "{err}"
            );
        }
    }

    /// Regelungen zum Übertragungsweg für AS4 2.6, as `build()` holds it: a
    /// partner endpoint other than its certificate's address (Kap. 2, S. 4),
    /// a partner address on an IP address (Kap. 3, S. 5), a partner encryption
    /// certificate and an own certificate of another MP-ID (Kap. 5.2, S. 6) —
    /// each stops the boot, the refusal naming the chapter.
    #[test]
    fn the_as4_2_6_certificate_and_endpoint_rules_stop_the_boot() {
        let f = As4Files::new();
        let mut as4 = f.as4();
        as4.partner[0].endpoint = Some("https://other.example/as4/inbox".to_owned());
        let err = as4_rejection(&as4, &f.parties());
        assert!(err.contains("Kap. 2"), "{err}");

        let at_ip =
            f.ca.bdew_party_at("9900001000002", "https://203.0.113.7/as4/inbox");
        f.write("partner.ip.enc.pem", &at_ip.encryption.cert_pem);
        let mut as4 = f.as4();
        as4.partner[0].endpoint = None;
        as4.partner[0].encryption_cert_pem_file = Some(f.path("partner.ip.enc.pem"));
        as4.partner[0].signing_cert_pem_files = Vec::new();
        let err = as4_rejection(&as4, &f.parties());
        assert!(err.contains("Kap. 3"), "{err}");

        let mut as4 = f.as4();
        as4.partner[0].endpoint = None;
        as4.partner[0].encryption_cert_pem_file = Some(f.path("enc.cert.pem"));
        let err = as4_rejection(&as4, &f.parties());
        assert!(err.contains("Kap. 5.2"), "{err}");

        f.write("partner.enc.key.pem", &f.partner.encryption.key_pem);
        let mut parties = f.parties();
        let keys = parties[0].as4.as_mut().expect("as4");
        keys.encryption_cert_pem_file = f.path("partner.enc.pem");
        keys.encryption_key_pem_file = f.path("partner.enc.key.pem");
        let err = as4_rejection(&f.as4(), &parties);
        assert!(err.contains("Kap. 5.2"), "{err}");
    }

    /// Kap. 2: a partner without `endpoint` is reached at its encryption
    /// certificate's address.
    #[test]
    fn a_partner_without_an_endpoint_is_deliverable_at_its_certificates_address() {
        let f = As4Files::new();
        let mut as4 = f.as4();
        as4.partner[0].endpoint = None;
        let checked = as4_preflight(&as4, &f.parties()).expect("startable");
        let clients = checked.as4.expect("AS4 configured");
        assert!(clients.partners().deliverable("9900001000002").is_some());
    }

    /// The removed lenient-receipts switch is refused, naming the rule.
    #[test]
    fn the_removed_lenient_receipts_key_is_refused() {
        let f = As4Files::new();
        let as4: crate::config::As4Config = toml::from_str("lenient_receipts = true").unwrap();
        let as4 = crate::config::As4Config {
            lenient_receipts: as4.lenient_receipts,
            ..f.as4()
        };
        let err = as4_rejection(&as4, &f.parties());
        assert!(err.contains("Kap. 7.3"), "{err}");
    }

    /// Regelungen zum Übertragungsweg für AS4 2.6, Kap. 7.3 (S. 8): a
    /// transmission without an NRR has failed, so the removed per-partner
    /// receipt relaxation stops the boot, naming the partner and the rule.
    #[test]
    fn a_configured_quirks_key_is_refused() {
        let f = As4Files::new();
        let partner: crate::config::As4PartnerConfig = toml::from_str(
            "mp_id = \"9900001000002\"\nquirks = [\"receipt-without-non-repudiation\"]",
        )
        .unwrap();
        let mut as4 = f.as4();
        as4.partner[0].quirks = partner.quirks;
        let err = as4_rejection(&as4, &f.parties());
        assert!(
            err.contains("[[as4.partner]] 9900001000002 quirks"),
            "{err}"
        );
        assert!(err.contains("Kap. 7.3 (S. 8)"), "{err}");
        as4.partner[0].quirks = None;
        as4_preflight(&as4, &f.parties()).expect("without the key the partner builds");
    }

    /// A DE 0004 escape names another market participant's MP-ID — never a
    /// malformed one, the partner itself or one of this deployment's own.
    #[test]
    fn a_de0004_ausnahme_names_another_mp_id() {
        let f = As4Files::new();
        let mut as4 = f.as4();
        as4.partner[0].de0004_ausnahme = vec!["9900001000005".to_owned()];
        as4_preflight(&as4, &f.parties()).expect("a represented MP-ID is a valid setting");
        for falsch in ["99000010", "9900001000002", "9900001000001"] {
            as4.partner[0].de0004_ausnahme = vec![falsch.to_owned()];
            let err = as4_rejection(&as4, &f.parties());
            assert!(err.contains("de0004_ausnahme"), "{falsch}: {err}");
        }
    }

    #[test]
    fn a_minimal_http_deployment_passes() {
        let keys = vec!["erp=token".to_owned()];
        let input = PreflightInput {
            auth_keys: &keys,
            ..base()
        };
        preflight(&input).expect("minimal config is startable");
    }

    /// Calling an API-Webdienst without an mTLS identity is refused here, not
    /// by the counterparty.
    ///
    /// The EDI-Energy API-Webdienste authenticate callers by mutual TLS with an
    /// EMT.API certificate. Without one the handshake still completes locally —
    /// a client simply presents nothing — so the failure surfaces as a remote
    /// `4xx` on a Frist that reads like the other side's outage.
    #[test]
    fn an_api_webdienst_without_a_client_identity_is_rejected() {
        let keys = vec!["erp=token".to_owned()];
        let input = PreflightInput {
            auth_keys: &keys,
            verzeichnisdienst_url: Some("https://vz.example/api"),
            webdienste_client_identity: false,
            allow_unauthenticated_webdienste_client: false,
            ..base()
        };
        let err = rejection(&input);
        assert!(err.contains("mTLS client identity"), "{err}");
        assert!(
            err.contains("--webdienste-client-cert-pem"),
            "the refusal must name what to configure: {err}"
        );
    }

    /// A configured identity passes, and so does the declared dev escape.
    #[test]
    fn a_client_identity_or_the_declared_escape_passes() {
        let keys = vec!["erp=token".to_owned()];
        let with_identity = PreflightInput {
            auth_keys: &keys,
            verzeichnisdienst_url: Some("https://vz.example/api"),
            webdienste_client_identity: true,
            allow_unauthenticated_webdienste_client: false,
            webdienste_signing_key: true,
            ..base()
        };
        preflight(&with_identity).expect("a configured identity is startable");

        let declared = PreflightInput {
            auth_keys: &keys,
            verzeichnisdienst_url: Some("https://vz.example/api"),
            webdienste_client_identity: false,
            allow_unauthenticated_webdienste_client: true,
            ..base()
        };
        preflight(&declared).expect("the declared dev escape is startable");
    }

    /// Every API-Webdienste request is signed (Regelungen zum Übertragungsweg
    /// für API-Webdienste 1.2, Kap. 3.3, MUST). A daemon that would send one
    /// with no signing key is refused here rather than sending it unsigned.
    #[test]
    fn an_api_webdienst_without_a_signing_key_is_rejected() {
        let keys = vec!["erp=token".to_owned()];
        let partners = vec!["9900001000001=https://nb.example/maloId".to_owned()];
        for input in [
            PreflightInput {
                auth_keys: &keys,
                webdienste_enabled: true,
                webdienste_client_identity: true,
                allow_unauthenticated_webdienste_client: false,
                webdienste_signing_key: false,
                ..base()
            },
            PreflightInput {
                auth_keys: &keys,
                maloid_partner: &partners,
                webdienste_client_identity: true,
                allow_unauthenticated_webdienste_client: false,
                webdienste_signing_key: false,
                ..base()
            },
        ] {
            let err = rejection(&input);
            assert!(err.contains("signing key"), "{err}");
            assert!(err.contains("--webdienste-signing-key-pem"), "{err}");
        }

        let signed = PreflightInput {
            auth_keys: &keys,
            maloid_partner: &partners,
            webdienste_client_identity: true,
            allow_unauthenticated_webdienste_client: false,
            webdienste_signing_key: true,
            ..base()
        };
        preflight(&signed).expect("a configured signing key is startable");
    }

    /// The API-Webdienste port is served only with the CAs its callers'
    /// signatures are checked against.
    #[test]
    fn an_api_webdienste_port_without_its_signer_cas_is_rejected() {
        let pki = EmtApiPki::new();
        let keys = vec!["erp=token".to_owned()];
        let input = |ca| PreflightInput {
            auth_keys: &keys,
            webdienste_enabled: true,
            webdienste_signer_ca: ca,
            ..base()
        };
        let err = rejection(&input(None));
        assert!(err.contains("webdienste.signer_ca_pem_file"), "{err}");
        let err = rejection(&input(Some(std::path::Path::new("/nonexistent/ca.pem"))));
        assert!(err.contains("/nonexistent/ca.pem"), "{err}");
        let checked = preflight(&input(Some(&pki.anchor))).expect("the root is startable");
        assert!(checked.webdienste_signers.is_some());
    }

    #[test]
    fn an_unparseable_cedar_policy_is_rejected() {
        let keys = vec!["erp=token".to_owned()];
        let input = PreflightInput {
            auth_keys: &keys,
            cedar_policies: Some("this is not a cedar policy".to_owned()),
            ..base()
        };
        let err = rejection(&input);
        assert!(err.contains("Cedar policy set is invalid"), "{err}");
    }

    #[test]
    fn an_issuer_without_an_audience_is_rejected() {
        let input = PreflightInput {
            oidc_issuer: Some("https://idp.example/realm"),
            ..base()
        };
        let err = rejection(&input);
        assert!(err.contains("--oidc-audience"), "{err}");
    }

    #[test]
    fn a_plaintext_oidc_issuer_is_rejected() {
        let input = PreflightInput {
            oidc_issuer: Some("http://idp.example/realm"),
            oidc_audience: Some("api://makod"),
            ..base()
        };
        let err = rejection(&input);
        assert!(err.contains("must use HTTPS"), "{err}");
    }

    #[test]
    fn no_ingest_transport_is_rejected() {
        let input = PreflightInput {
            http_enabled: false,
            ..base()
        };
        let err = rejection(&input);
        assert!(err.contains("No ingest transport"), "{err}");
    }

    #[test]
    fn an_authenticated_port_without_credentials_is_rejected() {
        let err = rejection(&base());
        assert!(err.contains("--auth-key"), "{err}");
    }

    /// Without signing material *and* without the webhook fallback, outbound
    /// EDIFACT never leaves the process — a silent regulatory failure that must
    /// be opted into explicitly.
    #[test]
    fn no_outbound_delivery_path_is_rejected() {
        let keys = vec!["erp=token".to_owned()];
        let input = PreflightInput {
            auth_keys: &keys,
            allow_no_as4_signing: false,
            ..base()
        };
        let err = rejection(&input);
        assert!(err.contains("Outbound EDIFACT delivery"), "{err}");
    }

    /// A configured registry client needs credentials for its lookups.
    #[test]
    fn marktd_without_an_api_key_is_rejected() {
        let keys = vec!["erp=token".to_owned()];
        let input = PreflightInput {
            auth_keys: &keys,
            marktd_url: Some("http://marktd:8180"),
            ..base()
        };
        let err = rejection(&input);
        assert!(err.contains("no API key is configured"), "{err}");
    }

    /// The webhook sender is the AS4 substitute, and it carries the same
    /// payload AS4 would. AS4 authenticates both ends; an unsigned webhook
    /// authenticates neither.
    /// Authorization is default-deny, and deny with no grants authorises
    /// nothing — every route answers 403 and the deployment reads as broken.
    #[test]
    fn default_deny_without_a_policy_set_is_rejected() {
        let keys = vec!["erp=token".to_owned()];
        let input = PreflightInput {
            auth_keys: &keys,
            cedar_permit_all: false,
            cedar_policies: None,
            ..base()
        };
        let err = rejection(&input);
        assert!(err.contains("default-deny"), "{err}");
        assert!(
            err.contains("--cedar-policy-dir"),
            "the refusal must name what to configure: {err}"
        );
    }

    /// Grants beside the permit-all baseline restrict nobody, so the pair is
    /// refused; a `forbid`, which does narrow it, is not.
    #[test]
    fn grants_beside_the_permit_all_baseline_are_a_blocking_finding() {
        let keys = vec!["erp=token".to_owned()];
        let input = |policies: &str| PreflightInput {
            auth_keys: &keys,
            cedar_permit_all: true,
            cedar_policies: Some(policies.to_owned()),
            ..base()
        };
        let err = rejection(&input(include_str!("../cedar/conservative.cedar")));
        assert!(err.contains("authz.permit_all"), "{err}");
        preflight(&input(
            "forbid(principal, action == MaKo::Action::\"IngestEdifact\", resource);",
        ))
        .expect("a forbid narrows the baseline");

        // The grants `act_on_behalf` writes are not the operator's.
        let relays = ["erp".to_owned()];
        let relayed = |operator: Option<String>| PreflightInput {
            auth_keys: &keys,
            cedar_permit_all: true,
            cedar_policies: crate::cedar_authz::with_act_on_behalf(operator, &relays),
            act_on_behalf: &relays,
            ..base()
        };
        preflight(&relayed(None)).expect("act_on_behalf beside the baseline");
        let err = rejection(&relayed(Some(
            include_str!("../cedar/conservative.cedar").to_owned(),
        )));
        assert!(err.contains("authz.permit_all"), "{err}");
    }

    /// ActOnBehalf granted by a policy whose principal is unconstrained —
    /// every caller, every OIDC subject — is a blocking finding; the grant
    /// to one named service is not.
    #[test]
    fn act_on_behalf_granted_to_every_principal_is_a_blocking_finding() {
        let keys = vec!["processd=token".to_owned()];
        let broad = PreflightInput {
            auth_keys: &keys,
            cedar_permit_all: false,
            cedar_policies: Some(
                "permit(principal, action == MaKo::Action::\"ActOnBehalf\", resource);".to_owned(),
            ),
            ..base()
        };
        let err = rejection(&broad);
        assert!(err.contains("ActOnBehalf"), "{err}");
        let named = PreflightInput {
            auth_keys: &keys,
            cedar_permit_all: false,
            cedar_policies: crate::cedar_authz::with_act_on_behalf(
                Some(
                    "permit(principal, action == MaKo::Action::\"IngestEdifact\", resource);"
                        .to_owned(),
                ),
                &["processd".to_owned()],
            ),
            act_on_behalf: &["processd".to_owned()],
            ..base()
        };
        preflight(&named).expect("one named service may hold it");
    }

    /// `[authz] act_on_behalf` names a principal that is no service key — an
    /// OIDC subject, a typo — and the boot refuses.
    #[test]
    fn act_on_behalf_for_a_principal_without_a_service_key_is_refused() {
        let keys = vec!["processd=token".to_owned()];
        let input = PreflightInput {
            auth_keys: &keys,
            act_on_behalf: &["erika.mustermann".to_owned()],
            ..base()
        };
        let err = rejection(&input);
        assert!(err.contains("not a service key"), "{err}");
        assert!(err.contains("erika.mustermann"), "{err}");
    }

    #[test]
    fn default_deny_with_a_policy_set_passes() {
        let keys = vec!["erp=token".to_owned()];
        let input = PreflightInput {
            auth_keys: &keys,
            cedar_permit_all: false,
            cedar_policies: Some(
                "permit(principal, action == MaKo::Action::\"IngestEdifact\", resource);"
                    .to_owned(),
            ),
            ..base()
        };
        preflight(&input).expect("a least-privilege deployment is startable");
    }

    #[test]
    fn an_edifact_webhook_without_a_signing_secret_is_rejected() {
        let keys = vec!["erp=token".to_owned()];
        let input = PreflightInput {
            auth_keys: &keys,
            edifact_outbox_webhook_url: Some("https://erp.example/edifact"),
            erp_webhook_secret: None,
            ..base()
        };
        let err = rejection(&input);
        assert!(err.contains("no webhook signing secret"), "{err}");
        assert!(
            err.contains("unsigned"),
            "the refusal must say what goes out unprotected: {err}"
        );
    }

    #[test]
    fn an_edifact_webhook_with_a_signing_secret_passes() {
        let keys = vec!["erp=token".to_owned()];
        let input = PreflightInput {
            auth_keys: &keys,
            edifact_outbox_webhook_url: Some("https://erp.example/edifact"),
            erp_webhook_secret: Some("outbound"),
            ..base()
        };
        preflight(&input).expect("a signed EDIFACT webhook is startable");
    }

    #[test]
    fn marktd_requires_a_verification_key_in_addition_to_its_api_key() {
        let keys = vec!["erp=token".to_owned()];
        let input = PreflightInput {
            auth_keys: &keys,
            marktd_url: Some("http://marktd:8180"),
            marktd_api_key: Some("s3cret"),
            ..base()
        };
        assert!(rejection(&input).contains("marktd.webhook_secret_file"));
        preflight(&PreflightInput {
            marktd_webhook_secret: Some("inbound"),
            ..input
        })
        .expect("a credentialed marktd client is startable");
    }

    /// Delivery destinations are parsed at startup, not at first delivery: a
    /// typo must not surface as a delivery failure on a regulated message.
    #[test]
    fn a_malformed_outbound_callback_url_is_rejected() {
        let keys = vec!["erp=token".to_owned()];
        for (label, mut input) in [
            (
                "--edifact-outbox-webhook-url",
                PreflightInput {
                    edifact_outbox_webhook_url: Some("not a url"),
                    erp_webhook_secret: Some("outbound"),
                    ..base()
                },
            ),
            (
                "--erp-webhook-url",
                PreflightInput {
                    erp_webhook_url: Some("not a url"),
                    ..base()
                },
            ),
        ] {
            input.auth_keys = &keys;
            let err = rejection(&input);
            assert!(err.contains(label), "expected {label} in: {err}");
        }
    }

    /// A non-HTTP scheme parses as a URL but can never be POSTed to.
    #[test]
    fn a_non_http_callback_scheme_is_rejected() {
        let keys = vec!["erp=token".to_owned()];
        let input = PreflightInput {
            auth_keys: &keys,
            erp_webhook_url: Some("file:///etc/passwd"),
            ..base()
        };
        let err = rejection(&input);
        assert!(err.contains("expected an http(s) URL"), "{err}");
    }

    #[test]
    fn well_formed_callback_urls_pass() {
        let keys = vec!["erp=token".to_owned()];
        let input = PreflightInput {
            auth_keys: &keys,
            edifact_outbox_webhook_url: Some("http://webhook:8000/edifact"),
            erp_webhook_url: Some("https://erp.example.com/mako/events"),
            ..base()
        };
        preflight(&input).expect("well-formed callback URLs are startable");
    }

    /// No § 20b EnWG platform interface is published, so a configured
    /// endpoint would receive mako's internal request JSON: refused at
    /// startup, while the webhook alone starts.
    #[test]
    fn a_netzzugang_endpoint_is_refused() {
        let keys = vec!["erp=token".to_owned()];
        let input = PreflightInput {
            auth_keys: &keys,
            netzzugang_endpoint_url: Some("https://nzp.example.com/api"),
            ..base()
        };
        let err = rejection(&input);
        assert!(err.contains("§ 20b"), "{err}");
        preflight(&PreflightInput {
            auth_keys: &keys,
            erp_webhook_url: Some("https://erp.example.com/mako/events"),
            ..base()
        })
        .expect("the webhook fallback alone is startable");
    }

    #[test]
    fn a_malformed_maloid_partner_url_is_rejected() {
        let keys = vec!["erp=token".to_owned()];
        let partners = vec!["9900001000002=not a url".to_owned()];
        let input = PreflightInput {
            auth_keys: &keys,
            maloid_partner: &partners,
            ..base()
        };
        let err = rejection(&input);
        assert!(err.contains("--maloid-partner"), "{err}");
    }

    /// A partner's EMT.API signature certificate loads into the key its
    /// Verzeichnisdienst records are verified against; a second one for the
    /// same MP-ID (a rollover) is kept beside it.
    #[test]
    fn verzeichnisdienst_signing_certs_load_per_partner() {
        let pki = EmtApiPki::new();
        let keys = vec!["erp=token".to_owned()];
        let certs = vec![
            format!("9900001000002={}", pki.leaf("9900001000002").display()),
            format!("9900001000002={}", pki.leaf("9900001000002").display()),
        ];
        let input = PreflightInput {
            auth_keys: &keys,
            verzeichnisdienst_signing_cert: &certs,
            verzeichnisdienst_trust_anchor: Some(&pki.anchor),
            ..base()
        };
        let checked = preflight(&input).expect("a certificate under the anchor is startable");
        assert_eq!(
            checked
                .verzeichnisdienst_signers
                .get("9900001000002")
                .map(Vec::len),
            Some(2)
        );
    }

    /// A test SM-PKI: a Brainpool root and Sub-CA issuing P-256 EMT.API
    /// signature certificates with the MP-ID as OU, each written with its
    /// Sub-CA.
    struct EmtApiPki {
        dir: tempfile::TempDir,
        sub: asx::testkit::pki::TestCa,
        anchor: std::path::PathBuf,
        _root: asx::testkit::pki::TestCa,
    }

    impl EmtApiPki {
        fn new() -> Self {
            use asx::testkit::pki::{KeyAlg, TestCa};
            let dir = tempfile::tempdir().expect("tempdir");
            let root = TestCa::new("SM-Root", KeyAlg::EcBrainpoolP256r1);
            let sub = root.sub_ca("SM-Sub", KeyAlg::EcBrainpoolP256r1);
            let anchor = dir.path().join("root.pem");
            std::fs::write(&anchor, root.cert_pem()).expect("write");
            Self {
                dir,
                sub,
                anchor,
                _root: root,
            }
        }

        fn leaf(&self, mp_id: &str) -> std::path::PathBuf {
            use asx::testkit::pki::{KeyAlg, Nid};
            self.leaf_of(
                &self.sub,
                mp_id,
                || KeyAlg::EcP256,
                Nid::ORGANIZATIONALUNITNAME,
            )
        }

        fn leaf_of(
            &self,
            ca: &asx::testkit::pki::TestCa,
            mp_id: &str,
            alg: impl Fn() -> asx::testkit::pki::KeyAlg,
            ou: asx::testkit::pki::Nid,
        ) -> std::path::PathBuf {
            use asx::testkit::pki::Nid;
            let leaf = ca.issue_named(&[(Nid::COMMONNAME, "EMT.API sig"), (ou, mp_id)], alg());
            let path = self
                .dir
                .path()
                .join(format!("{mp_id}-{}.pem", uuid::Uuid::new_v4()));
            let mut pem = leaf.cert_pem.clone();
            pem.extend_from_slice(ca.cert_pem());
            std::fs::write(&path, pem).expect("write");
            path
        }
    }

    /// A pinned EMT.API certificate is used only once it chains to the
    /// configured SM-PKI root and names its MP-ID: without a root every pin is
    /// refused, and one under another root or for another MP-ID is refused.
    #[test]
    fn a_pinned_emt_api_certificate_must_chain_to_the_sm_pki_root() {
        use asx::testkit::pki::{KeyAlg, Nid, TestCa};
        let pki = EmtApiPki::new();
        let keys = vec!["erp=token".to_owned()];
        let input = |certs: &[String], anchor: Option<&std::path::Path>| {
            rejection(&PreflightInput {
                auth_keys: &keys,
                verzeichnisdienst_signing_cert: certs,
                verzeichnisdienst_trust_anchor: anchor,
                ..base()
            })
        };
        let own = vec![format!(
            "9900001000002={}",
            pki.leaf("9900001000002").display()
        )];
        let err = input(&own, None);
        assert!(err.contains("--verzeichnisdienst-trust-anchor"), "{err}");

        let fremd = TestCa::new("Other-Root", KeyAlg::EcBrainpoolP256r1);
        let fremd_sub = fremd.sub_ca("Other-Sub", KeyAlg::EcBrainpoolP256r1);
        let outside = vec![format!(
            "9900001000002={}",
            pki.leaf_of(
                &fremd_sub,
                "9900001000002",
                || KeyAlg::EcP256,
                Nid::ORGANIZATIONALUNITNAME
            )
            .display()
        )];
        let err = input(&outside, Some(&pki.anchor));
        assert!(err.contains("neither in the file nor"), "{err}");

        let other_mp = vec![format!(
            "9900001000003={}",
            pki.leaf("9900001000002").display()
        )];
        let err = input(&other_mp, Some(&pki.anchor));
        assert!(err.contains("OU=9900001000003"), "{err}");
    }

    /// A certificate that does not load blocks the boot: that partner's
    /// records would otherwise be refused at runtime with nothing at startup
    /// saying why.
    #[test]
    fn an_unloadable_verzeichnisdienst_signing_cert_is_rejected() {
        let keys = vec!["erp=token".to_owned()];
        for pair in ["9900001000002=/nonexistent/partner.pem", "no-separator"] {
            let certs = vec![pair.to_owned()];
            let input = PreflightInput {
                auth_keys: &keys,
                verzeichnisdienst_signing_cert: &certs,
                ..base()
            };
            let err = rejection(&input);
            assert!(err.contains("--verzeichnisdienst-signing-cert"), "{err}");
        }
    }
}
