# vertragd

`vertragd` is the LF's customer registry and retail contract engine for B2C and
B2B customers: Kunden, Versorgungs- and Rahmenverträge, online Vertragsschluss
and Widerruf, Kündigung, Tarifwechsel and Preisanpassung, and the valid-time
assignment of a MaLo to its product and § 14a EnWG modules. It is also the
gateway that maps a customer's OIDC identity to the MaLo-IDs they may see. It
speaks no EDIFACT: Anmeldung and Kündigung reach the market through `processd`.

| | |
|---|---|
| **Port** | 9780 (`deploy/ports.toml`) |
| **Database** | PostgreSQL, `public` schema (`migrations/0001_schema.sql`) |
| **MCP** | 22 tools, 4 prompts at `/mcp` |
| **Emits** | `de.mako.vertrag.*` (contract lifecycle, Bestellung, Widerruf) and `de.mako.contract.party-erased` with the customer UUID and owned contract references through the transactional outbox |
| **Consumes** | `de.mako.engine.*` process outcomes at `POST /api/v1/events`; `de.mako.tarif.angebot.angenommen` at `POST /api/v1/webhooks/angebot` |
| **Depends on** | processd, accountingd, edmd, outputd, productd |

Subscribe by `dataschema`. Completed `order@1` items give the supply start for each point. `product-lifecycle@1` identifies the terminating party or a withdrawal. `product-notice@1` gives the effective day of a price change, term end or renewal.

Run `just check-esales` from the workspace with Docker, uv and sibling `esales` and `open-utility-stack` checkouts. It validates synthetic outbox payloads and delivers each signed notice twice to a disposable esales database.

For Konto suspensions, set `[konto].billingd_url` and a dedicated
`billingd_token` with `read-billing`. Vertragd checks the active site and
matches charge digests to the contract and MaLo. A match permits review.
Only confirmed execution changes the physical status.

