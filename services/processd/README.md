# processd

`processd` is the process decision engine for NB, LF and MSB: for each
`de.mako.engine.process.initiated` from `marktd`'s fan-out it applies the
Entscheidungsbaum of the Marktrolle that owes the answer and sends the answer to
`makod` as a command — automatically where the tree decides, through an operator
approval queue bounded by the business Frist where it does not. Beside the
decisions it keeps the process read model (per-PID KPIs, the overdue list, the
§ 7a Abs. 5 EnWG Gleichbehandlung evidence) and, in an NB build, the
Sperrauftrag queue (Strom and Gas) that answers the Lieferant, records field visits
and reports their outcomes through `makod`. An NB or MSB build also hands other
work on site to any workforce tool as a [Feldauftrag](https://hupe1980.github.io/mako/docs/services/processd/#feldauftraege)
and takes the result back.

Use `GET /obs/processes?document=IFT-21029&transaction=01` to locate an original transaction.
The `list_processes_by_family` MCP read accepts the same filters. Narrow either
with `answer_context` (`owed`, `expected`, `informational` or `unresolved`).

A Verpflichtungsanfrage needs the NB’s original `market_reference`. Both automatic and reviewed answers retain it alongside the process ID.

An identified Neuanlage needs the NB’s inspection findings before processd can answer it.

Each ESA request, order or withdrawal held for review has its own queue entry, document number and deadline.

A joint 55036 stays in NB review. The Desk shows the dated shares, and the decision preview explains the approval hold.

For IFTSTA 21029, the open-process list and process detail carry the addressed market reference and the party’s answer responsibility.

| | |
|---|---|
| **Port** | 8580 (`deploy/ports.toml`) |
| **Database** | PostgreSQL — approval queue, decisions, read model, Sperrauftrag queue, Feldaufträge |
| **MCP** | 34 tools, 8 prompts at `/mcp` |
| **Emits** | `de.mako.obs.deadline.approaching`, `de.mako.obs.stp.parity.alert`, `de.mako.sperr.*`, `de.mako.feld.*` |
| **Consumes** | `de.mako.engine.*` and `de.mako.markt.versorgung.*` at `POST /webhook` (HMAC) |
| **Depends on** | makod, marktd; einsd and vertragd optional |

Role features (`role-{lf,nb}-{strom,gas}`, `role-msb`; composites `lf-only`,
`nb-only`, `msb-only`, `integrated` — the default) select which decision paths
a binary answers for. Among the NB answers: `E_0622` refuses an Anmeldung whose
Bilanzkreis no Zuordnungsermächtigung covers (Prüfschritt 60 verbrauchend, 260
erzeugend), and a Gas Anmeldung on an assigned Marktlokation first asks the LFA
with UTILMD 44010.

The Desk previews the complete QUOTES offer against the original commercial request. For 35002, 35004 and 35005 the MSB can submit an IFTSTA 21033 refusal.

Klärfall reads expose the role-visible process’s original market reference and answer context in REST, MCP and the Desk.

The MSB answers a Steuerungsauftrag through `makod` using the original `tx_id` and, for confirmation, the execution record’s `reference_id`.

## Run

```bash
just dev    # the whole estate, processd on deploy/demo/processd.toml, seeded
PROCESSD_CONFIG=deploy/demo/processd.toml cargo run -p processd -- --check-config
cargo run -p processd --no-default-features --features nb-only   # one role only
```

## API

| Route | Purpose |
|---|---|
| `POST /webhook` | Signed CloudEvent from this tenant’s `marktd`; PID claims must agree |
| `GET /api/v1/decisions`, `/api/v1/queue` | Anmeldung STP decisions; approval queue |
| `GET /api/v1/klaerfaelle` · `/{id}` | Open Klärfälle, paged and filtered by partner and cause, with the most frequent causes; one with its history |
| `POST /api/v1/klaerfaelle/{id}/assign` · `/resolve` · `/dispatch` | Take, close or „korrigieren & senden" a Klärfall, journaled against the principal |
| `POST /api/v1/queue/{id}/approve` · `/reject` | Decide a queued answer (`application/json`; `body_sha256` → `412` when stale); makod's pre-send check runs first — `422 pruefung_abgelehnt` / `nicht_geprueft`, nothing marked |
| `POST /api/v1/start-supply` · `-gas`, `/end-supply` · `-gas` | LF Lieferbeginn / Lieferende bootstrap |
| `GET /api/v1/eog`, `/api/v1/neuanlage` | EoG and `E_0608` Neuanlage case logs |
| `GET /obs/processes`, `/obs/kpis`, `/obs/overdue` | Process read model |
| `GET /api/v1/audit/gleichbehandlung` | § 7a Abs. 5 EnWG evidence (`?year=&format=csv`) |
| `GET /api/v1/counterparties`, `/{mp_id}/{rolle}` | Gegenpartei-Akte: how a counterparty answered what it owed (`?von=&bis=&format=csv`) |
| `/api/v1/sperr-orders` | Sperrauftrag queue (NB build) |
| `/api/v1/feldauftraege` | Feldaufträge: open, plan, report and withdraw work on site; `/arten` lists every kind with its result schema (NB or MSB build) |
| `/api/v1/webhooks/endpoints` · `/api/v1/events` | Webhook endpoints, deliveries and replay for the emitted CloudEvents; the outbox as a feed |
| `GET /api/v1/openapi.json` | The OpenAPI 3.1 document of every `/api/v1` route, committed as `openapi.json` |

Every route checks a Cedar action in `policies/processd.cedar`; the full table is
in the operator guide's [Routes and authorization](https://hupe1980.github.io/mako/docs/services/processd/#routes-and-authorization).

## Approvals

Freigaben shows the original Anmeldung, the evidence needed to decide it and any pending delivery. For a Tranche, it names the missing dated assignment, allocation or share. Approve a held Lieferbeginn once. processd retries unfinished commands after a restart. [Operator guide](../../site/content/docs/services/processd.md#approved-strom-notices)

## Isolated shadow review

A `[shadow_review]` installation imports a hash-pinned local review file into PostgreSQL and serves the named NB readers at `GET /api/v1/shadow/review` and the read-only MCP tool `get_shadow_review`. Named resolvers can record an evidence reference and reason at `POST /api/v1/shadow/review/{id}/resolve`. The installation constructs its review router before any market clients or workers. [Configuration and operator walkthrough](https://hupe1980.github.io/mako/docs/services/processd/#isolated-shadow-review)

## Configuration

- `[identity]`: `tenant` (required, the data-isolation key), one MP-ID list
  per Marktrolle — `nb_mp_ids`, `lf_mp_ids`, `msb_mp_ids`, one code per Sparte
  each, matching `makod`'s `[[party]]` entries — and `verbundene_lieferanten`
  (required, `[]` included; the own `lf_mp_ids` are affiliated as well). Each module answers only under its own role's
  codes.
- `[makod]`, `[marktd]` (`url`, `api_key`), `[webhook] inbound_secret` — the
  secret of processd's entry in marktd's `[[subscriptions.endpoints]]`, which
  is how marktd delivers to it — `[oidc]`.
- Per role: `[nb]`, `[lf]` (`[[lf.bilanzkreise]]`, with validated X- or Y-EICs for Strom), `[msb]`, `[esa]`, `[eog]`;
  `[obs]` and `[sperr]` for the outbound notices — `[sperr] erp_webhook_url` is
  the webhook endpoint `default`; `[subscriptions]` (`retention_days`,
  `allow_loopback`) governs the ones registered over the API.

Policy: [`[policy] msb_vorlauf_lesart`](https://hupe1980.github.io/mako/docs/services/processd/#policy-msb-vorlauf-lesart).

The [operator guide](https://hupe1980.github.io/mako/docs/services/processd/)
covers every decision pipeline and its Entscheidungsbaum, the Fristen, the read
model, the Sperrauftrag queue, the Feldaufträge and the full configuration reference.

For a Strom Lieferbeginn, grid operators can read the original Anmeldung’s
[case briefing](https://hupe1980.github.io/mako/docs/services/processd/#switch-briefing)
at an instant. Each former supplier has its own receipt and expiry evidence.
