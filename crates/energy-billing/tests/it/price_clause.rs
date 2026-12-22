//! A Preisgleitklausel bills the price the contract states, step by step, or
//! nothing at all.

use billing::Rounding::HalfAwayFromZero;
use energy_billing::{
    BillingContext, BillingPeriod, EngineError, GasMeterInput, GridInput, Invoice, MeterInput,
    PriceClause, PriceClauseError, PriceElement, Product, ProsumerMeterInput, Quantities,
    RegulatoryRates, WaermeMeterInput,
};
use rust_decimal::{Decimal, dec};
use serde_json::{Value, json};
use time::{Date, macros::date};

/// `P0 = 8 ct`, 20 % fixed, 50 % gas (fuel cost), 30 % heat market; adjusted on
/// 1 January and 1 July from the index of three months before.
fn heat_clause() -> Value {
    json!({
        "base_price_ct_per_kwh": "8",
        "base_date": "2025-01-01",
        "fixed_share": "0.2",
        "price_decimals": 2,
        "adjustment_dates": [{"month": 1, "day": 1}, {"month": 7, "day": 1}],
        "index_lag_months": 3,
        "indices": [
            {"name": "Erdgas", "element": "cost", "fuel_cost": true,
             "weight": "0.5", "base_value": "100",
             "values": [{"year": 2025, "month": 4, "value": "110"},
                        {"year": 2025, "month": 10, "value": "125"}]},
            {"name": "Wärmepreisindex", "element": "market", "fuel_cost": false,
             "weight": "0.3", "base_value": "80",
             "values": [{"year": 2025, "month": 4, "value": "80"},
                        {"year": 2025, "month": 10, "value": "90"}]},
        ],
    })
}

fn clause(v: Value) -> PriceClause {
    serde_json::from_value(v).expect("a well-formed clause")
}

fn bill(product: Value, q: Quantities, from: Date, to: Date) -> Result<Invoice, EngineError> {
    let product: Product = serde_json::from_value(product).expect("a product");
    let rates = RegulatoryRates {
        behg_gas_ct_per_kwh: Ok(dec!(0.62)),
        ..Default::default()
    };
    product.build_engine(&GridInput::default(), &rates).bill(
        BillingContext {
            malo_id: "51238696781".into(),
            lf_mp_id: "9900000000001".into(),
            rechnungsnummer: "KLAUSEL-1".into(),
            period: BillingPeriod::new(from, to).unwrap(),
            regulatory_rates: rates.clone(),
            ..Default::default()
        },
        &q,
    )
}

