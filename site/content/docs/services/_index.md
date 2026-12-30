+++
title = "Services"
description = "Operator guides for the 14 mako services, from market communication and meter data to billing and the customer portal: ports, configuration and APIs."
weight = 4
sort_by = "weight"
template = "section.html"
page_template = "page.html"
+++
mako implements the BDEW **Marktkommunikation** for the market roles **LF**
(Lieferant), **NB** (Netzbetreiber), **MSB** (Messstellenbetreiber), **ESA**
(Energieserviceanbieter), **BKV** (Bilanzkreisverantwortlicher), **TK**
(Transportkunde) and **EIV** (Einsatzverantwortlicher); see
[Party Roles](@/docs/architecture/domain-model.md#party-roles-marktrollen).

mako consists of **14 independently deployable services**, each a self-contained
Docker image built on the [`mako-service`](https://github.com/hupe1980/mako/tree/main/crates/mako-service)
SDK, with TOML configuration (`env:` and `_FILE` secrets), OIDC/JWT and API-key
authentication, Cedar ABAC, OpenTelemetry, `/health/live` · `/health/ready` ·
a separate metrics listener, and an MCP server at `/mcp` (Streamable HTTP) on 11 of the 14 —
all except outputd, portald and agentd (the MCP host). `just dev` runs them all,
each on its `deploy/demo/<service>.toml`, seeded with one Stadtwerk.

Set `MAKO_OPERATIONS_ADDR` per process (for example `127.0.0.1:9101`) for a
stable scrape target. The default binds a free loopback port and logs the
address. Keep `/livez`, `/readyz` and `/metrics` on a private network.
The API serves `/health/live` and `/health/ready`. An invalid address or a port in use prevents startup.

---

## Service Map

```mermaid
graph TB
    ext["BDEW Counterparty<br/>(NB · LF · MSB · BKV)"]

    subgraph protocol ["Protocol & Market Data"]
        makod[":8080 makod<br/>EDIFACT runtime · 85 workflows<br/>AS4 · SlateDB · MCP"]
        marktd[":8180 marktd<br/>MaLo/MeLo/NeLo · contracts<br/>VersorgungsStatus · fan-out"]
        processd[":8580 processd<br/>Anmeldung STP, target ≥95%<br/>LF answers · §14a<br/>process projections · KPI · §7a parity<br/>Sperrauftrag queue · IFTSTA 21039"]
    end

    subgraph nb_billing ["Invoice & Grid Billing (NB)"]
        invoicd[":8280 invoicd<br/>INVOIC 8-stage plausibility<br/>auto-settle/dispute"]
        netzbilanzd[":8680 netzbilanzd<br/>NNE/KA/MMM/MSB billing<br/>SettlementResult · CalculationTrace<br/>MaBiS MSCONS 13003 · 12. Werktag"]
    end

    subgraph data ["Energy Data & Observability"]
        edmd[":8380 edmd<br/>MSCONS · iMSys direct push<br/>validation · Ersatzwerte · virtual"]
        einsd[":9180 einsd<br/>EEG/KWKG settlement<br/>10 schemes · §14 UStG Gutschrift"]
    end

    subgraph lf_billing ["Retail Billing (LF)"]
        productd[":9080 productd<br/>14 categories · §42 Stromkennzeichnung<br/>EPEX §41a · B2B Angebote"]
        billingd[":9280 billingd<br/>13 categories · XRechnung 3.0<br/>RLM demand · §54 exemption"]
        outputd[":9880 outputd<br/>Typst templates · ZUGFeRD carrier<br/>issued documents · delivery evidence"]
        accountingd[":9380 accountingd<br/>Massenkontokorrent<br/>SEPA FRST/RCUR · GLN ID · Aging · §288 BGB"]
    end

    subgraph b2c ["Contract & Customer (LF)"]
        vertragd[":9780 vertragd<br/>Kunden B2C+B2B · Rahmenverträge<br/>OIDC→MaLo · 22 MCP tools"]
        portald[":9480 portald<br/>customer portal read-model<br/>§41 self-service"]
    end

    agentd[":9580 agentd<br/>28 declarative manifests on agentplane<br/>journaled effects · strict replay<br/>human triage worklist · A2A cards<br/>OIDC · HMAC · 5 model backends"]

    ext -->|AS4 / REST| makod
    makod <-->|CloudEvents| marktd
    marktd -->|webhook fan-out| processd & invoicd & edmd & agentd
    makod -->|commands| netzbilanzd & invoicd
    netzbilanzd -->|MSCONS 13003 cmd| makod
    billingd -->|de.mako.billing.rechnung.erstellt| accountingd
    billingd -->|render · pin hash| outputd
    vertragd -->|start-supply| processd
    portald -->|aggregates| billingd & accountingd & edmd & einsd & marktd
```

---

## Protocol & Market Data

| Service | Port | Role | Purpose |
|---|---|---|---|
| [makod](@/docs/services/makod.md) | `:8080` · `:4080` · `:8090` | All | Protocol daemon — 85 workflows over 494 Prüfidentifikatoren, AS4/REST/iMS |
| [marktd](@/docs/services/marktd.md) | `:8180` | All | Market Data Hub — MaLo/MeLo/contracts, VersorgungsStatus, typed BO4E API, durable fan-out, MMMA monthly import worker |
| [processd](@/docs/services/processd.md) | `:8580` | NB + LF + MSB | Process Decision Engine — Anmeldung STP (target ≥95%), LF answers to NB-initiated GPKE processes, MSB REQOTE answers, §14a check; per-PID KPIs and § 7a Abs. 5 EnWG parity; the NB Sperrauftrag queue (IFTSTA 21039); role-gated builds |

## Invoice & Grid Billing

| Service | Port | Role | Purpose |
|---|---|---|---|
| [invoicd](@/docs/services/invoicd.md) | `:8280` | LF | INVOIC plausibility-check — eight stages plus the WiM 31003 send window (incl. ToU band routing via `zaehlzeitregister`), auto-settle/dispute, § 147 AO / GoBD receipts |
| [netzbilanzd](@/docs/services/netzbilanzd.md) | `:8680` | NB/ÜNB | NNE/KA/MMM/MSB/AWH billing — INVOIC 31001/31002/31005/31009/31011, REMADV lifecycle, §14a Modul 3 ToU, §42b EnWG GGV, Redispatch 2.0 Kostenblatt; MaBiS Summenzeitreihen (BK-SZR Kategorie A per Bilanzkreis) filed with the BIKO as MSCONS 13003 on the 12. Werktag; 15-tool MCP server |

## Energy Data & Observability

| Service | Port | Role | Purpose |
|---|---|---|---|
| [edmd](@/docs/services/edmd.md) | `:8380` | All | Energy Data Management — MSCONS, iMSys direct push, Kafka batch ingest, quality scoring and validation, virtual meters, tiered storage; 19-tool MCP server |
| [einsd](@/docs/services/einsd.md) | `:9180` | NB/LF | Einspeiser Registry + EEG/KWKG settlement — 10 settlement schemes; issues the **§14 UStG Gutschrift** (Gutschriftverfahren) per billable settlement as a BO4E `Rechnung` with per-rate USt breakdown; 20-tool MCP server |

## Retail Billing (LF)

| Service | Port | Role | Purpose |
|---|---|---|---|
| [productd](@/docs/services/productd.md) | `:9080` | LF | Product & Tariff Catalog — user-defined energy products, EPEX Spot for §41a, B2B Angebote/quotations |
| [billingd](@/docs/services/billingd.md) | `:9280` | LF | Energy Billing Engine — 13 categories, §41a dynamic, §42b EnWG GGV community solar, EN 16931 e-invoicing (XRechnung 3.0 CII / PEPPOL UBL); the ZUGFeRD PDF renders via outputd |
| [outputd](@/docs/services/outputd.md) | `:9880` | — | Customer Communications — operator Typst templates, the ZUGFeRD PDF/A-3 carrier, Mahnung and Preisanpassung, the append-only store of issued documents and their delivery evidence (portal, e-mail, print, ERP) |
| [accountingd](@/docs/services/accountingd.md) | `:9380` | LF | Customer Account Ledger — tamper-evident double-entry ledger (`doubleentry`, period seals for GoBD/§146 AO); per-MaLo Kontokorrent, FIFO clearing, Verzugszinsen §288 BGB; SEPA pain.008 and CAMT.054; dunning delivered through outputd |

## B2C & AI

| Service | Port | Role | Purpose |
|---|---|---|---|
| [vertragd](@/docs/services/vertragd.md) | `:9780` | LF + MSB | Contract & Customer Management — Kunden (B2C+B2B), Rahmenverträge, Versorgungsverträge, Tarifwechsel with its § 41 Abs. 5 EnWG Preisänderungsanzeige, Kündigung, OIDC→MaLo auth gateway for portald |
| [portald](@/docs/services/portald.md) | `:9480` | LF | Customer Portal gateway — stateless aggregation over the LF services plus the §41 EnWG self-service writes (Tarifwechsel, Kündigung, SEPA, GDPR Art. 16) and the outputd document inbox; ownership resolved through `vertragd`; no MCP server |
| [agentd](@/docs/services/agentd.md) | `:9580` | All | Multi-agent LLM orchestration — **28 declarative manifests** on the agentplane durable runtime, every effect journaled; read-only by construction, so oversight is a triage worklist |

---

## Shared foundation — the `mako-service` SDK

Every daemon is built on the [`mako-service`](https://github.com/hupe1980/mako/tree/main/crates/mako-service)
crate. A service's `main` is a single line:

```rust
#[tokio::main]
async fn main() -> anyhow::Result<()> {
    mako_service::run::<Billingd>().await   // Billingd: Daemon impl
}
```

`run::<D>()` owns the whole lifecycle. A `Daemon` implementation supplies only what is
service-specific — the config type, the migrations, and a `build()` that assembles the domain
router and spawns background workers:

```mermaid
flowchart TD
    start(["main → run::&lt;D&gt;"]) --> check{"--check?"}
    check -->|yes| probe["GET /health/ready<br/>exit 0/1"] --> done([exit])
    check -->|no| trace["init tracing"]
    trace --> cfg["load config<br/>TOML + env + _FILE"]
    cfg --> pool["connect tuned pool<br/>DatabaseConfig::connect(url, NAME)<br/>sets application_name"]
    pool --> migrate["D::migrate<br/>sqlx::migrate! + outbox::ensure_schema"]
    migrate --> build["D::build(cfg, ctx)<br/>domain Router + spawn workers on ctx.shutdown"]
    build --> infra["mount infra routes<br/>/health · /health/live · /health/ready + separate operations listener"]
    infra --> serve["serve with graceful drain<br/>SIGINT / SIGTERM"]
    serve -.->|readiness| ready["/health/ready = bounded SELECT 1 + D::ready"]
```

What every service gets for free from the runner:

| Concern | Provided by `run::<D>()` |
|---|---|
| **Tracing** | Structured logs and optional OTLP export (`RUST_LOG`, `OTEL_EXPORTER_OTLP_ENDPOINT`). The `rmcp` SDK logs at most at info level to keep tool arguments and responses private. |
| **Config** | `[database]` + service blocks, `env:`/`_FILE` substitution, `<SVC>_CONFIG` path |
| **Pool** | Tuned sizing with a per-service `application_name` for `pg_stat_activity` |
| **Migrations** | Applied at startup before the first request |
| **Readiness** | Real `/health/ready` — a bounded `SELECT 1` DB ping, not a static `true` |
| **Shutdown** | SIGINT/SIGTERM graceful drain; workers observe `ctx.shutdown` |
| **Health probe** | `--check` in-container HEALTHCHECK (no shell, no curl) |

Event-emitting services use the SDK's **transactional outbox**: each
CloudEvent is written to `event_outbox` *in the same transaction* as the
business change, and the shared webhook module (`mako_service::subscriptions`)
fans it out to every matching endpoint — the configured ERP URL as `default`,
in-cluster receivers as `[[subscriptions.endpoints]]`, integrators through the
API — with retry, a dead-letter state and replay. `marktd` reaches the other
services this way. Commands owed to another service drain through
`OutboxWorker::commands`. Every envelope is built by `CloudEvent::new` and
signed as Standard Webhooks (`webhook-signature`).

A failed signature check returns HTTP 401 with `code: webhook_signature_invalid`. Verify the key, signed bytes, delivery ID and clock. During rotation, send both signatures in one header until every receiver uses the new key. Sign retries with a fresh timestamp and keep the CloudEvent source and ID unchanged.

The SDK outbox wakes its workers from an `AFTER INSERT` trigger's `NOTIFY`, which Postgres holds until commit; the 30 s poll is the fallback.

`makod` alone keeps its own `main` (SlateDB event store, AS4 runtime); every
other service runs on `mako_service::run`.

---

## Deployment

All services are available as multi-stage Docker images built with `cargo-chef`:

```bash
# Single all-in-one daemon (makod only)
docker pull ghcr.io/hupe1980/mako-makod:latest

# Every service and the Desk on the released images, seeded — one port, :8000
git clone https://github.com/hupe1980/mako
cd mako
just demo
```

See the [Getting Started](@/docs/guide/getting-started.md) guide for the full deployment walkthrough.
