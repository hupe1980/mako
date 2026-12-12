# einsd

`einsd` is the Netzbetreiber's Einspeiser registry and EEG/KWKG settlement
service. It settles plant entitlements monthly, issues electricity purchase
Gutschriften and records market premiums. Payout holds identify missing tax or
document evidence. The registry tracks Förderdauer, § 52 Pflichtzahlungen and
the §§ 53b–54 reductions of the anzulegender Wert.

| | |
|---|---|
| **Port** | 9180 (`deploy/ports.toml`) |
| **Database** | PostgreSQL — `einspeiser`, `eeg_anlagen`, `settlement_receipts`, `marktwert_preise`, `enfg_ledger`, … |
| **MCP** | 20 tools, 6 prompts at `/mcp` |
| **Typed reads** | six shared with their REST `GET`s, pinned in `mcp.snapshot.json` and `openapi.json` |
| **Emits** | `de.mako.eeg.verguetung.berechnet`, `de.mako.eeg.marktpraemie.berechnet`, `de.mako.eeg.veraeusserungsform.gewechselt`, `de.mako.eeg.anlage.*` |
| **Consumes** | none |
| **Depends on** | `edmd` (feed-in), `accountingd` and `marktd` (EnFG ledger) |

## Run

```bash
just dev    # the whole estate, einsd on deploy/demo/einsd.toml, seeded
EINSD_CONFIG=deploy/demo/einsd.toml cargo run -p einsd -- --check-config
```

Run `just test-einsd-db` with Docker. Each database-backed settlement test connects to its own PostgreSQL container. A setup failure fails the test.

## API

| Route | Purpose |
|---|---|
| `/api/v1/einspeiser` · `/api/v1/anlagen` | the register: Anlagenbetreiber and plants |
| `POST /api/v1/anlagen/{tr_id}/settle/{year}/{month}` | settle one plant's month |
| `POST /api/v1/settle/{year}/{month}` | settle every plant's month |
| `/api/v1/anlagen/{tr_id}/settlements` (+ `/{year}/{month}/correction`) | receipts, payout holds, corrections and signed `rated-charge@1` lines |
| `/api/v1/anlagen/{tr_id}/pflichtverstoesse` · `/aw-reduktionen` | § 52 Pflichtverstöße, §§ 53b–54 reductions |
| `/api/v1/marktwert/…` · `/api/v1/epex-monthly/…` | market-value series |
| `/api/v1/enfg/ledger/{year}/{month}` · `/enfg/mitteilung/{year}/{month}` | EnFG Belastungsausgleich |
| `GET /api/v1/anlagen/by-malo/{malo_id}/veraeusserungsform` | the form in force, for `processd` |
| `GET /api/v1/anlagen/ohne-mastr` · `/anlagen/unabgerechnet/{year}/{month}` · `/settlements/{year}/{month}/erklaerung` | the reads the Anlage page needs, each also an MCP tool answering the same type |
| `GET /api/v1/openapi.json` | the OpenAPI 3.1 document of every `/api/v1` route, committed as `openapi.json` |

Feed-in charges identify the registered `feed_in_contract`, or the plant’s TR-ID for statutory settlement. Corrections retain the original month’s reference. In a konto-connected deployment, konto pays the credit and accountingd uses `[eeg] payout_mode = "konto"`.

The full list with each Cedar action is the guide's
[Endpoints](https://hupe1980.github.io/mako/docs/services/einsd/#endpoints).

Tender settlement requires the awarded round (`gebotstermin`) for the § 51 cohort.
Automatic spot-price settlement requires metered intervals of exactly 15 minutes.
Hourly § 51 settlement checks adjacent spot prices when a run crosses the
billing month. For § 51b biogas tenders, the receipt shows feed-in at spot prices
≤ 2 ct/kWh separately. Settlement requires a complete metered month and spot curve.
[Spot-price inputs and review](https://hupe1980.github.io/mako/docs/services/einsd/#negativpreisregel)

## Configuration

`tenant`; `[database]`, `[oidc]`; `edmd_url`, `accountingd_url`, `marktd_url`
with their `_api_key`s; `erp_webhook_url` / `erp_hmac_secret`;
`[beihilfevorbehalt]` for recorded state-aid approvals. `[policy]` holds
[`beihilfe_politik`](https://hupe1980.github.io/mako/docs/services/einsd/#policy-beihilfe-politik)
and [`sect52_aufrechnung`](https://hupe1980.github.io/mako/docs/services/einsd/#policy-sect52-aufrechnung).

The [operator guide](https://hupe1980.github.io/mako/docs/services/einsd/)
carries every statutory rule with its Fundstelle, the settlement formulas and
the full configuration reference.

## Verify the konto payout handoff

With Docker running and a local konto checkout, export the PostgreSQL settlement
and pass its unchanged charges to a disposable kontod. The check verifies the
payee, amount and number of transfers in the generated pain.001 file.

```sh
MAKO_TEST_FEED_IN_CHARGES=/tmp/einsd-charges.json cargo test -p einsd --test it feed_in_rated_charges_preserve_vat_and_never_repeat_a_credit -- --ignored
python3 services/einsd/tests/konto_payout.py /path/to/kontod /tmp/einsd-charges.json ../konto/deploy/demo/compose.yaml
```
