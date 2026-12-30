+++
title = "Heat and water"
description = "How mako bills district heating and drinking water: indexed price clauses under § 24 Abs. 4 AVBFernwärmeV, CO₂ statements, VAT and the split wastewater fee."
weight = 22
+++
`WAERME` and `WASSER` are product categories like `STROM` and `GAS`. The catalog
lives in [productd](@/docs/services/productd.md), and
[billingd](@/docs/services/billingd.md) bills them with the engine it uses for
electricity and gas. Neither division has market communication, so `makod` takes
no part.

mako holds no heat or water meter readings. The caller of
`POST /api/v1/billing/{malo_id}/calculate` states them in `waerme_meter` or
`wasser_meter`; a request without them is refused.

## District heating prices

| Price | Setting | Billed as |
|---|---|---|
| Basic price | `GRUNDPREIS`, EUR per month | months × price |
| Capacity price per month | `LEISTUNGSPREIS`, EUR per kW and month | kW × price × months |
| Capacity price per year | `data.waerme_leistungspreis_eur_per_kw_year` | kW × price / 12 × months |
| Working price, fixed | `ARBEITSPREIS_EINTARIF`, ct/kWh | kWh × price |
| Working price, indexed | `abrechnung.waerme_indexed_price` | kWh × the clause's price |

The months come from the meter input or, where it states none, from the billing
period. If a product sets both capacity prices, the annual one applies. A product
with neither working price is refused with `KEIN_ARBEITSPREIS`.

## The price clause

A clause ties the working price to one or more published indices:

```text
P = P0 × (a + w₁ · I₁/B₁ + w₂ · I₂/B₂ + …)        a + w₁ + w₂ + … = 1
```

`P0` is the agreed base price, `a` the fixed share, `w` the weight of an index,
`B` its base value and `I` the value published for the reference month.

```json
"abrechnung": {
  "waerme_indexed_price": {
    "base_price_ct_per_kwh": "8",
    "base_date": "2025-01-01",
    "fixed_share": "0.2",
    "price_decimals": 2,
    "adjustment_dates": [{ "month": 1, "day": 1 }, { "month": 7, "day": 1 }],
    "index_lag_months": 3,
    "indices": [
      { "name": "Erdgas", "element": "cost", "fuel_cost": true,
        "weight": "0.5", "base_value": "100",
        "values": [{ "year": 2025, "month": 4, "value": "110" },
                   { "year": 2025, "month": 10, "value": "125" }] },
      { "name": "Wärmepreisindex", "element": "market", "fuel_cost": false,
        "weight": "0.3", "base_value": "80",
        "values": [{ "year": 2025, "month": 4, "value": "80" },
                   { "year": 2025, "month": 10, "value": "90" }] }
    ]
  }
}
```

- `P0` applies from `base_date` until the first adjustment date after it.
- On each adjustment date the price is formed anew from the index month
  `index_lag_months` earlier. Here 1 January reads October and 1 July reads April.
- The operator records the index values. mako fetches none.
- If the contract averages several months, record the average as the value of the
  reference month.

### What the bill shows

For January 2026 the clause above adds these lines after the working price:

```text
Index Erdgas (Kostenelement, Brennstoffkosten; Gewicht 0,5): Wert 10/2025 125, Basiswert 100
Index Wärmepreisindex (Marktelement; Gewicht 0,3): Wert 10/2025 90, Basiswert 80
Arbeitspreis ab 01.01.2026: 8 ct/kWh × (0,2 + 0,5 × 125 / 100 + 0,3 × 90 / 80) = 9,3 ct/kWh, kaufmännisch gerundet auf 2 Nachkommastellen
Anteil des Brennstoffkostenfaktors an der Preisänderung: 66,67 % (0,6 von 0,9 ct/kWh)
```

The price is rounded once, to `price_decimals` places of a cent, half away from
zero. All other figures on the formula line are exact, so a customer can
recompute it. The EN 16931 invoice carries the same lines as notes.

The last line is the fuel factor's share of the change since the preceding
price. § 24 Abs. 4 Satz 3 AVBFernwärmeV requires it: „Bei Anwendung der
Preisänderungsklauseln ist der prozentuale Anteil des die Brennstoffkosten
abdeckenden Preisfaktors an der jeweiligen Preisänderung gesondert auszuweisen.“
It needs the index values of the preceding adjustment too.

### What is refused

productd refuses a malformed clause when the product is written, and the engine
checks it again on every invoice.

| Code | Cause |
|---|---|
| `INDEXWERT_FEHLT` | An index has no value for the month the clause reads. The invoice is refused even if the product also has a fixed working price, because the contract does not name that price. |
| `PREISANPASSUNG_IM_ZEITRAUM` | An adjustment date falls inside the billing period. The message names the dates. |
| `PREISKLAUSEL_VOR_BASISDATUM` | The period starts before `base_date`. |
| `PREISKLAUSEL_UNGUELTIG` | The weights and the fixed share do not sum to 1, an index has no name, a base value is not positive, or a district heating element is missing. |

