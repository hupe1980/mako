+++
title = "Validation"
description = "EDIFACT validation against the MIG and the AHB column: the checks, the ValidationReport, rule ids, Prüfidentifikatoren and release dates."
weight = 11
+++
Two BDEW documents define what "valid" means, and mako ships both as generated
profiles ([vocabulary](@/docs/reference/_index.md#vocabulary)):

- the **MIG** (Nachrichtenimplementierungshandbuch) — the message structure:
  which segments exist, in which order and group, and what each data element may
  carry. One per message type.
- the **AHB** (Anwendungshandbuch) — one column per **Prüfidentifikator**, the
  five-digit number that names the business case. The column narrows the MIG to
  what that case must, may and must not send. Process messages identify their
  column with `RFF+Z13`. APERAK uses the document type in BGM DE 1001.
  CONTRL uses the column with the fewest findings.

---

To inspect a minimal 55001 message, run `cargo run -p edi-energy --all-features --example 07_resolve -- --skeleton UTILMD S2.1 55001`. The corpus checks the generated message against its profile and verifies the rule IDs for individual field changes.

## The Validation Layers

Numeric MIG fields and numeric Formatbedingungen use the decimal mark from `UNA` (default `.`). Send `0.5` under a point declaration or `0,5` under a comma declaration. Positive values have no sign. Only digits count toward a numeric field’s width. [BDEW Allgemeine Festlegungen 6.1d, ch. 2.18, pp. 22–23](https://www.bdew-mako.de/api/downloadFile/12145) · UN/EDIFACT syntax rules, ch. 10


A message runs through three layers, each appending its issues to one
`ValidationReport`; a later layer runs even when an earlier one found
something, so a single pass reports every problem at once rather than
stopping at the first.

```mermaid
flowchart LR
    RAW["EDIFACT bytes<br/>UNB…UNZ"] --> L1
    subgraph pipe ["three layers — one ValidationReport"]
        direction LR
        L1["1 · MIG<br/>every segment resolved to its Nr ·<br/>cardinality · layout · format · codes"]
        L2["2 · AHB<br/>the Prüfschablone of the column:<br/>Muss/Soll/Kann with Bedingungen · operands"]
        L3["3 · Semantic<br/>cross-field rules<br/>period order · check digits · date shape"]
        L1 --> L2 --> L3
    end
    L3 --> REP["ValidationReport<br/>issues by layer + severity"]
    REP -->|is_sendable| SEND["Outbound gate"]
    REP -->|coded findings| DOOR["makod inbound APERAK decision"]
```

| Layer | Checks | Rule id prefix |
|---|---|---|
| **1 — MIG** | Structure, cardinality, Segmentlayout, code lists | `MIG-` |
| **2 — AHB** | The Prüfschablone of the selected column | `AHB-` |
| **3 — Semantic** | Cross-field rules the documents state in prose | `SEM-` |
| **Formatbedingung** | What the column says about a *value*, across all layers | `FMT-` |

**Layer 1** resolves every segment to its *place* in the Nachrichtenstruktur —
the MIG's running number `Nr`, of which `SG5 LOC+Z16` and `SG5 LOC+Z17` are two
distinct ones. It then checks mandatory places and groups, repetition limits and
each place's Segmentlayout: mandatory data elements, elements marked not-used,
representations (`n11`, `an..35`) and code lists. A segment that fits no place is
reported and skipped, not allowed to unresolve the rest of the message.

**Layer 2** applies the Prüfschablone of the selected Anwendungsfall: the
`Muss`/`Soll`/`Kann` the column gives each segment and group, with its
Bedingungen evaluated against the message, and each data element's operands
(`X`, `M [7]`, the codes admitted). A place or element the column does not list
is not to be used. One row for a free-text element that repeats inside one
composite — C059 DE 3042, whose third position is the Hausnummer — admits the
composite's further positions; its operands bind the first.

**Layer 3** covers what the documents state in prose only: period order
(`DTM+163` ≤ `DTM+164`), Lokations-ID check digits, and that a value declaring
format `303` really carries `CCYYMMDDHHMMZZZ`.

MIG `M` always binds; MIG `R` (BDEW-erforderlich) is the union over all
Anwendungsfälle and yields to the selected column
(`crates/edi-energy/src/profile/validate.rs`).

The report’s `ruleOrigin` identifies the stage that emitted the finding. AHB Formatbedingungen appear under `ahb`; the browser labels them **Format**. Findings without a recognized origin omit the field.

### Before the layers — the envelope

When editing a fixture, count parsed segments for `UNT`. With the default separators, `?'` is an apostrophe inside a value.

Three checks run at **parse** time and return `Err` rather than a report entry,
because a message that fails them has no coherent identity to validate:

| Check | Rule |
|---|---|
| Interchange control reference | `UNZ` DE 0020 must equal `UNB` DE 0020 (EDIFACT syntax) |
| Declared counts | `UNT` DE 0074 = segments in the message (`UNH` and `UNT` included); `UNZ` DE 0036 = messages in the interchange — ISO 9735-1 Annex C.3.4 |
| **Interchange party identity** | The `NAD+MS` / `NAD+MR` MP-IDs must equal `UNB` DE 0004 / DE 0010 — **Allgemeine Festlegungen V6.1d Kap. 2.13** |

A wrong count is refused here, before any rule runs — the same answer a
receiver gives it, a CONTRL rejection.

> "Die im UNB- und NAD-Segment für den Absender / Empfänger verwendeten MP-ID
> sind identisch." — Kap. 2.13

The party check is an authorisation boundary rather than a formatting rule. AS4
authenticates the **envelope** sender, while consuming services read `NAD+MS`
for consent gates, partner lookup and role resolution; tolerating a mismatch
would let an authenticated partner attribute a message to a different market
participant. A party absent from either side is not a mismatch — whether the
omission is legal is a question for the AHB column, not for the envelope.

### Date formats — DE 2379

Each `DTM` place's layout fixes DE 2005 (the qualifier) **and** DE 2379 (the
format) together:

```
2005  Datums- oder Uhrzeit- oder Zeitspannen-Funktion, Qualifier  M an..3  137 Dokumenten-/Nachrichtendatum/-zeit
2380  Datum oder Uhrzeit oder Zeitspanne, Wert                     R an..35
2379  Datums- oder Uhrzeit- oder Zeitspannen-Format, Code          R an..3  303 CCYYMMDDHHMMZZZ
```

so `DTM+137` is `303` at all 32 of its places across the shipped MIGs — there is
no `102` anywhere — written on the wire as
`DTM+137:202610011200?+00:303'` — the `?` is the release character escaping the
zone's `+`. The admissible formats are the place's own code list in `mig.json`;
a qualifier with several places (`DTM+157` is `610` on a Clearingliste and
`303` as „Änderung zum") has several places, each with its list.

`MIG-{Nr}-DTM-2379-CODE` checks the code; `SEM-DTM-VALUE` checks that the value
has the layout its code names — `303` `CCYYMMDDHHMMZZZ`, `104` `MMWWMMWW`, `610`
`CCYYMM` — decoded by `edifact::DtmValue` for every UNCL 2379 code it supports.

---

## Basic Validation

```rust
use edi_energy::{parse, EdiEnergyMessage};

let msg = parse(bytes)?;
let report = msg.validate()?;

println!("sendable {}", report.is_sendable());
for issue in report.iter_issues() {
    println!("[{:?}] {}", issue.severity, issue.message);
}
```

---

## Validating Against a Specific Pruefidentifikator

Use `validate_and_check_pid` when you want to assert the message is of a specific process type:

```rust
use edi_energy::{parse, validate_and_check_pid, Pruefidentifikator};

let msg = parse(bytes)?;
let pid = Pruefidentifikator::new(55001)?; // Lieferbeginn Strom
let report = validate_and_check_pid(&msg, pid)?;
report.into_error_result()?;
```

A mismatch adds an error with rule ID `EE-PID-001` to the report.

---

## The Validation Report

`EdiEnergyReport` is the return value of all validate methods.

### Status checks

```rust
report.is_valid()       // no Error or Critical findings
report.is_sendable()    // pre-send gate, including format and AHB coverage
report.ahb_rules_applied() // did the selected profile apply an AHB column?
report.has_errors()     // true if any Error or Critical issues
report.has_warnings()   // true if any Warning issues
report.total_issues()   // total issue count across all severities
```

### Accessing issues

```rust
// All issues in order: errors → warnings → infos
for issue in report.iter_issues() { /* ... */ }

// Filtered by severity
for e in report.errors()   { /* ... */ }  // &[ValidationIssue]
for w in report.warnings() { /* ... */ }  // &[ValidationIssue]
for i in report.infos()    { /* ... */ }  // &[ValidationIssue]

// `Critical` issues live in the same bucket as `Error` ones, so `errors()`
// already contains them. `criticals()` filters that bucket down to the
// abort-level failures — an iterator, not a slice.
for c in report.criticals() { /* ... */ }  // impl Iterator<Item = &ValidationIssue>

// Filtered by rule ID prefix — a new report, so the result chains and renders
// like any other
let ahb_report = report.filter_by_rule_prefix("AHB-55001-");

// Filtered by an exact rule identifier
let one_rule = report.filter_by_rule_id("MIG-00050-LOC-3225-FORMAT");

// …or iterate that rule's issues without building a report
for issue in report.issues_for_rule_id("MIG-00050-LOC-3225-FORMAT") { /* ... */ }
```

The rule identifier carries the layer, so a prefix is also how you select one:
`"AHB-"`, `"MIG-"`, `"SEM-"`, `"FMT-"`.

### Converting to `Result`

`into_result()` returns the report on failure. `result()` retains the report in
both arms. Use `into_error_result()?` to propagate a validation error through
an API that returns `edi_energy::Error`.

---

## `ValidationIssue` Fields

Each issue carries:

| Field | Type | Description |
|---|---|---|
| `severity` | `ValidationSeverity` | Critical / Error / Warning / Info |
| `message` | `String` | Human-readable description |
| `rule_id` | `Option<String>` (`rule_id()` → `Option<&str>`) | Stable rule identifier, e.g. `"AHB-55001-00011-NAD-3055-CODE"` |
| `error_code` | `Option<Cow<'static, str>>` | Machine-readable error code |
| `segment_tag` | `Option<String>` | EDIFACT segment tag, e.g. `"DTM"` |
| `segment_occurrence` | `Option<u32>` | 0-based occurrence among segments with that tag |
| `segment_position` | `Option<u32>` | 1-based position in the message, `UNH` = 1 (CONTRL DE 0096) |
| `element_index` | `Option<u16>` | 0-based data-element index |
| `component_index` | `Option<u16>` | 0-based component index within a composite |
| `suggestion` | `Option<String>` | Suggested fix or explanation |

---

## Severity Levels

| Level | Meaning | `is_valid()` impact |
|---|---|---|
| `Critical` | Unrecoverable structural damage — a malformed `UNH` envelope aborts further validation. Reported by both `errors()` and `criticals()` | ❌ Invalid |
| `Error` | Rule violation — message must not be processed | ❌ Invalid |
| `Warning` | Deviation — message should be reviewed | ✅ Valid (but flagged) |
| `Info` | Informational observation | ✅ Valid |

---

## Serializing Reports (`serde` feature)

Enable the `serde` feature to serialize reports as JSON:

```bash
cargo add edi-energy --features serde
```

```rust
use edi_energy::{parse, EdiEnergyMessage};

let msg    = parse(bytes)?;
let report = msg.validate()?;
let json   = serde_json::to_string_pretty(&report)?;
println!("{json}");
```

Output shape (`pruefidentifikator`, `release`, `ahbRevision` and
`interchangeHeader` appear when known):

```json
{
  "valid": true,
  "errors": [],
  "warnings": [],
  "infos": [],
  "totalIssues": 0,
  "pruefidentifikator": 55001,
  "release": "S2.2"
}
```

---

## Rich Error Output (`diagnostics` feature)

Enable the `diagnostics` feature for `miette` integration:

```bash
cargo add edi-energy --features diagnostics
```

Reports then implement `miette::Diagnostic`, giving annotated terminal output with source spans when used with the `miette` error handler.

---

## Rule ID Naming Convention

Rule identifiers name the **place** in the MIG's Nachrichtenstruktur a finding
is about — the running segment number `Nr` every BDEW MIG prints — so a fired
rule can be looked up in the profile and in the published document.

### MIG rules (Nachrichtenbeschreibung)

| Rule id | Meaning |
|---|---|
| `MIG-STRUCTURE` | a segment fits no place of the structure from here on — out of order, in a wrong group, or with a qualifier no place admits; it is skipped and the rest of the message is still resolved |
| `MIG-{Nr}-{TAG}-REQUIRED` | a mandatory segment (`M`, or `R` the selected column lists) is missing |
| `MIG-{SGn}-{Nr}-REQUIRED` | a mandatory segment group (named by its trigger's `Nr`) is missing |
| `MIG-{Nr}-{TAG}-MAX`, `MIG-{SGn}-{Nr}-MAX` | more repetitions than the MIG allows |
| `MIG-{Nr}-{TAG}-{DE}-REQUIRED` | a mandatory data element is empty |
| `MIG-{Nr}-{TAG}-{DE}-NOTUSED` | a data element the MIG marks `N` carries a value |
| `MIG-{Nr}-{TAG}-{DE}-FORMAT` | the value does not fit the representation (`n11`, `an..35`) |
| `MIG-{Nr}-{TAG}-{DE}-CODE` | the value is not in the MIG's code list |
| `MIG-{Nr}-{TAG}-{DE}-EXTRA`, `MIG-{Nr}-{TAG}-EXTRA` | more components or elements than the MIG defines |

### AHB rules (Prüfschablone)

| Rule id | Meaning |
|---|---|
| `AHB-{PID}-{Nr}-{TAG}-MISSING` | the column marks the segment `Muss` (and its Voraussetzung holds) but it is absent |
| `AHB-{PID}-{Nr}-{TAG}-NOT-PERMITTED` | the segment is present but the column does not list it, or its Voraussetzung does not hold |
| `AHB-{PID}-{SGn}-{Nr}-MISSING`, `…-NOT-PERMITTED` | the same for a segment group |
| `AHB-{PID}-{Nr}-{TAG}-{DE}-MISSING` | a data element the column marks `X`/`M` is empty |
| `AHB-{PID}-{Nr}-{TAG}-{DE}-CODE` | the value is not one of the codes the column admits |
| `AHB-{PID}-{Nr}-{TAG}-{DE}-NOT-PERMITTED` | a data element the column does not list carries a value |
| `AHB-{PID}-{Nr}-{TAG}-{DE}-PAKET-MIN`, `…-PAKET-MAX` | a code marked by a Paket appears fewer/more times than the Paketmerkmal `a..b` allows |
| `AHB-UNKNOWN-PID` | the Prüfidentifikator is not a column of this profile — AHB rules were not applied (warning) |
| `AHB-SKIP-NO-PID` | no column could be selected (warning) |
| `FMT-{PID}-{Nr}-{TAG}-{DE}-{n}` | the value does not satisfy Formatbedingung `[n]` or Zeitpunktangabe `[UBn]` the column attaches to the place (warning) |

`{PID}` is the Prüfidentifikator where the AHB assigns one. APERAK uses `col1` for the Fehlermeldung (BGM 313) and `col2` for the Anerkennungsmeldung (BGM 312). CONTRL uses `col1` through `col3`. The APERAK document number is independent of its column (APERAK AHB 1.1, ch. 3, pp. 26–27).

Examples, taken from the fixtures `tests/validation_snapshot.txt` pins:

```
AHB-13002-00034-STS-MISSING         # 13002: SG10 STS Ersatzwertbildungsverfahren is Muss but absent
AHB-13002-00011-NAD-3055-CODE       # SG2 NAD MP-ID Empfänger carries a code the column does not admit
AHB-55240-00109-SEQ-NOT-PERMITTED   # 55240 does not list SG8 SEQ „Daten der Marktlokation"
AHB-55242-SG5-00047-MISSING         # 55242: SG5 (LOC Marktlokation) is Muss but absent
MIG-00050-LOC-3225-FORMAT           # SG5 LOC DE 3225 is not an n11
AHB-col3-00002-UCI-MISSING          # CONTRL column 3: UCI is Muss but absent
FMT-44001-00077-QTY-6060-938        # 44001: a Gemeinderabatt of 100 %, where [938] admits ≤ 10
```

### Formatbedingungen

`[901]`–`[999]` say what a *value* must look like — `[931]` „ZZZ = +00", `[950]`
„Marktlokations-ID", `[937]` „keine Nachkommastelle". They never decide whether
a place appears, which is why they are not layer 2: a Formatbedingung is read
off the same column but answers a different question, and it is checked wherever
the place carries a value.

`[UB1]`–`[UB3]` belong here too. Allgemeine Festlegungen 6.1d Kap. 3.8 defines
each as an expression over `[931]`–`[935]` — a Beginn- or Ende-Zeitpunkt written
in UTC sits on the day boundary in gesetzlicher deutscher Zeit, so `HHMM` is
`2200` in MESZ and `2300` in MEZ, and `0400`/`0500` for the Gas-Tag's 06:00.
`[UB3]` chooses between the two by the recipient's Sparte, which a single value
does not carry, so it admits either.

The reading is the operand's own expression, not the list of numbers it cites.
Allgemeine Festlegungen 6.1d Kap. 6.8.5 prints `X ([951] [503] ∧ [505]) ∨
([950] [504] ∧ [506])` — a Zählpunktbezeichnung *or* a Marktlokations-ID — so
`∨` admits either and `∧` demands both, while the Voraussetzungen and Hinweise
beside them impose no format of their own.

Some formats depend on other fields in the message.

- In UTILMD Strom S2.1 and S2.2, `[39]` decides whether a product needs a value and `[40]` checks its format. Both use the product in the current SG8 and, for a Tranche, the property in the current SG10. A Bilanzkreis allows up to 17 characters. A percentage must exceed zero, stay below 100 and have at most two decimal places. S2.2 also checks a technical-resource allocation as a TR-ID. [BDEW Codeliste der Konfigurationen 1.3c, ch. 6.1.1, pp. 46–47](https://www.bdew-mako.de/api/downloadFile/12001) · [Edition 1.4, ch. 6.1.1, pp. 45–46](https://www.bundesnetzagentur.de/DE/Beschlusskammern/BK06/BK6_83_Zug_Mess/835_mitteilungen_datenformate/Mitteilung_56/Anlagen/Codeliste-Konfigurationen_1_4_20260401.pdf?__blob=publicationFile&v=2)
- `[911]` compares the position with its ordinal in the message. PRICAT line numbering continues across price groups. IFTSTA counts consignments and equipment separately. Each finding points to the incorrect field and gives the expected number. [PRICAT MIG 2.1, SG17 and SG36 LIN, pp. 18 and 27](https://www.bdew-mako.de/api/downloadFile/12206) · [IFTSTA MIG 2.1, CNI and EQD, pp. 14 and 25](https://www.bdew-mako.de/api/downloadFile/12166)
- `[941]` on PRICAT line items checks the price sheet’s use of the article number. For PID 27001 only the MaBiS column applies. For PID 27002 the BGM code and, for Z32, the validity start select the applicable number or identifier. The historic branch ends at midnight on 1 January 2024 in Berlin. On the MaBiS and historic H branches, a malformed article number fails even without list 5.6. Without the list, a number with a valid check digit gets a missing-edition advisory. [PRICAT AHB 2.0f, ch. 5.1, p. 11](https://www.bdew-mako.de/api/downloadFile/12015) · [PRICAT AHB 2.1, ch. 4.1, p. 10](https://www.bdew-mako.de/api/downloadFile/12203) · [BDEW Codeliste Artikelnummern und Artikel-ID 5.6, ch. 2, pp. 5–10](https://www.bdew-mako.de/api/downloadFile/11908)
- For UTILMD Strom, net-use article pairs must occur in distinct SG8s of the same transaction and period. Bundle-object references compare the object code and the sequence qualifier, period or ordinal specified by the condition. [UTILMD AHB Strom 2.2, ch. 8.12 pp. 195–197 and ch. 9.1.10 pp. 393–394](https://www.bdew-mako.de/api/downloadFile/12279)
- UTILMD and UTILTS usage periods use the original DTM+137 message date in Berlin. The selected rule requires the first start at the following midnight or allows an earlier midnight. A subsequent start must equal the preceding period's end in the same transaction and reference family. [UTILMD AHB Strom 2.2, ch. 8.12–13 pp. 184–185, 207–208](https://www.bdew-mako.de/api/downloadFile/12279) · [UTILTS AHB 1.1, ch. 5 p. 12](https://www.bdew-mako.de/api/downloadFile/12230)
- In a UTILTS calculation, operands share a step only when both the calculation-step identifier and the period match. Division takes one divisor and one dividend. Positivwert stands alone. [UTILTS AHB 1.1, ch. 3 pp. 4–5 and ch. 5.1 pp. 15–19](https://www.bdew-mako.de/api/downloadFile/12230)
- In PRICAT Z94, technology tier 02 starts at zero. Subsequent lower bounds must meet an upper bound for the same product. In a zoned network-operator article, the link uses all article digits except the final zone digit. [PRICAT AHB 2.1, ch. 4.1 pp. 15–16 and ch. 4.2 p. 20](https://www.bdew-mako.de/api/downloadFile/12203)
- For PID 27002, Z77 accepts measurement and configuration products with suffix 01, 02 or 03. Z94 accepts technology-change products with a nonzero two-digit suffix, or the fixed failure article `9991000003030-01`. PRICAT 2.0e uses configuration list 1.3c and 2.1 uses 1.4. [PRICAT AHB 2.1, ch. 4.1, p. 10](https://www.bdew-mako.de/api/downloadFile/12203) · [Article catalogue 5.6, ch. 3.4, pp. 49–51](https://www.bdew-mako.de/api/downloadFile/11908)
- For a modern Z32 price sheet (27002), [45] checks each metering article against the LF or NB table at the sheet’s DTM+157 start. The start must fall at German midnight [UB1]. Only an LF row restricted to gMSB or wMSB needs the sender's capacity for this service. The SDK accepts verified capacity in `PartnerContext::sender_msb_capacity`. In makod, the party directory supplies roles and sectors. A restricted row whose decision still depends on sender capacity produces an advisory. A wrong recipient, excluded sender or expired row identifies LIN DE 7140. [Article catalogue 5.6, ch. 3.5, pp. 53–56](https://www.bdew-mako.de/api/downloadFile/11908) · [PRICAT AHB 2.1, ch. 4.1, pp. 8, 10 and correction 26992](https://www.bdew-mako.de/api/downloadFile/12203)

For `[952]`, send the 14-character device number without label spaces, for example `7ELS9636042229`. The check covers the sector, manufacturer code, production block and serial number. [UTILMD Strom MIG S2.2, SG10 CAV, p. 351](https://www.bdew-mako.de/api/downloadFile/12305) · [DIN 43863-5 implementation guide, ch. 2, pp. 1–4](https://netze.estw.de/erlangenGips/Erlangen/__attic__20210120_155237__estw1.de/Kopfnavigation/Netze/Messwesen/Messwesen/Herstelleruebergreifende-Identifikationsnummer-fuer-Messeinrichtungen.pdf)

`cargo xtask validate-profiles` counts each binding X/M operand once. For `[967]`, mako carries the certificate issuer and subject as free text in FTX+Z24 and FTX+Z23. Sendability covers EDIFACT transport only for these names. [SMGW delivery targets](@/docs/reference/builders.md)

A `FMT-` warning identifies the Formatbedingung and the affected value. APERAK AHB 1.1, chapter 2.1.2.1, p. 12 assigns format violations ERC Z35 with an Ortsangabe. makod counts the rule and queues the refusal before workflow dispatch. [Ingest responses](@/docs/services/makod.md#the-door-s-answers)

For an outbound message, use `is_sendable()` or the JSON field `sendable`.
The browser highlights the finding and links to the affected value. The Python
CLI exposes the same decision through `makotest validate --for-sending`.

**A rule id is only meaningful together with the Formatversion.** The `Nr` is the
MIG's running number, and BDEW renumbers when a place is inserted: the `SG5 LOC`
of the Marktlokation is `00050` under `fv20251001` and `00047` under
`fv20261001`, where `00050` has become the Steuerbare Ressource. Read a rule id
against the profile the message resolved to, never against a different one.

**Locating the rule in the profile**: `crates/edi-energy/profiles/{type}/fv{YYYYMMDD}/`
— `mig.json` → `structure` → the node with that `nr` (its layout lists the data
elements); `ahb.json` → `anwendungsfaelle` → the column with that `pid` → `rows`
(segment statuses) and `elements` (operands per `nr` and data element).
`cargo run -p edi-energy --all-features --example 07_resolve -- <file>` prints
the same for a message: every segment's `Nr` and every finding.

### Semantic and engine rules

| Prefix | Layer | Example |
|---|---|---|
| `SEM-` | Cross-segment semantic check | `SEM-MSCONS-PERIOD-ORDER` |
| `EE-` | Engine-level check (e.g. PID check) | `EE-PID-001` |

### Filtering by rule prefix

`filter_by_rule_prefix` returns a report of its own, so the selection carries the
Prüfidentifikator, the release and the rendering with it:

```rust
// All AHB rules for PID 55001
let pid_ahb = report.filter_by_rule_prefix("AHB-55001");

// All AHB rules inside SG4 for PID 55001
let sg4 = report.filter_by_rule_prefix("AHB-55001-SG4");

// All MIG rules for LOC at place 00050
let loc = report.filter_by_rule_prefix("MIG-00050-LOC-");

// The whole AHB layer, regardless of PID
let ahb = report.filter_by_rule_prefix("AHB-");
```

---

## Validate Against a Specific Release Date

makod renders and validates a process message with its process edition, even when two AHB editions share the same UNH release code. APERAK and CONTRL use the send date.

To select a reference date in Rust:

```rust
use edi_energy::{parse, EdiEnergyMessage};
use time::macros::date;

let report = parse(bytes)?.validate_on_date(date!(2026-10-01))?;
```

---

## The Prüfschablone

An AHB column states, for every segment and group, one of

| Status | Meaning |
|---|---|
| `Muss` | required — its absence is `AHB-…-MISSING` |
| `Soll` | required for the sender, not checkable by the receiver |
| `Kann` | optional |
| *(blank)* | not part of the column — its presence is `AHB-…-NOT-PERMITTED` |

and, per data element, an operand on the element or on each of its codes:
`X` (used), `M` (required), `S` (required for the sender), `K` (optional). Any
of them may carry Bedingungen — `Muss [10]`, `X [UB1] ∧ [496]`,
`Soll ([92] ⊻ [93]) ∧ [126]` — whose texts the profile carries as printed:

Allgemeine Festlegungen 6.1d Kap. 6.4 fixes what a Bedingung number means by its
range, and the evaluator follows that split
(`crates/edi-energy/src/profile/conditions.rs`):

| Range | Kind | Evaluated? |
|---|---|---|
| `[1]`–`[499]` | Voraussetzung | against the message; the status binds when the expression holds |
| `[500]`–`[899]` | Hinweis | never binds |
| `[901]`–`[999]` | Formatbedingung | neutral for presence; the **value** is checked — see [Formatbedingungen](#formatbedingungen) |
| `[2000]`–`[2499]` | Wiederholbarkeit | neutral — does not gate presence |
| `[UB1]`–`[UB3]` | Zeitpunktangabe | neutral for presence; the **value** is checked, as `[931]`–`[935]` |
| `[nPa..b]` | Paket | through the Paketvoraussetzung, plus the `a..b` repetition check |

A Voraussetzung is checkable by definition — Kap. 6.5 admits only „Informationen,
die an anderer Stelle im Anwendungsfall vorhanden sind". The parser reads the
shapes the AHBs actually print:

| Shape | Printed as |
|---|---|
| a segment is there | „Wenn SG5 LOC+Z17 nicht vorhanden" |
| a **path** — the place named by where it sits | „Wenn in dieser SG8 SEQ+Z01 SG10 CCI+++ZA6 … CAV+E02 vorhanden" |
| **alternatives** | „wenn SG3 AJT+Z58+S_0109 oder SG3 AJT+Z59+S_0109 … vorhanden" |
| an element carries a value | „Wenn SG10 QTY DE6063 mit Wert 67 vorhanden", „… der Code Z35 … im DE1153 vorhanden" |
| a comparison | „Wenn in diesem STS DE1131 = E_0526" |
| the value's **shape** | „Wenn in LOC+172 DE3225 die ID einer Marktlokation angegeben ist", „genau 11 Stellen" |
| how often | „mehr als einmal vorhanden" |
| a value suffix | „… DE7140 bei der die letzten beiden Stellen mit dem Wert "01" …" |

Wildcards such as `PIA+5+1-b?:1.9.e` match a family, where a lowercase letter
stands for any one character.

**A clause that names a data element is about that element.** Reading it as the
segment around it answers a different question and fires for messages the element
never selected, so where the element cannot be read the answer is
`Truth::Unknown` — which is never a ground for rejection. An unresolved receiver-checkable condition produces an `Info` finding ending in
`-CONDITION-UNKNOWN`. Its JSON `conditionCauses` groups the condition numbers by
`unreadable` (profile text or expression), `missing_context` (party role, Sparte or metering operator capacity),
`missing_code_list` (the required edition is unavailable),
`missing_code_list_row` (the code has no reviewed row in that edition), or
`undetermined` (the message leaves the condition open). The browser shows the
reason and the cited AHB text where available. A decisive alternative suppresses
the note. Makod logs the affected condition numbers once per routed message when partner facts are missing. These findings leave the sender and receiver verdicts unchanged.

PARTIN [2], UTILMD Strom and Gas [268], and ORDRSP [40] look up the country in the same NAD address. A marked country such as `DE` or `GB` requires a postcode (DE 3251). The unmarked countries `MD`, `ME` and `MK` leave it optional where the AHB also permits it when supplied. An unlisted code leaves the condition undecided. [BDEW European country codes 1.0, consolidated 30 March 2023, ch. 1, pp. 3–4](https://www.bdew-mako.de/api/downloadFile/8856) · [ORDRSP AHB 1.1b, ch. 4.10, p. 48](https://www.bdew-mako.de/api/downloadFile/12190#page=48)

A Paket citation such as `[2P0..1]` is a macro (Kap. 6.9.1): `2P` stands for the
Paketvoraussetzung the AHB's Paketübersicht prints, an expression of the same
shape, and the `0..1` suffix is the Paketmerkmal — the minimal and maximal
repetition of the marked Qualifier or Code inside the Paket (Kap. 6.9.2). Where
the Paketvoraussetzung holds, the counts are enforced as
`AHB-…-PAKET-MIN`/`-PAKET-MAX`. The minimum binds only where the operand itself
does, because a `Soll`- or `Kann`-Operand is the sender's call.

`profile.pruefschablone(pid)` prints the whole column.

---

For UTILTS 25001, a sum can use the same operator for several Messlokationen. Each operand has its own operator. The validator counts Messlokationen within the same transaction and period (UTILTS AHB 1.1, ch. 3, p. 4 and ch. 5.1, p. 15).

## See Also

- [Parsing Guide](@/docs/reference/parsing.md)
- [Builder Guide](@/docs/reference/builders.md)
- [Release Lifecycle](@/docs/compliance/release-lifecycle.md)
