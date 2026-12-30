//! The API-Webdienste Strom port (`:8090`) is authenticated.
//!
//! # Why this is a test
//!
//! `:8090` carries iMSys Steuerbefehle — the REST/JSON path by which a
//! Steuerbefehl reaches a controllable consumption device. An unauthenticated
//! caller reaching these routes could switch customer installations. The BDEW
//! API-Webdienste specification accordingly requires authenticated access, and
//! `makod` refuses to enable the port unless `--auth-key` or `--oidc-issuer` is
//! configured.
//!
//! The auth layer itself was never in doubt — `webdienste_auth_middleware`
//! reads correctly. What was untested is whether it is *attached*. A
//! middleware that is written, exported, and never layered onto the router
//! leaves the port wide open while every symbol involved looks right, so these
//! tests drive [`webdienste::build_app`] — the same function `main.rs` calls to
//! assemble the port — rather than rebuilding the layer stack here, which would
//! only prove the test's own copy correct.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use secrecy::SecretString;
use tower::ServiceExt as _;

use makod::cedar_authz::{CedarAuthorizer, DefaultPolicy, NamedKey};
use makod::webdienste::{self, MakodApiHandler, WebdiensteAuthState};

/// Any `:8090` route — the assertions below are about the auth layer in front
/// of it, which runs before routing reaches a handler.
const ROUTE: &str = "/[Post]/steuerbefehl/konfiguration/";

const TENANT: &str = "9900357000004";

/// A well-formed Control Measures konfiguration call. The API passes the
/// command and location as query parameters, not as a JSON body.
const CONTROL_URI: &str = "/[Post]/steuerbefehl/konfiguration/?locationId=E1234848431&commandControl=%7B%22maximumPowerValue%22%3A%224.2%22%2C%22executionTimeFrom%22%3A%222026-09-01T00%3A00%3A00Z%22%7D";

async fn handler() -> Arc<MakodApiHandler> {
    let store = mako_engine::store_slatedb::SlateDbStore::open_in_memory()
        .await
        .expect("open in-memory SlateDB");
    Arc::new(MakodApiHandler {
        store,
        tenant_id: mako_engine::ids::TenantId::from_tenant(TENANT),
    })
}

/// An authorizer holding one named key, plus whatever extra policy is given.
fn authorizer(extra: Option<&str>, default_policy: DefaultPolicy) -> Arc<CedarAuthorizer> {
    Arc::new(
        CedarAuthorizer::new(
            vec![NamedKey {
                name: Arc::from("api-webdienste-client"),
                token: SecretString::new("s3cret".to_owned().into()),
            }],
            extra.map(str::to_owned),
            None,
            None,
            default_policy,
        )
        .expect("authorizer construction"),
    )
}

fn auth_state(cedar: Arc<CedarAuthorizer>) -> WebdiensteAuthState {
    WebdiensteAuthState {
        cedar,
        tenant: Arc::from(TENANT),
    }
}

fn post(token: Option<&str>) -> Request<Body> {
    let mut req = Request::builder().method("POST").uri(ROUTE);
    if let Some(t) = token {
        req = req.header("authorization", format!("Bearer {t}"));
    }
    req.header("content-type", "application/json")
        .body(Body::from("{}"))
        .expect("build request")
}

/// No `Authorization` header — the port must answer 401 before routing.
#[tokio::test]
async fn an_anonymous_request_is_rejected() {
    let app = webdienste::build_app(
        handler().await,
        Some(auth_state(authorizer(None, DefaultPolicy::PermitAll))),
        1024 * 1024,
        true,
        crate::support::webdienste_signers(),
    );
    let res = app.oneshot(post(None)).await.expect("service call");
    assert_eq!(
        res.status(),
        StatusCode::UNAUTHORIZED,
        "an unauthenticated caller must not reach a Steuerbefehl route"
    );
}

/// A token that matches no configured key is 401, not a pass-through.
#[tokio::test]
async fn an_unknown_token_is_rejected() {
    let app = webdienste::build_app(
        handler().await,
        Some(auth_state(authorizer(None, DefaultPolicy::PermitAll))),
        1024 * 1024,
        true,
        crate::support::webdienste_signers(),
    );
    let res = app
        .oneshot(post(Some("not-the-configured-token")))
        .await
        .expect("service call");
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
}

