# mako ⚡

[![CI](https://github.com/hupe1980/mako/actions/workflows/ci.yml/badge.svg)](https://github.com/hupe1980/mako/actions/workflows/ci.yml)
[![License](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue)](./LICENSE-MIT)
[![Rust](https://img.shields.io/badge/rust-1.95+-orange?logo=rust)](https://www.rust-lang.org/)
[![BDEW](https://img.shields.io/badge/BDEW-EDI%40Energy-green)](https://www.edi-energy.de/)
[![Container](https://img.shields.io/badge/ghcr.io-mako--makod-blue?logo=docker)](https://github.com/hupe1980/mako/pkgs/container/mako-makod)

> **Experimental.** These are pre-1.0 releases. APIs can change. Test with your counterparties before production use.

**mako is open-source software for German electricity and gas market communication (MaKo) and settlement.**
Validate EDIFACT against BDEW profiles, trace supplier switches in mako Desk and reconcile Redispatch Ausfallarbeit by quarter hour. Build a daemon with the [mako-service SDK](https://hupe1980.github.io/mako/docs/guide/custom-service/).

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="site/content/docs/guide/desk/freigaben-dark.png">
    <img alt="mako Desk: a Freigabe with the assistant's checked proposal taken into the decision form, unsent" src="site/content/docs/guide/desk/freigaben-light.png" width="860">
  </picture>
  <br>
  <sub>mako Desk — the assistant's proposal waits on the Freigabe; <kbd>U</kbd> fills the form, a person checks it and sends.</sub>
</p>

| Layer | What it is |
|---|---|
| **Protocol** | `edi-energy`, `dvgw-edi`, `redispatch-xml`, `hydrogen-market-messages` formats · `mako-engine` runtime · `makod` — 85 workflows over 494 Prüfidentifikatoren, AS4 with mutual TLS and receipt-based deadlines |
| **Market data** | `mako-markt` · `marktd` hub: master data, registries, Referenzreihen, durable CloudEvents fan-out |
| **Settlement & billing** | Grid charges and Redispatch (`netzbilanzd`), [EEG and KWKG feed-in settlement](https://hupe1980.github.io/mako/docs/services/einsd/) (`einsd`), and retail billing (`billingd`), also for [district heating and water](https://hupe1980.github.io/mako/docs/reference/heat-and-water/): indexed heat price clauses, CO₂ statements and the split wastewater fee |
| **Customer** | `vertragd` contracts and online Vertragsschluss · `productd` catalogue · `accountingd` ledger · `outputd` documents · `portald` portal |
| **Agents** | 11 of the 14 services expose an MCP server — **217 tools**; `agentd` is the governed consumer: 30 specialists on [agentplane](https://github.com/hupe1980/agentplane), with read-only grants checked against live MCP hints and authority levels at startup |
| **Validator** | [Validate EDIFACT locally](https://hupe1980.github.io/mako/validator/) from text or a gzip file. Look up [Antwortcodes](https://hupe1980.github.io/mako/validator/codes/), calculate [Fristen](https://hupe1980.github.io/mako/validator/fristen/), verify [identifiers](https://hupe1980.github.io/mako/validator/ids/) or use the [energy calculators](https://hupe1980.github.io/mako/tools/). |
| **Desk** | [`desk/`](desk/) — one inbox per Rolle, resumable Anmeldungen worklists, shareable Klärfälle and Freigaben linked to their exact processes ([guide](https://hupe1980.github.io/mako/docs/guide/desk/)) |
| **Testing** | [`makotest`](makotest/) — Python toolkit on the same Rust core, with answering counterparties, a `pytest` plugin and offline capture reconciliation and a Strom NB rehearsal through makod’s local capture store · [`mako-conformance`](tools/mako-conformance/) — checks a replacement for vertragd and exports a scoped acceptance verdict with missing evidence ([guide](https://hupe1980.github.io/mako/docs/guide/replace-a-service/)) |

## Quick start

One command to the whole estate, seeded — Rust via `rustup`,
[`just`](https://github.com/casey/just), Docker for PostgreSQL, Node for the
Desk:

```bash
git clone https://github.com/hupe1980/mako.git && cd mako
just doctor        # what this machine still needs, each miss with its fix
just dev           # PostgreSQL in Docker, every service on this machine, the Desk on :5173
```

`just dev` builds the services, starts them with the configurations in
`deploy/demo/` and seeds the fictional **Stadtwerke Musterstadt** through the public
APIs. Run `just seed --verify` to check the supplier switch, invoice, EEG payment
and disputed Gas network invoice. Ctrl-C preserves the data. `just dev-down` removes it.

| Command | What it does |
|---|---|
| `just demo` | The released images of every service and the Desk in Docker, seeded — no Rust; <http://localhost:8000> |
| `just token lf` | A persona's token (`nb`, `lf`, `admin`, `agent`) for `curl`, judged by the same Cedar policies |
| `just listen` | Every CloudEvent of the running estate, signature verified, as it arrives |
| `just dev-ui` | The Desk on its recorded answers — Node only |

Follow [Getting Started](https://hupe1980.github.io/mako/docs/guide/getting-started/) to open the Desk and inspect a case.

- **Restore a supplier close.** Run `just recovery-drill` to recover an invoice and its credit, then verify whether a pending delivery can resume. [Recovery guide](https://hupe1980.github.io/mako/docs/reference/recovery/)
- **Check a held supplier switch.** Open the approved Freigabe for command handoff and its Klärfall for the applicant’s and incumbent’s receipt evidence. [Operator guide](https://hupe1980.github.io/mako/docs/services/processd/#approved-strom-notices)
- **Answer an iMS Vorabinformation.** When several announcements share a Messlokation, copy the matching entry from `open_references` into `market_reference`. Only the wMSB answers. [Operator guide](https://hupe1980.github.io/mako/docs/services/makod/#answer-an-ims-vorabinformation)
- **Check a German electricity schedule.** Run `makod fahrplan` to verify a nomination and render an offline ESS 2.3 schedule. [Fahrplan guide](https://hupe1980.github.io/mako/docs/reference/schedules/)
- **Review a shadow cohort.** Rehearse a captured Anmeldung offline, inspect unassessed messages and record an NB decision in the Desk. [Operator guide](https://hupe1980.github.io/mako/docs/services/processd/#isolated-shadow-review)

## Architecture

```mermaid
flowchart LR
    subgraph Market["Regulated market"]
        MP["Counterparty MSH<br/>(NB · LF · MSB · ÜNB · BIKO)"]
    end

    subgraph Edge["People & front ends"]
        DESK["Desk<br/>one inbox per Rolle"]
        SHOP["Shop · CRM · sales platform"]
        BROWSER["Validator in the browser<br/>edi-energy as WebAssembly"]
    end

    subgraph Transport["Transport & process"]
        MAKOD["makod<br/>AS4 mTLS · sign+encrypt<br/>signed receipts · PID router"]
        PROCESSD["processd<br/>Entscheidungsbäume · KPIs<br/>Sperrauftrag queue"]
        MARKTD["marktd<br/>master data · Referenzreihen"]
    end

    subgraph Settlement["Settlement & billing"]
        EDMD["edmd<br/>meter data · § 60 Abs. 1 MsbG"]
        NETZB["netzbilanzd<br/>NNE · MMM · MaBiS 13003"]
        EINSD["einsd<br/>EEG/KWKG"]
        BILLINGD["billingd<br/>retail billing"]
        INVOICD["invoicd<br/>INVOIC checking"]
        PRODUCTD["productd<br/>catalogue · Endkunden-Angebote"]
    end

    subgraph Business["Customer & operations"]
        VERTRAGD["vertragd<br/>contracts · Bestellnachweis<br/>Widerruf"]
        ACCOUNTINGD["accountingd<br/>FI-CA ledger"]
        OUTPUTD["outputd<br/>documents + delivery"]
        PORTALD["portald<br/>customer portal"]
        AGENTD["agentd<br/>30 specialists"]
        ERP["ERP / operator systems"]
    end

    MP <-->|"AS4/ebMS3 · EDIFACT"| MAKOD
    BROWSER -.-|"same validator"| MAKOD
    SHOP -->|"Angebot · Bestellung"| PRODUCTD
    PRODUCTD --> VERTRAGD
    VERTRAGD -.->|"de.mako.vertrag.*"| SHOP
    MAKOD --> PROCESSD --> MARKTD
    MARKTD --> EDMD --> NETZB & EINSD & BILLINGD
    MAKOD --> INVOICD
    VERTRAGD --> BILLINGD
    BILLINGD --> ACCOUNTINGD
    BILLINGD & VERTRAGD --> OUTPUTD
    EDMD & VERTRAGD --> PORTALD
    MARKTD -.->|"de.mako.engine.*"| PROCESSD
    MAKOD & BILLINGD & EDMD -.->|"CloudEvents"| AGENTD
    DESK -->|"MCP · Freigaben"| PROCESSD
    AGENTD -.->|"de.mako.agent.decision.made"| ERP
    ACCOUNTINGD --> ERP
```

## Crates

Each crate's README carries its scope, PIDs and regulatory sources.

| Crate | Purpose |
|---|---|
| [`edi-energy`](crates/edi-energy/) | Parse, validate and build all 17 EDI@Energy EDIFACT message types; dated profiles with source PDF digests and checked PID, code and data-element assignments |
| [`dvgw-edi`](crates/dvgw-edi/) | DVGW gas transport — ALOCAT, NOMINT, NOMRES, SSQNOT |
| [`hydrogen-market-messages`](crates/hydrogen-market-messages/) | German hydrogen market JSON · v0.9 readers for continuous and post-monthly balances and balancing group lists |
| [`redispatch-xml`](crates/redispatch-xml/) | Redispatch 2.0 XML — the nine CIM document types |
| [`energy-api`](crates/energy-api/) | BDEW API-Webdienste Strom — REST/WebSocket client and Axum server |
| [`mako-as4`](crates/mako-as4/) | BDEW AS4-Profil over `asx` — mutual TLS, sign, encrypt, signed receipts, part properties |
| [`mako-engine`](crates/mako-engine/) | Event-sourced runtime — `Workflow`, `Process`, event store, outbox, deadlines |
| [`mako-fristen`](crates/mako-fristen/) | Berlin business dates, the MaKo holiday calendar, sourced Fristen and the first reachable date for a new request |
| [`mako-markt`](crates/mako-markt/) | Master data — 101 active `rubo4e::current` types behind one gate, validated identifiers, the Referenzreihen catalogue |
| [`mako-gpke`](crates/mako-gpke/) | GPKE Strom — Lieferantenwechsel, Stammdatenänderung, Sperrung, PARTIN, INVOIC |
| [`mako-geli-gas`](crates/mako-geli-gas/) | GeLi Gas — Lieferantenwechsel Gas with atomic confirmation and incumbent notice, Stammdatenänderung, Sperrprozesse |
| [`mako-wim`](crates/mako-wim/) | WiM, Strom and Gas — MSB-Wechsel, Geräteübernahme, Preisanfrage, INSRPT, ESA |
| [`mako-mabis`](crates/mako-mabis/) | MaBiS Strom — Summenzeitreihen, Clearinglisten, Zuordnungsermächtigungen, the BKV's share |
| [`mako-gabi-gas`](crates/mako-gabi-gas/) | GaBi Gas — allocation, nomination, MMM and capacity invoices |
| [`mako-emob`](crates/mako-emob/) | NZR-EMob Modell 2 — the virtual Bilanzierungsgebiet |
| [`mako-redispatch`](crates/mako-redispatch/) | Redispatch 2.0 workflows — §§ 13, 13a, 14 EnWG |
| [`mako-nbw`](crates/mako-nbw/) | Netzbetreiberwechsel (§ 46 EnWG) — sequences the other crates' Use-Cases, owns no PID |
| [`mako-pruefung`](crates/mako-pruefung/) | The BDEW Entscheidungsbäume — NB, LF, MSB, ESA, MaBiS and NZR-EMob answer rules |
| [`mako-invoic`](crates/mako-invoic/) | The INVOIC settle/dispute state machine |
| [`invoic-checker`](crates/invoic-checker/) | INVOIC plausibility pipeline and its REMADV codes |
| [`grid-billing`](crates/grid-billing/) | Grid settlement — NNE, KA, MMM, MSB, AWH Gas, each position with its legal reference |
| [`eeg-billing`](crates/eeg-billing/) | EEG/KWKG feed-in settlement |
| [`mako-messkonzept`](crates/mako-messkonzept/) | The Messkonzept of a Netzanschluss — the Lokationen its devices require, the decisions with their euros and sources, the match against a Netzbetreiber's catalogue |
| [`energy-billing`](crates/energy-billing/) | Retail billing — 13 product kinds, § 41a dynamic tariffs, EN 16931 |
| [`mako-service`](crates/mako-service/) | [Build a custom service](https://hupe1980.github.io/mako/docs/guide/custom-service/) with config, probes, policy, OIDC, Cedar, MCP and a transactional outbox |
| [`mako-events`](crates/mako-events/) | The CloudEvents type catalogue, one `pub const` per type |

## Services

Set `MAKO_OPERATIONS_ADDR` per process (for example `127.0.0.1:9101`) for a
stable scrape target. The default binds a free loopback port and logs the
address. Keep `/livez`, `/readyz` and `/metrics` on a private network.
The API serves `/health/live` and `/health/ready`.

Find routes, configuration and deployment details in the service guides.
The API and event catalogs list the HTTP operations and the schemas used by webhook subscribers.
[Service guides](https://hupe1980.github.io/mako/docs/services/) · [HTTP APIs](https://hupe1980.github.io/mako/docs/reference/api/) · [Event schemas](https://hupe1980.github.io/mako/docs/reference/events/)

| Service | Port | Role | Purpose |
|---|---|---|---|
| [`makod`](services/makod/) | `:8080` · `:4080` · `:8090` | All | Protocol daemon — 85 workflows over 494 Prüfidentifikatoren, AS4 · REST · iMS |
| [`marktd`](services/marktd/) | `:8180` | All | Market data hub — MaLo/MeLo, Versorgungsstatus, registries, Zuordnungsermächtigungen, Referenzreihen, CloudEvents fan-out |
| [`processd`](services/processd/) | `:8580` | NB · LF · MSB | Answers the Entscheidungsbäume and escalates what it cannot decide; process KPIs, Fristen, the § 7a Abs. 5 EnWG report, the Sperrauftrag queue |
| [`edmd`](services/edmd/) | `:8380` | All | Energy data management — MSCONS, Zählerstandsgang, quality scoring, Ablesesteuerung, tiered store · 19 MCP tools |
| [`vertragd`](services/vertragd/) | `:9780` | LF · MSB | Contracts and customers — online Vertragsschluss with its Bestellnachweis, Widerruf, every contract with a Kunde on one side · 22 MCP tools |
| [`productd`](services/productd/) | `:9080` | LF | Product catalogue — 14 categories (13 billable kinds and Bundle), Endkunden-Angebote, EPEX and BEHG price series · 16 MCP tools |
| [`netzbilanzd`](services/netzbilanzd/) | `:8680` | NB · ÜNB · BKV | Grid settlement — NNE, KA, MMM, MSB, AWH and the MaBiS Summenzeitreihen; reviews imported H₂ BKV balances and issues the INVOIC · 15 MCP tools |
| [`einsd`](services/einsd/) | `:9180` | NB · LF | Einspeiser registry and EEG/KWKG settlement · 20 MCP tools + 6 prompts |
| [`invoicd`](services/invoicd/) | `:8280` | LF | INVOIC plausibility from the original receipt and the REMADV/COMDIS lifecycle · 11 MCP tools |
| [`billingd`](services/billingd/) | `:9280` | LF | Energy rating and retail invoicing, issuer-scoped billing watch and recovery, EN 16931, Abschlagspläne · 18 MCP tools |
| [`accountingd`](services/accountingd/) | `:9380` | LF | Massenkontokorrent — tamper-evident double-entry ledger, SEPA, Mahnwesen |
| [`outputd`](services/outputd/) | `:9880` | — | Customer documents and their delivery, addressed by `[policy] anrede` |
| [`portald`](services/portald/) | `:9480` | LF | Customer portal gateway and the § 41 EnWG self-service writes |
| [`agentd`](services/agentd/) | `:9580` | All | Advisory agent plane — 30 specialists over the MCP tools, journaled and human-gated |

## Use a crate

```bash
cargo add edi-energy time
```

```rust
use edi_energy::{parse, EdiEnergyMessage};

let msg = parse(&std::fs::read("message.edi")?)?;
let on = time::Date::from_calendar_date(2026, time::Month::October, 1)?;
let report = msg.validate_on_date(on)?;
println!("receiver valid: {}, sendable: {}", report.is_valid(), report.is_sendable());
```

```rust
use mako_engine::{builder::EngineBuilder, event_store::InMemoryEventStore, process::RunOptions};
use mako_gpke::lf_anmeldung::GpkeLfAnmeldungWorkflow;

let ctx = EngineBuilder::new().with_event_store(InMemoryEventStore::new()).build();
let tenant = mako_engine::ids::TenantId::new();        // `define_id!` newtype
let process = ctx.spawn::<GpkeLfAnmeldungWorkflow>(tenant, wf_id);
process.run(initiate_cmd, RunOptions::system()).await?;
let state = process.state().await?;     // replayed from the stored events
```

```rust
use mako_markt::domain::{MaloId, MarktpartnerId, nad_agency_code};

let malo = MaloId::new("51238696012")?;               // check digit verified
let mp: MarktpartnerId = "9900357000004".parse()?;
assert_eq!(nad_agency_code(&mp), "293");               // BDEW-Codenummer
```

```rust
use dvgw_edi::DvgwPlatform;

let msg = DvgwPlatform::default().parse(edi_bytes)?;   // identity from BGM DE 1001
println!("{:?} {:?}", msg.gas_day(), msg.process_key());
```

```rust
use redispatch_xml::parse_and_validate;

let doc = parse_and_validate(xml_bytes)?;              // XSD + semantic rules
println!("{} from {}", doc.mrid(), doc.sender_id());
```

The
[Reference](https://hupe1980.github.io/mako/docs/reference/) covers parsing,
validation, builders, AS4, DVGW and Redispatch; feature flags are in each
crate's README.

## Develop

```bash
just            # every recipe, by group
just check      # cargo check, all targets and features
just test       # the whole suite (cargo-nextest when installed)
just test-word-profiles  # compare every profile with its local BDEW Word edition
just test-histories  # replay each workflow on the in-memory store and SlateDB
just test-db    # the real-PostgreSQL suites (testcontainers, needs Docker)
just ci > ci.log 2>&1; echo EXIT:$?   # the gate — a pipe would hide the exit code
```

See [CONTRIBUTING.md](./CONTRIBUTING.md) for the build and test workflow and
[AGENTS.md](./AGENTS.md) for domain conventions. To regenerate BDEW profiles,
use the [profile import guide](https://hupe1980.github.io/mako/docs/compliance/annual-release-workflow/).

## Documentation

[hupe1980.github.io/mako](https://hupe1980.github.io/mako/) — source under
[`site/`](./site), built with [Zola](https://www.getzola.org/); `just site-serve`
serves it locally with live reload.

| Section | What's inside |
|---|---|
| [Guide](https://hupe1980.github.io/mako/docs/guide/) | Start the estate, set up a deployment, use the Desk, replace a service |
| [Architecture](https://hupe1980.github.io/mako/docs/architecture/) | Engine, domain model, deadlines, ERP integration |
| [Reference](https://hupe1980.github.io/mako/docs/reference/) | Parsing, validation, builders, process catalogue, AS4, operator policy, the HTTP APIs, the event catalog, `makotest` |
| [Services](https://hupe1980.github.io/mako/docs/services/) | One operator guide per daemon |
| [Regulatory](https://hupe1980.github.io/mako/docs/regulatory/) | Festlegungen and the Prüfidentifikator catalogue |
| [Release & Compliance](https://hupe1980.github.io/mako/docs/compliance/) | [Rehearse a Formatwechsel on a local interchange](https://hupe1980.github.io/mako/docs/compliance/annual-release-workflow/#rehearse-a-published-change-locally), release contents and licences |
| [docs.rs](https://docs.rs/edi-energy) | Rustdoc for the published crates |

## Releases

A tag `vX.Y.Z` publishes the crates to crates.io and the `makotest` wheels to
PyPI (Trusted Publishing), pushes one image per service to
`ghcr.io/hupe1980/mako-<service>`, and attaches the evidence pack, a CycloneDX 1.6
SBOM per service binary and the VEX document to the GitHub Release. Every image
and binary carries build-provenance and SBOM attestations:

```bash
gh attestation verify oci://ghcr.io/hupe1980/mako-makod:X.Y.Z --repo hupe1980/mako
```

See [What a release carries](https://hupe1980.github.io/mako/docs/compliance/release-lifecycle/#what-a-release-carries),
[CHANGELOG.md](./CHANGELOG.md) and [SECURITY.md](./SECURITY.md); the threats
and the control answering each are in [THREAT_MODEL.md](./THREAT_MODEL.md).

## Contributing

Contributions are welcome; open an issue before a large change, and run
`just ci` before a pull request.

## License

Licensed under either of [MIT](./LICENSE-MIT) or
[Apache 2.0](./LICENSE-APACHE), at your option.

## Related crates

- [edifact](https://crates.io/crates/edifact) — the EDIFACT parser underneath `edi-energy`
- [asx](https://crates.io/crates/asx) — AS4/ebMS3 transport with mutual TLS, used by `makod`
- [rubo4e](https://crates.io/crates/rubo4e) — BO4E business objects and validated market identifiers
- [metering](https://crates.io/crates/metering) and [meterstore](https://crates.io/crates/meterstore) — the domain and storage contracts behind `edmd`. Settlement reads retain their register and origin, and a sharing credit requires every quarter of the billed period
- [doubleentry](https://crates.io/crates/doubleentry) — the ledger beneath `accountingd`
- [billing](https://crates.io/crates/billing) — the EN 16931 tariff and invoicing engine under the settlement crates
- [SlateDB](https://slatedb.io/) — embedded storage behind `mako-engine`

## Part of the Open Utility Stack

mako is the platform for the energy vertical: market communication, contracts and
settlement in the [Open Utility Stack](https://hupe1980.github.io/open-utility-stack/),
open source for energy, e-mobility and telco. Its services are a reference implementation:
run them as they are, or build your own on `mako-events`, `mako-service` and the protocol
crates above. It speaks the stack's role contracts (`order@1`, `product-lifecycle@1`,
`rated-charge@1`, `bill-section@1`, `erasure@1`), so any system that speaks them can work
beside it or take its place. See the
[platforms](https://hupe1980.github.io/open-utility-stack/docs/platforms/) and the
[contracts](https://hupe1980.github.io/open-utility-stack/docs/contracts/).

## Sister projects

- [emob](https://hupe1980.github.io/emob/) — open-source charging operations: CSMS and eMSP back office, OCPP 2.1, OCPI 2.3.0, Eichrecht. mako covers the market side of e-mobility (`mako-emob`, NZR-EMob Modell 2).
- [hems](https://hupe1980.github.io/ems/docs/household/) — open-source home energy management: § 14a, § 9 EEG, MiSpeL. mako holds the § 14a module on the contract and prices its Netzentgelt reduction.
