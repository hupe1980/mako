# mako-redispatch

[![Crates.io](https://img.shields.io/crates/v/mako-redispatch?label=mako-redispatch&color=f59e0b&logo=rust)](https://crates.io/crates/mako-redispatch)

The Redispatch 2.0 workflows for German grid congestion management (§§ 13, 13a,
14 EnWG) as a `mako-engine` module. The crate re-exports `bilarem` for
Ausfallarbeit, settlement methods and BilAReM deadlines. Governed by BNetzA **BK6-23-241** (Beschluss
07.05.2026). The crate is format-agnostic: workflows see
`RedispatchDocumentKind`, and the XML itself is
[`redispatch-xml`](https://crates.io/crates/redispatch-xml)'s.

## Example

```rust
use mako_engine::builder::EngineBuilder;
use mako_engine::event_store::InMemoryEventStore;
use mako_engine::marktrolle::DeploymentRoles;
use mako_redispatch::RedispatchModule;

// EngineBuilder::new() and InMemoryEventStore need mako-engine's `testing` feature.
let ctx = EngineBuilder::new()
    .with_event_store(InMemoryEventStore::new())
    .with_deployment_roles(DeploymentRoles::nb())
    .register(Box::new(RedispatchModule))
    .build();

assert!(ctx.registered_workflows().contains(&"redispatch-aktivierung"));
```

## What it covers

| Workflow | Document type | Direction |
|---|---|---|
| `redispatch-aktivierung` | `ActivationDocument` (ACO/ACR/AAR) | ÜNB → VNB → ANB |
| `redispatch-stammdaten` | `Stammdaten` | ANB → VNB → ÜNB |
| `redispatch-planungsdaten` | `PlannedResourceScheduleDocument` | ÜNB → VNB → ANB |
| `redispatch-verfuegbarkeit` | `UnavailabilityMarketDocument` | ANB → VNB |
| `redispatch-netzengpass` | `NetworkConstraintDocument` | ÜNB ↔ VNB |
| `redispatch-kaskade` | `Kaskade` (§ 13 Abs. 2 EnWG) | ÜNB → VNB → ANB |
| `redispatch-statusanfrage` | `StatusRequest_MarketDocument` | bidirectional |
| `redispatch-kostenblatt` | `Kostenblatt` | VNB → ÜNB |

`EivModule` is the other side of the same documents — the
Einsatzverantwortliche (`eiv`), registered for a deployment that plays it:

| Workflow | Document | Direction |
|---|---|---|
| `redispatch-eiv-planungsdaten` | `PlannedResourceScheduleDocument` `A14` / `Z11` | EIV → DP |
| `redispatch-eiv-nichtbeanspruchbarkeit` | `Unavailability_MarketDocument` `A76` / `A80` | EIV → DP |
| `redispatch-eiv-stammdaten` | `Stammdaten` `Z02` | EIV → DP |
| `redispatch-eiv-kostenblatt` | `Kostenblatt` `Z05` | EIV → DP |
| `redispatch-eiv-abruf` | `ActivationDocument` `A96` in, `A41` out after a person's release | DP → EIV → DP |
| `redispatch-eiv-eingang` | `PlannedResourceScheduleDocument` `Z12`, `StatusRequest_MarketDocument` `A60` / `Z15` | ANB / DP → EIV |

Each sending ends `Bestaetigt` on an `A01` acknowledgement and in a Klärfall on
an `A02` or on none (`AcknowledgementDocument` FB 1.0g S. 11). An activation is
never answered without a person's release. `eiv::abruf_fall` decides its case
from the SR's `Status_Duldungsfall` in the EIV's acknowledged Stammdaten
(Stammdaten AWT 1.4b S. 3): a Duldungsfall goes to the BTR and owes no
Rückmeldung (ActivationDocument AWT 1.1f S. 7, S. 35); an open case is held
for a person. Which side an inbound document reaches is decided by its
`ReceiverRole` (`eiv::an_eiv_adressiert`; `eiv::an_btr_adressiert` for a
document no workflow serves), and the two modules register disjoint
workflows.

XML documents route by document type through `RedispatchRouter`; a business
acknowledgement matches the sent document’s parties, type, ID, creation time
and applicable version (AcknowledgementDocument FB 1.0g, pp. 5–9). An A41
identifies its A96 by document ID and version (ActivationDocument FB 1.1f, p. 7).
Five EDIFACT PIDs route to `redispatch-aktivierung`: MSCONS **13021**
(meteorologische Daten) and **13022** (Einzelzeitreihe Ausfallarbeit), ORDERS
**17209** (Anforderung der Ausfallarbeit), IFTSTA **21037**/**21038** (Ansicht
NB / BTR). A 13022 with `RFF+AGI` names the request or earlier series it
answers. Each IFTSTA status names its assessed MSCONS in `RFF+ACW` (MSCONS
AHB 3.2 ch. 8.5.1 p. 111, IFTSTA AHB 2.1 ch. 8 pp. 65–70). The receiver checks
each decision against its NB or BTR tree before recording the report. 13020 and 13023 are MaBiS Summenzeitreihen owned by `mako-mabis`;
the trees `E_0901`/`E_0902` live in `mako_pruefung::mabis::ausfallarbeit`.

Use `bilarem::settle` for one TR, `settle_location` for the shared connection cap and `compare` for reconciliation. The crate’s `fristen` module supplies ACK and master-data windows; `bilarem` supplies the settlement deadlines.

| Obligation | Value | Source |
|---|---|---|
| `AcknowledgementDocument` | 3 minutes, unverzüglich | AcknowledgementDocument FB 1.0g |
| Vorab-Information, Prognosemodell | 30 minutes before validity; `grid_billing::quartalswerte` measures it for the cost recognition | BilAReM Kap. 6.3.1, BK8-26-001-A Tz. 3.3 |
| Ausfallarbeit final or Dissens | end of the 3rd following month | BilAReM Kap. 6.4.3 |
| Wetterdaten of the Anlagenbetreiber | 4th Werktag of the following month | BilAReM Kap. 3.2.1 |
| Stammdaten `gueltig_ab` | ≥ 5 or ≥ 10 Werktage ahead, ≤ 2 years | Stammdaten AWT 1.4b Fn. 27/31/32/33 |
| Überführung ins Planwertmodell | ≥ 6 months' notice, only on 01.01./04./07./10. | BilAReM Kap. 2.3.2 |
| Zuordnung einer neuen SR | 5 WT before IBN if informed ≥ 10 WT ahead, else 5 WT after the information is complete | BilAReM Kap. 2.3.2 |

The activation response, the Kostenblatt submission and the Stammdaten forward
have no published Frist under BK6-23-241 (Tenorziffer 7 leaves the
Prozessbeschreibungen to the ÜNB); `fristen::Betreiberfristen` carries them as
operator configuration.

## Features

- `testing` — enables `mako-engine/testing` (in-memory stores).
- `tracing` — enables `mako-engine/tracing`.

## Sources

- BNetzA BK6-23-241 (Beschluss 07.05.2026), Anlage BilAReM
- EDI@Energy AcknowledgementDocument Formatbeschreibung 1.0g; Stammdaten AWT 1.4b
- IFTSTA AHB 2.1, PID-Übersicht 4.0

Reference: [Redispatch](https://hupe1980.github.io/mako/docs/reference/redispatch/) ·
API: <https://docs.rs/mako-redispatch>

License: MIT OR Apache-2.0
