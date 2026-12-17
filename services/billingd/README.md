# billingd

`billingd` is the Lieferant's billing engine. It prices a Marktlokation's
period from the product in `productd`, the consumption in `edmd` and the grid
pass-through costs in `marktd`, and issues the result as a BO4E `Rechnung` with
an EN 16931 model (XRechnung CII, PEPPOL UBL, ZUGFeRD via `outputd`). It knows
no grid topology, no EDIFACT and no customer master data.

Billingd scores invoices in Rust before dispatch. Look up the stored findings
by record ID. A model is never required to hold, review or release an invoice.

| | |
|---|---|
| **Port** | 9280 (`deploy/ports.toml`) |
| **Database** | PostgreSQL — `billing_records`, `billing_charge_references`, `steuerzeilen`, `unbilled_periods`, `invoice_number_series`, `event_outbox` |
| **MCP** | 18 tools, 6 prompts at `/mcp` |
| **Emits** | `de.mako.billing.charge.rated`, `de.mako.billing.rechnung.erstellt`, `de.mako.billing.xrechnung.b2g.ready`, `de.mako.billing.abrechnungsinformation.monatlich`, `de.mako.vpp.settlement.berechnet` |
| **Consumes** | `de.mako.vpp.dispatch.confirmed` at `POST /api/v1/webhooks/vpp-dispatch` with `source`, `id` and `data.tx_id`. The signed `webhook-id` must match `id`. |
| **Depends on** | `productd`, `edmd`, `marktd`, `vertragd`, `outputd`, `accountingd` |

`POST /api/v1/billing/charges/match` checks a complete set of charge references and evidence digests for one tenant, contract and MaLo. It returns a boolean.

For `RATED_PRODUCT_UNREPRESENTABLE`, check the quantity and rate units. If a calculation returns `INVOICE_TOTAL_UNREPRESENTABLE`, check the amounts and advances before retrying. Keep the original quantities and prices at full precision.

Read unrounded `rated-charge@1` documents in `rated_charges` on previews and billing records. Contract-rated lines identify the contract in `source_reference` as `mako:vertrag/<id>`. A supplier’s out-of-scope fee uses section `fees`. Municipal assessments use `energy.public-fee` and receive a separate Gebührenbescheid. A Storno reverses the booked lines. A revised reading emits the difference at the booked price. A price change reverses the outstanding quantity and issues the full new rating. Keep both lines together in that order. A retry returns the existing replacement ID.

A supplier feed-in tariff uses the rates in its product. Einsd settles the Netzbetreiber’s EEG obligation and sends its receipt directly to accountingd. Each entitlement has one issuer.

