+++
title = "Build a custom service"
description = "Build an energy-market service in Rust with mako-service: Axum routes, PostgreSQL, health probes, access policies and a transactional outbox."
weight = 8
+++

The [heartbeat example](https://docs.rs/crate/mako-service/latest/source/examples/) records each startup and serves the number of starts for the configured tenant. The same transaction appends a CloudEvent to the outbox. If the receiver is offline, the startup record and its pending event survive a restart.

## Start the example

Create an empty PostgreSQL database named `heartbeat`. From a mako checkout:

```sh
export HEARTBEAT_CONFIG=crates/mako-service/examples/heartbeat.toml
# If your PostgreSQL server needs credentials, set HEARTBEAT_DATABASE__URL.
cargo run -p mako-service --example heartbeat -- --check-config
cargo run -p mako-service --example heartbeat
```

`GET /health/live` tests the process. `GET /health/ready` also checks the database. `GET /runs/count` returns the number of committed starts. The example listens on loopback.

To deliver the pending events, configure the destination and an environment variable containing the receiver’s Standard Webhooks signing secret, then restart:

```toml
[delivery]
url = "http://127.0.0.1:8081/events"
signing_secret = "env:HEARTBEAT_WEBHOOK_KEY"
```

## Use the SDK in your own crate

Create a binary crate, copy `examples/heartbeat.rs` to `src/main.rs`, and add its dependencies:

```sh
cargo add mako-service anyhow axum@0.8 secrecy@0.10 --features secrecy/serde
cargo add serde --features derive
cargo add serde_json
cargo add sqlx@0.9 --no-default-features --features postgres,runtime-tokio,uuid
cargo add tokio --features rt,macros
cargo add uuid --features v4,serde
```

Set `Daemon::NAME` to the application's name. It selects the TOML filename, environment prefix and PostgreSQL application name. Set `Daemon::VERSION` to `env!("CARGO_PKG_VERSION")` so readiness reports identify the application build.

Implement `migrate` to create the domain tables and call `outbox::ensure_schema`. In `build`, obtain the pool from `ServiceContext`, enqueue the event on the business transaction and return the domain router. Pass the shutdown token to the outbox worker. The runner binds the port and serves the probes.
