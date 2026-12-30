# mako-pruefung

[![Crates.io](https://img.shields.io/crates/v/mako-pruefung?label=mako-pruefung&color=f59e0b&logo=rust)](https://crates.io/crates/mako-pruefung)

The BDEW Entscheidungsbäume as a library: which answer a German energy market
participant owes on an inbound message. Each tree in *Entscheidungsbaum-Diagramme
und Codelisten* 4.3 names a prüfende Rolle, walks numbered Prüfschritte and
lands on a code from its own Codeliste; this crate makes them executable.
`mako-fristen` says *when* to answer, `mako-pruefung` says *what*. No I/O, no
clock, no async.

Use `answer_trees()` to list outbound PIDs and decision trees for the enabled roles. Invoice checks use `rechnung::FAMILIEN` for COMDIS and REMADV. MaBiS uses `mabis::codes::SERIES_ASSESSMENTS`. The edition audit checks the combined inventory against an independent reply list.

- For 19009 and 19010 the LF contributes `E_0206` and the MSB contributes `E_0209`. A build with both roles lists each PID once with both trees. The NB contributes the Stammdaten refusal 19101 and the MSB contributes the Werte refusal 19102 (ORDRSP AHB 1.1a, ch. 4.1.2, 4.1.3 and 4.14, pp. 7, 10 and 68, and 1.1b, same chapters, pp. 8, 10 and 59).
- For a failed Messlokationsänderung, the MSB reports `E_0286` to the LF on 21025 or the NB on 21027 (IFTSTA AHB 2.0h ch. 6.5 pp. 42–43 and 2.1 ch. 6.4 pp. 26–27).
- The Netzbetreiber answers a Sperrauftrag from `E_0470` (Strom) or `E_1000` (Gas), an Entsperrauftrag from `E_0497` or `E_1004`, and a Stornierung of either from `E_0468` or `E_1006` (EBD 4.3 Kap. 6.12.1, 6.13.1, 6.14.1, 18.2.1, 18.3.1 and 18.4.1).
- It reports the outcome of a Sperrung from `E_0472` or `E_1003`, of an Entsperrung from `E_0499` or `E_1005`, and the Messstellenbetreiber's refusal from `E_0501` or `E_1002` (EBD 4.3 Kap. 6.12.4, 18.2.4, 6.13.2, 18.3.2, 6.12.3 and 18.2.3).
- For 19118 and 19119 the MSB selects `E_0488` for Strom and `E_1001` for Gas (ORDRSP AHB 1.1a, ch. 4.3.1, p. 21 and 1.1b, ch. 4.3.1, p. 18).
- For a GPKE Lieferbeginn the NB confirms with `E_0623`. A refusal can also carry the direct refusal tree `E_0622` or restate the displaced supplier’s `E_0624` decision.
- For a new consuming or generating Marktlokation, the NB uses `E_0608` for both confirmation and refusal.
- The incumbent LF answers a Kündigung using `E_0614` and an assignment termination inquiry using `E_0624`. The Ersatz-/Grundversorger answers a registration using `E_0615`.

Invoice tree lookup takes the recipient’s sector. For shared PIDs 31001–31003, only an established Strom sector selects the Strom decision tree. For WiM 31003, look up an invoice refusal under `E_0259` and a cancellation refusal under `E_0261`.

A Netzbetreiber's COMDIS 29001 upholds a refused invoice with a code from `S_0109` (Netznutzung Strom, tree `E_0452`, EBD 4.3 Kap. 6.10.4, S. 157–159), `G_0089` (Netznutzung Gas, tree `E_3035`, Kap. 13.22.2.1, S. 760–762), `E_0504` (sonstige Leistung Strom, Kap. 6.11.2, S. 229–235) or `E_1008` (sonstige Leistung, Sperrprozesse Gas, Kap. 18.1.2, S. 802–806) — the four NB → LF lists of COMDIS AHB 1.0h Kap. 9, S. 8. `codes::lies` reads the code under the list DE 1082 carries, and `codes::korrektheit_vorbedingung` states which refusal of the previous REMADV an `S_0109` or `G_0089` code answers. The catalogue reads such an answer; no walk decides one.

## Example

```rust
use mako_pruefung::codes;

// A code has no meaning without its tree: A02 is two different answers here.
let gpke_abmeldung = codes::lookup("E_0607", "A02").expect("published code");
let gpke_anmeldung = codes::lookup("E_0622", "A02").expect("published code");
assert_ne!(gpke_abmeldung.bedeutung, gpke_anmeldung.bedeutung);

// The code's published Cluster picks the answer PID — never a separate bool.
println!("{} → {:?}", gpke_abmeldung.bedeutung, gpke_abmeldung.cluster);
```

The walks — `nb::evaluate`, `lf::pruefe_beendigung_zuordnung`, `msb::…`,
`esa::…`, `rechnung::…`, `mabis::…`, `emob::…` — take the message's facts plus
the caller's records and return a decision carrying its code and tree. The
Anmeldung walk (`E_0622`), for one, refuses a missing Zuordnungsermächtigung at
Prüfschritt 60 with `A05` and at 260 with `A25`. For a BKV deactivation
(`ZQ7`), the LF supplies the last covered day of the matching grant. An
unknown or conflicting end date sends the case to review. With that evidence,
the fifth Werktag of the final covered month is inclusive (EBD 4.3 ch. 6.4.1,
pp. 61–65, steps 120/600; MaBiS ch. 10.3.1–2, pp. 122–123).

## What it covers

| Module | Prüfende Rolle | Trees |
|---|---|---|
| `nb` | Netzbetreiber | Anmeldung `E_0622` → `E_0623`, Gas `E_3005` → `E_3007`; Abmeldung `E_0607` / `E_3019`; Neuanlage `E_0608` |
| `lf` | Lieferant | `E_0609`/`E_3002`, `E_0624`/`E_3020`, `E_0614`/`E_3001`, `E_0615`/`E_3008`; Strom `E_0603`–`E_0606` |
| `msb` | MSB and NB | `E_0200`–`E_0203`, Ersteinbau `E_0233`, Änderung der Technik `E_0249`/`E_0250`, `E_0278`/`E_0279`, `E_0281`, `E_0283`, `E_0286` |
| `esa` | MSB (Bestellung) | Wertebestellung `E_0252`, `E_0254`, `E_0256`, `E_0257` |
| `codes` (individual MMM) | LF | `E_0801`, wire codelist `GS_002` for 31005/31006 in Strom and Gas (EBD 4.3 ch. 11.2.1, pp. 697–700) |
| `rechnung` (ungated) | ESA, LF and NB | one invoice walk: `E_0264`–`E_0267` (ESA), `E_0270`–`E_0277` (Preisblatt B ↔ LF / NB) |
| `emob` | NB (VNB) and LF | NZR-EMob / Modell 2, `E_0510`–`E_0513` |
| `mabis` | NB, LF and BKV | MaBiS decisions and the NB/BTR Redispatch wire codes in `mabis::codes::MABIS_TREES` |

Rules the crate keeps:

- **Resolve within the tree.** `codes::lookup(ebd, code)`; Strom and Gas use
  disjoint alphabets, and `E_0622`'s two Strom branches share no code.
- **Never guess.** A Prüfschritt the caller's records cannot answer
  (`Bekannt::Unbekannt`) escalates naming that Prüfschritt.
- **More than two outcomes.** `Cluster` has eight variants: besides
  `Zustimmung`/`Ablehnung`, an `Abweisung` was refused before it was assessed
  and its Prüfmitteilung is not forwarded (MaBiS Kap. 9.8.2 Nr. 2), and list,
  Reklamation and `E_0595` clusters sit off the agreement axis. `E_0608` can
  also answer `Vertagen`.
- These codes travel in `SG4 STS+E01` (UTILMD) or `AJT` (REMADV, ORDRSP); they
  are not ERC codes.

`cargo xtask validate-ebd-codes` checks the compiled answer catalogues against
the mirrored BDEW decision tables, including the Gas registration and
Ersatzversorgung refusals in EBD 4.3 ch. 13.6.4 and 13.7.1, pp. 725–730.

For a configuration request (35004), look up a 21033 refusal in `E_0524` for the NB or `E_0531` for the LF. A priced 15004 is the positive answer (EBD 4.3 chapters 6.29.1 and 6.30.1, pp. 321–322 and 330–331).

## Features

Each feature compiles only its own trees, so a role-gated build cannot answer
as a role it was not built for and a misconfiguration fails closed. All are on
by default.

| Feature | Trees |
|---|---|
| `role-nb` | `nb` |
| `role-lf` | `lf` |
| `role-msb` | `msb`; implies `role-esa` |
| `role-esa` | `esa`, without the Messstellenbetrieb trees |
| `role-mabis` | `mabis`, both NB and LF sides |
| `role-emob` | `emob`; a full Modell-2 deployment also needs `role-mabis` |

## Sources

- BDEW Entscheidungsbaum-Diagramme und Codelisten 4.3
- BK6-24-174 (GPKE, WiM Strom, MaBiS Anlage 3); BK7-24-01-009 (GeLi Gas)

Operator reference: [processd](https://hupe1980.github.io/mako/docs/services/processd/) ·
API: <https://docs.rs/mako-pruefung>

License: MIT OR Apache-2.0
