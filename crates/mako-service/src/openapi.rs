//! The OpenAPI 3.1 document a service serves, and the copy it commits.
//!
//! A service mounts its `/api/v1` routes through `utoipa-axum`'s
//! `OpenApiRouter`, so a route cannot exist without its document entry, and
//! hands the document to [`serve`], which mounts `GET /api/v1/openapi.json` —
//! the one path every service answers on. A test per service holds the
//! committed `services/<svc>/openapi.json` to the document with
//! [`assert_committed`]; integrators and the Desk generate their clients from
//! the committed file.
//!
//! [`ApiError`] is a schema component: a route documents its refusals as
//! `responses((status = 404, body = ApiError))`, and the document then carries
//! the problem body every handler answers with — `error`, `detail`, the stable
//! `code` a client branches on.
//!
//! ```rust,ignore
//! let (router, doc) = OpenApiRouter::with_openapi(ApiDoc::openapi())
//!     .routes(routes!(handlers::get_thing))
//!     .split_for_parts();
//! let app = router.merge(mako_service::openapi::serve_with_mcp(
//!     doc,
//!     include_str!("../mcp.snapshot.json"),
//! ));
//! ```
//!
//! The answer carries the document's fingerprint as its `ETag` and, for a
//! service with an MCP server, the fingerprint of its typed tools as
//! [`MCP_SURFACE_HEADER`]. A client compares both with one `HEAD` instead of
//! reading the document and listing the tools.

use std::borrow::Cow;
use std::path::Path;

use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse as _, Response};
use serde_json::{Value, json};
use utoipa::openapi::path::Operation;
use utoipa::openapi::schema::{
    AdditionalProperties, KnownFormat, ObjectBuilder, Schema, SchemaFormat, Type,
};
use utoipa::openapi::security::{
    ApiKey, ApiKeyValue, HttpAuthScheme, HttpBuilder, SecurityRequirement, SecurityScheme,
};
use utoipa::openapi::{Components, OpenApi, RefOr};

use crate::ApiError;

/// The path every service serves its document on.
pub const PATH: &str = "/api/v1/openapi.json";

/// The fingerprint of the service's typed MCP tools, on the document's answer.
pub const MCP_SURFACE_HEADER: &str = "mako-mcp-surface";

/// The scheme every operation asks for that names no other.
const BEARER: &str = "bearer";
/// The scheme of the inbound event routes under `/api/v1/webhooks/`.
const SIGNATURE: &str = "webhook_signature";

/// `GET /api/v1/openapi.json` serving [`published`]`(doc)`, rendered once, with
/// its fingerprint as `ETag`; a matching `If-None-Match` answers `304`.
///
/// No browser UI is mounted: a bundled Swagger UI fetches and unpacks an
/// unverified archive at build time, so a service serves the document alone
/// and an operator points any viewer at it.
pub fn serve<S: Clone + Send + Sync + 'static>(doc: OpenApi) -> axum::Router<S> {
    mount(doc, None)
}

/// [`serve`] for a service with an MCP server: `snapshot` is its committed
/// `mcp.snapshot.json`, which the snapshot test holds to the served tools.
///
/// # Panics
///
/// When `snapshot` is no JSON array of tools: a build with an unreadable
/// snapshot does not start.
pub fn serve_with_mcp<S: Clone + Send + Sync + 'static>(
    doc: OpenApi,
    snapshot: &str,
) -> axum::Router<S> {
    let tools: Vec<Value> =
        serde_json::from_str(snapshot).expect("mcp.snapshot.json is an array of tools");
    mount(doc, Some(mcp_surface(&tools)))
}

fn mount<S: Clone + Send + Sync + 'static>(doc: OpenApi, mcp: Option<String>) -> axum::Router<S> {
    let value = serde_json::to_value(published(doc)).expect("an OpenAPI document serializes");
    let etag = format!("\"{}\"", fingerprint(&value));
    let body = axum::body::Bytes::from(value.to_string());
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    for (name, text) in [
        (header::ETAG.as_str(), Some(&etag)),
        (MCP_SURFACE_HEADER, mcp.as_ref()),
    ] {
        if let Some(text) = text {
            headers.insert(
                name,
                HeaderValue::from_str(text).expect("a fingerprint is a header value"),
            );
        }
    }
    axum::Router::new().route(
        PATH,
        axum::routing::get(move |request: HeaderMap| {
            let answer = answer(&request, &headers, &etag, &body);
            async move { answer }
        }),
    )
}

fn answer(
    request: &HeaderMap,
    headers: &HeaderMap,
    etag: &str,
    body: &axum::body::Bytes,
) -> Response {
    // A proxy that compresses the answer weakens the tag; it still names it.
    let known = request
        .get_all(header::IF_NONE_MATCH)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .any(|tag| tag.trim().trim_start_matches("W/") == etag);
    if known {
        (StatusCode::NOT_MODIFIED, headers.clone()).into_response()
    } else {
        (headers.clone(), body.clone()).into_response()
    }
}

