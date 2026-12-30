//! Where a webhook endpoint registered through the API may point.
//!
//! The delivery worker POSTs from inside the deployment's network, so an
//! endpoint URL a caller supplies must not reach infrastructure the operator
//! never named: a loopback, private, link-local or unique-local address. It is
//! checked twice — on registration, against the URL as written, and on each
//! delivery, against the address the name **resolves to** at that moment
//! ([`GuardedResolver`]): a name that resolved to a public address when it was
//! registered and to `10.0.0.5` now (DNS rebinding) is refused before a
//! connection is opened. Redirects are failures — the client follows none.
//!
//! The endpoint the service's own config names (`default`) is not checked: the
//! operator named it, and an in-cluster ERP adapter is a private address by
//! design.

use std::net::{IpAddr, SocketAddr};

/// Why a URL is not an acceptable endpoint; rendered as `endpoint_url_not_allowed`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct NotAllowed(pub String);

/// Check an endpoint URL as written: `https` (or `http` where `allow_loopback`
/// admits a developer's local receiver), and a host that is not a literal
/// loopback, private, link-local or otherwise non-routable address.
///
/// # Errors
///
/// [`NotAllowed`] naming the reason.
pub fn check_url(raw: &str, allow_loopback: bool) -> Result<reqwest::Url, NotAllowed> {
    let url = reqwest::Url::parse(raw).map_err(|e| NotAllowed(format!("not a valid URL: {e}")))?;
    match url.scheme() {
        "https" => {}
        "http" if allow_loopback => {}
        other => {
            return Err(NotAllowed(format!(
                "scheme {other:?} is not accepted: an endpoint is https"
            )));
        }
    }
    let Some(host) = url.host_str() else {
        return Err(NotAllowed("the URL has no host".to_owned()));
    };
    let bare = host.trim_end_matches('.');
    if bare.eq_ignore_ascii_case("localhost") || bare.to_ascii_lowercase().ends_with(".localhost") {
        return if allow_loopback {
            Ok(url)
        } else {
            Err(NotAllowed(
                "a loopback host is not an acceptable endpoint".to_owned(),
            ))
        };
    }
    // An IPv6 literal arrives bracketed (`[::1]`); a registered name never
    // parses as an address and is checked on the address it resolves to.
    let literal = bare.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = literal.parse::<IpAddr>()
        && !allowed(ip, allow_loopback)
    {
        return Err(NotAllowed(format!(
            "{ip} is a loopback, link-local, private or otherwise non-routable address"
        )));
    }
    Ok(url)
}

/// Whether a delivery may connect to `ip`.
#[must_use]
pub fn allowed(ip: IpAddr, allow_loopback: bool) -> bool {
    (allow_loopback && ip.is_loopback()) || is_globally_routable(ip)
}

/// IPv4 blocks no delivery may reach: the IANA IPv4 Special-Purpose Address
/// Registry's not globally reachable entries, the deprecated 6to4 relay
/// anycast and multicast.
const REFUSED_V4: &[([u8; 4], u32)] = &[
    ([0, 0, 0, 0], 8),
    ([10, 0, 0, 0], 8),
    ([100, 64, 0, 0], 10),
    ([127, 0, 0, 0], 8),
    ([169, 254, 0, 0], 16),
    ([172, 16, 0, 0], 12),
    ([192, 0, 0, 0], 24),
    ([192, 0, 2, 0], 24),
    ([192, 88, 99, 0], 24),
    ([192, 168, 0, 0], 16),
    ([198, 18, 0, 0], 15),
    ([198, 51, 100, 0], 24),
    ([203, 0, 113, 0], 24),
    // 224.0.0.0/4 multicast and 240.0.0.0/4 reserved, broadcast included.
    ([224, 0, 0, 0], 3),
];

/// Blocks inside global unicast (`2000::/3`) that are not ordinary hosts: the
/// IETF protocol assignments with Teredo, documentation, and 6to4, which
/// carries an IPv4 address of the caller's choosing.
const REFUSED_V6: &[([u16; 2], u32)] = &[
    ([0x2001, 0], 23),
    ([0x2001, 0x0db8], 32),
    ([0x2002, 0], 16),
    ([0x3fff, 0], 20),
];

