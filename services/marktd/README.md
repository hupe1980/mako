# marktd

`marktd` is the market data hub for every Marktrolle: the source of truth for
what market messages are *about* — Marktlokationen and Messlokationen, the
supply status, devices, the location graph, price sheets, Referenzreihen,
Zuordnungsermächtigungen, counterparties — and the durable fan-out of every
`makod` and `marktd` event to its subscribers. It holds no domain policy: it
records `makod`'s process events and fans them out; `processd` decides.

| | |
|---|---|
| **Port** | 8180 (`deploy/ports.toml`) |
| **Database** | PostgreSQL 15+ with `btree_gist`; validity is half-open `[valid_from, valid_to)` under `EXCLUDE` constraints |
| **MCP** | 26 tools, 4 prompts at `/mcp` |
| **Emits** | `de.mako.markt.*` (e.g. `versorgung.changed`, `malo.updated`) and relayed `de.mako.engine.*`, HMAC-signed, from `urn:mako:marktd:tenant:{tenant}` |
| **Consumes** | `de.mako.engine.*` from `makod` at `[webhook] inbound_path` (HMAC) |
| **Depends on** | makod |

The event endpoint checks the source tenant and any `tenantid` before recording a delivery. A rejected envelope leaves its ID available for a corrected, signed retry. During the seven-day deduplication window, reuse the exact body for a retry or expect `409 event_delivery_conflict`.

A signed Anmeldung retains its original receipt time. The supply view lists unresolved applications in `unmeasured_applications` until the NB assigns a share or decides the application.

marktd matches signed edmd formula revisions and new MeLo/MSB assignments to the dated Lokationsbündel. Each owed formula and recipient is recorded for makod.

## Run

```bash
just dev    # the whole estate, marktd on deploy/demo/marktd.toml, seeded
MARKTD_CONFIG=deploy/demo/marktd.toml cargo run -p marktd -- --check-config
```

## API

Store the Marktlokation before writing a Bilanzierung with a balance group.
Marktd validates a Strom `bilanzkreis` as a `BilanzkreisId` and preserves a
nonblank Gas identifier as supplied.

`GET /api/v1/malos/{id}/paket-id?at=<RFC3339 instant>` and MCP `get_paket_id_at`
return the authoritative assignment, withdrawal or unrecorded state at that
instant. Recorded state includes the effective instant, retained signed makod
completion and originating AS4 archive. The receipt must echo the signed
references of a Marktprozesse business message. Both reads require
`read-utilmd-stammdaten` and use the deployment tenant. NBA authority comes from
that tenant's dated Strom network contract immediately before the change;
missing authority refuses ingest. Future and out-of-order deliveries do not
change the effective-time ordering.

`GET /api/v1/partners/{mp_id}` returns the tenant’s registered role, sector and recording time used for market-message validation. Registering an LF also queues the latest outstanding price sheet for each NB in the tenant.

| Route | Purpose |
|---|---|
| `/api/v1/malos/{id}`, `/api/v1/versorgung/{malo_id}` | Supply status on `?at=YYYY-MM-DD`; a Tranche’s dated parent on `?tranche_on=YYYY-MM-DD` |
| `/api/v1/melos/{id}`, `/zaehler/{zaehler_id}`, `/geraete/{geraet_id}` | Messlokation and devices |
| `/api/v1/partners`, `/nb-contracts`, `/msb-rahmenvertraege` | Counterparties and contracts |
| `GET /api/v1/zuordnungsermaechtigungen/{lf_mp_id}` | Zuordnungsermächtigungen naming the LF (from UTILMD 55071/55072) |
| `GET /api/v1/mabis-zp?stichtag=` | MaBiS-Zählpunkte per Bilanzierungsgebiet, Bilanzkreis and Zeitreihentyp active on that day |
| `GET /api/v1/bilanzierungen?von=&bis=` | Each Strom MaLo's Bilanzkreis, Zeitreihentyp and Aggregationsverantwortung over the period, in pages |
| `/api/v1/preisblaetter/{nb_mp_id}`, `-messung`, `-ka`, `-dienstleistung`, `-hardware` | Price sheets |
| `/api/v1/referenzreihen/{reihe}/werte` · `/wert` · `/import` | Published figures billing reads; `422 referenzwert_fehlt` when missing |
| `/api/v1/netzanschluss/begehren` | Netzanschlussbegehren and every answer the Netzbetreiber owes on them, with due dates (§ 17d EnWG, §§ 8, 8b EEG) |
| `/api/v1/esa/…` | ESA consent and framework |
| `/api/v1/webhooks/**`, `GET /api/v1/events` | Webhook endpoints (in-cluster receivers as `[[subscriptions.endpoints]]`), deliveries, replay, the event feed |

Every `GET` returns `rubo4e::current` types and every `PUT` passes the BO4E
gate. The full table is the operator guide's [Endpoints](https://hupe1980.github.io/mako/docs/services/marktd/#endpoints);
OpenAPI 3.1 at `/api/v1/openapi.json`, committed as `openapi.json`.

marktd republishes engine notifications under its own tenant source and event ID, retaining the handling labels and occurrence time and deriving the subscriber role locally. MSB subscribers receive Sperrung and Datenabruf events from workflows ending in `-msb`. Supply events identify the originating process in the CloudEvent subject. Lieferende closes only the named supplier’s assignment on the reported date. A confirmed supplier switch retains the outgoing LF through its inclusive end date. For event routing and dated Gas billing data, see the [operator guide](../../site/content/docs/services/marktd.md).

## Configuration

- `[markt] tenant`, `[database] url`.
- `[makod]` (`base_url`, `api_key`), `[webhook] inbound_secret`.
- `[oidc]` and `webhook.inbound_secret` are required for startup outside development.
  Every event requires a valid signature, including in development.
- `[mmma_import]` for the automated Mehr-/Mindermengenpreise import.

The [operator guide](https://hupe1980.github.io/mako/docs/services/marktd/)
covers the supply-status derivation, temporal integrity, Referenzreihen, the
fan-out, every route and the full configuration reference.