fn heat() -> Quantities {
    Quantities {
        heat: Some(WaermeMeterInput {
            kwh_waerme: dec!(1000),
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn blocking_codes(err: &EngineError) -> Vec<&'static str> {
    match err {
        EngineError::ValidationBlocked { warnings } => warnings.iter().map(|w| w.code).collect(),
        other => panic!("expected a blocked validation, got {other}"),
    }
}

/// What a refusal says, and the edit of a valid clause that provokes it.
type Case = (&'static str, fn(&mut PriceClause));

const JAN: (Date, Date) = (date!(2026 - 01 - 01), date!(2026 - 01 - 31));

#[test]
fn a_two_index_heat_clause_bills_step_by_step() {
    let invoice = bill(
        json!({"category": "WAERME", "waerme_indexed_price": heat_clause()}),
        heat(),
        JAN.0,
        JAN.1,
    )
    .expect("a complete clause");

    // 8 × (0,2 + 0,5 × 125/100 + 0,3 × 90/80) = 8 × 1,1625 = 9,30 ct/kWh.
    let ap = invoice
        .positions
        .iter()
        .find(|p| p.has_tag("indexed_price"))
        .expect("the Arbeitspreis");
    assert_eq!(ap.unit_price_eur, dec!(0.093));
    assert_eq!(ap.net_eur, dec!(93));
    assert_eq!(ap.legal_basis.as_deref(), Some("§ 24 Abs. 4 AVBFernwärmeV"));

    let steps: Vec<&str> = invoice
        .positions
        .iter()
        .filter(|p| p.has_tag("preisgleitklausel"))
        .map(|p| p.description.as_str())
        .collect();
    assert_eq!(
        steps,
        [
            "Index Erdgas (Kostenelement, Brennstoffkosten; Gewicht 0,5): Wert 10/2025 125, Basiswert 100",
            "Index Wärmepreisindex (Marktelement; Gewicht 0,3): Wert 10/2025 90, Basiswert 80",
            "Arbeitspreis ab 01.01.2026: 8 ct/kWh × (0,2 + 0,5 × 125 / 100 + 0,3 × 90 / 80) = 9,3 ct/kWh, kaufmännisch gerundet auf 2 Nachkommastellen",
            // Gas 110 → 125 moves 0,6 ct of the 0,9 ct change since 01.07.2025.
            "Anteil des Brennstoffkostenfaktors an der Preisänderung: 66,67 % (0,6 von 0,9 ct/kWh)",
        ]
    );
}

#[test]
fn the_first_adjustment_states_its_change_against_the_base_price() {
    let p = clause(heat_clause())
        .district_heating_price(date!(2025 - 07 - 01), date!(2025 - 07 - 31))
        .unwrap();
    // Only gas moved: 100 → 110.
    assert_eq!(p.ct_per_kwh, dec!(8.4));
    assert_eq!(
        p.steps.last().unwrap(),
        "Anteil des Brennstoffkostenfaktors an der Preisänderung: 100 % (0,4 von 0,4 ct/kWh)"
    );
}

#[test]
fn the_base_price_holds_until_the_first_adjustment() {
    let p = clause(heat_clause())
        .district_heating_price(date!(2025 - 01 - 01), date!(2025 - 06 - 30))
        .unwrap();
    assert_eq!(
        (p.ct_per_kwh, p.valid_from),
        (dec!(8), date!(2025 - 01 - 01))
    );
}

#[test]
fn an_unchanged_price_states_no_fuel_share() {
    let mut v = heat_clause();
    v["indices"][0]["values"][1]["value"] = json!("110");
    v["indices"][1]["values"][1]["value"] = json!("80");
    let p = clause(v).district_heating_price(JAN.0, JAN.1).unwrap();
    assert!(
        p.steps
            .last()
            .unwrap()
            .contains("ändert sich mit dieser Anpassung nicht")
    );
}

/// The price is rounded once and kaufmännisch: a half goes up, never to even.
#[test]
fn the_price_is_rounded_kaufmaennisch_to_the_stated_decimals() {
    let price = |decimals: u32| {
        let mut v = heat_clause();
        v["price_decimals"] = json!(decimals);
        // 8 × (0,2 + 0,5 × 125,625/100 + 0,3 × 90/80) = 9,325 exactly.
        v["indices"][0]["values"][1]["value"] = json!("125.625");
        clause(v)
            .district_heating_price(JAN.0, JAN.1)
            .unwrap()
            .ct_per_kwh
    };
    assert_eq!(price(3), dec!(9.325));
    assert_eq!(price(2), dec!(9.33));
    assert_eq!(HalfAwayFromZero.round(price(3), 2), price(2));
}

/// The lag decides which month is read; one month off is another price.
#[test]
fn the_index_month_is_the_adjustment_month_minus_the_lag() {
    for (lag, year, month) in [(0, 2026, 1), (1, 2025, 12), (3, 2025, 10), (13, 2024, 12)] {
        let mut c = clause(heat_clause());
        c.index_lag_months = lag;
        for i in &mut c.indices {
            i.values.clear();
        }
        assert_eq!(
            c.price(JAN.0, JAN.1),
            Err(PriceClauseError::MissingIndexValue {
                index: "Erdgas".to_owned(),
                year,
                month
            }),
            "lag {lag}"
        );
    }
}

/// A missing index value refuses the invoice in every commodity, also where a
/// static price stands beside the clause: the contract does not name that price.
#[test]
fn a_missing_index_value_refuses_even_beside_a_static_price() {
    let mut v = heat_clause();
    v["indices"][1]["values"] = json!([{"year": 2025, "month": 4, "value": "80"}]);
    let electricity = Quantities {
        electricity: Some(MeterInput {
            arbeitsmenge_kwh: dec!(100),
            ..Default::default()
        }),
        ..Default::default()
    };
    let gas = Quantities {
        gas: Some(GasMeterInput {
            kwh_hs: Some(dec!(100)),
            ..Default::default()
        }),
        ..Default::default()
    };
    for (product, q) in [
        (
            json!({"category": "WAERME", "waerme_arbeitspreis_ct_per_kwh": "6", "waerme_indexed_price": v}),
            heat(),
        ),
        (
            json!({"category": "STROM", "arbeitspreis_ct_per_kwh": "30", "indexed_price": v}),
            electricity,
        ),
        (
            json!({"category": "GAS", "gas_arbeitspreis_ct_per_kwh_hs": "8", "gas_indexed_price": v}),
            gas,
        ),
    ] {
        let err = bill(product.clone(), q, JAN.0, JAN.1).expect_err("no index value, no price");
        assert_eq!(blocking_codes(&err), ["INDEXWERT_FEHLT"], "{product}");
        assert!(err.to_string().contains("2025-10"), "{err}");
    }
}

/// The share is one of the *change*, so the value behind the preceding price is
/// needed too.
#[test]
fn heat_needs_the_values_of_the_preceding_adjustment() {
    let mut v = heat_clause();
    v["indices"][0]["values"] = json!([{"year": 2025, "month": 10, "value": "125"}]);
    let c = clause(v);
    assert!(matches!(
        c.district_heating_price(JAN.0, JAN.1),
        Err(PriceClauseError::MissingIndexValue {
            year: 2025,
            month: 4,
            ..
        })
    ));
    assert!(
        c.price(JAN.0, JAN.1).is_ok(),
        "no share is stated outside heat"
    );
}

#[test]
fn an_adjustment_inside_the_period_is_refused_with_its_date() {
    let err = bill(
        json!({"category": "WAERME", "waerme_indexed_price": heat_clause()}),
        heat(),
        date!(2025 - 12 - 01),
        date!(2026 - 01 - 01),
    )
    .expect_err("two prices apply");
    assert_eq!(blocking_codes(&err), ["PREISANPASSUNG_IM_ZEITRAUM"]);
    assert!(err.to_string().contains("2026-01-01"), "{err}");
}

#[test]
fn a_period_before_the_base_date_has_no_price() {
    let err = clause(heat_clause()).price(date!(2024 - 12 - 01), date!(2024 - 12 - 31));
    assert_eq!(err.unwrap_err().code(), "PREISKLAUSEL_VOR_BASISDATUM");
}

/// § 24 Abs. 4 AVBFernwärmeV: each missing element refuses the clause, at the
/// check and on the bill.
#[test]
fn a_heat_clause_missing_an_element_is_refused() {
    let cases: [Case; 5] = [
        ("no market element", |c| {
            c.indices[1].element = Some(PriceElement::Cost);
        }),
        ("no cost element", |c| {
            c.indices[0].element = Some(PriceElement::Market);
            c.indices[0].fuel_cost = Some(false);
        }),
        ("states no element", |c| c.indices[1].element = None),
        ("does not state whether it covers the fuel cost", |c| {
            c.indices[1].fuel_cost = None;
        }),
        ("so its element is cost", |c| {
            c.indices[1].fuel_cost = Some(true);
        }),
    ];
    for (expected, break_it) in cases {
        let mut c = clause(heat_clause());
        break_it(&mut c);
        let err = c.validate_district_heating().expect_err(expected);
        assert!(err.to_string().contains(expected), "{err}");
        assert_eq!(c.validate(), Ok(()), "{expected}: a heat rule only");
        let err = bill(
            json!({"category": "WAERME", "waerme_indexed_price": c}),
            heat(),
            JAN.0,
            JAN.1,
        )
        .expect_err(expected);
        assert_eq!(blocking_codes(&err), ["PREISKLAUSEL_UNGUELTIG"]);
    }
}

#[test]
fn a_malformed_clause_is_refused_for_every_commodity() {
    let cases: [Case; 15] = [
        ("sum to 0.9, not 1", |c| c.fixed_share = dec!(0.1)),
        ("index 1 has no name", |c| c.indices[0].name = " ".into()),
        ("weight of 'Erdgas'", |c| {
            c.indices[0].weight = Decimal::ZERO
        }),
        ("base value of 'Erdgas'", |c| {
            c.indices[0].base_value = Decimal::ZERO;
        }),
        ("base_price_ct_per_kwh", |c| {
            c.base_price_ct_per_kwh = Decimal::ZERO;
        }),
        ("fixed_share must not", |c| c.fixed_share = dec!(-0.1)),
        ("price_decimals", |c| c.price_decimals = 7),
        ("at least one index", |c| c.indices.clear()),
        ("at least one adjustment", |c| c.adjustment_dates.clear()),
        ("02-29 does not exist", |c| {
            c.adjustment_dates[0].month = 2;
            c.adjustment_dates[0].day = 29;
        }),
        ("01-01 is listed twice", |c| {
            c.adjustment_dates[1] = c.adjustment_dates[0];
        }),
        ("index_lag_months", |c| c.index_lag_months = 25),
        ("'Erdgas' is listed twice", |c| {
            c.indices[1] = c.indices[0].clone();
        }),
        ("two values for 2025-04", |c| {
            c.indices[0].values[1].month = 4;
        }),
        ("value for month 13", |c| c.indices[0].values[0].month = 13),
    ];
    for (expected, break_it) in cases {
        let mut c = clause(heat_clause());
        break_it(&mut c);
        let err = c.price(JAN.0, JAN.1).expect_err(expected);
        assert!(err.to_string().contains(expected), "{expected}: {err}");
        assert_eq!(err.code(), "PREISKLAUSEL_UNGUELTIG");
    }
}

/// The clause is the agreed price: neither a static, a tiered, a Zweitarif nor
/// a prosumer's price path bills another one.
#[test]
fn the_clause_precedes_every_other_electricity_price() {
    let meter = MeterInput {
        arbeitsmenge_kwh: dec!(1000),
        arbeitsmenge_ht_kwh: Some(dec!(600)),
        arbeitsmenge_nt_kwh: Some(dec!(400)),
        ..Default::default()
    };
    let grid = Quantities {
        electricity: Some(meter.clone()),
        ..Default::default()
    };
    let prosumer = Quantities {
        electricity: Some(meter),
        prosumer: Some(ProsumerMeterInput {
            grid_consumption_kwh: dec!(1000),
            ..Default::default()
        }),
        ..Default::default()
    };
    let tiers = json!([{"bis_kwh": null, "preis_ct_per_kwh": "30"}]);
    for (extra, q) in [
        (json!({"arbeitspreis_ct_per_kwh": "30"}), grid.clone()),
        (json!({"block_tiers": tiers}), grid.clone()),
        (
            json!({"arbeitspreis_ht_ct_per_kwh": "30", "arbeitspreis_nt_ct_per_kwh": "20"}),
            grid,
        ),
        (json!({"arbeitspreis_ct_per_kwh": "30"}), prosumer),
    ] {
        let mut product = json!({"category": "STROM", "indexed_price": heat_clause()});
        for (k, v) in extra.as_object().unwrap() {
            product[k] = v.clone();
        }
        let invoice = bill(product, q, JAN.0, JAN.1).expect("a complete clause");
        let work: Vec<Decimal> = invoice
            .positions
            .iter()
            .filter(|p| p.has_tag("arbeitspreis"))
            .map(|p| p.net_eur)
            .collect();
        assert_eq!(work, [dec!(93)], "{extra}");
    }
}

/// A TTF-linked B2B gas price that is adjusted monthly reads the delivery
/// month's own value.
#[test]
fn a_monthly_gas_clause_reads_the_delivery_month() {
    let months: Vec<Value> = (1..=12).map(|m| json!({"month": m, "day": 1})).collect();
    let v = json!({
        "base_price_ct_per_kwh": "4", "base_date": "2024-12-31",
        "fixed_share": "0.2", "price_decimals": 3, "index_lag_months": 0,
        "adjustment_dates": months,
        "indices": [{"name": "TTF", "weight": "0.8", "base_value": "32",
                     "values": [{"year": 2025, "month": 1, "value": "35"}]}],
    });
    let invoice = bill(
        json!({"category": "GAS", "gas_indexed_price": v}),
        Quantities {
            gas: Some(GasMeterInput {
                kwh_hs: Some(dec!(1000)),
                ..Default::default()
            }),
            ..Default::default()
        },
        date!(2025 - 01 - 01),
        date!(2025 - 01 - 31),
    )
    .unwrap();
    let ap = invoice
        .positions
        .iter()
        .find(|p| p.has_tag("indexed_price"))
        .unwrap();
    // 4 × (0,2 + 0,8 × 35/32) = 4,3 ct/kWh.
    assert_eq!(ap.net_eur, dec!(43));
}

/// A caller splits electricity and gas at an adjustment; heat needs the
/// seasonal apportionment of § 24 Abs. 3 AVBFernwärmeV and is not split.
#[test]
fn a_product_names_the_adjustments_a_caller_may_split_at() {
    let (from, to) = (date!(2025 - 01 - 01), date!(2026 - 03 - 31));
    let splits = |v: Value| {
        serde_json::from_value::<Product>(v)
            .unwrap()
            .price_adjustments_inside(from, to)
    };
    let expected = [date!(2025 - 07 - 01), date!(2026 - 01 - 01)];
    let strom = json!({"indexed_price": heat_clause()});
    assert_eq!(
        splits(json!({"category": "STROM", "indexed_price": heat_clause()})),
        expected
    );
    assert_eq!(
        splits(json!({"category": "GAS", "gas_indexed_price": heat_clause()})),
        expected
    );
    assert_eq!(
        splits(json!({"category": "WAERMEPUMPE", "strom": strom})),
        expected
    );
    assert!(
        splits(json!({"category": "WAERME", "waerme_indexed_price": heat_clause()})).is_empty()
    );
}