/// `doc` as it is served and committed: every operation says how to
/// authenticate.
///
/// A document that declares its own schemes keeps them. Any other asks for the
/// bearer token of `[oidc]`, and for a [Standard Webhooks] signature on the
/// inbound event routes. An operation's own `security(…)` wins.
///
/// [Standard Webhooks]: https://www.standardwebhooks.com/
#[must_use]
pub fn published(mut doc: OpenApi) -> OpenApi {
    let components = doc.components.get_or_insert_with(Components::new);
    if !components.security_schemes.is_empty() {
        return doc;
    }
    components.add_security_scheme(
        BEARER,
        SecurityScheme::Http(
            HttpBuilder::new()
                .scheme(HttpAuthScheme::Bearer)
                .description(Some(
                    "An access token of the issuer named in `[oidc]`, sent as \
                     `Authorization: Bearer <token>`. Its roles decide what it reaches.",
                ))
                .build(),
        ),
    );
    doc.security = Some(vec![SecurityRequirement::new(BEARER, no_scopes())]);
    let mut signed = false;
    for (path, item) in &mut doc.paths.paths {
        if !is_inbound_event(path) {
            continue;
        }
        for operation in [&mut item.post, &mut item.put].into_iter().flatten() {
            signed |= ask_for_signature(operation);
        }
    }
    if signed && let Some(components) = &mut doc.components {
        components.add_security_scheme(
            SIGNATURE,
            SecurityScheme::ApiKey(ApiKey::Header(ApiKeyValue::with_description(
                "webhook-signature",
                "Standard Webhooks: `v1,<base64>` over `{webhook-id}.{webhook-timestamp}.{body}`, \
                 with the secret both sides hold.",
            ))),
        );
    }
    doc
}

fn no_scopes() -> [String; 0] {
    []
}

/// `/api/v1/webhooks/<name>` takes a signed event; the registry of the
/// service's own endpoints and deliveries is administered with a token.
fn is_inbound_event(path: &str) -> bool {
    path.strip_prefix("/api/v1/webhooks/")
        .is_some_and(|rest| !rest.starts_with("endpoints") && !rest.starts_with("deliveries"))
}

fn ask_for_signature(operation: &mut Operation) -> bool {
    if operation.security.is_some() {
        return false;
    }
    operation.security = Some(vec![SecurityRequirement::new(SIGNATURE, no_scopes())]);
    true
}

/// The fingerprint of a JSON value, independent of key order: FNV-1a over its
/// canonical text, eight hex digits. It tells versions apart; it is no defence.
///
/// The Desk computes the same over the documents it is generated from
/// (`desk/src/data/oberflaeche.ts`), so the text is what `JSON.stringify`
/// writes and the hash runs over UTF-16 code units.
#[must_use]
pub fn fingerprint(value: &Value) -> String {
    let mut text = String::new();
    canonical(value, &mut text);
    let hash = text.encode_utf16().fold(0x811c_9dc5_u32, |h, unit| {
        (h ^ u32::from(unit)).wrapping_mul(0x0100_0193)
    });
    format!("{hash:08x}")
}

/// One fingerprint over every tool with an output schema: the tools the Desk's
/// types are generated from.
#[must_use]
pub fn mcp_surface(tools: &[Value]) -> String {
    let typed: serde_json::Map<String, Value> = tools
        .iter()
        .filter(|tool| !tool["outputSchema"].is_null())
        .filter_map(|tool| {
            let schemas = json!({
                "inputSchema": tool["inputSchema"],
                "outputSchema": tool["outputSchema"],
            });
            Some((
                tool["name"].as_str()?.to_owned(),
                fingerprint(&schemas).into(),
            ))
        })
        .collect();
    fingerprint(&Value::Object(typed))
}

fn canonical(value: &Value, out: &mut String) {
    match value {
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                canonical(item, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
            out.push('{');
            for (i, key) in keys.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&Value::from(key.as_str()).to_string());
                out.push(':');
                canonical(&map[key], out);
            }
            out.push('}');
        }
        Value::Number(n) => out.push_str(&js_number(n)),
        other => out.push_str(&other.to_string()),
    }
}

/// A number as JavaScript writes it: every one is a double there.
fn js_number(n: &serde_json::Number) -> String {
    let x = n.as_f64().unwrap_or_default();
    let size = x.abs();
    if x == 0.0 {
        "0".to_owned()
    } else if size >= 1e21 {
        format!("{x:e}").replace('e', "e+")
    } else if size < 1e-6 {
        format!("{x:e}")
    } else {
        x.to_string()
    }
}

