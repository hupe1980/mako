+++
title = "Verify a BDEW format release"
description = "Verify a BDEW EDIFACT format release against its MIG and AHB, compare Word and PDF readings, and check which message types change at cutover."
weight = 12
+++
Apply the release to each message type named in the BNetzA notice. Import its MIG and AHB, check the affected PIDs, and verify messages against the profile that applies on the cutover date.

A cutover starts from the BNetzA Mitteilung that publishes it, and a Mitteilung
can publish nothing for EDIFACT. [Mitteilung Nr. 58](https://www.bundesnetzagentur.de/DE/Beschlusskammern/BK06/BK6_83_Zug_Mess/835_mitteilungen_datenformate/Mitteilung_58/Mitteilung_Nr_58.html) (01.10.2026) is
one: for **01.04.2027** „Zum 1. Oktober 2026 erfolgt keine Veröffentlichung
neuer Dokumente. Damit ergibt sich zum 1. April 2027 kein Anpassungsbedarf" —
for EDIFACT, the API-Webdienste and the EBD alike. That cycle binds only
**ActivationDocument AWT 1.1g** (Redispatch XML, `redispatch-xml`) and
**Regelungen zum Übertragungsweg 1.11** (certificate use for mTLS), neither of
which is a profile under `crates/edi-energy/profiles`, so this playbook does not
run for it. The same Mitteilung keeps **UTILTS** („Die UTILTS bleibt damit
erhalten"), limits the API-Webdienste to MaLo-Ident and Steuern, and puts the
MaBiS-Hub Anwendungsfälle in EDIFACT.

---

## Prerequisites

- Use the Poppler version in `xtask/pdftotext-version`. Check both `pdftotext -v` and `pdftohtml -v`.
- The BDEW PDFs live in a local mirror that `cargo xtask sync-regulatories
  --download` populates (Step 0); they are third-party publications and not in
  the repository.

---

## Check the generated messages

```sh
cargo test -p edi-energy --all-features --test it generated_corpus::all_binding_columns -- --ignored --nocapture
```

Start with the edition and case in the report. Each accepted mutation must produce a blocking finding at the expected place. Disabling that requirement or field occurrence must remove the finding.

| Report entry | How to read it |
|---|---|
| Blocking rule ID | A field suffix such as `#0` identifies the first occurrence of that data element in the layout. |
| Rejected segment candidates | A survivor moved to another MIG position or parent. Exclude these from successful mutations, even if the expected error fired. |
| Preserved ownership | A discriminator changed and every segment kept its owner. These mutations already count in their field classes. |
| Excluded positions | The reason is specific to the generated message. A code check can succeed while the format branch still needs a witness. |

Review changes to `crates/edi-energy/tests/it/mutation_coverage.json` by edition and class. Every class has a minimum except rejected deletions, which have a maximum. Inspect the affected rules before changing a bound.

The per-transaction counts include standalone requirements for each SG4 IDE (UTILMD AHB Strom 2.2, ch. 8.1, pp. 61–62). Compound conditions have their own counters. The PARTIN regression checks missing and mismatched addresses in a message with both telephone and email entries. Each finding must identify the affected COM occurrence (PARTIN AHB 1.1, ch. 5.1, p. 16).

## Compare the decision trees

Run `cargo xtask check-oracle /path/to/FV2610` with an edition from the [independent decision-tree index](https://github.com/Hochfrequenz/machine-readable_entscheidungsbaumdiagramme). The report counts binding PID/tree pairs, verified runtime reply PIDs and documented omissions separately. The weekly audit checks FV2510, FV2604 and FV2610 against the pinned index revision.

It requires the 41 audited reply PIDs shared by all three editions and 25 additional replies in both 2026 editions. The counts include four COMDIS and REMADV columns scoped to 18 bindings across the three supported invoice families. Other invoice relationships can use the same columns.

For 21047 the audit reports five Abrechnungsdaten request paths separately and checks which recipient each tree permits (IFTSTA AHB 2.0h ch. 7.7 p. 96 and 2.1 ch. 7.7 p. 62). A missing runtime answer fails the audit even if all the remaining mappings agree.

## Step 0 — See what changed upstream

```bash
cargo xtask sync-regulatories
```

Reports every document in force that the mirror does not hold —
a new Formatversion appears as a block of MIG/AHB entries sharing a
`valid_from`. Add `--download` to fetch them; `--offline` checks the mirror
against its manifest without the network.

> A corrected document keeps its version number, so only the manifest's content
> hash can tell you a local copy is stale. Such a file is reported as *changed
> since it was mirrored*.
>
> BDEW issues a correction in two ways, and the report names both. Under the
> **same catalogue id** with a new `fileId` or `correctionDate`, the entry is
> *reissued upstream*, and `--download` fetches it over the file it corrects.
> Under a **new catalogue id** with an unchanged title — the Redispatch
> Änderungshistorie is republished this way — it is *in force upstream but not
> mirrored*: a file the manifest already gives to another id never stands in for
> it, and the new edition lands beside the old one.

---

## Before the documents bind — the consultation as a candidate

A consultation publishes the next release's documents as a
**Konsultationsfassung** months before they bind. It is imported as a
**candidate**, never as a profile: everything under
`crates/edi-energy/profiles/` is embedded by `build.rs` as a selectable
Release of the published crate, and a Konsultationsfassung is never binding.
Candidates live in `candidates/` at the workspace root and are read at runtime
only.

1. Create `candidates/sources.json` with the first consultation. Under `candidates`,
   key each entry by `<message-type>/<fv>`. Record the versions, track, application date and filenames.
   Use `shasum -a 256` on the reviewed PDFs for `mig_sha256` and `ahb_sha256`.
   Set `status` to `Konsultationsfassung` and `against` to the binding directory
   name for that track (e.g. `fv20261001` for UTILMD Strom).
2. Set `candidate_fv` and `binding_fv` to those directory names. For UTILMD, run

   ```bash
   cargo xtask import-profiles --candidate "utilmd/$candidate_fv"
   cargo xtask import-profiles --check --candidate "utilmd/$candidate_fv"
   cargo xtask profile-diff utilmd "$binding_fv" "$candidate_fv" --candidate --json
   cargo xtask validate-profiles
   ```

   The import writes `mig.json`, `ahb.json` and `candidate.json` under
   `candidates/utilmd/$candidate_fv/`. The manifest records the source PDF
   hashes and the added, removed and changed PIDs. A shared MIG structure or
   PID-rule change selects every retained PID for replay.
3. Read the [candidate preview](#read-the-candidate-preview) on the operator's
   interchange archive. Each file holds one interchange and follows the naming
   convention in Allgemeine Festlegungen 6.1d, Kap. 2.12.

When the binding documents are published, the release runs through Step 1
onwards like any other, and the candidate directory is deleted.

---

## Step 1 — Name the profile

Add one entry per moving message type and track under `profiles` in
`crates/edi-energy/profiles/sources.json`. The commands below use the published
October 2026 UTILMD Strom profile as their example.

```json
{
  "utilmd/fv20261001": {
    "release": "S2.2",
    "track": "Strom",
    "valid_from": "2026-10-01",
    "publikationsdatum": "2026-04-01",
    "ahb_version": "2.2",
    "mig": "UTILMD_MIG_Strom_S2.2_-_konsolidierte_Lesefassung_mit_Fehlerkorrekturen_Stand_06.08.2026.pdf",
    "ahb": "UTILMD_AHB_Strom_2.2_-_konsolidierte_Lesefassung_mit_Fehlerkorrekturen_Stand_29.06.2026.pdf"
  }
}
```

The directory name is the Anwendungszeitpunkt; the two documents are the file
names `sync-regulatories` mirrored. Give the predecessor its `valid_until`
(the day before).

When the Mitteilung gives the release a publication date off the Allgemeine
Festlegungen 6.1d Kap. 2.5 timetable, add `"publikation_quelle"` naming it —
`"BNetzA Mitteilung Nr. <n> (<Datum>)"` or the Mitteilung's
bundesnetzagentur.de URL. `validate-profiles` refuses an off-timetable date
without it, and a `publikation_quelle` that names no Mitteilung.

---

## Step 2 — Import it from the PDFs

```bash
cargo xtask import-profiles --profile utilmd/fv20261001
```

The importer reads the MIG's Nachrichtenstruktur and every Segmentlayout, and
the AHB's tables column by column, and writes `mig.json` and `ahb.json`. It
refuses what it cannot read rather than guessing — a status that lands between
two columns, an AHB row naming a segment `Nr` the MIG has no place for, a column
without `UNH`. When it refuses:

```bash
BDEW_DEBUG=1 cargo xtask import-profiles --profile utilmd/fv20261001   # every row, its columns and cells
cargo xtask pdf-grid path/to/consultation-AHB.pdf                   # the grid the reader sees
```

The fix belongs in `xtask/src/bdew/`, never in the JSON.

A document defect the importer works around is printed as `warn` — the places
where AHB and profile differ. Two are evidenced and handled: an `SG27 MOA` row
without a status in INVOIC AHB 1.0b takes it from the MIG, and an operand cell
without its letter (UTILTS AHB 1.1 `SG8 DTM` DE 2379) takes the letter its
sibling column prints. Any other defect, and any Bedingung cited without its
text, fails the import.

Then read the delta against the predecessor:

```bash
cargo xtask profile-diff utilmd fv20251001 fv20261001
cargo xtask profile-diff utilmd fv20251001 fv20261001 --pid 55001
```

It lists Prüfidentifikatoren that appeared or were withdrawn and, per PID, the
places whose status changed, codes that gained or lost an operand, and rewritten
Bedingungen and Pakete. Places are named by position and MIG name (`SG4
Vorgangs-Identifikation / STS Transaktionsgrund`), since the MIG renumbers its
segments between versions. Put it in the PR summary.

---

### Cross-check a Word reading

If the reader reports a case row or continuation table at an XML byte offset, inspect that position in the uncompressed `word/document.xml`. Check that the row has case cells and that each case centre remains inside the case area, with the condition heading over the definition cell. A matching first-column width alone cannot establish continuity.

Read the public Word editions of the MIG and AHB independently, then resolve differences against the binding PDFs. Use matching editions from the local mirror:

```bash
mirror=regulatories/bdew-mako
cargo xtask import-profiles --from-docx --profile aperak/fv20261001 \
  --mig-docx "$mirror/APERAK_MIG_2.2_-_informatorische_Lesefassung.docx" \
  --ahb-docx "$mirror/APERAK_AHB_1.1_-_informatorische_Lesefassung.docx" \
  --output "$(mktemp -d)/aperak"
```

For a numbered case, the MIG must identify an RFF segment and the AHB must admit both Z13 and the case’s PID at that position. A missing match stops the import. The comparison includes package prerequisites and the interchange envelope.

Check differing condition cells against their PDF page. For REMADV 33003, AJT 00017 DE4465 must retain both [91] and [92] in its XOR (AHB 1.0a ch. 3.1.2, p. 17).

The reader verifies both file digests against the mirror manifest. It matches case headings to the contents and leaves unmatched chapters empty. It reads nested tables, tab columns and wrapped roles and conditions.

If the command fails with `diff.json`, compare the named fields with the binding PDF. For an incomplete `EDIFACT Struktur` header, use the reported byte offset in `word/document.xml`.

Read an AHB status or operand list in its printed order. Each alternative has its own predicate, including when several alternatives share a code. An incomplete predicate or ambiguous boundary reports the Word XML row for inspection. A group predicate can continue below a page header.

Use `word-origins.json` to trace a field from the scratch `ahb.json` to the AHB archive’s `word/document.xml`. Case, element and operand indices start at zero.

| Source detail | Where to look |
|---|---|
| Repeated alternatives | Follow `operand_paths` in JSON Pointer order. Fields give the first operand, count and ordered byte ranges. |
| Text | Each node stores decoded text and a half-open XML byte range including tags. The four `ancestors` offsets locate the table, row, cell and paragraph. |
| Operand | Each `operand_spans` triple gives a node index, start and exclusive end in Unicode scalar values. Alternatives can share a node. |
| Printed status | Check `status_fields`, `status_paths` and `status_spans`. An inferred MIG status has no printed AHB field. |
| Printed code | Combine `code_spans` with `code_nodes`. |

In `diff.json`, `case_verdicts` records whether each reading lets the same generated message be sent and identifies that message by SHA-256. Start with `verdict_differences` for conflicting decisions and `incomplete_cases` for unmatched columns. For an AHB blocker, `ahb_segment_pages` lists pages of the binding PDF that print the PID and segment number. An empty list means the page needs manual lookup. Equal verdicts cover only the generated messages tested.

With the mirror present, run `just test-word-profiles`. It checks every profile in `sources.json` and reconstructs the printed alternatives from the source spans. For each edition, `xtask/src/docx_profiles/differences.json` pins the count and a digest of every differing path and both values. This catches substitutions even when the count stays unchanged.

When the check fails, rerun the comparison above for the reported edition. Find the changed paths in `diff.json`, inspect the binding PDF pages and correct any extraction error before updating the fingerprint. A matching fingerprint establishes that the differences are unchanged. Each difference still needs a source review.

## Step 3 — Prove it

```bash
cargo test -p edi-energy --all-features
```

`tests/it/skeletons.rs` generates the minimal message of every column and
validates it against that column: an extraction gap (a lost row, a mis-assigned
status) or a validator gap shows up as a failing Anwendungsfall, with its
skeleton and findings. The fixture snapshot names every verdict that moved. `extraction_fidelity` reports suspect condition text by profile and condition number. Each accepted printed anomaly is pinned to its PDF digest, page and text in `tests/fixtures/condition-readings.tsv`. The same suite checks PID columns, data-element occurrences and closed-list codes independently.

---

## Step 4 — Validate the set

```bash
cargo xtask validate-profiles            # sources ↔ files, dates and continuity, PIDs, AHB rows ↔ MIG, cited Bedingungen
cargo xtask check-pid-coverage           # the shipped columns against the Anwendungsübersicht
cargo xtask check-release-coverage --date 2026-10-01
```

`validate-profiles` also counts status expressions the extraction cut in half;
the count is **zero**, pinned in `xtask/profile-expression-defects.json`, and
may only shrink. It cannot see a lost *operator*: `(…) ⊻ ([177] ∧ [178])` with
the `⊻` on its own line reads as `(…) ([177] ∧ [178])`, a conjunction. Read the
`profile-diff` output for operators that appear or vanish, and check a
suspicious column against `pdf-grid`.

A Prüfidentifikator carried by the predecessor and absent from the new profile
fails `validate-profiles`. Confirm the retirement in the AHB's Änderungshistorie
and record it in `RETIRED_PIDS` (`xtask/src/validate_profiles.rs`) with the
Änd-ID; without that entry it is an import regression. Update
`pid-overview.json` when BDEW publishes a new Anwendungsübersicht, from its
PDF — the Disclaimer on its S. 1 makes the PDF the binding edition and the
.xlsx informational:

```bash
cargo xtask import-pid-overview regulatories/bdew-mako/<Anwendungsübersicht>.pdf \
    --oracle <.xlsx of the same Stand>
```

The import reads Tabelle 1 „Prüfidentifikator zu Prozessschritt" by column
position, names the PDF by title and SHA-256 in `source_document`, and with
`--oracle` reports every Prüfidentifikator, Sparte or Zuordnung the workbook
states differently; it never takes a value from it. Then run
`cargo xtask check-pid-coverage` and reconcile `COVERED_FLOOR` and
`SHIPPED_NOT_PUBLISHED` with what the new edition adds or removes.

---

## Step 5 — What the senders must now fill

```bash
cargo run -p edi-energy --all-features --example 07_resolve -- --pruefschablone UTILMD S2.2 55001
```

prints the column: every segment the Anmeldung must carry and every data
element with its operands. Hold the renderers in `makod` and the builders
against it — a new Muss segment in the AHB is a new field the sender has to
fill, and `07_resolve <file>` on a rendered message says which places are still
missing.

---

## Step 6 — PR checklist

- [ ] `sources.json` names the documents by their mirrored file names and the predecessor has its `valid_until`
- [ ] `import-profiles` ran clean; every `warn` line is a documented AHB defect
- [ ] `profile-diff <type> <old fv> <new fv>` read, and its listing in the PR summary
- [ ] `cargo test -p edi-energy --all-features` — skeletons 100 %, snapshot re-blessed with the diff read
- [ ] `validate-profiles`, `check-pid-coverage`, `check-release-coverage --date <new fv>` green
- [ ] retired Prüfidentifikatoren recorded with their Änd-ID
- [ ] `just ci` green

---

## Step 7 — Deploy the new binary

A binary carries every profile `sources.json` names, and every known format
version must be covered by an adapter —
`makod::startup::adapter_befunde` refuses to boot otherwise. There is
no per-FV switch: in-flight processes keep the FV on their `WorkflowId`, and the
inbound message's own FV picks the adapter.

```bash
kubectl set image deployment/makod makod=registry.example/makod:<version>
kubectl rollout status deployment/makod
```

### Watch for format-version substitution

When `makod` cannot derive the format version from an inbound message — an
unknown message type, an unparseable release, or a release with **no registered
profile for today's date** — it falls back to the newest known FV and logs at
`WARN`:

```
format version could not be derived from the message — validating against the
newest known release instead; the AHB rules applied are not necessarily those of
the release the message claims
  reason="no profile registered for this release on today's date"
  substituted_fv="FV2026-10-01"
```

Validation still derives its profile from the message's own release; the
substituted FV selects the `MessageAdapter` and the spawned process's
`WorkflowId`. Alert on `reason="no profile registered for this release on
today's date"`: a burst during a cutover means a profile is missing from the
deployed binary. The other reasons indicate a malformed message.

---

## Step 8 — Run in-flight process migration (online, no downtime)

The migration endpoint repoints in-flight processes' snapshots from the old FV
to the new one, inside the running daemon — `makod` holds an exclusive lock on
its data directory, so no second process could open the store.

```bash
# Replace FV dates as appropriate for the current release cycle.
curl -s -X POST \
     -H "Authorization: Bearer ${TOKEN}" \
     -H "Content-Type: application/json" \
     -d '{"from":"FV2025-10-01","to":"FV2026-10-01"}' \
     http://makod-admin:8080/admin/migrations | jq .
```

Expected response (success):

```json
{
  "from": "FV2025-10-01",
  "to": "FV2026-10-01",
  "migrated": 47,
  "skipped": 18234,
  "errors": [],
  "runners_executed": 57,
  "workflows": ["esa-wertebestellung", "gabi-gas-allocation", "…"]
}
```

**Assert `errors == []`** (the endpoint answers `207` otherwise); investigate
each failed stream. A pair outside `KNOWN_FV_TRANSITIONS` (`migration_api.rs`,
one entry per release cycle) is `422`.
`workflows` names every workflow the run covered — each registered
`WorkflowDriver`.

If a workflow's state schema changed between FVs, add a bespoke `StateMigration`
implementation in the domain crate (see
[`mako_engine::migration::StateMigration`](https://github.com/hupe1980/mako/blob/main/crates/mako-engine/src/migration.rs))
and run it for that workflow in `services/makod/src/api/migration_api.rs`.

---

## Step 9 — Retire a profile

A profile stays in `sources.json` — and compiled in — while any deployment can
still receive its format; it is removed from `sources.json` and its directory
deleted when none can.

---

## Appendix A — Message type feature flags

| Message type | Feature flag | Default? |
|---|---|---|
| UTILMD | `utilmd` | ✓ |
| MSCONS | `mscons` | ✓ |
| APERAK | `aperak` | ✓ |
| CONTRL | `contrl` | ✓ |
| INVOIC | `invoic` | – |
| REMADV | `remadv` | – |
| ORDERS | `orders` | – |
| IFTSTA | `iftsta` | – |
| INSRPT | `insrpt` | – |
| REQOTE | `reqote` | – |
| PARTIN | `partin` | – |
| ORDCHG | `ordchg` | – |
| ORDRSP | `ordrsp` | – |
| QUOTES | `quotes` | – |
| COMDIS | `comdis` | – |
| PRICAT | `pricat` | – |
| UTILTS | `utilts` | – |

## Appendix B — the cutover has no Übergangsfrist

See [Transition Window Handling](@/docs/compliance/release-lifecycle.md#transition-window-handling).

---

## Appendix C — Formatversion effective dates

### Publikationsdatum is not the Anwendungszeitpunkt

Allgemeine Festlegungen 6.1d Kap. 2.5.1/Kap. 2.5.2 give the cycle three instants. For the
October changeover: consultation documents 01.02., **Veröffentlichung der
konsultierten Dokumente 01.04.**, **Anwendungszeitpunkt 01.10.** The April
changeover mirrors it — published 01.10., applies 01.04. of the next year. The
six months between are the *Umsetzungsphase*, and throughout them the previous
format is the binding one.

The document's `Publikationsdatum` goes in `publikationsdatum`; `valid_from`
and the directory name carry the Anwendungszeitpunkt. `validate-profiles`
refuses two profiles on the same day, a gap within a track, and a chain whose
newest profile is not open-ended.

Corrections issued in between ("Konsolidierte Lesefassung mit Fehlerkorrektur")
take effect without a further BNetzA Mitteilung and do not move the
Anwendungszeitpunkt; the latest consolidated version is the one to implement.

### Which profile applies when

`profiles/<type>/<fv>/mig.json` is authoritative — `publikationsdatum`,
`valid_from`, `valid_until`. To list them:

```bash
cargo xtask validate-profiles          # prints gaps and overlaps
```

The six-month gap is Kap. 2.5's own timetable, so `publikationsdatum` is entailed
by `valid_from` rather than looked up, and `validate-profiles` refuses a regular
Anwendungszeitpunkt whose profile states no date or one that disagrees. A date
off the timetable is admitted only with a `publikation_quelle` that names the
BNetzA Mitteilung — „Mitteilung Nr. <n>“ or its bundesnetzagentur.de page — and
no publication may fall on or after its own `valid_from`. `contrl`/`insrpt` run
on an ausserordentliche Veröffentlichung (applies 2026-01-01), which neither
Kap. 2.5.1 nor Kap. 2.5.2 covers; those profiles state no `publikationsdatum`, which
the rule admits off the timetable.

### Date or wire code?

`UNH DE 0057` identifies the MIG, not the Formatversion — REQOTE AHB 1.1 and 1.2
both carry wire release `1.3c`, so only the date distinguishes them.
`ReleaseRegistry::profile_on` selects the greatest `valid_from ≤ date`, and
`ProcessContext::for_date` does the same for a context. The date is always
supplied by the caller — `makod` states `mako_fristen::heute()`, the German
calendar date, because a Formatversion takes effect at German midnight.


## Appendix D — Release naming conventions

| Profile directory | Wire release code | Rule |
|---|---|---|
| `fv20261001` | `S2.2` | UTILMD Strom |
| `fv20261001_gas` | `G1.2` | UTILMD Gas |
| `fv20261001` | `2.5` | MSCONS |

The wire release code is `UNH` DE 0057 and must match `release` in `mig.json`.

---

## The lead time

```bash
cargo xtask lead-time
```

Per profile, the days from the release's `publikationsdatum` to the first
commit that names its key in `sources.json` (found with
`git log -S'"<type>/fv<date>"' --reverse`), and from that commit to
`valid_from`. A profile committed after it was already binding reads negative.
Only profiles added after the cut count — the commit that added the command, or
`--cut <rev>` — because the repository's history opens after most existing
profiles were binding, and their figure would be the repository's age. A
shallow clone is refused: it has no first commit to find.

## Read the candidate preview

In the Desk, open **Formatwechsel prüfen**, enter the configured candidate edition (for example `fv20270401`), and select **Vergleichen**. Findings are grouped by message. The report lists unread inputs separately. An empty sample leaves the impact unknown.

Request `GET /api/v1/format-candidates/{fv}/impact` with the deployment’s
`ReadFormatImpact` grant. Read the window and three counts together. Of
`revalidated` messages, `affected_messages` gained at least one refusal.
`refusals` lists each additional rule occurrence with its file, message
reference and segment position. For an outbound message, inspect the named
renderer. For an inbound message, use the counterparty and message reference.

Add `?format=csv` for a semicolon-delimited handoff. The `Umfang` rows carry
the three counts even for an empty archive. `Befund` rows carry the findings.
Coverage rows give a reason, count and unit. Files naming neither deployment
party count under `outside_deployment`. Unread files, messages without
the expected baseline, unchanged PIDs and uncovered interchanges have distinct
units or categories. Zero assessed messages leaves the impact unknown.

A truncated interchange counts as one unread file. An unavailable catalogue
returns `503 candidate_catalog_unavailable`, an incomplete import returns
`422 candidate_invalid`, and an unreadable archive tree or a link inside it
returns `503 archive_unavailable`.

### Rehearse a published change locally

From the repository root, replay the synthetic PID 55043 interchange:

```bash
cargo xtask profile-diff utilmd fv20251001 fv20261001 --interchange \
  crates/edi-energy/tests/fixtures/utilmd/valid/beispiel_55043_bestaetigung_anmeldung_msb.edi
```

The fixture contains one message (`00001`). The comparator reports 37 additional
rule occurrences under the target, including `MIG-STRUCTURE` at CCI positions
40 and 42. Repeating the command with `fv20251001` in both positions yields
`unchanged`. The CLI checks the source wire release and the two profiles’ track
before returning results. The October 2026 target uses the published UTILMD Strom
S2.2 MIG and 2.2 AHB. [BNetzA Mitteilung Nr. 56, EDIFACT-Dokumente](https://www.bundesnetzagentur.de/DE/Beschlusskammern/BK06/BK6_83_Zug_Mess/835_mitteilungen_datenformate/Mitteilung_56/Mitteilung_Nr_56.html)