/// Anything not plainly a public unicast address is refused. IPv6 is admitted
/// from `2000::/3` alone, so a unique-local, link-local, site-local or
/// IPv4-compatible address needs no entry of its own; an IPv4-mapped address
/// and one behind the NAT64 prefix `64:ff9b::/96` are judged by the IPv4
/// address they carry.
fn is_globally_routable(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let bits = u32::from(v4);
            !REFUSED_V4
                .iter()
                .any(|(net, len)| (bits ^ u32::from_be_bytes(*net)) >> (32 - len) == 0)
        }
        IpAddr::V6(v6) => {
            let s = v6.segments();
            let nat64 = s[..6] == [0x64, 0xff9b, 0, 0, 0, 0];
            if nat64 || v6.to_ipv4_mapped().is_some() {
                let v4 = std::net::Ipv4Addr::from(u32::from(s[6]) << 16 | u32::from(s[7]));
                return is_globally_routable(IpAddr::V4(v4));
            }
            let head = (u32::from(s[0]) << 16) | u32::from(s[1]);
            head >> 29 == 0b001
                && !REFUSED_V6.iter().any(|(net, len)| {
                    let net = (u32::from(net[0]) << 16) | u32::from(net[1]);
                    (head ^ net) >> (32 - len) == 0
                })
        }
    }
}

/// The addresses `host` resolves to, or a refusal when none may be reached.
///
/// Every resolved address must be allowed: a name answering with one public
/// and one private address is refused rather than trimmed, because which of
/// the two a connection would use is not this check's choice.
///
/// # Errors
///
/// The lookup's error, or [`NotAllowed`] naming the refused address.
pub async fn resolve_allowed(
    host: &str,
    port: u16,
    allow_loopback: bool,
) -> Result<Vec<SocketAddr>, Box<dyn std::error::Error + Send + Sync>> {
    let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host, port)).await?.collect();
    if let Some(refused) = addrs.iter().find(|a| !allowed(a.ip(), allow_loopback)) {
        return Err(Box::new(NotAllowed(format!(
            "{host} resolves to {}, a loopback, link-local, private or otherwise \
             non-routable address",
            refused.ip()
        ))));
    }
    if addrs.is_empty() {
        return Err(Box::new(NotAllowed(format!(
            "{host} resolves to no address"
        ))));
    }
    Ok(addrs)
}

/// A `reqwest` resolver refusing a name that resolves to an address
/// [`allowed`] refuses, so the check holds for the connection actually made.
#[derive(Debug, Clone, Copy)]
pub struct GuardedResolver {
    /// Admit loopback addresses (`[subscriptions] allow_loopback`).
    pub allow_loopback: bool,
}

