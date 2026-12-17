# mako-wim

[![Crates.io](https://img.shields.io/crates/v/mako-wim?label=mako-wim&color=f59e0b&logo=rust)](https://crates.io/crates/mako-wim)

The WiM processes — Wechselprozesse im Messwesen — for Strom and Gas as pure
`mako-engine` workflows: MSB-Wechsel, Geräteübernahme, Messlokationsänderung,
Ersteinbau iMS, Preisanfrage and Preisliste, ESA Wertebestellung,
Störungsmeldung (INSRPT) and the MSB-Rechnung. `WimModule` registers 15
workflows and covers both Sparten; there is no separate Gas module. The crate
does no I/O and parses no EDIFACT; the host (`makod`) builds each command at the
transport boundary. For ESA price requests and orders, `consent::gate_outbound`
returns `OutboundConsentError::Denied` or `Unavailable` unless consent is active.

`StoerungsmeldungCommand::DispatchAntwort` requires `Some(Messtechnik)` for a
Strom confirmation. The workflow refuses a missing classification before
emitting the answer or opening the Ergebnisfrist. Gas accepts `None`.

For a 55052 confirmation of a Z33 closure, `closure_includes_malo` records whether the MaLo also closes (UTILMD AHB Strom S2.1 ch. 10.4 p. 828 and S2.2 ch. 10.4 p. 801).

Pass the BGM document number, IDE transaction and UNH message reference separately to `DeviceChangeCommand::ReceiveUtilmd`. Only the UNH reference identifies the delivery.

For a Gerätewechsel, the provisional Zuordnungsbeginn from the NB anchors the Realisierungskorridor. The final Zuordnung uses the day reported by the MSBN. A positive assignment requires both dates (BK6-24-174, WiM Teil 1 chapter 2.3.2, steps 5–8, pp. 26–29).

For a Weiterverpflichtung, ORDERS 17002 opens one answer window per NB, MSBA and document number. ORDRSP 19003/19004 echoes the original number in `SG1 RFF+ON`. [ORDRSP AHB 1.1b, chapter 4.11, pp. 49–50](https://www.bdew-mako.de/api/downloadFile/12190)

When the LF ends MSB billing with ORDERS 17006, the MSB checks the end date against the Berlin day of receipt. Only the MP-ID addressed by the order can issue its answer. Under E_0209 step 2 the date must fall strictly after the cutoff (EBD 4.3, ch. 8.12.1, p. 552).

API device orders retain the requested installation date and equipment category (`iMSys`, `mME` or `mME+KME`) in separate fields.

## Example

```rust
use mako_engine::builder::EngineBuilder;
use mako_engine::event_store::InMemoryEventStore;
use mako_engine::marktrolle::DeploymentRoles;
use mako_wim::WimModule;

// EngineBuilder::new() and InMemoryEventStore need mako-engine's `testing` feature.
let ctx = EngineBuilder::new()
    .with_event_store(InMemoryEventStore::new())
    .with_deployment_roles(DeploymentRoles::msb())
    .register(Box::new(WimModule))
    .build();

assert!(ctx.registered_workflows().contains(&mako_wim::geraetewechsel::WORKFLOW_NAME));
```

For IFTSTA 21036, `RemovalNotice::reading` gives the expected MSCONS PID and receipt date when the addressed sector is known.

## What it covers

| Module | Workflow | PIDs |
|---|---|---|
| `geraetewechsel` | `wim-device-change` | UTILMD 55039/55042/55051/55168, Gas 44039/44042/44051/44168 and 44183. IFTSTA 21007/21009–21013/21015/21018/21036 retain the addressed status and its original references. |
| `commissioning` | `wim-gmsb-commissioning` | A 55168/44168 Aufforderung or confirmed self-assignment binds the equipment start to the assignment end. The incumbent’s receipt of the linked 17009 or 35001 settles the four-Werktag duty (WiM Teil 1 chapter 2.5.2, pp. 38–39; AWH WiM Gas 2.0 chapter 3.8.2, pp. 39–40). |
| `geraeteubernahme`, `geraeteubernahme_msbn` | `wim-geraeteubernahme`, `wim-geraeteubernahme-msbn` | ORDERS 17001 → ORDRSP 19001/19002, 17009 → 19015/19016; MSBA and MSBN side |
| `weiterverpflichtung` | `wim-weiterverpflichtung` | ORDERS 17002 → ORDRSP 19003/19004 (`E_0203`) |
| `technik_aenderung` | `wim-technik-aenderung` | ORDERS 17011 → ORDRSP 19005/19006, both sides, 10 WT. Identify the order with `auftrag_key(sender, receiver, dokumentennummer)`. The 19005 opens the MSB’s execution window. Field evidence settles it and an unsuccessful visit emits 21025/21027 to the Besteller (AWH Änderung der Technik V1.1, pp. 10/18). |
| `ersteinbau` | `wim-ersteinbau` | Strom iMS notice 21029. The wMSB answers the addressed BGM/CNI with 21030/21031 (`E_0233`) within three Werktage of receipt. After Eigenausbau the gMSB accepts 21027 only from the wMSB at the announced MeLo. LF and NB receive an informational copy (WiM Teil 1 Kap. 3.5.2, pp. 61–64) |
| `preisanfrage`, `preisliste` | `wim-preisanfrage`, `wim-preisliste` | REQOTE 35001/35002/35004/35005 → QUOTES 15001/15002/15004/15005. Refusals for 35002/35004/35005 use IFTSTA 21033. PRICAT 27001–27003 |
| `wertebestellung`, `esa_wertebestellung` | `wim-wertebestellung`, `esa-wertebestellung` | REQOTE 35003 → priced QUOTES 15003 or IFTSTA 21033 refusal, ORDERS 17007/17008, ORDCHG 39002, ORDRSP 19011–19014, IFTSTA 21042. `SendAngebot` uses `bindungsfrist_tage` for both the quoted duration and the ordering deadline. Follow-ups name the original BGM and its ESA/MSB pair |
| `rechnungsabwicklung` | `wim-rechnungsabwicklung` | QUOTES 15002 → ORDERS 17005 or IFTSTA 21032; ORDERS 17006 → ORDRSP 19009/19010 (8 WT) |
| `insrpt` | `wim-insrpt` | INSRPT 23001 → 23003/23004 → 23008, plus 23005 → 23009 and 23011 → 23012. Each reply names its predecessor’s SG3 DOC and matches the parties and location |
| `invoic` | `wim-invoic` | INVOIC 31009 (Strom MSB → NB, LF or ESA), 31003, 31004 (Stornorechnung); REMADV and, for a disputed 31009, COMDIS 29001 |
| `steuerungsauftrag` | `wim-steuerungsauftrag` | Steuerbefehl over the API-Webdienste Strom `controlMeasuresV1` channel |

Geräteübernahme orders expose their offer number and ordered positions (17001) or their Messlokation and device numbers (17009). The MSBN matches an ORDRSP to the original order by its document number, PID and both MSB identities (ORDRSP AHB 1.1b chapters 4.9.2 and 4.10, pp. 43–48). A redelivery keeps the original decision and deadline.

AWH WiM Gas 2.0 restates WiM Strom Teil 1 use-case for use-case, so one
workflow is parameterised by `Sparte`: only the UTILMD PID namespace, the
Antwort-Codeliste (`S_00xx` against `G_00xx`), the APERAK regime and the
Zuordnungszeitpunkt (06:00 Uhr Gastag against 00:00) differ.

Three clocks apply, all from `mako_fristen`:

| Clock | Window | Source |
|---|---|---|
| APERAK | 45 Minuten for Strom UTILMD/ORDERS | APERAK AHB 1.1 Kap. 2.4.1 |
| Antwortfrist, per PID | 55039 → 3 WT, 55042 → 5 WT, 55051 → 7 WT, 55168 → 1 WT (`antwort_frist_werktage`); the Gas twins alike | WiM Teil 1 Kap. 2.2.2 Nr. 2, 2.3.2 Nr. 2, 2.4.2 Nr. 2, 2.4.2 Nr. 4 |
| Vorlauffrist | anchored on the date the message carries (`mako_fristen::vorlauf`) | — |

The Antwortfrist is never a flat window and never the APERAK clock.

## Sources

- BNetzA BK6-24-174 Anlagen 2a/2b — WiM Strom Teil 1 und 2
- BDEW AWH WiM Gas 2.0
- BDEW AWH Prozesse zur Änderung der Technik an Lokationen V1.1
- APERAK AHB 1.1, ORDERS/ORDRSP AHB 1.1b, REQOTE AHB 1.1

Reference: [PID reference](https://hupe1980.github.io/mako/docs/regulatory/pid-reference/) ·
[Processes](https://hupe1980.github.io/mako/docs/reference/processes/) ·
API: <https://docs.rs/mako-wim>

License: MIT OR Apache-2.0