/// Hold the committed document at `path` to [`published`]`(doc)`; `BLESS_MCP_SNAPSHOT=1`
/// rewrites the file instead.
///
/// # Panics
///
/// When the committed file differs from `doc`, printing the lines that differ,
/// or when the file cannot be read or written.
pub fn assert_committed(doc: &OpenApi, path: &Path) {
    let value =
        serde_json::to_value(published(doc.clone())).expect("an OpenAPI document serializes");
    if let Err(e) = crate::mcp_snapshot::compare_json(&value, path) {
        panic!("{e}");
    }
}

impl utoipa::PartialSchema for ApiError {
    fn schema() -> RefOr<Schema> {
        let text = |description: &str| {
            ObjectBuilder::new()
                .schema_type(Type::String)
                .description(Some(description))
        };
        ObjectBuilder::new()
            .description(Some(
                "The problem body every refusal answers with. Branch on `code`; `detail` is \
                 for the developer.",
            ))
            .property("error", text("The HTTP status's reason phrase."))
            .required("error")
            .property("detail", text("What went wrong, for the developer."))
            .required("detail")
            .property(
                "code",
                text("A stable English machine code (`limit_too_large`), where the refusal has one."),
            )
            .property(
                "error_id",
                ObjectBuilder::new()
                    .schema_type(Type::String)
                    .format(Some(SchemaFormat::KnownFormat(KnownFormat::Uuid)))
                    .description(Some(
                        "On a 5xx: the id the service's log line carries; the cause is never in the body.",
                    )),
            )
            .property(
                "upstream",
                text("On a 502/503/504: the service this one called that failed."),
            )
            .additional_properties(Some(AdditionalProperties::FreeForm(true)))
            .into()
    }
}