impl reqwest::dns::Resolve for GuardedResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let allow_loopback = self.allow_loopback;
        let host = name.as_str().to_owned();
        Box::pin(async move {
            let addrs = resolve_allowed(&host, 0, allow_loopback).await?;
            Ok(Box::new(addrs.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

/// The client deliveries to API-registered endpoints go through: the
/// resolved-address check, no redirects, a 10 s request timeout.
///
/// The environment's `HTTPS_PROXY` is ignored: a proxy resolves the name
/// itself, so the resolved-address check would never run. A deployment whose
/// only way out is a proxy names it (`[subscriptions] proxy`), and that proxy
/// then owns the address check.
///
/// # Panics
///
/// Only if the TLS stack fails to initialise, which cannot happen with the
/// workspace's `reqwest` features.
#[must_use]
pub fn guarded_client(allow_loopback: bool, proxy: Option<reqwest::Proxy>) -> reqwest::Client {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .connect_timeout(std::time::Duration::from_secs(5))
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy();
    match proxy {
        // The resolver would judge the proxy's own, private address.
        Some(proxy) => client.proxy(proxy),
        None => client.dns_resolver(std::sync::Arc::new(GuardedResolver { allow_loopback })),
    }
    .build()
    .expect("reqwest guarded client: TLS initialisation is infallible")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_literal_loopback_is_refused_at_registration() {
        for url in [
            "https://127.0.0.1/hook",
            "https://localhost/hook",
            "https://localhost./hook",
            "https://[::1]/hook",
            "https://169.254.169.254/latest/meta-data/",
            "https://10.0.0.5/hook",
            "https://[::ffff:192.168.1.10]/hook",
            "https://[fd00::1]/hook",
        ] {
            assert!(check_url(url, false).is_err(), "{url}");
        }
        assert!(check_url("https://erp.example.com/events", false).is_ok());
    }

    /// The first and last address of every refused block, and the public
    /// neighbours a wrong prefix length would swallow.
    #[test]
    fn every_special_purpose_range_is_refused() {
        for ip in [
            "0.0.0.0",
            "0.255.255.255",
            "10.0.0.0",
            "10.255.255.255",
            "100.64.0.0",
            "100.127.255.255",
            "127.0.0.1",
            "127.255.255.255",
            "169.254.169.254",
            "172.16.0.0",
            "172.31.255.255",
            "192.0.0.0",
            "192.0.0.255",
            "192.0.2.1",
            "192.88.99.1",
            "192.168.0.0",
            "192.168.255.255",
            "198.18.0.0",
            "198.19.255.255",
            "198.51.100.1",
            "203.0.113.1",
            "224.0.0.1",
            "239.255.255.255",
            "240.0.0.0",
            "255.255.255.255",
            "::",
            "::1",
            "::10.0.0.5",
            "::ffff:10.0.0.5",
            "64:ff9b::a00:5",
            "64:ff9b:1::1",
            "100::1",
            "2001::1",
            "2001:1ff:ffff::1",
            "2001:db8::1",
            "2002:a00:5::1",
            "3fff::1",
            "3fff:fff::1",
            "5f00::1",
            "fc00::1",
            "fdff::1",
            "fe80::1",
            "fec0::1",
            "ff02::1",
        ] {
            assert!(!allowed(ip.parse().unwrap(), false), "{ip} is reachable");
        }
        for ip in [
            "1.1.1.1",
            "9.255.255.255",
            "11.0.0.0",
            "100.63.255.255",
            "100.128.0.0",
            "172.15.255.255",
            "172.32.0.0",
            "192.0.1.0",
            "192.167.255.255",
            "198.17.255.255",
            "198.20.0.0",
            "223.255.255.255",
            "::ffff:1.1.1.1",
            "64:ff9b::101:101",
            "2001:200::1",
            "2606:4700:4700::1111",
            "2a00:1450::1",
            "3fff:1000::1",
        ] {
            assert!(allowed(ip.parse().unwrap(), false), "{ip} is refused");
        }
    }

    #[test]
    fn an_api_endpoint_is_https() {
        assert!(check_url("http://erp.example.com/events", false).is_err());
        assert!(check_url("file:///etc/passwd", false).is_err());
        assert!(check_url("http://127.0.0.1:8580/hook", true).is_ok());
        assert!(check_url("http://10.0.0.5/hook", true).is_err());
    }

    /// `localhost` passes no literal check once it is spelled as a name the
    /// registration check does not know; the address it resolves to is
    /// refused before a connection opens.
    #[tokio::test]
    async fn a_name_resolving_to_a_private_address_is_refused_at_delivery() {
        let refused = resolve_allowed("localhost", 443, false)
            .await
            .expect_err("localhost resolves to a loopback address");
        assert!(refused.to_string().contains("non-routable"), "{refused}");
        assert!(resolve_allowed("localhost", 443, true).await.is_ok());
    }

    /// The guarded client never opens a connection to a name resolving to a
    /// loopback address: the receiver listening there is not reached.
    #[tokio::test]
    async fn the_guarded_client_does_not_connect_to_a_refused_address() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let accepted = tokio::spawn(async move {
            tokio::time::timeout(std::time::Duration::from_millis(500), listener.accept())
                .await
                .is_ok()
        });
        let err = guarded_client(false, None)
            .get(format!("http://localhost:{port}/"))
            .send()
            .await
            .expect_err("refused before connecting");
        let mut chain = err.to_string();
        let mut source = std::error::Error::source(&err);
        while let Some(s) = source {
            chain.push_str(": ");
            chain.push_str(&s.to_string());
            source = s.source();
        }
        assert!(chain.contains("non-routable"), "{chain}");
        assert!(
            !accepted.await.unwrap(),
            "a connection reached the receiver"
        );
    }
}
