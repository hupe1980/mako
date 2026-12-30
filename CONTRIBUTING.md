# Contributing to mako

Rust 1.95 (pinned in `rust-toolchain.toml`, installed by `rustup` on first
use), [`just`](https://github.com/casey/just), and Docker for the database.
`AGENTS.md` holds the domain rules and non-negotiables; read it before you
change domain code.

## Build

```bash
just check                 # cargo check over every target and feature
```

A bare `cargo build` or `cargo test` at the root builds every member except
`makotest` (its PyO3 bindings need Python ≥ 3.11). The `just` gate recipes pass
`--workspace` and include it, reading the interpreter from `.venv/bin/python`
(`PYO3_PYTHON` overrides it).

## Test one crate

```bash
just test                     # the whole suite, under cargo-nextest when installed
just test-crate mako-fristen   # cargo test -p mako-fristen --all-features
just test-doc                  # doctests — `--all-targets` does not run them
just recovery-drill --json     # measured cold restore with duplicate-delivery checks
just check-sql                 # prepare SQL against each service schema (Docker or MAKO_CHECK_SQL_URL)
just test-db                   # the real-PostgreSQL suites (needs Docker)
```

Bind runtime SQL values as parameters, including lists with `= ANY($1)`.
`just check-sql` fails on unresolved format captures and prints the source location.

A crate's integration tests are one binary, `tests/it/main.rs`, with one
module per file under `tests/it/`. Add a test file there and name it in
`main.rs`. Filter one module with `cargo test -p <crate> --test it <module>::`.

Select each database suite by package and suite name in a `test-*-db` recipe with `--include-ignored` or `--ignored`. For nested suites, use the full module path or its parent, such as `obs::` for the process read-model tests. Run `just check-db-suites` to verify the entries.

Use `mako-test-support` as a dev-dependency for disposable PostgreSQL tests.
Keep the container returned by `mako_test_support::postgres::postgres` alive
while using its pool. For a second client, use
`mako_test_support::postgres::database_url(&pool)` so it connects to the
same isolated database. Fail the test if setup fails.

## Run the estate

```bash
just doctor   # Docker, the toolchain, Node, free ports, disk — each miss with its fix
just dev      # every service, the Desk and the seeded Stadtwerk
```

`just dev` starts PostgreSQL in Docker, builds every service with cargo and runs
each with its `deploy/demo/<service>.toml`, rewritten into `target/dev/` so its
peers are found on loopback; the logs share one terminal, one coloured prefix
per service, and each is also in `target/dev/<service>.log`. The seeder
(`tools/mako-seed`) then fills Stadtwerke Musterstadt through the public APIs,
and the Desk runs under Vite on :5173. After an edit, Ctrl-C and `just dev`
again: the build is incremental, the data stays and the seed is not applied
twice. `just dev-down` forgets the data; `just dev --no-desk`, `--no-seed` and
`--ci` (start, seed, verify, stop) narrow it.

For Desk changes, run `just desk-check` to build the production bundle, then `just desk-journeys` to exercise staff workflows against recorded service answers. Install the test browser once with `(cd desk && npx playwright install chromium)`.

Every service's `demo_config` suite (`just test-demo-configs`) loads its
`deploy/demo/<service>.toml` through the service's own config type and refuses a
key the type does not declare, so a renamed key fails the suite rather than the
next clone; `just test-seed-payloads` holds every body the seeder posts
(`tools/mako-seed/world/`) to the request type it reaches.

A config problem is reported all at once — the file read, the env prefix and
every missing, unknown or invalid key:

```bash
cargo run -p marktd -- --help          # usage, without reading any config
MARKTD_CONFIG=deploy/demo/marktd.toml cargo run -p marktd -- --print-config  # merged, secrets redacted
MARKTD_CONFIG=deploy/demo/marktd.toml cargo run -p marktd -- --check-config  # every finding with its path; exit 1 on a blocking one
```

Each key can be overridden by `<SERVICE>_<KEY>`, nested keys joined with `__`
(`MARKTD_DATABASE__URL`).

## The service shape

Published crates expose domain types. Put stack profile names and contract bindings in the emitting service. `just check-stack-boundaries` checks each publishable crate’s Rust sources, including doc comments. It also checks the resolved build and runtime dependencies of `edi-energy` for HTTP and storage clients.

Every daemon but `makod` has one shape, and a guard holds each part:

- **A library with a one-line `main`.** The `Daemon` lives in `lib.rs` (or a
  module of it); `main.rs` is `mako_service::run::<D>().await`
  (`check-thin-main`), and an integration test builds the router the binary
  mounts with `mako_service::build_for_test::<D>(cfg)`.
- **Every failure is an `ApiError`.** Handlers return `ApiResult<T>` and use
  `?`; a refusal is a variant written for the caller (`bad_request`,
  `not_found`, `precondition_failed`, `too_many_requests`, …), with a stable
  `code` and extra keys through `with_code` / `with_fields`. A 500 or an
  upstream failure carries an `error_id` the log line carries and never the
  error's own text. A hand-built `(StatusCode, …)` tuple fails
  `check-error-tuples`.
- **Bodies come through `mako_service::Json`**, which refuses a key the type
  does not declare. `Lenient<T>` reads an externally specified schema without
  that refusal; `check-request-bodies` names every use, and every flattened
  or buffered shape the runtime check cannot see.
- **One listen shape.** A config takes `[http] addr`; `deploy/ports.toml` holds
  every service's port, and the `demo_configs` tests hold every
  `deploy/demo/<service>.toml` to it.

## Run the gate

```bash
just ci > ci.log 2>&1; echo EXIT:$?
grep -E 'test result: FAILED|recipe .* failed' ci.log
```

`just ci` is the whole suite plus every guard; nothing is done until it passes.
`just doctor --gate`, its first step, names a missing cargo-deny, cargo-machete,
cargo-hack, Python, Node or Poppler before the compile starts.
Four traps, each of which has produced a false green or a stalled run:

- **Never pipe `just ci` through `tail` or `grep` for the verdict** — the pipe
  masks the exit code. Read `EXIT:` from the log.
- **`cargo check` is not clippy.** The gate runs
  `cargo clippy --workspace --all-targets --all-features -- -D warnings`; run
  `just clippy` over what you touched before reporting.
- **Set `CARGO_TARGET_DIR` when a `Cargo.toml` has just changed.** An editor's
  rust-analyzer rebuilds into the default `target/` and races the gate into a
  fingerprint write failure that looks like a build error.
- **`cargo clean` between long sessions**, never while a build runs. A full
  disk fails as `No space left on device` inside a compile, which reads like a
  build error and is not one.

Two lint rules a plain `cargo check` only warns about, and the gate denies:
every public item of a published crate is documented (`missing_docs`, set once
in `[workspace.lints.rust]`), and a suppression is `#[expect(…, reason = "…")]`.
An `#[allow]` is for a lint that fires in some feature or target builds and not
others, and its file needs an entry in `xtask/src/allow_ratchet.rs` `SITES`.

## Build speed

`[profile.dev]` keeps line tables (a backtrace still names `file:line`) and no
debug info for dependencies; build scripts and proc macros compile optimised.
Measured on an Apple-silicon laptop, each in a fresh target directory, building
`makod` and then touching `mako-fristen` and rebuilding:

| | full DWARF | `[profile.dev]` |
|---|---|---|
| `target/` after the build | 7.4 GB | 4.3 GB |
| touch rebuild (3 runs) | 13 s, 10 s, 10 s | 14 s, 10 s, 9 s |

The rebuild is dominated by recompiling the crates above `mako-fristen`, not by
the link. The disk is what the profile buys.

On Linux, `mold` links faster than the default linker: install it and
uncomment the `[target.x86_64-unknown-linux-gnu]` section in
`.cargo/config.toml`. macOS's default linker is already fast.

## Changes

- Pre-1.0 releases allow breaking changes. The SQL schema is
  edited in place.
- By opening a pull request, you license your contribution under the [Platform Contributor License Agreement](CLA.md).
- Pull requests compare each committed service and Desk OpenAPI document with the PR base and report cumulative changes since the latest release. For an intentional experimental break, add the `breaking-api` label and describe the change under **Breaking** in the current changelog section. The first production deployment starts the 12-month compatibility window. Breaking HTTP contracts then require a new major version.
- Docs and comments state current truth — no history, no "used to". A change
  someone running or building on mako would notice gets a line in
  `CHANGELOG.md` under the version being worked on; a breaking one says so.
- A defect class becomes a guard: the deliverable for a bug is the check that
  makes it unrepresentable, seen to fail before it is trusted.
- Every regulatory claim cites the primary document, chapter and page.
- The profiles under `crates/edi-energy/profiles/` are generated from the BDEW
  PDFs. Install Poppler’s `pdftotext` and `pdftohtml` at the version in
  `xtask/pdftotext-version`. Regenerate the profiles with
  `cargo xtask import-profiles`. Add `--check` for a read-only comparison.
  For a profile change, run the [generated-message checks](crates/edi-energy/README.md#verify-a-profile).
  With the local BDEW mirror, `just test-word-profiles` also compares the
  independent Word reading and verifies the source spans behind each operand.
