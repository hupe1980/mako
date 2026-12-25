# mako-geli-gas

[![Crates.io](https://img.shields.io/crates/v/mako-geli-gas?label=mako-geli-gas&color=f59e0b&logo=rust)](https://crates.io/crates/mako-geli-gas)

The GeLi Gas processes of the German gas market — Lieferantenwechsel,
Stornierung, Stammdatenänderung, Geschäftsdatenanfrage, Messdaten, PARTIN Gas
and the Gas Sperrprozesse with their INVOIC 31011 — as pure `mako-engine`
workflows routed by Prüfidentifikator for the GNB, LF and MSB roles.
`GeliGasModule` registers 14 workflows. The crate does no I/O and parses no
EDIFACT; the host (`makod`) builds each command at the transport boundary.
A Strom MSB uses `geschaeftsdatenanfrage::StromMsbReplies` for Gas
Messlokation requests (ORDERS AHB 1.1b ch. 4.1.1.2, p. 10).

## Example

```rust
use mako_engine::builder::EngineBuilder;
use mako_engine::event_store::InMemoryEventStore;
use mako_engine::marktrolle::DeploymentRoles;
use mako_geli_gas::GeliGasModule;

// EngineBuilder::new() and InMemoryEventStore need mako-engine's `testing` feature.
let ctx = EngineBuilder::new()
    .with_event_store(InMemoryEventStore::new())
    .with_deployment_roles(DeploymentRoles::nb())
    .register(Box::new(GeliGasModule))
    .build();

assert!(ctx.registered_workflows().contains(&mako_geli_gas::lieferbeginn::WORKFLOW_NAME));
```

## What it covers

| Process | Workflow (`geli-gas-…`) | PIDs |
|---|---|---|
| Lieferantenwechsel, both sides of every Anfrage | `supplier-change` | UTILMD 44001–44021, incl. the GNB's Abmeldungsanfrage 44010 → 44011/44012 and the linked 44002/44037 committed on one Anmeldung |
| Lieferant side | `lf-anmeldung` | sends 44001/44004/44016, receives 44002/44003 · 44005/44006 · 44017/44018 |
| Informationsmeldungen um den Lieferbeginn | `zuordnungsmeldung` | 44036–44038, one-way |
| Stornierung | The GNB or Altlieferant decides 44022 on the addressed 44001, 44004 or 44016. The sending supplier applies 44023/44024 to its original request. | 44022 → 44023/44024 |
| Stammdatenänderung | `stammdatenaenderung` | 44109–44182. G8–G10 inquiry answers must match the issued transaction, addressed parties, Meldepunkt, dates and decision column. |
| Geschäftsdatenanfrage | `geschaeftsdatenanfrage` | ORDERS 17101/17126 → UTILMD 44035/44060 or ORDRSP 19101 |
| Datenabruf | `datenabruf` | ORDERS 17103/17104, ORDRSP 19103/19104 |
| Messdaten | `mscons` | MSCONS 13002/13007/13008/13009 |
| Sperrung / Entsperrung | `sperrung-nb`, `sperrung-lf`, `sperrung-msb` | ORDERS 17115–17117, ORDCHG 39000/39001, ORDRSP 19116–19119/19128/19129, IFTSTA 21039 |
| Rechnung sonstige Leistung | `sperrprozesse-invoic` | INVOIC 31011, GNB → LF |
| Kommunikationsdaten | `partin` | PARTIN 37008–37014 |

Message acknowledgements and business answers have separate deadlines.

| Clock | Window | Source |
|---|---|---|
| CONTRL | 6 Stunden | CONTRL AHB 1.0 Kap. 1.2 |
| APERAK | nächster Werktag 12 Uhr (Folgeprozess), 3 Werktage (Initialprozess) — Verarbeitbarkeitsfehlermeldung only | APERAK AHB 1.1 Kap. 2.3.1 |
| Lieferantenwechsel answer | 4 / 3 / 2 Werktage per Prüfidentifikator | GeLi Gas 3.0 Kap. 3.1–3.3 |
| Geschäftsdatenanfrage answer | within 10 Werktage of receipt | GeLi Gas 3.0 Kap. 4.4, S. 14 |

For a Lieferantenwechsel, the supplier registers the Marktlokation at least 10
Werktage before supply starts (GeLi Gas 3.0 Kap. 3.2.3, S. 8). The Gas Sperrprozesse follow the BDEW-AWH
Sperrprozesse Gas V1.0 (22.09.2022).

## Sources

- BNetzA BK7-24-01-009 — GeLi Gas 3.0 (Beschluss 12.09.2025, Tenor ab 01.01.2026)
- BDEW/VKU/GEODE/FNB Gas AWH GeLi Gas V1.2 (gültig ab 01.04.2026)
- BDEW-AWH Sperrprozesse Gas V1.0 (22.09.2022, applied from 01.10.2023)
- UTILMD AHB Gas 1.1 / 1.2, APERAK AHB 1.1, CONTRL AHB 1.0

Reference: [PID reference](https://hupe1980.github.io/mako/docs/regulatory/pid-reference/) ·
[Processes](https://hupe1980.github.io/mako/docs/reference/processes/) ·
API: <https://docs.rs/mako-geli-gas>

License: MIT OR Apache-2.0