See [Creditor suspension orders](../../site/content/docs/services/vertragd.md#creditor-suspension-orders)
for withdrawal and reconciliation.

The customer record holds verified electricity reseller documents under `electricity_reseller_evidence`. Billing receives them with the invoice recipient for the supply period.

An accepted CPQ quotation creates the framework and every site contract in one transaction. Both inbound webhooks require CloudEvents 1.0, match the signed `webhook-id` to `id` and deduplicate by source and ID. Retry with the original body. An Anmeldung or Kündigung completion must name its process and give an explicit result. Ersatzversorgung requires the household classification.

## Run

```bash
just dev    # the whole estate, vertragd on deploy/demo/vertragd.toml, seeded
VERTRAGD_CONFIG=deploy/demo/vertragd.toml cargo run -p vertragd -- --check-config
just test-vertragd-db
```

## API

Reuse an ERP contract ID only with the same customer and framework. A conflict
returns `409 contract_owner_conflict` without dispatch. Erased IDs refuse new contracts,
portal logins, customer updates and payment details.

Set `komponenten[].bilanzkreis` to the Strom balance group’s X- or Y-EIC or the Gas operator’s code. If omitted, processd requires a single default for that Sparte.

For a sharing agreement, record the plant MeLo in the component’s `sharing_community_id`. Online orders take it in `items[].anmeldung.sharing_community_id`.

| Route | Purpose |
|---|---|
| `/api/v1/kunden` (+ `/{id}`, `/person`, `/zahlungsinformation`, `/identitaeten`, `/portfolio`, `/export`, `/anonymize`) | Kunden and their DSGVO export / erasure |
| `GET /api/v1/kunden/authenticate`, `GET /api/v1/kunden/by-sub/{sub}` | OIDC identity → Kunde → MaLo-IDs (asked by `portald`) |
| `/api/v1/kunden/{id}/vertraege`, `/api/v1/vertraege/{id}` (+ `/kuendigen`, `/widerruf-kuendigung`, `/stornieren`, `/tarifwechsel[/angebot]`, `/preisgarantie`, `/kuendigungsfrist`) | Versorgungsverträge |
| `/api/v1/kunden/{id}/rahmenvertraege`, `/api/v1/rahmenvertraege/{id}` (+ `/kuendigen`, `/malos`) | Rahmenverträge |
| `PUT\|GET /api/v1/rechtsdokumente/{key}` | Rechtsdokumente — `PUT` by `art`, `GET` by SHA-256 |
| `POST /api/v1/bestellungen` (+ `/{id}/annehmen`, `/ablehnen`, `/nachweis`, `/widerruf`) | Online order with its Bestellnachweis (§ 312j Abs. 4 BGB), `angebot_ref` and `Idempotency-Key` |
| `POST /api/v1/vertraege/{id}/widerruf` | Widerruf of an online contract |
| `GET /api/v1/lieferbeginn/fruehestens` | The earliest Lieferbeginn an order placed today may name, with each bound |
| `POST /api/v1/vertraege/{id}/komponenten/{komp}/kuendigung-vorversorger/freigeben` · `…/zurueckziehen` | Release or withdraw an Anmeldung held by the answer to its Kündigung beim Vorversorger — refused, storniert, or confirmed for another date; a withdrawal lists a confirmed Kündigung under `marktprozesse_offen` |
| `GET /api/v1/malo/{malo_id}/produkte`, `GET\|POST /malo/{malo_id}/sect14a` | Product and § 14a module slices `billingd` bills from |
| `/api/v1/messstellenvertraege/{melo_id}/{msb_mp_id}`, `/aggregatorvertraege`, `/ggv/{ggv_id}/betreiber` | Other customer contracts |
| `/api/v1/webhooks/endpoints` (+ `/{id}`, `/rotate-secret`, `/test`, `/deliveries`, `/replay`), `GET /api/v1/events` | Webhook subscriptions and the event feed |
| `GET /api/v1/openapi.json` | The OpenAPI document, committed as `openapi.json` |

A Kündigung or Tarifwechsel that misses its Frist is refused `422` with
`fruehestens` and the `rechtsgrundlage`.

One order accepts one frozen offer. Supply the original `items[].id` and Anmeldung details for each point; a returning customer supplies `kunde.customer_id`. The `order@1` events report each item’s state.

`POST /api/v1/vertraege/{id}/stornieren` is the Lieferant's (LF, ADMIN). It ends each component still waiting on its Anmeldung, drops what has not left yet, and announces `de.mako.vertrag.lieferbeginn.storniert`. A market process already at its receiver is not withdrawn: it is listed under `marktprozesse_offen` and announced as `de.mako.vertrag.stornierung.marktprozess`. The [guide](https://hupe1980.github.io/mako/docs/services/vertragd/) holds the table of states.

HTTP 422 `lieferbeginn_zu_frueh` returns the latest of the frozen offer minimum, the market Vorlauffrist and the applicable withdrawal restriction in `fruehestens`. The requested date may be changed and the order resubmitted.

On acceptance, `de.mako.vertrag.bestellung.angenommen` emits two events. Subscribers use `dataschema` to select the order outcome or the new product. Both carry the original order reference. An Ersatzversorgung announces the active product from its Lieferbeginn without an order reference.

Every `product-lifecycle@1` identifies the contract as `mako:vertrag/<contract number>`, matching billingd’s contract-rated charges. The product ID is the contract UUID. Vertragd omits `product.account` because site bindings do not establish an account for the whole contract.

`de.mako.vertrag.belieferung.beendet` carries `product-lifecycle@1` with state
`terminated`. Its `dataschema` is `urn:open-utility-stack:product-lifecycle:1`.
The effective date is the last supplied component’s inclusive Lieferende in Europe/Berlin.
Mixed or unmapped supply sectors use `other`. Product events use the contract ID as subject. Order outcomes use the partner’s `bestellreferenz`. A timely Widerruf reports the order or product state it changes. A late Widerruf carries vertragd’s own schema. The subscription worker signs each envelope. [Event catalog](https://hupe1980.github.io/mako/docs/reference/events/)

Each portal login belongs to one customer per tenant. Use the identity endpoint to change its site scope. The same scope applies to portal checks, REST and MCP lookups by subject.

## Customer ownership

Use one customer per Messstellenvertrag or Aggregatorvertrag term. A change of
owner starts a new term. Export includes both contract types and GGV membership
as operator. Resolve open orders before erasure. Check `retained_correspondence`
for the ordinary retention date of order and withdrawal evidence. A later withdrawal can extend that date. Each extension adds an audit entry.

## Configuration

`tenant`, `lf_mp_id`, `processd_url`, `accountingd_url`, `edmd_url` (each with
an `_api_key`), `inbound_secret` for marktd, an independent `angebot_secret`
for productd (omit to disable quotation intake), `erp_webhook_url` / `erp_hmac_secret` (the webhook endpoint `default`),
`[subscriptions] retention_days`, `outputd_url`, `[absender]
name` (the § 126b BGB declarant), `[database]`, `[oidc]`. `productd_url`,
`outputd_url` and `[absender] name` are required once `[policy]
vertragsschluss` is set. `ersatzversorgung_produkt` prices an Ersatzversorgung
accepted on a 55013; without it none is opened.

`[policy]`:
[`vertragsschluss`](https://hupe1980.github.io/mako/docs/services/vertragd/#policy-vertragsschluss)
(`mit_bestellung` / `mit_annahme`, no default — unset, `POST
/api/v1/bestellungen` refuses `409 policy_nicht_gesetzt`),
`lieferbeginn_in_widerrufsfrist`, `bestellbutton_beschriftungen` and
`nach_kuendigungsablehnung` beside it,
[`dsr`](https://hupe1980.github.io/mako/docs/services/vertragd/#policy-dsr),
and [`aufbewahrung_zusatz_jahre`](https://hupe1980.github.io/mako/docs/services/vertragd/#policy-aufbewahrung)
— years kept beyond the six-year § 147 AO floor before the daily sweep deletes
the correspondence of an order that never became a contract.
All are listed in the
[operator policy reference](https://hupe1980.github.io/mako/docs/reference/operator-policy/).

The [operator guide](https://hupe1980.github.io/mako/docs/services/vertragd/)
covers the statutory rules, data model, authorization, online Vertragsschluss
and Widerruf, Kündigung, Tarifwechsel, DSGVO, events and the full configuration.

The billing candidate feed accepts an inclusive, bounded pair of end dates for recovery. Its response identifies the enumerated range and supply-component count. [Billing candidate contract](https://hupe1980.github.io/mako/docs/services/vertragd/)