/// A valid key whose principal is not granted `UseWebdienste` is 403.
///
/// Uses `DefaultPolicy::Deny` with a policy set that grants the principal
/// something *other* than `UseWebdienste`, so the denial comes from the action
/// check rather than from the principal being unknown.
#[tokio::test]
async fn a_principal_without_use_webdienste_is_forbidden() {
    let extra = r#"
permit(
  principal == MaKo::Principal::"api-webdienste-client",
  action    == MaKo::Action::"AdminMaloRead",
  resource
);
    "#;
    let app = webdienste::build_app(
        handler().await,
        Some(auth_state(authorizer(Some(extra), DefaultPolicy::Deny))),
        1024 * 1024,
        true,
        crate::support::webdienste_signers(),
    );
    let res = app
        .oneshot(post(Some("s3cret")))
        .await
        .expect("service call");
    assert_eq!(
        res.status(),
        StatusCode::FORBIDDEN,
        "authentication alone must not grant Steuerbefehl access"
    );
}

/// A valid key granted `UseWebdienste` passes the auth layer.
///
/// The assertion is deliberately negative: what the handler then does with the
/// body is the API's business, but it must not be turned away as 401/403.
#[tokio::test]
async fn a_granted_principal_passes_the_auth_layer() {
    let extra = r#"
permit(
  principal == MaKo::Principal::"api-webdienste-client",
  action    == MaKo::Action::"UseWebdienste",
  resource
);
    "#;
    let app = webdienste::build_app(
        handler().await,
        Some(auth_state(authorizer(Some(extra), DefaultPolicy::Deny))),
        1024 * 1024,
        true,
        crate::support::webdienste_signers(),
    );
    let res = app
        .oneshot(crate::support::webdienste_signed(post(Some("s3cret"))).await)
        .await
        .expect("service call");
    assert!(
        res.status() != StatusCode::UNAUTHORIZED && res.status() != StatusCode::FORBIDDEN,
        "a principal granted UseWebdienste must pass the auth layer, got {}",
        res.status()
    );
}

/// `--webdienste-allow-unauthenticated` (`auth: None`) really does remove the
/// layer.
///
/// This pins the escape hatch as the *only* way to reach a route without a
/// token: if the two branches ever converge, the tests above stop meaning
/// anything, because they would pass whether or not auth were wired.
#[tokio::test]
async fn the_opt_out_removes_the_layer() {
    let app = webdienste::build_app(
        handler().await,
        None,
        1024 * 1024,
        true,
        crate::support::webdienste_signers(),
    );
    let res = app
        .oneshot(crate::support::webdienste_signed(post(None)).await)
        .await
        .expect("service call");
    assert_ne!(
        res.status(),
        StatusCode::UNAUTHORIZED,
        "with auth disabled an anonymous request must reach the router"
    );
}

// ── Caller identity ──────────────────────────────────────────────────────────

