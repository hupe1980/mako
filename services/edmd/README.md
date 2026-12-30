# edmd

`edmd` is mako's energy data management daemon for the Messstellenbetreiber,
Netzbetreiber and Lieferant. It stores meter readings — MSCONS delivered by
the `marktd` webhook, direct iMSys/SMGW push, IoT, bulk and Kafka intake —
validates and scores them, schedules reading orders (Ablesesteuerung) and
serves register-projected series to billing, balancing and the API-Webdienste.
[`meterstore`](https://github.com/hupe1980/meterstore) stores readings in
PostgreSQL. Enable `[archive]` to move settled history to Apache Iceberg V2.
One tenant-scoped catalogue maintains the three tables. Check each watermark
and partition health at `GET /api/v1/archive/status`. Billing SQL sees only
the authoritative interval table.

For Strom quarter-hours, `fnn: true` selects the BDEW calendar and returns
the MVE procedure for each Ersatzwert. Omit `bundesland` in that mode.
Gaps and faulty readings publish together. If a slot changes, rescan the window.
[Substitution options](https://hupe1980.github.io/mako/docs/services/edmd/#substitute-values)

For [corrections](https://hupe1980.github.io/mako/docs/services/edmd/#corrections),
send one unique `correction_id` UUID per interval and reuse it on an identical retry.

For [Kafka ingest](https://hupe1980.github.io/mako/docs/services/edmd/#kafka-batch-ingest-head-end-systems), restrict topic writes to the head-end system. Set `message_hmac_secret` to verify each retained record before storage.

Use RFC 3339 instants with offsets for interval boundaries. Submit quantities with up to five decimal places. For a batch crossing the storage watermark, split at the instant in the 422 response. [Ingest and retry rules](https://hupe1980.github.io/mako/docs/services/edmd/#push-session-idempotency)

| | |
|---|---|
| **Port** | 8380 (`deploy/ports.toml`) |
| **Database** | PostgreSQL — `migrations/0001_schema.sql` plus the meterstore tables created at startup; Iceberg catalog for the cold tier |
| **MCP** | 19 tools, 5 prompts at `/mcp` |
| **OpenAPI** | `GET /api/v1/openapi.json`, committed as `openapi.json` — every `/api/v1` route |
| **Emits** | `de.mako.messwert.formula.changed`, `de.mako.messwert.reading.*`, `de.mako.messwert.esa.typ2.delivery.*`, `de.mako.messwert.cls.*`, `de.mako.messwert.smgw.cert.expiry-warning` |
| **Consumes** | `de.mako.engine.process.completed` (MSCONS, GPKE Lieferbeginn/-ende), `de.mako.markt.malo.updated` at `POST /webhook` |
| **Depends on** | `marktd` (subscription, Bundesland, Lokationszuordnung) |

Electricity formula revisions and their validity are published with the virtual-meter write. marktd uses the recorded revision to determine which MSBs need a UTILTS.

## Run

```bash
just dev    # the whole estate, edmd on deploy/demo/edmd.toml, seeded
EDMD_CONFIG=deploy/demo/edmd.toml cargo run -p edmd -- --check-config
```

## API

| Route | Purpose |
|---|---|
| `POST /webhook` | signed `marktd` events with matching PIDs. A GPKE reading requires the process UUID, positive verdict, MaLo, role and date |
| `POST /api/v1/meter-reads/{rlm,gas,iot}/{malo_id}`, `/{malo_id}/bulk`, `/{malo_id}/substitute` | direct ingest and Ersatzwerte |
| `GET /api/v1/energy/{malo_id}` | the canonical register-projected series |
| `GET /api/v1/lastgang/{malo_id}`, `/zeitreihe/{malo_id}`, `/billing-period/{malo_id}` | raw and billing reads |
| `PUT /api/v1/tagesgewichte/{sparte}` | the daily weights an interval is divided by at a price change (§ 12 Abs. 2 StromGVV / GasGVV) |
| `/api/v1/zaehlerstandsgang/{malo_id}` | Zählerstandsgang |
| `GET /api/v1/sharing/{community_id}/allocation`, `/api/v1/sharing/participants/{malo_id}/allocation` | community and participant shares for a complete quarter-hour window, optionally scoped to the contracted plant |
| `/api/v1/reading-orders` | Ablesesteuerung |
| `/api/v1/archive/*`, `POST /api/v1/query/sql`, `/api/v1/iceberg` | cold tier |
| `/api/v1/smgw`, `/api/v1/surveillance/delivery` | SMGW registry, delivery surveillance |
| `DELETE /api/v1/gdpr/erasure/{malo_id}` | Art. 17 DSGVO erasure |
| `/api/v1/webhooks/*`, `GET /api/v1/events` | webhook endpoints, deliveries and replay on the emitted events; the outbox as a feed |

Sharing allocation settles plants in contractual order against the remaining demand. The participant response gives the credited kWh per quarter and the demand, grid draw and community totals needed to verify the credit. Each quarter requires a directional electricity reading at the assigned MeLo.

## Configuration

`[database] url`, `[identity] tenant`, `[marktd] url`/`api_key`,
`[webhook] inbound_secret` (the secret of edmd's entry in marktd's
`[[subscriptions.endpoints]]`) and `[oidc]` (or `allow_insecure_no_auth = true`
in dev). `[webhook] erp_webhook_url`/`erp_webhook_secret` is the webhook
endpoint `default`; `[subscriptions] retention_days`/`allow_loopback` govern the
endpoints registered under `/api/v1/webhooks/endpoints`.

Keep `identity.tenant` stable across restarts and key rotations. It selects the
meterstore namespace for all three tables. Send `reason` to the erasure endpoint.
The authenticated subject identifies the operator. `[privacy] erasure_secret`
enables suppression of subsequent deliveries. On rotation, keep the old key in
`retired_erasure_secrets`. Missing keys for active suppressions block startup.

`[policy]`:
[`physische_loeschung`](https://hupe1980.github.io/mako/docs/services/edmd/#policy-physische-loeschung).

The [operator guide](https://hupe1980.github.io/mako/docs/services/edmd/)
covers ingest, validation, substitutes and corrections, read windows, the cold
tier, reading orders, GDPR erasure and the full configuration reference.

The imsys gateway-state webhook verifies the publisher and makes its TR edition and TLS expiry available by installed gateway. See the [operator guide](../../site/content/docs/services/edmd.md).
