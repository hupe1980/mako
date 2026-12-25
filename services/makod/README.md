# makod

`makod` is the market-communication daemon for every Marktrolle a deployment
declares: it assembles the domain workflow crates into one process engine on a
durable [SlateDB](https://github.com/slatedb/slatedb) event store, receives and
sends EDIFACT over AS4, takes ERP commands over REST and serves the BDEW
API-Webdienste Strom.
Eight modules register **85 workflows** over 494 Prüfidentifikatoren; which
ones run is decided by `[deployment] rollen`.

Use the original `market_reference` to disambiguate open transactions at one
location. Omit the field only for a unique match. A 409 lists the candidates
in `open_references`. Rehearsals return them in `selection.open_references`
and MCP `submit_command` errors in `structuredContent.open_references`.

REQOTE, QUOTES, ORDERS and ORDRSP use the document number without a
separate `transaction`. For a WiM offer or refusal, copy the intended REQOTE
from `open_references` into `market_reference`.

WiM Rechnungsabwicklung (17006), Datenabruf and configuration answers require `order` with `sender_mp_id`,
`receiver_mp_id`, `document` and `orders_pid`. On `order_reference_mismatch`,
copy the matching entry from `open_orders`. A rehearsal lists the same choices
under `selection.open_orders`.

For API-Webdienste, configure the proxy to forward the authenticated
Marktpartner-ID. MaLo-ID callbacks go to that participant. Retrying with a new
transaction ID requires the original UUID in `initialTransactionId`.

Answer a Strom Stornierung with the 55022 sender (`requester_mp_id`), BGM
number (`document`) and IDE transaction (`vorgang_id`). Withdraw your own
unanswered Strom Anfrage with `gpke.stornierung.initiieren` and its `malo_id`;
add `pid` when an Anmeldung and a Kündigung both wait.

For EDIFACT WiM Gerätewechsel, send the same `market_reference` with the APERAK and the business answer. Each has its own set of open requests.

Rehearse `wim.wertebestellung.anbieten` with `bindungsfrist_tage` in whole days (default 14). For an ESA Bestellung, the MSB checks consent at the location of the addressed offer. A missing or ambiguous offer stops the order. For an ESA Abbestellung, include `messprodukt` to stop a single product. Omitting it stops every subscription at the location.

For a Strom Störungsmeldung, send the meter registry’s `messtechnik` with
`wim.stoerung.bestaetigen`. It determines the Ergebnisfrist.

A queued CONTRL identifies each reportable syntax fault by its original UNH identity and position.

For outbound UTILMD, a stated transaction-reason supplement must belong to the process edition’s PID column.

Makod answers detected format violations with APERAK Z35. Coded AHB findings use Z29 for a missing mandatory field and Z39 for an inadmissible code. Check an outbound file with `makotest validate outbound.edi --on YYYY-MM-DD --for-sending`.

The process history shows the original market reference, receipt and deadlines.
Use its `market_reference` to select the transaction when a Modell-2, 21029 or
17116 decision has several candidates. For an invoice number shared by several
parties, submit the decision with the original `process_id`. The operator guide covers routing,
equipment commissioning, billing offers and formula dispatch. [Operator guide](../../site/content/docs/services/makod.md)

| | |
|---|---|
| **Port** | 8080 REST (`deploy/ports.toml`); 4080 AS4 inbound and 8090 API-Webdienste when enabled |
| **Database** | none — SlateDB on local disk or S3/GCS/Azure (`[storage]`) |
| **MCP** | 18 tools, 6 prompts at `/mcp` |
| **Emits** | Engine, GaBi and VPP notifications to `[erp] webhook_url`, with a stable outbox ID across retries |
| **Consumes** | EDIFACT and Redispatch XML over AS4; `de.mako.markt.malo.updated` at `POST /webhooks/marktd` |
| **Depends on** | marktd for MaLo lookup, active consent at ESA request and order, iMS recipients and Modell-2 network-use evidence |

Webhook sources use `urn:mako:makod:tenant:<engine UUID>` for process events, AS4 forwarding and Netzzugang. Derive the source from `[deployment] tenant` with `mako_service::cloudevent::engine_source`.

Inbound AHB checks use the roles and sectors of the NAD parties from `[[party]]` and the tenant’s partner directory. Unknown facts appear in the validation report.

The MSB answers a Steuerungsauftrag through `makod` using the original `tx_id` and, for confirmation, the execution record’s `reference_id`.

## Run independent supplier-switch participants

From the repository root, `cargo run -p makod --example supplier_switch_pki -- target/supplier-switch`
creates fresh local test identities. Start all three participants with
`docker compose -f deploy/supplier-switch/compose.yaml up --build --wait`.
Their operator ports are 18801 (LFN), 18802 (NB) and 18803 (LFA), bound to
localhost. Their tokens are `dev-lfn-operator`, `dev-nb-operator` and
`dev-lfa-operator`. Each has its own tenant, keys and persistent store.
The NB's master-data service uses port 18804. The [supplier-switch guide](https://hupe1980.github.io/mako/docs/services/makod/#run-a-three-participant-switch)
shows how to drive the six signed market exchanges and capture the original EDIFACT.

## Read an exchanged market message

A verified AS4 exchange publishes one `de.mako.message.sent` at the sender
and one `de.mako.message.received` at the receiver for each parsed EDI@Energy
member. The sender records transmission time. The receiver uses its signed
receipt time. Use `data.from`, `data.to` and the UNH `data.reference` to
identify the member. Each instance supplies its own process UUID in
`correlationid` when it can identify the process.

For APERAK and CONTRL notices, check `process_resolved` before assigning the notice to a process. Conflicting references leave the notice unassigned.

Use the local `data.archive_id` at `GET /api/v1/market-messages/{archive_id}`
to retrieve the full EDIFACT interchange. The default conservative policy
grants `ReadMarketMessage` to `erp-operator`. Raw bytes can include names and
addresses. The event carries neither.

## Simulate a deadline

For a development instance, set `[development]` with
`clock = "simulated:2026-12-11T08:00:00Z"`. On its authenticated HTTP port,
`GET /api/v1/dev/clock` reads the frozen instant. Send `{"hours": 24}` to
`POST /api/v1/dev/clock/advance` or `{"now": "2026-12-14T08:00:00Z"}`
to `PUT /api/v1/dev/clock`. The instant persists in the instance's store.
The deadline scheduler, GPKE command timestamps and direct EDIFACT intake
use that time. A signed AS4 receipt retains its physical timestamp.
The conservative policy grants `ManageDevClock` to `erp-operator`.


## Run

When HTTP is enabled, `MAKO_OPERATIONS_ADDR` selects a separate listener
for `/livez`, `/readyz` and `/metrics` (Cedar `ReadMetrics` for the scrape).
The default logs a dynamically assigned loopback address. Set a fixed private
address for your scraper.

```bash
just dev    # the whole estate, makod on deploy/demo/makod.toml, seeded
cargo run -p makod -- --config deploy/demo/makod.toml --check-config   # every finding, --json for the /admin/einrichtung body
cargo run -p makod -- --config deploy/demo/makod.toml --check          # every startup validation, then exit
cargo run -p makod -- --config deploy/demo/makod.toml migrate          # pending state migrations, then exit
```

`makod` runs its own `main` rather than the `mako-service` runner. It refuses
to start without durability (`[storage] data_dir` or `allow_volatile`), without
a credential on the HTTP port (`auth_keys` or `[oidc]`), and without a path for
outbound EDIFACT (`[party.as4]` key material, `[erp] edifact_outbox_webhook_url`
or `[as4] allow_no_signing`).

Keep the same AS4 `message_id_domain` while deliveries are pending. After a restart, the outbox reuses the entry ID and first attempt time so the partner can recognise a retry.

With local storage, the daemon, `--check` and `migrate` take the same writer lock before opening SlateDB. Use `--probe-ready` to check a running daemon and `--check-config` to inspect its configuration. An operating-system process exit releases the lock. Keep `.makod.lock` in place. The configured data directory may be a symlink to the real directory. Its managed `db/` must stay inside that directory.

For a local Strom NB rehearsal, `makod shadow` opens its own SlateDB and captures workflow effects. Use the reconciled example to compare its validated reply with an independent expectation. [Operator guide](https://hupe1980.github.io/mako/docs/services/makod/#shadow-capture)

Generation assignments in GPKE Teil 2 chapters 2.4.2.3–5 (pp. 44–53) use the
NB's complete 55607 and dated Tranche assignments in marktd. An accepted
55608 or receipt for the subsequent BGM+Z89 releases the 55037 notices.
A confirmed supplier switch freezes the affected future assignments from marktd.
Use the original Anmeldung ID to retry their Aufhebungen.

## Sign outbound webhooks

Set `[erp] webhook_secret_file` for ERP or EDIFACT webhook delivery. With
`[marktd] url`, set a separate `[marktd] webhook_secret` for incoming deliveries. For [key rotation](../../site/content/docs/architecture/erp-integration.md#how-do-i-rotate-the-makod-webhook-key),
set `previous_webhook_secret_file` and `previous_webhook_secret_until` together.

## Deliver ESA readings

For `wim.wertebestellung.liefern`, copy `process_id`, `esa_mp_id`, location,
`messprodukt` and the original `request_document` from the confirmed order.
Makod checks those values against the recorded Bestellung before sending.

## Verify an ESS Fahrplan

Makod checks the exact message ID and every signed reference before a stored
AS4 receipt can establish market delivery. Extra or duplicate references fail.
[Fahrplan connectivity tests](../../site/content/docs/reference/as4-bdew.md#how-do-i-test-fahrplan-connectivity)
receive a signed AS4 receipt and never advance a market workflow.

`makod fahrplan nomination.json --replay replay.json --pool nord --revision "$APPROVED_REVISION" --message-id DailyTrade --created-at 2026-10-24T10:00:00Z`
checks a Flexpool nomination against its release replay and prints a first ESS document without sending it.

Run `cargo test -p makod --test it -- ess_fahrplan::` for sale and purchase
XML, quarter-hour balances and a signed AS4 retry. See the
[schedule guide](../../site/content/docs/reference/schedules.md) for party roles.

## Test a workflow on both stores

Run `cargo test -p makod --test it -- e2e_lieferbeginn::` to exercise the Strom acceptance and rejection paths. Each scenario has a `::memory` and a `::slatedb` test. Use `store_scenario!(name)` with an async function generic over `S: ScenarioStore` and give each participant a separate `S::fresh().await`.

Run `just test-histories` to replay the recorded scenarios in `tests/histories`. Each command is tried with an injected append failure before the live run. The test checks the event stream and outbox after both attempts.

For a single-party driver, add `store_scenario!(case_name, WorkflowType, WORKFLOW_NAME)` in `tests/it/e2e_driver_histories.rs`.

1. Put an array of synthetic `command` objects in `tests/histories/case_name.json`, each wrapped in a `command` field.
2. Run `just record-history case_name` and review the recorded decisions.

CI compares scenario names and driver identities with the production registry.

To approve an intentional change, run `just record-history e2e_lieferbeginn_strom_happy_path` and inspect the JSON diff. This replaces one fixture with fresh envelope IDs and timestamps. Keep synthetic inputs in the test. A recorded command can contain personal data if the fixture uses real messages.

## API

| Route | Purpose |
|---|---|
| `POST /api/v1/commands` | ERP command — starts or answers a process |
| `POST /api/v1/probe/{command}` | Preview an Anmeldung, a Freigabe answer or an order response without writing |
| `POST /edifact` | Complete EDIFACT interchange with matching UNT and UNZ counts and references |
| `POST /as4/inbox/<MP-ID>` (`:4080`) | AS4 inbox per `[[party]]`, signed and encrypted |
| `GET /api/v1/format-candidates/{fv}/impact` | Compare a consultation profile with the operator’s local archive. The Desk’s Formatwechsel view reads the JSON report. JSON and CSV distinguish assessed messages, affected messages, individual findings and skipped input. |
| `GET /api/v1/invoic/{process_id}/rechnung` | BO4E invoice data, with each unambiguous line price adjusted for its Korrekturfaktor |
| `/admin/partners`, `/admin/malo`, `/admin/migrations` | Partner registry, MaLo cache, live format-version migration |
| `GET /admin/einrichtung`, `GET /api/v1/policy` | Configuration findings and policy report |
| `GET /api/v1/processes/{process_id}/supplier-execution` | LF order identity and reported physical outcome |
| `GET /api/v1/openapi.json` | OpenAPI 3.1 |

Retry a linked supplier notice with its original Anmeldung process ID and application reference. The originating process exposes each delivery receipt. [Command registry](../../site/content/docs/services/makod.md#command-registry)

## Configuration

`makod.toml` (`--config`, `MAKOD_CONFIG`; CLI flag → `MAKOD_*` → file →
default) requires:

- `[deployment] rollen` — any of `lf-strom`, `lf-gas`, `nb-strom`, `nb-gas`,
  `msb-strom`, `msb-gas`, `esa-strom`, `bkv-strom`, `tk-gas`, `eiv-strom`; each needs exactly one
  `[[party]]` MP-ID.
- `[[party]]` — `mp_id`, `roles`, `primary`, and `[party.as4]` with the signing,
  encryption **and** TLS key pairs (`tls_cert_pem_file`, `tls_key_pem_file`;
  a party without them is refused).
- `[[as4.partner]]` — `mp_id`, `endpoint` and `encryption_cert_pem_file` for a
  partner makod sends to; a receive-only partner omits both.
  `[[as4.partner]] quirks` and `[as4] lenient_receipts` are refused at load.

Pass the Gas application’s process ID when several Anmeldungen share a MaLo. For a Strom 55038 or Gas 44038, `get_process_history` returns the displaced assignment, its verified earlier Anmeldung and the delivery evidence for that specific notice when available.

For an FMS control order, `get_process_history` returns the admitted SR limit in whole watts or the release, its original transaction UUID and Mako’s receipt time.

For a Gas Lieferbeginn, `get_process_history` returns the 44037 recipient, exclusive end date and available delivery receipt on the originating Anmeldung.

A Strom Lieferbeginn confirmation derives the incumbent’s earlier end from the linked `A34` reply and the original application receipt (GPKE Teil 2, chapter 2.1.2, step 10, pp. 23–24).

A business reply must identify one original for the addressed parties. Redispatch XML acknowledgements also match the document type, creation time and applicable revision. Unmatched acknowledgements go to operator review.

Use `gpke.readings.request` (electricity) or `geli.readings.request` (gas) to order metering data. The answer identifies the order, product, delivery point and period. Use `gpke.readings.complain` for a missing or disputed electricity reading. For a disputed value, supply the delivered MSCONS reference.

For a Gas master-data change, pass the received `process_id` to `geli.stammdaten-aenderung.beantworten`. The process supplies the original transaction and its addressed counterparty.

AS4 evidence retains each signed receipt by leg. Routed EDIFACT, DVGW and Redispatch XML workflows use the first positive receipt’s wire timestamp (GPKE Teil 1, chapter 7, p. 27). REST and hosted delivery retain their first local receipt separately. A supplier inquiry must repeat its original application’s parties, transaction, date and receipt.

MSB assignment confirmations repeat the order’s transaction and supply their own start date. A Gesamtvorgang answer names its report and transaction. If an unreferenced status matches several open processes, select the originating process before proceeding.

Policy: [`[policy.as4] unbekannte_absender`](https://hupe1980.github.io/mako/docs/services/makod/#policy-as4-unbekannte-absender),
[`[policy.ingest] unbekannter_vorgang`](https://hupe1980.github.io/mako/docs/services/makod/#policy-ingest-unbekannter-vorgang).

The [operator guide](https://hupe1980.github.io/mako/docs/services/makod/)
covers every configuration key, the deployment-role map, AS4, the command
registry, Cedar authorization and the MCP surface.