/// A Steuerungsauftrag whose originator is unknown must be refused, not
/// attributed to the operator.
///
/// # Why this is a test
///
/// The Control Measures request body carries no sending party — BDEW identifies
/// the caller by their mTLS client certificate, terminated at the proxy. The
/// workflow's `sender_mp_id` is what the `DispatchConfirmed` outbox entry is
/// addressed to, so it must never default to the operator's *own* MP-ID: the
/// §14a EnWG confirmation would loop back inside the process, the NB or LF that
/// ordered the control action would never learn it was carried out, and the
/// §14a billing event would name the wrong party.
#[tokio::test]
async fn a_control_order_without_a_caller_mp_id_is_refused() {
    let app = webdienste::build_app(
        handler().await,
        Some(WebdiensteAuthState {
            cedar: authorizer(None, DefaultPolicy::PermitAll),
            tenant: Arc::from(TENANT),
        }),
        1024 * 1024,
        true,
        crate::support::webdienste_signers(),
    );
    let res = app
        .oneshot(
            crate::support::webdienste_signed(
                Request::builder()
                    .method("POST")
                    .uri(CONTROL_URI)
                    .header("authorization", "Bearer s3cret")
                    .header("transactionId", "98677477-461d-5ebc-8cac-e1cb37174651")
                    .header("creationDateTime", "2026-08-18T10:00:00Z")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await,
        )
        .await
        .expect("service call");

    assert_eq!(
        res.status(),
        StatusCode::BAD_REQUEST,
        "an order with no identifiable sender must be refused — the Endantwort \
         has nowhere to go"
    );
    let body = axum::body::to_bytes(res.into_body(), 64 * 1024)
        .await
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .expect("body");
    assert!(
        body.contains(webdienste::CLIENT_MP_ID_HEADER),
        "the refusal must name the header that fixes it: {body}"
    );
}

/// The same request with the proxy-supplied Marktpartner-ID gets past the
/// identity gate, so the test above is about the missing header and not about
/// the body being rejected for some other reason.
#[tokio::test]
async fn a_control_order_with_a_caller_mp_id_passes_the_identity_gate() {
    let app = webdienste::build_app(
        handler().await,
        Some(WebdiensteAuthState {
            cedar: authorizer(None, DefaultPolicy::PermitAll),
            tenant: Arc::from(TENANT),
        }),
        1024 * 1024,
        true,
        crate::support::webdienste_signers(),
    );
    let res = app
        .oneshot(
            crate::support::webdienste_signed(
                Request::builder()
                    .method("POST")
                    .uri(CONTROL_URI)
                    .header("authorization", "Bearer s3cret")
                    .header("transactionId", "87236f48-8ca5-584f-8fa4-920dcea8decd")
                    .header("creationDateTime", "2026-08-18T10:00:00Z")
                    .header(webdienste::CLIENT_MP_ID_HEADER, "9900001000002")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await,
        )
        .await
        .expect("service call");

    let status = res.status();
    let body = axum::body::to_bytes(res.into_body(), 64 * 1024)
        .await
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_default();
    assert!(
        !body.contains(webdienste::CLIENT_MP_ID_HEADER),
        "the identity gate must not reject a request carrying the header \
         (status {status}): {body}"
    );
}

#[tokio::test]
async fn malo_ident_binds_the_original_request_to_the_authenticated_recipient() {
    let app = market_api().await;
    let original = uuid::Uuid::new_v4().to_string();
    let caller = "9900357000004";
    for (claim, direction, expected) in [
        (Some("9900357000003"), "consumption", StatusCode::FORBIDDEN),
        (None, "consumption", StatusCode::ACCEPTED),
        (Some(caller), "consumption", StatusCode::ACCEPTED),
        (None, "production", StatusCode::CONFLICT),
    ] {
        let mut req = Request::post("/maloId/request/v1")
            .header("authorization", "Bearer s3cret")
            .header("content-type", "application/json")
            .header(webdienste::CLIENT_MP_ID_HEADER, caller);
        if claim == Some(caller) || direction == "production" {
            req = req
                .header("transactionId", uuid::Uuid::new_v4().to_string())
                .header("initialTransactionId", &original);
        } else {
            req = req.header("transactionId", &original);
        }
        if let Some(id) = claim {
            req = req.header("marketPartnerId", id);
        }
        let params = serde_json::json!({
            "identificationDateTime":"2026-09-30T22:00:00Z",
            "energyDirection":direction,
            "identificationParameterAddress":{}
        });
        let signed =
            crate::support::webdienste_signed(req.body(Body::from(params.to_string())).unwrap())
                .await;
        let response = app.clone().oneshot(signed).await.unwrap();
        assert_eq!(response.status(), expected);
    }
}

// ── WiM Order attribution ────────────────────────────────────────────────────

/// The certificate must identify the Netzbetreiber named in the order.
const WIM_ANMELDUNG_URI: &str = "/wimBestellung/v1/anmeldung/?anmeldung=%7B%22meloId%22%3A%22DE0001234567890000000000000000001%22%2C%22netzbetreiberId%22%3A9900001000002%2C%22processDate%22%3A%222026-09-01%22%2C%22deviceCategory%22%3A%22iMSys%22%7D";

fn wim_anmeldung(caller: Option<&str>, tx: &str) -> Request<Body> {
    let mut req = Request::builder()
        .method("POST")
        .uri(WIM_ANMELDUNG_URI)
        .header("authorization", "Bearer s3cret")
        .header("transactionId", tx)
        .header("creationDateTime", "2026-08-18T10:00:00Z");
    if let Some(c) = caller {
        req = req.header(webdienste::CLIENT_MP_ID_HEADER, c);
    }
    req.body(Body::empty()).expect("request")
}

#[tokio::test]
async fn wim_rejects_invalid_transaction_headers_and_unknown_fields() {
    let app = market_api().await;
    let id = uuid::Uuid::new_v4().to_string();
    let mut same = wim_anmeldung(Some("9900001000002"), &id);
    same.headers_mut()
        .insert("initialTransactionId", id.parse().unwrap());
    let signed = crate::support::webdienste_signed(same).await;
    assert_eq!(
        app.clone().oneshot(signed).await.unwrap().status(),
        StatusCode::BAD_REQUEST
    );
    for (tx, extra) in [
        ("invalid", ""),
        ("00000000-0000-0000-0000-000000000000", ""),
        ("f81d4fae-7dec-11d0-a765-00a0c91e6bf6", "&ignored=true"),
        ("f81d4fae-7dec-11d0-a765-00a0c91e6bf6", "%2C%22typo%22%3A1"),
    ] {
        let mut req = wim_anmeldung(Some("9900001000002"), tx);
        let uri = if extra.starts_with('%') {
            WIM_ANMELDUNG_URI.replace("%7D", &format!("{extra}%7D"))
        } else {
            format!("{WIM_ANMELDUNG_URI}{extra}")
        };
        *req.uri_mut() = uri.parse().unwrap();
        let response = app
            .clone()
            .oneshot(crate::support::webdienste_signed(req).await)
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }
}

async fn market_api() -> axum::Router {
    webdienste::build_app(
        handler().await,
        Some(WebdiensteAuthState {
            cedar: authorizer(None, DefaultPolicy::PermitAll),
            tenant: Arc::from(TENANT),
        }),
        1024 * 1024,
        true,
        crate::support::webdienste_signers(),
    )
}

#[tokio::test]
async fn a_wim_anmeldung_naming_another_netzbetreiber_is_refused() {
    let res = market_api()
        .await
        .oneshot(
            crate::support::webdienste_signed(wim_anmeldung(
                Some("9900009000009"),
                "f81d4fae-7dec-11d0-a765-00a0c91e6bf6",
            ))
            .await,
        )
        .await
        .expect("service call");
    assert_eq!(
        res.status(),
        StatusCode::FORBIDDEN,
        "a caller must not place a WiM order in another Netzbetreiber's name"
    );
}

/// The same order with no client certificate at all is refused too — the
/// answer would otherwise be addressed to an unauthenticated claim.
#[tokio::test]
async fn a_wim_anmeldung_without_a_caller_mp_id_is_refused() {
    let res = market_api()
        .await
        .oneshot(
            crate::support::webdienste_signed(wim_anmeldung(
                None,
                "f81d4fae-7dec-11d0-a765-00a0c91e6bf6",
            ))
            .await,
        )
        .await
        .expect("service call");
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    let body = axum::body::to_bytes(res.into_body(), 64 * 1024)
        .await
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .expect("body");
    assert!(
        body.contains(webdienste::CLIENT_MP_ID_HEADER),
        "the refusal must name the header that fixes it: {body}"
    );
}

/// A matching pair is accepted, so the two refusals above are about the
/// mismatch and not about the payload being rejected for another reason.
#[tokio::test]
async fn a_wim_anmeldung_from_the_named_netzbetreiber_is_accepted() {
    let res = market_api()
        .await
        .oneshot(
            crate::support::webdienste_signed(wim_anmeldung(
                Some("9900001000002"),
                "f81d4fae-7dec-11d0-a765-00a0c91e6bf6",
            ))
            .await,
        )
        .await
        .expect("service call");
    assert_eq!(res.status(), StatusCode::ACCEPTED);
}

// ── Caller identity is a deployment declaration ──────────────────────────────

/// Without a declared proxy, the caller-identity header is not read.
///
/// `x-mako-client-mp-id` decides whose name a § 14a Steuerungsauftrag or a WiM
/// Anmeldung is placed in. It is evidence only where a fronting proxy sets it
/// and strips any copy the client sent, and `makod` cannot tell the two apart —
/// so an undeclared deployment ignores it and the handler refuses for want of a
/// caller, rather than attributing the order to whoever asked.
#[tokio::test]
async fn an_undeclared_deployment_ignores_the_caller_identity_header() {
    let app = webdienste::build_app(
        handler().await,
        Some(auth_state(authorizer(None, DefaultPolicy::PermitAll))),
        1024 * 1024,
        false,
        crate::support::webdienste_signers(),
    );
    let res = app
        .oneshot(
            crate::support::webdienste_signed(
                Request::builder()
                    .method("POST")
                    .uri(CONTROL_URI)
                    .header("authorization", "Bearer s3cret")
                    .header("transactionId", "56e6d164-c694-5ffa-855e-123279b7f59a")
                    .header("creationDateTime", "2026-08-18T10:00:00Z")
                    .header(webdienste::CLIENT_MP_ID_HEADER, "9900001000002")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await,
        )
        .await
        .expect("service call");

    let status = res.status();
    let body = axum::body::to_bytes(res.into_body(), 64 * 1024)
        .await
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_default();
    assert_ne!(
        status,
        StatusCode::OK,
        "an order attributed from an untrusted header must not be accepted: {body}"
    );
}

/// A repeated header is refused outright where it *is* trusted: resolving it
/// first-wins would let a second copy ride along behind the proxy's.
#[tokio::test]
async fn a_repeated_caller_identity_header_is_refused() {
    let app = webdienste::build_app(
        handler().await,
        Some(auth_state(authorizer(None, DefaultPolicy::PermitAll))),
        1024 * 1024,
        true,
        crate::support::webdienste_signers(),
    );
    let res = app
        .oneshot(
            crate::support::webdienste_signed(
                Request::builder()
                    .method("POST")
                    .uri(CONTROL_URI)
                    .header("authorization", "Bearer s3cret")
                    .header("transactionId", "2be0c6db-a622-591d-9c37-9516cb2c917b")
                    .header("creationDateTime", "2026-08-18T10:00:00Z")
                    .header(webdienste::CLIENT_MP_ID_HEADER, "9900001000002")
                    .header(webdienste::CLIENT_MP_ID_HEADER, "9900357000004")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await,
        )
        .await
        .expect("service call");
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
}
