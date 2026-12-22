# edi-energy

[![Crates.io](https://img.shields.io/crates/v/edi-energy?label=edi-energy&color=f59e0b&logo=rust)](https://crates.io/crates/edi-energy)

BDEW EDI@Energy EDIFACT for the German energy market: parse, validate and build
the 17 MaKo message types against profiles generated from the BDEW MIG and AHB
documents and embedded at build time. Stateless — no async, no I/O — on
[`edifact`](https://crates.io/crates/edifact) 0.24. It is the format layer under
[`makod`](https://hupe1980.github.io/mako/docs/services/makod/) and works
standalone for gateways, converters and test harnesses; transport (AS4) and
process state are not here.

REQOTE and QUOTES contact builders select the COM qualifier from the address. An international telephone number uses TE and an email address uses EM. For repeated contacts, validation reads the channel from the same COM as the address (PARTIN AHB 1.1, ch. 5.1, p. 16).

See the [builder guide](https://hupe1980.github.io/mako/docs/reference/builders/) for typed messages, wire output and diagnostic byte positions.

## Example

```rust,no_run
use edi_energy::{parse, EdiEnergyMessage, EdiEnergyReport};

let bytes = std::fs::read("message.edi")?;
let msg = parse(&bytes)?;

let on = time::Date::from_calendar_date(2026, time::Month::October, 1)?;
let report: EdiEnergyReport = msg.validate_on_date(on)?;
println!("sendable {}", report.is_sendable());
for issue in report.iter_issues() {
    eprintln!("[{}] {}", issue.rule_id.as_deref().unwrap_or("-"), issue.message);
}
```

For fixture edits, the [validation guide](https://hupe1980.github.io/mako/docs/reference/validation/#before-the-layers-the-envelope) explains the envelope counts checked during parsing.

Use `RuleOrigin::from_issue(issue)` to read a finding’s origin and `report.issues_by_origin(RuleOrigin::Ahb)` to select AHB findings, including Formatbedingungen.

An unresolved AHB condition appears in `report.infos()`. The JSON field `conditionCauses` identifies the missing input and the cited rule.

Building a 55001 Anmeldung:

```rust,no_run
use edi_energy::builders::UtilmdBuilder;
use edi_energy::utilmd_codes::{BilanzkreisId, Produktpaket, Transaktionsgrund, dtm, transaktionsgrund};
use edi_energy::{Pruefidentifikator, Release};

let balance_group = BilanzkreisId::new("11XBK-STD------Y")?;
let bytes = UtilmdBuilder::new(Release::new("S2.2"))
    .pruefidentifikator(Pruefidentifikator::new(55001)?)
    .sender("4012345000023")
    .receiver("9900357000004")
    .document_date("202610010800")            // DTM+137, a UTC instant
    .transaction("VORGANG-0001")              // IDE+24 is a Vorgangsnummer
    .date(dtm::BEGINN_ZUM, "202610312300")    // 01.11.2026 00:00 MEZ in UTC
    .transaktionsgrund(Transaktionsgrund::verbrauchende_malo(transaktionsgrund::WECHSEL))
    // SG8 SEQ+Z79 Produktpaket — Muss on an Anmeldung (UTILMD AHB Strom 2.2 Kap. 5.3).
    .produktpaket(Produktpaket::bilanzkreis(&balance_group))
    .marktlokation("51238696799")             // SG5 LOC+Z16
    .stammdaten("Z01").cci("", "Z15").done()
    .stammdaten("Z75").cci("Z61", "ZF9").cav("ZU5").done()
    .kunde_des_lf(["Mustermann".to_owned()], "Z01")
    .anschrift("Z04", ["Mustermann".to_owned()], "Z01", "Musterstr. 1", "Berlin", "10115", "DE")
    .done()
    .serialize()?;
```

The builder emits what it is given; `profile.pruefschablone(55001)` says what a
column needs, `profile.validate` names every place still missing, and
`profile.completion` lists in `unstated` every element it could only have filled
with a made-up value — the places to refuse rather than send.

REQOTE and UTILMD carry SM-PKI issuer and subject names as free text. Serialization preserves each name across up to five FTX components and returns an error if it cannot fit.

For a Modell 2 registration reply (55239), SG8 is required when the decision is E_0510 A02. A refusal under E_0510 or E_0513 does not require the confirmation groups.

## What it covers

- **Profiles** — one MIG + AHB per format version
  (`profiles/<message>/fv<yyyymmdd>/`), chosen by the `UNH` DE 0057 wire code
  and the date, so several format versions coexist; `profiles/sources.json`
  names every source PDF. Each MIG and AHB records its PDF digest and Poppler version. Condition references resolve by the identifier inside the brackets, including when the publisher leaves space before the closing bracket. The validator checks the selected PID’s fields, codes and format rules, including DIN 43863-5 device numbers in UTILMD.
- **Product values** — UTILMD Strom checks the required value and its format using the product and property in the message’s own group and configuration-list edition. The report names the failing format or the missing selector.
- **Party conditions** — pass a `PartnerContext` to `validate_on_date_with_partners` when you know the roles or sectors of NAD+MS and NAD+MR. A missing fact produces an informational finding when it affects the decision.
- **Code lists** — PARTIN, UTILMD and ORDRSP check postcode presence against the address country. PRICAT checks article numbers against the price-sheet column and product-derived identifiers against the applicable configuration catalogue and price suffix. Price tiers with a shared article reference must have adjoining bounds where the price sheet requires them. For Z32, supply the receiver role. Set `PartnerContext::sender_msb_capacity` only when the evidence covers every restricted LF item on the sheet.
- **Findings name the place** — `AHB-55001-SG6-00057-MISSING`,
  `MIG-00050-LOC-3225-FORMAT`.
- **Envelope identity** — `parse` refuses a message whose `NAD+MS`/`NAD+MR`
  disagree with the `UNB` sender/receiver (Allgemeine Festlegungen V6.1d Kap. 2.13).
- **Interchanges** — Use `parse_interchange_full` or `parse_interchange_buffered` to check UNT and UNZ before processing messages. The streaming `parse_interchange` reads individual messages only. `InterchangeHeader::syntax_version` exposes the typed version and JSON `syntaxVersion` its wire code, such as `"3"` or `"X"`.
- **Acknowledgements** — `parse_interchange_header` reads through UNB even if the body cannot be parsed. `ContrlBuilder::for_interchange` copies the control reference, original parties and qualifiers into UCI.
- **Wire decimals** use the interchange’s `UNA` mark (default `.`), digits on both sides of a decimal mark, and a leading minus for negative values.
- **Limits** — `ParseConfig` bounds input, segment and message size
  (`max_message_bytes`); a writer refusal is `Error::Serialize`.
- **Isolation** — `parse` uses the global registry. Platform-parsed messages retain their registry and its selected code lists. Use `ReleaseRegistry::with_code_lists` to select editions or an explicit process context to override the registry.

In a profile, each AHB status or code operand carries its own condition. Preserve the order when inspecting alternatives for a case.

## Verify a profile

Run these commands from the workspace. The sample runs in CI. The weekly audit exercises every binding column.

```sh
cargo test -p edi-energy --all-features --test it generated_corpus
cargo test -p edi-energy --all-features --test it generated_corpus::all_binding_columns -- --ignored --nocapture
```

Each accepted mutation must block sending at the expected place. The same finding must disappear when the test disables the corresponding requirement or field occurrence. The report lists excluded places separately. A position absent from the message needs another witness before it can count as covered.

- Segment and group tests remove every occurrence of the required position in one parent. A segment deletion must preserve each survivor’s content, order, MIG position and group ancestry. A discriminator change must preserve ownership.
- The sweep evaluates compound conditions from the printed BGM and transaction predicates. It counts per-transaction requirements separately (UTILMD AHB Strom 2.2, ch. 8.1, pp. 61–62).
- Review the edition and class before changing [the coverage bounds](tests/it/mutation_coverage.json). Only the rejected-deletion counter is an upper bound.

With the local mirror, run `just test-word-profiles` to compare send decisions on identical messages and reconstruct each operand and code from the recorded Word text spans. The [release guide](../../site/content/docs/compliance/annual-release-workflow.md#cross-check-a-word-reading) explains how to inspect case chapters, packages, structures and the XML locations in `word-origins.json`.

To compare answer PIDs and decision-tree IDs with an independent edition, run `cargo xtask check-oracle /path/to/FV2610` from the workspace. For MaBiS Zählpunkt replies it checks every tree selected by series and direction. The report lists documented omissions and entries outside the binding profiles. [Edition directories](https://github.com/Hochfrequenz/machine-readable_entscheidungsbaumdiagramme)

## Features

Each message type is a feature; the defaults are `utilmd`, `mscons`, `aperak`
and `contrl`.

| Feature | Message type | MIG releases |
|---|---|---|
| `utilmd` | UTILMD | Strom S2.1 · S2.2, Gas G1.1 · G1.2 |
| `mscons` | MSCONS | 2.4c · 2.5 |
| `aperak` | APERAK | 2.1i · 2.2 |
| `contrl` | CONTRL | 2.0b |
| `invoic` | INVOIC | 2.8e |
| `remadv` | REMADV | 2.9e |
| `orders` / `ordrsp` | ORDERS / ORDRSP | 1.4b · 1.4c |
| `ordchg` | ORDCHG | 1.1 · 1.2 |
| `iftsta` | IFTSTA | 2.0g · 2.1 |
| `insrpt` | INSRPT | 1.1a |
| `reqote` | REQOTE | 1.3c |
| `quotes` | QUOTES | 1.3b · 1.3c |
| `pricat` | PRICAT | 2.0e · 2.1 |
| `comdis` | COMDIS | 1.0g |
| `partin` | PARTIN | 1.0f · 1.1 |
| `utilts` | UTILTS | 1.1e |

Optional: `serde` (serialisable reports), `diagnostics` (`miette`),
`tracing`. Seven runnable examples live in `examples/`
(`cargo run -p edi-energy --example 05_validate --all-features`).

## Sources

- BDEW MIGs and AHBs of each release, listed in `profiles/sources.json`
- BDEW Allgemeine Festlegungen V6.1d

Reference: [Parsing](https://hupe1980.github.io/mako/docs/reference/parsing/) ·
[Validation](https://hupe1980.github.io/mako/docs/reference/validation/) ·
[Builders](https://hupe1980.github.io/mako/docs/reference/builders/) ·
[Platform](https://hupe1980.github.io/mako/docs/reference/platform/) ·
[Release lifecycle](https://hupe1980.github.io/mako/docs/compliance/release-lifecycle/) ·
API: <https://docs.rs/edi-energy>

License: MIT OR Apache-2.0