impl utoipa::ToSchema for ApiError {
    fn name() -> Cow<'static, str> {
        Cow::Borrowed("ApiError")
    }
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use axum::response::IntoResponse as _;
    use tower::ServiceExt as _;
    use utoipa_axum::{router::OpenApiRouter, routes};

    use super::*;

    #[utoipa::path(
        get,
        path = "/api/v1/ding",
        responses((status = 200, body = String), (status = 404, body = ApiError))
    )]
    async fn ding() -> &'static str {
        "ding"
    }

    fn document() -> OpenApi {
        OpenApiRouter::<()>::new()
            .routes(routes!(ding))
            .split_for_parts()
            .1
    }

    /// The document is served at the platform-wide path and nothing else is
    /// mounted beside it.
    #[tokio::test]
    async fn the_document_is_served_and_no_ui_is_mounted() {
        let app: axum::Router = serve(document());
        let res = app
            .clone()
            .oneshot(axum::http::Request::get(PATH).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(res.status(), axum::http::StatusCode::OK);
        let body = axum::body::to_bytes(res.into_body(), 1 << 20)
            .await
            .unwrap();
        let doc: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert!(
            doc["openapi"]
                .as_str()
                .is_some_and(|v| v.starts_with("3.1"))
        );
        assert!(doc["paths"]["/api/v1/ding"].is_object(), "{doc}");
        let ui = app
            .oneshot(
                axum::http::Request::get("/api/v1/docs/")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(ui.status(), axum::http::StatusCode::NOT_FOUND);
    }

    /// A route documenting a refusal pulls the `ApiError` component into the
    /// document, and the component names every key a rendered refusal
    /// carries.
    #[tokio::test]
    async fn api_error_is_a_component_matching_the_rendered_body() {
        let doc = serde_json::to_value(document()).unwrap();
        let schema = &doc["components"]["schemas"]["ApiError"];
        assert!(schema.is_object(), "ApiError is not a component: {doc}");
        assert_eq!(
            doc["paths"]["/api/v1/ding"]["get"]["responses"]["404"]["content"]["application/json"]
                ["schema"]["$ref"],
            "#/components/schemas/ApiError"
        );
        let res = ApiError::bad_request("nope")
            .with_code("nope")
            .into_response();
        let body = axum::body::to_bytes(res.into_body(), 1 << 16)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        for key in body.as_object().unwrap().keys() {
            assert!(
                schema["properties"][key].is_object(),
                "the rendered key `{key}` is not in the ApiError schema"
            );
        }
        let required: Vec<&str> = schema["required"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v.as_str())
            .collect();
        assert_eq!(required, ["error", "detail"]);
    }

    #[utoipa::path(post, path = "/api/v1/webhooks/ding", responses((status = 200)))]
    async fn event() {}

    #[utoipa::path(get, path = "/api/v1/webhooks/endpoints", responses((status = 200)))]
    async fn endpoints() {}

    #[utoipa::path(get, path = "/api/v1/open", security(()), responses((status = 200)))]
    async fn open() {}

    /// A client generated from the document sends what each route asks for: a
    /// token, or on an inbound event route the signature. Without a scheme it
    /// sends nothing and its first call answers 401.
    #[test]
    fn every_operation_says_how_to_authenticate() {
        let doc = OpenApiRouter::<()>::new()
            .routes(routes!(ding))
            .routes(routes!(event))
            .routes(routes!(endpoints))
            .routes(routes!(open))
            .split_for_parts()
            .1;
        let doc = serde_json::to_value(published(doc)).unwrap();
        assert_eq!(doc["security"], json!([{ "bearer": [] }]));
        let schemes = &doc["components"]["securitySchemes"];
        assert_eq!(schemes["bearer"]["scheme"], "bearer");
        assert_eq!(schemes["webhook_signature"]["name"], "webhook-signature");
        let own = |path: &str, method: &str| doc["paths"][path][method]["security"].clone();
        assert_eq!(
            own("/api/v1/webhooks/ding", "post"),
            json!([{ "webhook_signature": [] }])
        );
        for inherits in ["/api/v1/webhooks/endpoints", "/api/v1/ding"] {
            assert!(own(inherits, "get").is_null(), "{inherits}");
        }
        assert_eq!(own("/api/v1/open", "get"), json!([{}]));
    }

    /// One value, one fingerprint, in Rust and in the Desk: the vector is the
    /// one `desk/src/data/oberflaeche.test.tsx` asserts. If the two differ,
    /// every service reads as drifted and the Desk withholds its decisions.
    #[test]
    fn the_fingerprint_is_the_one_the_desk_computes() {
        let vector = json!({
            "z": [1, 1.0, 0.5, -0.0, 18_446_744_073_709_551_615_u64, 1e21, 0.000_000_1],
            "ä": "Zeile\n\"Tab\"\t\u{1}",
            "\u{1f600}": null,
            "\u{ffee}": true,
            "a": {},
        });
        assert_eq!(fingerprint(&vector), "58c4f3ff");
        let tools = [
            json!({ "name": "b", "inputSchema": { "type": "object" }, "outputSchema": { "x": 1 } }),
            json!({ "name": "a", "inputSchema": {}, "outputSchema": null }),
        ];
        assert_eq!(mcp_surface(&tools), "caa65617");
    }

    /// `HEAD` states both fingerprints without a body, and a client that names
    /// the document it holds is told it is current.
    #[tokio::test]
    async fn a_client_learns_from_the_headers_whether_its_document_is_current() {
        let app: axum::Router = serve_with_mcp(
            document(),
            r#"[{ "name": "t", "inputSchema": {}, "outputSchema": {} }]"#,
        );
        let ask = |method: &str, tag: Option<&str>| {
            let mut request = axum::http::Request::builder().method(method).uri(PATH);
            if let Some(tag) = tag {
                request = request.header("if-none-match", tag);
            }
            app.clone().oneshot(request.body(Body::empty()).unwrap())
        };
        let head = ask("HEAD", None).await.unwrap();
        assert_eq!(head.status(), StatusCode::OK);
        let tag = head.headers()["etag"].to_str().unwrap().to_owned();
        let doc = serde_json::to_value(published(document())).unwrap();
        assert_eq!(tag, format!("\"{}\"", fingerprint(&doc)));
        assert_eq!(head.headers()[MCP_SURFACE_HEADER].len(), 8);
        let body = axum::body::to_bytes(head.into_body(), 1 << 20)
            .await
            .unwrap();
        assert!(body.is_empty());

        for current in [tag.clone(), format!("\"other\", W/{tag}")] {
            let unchanged = ask("GET", Some(&current)).await.unwrap();
            assert_eq!(unchanged.status(), StatusCode::NOT_MODIFIED, "{current}");
        }
        let stale = ask("GET", Some("\"00000000\"")).await.unwrap();
        assert_eq!(stale.status(), StatusCode::OK);
    }

    /// A committed copy that differs from the document fails, naming the file.
    #[test]
    fn a_stale_committed_document_fails() {
        let dir = std::env::temp_dir().join(format!("openapi-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("openapi.json");
        let doc = document();
        let served = serde_json::to_value(published(doc.clone())).unwrap();
        let mut text = serde_json::to_string_pretty(&served).unwrap();
        text.push('\n');
        std::fs::write(&path, &text).unwrap();
        assert_committed(&doc, &path);
        std::fs::write(&path, text.replace("/api/v1/ding", "/api/v1/dong")).unwrap();
        let stale = std::panic::catch_unwind(|| assert_committed(&doc, &path));
        std::fs::remove_dir_all(&dir).ok();
        assert!(stale.is_err(), "a stale committed document passed");
    }
}
