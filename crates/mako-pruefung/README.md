# mako-pruefung

[![Crates.io](https://img.shields.io/crates/v/mako-pruefung?label=mako-pruefung&color=f59e0b&logo=rust)](https://crates.io/crates/mako-pruefung)

The BDEW Entscheidungsbäume as a library: which answer a German energy market
participant owes on an inbound message. Each tree in *Entscheidungsbaum-Diagramme
und Codelisten* 4.3 names a prüfende Rolle, walks numbered Prüfschritte and
lands on a code from its own Codeliste; this crate makes them executable.
`mako-fristen` says *when* to answer, `mako-pruefung` says *what*. No I/O, no
clock, no async.

Use `answer_trees()` to enumerate the answer PIDs and decision trees for Modell 2 (`role-emob`), iMS-Ersteinbau and price-request refusals (`role-msb`), ESA order and cancellation replies 19011–19014 (`role-esa`), LF assignment to a generating MaLo or Tranche (`role-lf`), and MaBiS list corrections (`role-mabis`).

Invoice tree lookup takes the recipient’s sector. For shared PIDs 31001–31003, only an established Strom sector selects the Strom decision tree.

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
