# mako-service

Build a PostgreSQL-backed or stateless HTTP service with Axum. Implement `Daemon` and call `mako_service::run::<D>().await` to load TOML, run migrations, serve health probes and shut down workers.

The [custom service guide](https://hupe1980.github.io/mako/docs/guide/custom-service/) walks through the [heartbeat example](https://docs.rs/crate/mako-service/latest/source/examples/heartbeat.rs). It commits a startup record and its CloudEvent together, exposes a read-only count and optionally delivers the event as a signed webhook. From a mako checkout, check its [configuration](https://docs.rs/crate/mako-service/latest/source/examples/heartbeat.toml) with:

```sh
HEARTBEAT_CONFIG=crates/mako-service/examples/heartbeat.toml \
  cargo run -p mako-service --example heartbeat -- --check-config
```

Use `webhook::SigningKeys` for outgoing deliveries with a rotation deadline.
Its `post_ce_with_retry` method selects the active keys at each attempt.

Named `[[subscriptions.endpoints]]` require `secret`. Set `previous_secret` and
`previous_secret_until` together for a timed overlap (RFC 3339, whole seconds).

Use `webhook::verify_cloud_event` before dispatch. A missing or blank key refuses
delivery even in development. Check the expected publisher with
`require_event_source` and use a separate key per publisher.

The verifier requires CloudEvents 1.0
with nonblank `source`, `id` and `type`, binds the signed ID and
tenant claim to the delivery and checks `de.mako.*` handling labels against the
catalogue. Use `data` for JSON payloads. The decoder rejects `data_base64` and repeated keys in any object. Validate external profiles against the receiver’s own schema.

## What it covers

| Module | Key items | Purpose |
|---|---|---|
| `service` | `run`, `Daemon`, `ServiceConfig`, `ServiceContext`, `Listener` | the daemon lifecycle |
| `findings` | `Befund`, `Schwere` | config findings with TOML path and source |
| `setup` | `router`, `checkliste`, `interview::vorschlag` | readiness report, deployment checklist, setup interview (`interview::Rolle`, `lf-strom` … `eiv-strom`) |
| `policy` | `policy_choice!`, `Policy`, `PolicyReport`, `router` | operator settings under `[policy]`, logged, exported, served at `GET /api/v1/policy` |
| `error` | `ApiError`, `ApiResult` | problem body; a 500 or upstream failure carries an `error_id`, never the error text |
| `json` | `Json`, `Lenient`, `nur_json` | request bodies; an undeclared key is a 422 naming its JSON path; a state-changing route without a body still requires `application/json` (`415 json_required`) |
| `headers`, `dates` | `single_str`, `parse_iso_date` | a repeated header and a malformed date are refused by name |
| `config` | `load_config`, `DatabaseConfig`, `HttpConfig` | layered TOML and environment config |
| `webhook` | `SigningKeys`, `sign`, `sign_all`, `signing_key`, `configured_headers`, `verify_cloud_event`, `verify_configured_request`, `verify_retained_record` | Use `verify_cloud_event` for HTTP CloudEvents. It checks the signature, unique JSON keys at every depth, delivery ID and tenant claims before routing. For typed handlers, call `decode_event` after verification and bind the delivery ID with `require_event_id`. Retained Kafka records use detached verification. |
| `cloudevent` | `CloudEvent`, `CloudEvent::typed`, `EventPayload`, `source`, `post_ce_with_retry` | CloudEvents 1.0 with the catalogue’s handling classification and the business aggregate as `partitionkey`. `CloudEvent<E>` decodes envelope extensions into `E`. Use `source(service, tenant)` or `cloudevent::engine_source(tenant)` for makod. Events deduplicate on `(source, id)`. Use `has_valid_handling()` to check a received catalogue event before processing. Typed producers publish closed payload records and can point `DATASCHEMA` at a shared profile. |
| `outbox` | `enqueue`, `OutboxWorker`, `ensure_schema` | events and commands preserve request traces through retries. Workers deliver in commit order (`txid`, `seq`) per ordering key |
| `subscriptions` | `Subscriptions`, `SubscriptionsConfig`, `Partner` | webhook endpoints, signed fan-out ordered per key, rotation, replay and `GET /api/v1/events` on the outbox (features `cedar` + `oidc`) |
| `openapi` | `serve`, `serve_with_mcp`, `published`, `assert_committed`, `ApiError` as a schema | `GET /api/v1/openapi.json` with its security schemes and its fingerprint as `ETag` (`304` on `If-None-Match`), the MCP surface’s as `mako-mcp-surface`; the committed copy is held to it |
| `page` | `PageQuery`, `Page`, `capped_count` | keyset pagination: `limit` ≤ 200, a cursor bound to its filter |
| `oidc`, `cedar`, `mcp_auth` | `OidcVerifier`, `Claims`, `CedarEnforcer`, `McpAuth` | authentication and Cedar authorisation |
| `mcp`, `mcp_snapshot` | `REVISIONS` | the MCP revisions served; the pinned tool contract |
| `telemetry`, `metrics` | `init_tracing`, `init_metrics` | JSON logs, OTLP export, Prometheus. The `rmcp` info ceiling applies with every `RUST_LOG` setting. |
| `builder`, `health`, `http`, `shutdown` | `ServiceBuilder`, `health_routes`, `default_client` | router, probes, HTTP client, SIGINT/SIGTERM |
| `rate_limit`, `worker_lock` | `RateLimitConfig` | GCRA limiting; one runner per periodic worker across replicas |
| `schema_check`, `sql` | `check_values_in`, `dynamic` | hold a SQL `CHECK` list against Rust; the one runtime-SQL assertion |

## Features

Set `MAKO_OPERATIONS_ADDR` per process (for example `127.0.0.1:9101`) for a
stable scrape target. The default binds a free loopback port and logs the
address. Keep `/livez`, `/readyz` and `/metrics` on a private network.
The API serves `/health/live` and `/health/ready`.

| Feature | Enables |
|---|---|
| `oidc` | `OidcVerifier`, the `Claims` extractor, JWKS refresh; implies `cedar` |
| `cedar` | `CedarEnforcer` |
| `otel` | OpenTelemetry OTLP/gRPC traces |
| `metrics` | Prometheus `GET /metrics` with the request counters and histogram |
| `mcp` | `mcp::REVISIONS` and the stateless Streamable HTTP service |
| `rate-limit` | the `governor` GCRA rate limiter |
| `testing` | `build_for_test` / `build_for_test_on` — dev-dependencies only |

Webhook contract: [ERP Integration](https://hupe1980.github.io/mako/docs/architecture/erp-integration/) ·
Operator settings: [Operator policy](https://hupe1980.github.io/mako/docs/reference/operator-policy/)

License: MIT OR Apache-2.0

For MCP tools, pair `mcp::read_meta()` with `read_only_hint = true` or
`mcp::approval_meta()` with `read_only_hint = false`. Validate the complete
router at startup with `mcp::read_tools::validate_authority`. Enforce access
in the handler even when the client advertises an approval policy.