For residential Mieterstrom, the assigned SOLAR tariff supplies the dated Grundversorgung comparison. The invoice shows the ceiling and any reduction. [Billing guide](https://hupe1980.github.io/mako/docs/services/billingd/#solar-mieterstrom-and-ggv)

A requested electricity reverse charge requires dated reseller evidence for both parties. Preview and issuance return `422 RESELLER_EVIDENCE_REQUIRED` with the affected parties and reasons when coverage is missing.

## Run

```bash
just dev    # the whole estate, billingd on deploy/demo/billingd.toml, seeded
BILLINGD_CONFIG=deploy/demo/billingd.toml cargo run -p billingd -- --check-config
```

## Energy-sharing credits

Record the plant MeLo as `sharing_community_id` on the supply component in vertragd.
A `SHARING` invoice requires edmd’s allocation for that plant, participant and complete billing period.
Billing checks the quarter-hour trace against the participant and community balances. A measured zero is billable. [Operator guide](https://hupe1980.github.io/mako/docs/services/billingd/)

## Billing watch

The LF workspace shows the latest discovery attempt, its closed range of ended supplies and each issuer’s outstanding periods. A failed candidate read has an unknown count. Replaying a recorded run key reuses the receipt. The watch and its MCP tools require the LF role in the installation’s tenant. [Operator guide](https://hupe1980.github.io/mako/docs/services/billingd/#billing-watch-and-recovery)

## API

| Route | Purpose |
|---|---|
| `POST /api/v1/billing/{malo_id}/calculate` · `/preview` · `/tarifwechsel` | bill a period, dry-run it, split it at a tariff change |
| `GET /api/v1/billing` · `/{id}` · `/review-queue` | records and the review queue |
| `POST /api/v1/billing/runs/sweep` | run one bounded billing sweep with a UUID Idempotency-Key |
| `GET /api/v1/billing/unbilled` · `/deadline-summary` | the § 40c Abs. 2 EnWG watch: periods the run could not bill, and per Lieferant owed / on time / late / overdue |
| `GET /api/v1/billing/{id}/nachrechnung` · `POST /nachrechnen` (token in the body) · `POST /{id}/verify-token/revoke` | Rechnung nachrechnen: the recomputation and seal verdict, the masked view portald renders, revoking the link |
| `POST /api/v1/billing/{id}/correction` | Storno. Supply `replacement` with the calculation inputs to issue the corrected invoice in the same transaction. Sending the replacement queues both documents |
| `POST /api/v1/billing/{id}/release` · `/reviewed` · `/versenden` | the risk gate's release, the review, dispatch |
| `GET /api/v1/billing/{id}/xrechnung` · `/ubl` · `/pdf` | XRechnung CII, PEPPOL UBL, ZUGFeRD PDF/A-3 |
| `POST /api/v1/billing/{id}/submit-b2g` | XRechnung CIUS check for a public-sector recipient |
| `POST /api/v1/billing/sammelrechnung/{rahmenvertrag_id}` | B2B Sammelrechnung |
| `POST /api/v1/billing/ggv/{ggv_id}` | § 42b EnWG Gemeinschaftliche Gebäudeversorgung |
| `POST /api/v1/billing/vpp/{vpp_id}` | § 41e EnWG VPP settlement as a Gutschrift |
| `/api/v1/webhooks/endpoints/**` · `GET /api/v1/events` | webhook endpoints, deliveries, replay, the event feed |
| `GET /api/v1/openapi.json` | the OpenAPI document; `openapi.json` here is its committed copy |

## Configuration

`tenant`; `productd_url`, `edmd_url`, `marktd_url` (required), `vertragd_url`,
`outputd_url`, `accountingd_url`; `seller_name` (required — every Rechnung and Gebührenbescheid names
it, and the start is refused without it) with `seller_vat_id` and/or
`seller_tax_number`; `seller_gln` (a GS1 GLN, BT-34 under EAS 0088 — a
BDEW-/DVGW-Codenummer is not one; absent, BT-34 is omitted); `erp_webhook_url` / `erp_hmac_secret` (the webhook endpoint
`default`); `[subscriptions] retention_days`; `[database]`,
`[oidc]`. `[gebuehrenbescheid]` is required to bill a public-law Gebühr.
`[policy]` selects [`settlement_form`](https://hupe1980.github.io/mako/docs/services/billingd/#policy-settlement-form).

The [operator guide](https://hupe1980.github.io/mako/docs/services/billingd/)
covers the billing arithmetic, § 40–§ 40c EnWG compliance, the risk gate,
scheduled billing runs and the full configuration reference.

Run `just check-konto-bills ../konto` against a local Konto clone containing v0.12.2. It verifies six documents and replays revised readings through REST and signed events in a temporary checkout. Two concurrent deliveries of each event must yield one application and one replay. The inbox must list corrections in booking order. Add `--postgres` to run the signed retries and correction suite in a disposable PostgreSQL 17 container.

The [sharing evidence sender](tools/deliver_sharing_evidence.py) delivers a booked sharing credit’s signed quarter-hour quantities to konto. See the [operator guide](../../site/content/docs/services/billingd.md) for credentials and invocation.
