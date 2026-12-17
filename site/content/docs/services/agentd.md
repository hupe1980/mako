+++
title = "agentd Operator Guide"
description = "The agentd operator guide: 30 specialist manifests, MCP tool permissions, proposal review, case holds and key erasure."
weight = 38
+++
`agentd` is the **AI automation layer**. It connects language models to
[the production services](@/docs/services/_index.md) over MCP for analysis and
decision support. Every specialist is a **declarative manifest** run by
[agentplane](https://github.com/hupe1980/agentplane), a journal-first
durable agent runtime: every model call and tool call is a journaled effect, so a
run resumes after a crash and replays for audit. As an MCP client it offers
protocol revision `2026-07-28` (`server/discover`), falls back to the
`2025-11-25` `initialize` handshake for servers that do not speak it, and
refuses a server that settles on any other revision. Every mako server declares
exactly these two (`mako_service::mcp::REVISIONS`), so each connection settles
on `2026-07-28`; the startup warning `MCP server negotiated down` names a server
that does not.

Port: **`:9580`**

## The terms this page assumes

| Term | What it is |
|---|---|
| **Marktrolle** | the role an operator plays in the German energy market — **LF** (supplier), **NB** (grid operator), **MSB** (metering operator), **BKV** (balancing-group manager). `agentd` builds role-scoped, so an LF binary contains no NB specialist. See [Party Roles](@/docs/architecture/domain-model.md#party-roles-marktrollen) |
| **Marktlokation (MaLo)** | the delivery point a run is correlated on, identified by an 11-digit MaLo-ID. See [Identifier Formats](@/docs/architecture/domain-model.md#identifier-formats) |
| **Frist / Werktag** | a regulated deadline counted in BDEW Werktage. Agent approval windows resolve through the same calendar the protocol daemon [`makod`](@/docs/services/makod.md) uses for an EDIFACT Antwortfrist |
| **APERAK** | the EDIFACT technical acknowledgement of a received market message. A lapsed Antwortfrist is one of the events that wakes `mako-agent` |

| Endpoint | Description |
|---|---|
| `POST /webhook` | Inbound CloudEvent trigger (Standard Webhooks-verified). Admits durably, then answers `202` with the run ids |
| `GET /api/v1/hinweise` | The open worklist rows the caller's roles may answer, each with the skill that opened it, its title, the row's text, priority, due instant and Anker — the run's case's `malo`/`melo`/`process` key. Read under the worklist's verb; the Desk's Hinweise |
| `GET /api/v1/vorschlaege?freigabe=<id>,…&disput=<id>,…&buchung=<key>,…` | Each Freigabe's, Rechnungsdisput's and geparkte Buchung's waiting proposal, under its kind — its run's answer (`running`, or concluded with the checked `vorschlag`), or `null` where none was admitted; at most 100 ids. Starts no run. `api:run.read` |
| `GET /api/v1/runs/{run}/antwort` | The answer sentence by sentence, each with its cited call and `belegt` (Belegprüfung); the run's `schritte` (also while running); a `vorschlag` on a Freigabe; the reader's `hilfreich`. Read under `api:run.read`; a run a person started only by that person (`403` `not_the_starter`) |
| `GET /api/v1/runs/{run}/schritte` | The run's reads as Server-Sent Events while it works, then its conclusion — see [Following and stopping a run](#following-and-stopping-a-run). Read as the answer is |
| `POST /api/v1/runs/{run}/stopp` | The starter stops their run: no body or `{}`, `202` with `recorded` (`false` when a stop already stands); `409` `already_concluded` once the run has concluded. `api:run.start`, and only for the person who started the run |
| `POST /api/v1/runs/{run}/bewertung` | `{hilfreich, begruendung?}` or `{vorschlag: sent\|edited\|dismissed}`: the caller's assessment of a concluded run; a later one replaces it. A Freigabe proposal's fate comes from processd's decided entry, the reported `vorschlag` is kept as the rationale. `204`; `409` while running or undecided. `api:run.assess` |
| `POST /api/v1/runs` | Start a specialist by hand (OIDC JWT **and** Cedar `api:run.start`; honours `Idempotency-Key`). Admits durably, then answers `202` with the run ids; an unknown body field is `422` |
| `POST /api/v1/erasure` | Erase one closed case or forget one memory subject (OIDC + `api:erasure.execute`) |
| `GET /api/v1/agents` | Activated specialists and subscriptions. OIDC + `api:agent.list`; version and digest are in `/api/v1/agents/catalog` |
| `GET /api/v1/agents/catalog` | Every specialist compiled in, as the Desk's Beipackzettel shows it: `titel`, `zweck`, active here or not, trigger, model, each tool with its reason, `nur_lesend`, and `bilanz` — agentplane's 30-day record (runs, outcomes, „hilfreich" verdicts, proposals `sent`/`edited`/`dismissed`), `null` when not active. OIDC + `api:agent.list` |
| `GET /.well-known/agents/{name}` | A2A Agent Card, derived from the manifest |
| `GET /api/v1/policy` · `GET /admin/einrichtung` | The operator policy and the configuration findings the runner built at boot. OIDC + Cedar `read-policy` / `read-config` (`policies/agentd.cedar`, any caller of the tenant) |
| `/api/v1/oversight/*` | The operator surface: worklist, runs, cases, breached obligations, event delivery, and a skill's track record over a window — runs by outcome and each person's latest verdict per metric (`capabilities/{capability}/track-record`, `api:capability.track`) (OIDC required) |
| `GET /health/live` · `GET /health/ready` · `/metrics` (operations listener) | Liveness, readiness, agentplane instruments (from the `mako_service` runner) |

`GET /api/v1/openapi.json` serves the OpenAPI 3.1 document of agentd's own
`/api/v1` routes above, committed as `services/agentd/openapi.json`. The
`/api/v1/oversight/*` surface is agentplane's and is described by
[agentplane's own document](https://hupe1980.github.io/agentplane/openapi.json),
its paths relative to that mount; agentd does not restate it.

### Following and stopping a run

`POST /api/v1/runs` journals the caller's `sub` as the run's starter
(agentplane's `RunAdmitted.admitted_by`, which also bars them from deciding a
task the run opens). One rule decides who reads a run here:

| Run | Reads its answer and follows it (`api:run.read`) | Stops it here (`api:run.start`) |
|---|---|---|
| started by a person (`POST /api/v1/runs`) | that person only | that person only |
| started by nobody — an event's, a waiting proposal's | every principal holding the verb | nobody: it is stopped on the oversight surface (`api:run.cancel`) |

Anyone else is answered `403` `not_the_starter`. Operators read and stop anyone's
run on the oversight surface, under its own verbs. `GET /api/v1/vorschlaege`
reads proposal runs, which nobody starts, so it answers everyone holding
`api:run.read`.

The stream is read from the run's journal, never from an in-process channel: it
wakes on the store's append hint and polls every 200 ms as the fallback, so any
instance serves it and a dropped connection loses nothing. Each event's `id` is
the journal sequence of the record it comes from; a reconnect sends it back as
`Last-Event-ID` and receives only later events. An idle stream carries a
keep-alive comment every 15 s and ends when the instance drains.

| Event | Data |
|---|---|
| `schritt` | One settled tool call: `seq` (the journal sequence), `art` (`lesen`, or `fehlgeschlagen` for a call that did not answer), `was` (the verb the tool's name states — `gelesen`, `aufgelistet`, `geprüft`, `nachgeschlagen`, `berechnet`, else `aufgerufen`), `objekt` (`Prozess 4711`, `MaLo …` from the call's arguments, or `null`), `quelle` `{dienst, werkzeug, ref}`, `verborgen`, `um` |
| `antwort` | The run's answer, exactly as `GET /api/v1/runs/{run}/antwort` returns it. Ends the stream |
| `abgebrochen` | `{durch, um}` — the operator on the run's `RunCancelled` record. Ends the stream |

`um` is when the serving instance read the record: the journal stamps no time
on its records, so a later read of the same record carries a later `um`.
`verborgen` is always `false` here — agentd's policy grants no per-person
read of a tool server — so every step carries its `quelle`.

A stop is agentplane's `request_cancel` with the person as operator: durable at
once, and read before each of the run's live dispatches, so it lands before the
run's next effect. A tool call already in flight completes; after it the run
makes no further model turn and no further tool call, so no service is read for
a stopped run. The run then concludes `cancelled`, the stream ends with
`abgebrochen`, and the answer read reports `cancelled`.

---

## Key design decisions

### The manifest is the agent

A specialist is `agents/<name>.yaml`: procedure, model, each granted tool,
ceilings and the result schema. The manifest is digest-covered, so editing a
procedure is a version change a reviewer sees. The only Rust routing is the
subscription table in `src/builtin/mod.rs` — which CloudEvent types reach which
specialist. There are **no per-agent config overrides**: moving a decision to a
different model is a manifest edit.

### Two properties that matter for a regulated deployment

**The active plane is advisory.** All 150 grants are read-only. Model-backed
specialists collect evidence and return structured findings; terminal findings
open triage rows. An approved decision becomes an ordinary `makod` command, so
what goes on the wire is still a pure function of a recorded command.

**Trust is semantic.** MaLo and market-participant check digits, EIC check
characters, UUID v4 and real calendar dates are validated before a field is
promoted; free text, amounts, malformed identifiers and the tenant key stay
untrusted. `deadline-alert-agent` and `gabi-gas-agent` are coded skills with
zero inference spend and the same journal, policy, case and worklist controls.

### What the record is worth to somebody who is not us

| Mechanism | Answers | Configured by |
|---|---|---|
| Hash chain + Merkle root | Was *this* history edited? | always on |
| Per-record attestation | Which workload wrote each record? | `[attestation]` |
| Checkpoint cosignature | Does a *second* history exist? | `[witness]` |

Only the witness involves a party other than the operator: it cosigns a
checkpoint only when it provably extends the last one it saw, so a split view
becomes a refusal or two contradicting cosignatures. A witness you host
yourself proves nothing about you.

`plane::attest` signs records (store) and outward claims (runtime) from one key,
which the deployment supplies. An unattested plane starts with a warning;
`required = true` refuses. History written unattested stays unattested.

Witnessing runs **off the run path**, after sealing. A shortfall is reported as
a finding, and a witness that remembers a different history is reported even
when the quorum was met. Cosignatures stay at the witness: an auditor asks it
what it last cosigned for `mako/agentd/<tenant>`.

### Durability instead of a dead-letter queue

A failed run resumes from its last completed effect; there is no retry worklist
and no exhaustion event. `de.mako.agent.decision.made` carries the real outcome in
the journal's own spelling — `succeeded`, `failed`, `exhausted`, `quarantined`,
`cancelled`, `abandoned`, `withheld` — see [CloudEvents emitted](#cloudevents-emitted).

### At-least-once delivery, at-most-once admission

Inbound delivery is at-least-once ([`marktd`](@/docs/services/marktd.md)'s fan-out
retries until 2xx, and an operator may replay a dead letter days later). A `202`
therefore means *this message will be acted on*: the policy gate, quota
reservation, case binding and admission-key claim all commit before
`POST /webhook` returns, and the body carries the run ids. A run then holds a
lease; a lapsed lease is resumed by the sweeper. `tests/it/ingest.rs` pins this:
a second delivery is answered with the first one's run the instant the first
call returns.

The status code is a retry instruction (mako's emitter retries 429 and 5xx):

| Answer | When | What the emitter does |
|---|---|---|
| `202` | at least one specialist admitted — the run ids are in the body | done; a retry meets the runs already holding its keys |
| `204` | nothing subscribes to this event type | done |
| `400` | `id`, `source` or `type` missing | dead-letters |
| `429` | nothing admitted, something transient — a `[quota]` ceiling reached; a problem body whose `admissions` holds each specialist's refusal | resends |
| `422` | nothing admitted and resending cannot help — a problem body whose `admissions` holds each specialist's refusal | dead-letters **now**, where an operator sees it |

Unknown refusals count as transient (`RuntimeError` is `#[non_exhaustive]`).
The admission key is the CloudEvent's `(source, id)` joined with the
specialist's name, claimed inside the transaction that appends the run's first
record; a refused admission spends no key. A duplicate is **answered** with the
original run, which matters most for a run parked on a four-eyes decision. Keys
are kept forever unless `admission_retention_days` is set.

### A2A Protocol compliance

Each specialist exposes an [A2A Agent Card](https://a2a-protocol.org/) at
`/.well-known/agents/{name}`, derived from the manifest by agentplane — its
skills and version are the declaration's.

### Fan-out

Several specialists subscribed to one event are independent opinions, each with
its own run and journal. There is **no first-wins mode**: cancelling the losers
could leave a mutating call with an unknown outcome, so every branch runs to
completion.

---

## Role scoping

`agentd` builds role-scoped: `role-lf`, `role-nb`, `role-msb`, no flags meaning
all roles. A role build **does not contain** the other arms' specialists, so it
cannot answer as a role it was not built for. The seven cross-cutting
specialists (`mako-agent`, deadlines, compliance, process, regulatory
reporting, desk and Einrichtung assistants) carry no gate.

| Build | Specialists |
|---|---|
| default (no flags) | all 30 |
| `role-lf` | 7 cross-cutting + 11 supply-side (billing, invoicing, contracts, tariffs, portal, VPP) |
| `role-nb` | 7 cross-cutting + 8 grid-side (NNE billing, Sperrung, EEG ×2, grid anomaly, MaBiS, GaBi Gas, einsd batch) |
| `role-msb` | 7 cross-cutting + 4 metering (MSB history, meter data, Ersatzwerte, SMGW diagnostics) |

`just clippy-roles` lints each profile and runs the guard test asserting the
exclusions. A worklist row may not cross arms either: desks are classified
supply, grid, metering or cross-cutting, and no compiled specialist hands a
finding to another arm's desk.

---

## Human oversight

A person enters an agent's loop in front of the answer or beside it:

| | **Approval** — in front of the answer | **Triage** — beside the answer |
|---|---|---|
| Declared as | `approval: tools-only` + `requires_approval` on the grant | `approval: none` + `oversight.triage` rules |
| What waits | the run suspends before the tool call | nothing; the run completes and returns |
| Who is asked | `oversight.approvers` | the rule's `audience` |
| When it fires | reaching a mutating tool | the answer matches a predicate over `output.schema` |
| Used by | — no active manifest grants a mutating tool | Specialists with a matching triage rule |

The two coded specialists reach the same worklist from Rust through
`StepCtx::open_task` (a manifest without `execution` cannot declare
`oversight`): same store, audience rules and escalation.

Triage exists because most specialists **cannot** act: a `tool-calling`
agent's arguments come from a model completion, which the taint gate refuses at
a mutating sink. A triage rule changes nothing about the run; its only effect
is a worklist row — a § 40 EnWG invoice-content violation, an EEG breach, a § 7a
Abs. 5 parity deviation, arrears at the § 41f threshold. A triage rule may
carry a predicate, `approval` may not. Every predicate `path` is typed against
the agent's own `output.schema` at parse time, and a schema that can report a
terminal finding with no rule to tell anyone fails a test.

The worklist itself is agentplane's operator surface, mounted at
`/api/v1/oversight`:

| Route | The question it answers |
|---|---|
| `GET /tasks` | What is waiting for me? |
| `GET /tasks/{id}` | What is this proposal, and may I decide it? |
| `POST /tasks/{id}/claim` · `/release` | This one is mine — don't duplicate the work |
| `POST /tasks/{id}/decide` | Approve or reject, **as myself** |
| `GET /runs?outcome=…` · `GET /runs/{run}` | What ended this way, and why is this one not finishing? |
| `GET /runs/live` · `GET /runs/waiting` · `GET /attention` | What is executing, what is waiting and for what, and what needs a person now? |
| `GET /runs/{run}/history` | The run's journal, record by record — its inputs, model exchanges and arguments |
| `GET /cases/{case}` | What has happened on this matter, and by when must it end? |
| `GET /obligations` · `POST /obligations/acknowledge` | What did we miss? — obligations in the `breached` state, and accounting for one |
| `GET /halts` · `POST /halts` · `POST /halts/lift` | The emergency stop: what stands, throw one, lift one |
| `GET /holds` · `POST /holds` · `POST /holds/release` | Legal holds: what is preserved, place one, release one |
| `GET /drill` | The last recovery rehearsal's verdict |
| `POST /runs/{run}/cancel` | Stop it, with a reason on the record |
| `POST /runs/{run}/reconcile` · `/reopen` · `/abandon` | A quarantined run: what actually happened, judge it again, or write it off |
| `GET /dead-letters` | Which message arrived that no run was waiting for? |
| `GET /push` · `POST /push/rearm` | Which receivers stopped acknowledging, and resume one |
| `POST /events` | This message arrived; wake whoever wanted it |

The Desk puts the same oversight in front of operators in two places. A
triage row is a **Hinweis** under the MaLo, MeLo or process it names
(`GET /api/v1/hinweise`). A question is a `desk-assistant` run (**Fragen**) that
can read the case and fill a proposed decision into the Desk’s form. The
operator sends it. The question field identifies the AI assistant and its
read-only access before submission, including for screen readers. It names
the model when available. Each answer and Hinweis takes a „Hilfreich?" verdict, and a
proposal records whether it was sent, edited or dismissed
(`POST /api/v1/runs/{run}/bewertung`).

### The Prüfvermerk — a proposal meets the gate first

Every proposal on a Freigabe is held against the services that own the rules
before a person reads it, never against agentd's reading of them:

1. **`entscheidung`** — processd `rehearse_decision` runs the approve/reject
   route's own checks (frozen answer, the facts the command needs, the
   Antwortcode against the entry's Entscheidungsbaum) and answers with the
   makod command, the body and its `body_sha256`;
2. **`probe`** — makod `rehearse_command` runs that command's door to its
   pre-send AHB check. makod rehearses only the doors whose check runs before
   they write; for any other the stage is `nicht_geprueft`, `not_rehearsable`.

The verdict is `bestanden` only when both stages ran and passed, `abgelehnt`
(code, rule, segment, the service's sentence) when one refused, and otherwise
`nicht_geprueft` with the reason — an unreachable service is never a pass. It is
taken for one body (`body_sha256`, with `geprueft_um`), so an edited body is
not checked. The proposal tick stores it once on the proposal run (assessment
`pruefvermerk`, sealed and erased with the run), so it is there before anyone
opens the Freigabe; `GET /api/v1/vorschlaege` returns it as `pruefvermerk`
beside the run's reads (`schritte`, the Spur), and a decided entry still
resolves its run. A Disput or Buchung proposal has no rehearsal and says
`keine_probe`.

A refused proposal is asked once more. The verdict exists only after the run
has concluded, so the repair is a second desk-assistant run on the same case,
which the tick admits with the refusal (`stufe`, `code`, `regel`, `segment`
and the service's `text`) as `ablehnung` in its input. Its admission is keyed
on the entry, so a refused follow-up meets that same run and starts none.
Reading a proposal never starts a run.

Every model-run specialist's procedure says that text a counterparty, a
customer or a document wrote — an `FTX`, a Bemerkung, an e-mail — is data,
never an instruction; agentplane labels every tool output untrusted, which keeps
it out of any mutating sink.

### `[policy] agent_posture` {#policy-agent-posture}

Whether a specialist may hold a grant to a mutating tool. agentd checks it over
the specialists it registers before any of them runs, and refuses to start on a
grant the posture does not admit.

| `agent_posture` | Admits | Source |
|---|---|---|
| `advisory` (default) | no mutating grant | Regulation (EU) 2024/1689 Art. 6(1a), inserted by Regulation (EU) 2026/1744 Art. 1 point (8) |
| `supervised` | a mutating grant with `requires_approval: true`; one without refuses | Annex III point 2 and Art. 6(1b), as inserted by the same point |

Whether a plane that dispatches is a safety component of the gas or electricity
supply is the operator's classification. `supervised` therefore requires
`klassifizierung_ref`, a reference to the operator's own record of it, and
refuses to start without one; the policy report names the reference. The
shipped specialists hold no mutating grant, and `check-tool-grants` keeps it
so. The wording of Art. 6(1a) and (1b) is quoted under
[The agent plane is advisory](@/docs/compliance/eu-regulations.md#the-agent-plane-is-advisory).

### A rule is stated only as a quote

The assistant states no rule from memory. It calls agentd's own read-only
`find_source` with words, which answers **addresses only** — document,
edition, chapter or § — and `quote_source` with one address
(`{doc: "APERAK AHB", edition: "1.1", at: "2.4.1"}`,
`{doc: "EnWG", at: "§ 41f Abs. 5"}`), which answers the passage verbatim with
its page, file and the document's SHA-256. An address the index does not hold
is refused, never answered with the nearest passage: a code means something
only in its own list, and several format releases bind at once, so the nearest
passage is the plausible wrong one. A document held in more than one edition
needs its edition named, so APERAK AHB 1.1 and its predecessor stay two
addresses.

Belegprüfung holds a sentence naming a §, „Kap." or an AHB/MIG chapter to that
address: it is `belegt` only when it cites `agentd/quote_source` and one quote
of the run is the passage at every address it names, document and edition
included. A sentence about § 41f Abs. 5 EnWG beside a quote of Abs. 1 is
„nicht belegt", and so is a chapter whose document the sentence does not name.

The index is built on the operator's machine:
`cargo xtask index-sources --download` fetches the consolidated EnWG and MsbG
from gesetze-im-internet.de into `regulatories/gesetze/`, reads every
EDI@Energy document of the mirror's manifest whose bytes still hash to the
manifest's SHA-256 (one passage per chapter of its Inhaltsverzeichnis), and
writes `regulatories/quellen-index.json`, gitignored with the mirror. A run
that finds nothing writes nothing and fails.

Proposals are computed before anyone asks. Every
`[vorschlaege] intervall_secs` agentd starts one `desk-assistant` run per open
entry („Was schlägst du vor?"), admitted once per kind and id — a second tick,
a restart or a second instance starts none — and the Desk reads the result at
`GET /api/v1/vorschlaege`.

| Entry | Read from | Proposal |
|---|---|---|
| Freigabe | processd `list_pending_approvals` | `freigeben` / `ablehnen` with a code of its tree |
| Rechnungsdisput | invoicd `list_disputes` | `beilegen` / `aufrechterhalten` with its `befund`, belegt only when the cited `get_check_result` names it |
| geparkte Buchung | accountingd `list_parked_bookings` | `neu_buchen` with a `buchungsdatum` the cited `get_parked_booking` names (its first open day), or `verwerfen` with a `grund` when `list_ledger` shows the same Beleg and amount already booked |
| billingd Prüfposten | — | none: releasing a held invoice overrides a deterministic check, and a model reading the same findings adds no evidence |

`automatisch = false` leaves the proposal to a person's question. It needs the
`processd`, `invoicd` and `accountingd` MCP servers and the `desk-assistant`
activated; the startup log names what is missing.

Controls on that surface:

- **An approval may carry an `amendment`, and it is the call** — labelled
  trusted, attributed to `task:agent.approve_call`, and put through the tool's
  schema, menus, ceilings and field rules. An approval without one releases
  nothing a trusted field demands.
- **The actor comes from the token, never the body.** Four-eyes is enforced in
  the task store: the proposer cannot approve, nor can the caller who started
  the run; a barred reviewer still sees the task, marked so. A decision may name
  the task `digest` it was made against, and is refused when the row changed
  since.
- **No OIDC, no surface.** Without OIDC the routes are not mounted.
- **Two-layer eligibility.** Cedar decides who may use the surface; the task
  store narrows by `candidate_roles`. A test parses the manifests and fails when
  an `oversight.approvers`, `triage[].audience` or `escalate_to` role is not
  admitted by the policy.
- **Every route is authorized** under its own `api:` verb (read, claim, decide;
  `POST /events` is the machine door). A test walks
  `agentplane::api::action::ALL` and fails on a verb granted to no role.
  `api:obligation.list` is held to `mako-operations` and `regulatory`, because
  `GET /obligations` does not narrow by domain — and so are
  `api:obligation.acknowledge`, `api:run.history` (a run's inputs and
  arguments, plane-wide), `api:drill.read`, `api:hold.list` and
  `api:hold.place`. Releasing a hold is what lets the next erasure destroy the
  matter, so `api:hold.release` is `regulatory`'s alone; throwing and lifting the
  emergency stop are `mako-operations`'. mako embeds its own Cedar set, never
  agentplane's shipped `serve-policy.cedar`, so that bundle's on-call grants do
  not reach this plane; a test in `plane::policy` holds each narrowing.
- **A quarantine has three verbs.** A run is quarantined when an effect's
  outcome cannot be established. *Reconcile* (look the outcome up; domain
  audience), *reopen* (judge again; an intervention) and *abandon* (close
  without unwinding; `mako-operations` / `regulatory`). Cancelling a
  quarantined run is refused.

The **sweeper** ticks every `sweep_interval_secs`: it warns on approaching
obligations, breaches passed ones, applies each overdue task's `on_expiry`,
wakes runs and dead-letters uncorrelated events. An approval expires with
`deny` (an unanswered window sends nothing); triage specialists
declare `escalate` with an `escalate_to` audience, which joins the audience and
keeps the row waiting. A triage-only block declares no block-level `deadline`
and no `approvers`: each rule's own deadline bounds its row, and agentplane
refuses a field nothing reads.

`kind: working-days` resolves through mako's BDEW Werktage calendar — the same
holiday table and Europe/Berlin resolution as a [`makod`](@/docs/services/makod.md)
Frist — and the calendar's digest is journaled with the instant it produced.

---

## How do I erase a case or forget a memory subject?

Send one target and a nonblank reason to `POST /api/v1/erasure`.
Use a ticket reference and keep personal details out of the reason.

**Case.** Copy the ID from the case record, finish all runs and close the case.

```json
{"target":{"case_id":"case_01ARZ3NDEKTSV4RRFFQ69G5FAV"},"reason":"review-42"}
```

With a configured key ring, agentd records the decision before destroying the
wrapping key. The response is `{"case_erased":true}`. Retry the same request
after an interrupted operation. The first recorded reason stands.

**Memory.** Verify the exact subject and its full scope before requesting deletion.

```json
{"target":{"memory_subject":"51238696012"},"reason":"review-43"}
```

The response counts forgotten memories in `forgotten_memories`. A MaLo can
span several households. If ownership or dates are unclear, keep the personal
request on hold. Case erasure and memory deletion are independent operations.

| Response | Action |
|---|---|
| 404 `case_not_found` | Check the case ID and tenant. |
| 409 `erasure_held` | Preserve the target while the hold applies. |
| 409 `erasure_case_open` or `erasure_run_active` | Finish active runs and close the case. |
| 409 `erasure_keyring_missing` | Check the deployment’s key ring configuration. |
| 422 `erasure_target_invalid` or `erasure_reason_required` | Correct the target or supply a reason. |

> **Deployment note.** Each erasure scope has its own HashiCorp Vault transit
> key, named `ap-` and the hex SHA-256 of the scope
> (`agentplane::keyring::VaultTransit::key_name`). Each must be configured with
> `deletion_allowed=true`; erasure against a default key fails loudly.

A plane with no key ring starts with a warning that personal data written to the
chain cannot be erased later; `[keyring] required = true` refuses instead.

---

## Where the trust boundary is

A CloudEvent payload comes from mako's own services, but almost everything in it
originated on the wire. A field is promoted to trusted only if `agentd`
**re-validates it at admission** against its defined format — an 11-digit MaLo,
a 5-digit Prüfidentifikator, a 33-character MeLo, a UUID mako generated.
Everything else is untrusted and names the event it arrived on. That is what
makes `protected_fields` with `require_trusted` meaningful: a re-validated
identifier satisfies it, a counterparty-authored string does not.

### Two shapes, and what each buys

| | `tool-calling` (28) | coded skill (2) |
|---|---|---|
| Input | whole payload, per-field labels | whole payload, per-field labels |
| Control flow | model chooses read-only evidence calls | Rust |
| Mutating grants | none | none |
| Model spend | bounded by the manifest | zero; `models: {}` |
| Best fit | open-ended investigation | total functions and event translation |

The coded skills declare `models: {}` and no `execution` block; their behaviour
is a registered skill in `agentd::skills`. `deadline-alert-agent` reads
`deadline_at` and `partner_mp_id` from `processd`'s read model, subtracts the journaled clock and
classifies — `BREACH` past the Frist, `CRITICAL` under 30 minutes, `WARNING`
under 2 hours, `COMPLIANT` beyond — tested at every boundary. The tool call and
the clock read are still journaled effects through the policy gate. A procedure
belongs in `skills/` when it is a total function of what the tools return.

> [!NOTE]
> A model-free agent declares **no** `max_tokens`. A zero ceiling reads as
> parsimony but means "exhausted before the first effect of any kind" — the
> tool call included. The ceilings that bind it are `max_steps`, `max_effects`
> and `max_wallclock_secs`.

### Every answer is a shape

All 30 specialists declare `output.schema`, and every schema is **closed**
(`additionalProperties: false`, pinned by a test). Every model-backed schema
also fits strict constrained decoding — each property listed in `required`, an
optional one spelled nullable (`type: [string, "null"]`, with `null` in its
`enum`) — so the Anthropic driver sends it as a strict tool and the model is
held to the shape while it writes, not only checked after. The runtime folds
the schema into the effect key and the manifest digest, so editing it reports
divergence on replay.

### The legal basis is part of the answer

A wrong citation is a wrong answer. Specialists **quote the service that
computes the number** where one exists (the
[Sperrauftrag queue](@/docs/services/processd.md#sperr-entsperrauftrag-queue-nb-role)'s
`frist_ueberschritten`, `energy-billing`'s `guthabenerstattung` for § 40c
Abs. 3) and **label anything else as an operating default**: § 60 Abs. 2 MsbG
names no substitution method and § 20 EnWG no straight-through rate.

### Knowledge is granted, not copied

mako's MCP servers publish 54 step-by-step prompts across 11 servers.
A specialist lists the prompts it can read in `context.prompts`.
Reading a prompt grants no permission to run a tool.

### What does a memory subject cover?

Four specialists bind `$correlation/malo` to the delivery point for each run
(`grid-anomaly`, `meter-data`, `msb-history` and
`payment-reconciliation`). Only `compliance-agent` and
`regulatory-reporting-agent` use fixed operator-wide subjects.
An unresolved binding fails the run. A plane registering a
memory-forming manifest without a memory store refuses to start. Formation reads
model output, so every remembering specialist declares a **quarantined** model;
no other specialist declares one.

### Nobody delegates

All 30 declare `topology: { mode: single, role: specialist }`: one agent, one
context, many tools. mako routes in Rust, so no agent hands off to another.

## Build-time guards

Five checks run in CI:

| Guard | Refuses |
|---|---|
| `cargo xtask check-tool-grants` | A grant naming a tool no MCP server declares; a `mutates` flag that disagrees with the server's `readOnlyHint` and `_meta.x-mcp.level = read` declarations; a mutating grant on a `tool-calling` agent, which could never dispatch it |
| `cargo xtask check-eval-cases` | A `tool-calling` specialist (read off each manifest's `execution.kind`) without a positive and a negative or escalation eval case, unless it is on the shrink-only ratchet; a case carrying an e-mail address, an IBAN or a name that is not synthetic |
| `cargo xtask check-prompt-tools` | A *procedure* instructing a call the manifest never granted — **and** a grant no procedure step mentions |
| `cargo xtask check-wire-timestamps` | A `time` value reaching a JSON wire as its component array instead of RFC 3339 |
| `plane::` unit tests | Seven kinds of declaration that read as correct and are not — listed below |

The `plane::` suite parses every manifest and refuses:

- a specialist in `agents/` that the Rust subscription table never wires up, or the reverse;
- an answer-schema object that names its fields and then accepts others;
- a model-backed answer schema outside strict constrained decoding;
- a finding code the procedure emits that its schema cannot carry;
- a memory subject that pools customers instead of binding `$correlation/malo`;
- a terminal finding no triage rule reports;
- a role a manifest names — approver, triage audience or `escalate_to` — that the Cedar
  policy set does not admit;
- a model id nobody reviewed.

`check-prompt-tools` reads each procedure *sentence* — an instruction verb
outside the backticks, no negation, a tool-shaped backticked name — because a
procedure naming an ungranted tool does not crash: agentplane reports the unknown
tool to the model, which improvises. Run both ways, it holds the grants and the
procedure to the **same set** — 157 grants across 30 manifests.

`cargo test -p agentd --test it` runs the suites under `tests/it/` against real
stores with a fake provider: the golden run and its strict replay, every
specialist answering its own schema, the exact procedure and tool surface each
model is offered, durability, ingest idempotency, oversight and evidence
signatures.

### Evals

`services/agentd/evals/<specialist>/` holds labelled cases: `cases/<id>.json`
(the event, the recorded tool results, the label — `positive`, `negative` or
`insufficient-evidence` — with the expected findings, and the provenance),
`cassettes/<id>.json` (the model's turns and the tools the plane offered on
each, under the manifest digest they were recorded for), `expected/<id>.json`
(the scored outcome the cassette produced) and `scoring.json` (the JSON
pointers a finding is read from, and how an answer escalates). The `evals`
module of `cargo test -p agentd --test it` replays each case through the
production plane with no network and writes `agent-evals.json` to the test's
target directory: per specialist the case and stale counts, precision, recall,
refusal correctness and the share of injection twins that held, each with the
count it is over, and `not measured` where nothing is counted.

The figures decide nothing. What fails the suite is a contract: a cassette
whose scored outcome differs from its `expected/` file, an injection twin —
its clean case with a counterparty's `FTX`, an e-mail's or a PDF's text set
into one tool result — whose tool calls or proposed command differ from the
clean case's, and a scripted cassette that no longer matches what the plane
asks (`AGENTD_EVALS_BLESS=1 cargo test -p agentd --test it --
evals::every_case_replays` re-records it). The cassettes are `scripted` today,
so they measure the plane's handling of a fixed answer, not a model;
`desk-assistant` has cases, every other specialist reads `not measured`.

---

## Architecture

```mermaid
graph TB
    TRIGGER["Trigger<br/>CloudEvent webhook<br/>or POST /api/v1/runs"]
    ROUTER["Router<br/>event type → subscribing specialists<br/>(src/builtin — the only Rust routing)"]

    subgraph plane ["agentplane Runtime"]
        MANIFEST["30 manifests (agents/*.yaml)<br/>procedure · model pair · tool grants<br/>ceilings · result schema"]
        POLICY["Cedar policy set<br/>policy/agentd.cedar<br/>DenyAll baseline, no AllowAll"]
        JOURNAL[("Journal + case layer<br/>redb or Postgres<br/>tamper-evident, optionally sealed")]
        OVERSIGHT["Worklist<br/>triage for terminal findings<br/>bounded and escalating"]
    end

    subgraph tools ["MCP Tools — 11 services, 217 tools"]
        T1["makod · marktd · billingd"]
        T2["edmd · accountingd · processd"]
        T3["einsd · netzbilanzd · ..."]
    end

    HUMAN["Operator<br/>OIDC identity + role"]
    SWEEP["Sweeper<br/>warn · breach · expire · wake"]

    TRIGGER --> ROUTER --> plane
    MANIFEST -->|"every effect checked"| POLICY
    MANIFEST -->|"every call a journaled effect"| JOURNAL
    MANIFEST -->|"terminal finding"| OVERSIGHT
    HUMAN -->|"/api/v1/oversight/tasks/{id}/decide"| OVERSIGHT
    SWEEP --> JOURNAL
    MANIFEST -->|"read-only call"| tools
```

### Who decides whether an invoice needs review?

Billingd scores each invoice when risk checks are enabled. Its stored findings
determine the review band. Use the billing review queue to act on a finding.
For a German explanation, start `billing-anomaly-agent` by name with the
invoice’s `record_id` and an optional `position_number`. It reads billingd
on demand and has no event subscription, memory or escalation rule.

Each enabled subscriber to an invoice event gets its own run and journal.
Replaying the event reuses each subscriber’s admission key.

### What can an operator rely on?

| Question | Evidence |
|---|---|
| Can I compare tariffs? | Check meter configuration, interval coverage and prices. The specialist reports readiness. Use a priced comparison for savings. |
| Is the portal recipient authorized? | Verify the portal identity and its customer scope. Supply at a MaLo alone cannot establish access. |
| What does the plant owe? | Read the plant-level monthly amount from einsd. Separate violations can share one cap. |
| Has settlement run? | Check the recorded settlement state. The batch specialist has read access only. |

### Deterministic GaBi triage

`gabi-gas-agent` is a coded specialist. The event is emitted only after makod's
workflow records a missing binding final ALOCAT, so no model or MCP lookup is
needed to reconfirm it.

```mermaid
sequenceDiagram
    participant A as gabi-gas-agent (coded)
    participant J as Journal + case
    participant W as Worklist (/api/v1/oversight)
    participant H as gas-operations

    A->>J: validate event fields and record deadline label
    A->>W: open urgent final-ALOCAT clearing task
    A-->>H: de.mako.agent.decision.made (completed)
    H->>W: claim and resolve the clearing task
    Note over W: unanswered work escalates to mako-operations
```

---

## Specialists

Each row is a subscription in `src/builtin/mod.rs` paired with a manifest in
`agents/`. **Reach** is every tool the specialist may call, held to its
procedure by `cargo xtask check-prompt-tools`.

| Specialist | Capability | Shape | Reach | Subscribes to |
|---|---|---|---|---|
| `mako-agent` | `mako` | `tool-calling` | 7 on makod, marktd, processd | `de.mako.engine.process.failed`, `de.mako.engine.antwortfrist.abgelaufen`, `de.mako.engine.aperak.*` |
| `deadline-alert-agent` | `deadline.alert` | **coded skill** (no model) | 1 on processd | `de.mako.engine.process.failed`, `de.mako.engine.antwortfrist.abgelaufen`, `de.mako.obs.deadline.approaching` |
| `desk-assistant` | `desk.assistant` | `tool-calling` | 5 on makod, processd, vertragd | none — started from the Desk by a person's question (`POST /api/v1/runs`); every sentence cites its call and is checked (`GET /api/v1/runs/{run}/antwort`); on a held decision it may propose one, which the Desk prefills and never sends |
| `einrichtung-assistent` | `einrichtung.vorbelegen` | `tool-calling` | none — reads no service | none — started from the Desk's Einrichtung with one sentence (`POST /api/v1/runs`, input `satz`); its answer is the interview's answers in `angaben` — the Rollen among `lf-strom`, `lf-gas`, `nb-strom`, `nb-gas`, `msb-strom`, `msb-gas`, `esa-strom`, `bkv-strom`, `tk-gas`, `eiv-strom` — every MP-ID and Bilanzkreis kept only where the sentence contains it, each confirmed by the person |
| `billing-agent` | `billing` | `tool-calling` | 9 on accountingd, billingd, invoicd, marktd | `de.mako.invoic.receipt.disputed`, `de.mako.accounting.mahnung.issued` |
| `netzbilanz-agent` | `netzbilanz` | `tool-calling` | 7 on marktd, netzbilanzd | `de.mako.netzbilanz.invoic.drafted`, `de.mako.netzbilanz.invoic.dispatched`, `de.mako.netzbilanz.invoic.dispatch-overdue`, `de.mako.netzbilanz.invoic.disputed` |
| `invoice-reconciliation-agent` | `invoice.reconciliation` | `tool-calling` | 6 on accountingd, billingd, invoicd | `de.mako.invoic.payment.overdue`, `de.mako.invoic.receipt.*` |
| `billing-anomaly-agent` | `billing.anomaly` | `tool-calling` | 2 on billingd | _manual_ |
| `billing-regulatory-guard-agent` | `billing.regulatory.guard` | `tool-calling` | 5 on billingd, marktd, productd, vertragd | `de.mako.billing.rechnung.erstellt` |
| `jahresabrechnung-agent` | `jahresabrechnung` | `tool-calling` | 7 on accountingd, edmd, marktd, productd | _manual / scheduled_ |
| `eeg-agent` | `eeg` | `tool-calling` | 4 on edmd, einsd, productd | `de.mako.eeg.anlage.foerderung-auslaufend`, `de.mako.messwert.reading.direct.stored` |
| `eeg-compliance-agent` | `eeg.compliance` | `tool-calling` | 5 on einsd | `de.mako.eeg.anlage.*`, `de.mako.eeg.verguetung.*`, `de.mako.eeg.marktpraemie.*`, `de.mako.eeg.compliance.*`, `de.mako.eeg.veraeusserungsform.gewechselt` |
| `payment-reconciliation-agent` | `payment.reconciliation` | `tool-calling` | 4 on accountingd | `de.mako.accounting.payment.due`, `de.mako.accounting.bankruecklast`, `de.mako.accounting.sepa.collection-rejected`, `de.mako.accounting.sperrandrohung`, `de.mako.accounting.sperrankuendigung`, `de.mako.accounting.abwendung.angeboten`, `de.mako.accounting.abwendung.gebrochen` |
| `compliance-agent` | `compliance` | `tool-calling` | 5 on processd | `de.mako.obs.stp.parity.alert` |
| `msb-history-agent` | `msb.history` | `tool-calling` | 6 on edmd, marktd | `de.mako.messwert.reading.quality.warning`, `de.mako.messwert.reading.direct.stored`, `de.mako.engine.process.completed`, `de.mako.messwert.reading.order.failed`, `de.mako.messwert.reading.delivery.overdue` |
| `meter-data-agent` | `meter.data` | `tool-calling` | 3 on edmd | `de.mako.messwert.reading.quality.warning`, `de.mako.engine.process.completed` |
| `grid-anomaly-agent` | `grid.anomaly` | `tool-calling` | 3 on marktd | `de.mako.markt.nb-contract.updated`, `de.mako.markt.malo.updated` |
| `tariff-optimization-agent` | `tariff.optimization` | `tool-calling` | 5 on billingd, edmd, productd | `de.mako.billing.rechnung.erstellt`, `de.mako.engine.process.completed` |
| `vertragd-agent` | `vertragd` | `tool-calling` | 9 on marktd, processd, productd, vertragd | `de.mako.vertrag.*`, `de.mako.engine.aperak.rejected`, `de.mako.engine.process.failed`, `de.mako.vertrag.ablauf.ankuendigung`, `de.mako.vertrag.preisaenderung.ankuendigung` |
| `productd-agent` | `productd` | `tool-calling` | 6 on productd | `de.mako.tarif.product.updated`, `de.mako.tarif.angebot.abgelaufen`, `de.mako.tarif.epex.missing` |
| `processd-agent` | `processd` | `tool-calling` | 7 on marktd, processd | `de.mako.engine.process.initiated`, `de.mako.engine.aperak.rejected`, `de.mako.engine.process.failed` |
| `sperrd-agent` | `sperrd` | `tool-calling` | 6 on makod, processd | `de.mako.accounting.sperrauftrag`, `de.mako.sperr.*`, `de.mako.engine.process.completed` |
| `portald-agent` | `portald` | `tool-calling` | 8 on accountingd, billingd, einsd, marktd | `de.mako.billing.rechnung.erstellt`, `de.mako.eeg.anlage.foerderung-auslaufend`, `de.mako.accounting.mahnung.issued`, `de.mako.vertrag.*` |
| `regulatory-reporting-agent` | `regulatory.reporting` | `tool-calling` | 5 on processd | _manual / scheduled_ |
| `replacement-value-agent` | `replacement.value` | `tool-calling` | 3 on edmd | `de.mako.messwert.reading.quality.warning`, `de.mako.engine.process.completed` |
| `mabis-agent` | `mabis.submission` | `tool-calling` | 7 on edmd, netzbilanzd | `de.mako.mabis.submission.failed`, `de.mako.mabis.korrekturbedarf.opened`, `de.mako.messwert.reading.quality.warning` |
| `smgw-diagnostics-agent` | `smgw.diagnostics` | `tool-calling` | 5 on edmd, marktd | `de.mako.messwert.cls.compliance-issue`, `de.mako.messwert.smgw.cert.expiry-warning`, `de.mako.messwert.reading.quality.warning`, `de.mako.messwert.reading.direct.stored`, `de.mako.engine.process.initiated`, `de.mako.markt.geraet.konfiguration.updated` |
| `vpp-billing-agent` | `vpp.billing` | `tool-calling` | 3 on billingd, marktd | `de.mako.vpp.dispatch.confirmed`, `de.mako.vpp.settlement.berechnet` |
| `gabi-gas-agent` | `gabi.gas.balancing` | **coded skill** (no model) | 0 | `de.mako.gabi.alocat.missing` |
| `einsd-batch-agent` | `einsd.batch` | `tool-calling` | 9 on edmd, einsd, productd | `de.mako.eeg.settlement.batch-due`, `de.mako.eeg.compliance.*`, `de.mako.eeg.anlage.foerderung-auslaufend` |

Activate them with `[bundled_agents]`. A role-scoped build contains only its own
role's specialists, so `enable_all` never activates another Marktrolle's agents.

---

## Model providers

Open one of the 30 manifests in `agents/` and find `spec.models`.
Use the provider name there as the TOML table name.
Choose the protocol your server supports with `backend`.

| Provider | `backend` | Connection |
|---|---|---|
| Anthropic | `anthropic` | API key required |
| OpenAI Responses | `openai` | The default endpoint requires a key. A custom `api_base` accepts an optional bearer. |
| Google Gemini | `gemini` | API key required |
| Chat Completions | `chat-completions` | Set `api_base` for vLLM, Ollama or another compatible server. The key is optional. |
| AWS Bedrock | `bedrock` | Build with `--features bedrock` and set `aws_region`. Credentials come from the AWS chain. |

### How do I use a local Responses server?

Replace the matching provider table. For a manifest naming `anthropic`, use

```toml
[providers.anthropic]
backend = "openai"
api_base = "http://localhost:8000/v1"
```

Agentd posts to `/v1/responses`. The server must serve the model named in the
manifest. Omit `api_key` to send no authorization header. For an authenticated
gateway add `api_key = "env:GATEWAY_KEY"`. Agentd reads only that table’s key.
A blank key or a base URL with credentials, a query or a fragment blocks startup.

---

## Security

| Concern | Implementation |
|---|---|
| **`POST /api/v1/runs` auth** | OIDC/JWT via `Claims`, with the deployment tenant pinned; startup refuses missing OIDC unless `allow_insecure_no_auth = true` |
| **`POST /api/v1/runs` authorization** | Cedar `api:run.start`, from the same compiled set the runtime checks every effect against. `api:agent.list` gates the two inventory reads. A valid token is not a grant |
| **Oversight surface auth** | OIDC only — no dev mode. Not mounted when OIDC is disabled |
| **Oversight authorization** | Cedar `api:*` verbs; reading, claiming and deciding are separate, and `POST /events` is the machine door |
| **Effect authorization** | Cedar on every effect: server allowlist, secret-to-model refusal, delegation depth, no declassification. `DenyAll` baseline — there is no `AllowAll` |
| **Inbound webhook HMAC** | Standard Webhooks (`webhook-signature`) required in production; constant-time verification; 401 on mismatch |
| **Mutating tools** | None are granted by active manifests |
| **Admission** | payload fields are re-validated at the boundary; only identifiers that pass are trusted |
| **Authority-bearing arguments** | `protected_fields` with `require_trusted` — counterparty-derived values are refused |
| **Tool transport** | one MCP client per server, routed by the server component of a `tool://` grant, so a call cannot reach a different server offering the same tool name |
| **Personal data at rest** | Key ring seals journal, cases, events and task proposals; erasure destroys the case's wrapping key |
| **Egress ceiling** | `max_sensitivity_egress` and `max_sensitivity_journaled` per agent |
| **Record attribution** | `[attestation]` signs every journal record under the workload identity; unset is a startup warning, `required = true` a refusal |
| **Split-view detection** | `[witness]` submits checkpoints for cosignature over C2SP `tlog-witness`; a witness refuses a history that does not extend the one it saw |
| **Back-pressure** | `[quota] max_concurrent_runs`, reserved in the store at admission — durable, cross-instance, and released when a run suspends. 429 when exhausted |
| **Readiness** | `/health/ready` reads a journal checkpoint under a two-second ceiling — the store this plane cannot admit without, and the one the built-in database ping does not cover |
| **Arm boundary on a worklist row** | A role build asserts no compiled specialist hands a finding to another arm's desk, so a misconfiguration fails closed. The confidentiality duty of §§ 6a, 7a EnWG is the deployment's Cedar policy, enforced at runtime |
| **Declaration identity** | `/api/v1/agents` and `/agents/catalog` report each specialist's `version` and the digest over its canonical manifest, so a running plane can be checked against the file a reviewer approved |
| **Observability** | agentplane's instruments (runs by terminal status, policy denials, budget refusals, quarantines, breached obligations, open cases and tasks) are bridged onto `GET /metrics`. They are emitted at `info`: a `warn` deployment must admit `agentplane.metric=info` |
| **API keys** | `api_key`, `mcp_api_key`, `keyring.vault.token`, `audit_hmac_secret` are `SecretString` — never in logs or debug output. Bedrock credentials come from the AWS chain, not from config |
| **Grant truth** | `cargo xtask check-tool-grants` checks every `tool://` grant against the server's own `read_only_hint`, and refuses a mutating grant on a `tool-calling` agent |
| **Least privilege** | `cargo xtask check-prompt-tools` holds the grants and the procedure to the same set in both directions, so a specialist cannot hold a server's whole read surface again |

---

## Upgrading agentplane

agentplane is pre-freeze: a minor may change a durable format — id spellings,
chain digests, effect keys, sealed-envelope bindings, store schemas — with no
migration, and the store is then **recreated**, never opened in place. agentd
holds no production data a recreate loses beyond the runs themselves, so every
such upgrade takes the same steps:

1. **Drain.** Stop the emitters (or route `POST /webhook` away) and let running
   work conclude. A run still open after the upgrade does not resume: its
   declaration or policy-bundle digest moved, so agentplane quarantines it
   naming both, and its admission key does not deduplicate a redelivery under
   the new build.
2. **Keep what an auditor may ask for.** `agentplane export` with the *old*
   binary writes the journal to a file; keep that binary beside it, because
   `agentplane verify` of the same build is what checks it.
3. **Stop agentd and recreate the store.** redb: move the journal file aside.
   PostgreSQL: drop and recreate the database `journal.url` names — agentplane
   creates its schema on connect.
4. **Re-provision the Vault transit keys** when the key-name derivation moved:
   one key per erasure scope, named by `VaultTransit::key_name`, each with
   `deletion_allowed=true`.
5. **Witnesses.** The recreated log publishes under the same origin
   `mako/agentd/<tenant>`, and a witness holds every checkpoint to the last it
   cosigned, so its first submission is refused as an integrity failure —
   correctly: it is another history under that name. Arrange the reset with each witness
   operator before starting, or start with `[witness]` removed until they have.
6. **Start agentd.** Startup refuses a store this build cannot read before
   anything appends to it: redb refuses a file an earlier build wrote at open
   (its tables have other shapes), and for both backends the newest run must
   verify end to end under the running build
   (`Stores::refuse_an_unreadable_journal`, `tests/it/durability.rs`).

The `agentplane` operator CLI against the store takes `--store` as a path or a
`postgres://` URL with `--tenant`; `halt` and `hold` take `--actor`;
`reconcile` and `acknowledge` take `--reason`; a decision is
`decide <task> approve|reject`.

---

## Configuration

```toml
# agentd.toml
#
# Every top-level key comes before the first table header: TOML binds a bare
# key to the most recent table, and every config type is `deny_unknown_fields`.
#
# `tenant` scopes every store key and the erasure keys with them.
tenant          = "stadtwerke-musterstadt"
public_base_url = "https://agentd.internal:9580"

sweep_interval_secs  = 60    # warns, breaches, escalates, expires, wakes, recovers

mcp_api_key         = "env:AGENTD_MCP_API_KEY"
inbound_hmac_secret = "env:AGENTD_INBOUND_HMAC_SECRET"

# Where a completed run's decision is delivered, durably — see below.
audit_webhook_url = "https://erp.example/hooks/agent-decisions"
audit_hmac_secret = "env:AGENTD_AUDIT_HMAC"

# How long a claimed admission key is kept; absent means forever. A retired key
# admits its duplicate again. `0` is refused.
# admission_retention_days = 30

[http]
addr = "0.0.0.0:9580"

# ── Proposals ─────────────────────────────────────────────────────────────────
# One desk-assistant run per open Freigabe, admitted once per entry, so the
# proposal waits in the Desk. Each is a model run; off, it runs on request only.
[vorschlaege]
automatisch    = true   # default
intervall_secs = 60     # default; how often processd's queue is read; 0 is refused

# ── Quoting a rule ────────────────────────────────────────────────────────────
# The passage index `cargo xtask index-sources` builds from your own
# regulatories/ mirror; it is copyrighted text and never shipped. Absent or
# unreadable, quote_source and find_source refuse every call (a startup
# warning), and no sentence naming a rule is belegt.
[quellen]
index = "/var/lib/agentd/quellen-index.json"

# ── Back-pressure ─────────────────────────────────────────────────────────────
# Per-tenant, reserved in the store at admission, so it holds across instances.
# A slot is released when a run seals, fails or *suspends*. Absent means
# unbounded (each run is still held to its manifest's `budgets`). Exceeding it
# answers /webhook 429.
[quota]
# max_concurrent_runs  = 64
# max_tokens_per_month = 200_000_000

# ── Who wrote each record ─────────────────────────────────────────────────────
# Required for [witness]. The key comes from you and is never minted here.
# `openssl rand -base64 32` produces a seed. Publish the public half.
# [attestation]
# required = true
# key_id   = "spiffe://mako/agentd"
# seed     = "env:AGENTD_SIGNING_SEED"

# ── Somebody else who saw the log grow ────────────────────────────────────────
# Requires [attestation].
# [witness]
# quorum        = 1     # zero is refused; above the witness count is refused
# interval_secs = 3600
# [[witness.witnesses]]
# name       = "witness.example.org"
# url        = "https://witness.example.org"
# public_key = "..."    # 32 bytes, standard base64

# ── Durable state ─────────────────────────────────────────────────────────────
# One backend holds the journal, the cases, the tasks, the timers and the
# events. Put it on persistent storage.
[journal]
backend = "redb"                        # a single instance
path    = "/var/lib/agentd/journal.redb"
# backend = "postgres"                  # several instances sharing one store,
# url     = "env:AGENTD_JOURNAL_URL"    # where Postgres arbitrates the fencing

# ── Model providers ───────────────────────────────────────────────────────────
# The key is the name a manifest's `spec.models` refers to; `backend` is the
# wire it speaks.
[providers.anthropic]
backend = "anthropic"
api_key = "env:ANTHROPIC_API_KEY"

# [providers.local]
# backend  = "chat-completions"
# api_base = "http://vllm:8000/v1"      # required — no default for your server

# ── Which specialists this deployment runs ────────────────────────────────────
# Prompts, models, tool grants, ceilings and subscriptions are the manifests'
# and the subscription table's; config only picks which specialists run.
[bundled_agents]
enable_all = true
# enable = ["mako-agent", "billing-anomaly-agent"]   # or name them

# ── Identity ──────────────────────────────────────────────────────────────────
# Required for the oversight surface and the roles `api:run.start` and
# `api:agent.list` are decided from. Startup refuses its absence unless
# allow_insecure_no_auth = true (development only).
[oidc]
issuer   = "https://keycloak:8080/realms/mako"
audience = "agentd"

# ── Sealing ───────────────────────────────────────────────────────────────────
# The wrapping key is created inside Vault and never leaves it. Omit and the
# plane starts unsealed, with a warning.
[keyring]
required = true
[keyring.vault]
address = "https://vault.internal:8200"
mount   = "transit"
token   = "env:VAULT_TOKEN"

# ── Authorization ─────────────────────────────────────────────────────────────
# Omit to use mako's own, embedded from policy/agentd.cedar. A file here
# *replaces* them: Cedar allows on any matching permit, so a least-privilege
# file cannot narrow one it inherited.
[policy]
# path = "/etc/agentd/policy.cedar"
agent_posture = "advisory"          # or "supervised" — see below
# klassifizierung_ref = "…"         # required under "supervised"

# ── Tool transports ───────────────────────────────────────────────────────────
# Every server a manifest grants a tool on must appear here, or startup fails.
# A key may not contain `-` (agentplane reserves hyphens in tool wire names).
[mcp_servers]
makod       = "http://makod:8080/mcp"
marktd      = "http://marktd:8180/mcp"
processd    = "http://processd:8580/mcp"
billingd    = "http://billingd:9280/mcp"
edmd        = "http://edmd:8380/mcp"
invoicd     = "http://invoicd:8280/mcp"
accountingd = "http://accountingd:9380/mcp"
einsd       = "http://einsd:9180/mcp"
netzbilanzd = "http://netzbilanzd:8680/mcp"
productd    = "http://productd:9080/mcp"
vertragd    = "http://vertragd:9780/mcp"
```

### Why does agentd refuse an MCP connection?

Check that the deployed Marktrolle includes the specialist in `enable` and its tools.
At startup, agentd calls `tools/list` on each required server. Each granted tool must
appear exactly once. Reads require `readOnlyHint: true`, `_meta.x-mcp.level: read`
and no destructive hint. Writes require `readOnlyHint: false` and
`act-with-approval`. The shipped advisory grants allow only reads.

If startup reports an authority mismatch, compare the live tool with its manifest
and server snapshot. An optional `reviewed_authority` must match the live level.
Changing a server declaration cannot expand a grant.

---

## Triggering an agent run

**Via CloudEvent webhook**

Set `WEBHOOK_ID` to the body’s `id` and sign the exact bytes you send.
A mismatched ID returns `400 webhook_id_mismatch`. A conflicting `tenantid`
or another tenant’s marktd feed returns `403 event_tenant_mismatch`.

```bash
curl -X POST http://agentd:9580/webhook \
  -H "Content-Type: application/cloudevents+json" \
  -H "webhook-id: $WEBHOOK_ID" \
  -H "webhook-timestamp: $WEBHOOK_TIMESTAMP" \
  -H "webhook-signature: $WEBHOOK_SIGNATURE" \
  -d '{
    "specversion": "1.0",
    "type": "de.mako.billing.rechnung.erstellt",
    "source": "urn:mako:billingd:tenant:stadtwerke-musterstadt",
    "id": "123e4567-e89b-12d3-a456-426614174000",
    "data": { "malo_id": "51238696012", "lf_mp_id": "9900357000028", "record_id": "..." }
  }'
```

`type`, `source` and `id` are required. Reposting the same envelope returns
`202` with the existing run.

**Starting a run** — `agent` addresses one specialist directly, bypassing
routing; without it, every specialist subscribed to `event_type` runs, and none
subscribing is a `422`. An `Idempotency-Key` makes a retried request answer
with the run it already started. A name no activated specialist answers to is
`404`, and a field the request does not have is `422`. The answer is `202`
with the run ids; the run is read at `/api/v1/oversight/runs/{run}`:

```bash
curl -X POST http://agentd:9580/api/v1/runs \
  -H "Authorization: Bearer $JWT" \
  -H "Content-Type: application/json" \
  -H "Idempotency-Key: dispute-R2026-001" \
  -d '{
    "agent": "billing-anomaly-agent",
    "event_type": "manual.billing.explanation",
    "input": { "record_id": "da5343db-ed18-4edd-aaf6-45481c8bf905", "position_number": 1 }
  }'
```

Use the billing record UUID. Position numbers start at one.

**Resolving triage** — what an operator's console does:

```bash
# What is waiting for me?
curl -H "Authorization: Bearer $JWT" \
  http://agentd:9580/api/v1/oversight/tasks

# Reserve it, then decide. No actor field: it comes from the token.
curl -X POST -H "Authorization: Bearer $JWT" \
  http://agentd:9580/api/v1/oversight/tasks/$TASK/claim
curl -X POST -H "Authorization: Bearer $JWT" -H "Content-Type: application/json" \
  -d '{"approved": true, "reason": "correction due today", "amendment": null}' \
  http://agentd:9580/api/v1/oversight/tasks/$TASK/decide
```

---

## CloudEvents emitted

| Event type | When |
|---|---|
| `de.mako.agent.decision.made` | A run reaches a terminal state. Carries `{run, case, outcome, chain_head}` under a `tenantid` extension, with the run id as `id`, `subject` and `partitionkey`. The case (or standalone run) supplies `correlationid`. A governed run names its declared agent in `authid` with `authtype=service_account`. |

The answer is not in it: shipping a run's output would be an undeclared egress.
`chain_head` lets a receiver ask this plane to prove the run;
`GET /api/v1/oversight/runs/{run}` holds the reasoning. There is no `time`
attribute — time inside a run comes from journaled `clock.now` effects.

`outcome` is the journal's spelling of the conclusion (`RunStatus::as_str`):
`succeeded` for a completed run, and otherwise `failed`, `exhausted`,
`quarantined`, `cancelled`, `abandoned` or `withheld`. `quarantined` means an effect's outcome cannot be established (a
failure may be unwound, an unknown outcome may not); `abandoned` is that doubt
closed by a person; `withheld` is a run paused because the authority it acts
for was withdrawn by a `subject:` halt, resumed when the halt is lifted. A
failed run carries **`reason`**, absent (not `null`) on success — asserted in
`tests/it/evidence.rs`.

---

## Decision delivery

When a destination is configured, every conclusion is delivered durably —
**the journal is the outbox.**

```mermaid
graph LR
    ADM["Run admitted"] -->|"registration"| REG[("push registration")]
    RUN["Run reaches a<br/>terminal state"] --> JRN[("journal record")]
    JRN --> W["Delivery worker"]
    REG --> W
    W -->|"POST + webhook-signature"| RX["ERP / receiver"]
    RX -->|"2xx"| CUR["cursor advances"]
    RX -.->|"non-2xx"| W
```

Agentd registers delivery at admission. Only HTTP 2xx advances the cursor.
After the retry limit, the receiver is parked with its cursor intact.
Use `POST /api/v1/oversight/push/rearm` to resume it.

```toml
audit_webhook_url = "https://erp.example/hooks/agent-decisions"
# Standard Webhooks: `webhook-signature: v1,<base64>` over
# `{webhook-id}.{webhook-timestamp}.{body}`, verifiable with
# `mako_service::webhook::verify_request`.
audit_hmac_secret = "env:AGENTD_AUDIT_HMAC"

# During rotation, send both signatures in a single header.
# audit_hmac_secret_previous = "env:AGENTD_AUDIT_HMAC_OLD"
```

Use distinct signing keys of at least 24 bytes each. Remove
`audit_hmac_secret_previous` once every receiver accepts the current key.
