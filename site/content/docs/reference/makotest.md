+++
title = "makotest (Python)"
description = "Python test and simulation toolkit for MaKo platforms: BDEW check digits, answer-Fristen, AHB-validated EDIFACT and a pytest plugin, over mako's Rust core."
weight = 18
+++

`makotest` builds regulator-conformant EDIFACT, simulates the counterparties a
MaKo platform talks to — in EDIFACT, so a test can feed the answer back — and
asserts on the result.

It is **not mako-specific**. Everything it drives is a public wire contract
(EDIFACT over AS4, REST, CloudEvents), so it can exercise any MaKo
implementation. The terms it uses throughout — Prüfidentifikator, AHB, EBD,
Marktlokation, Frist/Werktag — are defined in the
[reference vocabulary](@/docs/reference/_index.md#vocabulary), and the
[PID reference](@/docs/regulatory/pid-reference.md) maps each Prüfidentifikator
to the workflow that owns it.

```python
from makotest import antwort_obligation, malo_from_base, validate_edifact

malo_from_base("5123869601")          # '51238696012' — BDEW check digit applied

o = antwort_obligation(55001)         # what a Netzbetreiber owes on an Anmeldung
o.clock_time                          # '11:00' — a clock time, not n × 24 h
o.due_at("2026-03-02T09:00:00Z")      # '2026-03-03T11:00:00+01:00'

validate_edifact(utilmd_bytes, "2026-10-01").is_valid   # MIG + AHB + semantic
```

---

## The binding boundary

The toolkit is a PyO3 extension over the same Rust crates the platform runs.
Nothing regulated is reimplemented in Python: a second implementation drifts from
the BDEW documents at the first Formatumstellung, and a harness that disagrees
with production about what is valid — or about when a Frist expires — is worse
than none.

The rule: **anything a regulator defines in a table is Rust; anything shaped by
test ergonomics is Python.**

| Concern | Home |
|---|---|
| EDIFACT build + MIG/AHB/semantic validation | Rust — `edi-energy` |
| Release per format version | Rust — `edi-energy::registry` |
| Identifier check digits (MaLo, MP-ID, EIC, Kap. 8.2 resources) | Rust — `rubo4e::identifiers` |
| Werktag calendar and acknowledgement clocks | Rust — `mako-fristen` |
| Answer Fristen per Prüfidentifikator | Rust — `mako-fristen::antwort` |
| Antwortcodes per Entscheidungsbaum | Rust — `mako-pruefung::codes` |
| CloudEvents type catalogue and glob matcher | Rust — `mako-events` |
| BO4E schema version | Rust — `rubo4e::current` |
| Counterparty behaviour, EPEX curves, fixtures | Python |

```mermaid
graph TB
    subgraph py["Python — test ergonomics"]
        FIX["fixtures · EPEX curves"]
        SIM["counterparty simulators"]
        PLUG["pytest plugin"]
    end
    subgraph pyo3["makotest — PyO3 abi3 extension"]
        BIND["thin binding layer"]
    end
    subgraph rust["Rust — the same crates production runs"]
        EDI["edi-energy<br/>build · MIG/AHB/semantic validate"]
        FRIST["mako-fristen<br/>Werktag calendar · answer Fristen"]
        BO["rubo4e::identifiers<br/>MaLo · MP-ID · EIC check digits"]
    end

    FIX --> BIND
    SIM --> BIND
    PLUG --> BIND
    BIND --> EDI
    BIND --> FRIST
    BIND --> BO
    EDI -.->|"same code path"| PROD["makod in production"]
    FRIST -.->|"same code path"| PROD
```

Because validation runs the platform's own AHB engine, `makotest` proves
*process and integration* behaviour. It is **not** an independent check of format
conformance — the BDEW reference examples remain the authority there.

---

## Install

```bash
pip install makotest                  # identifiers, Fristen, EDIFACT, simulators
pip install 'makotest[hypothesis]'    # + property-based strategies
```

Wheels are **abi3** (`abi3-py311`) — one wheel serves Python 3.11 and later. No
runtime dependencies.

The wheel also installs a `makotest` command, so the same answers are reachable
from a shell by whoever is holding a real message rather than writing a test:

```console
$ makotest validate inbound.edi --on 2026-04-01
4012345000023:14 → 9900357000003:500  ref=REF1
#0 UTILMD S2.1 pid=55001 INVALID
    error    [SEM-UTILMD-LOKATIONS-ID] SG4/LOC[1].0: not a Messlokations-ID

INVALID on 2026-04-01

$ makotest --json validate outbound.edi --on 2026-10-01 --for-sending

$ makotest frist 55001 --received 2026-03-02T09:00:00Z
$ makotest id 9900357000004         # → satisfies NEITHER check-digit procedure
$ makotest pids UTILMD --on 2026-04-01 --sparte STROM
$ makotest codes --pid 55001        # what a counterparty may answer with
$ makotest versions
```

Run `makotest first-look ./archive` on a copy of an archive folder. It reads
every file under it, subfolders and `.gz` included, skips hidden files and
links, and prints a report grouped by what to do: each problem names the file,
sender, receiver and send date, the finding with the segment as written, and
one line saying what to do next. `--json` prints the same report as JSON.

| Kind | Problem or undecided | Meaning |
|---|---|---|
| `unreadable` | problem | the interchange does not parse; the parser's reason is shown |
| `format_version` | problem | the message is written in an edition that is no longer in force on its send date |
| `rule` | problem | a MIG, AHB or format rule fails, check digits included |
| `duplicate` | problem | the same bytes under two names |
| `reused_reference` | problem | one interchange reference on two different interchanges |
| `missing_reply` | problem | a UTILMD request without a matching reply in this folder |
| `no_edition` | undecided | this build has no edition for that message type and date |
| `undated`, `unidentified` | undecided | a bare message with no envelope to date it, or a message no AHB column applies to |
| `ambiguous_reply` | undecided | more than one reply matches |

Each interchange is judged on its UNB preparation date; `--on YYYY-MM-DD` sets
one date for all, which a bare message needs. A GPKE or GeLi Gas UTILMD request
is paired with its reply by answer PID, Nachrichtenfunktion, Sparte, reversed
envelope parties and `RFF+TN`. A missing reply means none is in this folder:
receipt times are not in an archive, so no Frist is judged. Exit **1** means
problems, **2** an empty folder or undecided files, **0** a clean folder.

`makotest archive ./demo --seed 7` writes two synthetic archive folders and a
`manifest.json` to try that on: `clean/`, which first-look passes, and
`faulty/`, the same folder with each fault class of `generators.FAULTS` planted
exactly once — a wrong MaLo check digit, a broken segment, a missing reply, a
duplicate and a message in a superseded edition — and the manifest says which
file carries which. The same seed writes the same bytes. File names follow
Allgemeine Festlegungen 6.1d Kap. 2.12. `ArchiveGenerator(seed)` is the same
generator from Python (`clean()`, `faulty()`, `coverage()`, `write(target)`).
It writes only what this build has profiles for: from 01.04.2025 for ORDCHG
and UTILTS, 01.10.2025 for APERAK, IFTSTA, PRICAT, QUOTES, REQOTE and UTILMD,
01.01.2026 for CONTRL and INSRPT, 01.04.2026 for the rest. Older files of a
real archive are reported as undecided, not judged. IFTSTA 21037 and 21038 are
left out, because their messages carry no Prüfidentifikator.

`makotest validate` exits **0** when the interchange passes receiver validation
and each message has an applied AHB column. Add `--for-sending` to require the
sender verdict, which also refuses format findings. Either mode exits **1** for
a failed check and **2** for unparseable input. `--json` includes `valid` and
`sendable` for the interchange and each message.

---

## Reconcile a shadow capture

A mirror can contain two files and still be missing the second expected message. Run this offline check before comparing the business answers of two installations. Prepare a closed journal from the source system and an inventory from the mirror acquisition. Hold both manifests and the dedicated mirror tree stable for the duration of the run.

From a checkout, build the development package with `just test-makotest`. Run the synthetic example from the repository root on Linux or macOS.

```sh
capture=makotest/tests/fixtures/shadow
makotest/.venv/bin/makotest shadow reconcile \
  --journal "$capture/journal.json" --inventory "$capture/inventory.json" \
  --mirror-root "$capture/mirror" > coverage.json
```

| JSON status | Exit | What to do |
|---|---:|---|
| `complete` | 0 | Check `eligible_for_comparison` and the eligible inbound count before starting a business comparison. |
| `confirmed_empty` | 0 | Count the interval toward continuity. It contributes zero inbound comparison candidates. |
| `mismatch` | 1 | Use the issue list to find missing, extra, repeated or changed occurrences. Check the two acquisitions and rerun. |
| `unknown` | 2 | Read the reason codes. Obtain both closed inputs for the same scope, resolve gaps or overlaps, or take a fresh stable snapshot. |

**Prepare the inputs.** Give both JSON objects `version: 1`, an opaque `scope` revision, a `capture_layer`, `start`, `end`, the required `directions` and a `batches` array. The scope identifies the tenant, own Marktrolle and cohort through a private local mapping. Both sources must describe bytes at the same capture layer. The closed journal defines the expected directions independently of the mirror.

Each batch supplies `id`, `revision`, `direction`, `start`, `end`, `closed`, `count` and `entries`. A journal entry has an occurrence `id` and its `sha256` digest. An inventory entry has the corresponding `id` and a relative `path` to the actual bytes. Give two genuine sends separate occurrence IDs even if their bytes match. Use random local aliases, keep their reverse mapping private, and use explicit offsets on both ends of each half-open interval. Timestamps support up to nine fractional digits. A sealed empty batch has `closed: true`, `count: 0` and `entries: []`.

**Read the evidence.** The command reads ordinary files from the dedicated snapshot directory. Store messages from this capture only. An indexed file that cannot be read or a file on disk absent from the inventory leaves the acquisition unknown. A sealed inventory that omits a journal occurrence yields a mismatch. Supply the same input revisions on a rerun to reproduce the report. Recompute after a late file, revised journal or change of scope. The fingerprints let a consumer check which observation it is using. A restored pair of old inputs reproduces its old result. Check the fingerprints against current independently acquired inputs before relying on a saved report. Unmeasured counts are JSON `null`.

| Reason | Recovery |
|---|---|
| `missing_file` / `unlisted_file` | Compare the mirror snapshot with its export. Regenerate both from the same frozen capture. |
| `coverage_gap` / `coverage_overlap` | Check the boundaries for each required direction. Export adjacent intervals with an explicit empty batch for a closed quiet period. |
| `scope_mismatch` / `revision_mismatch` | Select the matching scope, acquisition layer, window and revision in the two sources. |
| `unsafe_path` / `snapshot_changed` | Use regular, singly linked files in a dedicated local snapshot. Keep writers stopped while it is read. |
| `input_limit_exceeded` | Split the window and its captures into smaller adjacent exports, preserving occurrence IDs and closure. |
| `unsupported_platform` | Use a host with descriptor-relative POSIX file access. |

Each UTF-8 JSON manifest may contain up to 8 MiB with at most 64 nested containers. Each batch admits 10,000 entries. The dedicated mirror may contain up to 10,000 files and 10,000 descendant directories, with a maximum of 16 MiB per message and 1 GiB of file data in total. Relative paths have at most 32 components and 4,096 UTF-8 bytes. Keep mount points outside the snapshot. Keep output, the source journal and the mirror inventory outside it too.

To locate an issue locally, recompute its two report keys from the private aliases supplied in the manifests.

```python
from makotest.shadow import issue_tokens

batch_key, occurrence_key = issue_tokens(
    scope, capture_layer, direction, batch_id, revision, occurrence_id
)
```

The tool checks input coverage. A go-live decision also needs business comparison results and separate authorization to send.

---

## Rehearse a Strom NB refusal

Run the following command from the checkout. The case file identifies a private inbound occurrence, its receipt instant, the receiving NB and the grid and supply facts at receipt. The expected answer independently identifies the scope, batch revision, occurrence, request digest and Vorgangsnummer. Keep these files outside the mirror.

```sh
capture=makotest/tests/fixtures/shadow
makotest/.venv/bin/makotest shadow rehearse \
  --journal "$capture/journal.json" --inventory "$capture/inventory.json" \
  --mirror-root "$capture/mirror" --coverage "$capture/reports/complete.json" \
  --case "$capture/case.json" --expected "$capture/expected.json"
```

The tool rechecks the complete coverage report, selects the verified bytes and runs the NB decision for a consuming Strom MaLo with an attested Stilllegung. The reference reply has PID 55003 and Antwortcode A02. The printed result reports two eligible occurrences, one assessed and one unassessed. The comparison covers the reply PID, Codeliste and code after correlating the parties and transaction and validating the rendered interchange. The generated envelope uses the supplied receipt instant as its simulated clock. Dispatch timing stays unassessed because the example contains no independent dispatch observation. [BDEW Entscheidungsbaum-Diagramme und Codelisten 4.3, chapter 6.6.1, p. 74](https://www.bdew-mako.de/api/downloadFile/12242)

| Status | Exit | Operator action |
|---|---:|---|
| `matched` | 0 | Read the eligible and unassessed counts before drawing a cohort conclusion. |
| `different` | 1 | Compare the expected and actual values in the named fields. |
| `unassessed` | 2 | Use the reason to check scope, receipt, case facts or the capture revision. Regenerate coverage when the private inputs change. |
| `no_candidates` | 0 | The verified window contains zero eligible inbound occurrences. |

Use `--emit summary` for the counts, expected and actual reply, Prüfschritt and reply deadline. For the fixture receipt, the deadline is 2 November at 11:00 Berlin time. The comparison keeps delivery timing unassessed until an independent receipt is available. [BNetzA BK6-24-174, GPKE Teil 2, SD Lieferbeginn, steps 5–6, p. 22](https://bundesnetzagentur.de/DE/Beschlusskammern/1_GZ/BK6-GZ/2024/BK6-24-174/Beschluss/BK6-24-174_GPKE_Teil2_Lesefassung.pdf?__blob=publicationFile&v=1)

Add `--emit answer` to write the validated EDIFACT bytes to standard output. Use a private destination outside the mirror. This output carries the parties and transaction reference. If the evidence cannot be paired, the command leaves standard output empty and writes the reason to standard error. The default rehearsal runs in process.

Add `--makod-workspace "$work/occ-a"` to run the same case through a local `makod` binary on `PATH`. Set `work=$(mktemp -d)` outside the mirror. The JSON report includes the kinds of effects the daemon captured. A repeat reads the original reply bytes. Across fresh workspaces, compare the decoded business fields because makod generates transport references and timestamps. The workspace contains private EDIFACT and ERP data. [Inspect the capture](@/docs/services/makod.md#shadow-capture)

### Review all inbound occurrences

Use `--emit review --review-nb MP_ID` with `--makod-workspace` to export a private cohort for processd. Add `--also CASE EXPECTED [OBSERVATION]` for each additional occurrence. All selections must reconcile to the same coverage fingerprints. An outstanding input retains its own stable identifier and a null assessment. The export includes local evidence digests and business fields. The ordinary report remains suitable for sharing. [Install the cohort](@/docs/services/processd.md#isolated-shadow-review)

Pass `--observation FILE` when the transport custodian has independently verified the positive AS4 receipts for the request and the incumbent reply. Version 1 takes `scope` and two records, `inbound` and `outbound`. Each carries `positive: true`, the wire `sha256`, a `receipt_sha256` locator in the custodian’s archive, and the receiver’s RFC 3339 `received_at`. The importer trusts this normalized export from that custodian. It validates the captured reply’s direction, parties, request reference and business answer and refuses ambiguous pairing. Its timing verdict describes delivery by the incumbent. The reference window has no outbound reply and therefore no timing verdict. The receiver’s time in a positive receipt is the basis for EDIFACT Fristen. [BNetzA, GPKE Teil 1, chapter 7, p. 27](https://www.bundesnetzagentur.de/DE/Beschlusskammern/1_GZ/BK6-GZ/2024/BK6-24-174/Beschluss/BK6-24-174_GPKE_Teil1_Lesefassung.pdf?__blob=publicationFile&v=1)

### Compare two closed transport captures

`makotest shadow pair --incumbent DIR --shadow DIR --case FILE` reads each directory's `journal.json`, `inventory.json` and `mirror/`. Both must independently cover inbound and outbound wire traffic in the same window. For the selected NB request, the result reports agreement (`gleich`), different business fields (`antwort`), or an answer observed only in the shadow or incumbent window (`nur_mako` or `nur_alt`). Two empty answer sets, ambiguous references and incomplete capture remain unassessed. A one-sided observation describes only the covered interval. Use the positive receipts to assess timing.

### Compare an ESA invoice

```sh
settlement=makotest/tests/fixtures/shadow/settlement
makotest shadow invoice --invoice "$settlement/invoice.json" \
  --reference "$settlement/reference.json"
```

The reference records the invoice number, canonical invoice fingerprint, receipt time, order and duplicate checks, expected REMADV and one commercial record per position. The fingerprint is SHA-256 of the UTF-8 bytes of Python's `json.dumps(invoice, sort_keys=True, separators=(",", ":"))`. Each record supplies the position number, article, unit, quantity, agreed EUR unit price, service confirmation and any previous billing reference. Supply decimal values as strings. Use `null` for an unknown price. The command compares cent-rounded line nets and delegates the first-round ESA decision to `invoic-checker`. The example yields **EUR 13.95 and REMADV 33001**. A one-cent position difference remains visible even if the checker accepts the invoice. [BDEW, Entscheidungsbaum-Diagramme und Codelisten 4.3, chapter 8.27.1, pp. 623–628](https://www.bdew-mako.de/api/downloadFile/12242)

## Identifiers

A random 11-digit string is a valid Marktlokations-ID one time in ten, and a
random 16-character string is essentially never a valid EIC. A test that invents
one exercises the rejection path while claiming to test the happy path, so every
family has a constructor:

```python
from makotest import (
    bilanzierungsgebiet_from_prefix, bilanzkreis_from_prefix,
    malo_from_base, mp_id_from_base, resource_id_from_base,
)

malo_from_base("5123869601")                    # '51238696012'
mp_id_from_base("990035700000", "bdew")         # '9900357000003' — Kap. 8.1
mp_id_from_base("401234500002", "gln")          # '4012345000023' — EAN-13
bilanzkreis_from_prefix("11XSWKIEL------")      # EIC Party  — a Bilanzkreis
bilanzierungsgebiet_from_prefix("11YSWKIEL------")  # EIC Area — a Gebiet
resource_id_from_base("nelo", "E000000001")     # 'E0000000019' — Kap. 8.2
```

Two traps the API keeps apart.

**A Marktpartner-ID has two check-digit procedures.** Kap. 2.3 of the BDEW
Anwendungshilfe defines the Lok- und Waggon-Kennzeichnungsverfahren for BDEW- and
DVGW-Codenummern and the GS1/EAN-13 procedure for a GLN. They disagree on almost
every base, and the prefix does not decide it — which is why `mp_id_from_base`
takes the scheme, and `mp_id_check_digit_schemes` returns a **list** (a code can
satisfy both). An empty list means every conformant counterparty refuses it.

A German Strom Bilanzkreis may use an X- or Y-EIC. A Bilanzierungsgebiet requires a Y-EIC. For a Y-EIC, check its registered function to distinguish a balance group from a metering grid area. [BDEW-AWH EIC-Vergabe V1.0, ch. 3.5.1 and 3.6.1, pp. 12–14](https://bdew-codes.de/Content/Files/EIC/Awh_20171218_EIC-Vergabe_V1-0.pdf)

---

## Fristen: four shapes, one table

Regulated processes are deadline-driven, so time is an input, never ambient. The
calendar is BDEW's **conservative-inclusive** one: a day observed as a holiday in
*any* German state is a non-Werktag, and 24.12. and 31.12. count as holidays
(GPKE Teil 1). No Frist is ever computed shorter than the Festlegung requires for
some participant.

### Which date — calendar arithmetic

```python
from makotest import add_werktage, is_werktag, next_werktag

is_werktag("2026-01-06")       # False — Heilige Drei Könige (BY, BW, ST only)
add_werktage("2026-12-24", 2)  # '2026-12-29' — 25. Fr and 26. Sa are holidays,
                               #   27. So closes the weekend, so 28. Mo and 29. Di
                               #   are the two Werktage
next_werktag("2026-11-07")     # '2026-11-09' — Saturday rolls to Monday
```

### Which moment — and there is no single formula

A Werktage Frist runs to the **end** of the *n*-th Werktag, and the rulebook
attaches no end-of-business hour to it: the WiM and GeLi Gas
Aktivitätsdiagramme word it „Ablauf des *n*. WT" and the GPKE sequence diagrams
„spätester **ÜT** ist der *n*. WT nach dem ÜT" — a Übertragungs*tag*. But not
every obligation is that shape, and guessing the shape from the family is the
mistake this table exists to prevent:

| `shape` | Window | Example |
|---|---|---|
| `werktag_at` | a clock time on the *n*-th Werktag after the ÜT | 55001 → 11:00 on the 1. WT |
| `same_day_at` | that clock time **on the ÜT itself**, rolling to the next Werktag when it would already be behind the message | 55013 → 15:00 am ÜT |
| `end_of_werktag` | the **end** of the *n*-th Werktag | 44001 → Ablauf 4. WT; 55039 → 3 WT |
| `same_day` | the ÜT itself, no clock time | defined, but no published obligation uses it |

GPKE alone uses the first two — all 7 `werktag_at` and both `same_day_at`
obligations are GPKE — and they share a clock time: „15:00 Uhr am ÜT" and
„15:00 Uhr des 1. WT nach dem ÜT" are a full day apart, so `werktage` is what
separates them and `o.window` renders the pair. Sizing any of these the same is
wrong in both directions, and the loose direction is silent: it reports a lapsed
Frist as still running.

`same_day_at` carries one exception, in the other direction. A message that
arrives after the cut-off, or on a Saturday, a Sunday or a Feiertag, would resolve
to an instant already behind it — a deadline nobody could have met, reported as a
breach. Those roll to the same clock time on the next Werktag, which is the second
window the Festlegung publishes for the same Prüfidentifikator.

So ask the table:

```python
from makotest import antwort_obligation, antwort_obligations, assert_deadline_is

o = antwort_obligation(55001)
o.family, o.answered_by            # 'gpke', 'NB'
o.shape, o.clock_time, o.werktage  # 'werktag_at', '11:00', 1
o.window                           # '11:00 on the 1. WT'
o.bestaetigung_pid, o.ablehnung_pid, o.ebd   # 55002, 55003, 'E_0622'
o.source        # 'BK6-24-174 GPKE Teil 2, SD Lieferbeginn Prozessschritte 5/6'
o.due_at("2026-03-02T09:00:00Z")   # '2026-03-03T11:00:00+01:00'

antwort_obligations()              # every published obligation, six families
assert_deadline_is(response["deadline"], received=received, pid=55001)
```

`antwort_obligation` returns `None` when no Festlegung this codebase has read
quantifies the window. That is **unknown**, never unbounded — GeLi Gas 44020's
Frist is set per Netzbetreiber, so it is absent rather than guessed.

The **acknowledgement and the business answer are separate clocks** — 45 minutes
versus days for Strom UTILMD. Conflating them is the classic WiM error.

| Function | Window |
|---|---|
| `antwort_deadline(trigger_pid, received)` | the published window for that process |
| `deadline_at_werktage(received, werktage)` | *n* Werktage → end of that Werktag (`end_of_werktag`) |
| `end_of_werktag_after(received, werktage)` | end of the *n*-th Werktag (`end_of_werktag`) |
| `next_werktag_at(received, "11:00")` | clock time on the 1. WT (`werktag_at`) |
| `berlin_instant(date, "09:00")` | that wall clock, with that date's own offset |
| `berlin_day_bounds(date)` | the date's own Berlin midnight-to-midnight span |
| `berlin_mtu_count(date, mtu_minutes)` | market time units the day has — 92, 96 or 100 |
| `format_303(instant)` | the instant as EDIFACT `CCYYMMDDHHMMZZZ` |
| `contrl_due_at(received, anlass)` | CONTRL: 6 hours, 15 minutes for a Strom UTILMD/ORDERS, 45 for a GABi-Gas ALOCAT, deferred to the end of an open Formatumstellung window |
| `aperak_strom_due_at(received)` | 45 minutes on every day but Samstag |
| `aperak_gas_folgeprozess_due_at(received)` | next Werktag 12:00 |
| `aperak_gas_initialprozess_due_at(received)` | 3 Werktage |
| `add_hours(received, hours)` | wall-clock hours — runs through weekends |

The parameter names are keyword-callable and are the ones listed here — the
second argument of `deadline_at_werktage` and `end_of_werktag_after` is
`werktage`, not `n`.

The offset follows the CET/CEST transition; rendering a deadline in UTC hides the
hour that makes it correct, and a *fixed* offset is wrong for half the year —
which is why `berlin_instant` resolves it from the date rather than carrying one.
And no calendar-day approximation is sound: **one** Werktag from Wednesday
30.12.2026 expires Monday 04.01.2027, five calendar days later.

`assert_frist_met(pid, received=…, answered_at=…)` measures an answer against the
same window, and names the Fundstelle when it was late.

---

## Building EDIFACT

The **send date** picks the format version, and the release follows from it.
Pinning a release by hand and validating on a date where a different one is in
force produces findings that describe the mismatch rather than the message.

A builder states what the test knows, and the message is **completed to the
Prüfschablone** of its Prüfidentifikator: every place and data element the
column makes Muss and the call did not name — the Kunde and the Stammdaten of a
55001, the `CTA`/`COM` of an ESA answer, the `STS+Z35` beside an `A50` — is
filled the way the profile's own skeleton fills it. Completion only adds: what
the call states stays, even where the column forbids it, so a knowingly invalid
message is still buildable and validation names what is wrong with it.

```python
from makotest import UtilmdTransaction, build_interchange, build_utilmd

msg = build_utilmd(
    55001,
    sender="4012345000023",
    receiver="9900357000003",
    on="2026-04-01",                     # → release S2.1, DTM+137:202603312200?+00:303
    transactions=[
        UtilmdTransaction(
            "VORGANG-1",                  # IDE+24 — never a location ID
            locations=[("malo", "51238696012")],   # SG5 LOC+Z16; a Gas track writes LOC+172
            dates=[("92", "20260501")],   # SG4 DTM — Beginn zum
        )
    ],
)
wire = build_interchange(
    sender="4012345000023", receiver="9900357000003",
    dar="REF1", messages=[msg], on="2026-04-01",
)
# UNB+UNOC:3+4012345000023:14+9900357000003:500+260401:0000+REF1'…UNZ+1+REF1'
```

A Zuordnung's Bilanzkreis is a whole segment group, so it is named once rather
than assembled:

```python
UtilmdTransaction("VORGANG-1", locations=[("malo", malo)],
                  bilanzkreis="11XBK-EEG------Q")
# → SEQ+Z79+1 · PIA+5+9991000002082:Z11 · CCI+Z66 · CAV+ZV4:::11XBK-EEG------Q
```

The Produkt-Code and the `ZV4` qualifier are fixed by the AHB, so a test writing
them out would be transcribing constants it cannot check. Draw a balance-group EIC with `bilanzkreise()`.

The group is **Muss** on 55001, 55077, 55600, 55601, 55014 and 55608
(`crates/edi-energy/src/builders/utilmd.rs`): without a Bilanzkreis the NB
cannot assign the Marktlokation to the LF. The builder does **not** enforce it —
omitting `bilanzkreis=` emits the `SEQ+Z79` group without its `CAV+ZV4` and the
message still validates, because no AHB row makes the value itself Muss. Assert
it in the test that cares.

An Ablehnung that reports a *third* party's refusal carries a second status:
`antwort_dritter="A32"` writes `SG4 STS+Z35++A32:E_0624`, the Altlieferant's own
ground from its own tree. The AHB makes it Muss on `A50` and `A57`, so a call
naming none gets the column's placeholder. The Codeliste in DE 1131 follows the
column too: a Strom answer names its EBD, a **WiM Gas** answer its `G_…`
Codeliste, and a **GeLi Gas** answer neither — its codes carry no
`wire_codeliste` at all.

`build_utilmd` and `build_mscons` return a **message** (`UNH`…`UNT`); the wire
unit a market partner receives over AS4 is an interchange. The UNB qualifier
after each party ID is derived from the ID — `14` for a GLN, `500` for a BDEW
code — so it cannot contradict it.

| Builder | Produces |
|---|---|
| `build_utilmd` / `build_mscons` | the request or the meter data |
| `build_aperak` / `build_contrl` | an acknowledgement from scratch |
| `build_aperak_for(received)` / `build_contrl_for(received)` | the acknowledgement, parties mirrored and the reference echoed |
| `build_answer(received, answer_pid)` | the Bestätigung or Ablehnung, mirroring the request's SG4 object and references |
| `message_index=` on either | which message of a multi-message interchange is answered |
| `build_remadv` | the answer to an invoice — a Zahlungsavis, or a Rückmeldung with its `AJT` |
| `build_orders` | the WiM / ESA / Sperrung request |
| `build_ordrsp` | the WiM / ESA answer to an ORDERS, with its `SG2 AJT` |
| `build_iftsta` | the WiM status message — `SG15 STS` is a (category, reason) pair |
| `build_quotes` | the ESA Angebot — `bindungsfrist` is a duration, never a date |
| `build_interchange` | the UNB/UNZ envelope |

`release_for(message_type, on, sparte)`, `releases(message_type)` and
`format_versions()` expose what the build can validate against.
`build_skeleton(message_type, sender, receiver, on=..., pruefidentifikator=...)`
returns the profile's own minimal message for one AHB column, which validates
as it stands. An edition the build does not carry raises `LookupError`, with
`message_type`, `release` and `on` as attributes, from it and from
`validate_edifact` alike.

Building and validation are **separate steps**, so a test can construct a
knowingly invalid message and assert that the right rule rejects it.

---

## Validation

```python
from makotest import assert_edifact_valid, assert_rule_fires, validate_edifact

report = validate_edifact(wire, "2026-04-01")
report.envelope.sender_qualifier      # '14' — derived from the party ID
report.envelope.is_structurally_valid # UNZ count and control refs agree
report.messages[0].rules_applied      # did this release apply an AHB column?
report.is_sendable                    # envelope and every message passed sender checks
report.errors[0].position             # 'IDE' — plus [element].component when known
report.errors[0].rule_origin          # 'semantic' — the layer that fired

assert_edifact_valid(wire, on="2026-04-01")
assert_rule_fires(bad, "SEM-UTILMD-LOKATIONS-ID", on="2026-04-01")
```

A missing or inconsistent UNT or UNZ raises `ValueError`. The CLI exits with code 2 and writes the diagnostic to stderr. A valid envelope yields a report for every message. On a multi-message
interchange, read `report.messages[i]` for the PID and findings.

`rules_applied` records whether the selected profile applied an AHB column to
that message. Other validation layers can still report errors when the column
is missing. `assert_edifact_valid` requires receiver validity and an applied
column for each message. Use `assert_rules_applied` to check coverage even
when you expect a validation error.

`rule_origin` separates a **syntax** failure (`parse`, `directory`) from an
**application** one (`mig`, `ahb`, `semantic`, `custom`). That is the distinction
between an interchange a counterparty answers with a CONTRL and one it answers
with an APERAK.

### Two failures, two exceptions

`AssertionError` means the **system under test** is wrong. `ValueError` means the
**test** is — a Prüfidentifikator with no published Frist, an event pattern the
catalog cannot satisfy, two mutually exclusive arguments. An assertion that
cannot fail is this toolkit's central failure mode, and it should not look like a
system defect.

---

## CloudEvents

Event assertions check the pattern against the event catalogue before reading
the stream. A mistyped event name raises `ValueError` even when the assertion
expects no matching event.

```python
from makotest import assert_event_emitted, assert_no_event_emitted, find_events

found = assert_event_emitted(webhook_bodies, "de.mako.engine.process.*", subject=malo)
found["data"]["status"]

assert_no_event_emitted(webhook_bodies, "de.mako.engine.antwortfrist.abgelaufen")
find_events(webhook_bodies, "de.mako.billing.*")   # every type with this prefix
```

A pattern the catalog cannot satisfy raises rather than filtering to nothing —
otherwise `assert_no_event_emitted` passes on a typo, forever.

`assert_cloudevent` checks the envelope against CloudEvents 1.0:

| Check | Why |
|---|---|
| the four required context attributes present, `specversion == "1.0"` | a receiver rejects the event otherwise |
| `time` present and RFC 3339 | optional in the spec, demanded here: an event that cannot be placed on the clock cannot be reconciled against a Frist |
| `type` is in the platform's catalog | an invented or retired type matches nothing, silently |
| extension keys are §3.3-legal | lowercase alphanumeric, and never a core attribute — a collision serialises the key twice |
| `data` and `data_base64` are not both present | §3.1 makes them exclusive: two payloads, no rule for which one wins |

`data_base64` is the one JSON-format member that is neither a context attribute
nor a legal extension name, and it is accepted — an envelope check that knew only
the other members would reject a conformant binary event.

| Function | Answers |
|---|---|
| `event_types()` | every declared type, sorted |
| `event_type_exists(t)` | is this a real type, or a typo/rename? |
| `event_matches(pattern, t)` | would this subscription deliver that event? |
| `event_types_matching(pattern)` | everything it would deliver — empty means a dead subscription |

---

## Counterparty simulators

Each simulator models what a counterparty *does* — including what it does not do.
Silence is the mode worth having: a platform that never sees it is never tested
against its own Fristen, and that is where regulated processes fail.

```python
def test_nb_bestaetigt(nb_sim, anmeldung):
    nb_sim.on(55001).bestaetigung(antwort_code="A51", ebd="E_0623")
    reply = nb_sim.receive(anmeldung, received_at="2026-03-02T09:00:00Z")

    assert reply.pid == 55002
    assert reply.due_at == "2026-03-03T11:00:00+01:00"
    platform.ingest(reply.business)      # a real interchange, not a dict

def test_frist_faellt(nb_sim, anmeldung):
    nb_sim.on(55001).timeout()           # no answer, not even an acknowledgement
    assert not nb_sim.receive(anmeldung)

def test_verspaetete_antwort(nb_sim, anmeldung):
    nb_sim.on(55001).bestaetigung(delay_werktage=3)   # right message, wrong day
    reply = nb_sim.receive(anmeldung, received_at="2026-03-02T09:00:00Z")
    assert reply.answered_at > reply.due_at
```

The reply is a **rendered interchange**, built by the platform's own builders with
the parties mirrored and the request's SG4 `IDE` object and `RFF` references
echoed. An unconfigured partner acknowledges but sends no business answer, so a
forgotten binding exercises the deadline path rather than quietly passing.

### It remembers what it accepted

A Netzbetreiber holding an open Vorgang for a Marktlokation does not answer a
second Anmeldung for it the way it answered the first — `E_0622` publishes `A06`
„Andere Anmeldung in Bearbeitung" for exactly that. Without that memory, a
platform that re-sends a request it has already had confirmed is never
contradicted and the test still passes.

```python
nb_sim.on(55001).bestaetigung(antwort_code="A51", ebd="E_0623")
nb_sim.on(55001).bei_offenem_vorgang().ablehnung(
    antwort_code="A06", process_dates=[("Z07", "20260501")]
)

nb_sim.receive(anmeldung).pid          # 55002 — confirmed, Vorgang opened
nb_sim.receive(anmeldung).pid          # 55003 — A06, the repeat meets it
nb_sim.vorgaenge.schliessen(malo)      # Storno; the next request is a first one
```

Only a **Bestätigung** opens a Vorgang: an Ablehnung leaves the Lokation free,
because the refusal is the reason to resend and a counterparty still holding it
would refuse the correction too. The register is keyed on the **Lokation**, never
the Vorgangsnummer — that is the *sender's* reference and a duplicate carries a
new one, so keying on it would make every duplicate look like a first request.
A repeat binding falls back to the unconditional one when the Lokation is free,
so binding only the repeat case cannot silently answer nothing.
`sim.vorgaenge.offene` is the assertion surface.

### Reading an answer back

`MessageReport.vorgaenge` exposes the SG4 Vorgänge of a parsed message, so a test
asserts on content rather than matching raw bytes — where `LOC+Z16` and `LOC+Z17`
differ by one character and a substring check passes on the wrong one.

```python
v = validate_edifact(reply.business, on="2026-04-01").messages[0].vorgaenge[0]
v.vorgangsnummer          # echoed from the request
v.location("melo")        # asked by type, never by position
v.iso_date("92")          # '2026-05-01'
v.antwort_code, v.antwort_codeliste     # 'A06', 'E_0622'
```

`dates` and `date()` stay **raw**: UTILMD SG4 dates are DE 2379 format `303`, so
the wire carries `CCYYMMDDHHMMZZZ` and a zone-less `303` is malformed — a
normalised view would hide that. `iso_date()` answers which day the Vorgang
names.

### Misbehaving on purpose

Four ways for a partner to misbehave, because a platform that only ever sees a
punctual conformant one has never had its Fristüberwachung exercised:
`.timeout()` says nothing at all, `.antwort(pid=…)` answers with a PID the AHB
does not assign, `delay_werktage=` sends a *conformant* answer after the window
has closed, and `strict=False` on the constructor answers a request the partner
should have refused.

An interchange carries several messages, each a separate Vorgang. The reply
answers **all** of them, in one interchange, and every accessor that could only
describe one — `reply.pid`, `reply.antwort_code`, `reply.due_at` — raises rather
than speaking for the rest; read `reply.pids`, `reply.antwort_codes`,
`reply.due_ats`. The deadline is per Vorgang because the window is a property of
the *request*: a 55001 and a 55004 in one interchange run on two clocks. Each outbound interchange gets its own
Datenaustauschreferenz from a per-simulator counter: UNB DE0020 identifies the
interchange to the receiver, so a reused one is a duplicate every conformant
receiver may discard.

Answers bind to **request** PIDs. `.on(55002)` raises — 55002 answers 55001 and
is not something a partner can be asked — and the refusal sits on `.on()` because
`.timeout()` and `.antwort()` never consult the answer table.

### The answer PIDs are not guessed

`MarktpartnerSim` resolves its answer from the AHB table in `edi-energy` — the
same table `mako-gpke` and `mako-geli-gas` derive their outbound response PID
from, pinned by conformance tests on both sides. A simulator computing
`Anfrage + 1` would be wrong twice over:

| Anfrage | Bestätigung | Ablehnung | Why |
|---|---|---|---|
| 55001 | 55002 | 55003 | the regular pattern |
| 55077 | 55078 | **55080** | 55079 is unassigned |
| 44020 | 44021 | **none** | confirmable, never rejectable |
| 44019 | none | none | neither answer exists |

`.antwort(pid=...)` bypasses the table when the *point* of the test is an
adversarial answer — a counterparty replying with the wrong PID is a thing that
happens, and a platform should reject it. `assert_answer_pid` is the assertion
for the conformant case.

An Ablehnung states its Antwortcode on the wire, in `SG4 STS+E01` — see
[Antwortcodes](#antwortcodes) below.

## Antwortcodes

The answer PID says a counterparty refused; the **Antwortcode** says why, and it
rides `SG4 STS+E01` — DE 9013 the code, DE 1131 the Codeliste it came from. The
AHB marks the segment Muss on every Antwortnachricht.

```python
from makotest import antwort_code, antwort_codes, antwort_codes_for_pid

c = antwort_code("E_0622", "A06")
c.bedeutung           # 'Andere Anmeldung in Bearbeitung (Prüfschritt 70)'
c.cluster             # 'ABLEHNUNG'
c.ist_zustimmung      # False
c.wire_codeliste      # 'E_0622' — what DE 1131 carries
c.braucht_bemerkung   # does the BDEW demand an FTX+ACB alongside?

antwort_codes("E_0623")        # the tree's whole outcome space
antwort_codes_for_pid(55001)   # via the tree the answer-Frist table names
```

Three properties are why the catalogue is bound rather than written down as
strings in a test.

The catalogue serves **three wires**: `SG4 STS+E01` on a UTILMD, `AJT` on a
REMADV, `SG2 AJT` on an ORDRSP. One `antwort_code(tree, code)` for all of them.

Which matters because an obligation whose answer message type cannot be built is
one no test can answer. All **75** published obligations are answerable — UTILMD
45, ORDRSP 14, IFTSTA 9, QUOTES 5, ORDERS 1, UTILTS 1 — and
`TestCoverage::test_every_published_obligation_is_answerable`
(`makotest/tests/test_wim_esa.py`) holds it there.

**A code has no meaning without its tree.** `A02` is „Vorlauffrist nicht
eingehalten" in `E_0607` and „Marktlokation nimmt nicht an der Marktkommunikation
teil" in `E_0622`. Every lookup names the tree, and so does the assertion:

```python
assert_antwort_code(reply.antwort_code, ebd="E_0622", accepted=False)
```

**The Cluster decides which PID carries the answer** — a property of the code,
not a boolean the test supplies. `ist_zustimmung` is `None` off the agreement
axis: `E_0595` states whether a Stammdatenänderung follows, and reading that as a
refusal inverts the answer.

**DE 1131 is not always the EBD number.** Every WiM MSB-Wechsel,
Weiterverpflichtung, Gerätewechselabsicht and Geräteübernahme answer publishes
through a separately numbered Codeliste, and the cluster picks which one —
`E_0200` names `S_0090` on a Zustimmung and `S_0054` on an Ablehnung. Writing the
EBD number instead is a rejected message. A **GeLi Gas** answer names nothing at
all: the Gas MIG does not require DE 1131, so `wire_codeliste` is `None` there
and the segment carries the code alone.

A code brings its conditional segments with it, and the AHB layer checks them:
`A06` obliges a `SG4 DTM+Z07` on the 55003 carrying it, and a code flagged
`braucht_bemerkung` is incomplete without an `FTX+ACB`. The simulator refuses to
bind an answer that would omit either, so the omission surfaces where the test
is written rather than at the receiver.

Not every code that names a segment names the FTX: Gas `Z35` obliges the second
`SG4 STS` — the Altlieferant's own refusal — and `A50` does the same on Strom.

```python
nb_sim.on(55001).ablehnung(antwort_code="A06", process_dates=[("Z07", "20260501")])
nb_sim.on(55001).ablehnung(antwort_code="A05", bemerkung="Abweichung: …")
```

**One PID can be decided by a chain of trees.** The answer-Frist table names one,
and `antwort_codes_for_pid` returns that one's codes. A GPKE Anmeldung runs the
Vorprüfung `E_0622` — refusals only — before `E_0623` decides the Lieferbeginn,
so confirming a 55001 means naming `ebd="E_0623"`. Inferring the rest of a chain
would mean writing down a mapping no document states.

Every root-to-leaf path through an EBD ends at a published code, so a tree's
Codeliste *is* the outcome space a platform has to handle — which makes "which
answers should be tested" derivable rather than a judgement call.
`makotest.strategies.antwort_codes(ebd=…)` draws from it, and `makotest codes`
prints it.

---

### BIKO, MGV and iMSys

`BikoSim` receives MaBiS Summenzeitreihen and answers with an APERAK — an
acceptance, or a Klärfall **queued rather than sticky**, so the re-submission
after Clearing can be asserted. An interchange carries several series, each its
own settlement, and each is assessed and acknowledged separately: `RFF+ACW` names
one UNH, so one APERAK could only ever speak for one of them. It refuses anything not addressed to a
Bilanzkoordinator: a UTILMD, or an MSCONS outside 13003 / 13010–13012, is a
Messwesen message for a Netzbetreiber, and a simulator that accepted one would
make every assertion downstream of that acceptance meaningless.

`MgvSim` is the Marktgebietsverantwortlicher a Gas-Netzbetreiber bills its
aggregierte Mehr-/Mindermengen to (INVOIC 31007 / 31008). It answers the way the
Gas AHBs do: a CONTRL on every interchange, negative on a MIG finding or a
foreign recipient; an APERAK only on a Verarbeitbarkeitsfehler, since Gas sends
no Anerkennungsmeldung (APERAK AHB 1.1 Kap. 2.3); and a REMADV — 33001
Zahlungsavis for the whole amount, or 33002 Abweisung with its `G_0080` code from
`E_0802`. `reject_next` queues one refusal. ALOCAT is not received: makotest's
core does not read DVGW formats.

`ImsysSim` models the SMGW compliance surface a platform has to react to: TAF
profile, CLS channel state, certificate expiry and revocation, and
Zählerstandsgang gaps and qualities. It does not reimplement BSI TR-03109 crypto.

The TAF names are the official ones from BSI TR-03109-1 (TAF 16 from the separate
Implementierungshinweis; there is no TAF 15), because the number alone is
ambiguous where it matters. Steering needs **TAF-11** („Steuerung von
unterbrechbaren Verbrauchseinrichtungen und Erzeugungsanlagen"); TAF-14 is
„Hochfrequente Messwertbereitstellung für Mehrwertdienste" — a fast read-out, not
a control path — so a gateway ordered under it opens no CLS channel.

`Zaehlerstandsgang.as_direct_push()` renders a delivery as the request **body** a
platform's SMGW ingest endpoint accepts, over the Europe/Berlin local day, with
one value per market time unit that day really has. A 96-value series on the
23-hour March day is refused rather than laid out past midnight.

`Zaehlerstandsgang.as_mscons()` renders the same delivery on the wire instead —
**one `QTY` per interval, each carrying its own measurement period**:

```python
gang = imsys_sim.deliver("2026-10-25", werte=lastgang.day("2026-10-25"))
msg = gang.as_mscons(pruefidentifikator=13025, sender_mp_id=MSB,
                     receiver_mp_id=LF, on="2026-04-01", malo_id=malo)
assert_edifact_valid(build_interchange(..., messages=[msg], ...), on="2026-04-01")
```

Interval data needs `intervals=`, never `quantities=`. A bare `QTY` states a
magnitude with **no time reference**, so a receiver cannot place it on the
settlement grid; the Lastgang and Summenzeitreihe columns make the `SG10`
Messperiode Muss on every value, and `build_mscons` refuses a bare quantity
there rather than complete it with a period nobody measured. Gaps stay absent
here too, so the Ersatzwert path is what a receiver has to take.

Three states, three obligations, and a platform has to tell them apart:

| | On the wire | What the platform owes |
|---|---|---|
| a **Lücke** | the interval is absent | form an Ersatzwert; a zero would be settled against |
| `quality="SUBSTITUTED"` | present, stamped | bill it — it *is* the Ersatzwert. § 40a Abs. 2 EnWG lets a bill rest on a Verbrauchsschätzung, stated under an „ausdrücklichem und optisch besonders hervorgehobenem Hinweis" (Satz 3) |
| `quality="FAULTY"` | present, stamped | do not bill it, and substitute |

Values are decimal strings: energy is a decimal quantity, and a JSON float
carries a binary rounding error into whatever the platform settles against.

---

## pytest plugin

The plugin registers through the standard `pytest11` entry point — no
`conftest.py` wiring.

```python
def test_frist_is_met(frozen_clock, nb_sim, makotest_on):
    frozen_clock.advance_werktage(4)   # BDEW calendar, not naive +4 days
    reply = nb_sim.receive(anmeldung, received_at=frozen_clock.instant)
```

`frozen_clock` is a **Berlin local time and resolves its offset on every move**.
A German wall clock is `+01:00` for part of the year and `+02:00` for the rest, so
a clock carrying the offset it was constructed with reports `09:00+01:00` after
advancing into summer time — an instant an hour off the wall clock it claims, in
the same direction for every deadline asserted against it. Every dated fixture is
anchored to `--makotest-on`, so one test is never about two days.

| | |
|---|---|
| **Fixtures** | `epex`, `lastgang`, `nb_sim`, `biko_sim`, `mgv_sim`, `imsys_sim`, `frozen_clock`, `makotest_seed`, `makotest_on`, `mako_endpoint` |
| **Markers** | `@pytest.mark.regulatory("GPKE Teil 2")`, `@pytest.mark.requires_docker` |
| **Options** | `--makotest-on ISO_DATE`, `--makotest-seed N`, `--mako-endpoint URL` |

`--makotest-on` pins the BDEW format version for the whole session, so re-running
a suite on a future date shows what the next Formatumstellung breaks. It refuses
a date no compiled profile covers **for every message type the fixtures build**
rather than validating nothing — a gap between two format versions is otherwise
discovered as a build failure in whichever test happens to need that type.

`--hypothesis-profile=makotest` selects a registered profile with `deadline=None`
and `derandomize=True`. A strategy here draws through the Rust core, and
Hypothesis' 200 ms per-example deadline is written for pure functions: it reports
a loaded machine as a defect in the system under test.

pytest is an **optional** dependency: `pyproject.toml` declares no runtime
dependencies at all, and the one import outside `makotest.plugin` — the
`register_assert_rewrite` call in `__init__.py` — is guarded by `try/except
ImportError`. The generators and simulators are plain objects usable from a
script or notebook, so a demo and a CI test drive the same code path.

---

## Property-based testing

```python
from hypothesis import given
from makotest.strategies import malo_ids, pruefidentifikatoren

@given(malo=malo_ids(), pid=pruefidentifikatoren(message_type="UTILMD"))
def test_every_utilmd_roundtrips(malo, pid):
    ...
```

Needs the `hypothesis` extra. Every strategy constructs its values through the
Rust core, which is the point: a drawn value is one the platform **accepts**.

| Strategy | Draws |
|---|---|
| `malo_ids()` | check-digit-valid 11-digit Marktlokations-IDs |
| `melo_ids(country=…)` | 33-character Messlokations-IDs |
| `marktpartner_ids(kind=…)` | BDEW (`99…`), DVGW (`98…`) or GLN codes, each with its own check digit |
| `bilanzkreise()` | X- or Y-EICs with a valid check character |
| `bilanzierungsgebiete()` | EIC **Area** codes (`11Y…`) |
| `resource_ids(kind=…)` | the seven Identifikatoren Kap. 8.2 families: `nelo`, `nebe`, `cr`, `sg`, `sr`, `tr`, `paket` |
| `pruefidentifikatoren(message_type=…, sparte=…, on=…)` | PIDs with real AHB rules |
| `antwort_pids()` | inbound PIDs with a published answer Frist |
| `antwort_codes(ebd=…, accepted=…)` | Antwortcodes that Entscheidungsbaum publishes |
| `werktage()` | dates that are Werktage under the BDEW calendar |
| `zeitreihen(on=… \| periods=…)` | kWh series, one value per MTU of that Berlin day |

`pruefidentifikatoren()` yields only PIDs the compiled profiles carry AHB rules
for; passing `on=` narrows it to the profile **active on that date**, which is
what a message sent then is really validated against. Without `message_type=`
the pool spans **every** type the BDEW assigns Prüfidentifikatoren to — asked of
`pid_carrying_message_types()` rather than listed, because a hand-kept subset
would quietly stop a property from ever drawing an IFTSTA or QUOTES PID while
still claiming to cover what the build validates.

`message_types_of(pid)` lists the message types with that published column. COMDIS owns 29001 and 29002. An APERAK selects its column by BGM DE 1001 (APERAK AHB 1.1, ch. 3, pp. 26–27).

---

## EPEX curves

Deterministic day-ahead curves in the MTU-keyed shape a platform ingests, with
**negative prices supported** — load-bearing for §51 EEG Vergütungsausfall and
§41a EnWG dynamic-tariff caps.

```python
from makotest.generators import EpexGenerator

sim = EpexGenerator(seed=42)
sim.mtu_count("2026-10-25")                     # 100 — a 25-hour local day
list(sim.day("2026-11-01", profile="winter_peak"))
list(sim.day("2026-06-21", profile="solar_glut", negative_hours=6))
```

A delivery day is a **Europe/Berlin calendar day**, and two a year are not 24
hours long: the last Sunday in March has 23 and the last in October 25 — 92 and
100 quarter-hourly MTUs. Assuming 96 invents four MTUs in March and drops four in
October, mid-day, where a curve still looks plausible and a settlement quietly
comes out wrong. The day boundary comes from the platform's own timezone
resolution, so a curve and the Fristen it is asserted against cannot disagree
about when a day starts.

Profiles: `flat`, `winter_peak`, `solar_glut`, `volatile`. The same seed
reproduces a curve exactly, and day order does not affect output.

Curves are synthetic test fixtures — never present them as market data.

## Lastgang curves

`LastgangGenerator` produces consumption and feed-in in the same MTU-keyed
shape, so a gateway delivery or an MSCONS carries a plausible day rather than a
flat line.

```python
from makotest.generators import LastgangGenerator

gen = LastgangGenerator(seed=42)
werte = gen.day("2026-10-25", profile="haushalt", jahresmenge_kwh=3500)
len(werte)                                    # 100 — a 25-hour local day
imsys_sim.deliver("2026-10-25", werte=werte)  # feeds the gateway unchanged
```

| Profile | Shape | Season |
|---|---|---|
| `haushalt` | morning and a dominant evening peak | heavier in winter |
| `gewerbe` | flat through business hours | mildly winter |
| `waermepumpe` | night window, small afternoon shoulder | steeply winter |
| `pv_einspeisung` | one midday bell, dark after sunset | strongly summer |

**These are not Standardlastprofile.** The BDEW SLPs (H0, G0–G6, L0–L2) are
published coefficient tables and this build does not carry them, so the profiles
are named for their shape rather than for an SLP class — a generator calling
itself `H0` while inventing the coefficients would make every settlement
asserted against it look authoritative and be wrong. Use these for ingest,
Ersatzwertbildung and settlement plumbing; for a figure that has to match a
published profile, take the profile.

The day's total is the annual quantity spread over 365 days and weighted by a
seasonal factor that averages to 1.0 across the year, and the scaling happens
*after* the noise — so `streuung` changes the shape and never the stated total.
Values are non-negative, `pv_einspeisung` included: it is generation at its own
register, and which sign a platform settles it under is the platform's
convention.

---

## Business-object assertions

```python
from makotest import assert_bo4e_generation_matches, assert_invoice_reconciles

assert_bo4e_generation_matches(platform.bo4e_version)
assert_invoice_reconciles(rechnung)
```

`assert_invoice_reconciles` checks four identities, each only when both of its
sides are stated — a partial invoice is asserted for what it states rather than
failing on what it omits:

| Identity | Reads |
|---|---|
| `Σ teilsummeNetto` = `gesamtnetto` | the positions add up |
| `Σ teilsummeSteuer.steuerwert` = `gesamtsteuer` | the VAT lines add up |
| `gesamtnetto + gesamtsteuer` = `gesamtbrutto` | net and gross agree |
| `gesamtbrutto − vorausgezahlt − rabattBrutto` = `zuZahlen` | the amount demanded |

Checking only the first is the trap worth naming: an invoice whose positions add
up and whose `zuZahlen` is wrong is the defect that reaches a customer, because
the positions are what a reviewer reads and `zuZahlen` is what gets collected.

The expected BO4E generation is asked of the linked `rubo4e` rather than written
down, so it cannot drift from the crates the wheel bundles. Testing one
generation's objects against a platform on another produces passes that mean
nothing.

An invoice stating none of the four raises `ValueError`: with nothing to
reconcile there is nothing to fail on, and a silent pass over an empty or
misspelled mapping is the vacuous assertion this toolkit exists to prevent.

Money is compared as `Decimal`, never `float`. A cent is not representable in
binary floating point, and an invoice assertion that drifts in the last place is
worse than no assertion. The default tolerance is one cent, because each total is
independently rounded; pass `tolerance_eur="0"` to demand exact agreement.

---

## Development

`makotest` is a member of the mako Cargo workspace and builds with
[maturin](https://www.maturin.rs/):

```bash
just test-makotest      # maturin develop + pytest
just lint-makotest      # ruff check + format check
just build-makotest     # release wheel
```

`pyo3/extension-module` is deliberately **not** a Cargo feature — maturin enables
it at build time. Declaring it would make `cargo test --workspace --all-features`
link the Rust test harness against it and fail on undefined Python symbols. CI
exercises both paths.

`py.typed` ships with the wheel, so `_native.pyi` is the only thing a consumer's
type checker sees. A test pins it against the compiled module in both directions.

---

## Scope

makotest covers the Rust core (identifiers, the Werktag calendar and Berlin-day
arithmetic, the published answer-Frist table, Prüfidentifikator and release
introspection, the AHB answer table, the Entscheidungsbaum Codelisten, EDIFACT
build + interchange + validation, the CloudEvents catalog), the EPEX, Lastgang and archive generators, the Marktpartner /
BIKO / iMSys simulators, hypothesis strategies, domain assertions, the pytest plugin and the
`makotest` CLI.

The Marktpartner simulator is a plain object with `receive()` and carries no AS4
transport of its own: a transport layers on top of it, so it is never a
dependency of the many tests that do not need one.

The package version tracks `workspace.package.version` through Cargo.toml, so the
wheel and the crates it binds can never report different versions.