For district heating, [§ 24 Abs. 4 AVBFernwärmeV](https://www.gesetze-im-internet.de/avbfernw_rmev/__24.html)
requires clauses to reflect „sowohl die Kostenentwicklung bei Erzeugung und
Bereitstellung der Fernwärme durch das Unternehmen als auch die jeweiligen
Verhältnisse auf dem Wärmemarkt“. mako therefore requires at least one index with
`element: "cost"` and one with `element: "market"`, and `fuel_cost` on every
index. This checks the form only. Whether the weights are appropriate for your
network is your decision.

A heating period with an adjustment inside it is not split automatically.
§ 24 Abs. 3 AVBFernwärmeV asks for a split by time that also takes seasonal use
into account. Bill the parts as separate periods, each with its own quantity.

productd's quotation endpoints do not read price clauses. They price only the
fixed work price, so do not use them to quote a product with a clause.

### Electricity and gas

`abrechnung.indexed_price` and `abrechnung.gas_indexed_price` take the same
clause for contracts tied to Phelix or TTF; `element` and `fuel_cost` are
optional there. List the first day of all twelve months and set
`index_lag_months` to `0` to bill each month at its own index value. billingd
splits such a period at the adjustment dates and reads the consumption of each
part.

To enter a contract written as `margin + factor × index`, choose any `P0` above
the margin and set `fixed_share = margin / P0`, `weight = 1 − fixed_share` and
`base_value = P0 × weight / factor`. For 0.7 ct/kWh plus 0.1 ct per EUR/MWh,
`P0 = 10` gives a fixed share of `0.07`, a weight of `0.93` and a base value of
`93`.

## Statements on a heat bill

- **CO₂ cost.** `data.waerme_co2_kosten_ct_per_kwh` bills the CO₂ cost the
  supplier bore for the delivered heat. A fully renewable network states `0`, and
  no cost line appears. `data.waerme_co2_emission_g_per_kwh` adds the statements
  of [§ 3 Abs. 1 CO2KostAufG](https://www.gesetze-im-internet.de/co2kostaufg/__3.html),
  also at zero cost. See [billingd](@/docs/services/billingd.md) for the price
  behind them.
- **Heat from EU ETS plants.** `data.waerme_ets_anteil_pct` states the share of
  the heat from plants in the EU ETS 1 in percent, `0` for a network without one.
  An emission figure without the share is refused.
  - That share is priced at the auction average of the calendar year before the
    invoice is issued (§ 3 Abs. 4 Nr. 4 b CO2KostAufG): 80.63 EUR/t for an invoice
    issued in 2027. The rest takes the § 4 Abs. 1 price of the delivery year, and
    the invoice shows both parts.
  - For a building first connected after 1 January 2023 the act does not cover
    heat from such plants (§ 2 Abs. 4): use a product without the emission figure.
- **Renewable share.** `data.waerme_erneuerbar_anteil_pct` prints the renewable
  share of the delivered heat in percent (`35` = 35 %). It moves no money and
  does not change the VAT rate.
- **VAT.** 19 %, or 7 % for deliveries from 1 October 2022 to 31 March 2024
  (§ 28 Abs. 6 UStG). A period that crosses a change is refused by the engine
  with the date to split at; billingd splits it and divides the stated quantity
  by days.

Every heat invoice is also available as an EN 16931 e-invoice.

mako does not produce the other statements of
[§ 5 FFVAV](https://www.gesetze-im-internet.de/ffvav/__5.html), such as the full
energy mix, the weather-adjusted comparison with the previous year and the
primary energy factor. It also does not produce the monthly consumption
information of [§ 4 Abs. 4 FFVAV](https://www.gesetze-im-internet.de/ffvav/__4.html)
and does not manage AVBFernwärmeV contract terms.

## Water and wastewater

Prices are keys of the product's `data`:

| Key | Billed as | VAT |
|---|---|---|
| `wasser_grundpreis_eur_per_month` | months × price | 7 % |
| `wasser_mengenpreis_eur_per_m3` | fresh water in m³ × price | 7 % |
| `schmutzwasser_eur_per_m3` | (fresh water − deductions) in m³ × price | by `abwasser_regime` |
| `niederschlagswasser_eur_per_m2_year` | sealed area in m² × price / 12 × months | by `abwasser_regime` |

Drinking water carries the reduced rate (§ 12 Abs. 2 Nr. 1 UStG with Anlage 2
Nr. 34).

**Deductions.** Water that never reaches the sewer reduces the wastewater
quantity, not the fresh water. List each metered volume in
`wasser_meter.absetzungen` with its reason, for example `GARTENWASSER` for a
garden meter. The bill shows one line per deduction. Deductions above the fresh
water quantity are refused.

**Split wastewater fee.** Wastewater is billed by volume and rainwater by the
sealed area in `wasser_meter.versiegelte_flaeche_m2`.

**Fee or price.** `abwasser_regime` is `PUBLIC_LAW_FEE` by default: a municipal
fee outside the scope of VAT. billingd then issues two documents, an invoice for
the drinking water and a [Gebührenbescheid](@/docs/services/billingd.md#gebuehrenbescheid)
for the fee. With `PRIVATE_LAW_CHARGE` the wastewater carries 19 % and stays on
the invoice.

A product without a drinking water price is refused with `KEIN_TRINKWASSERPREIS`.
