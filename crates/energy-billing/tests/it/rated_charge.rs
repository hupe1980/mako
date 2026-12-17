//! Rated charge handoff and settlement parity.

use energy_billing::{
    AbschlagDeduction, BillingContext, BillingPeriod, BillingPosition, EnergyShareMeterInput,
    GridInput, MeterInput, PositionCategory, Product, Quantities, RatedPeriod,
};
use rust_decimal::dec;
use serde_json::json;
use time::macros::date;

fn context() -> BillingContext {
    BillingContext {
        malo_id: "51238696012".into(),
        lf_mp_id: "9900357000004".into(),
        contract_id: Some("vertrag-7".into()),
        period: BillingPeriod::new(date!(2026 - 07 - 01), date!(2026 - 07 - 31)).unwrap(),
        ..Default::default()
    }
}

fn sharing(
    ctx: BillingContext,
    tenant: &str,
    amount: rust_decimal::Decimal,
) -> (RatedPeriod, energy_billing::Invoice) {
    let product: Product = serde_json::from_value(json!({"category":"SHARING","strom":{"product_code":"COMMUNITY","arbeitspreis_ct_per_kwh":"30"},"sharing_credit_ct_per_kwh":"12"})).unwrap();
    let q = Quantities {
        electricity: Some(MeterInput {
            arbeitsmenge_kwh: dec!(500),
            ..Default::default()
        }),
        energy_share: Some(EnergyShareMeterInput {
            allocated_kwh: amount,
            gemeinschaft_id: Some("EG-1".into()),
            ..Default::default()
        }),
        ..Default::default()
    };
    let grid = GridInput::default();
    let invoice = product
        .build_engine(&grid, &ctx.regulatory_rates)
        .bill(ctx.clone(), &q)
        .unwrap();
    (product.rate(tenant, ctx, &grid, &q).unwrap(), invoice)
}

fn credit(rated: &RatedPeriod) -> &energy_billing::RatedCharge {
    rated
        .charges()
        .find(|c| c.position.category == PositionCategory::EnergyShare)
        .unwrap()
}

#[test]
fn exact_sharing_credit_settles_to_the_same_invoice() {
    let (rated, baseline) = sharing(context(), "stadtwerk", dec!(123.456789));
    assert_eq!(credit(&rated).position.net_eur, dec!(-14.81481468));
    let invoice = rated.into_invoice().unwrap();
    assert_eq!(
        serde_json::to_value(&invoice).unwrap(),
        serde_json::to_value(&baseline).unwrap()
    );
    assert_eq!(
        invoice
            .positions
            .iter()
            .find(|p| p.category == PositionCategory::EnergyShare)
            .unwrap()
            .net_eur,
        dec!(-14.81)
    );
}

#[test]
fn invoice_and_tag_totals_refuse_a_lost_cent_or_an_overflow() {
    use energy_billing::Invoice;
    use rust_decimal::Decimal;
    let line = |amount| {
        BillingPosition::debit(
            "Energy",
            amount,
            "kWh",
            Decimal::ONE,
            PositionCategory::Commodity,
        )
        .unwrap()
        .with_tag("energy")
    };
    for extra in [dec!(0.01), Decimal::ONE] {
        let lines = vec![line(Decimal::MAX), line(extra)];
        assert!(BillingPosition::net_total(&lines).is_err());
        assert!(BillingPosition::total_by_tag(&lines, "energy").is_err());
        assert_eq!(
            BillingPosition::total_by_tag(&lines, "other").unwrap(),
            Decimal::ZERO
        );
        let error = Invoice::from_positions(context(), lines, vec![]).unwrap_err();
        assert_eq!(error.code(), "INVOICE_TOTAL_UNREPRESENTABLE");
    }
    let cents = vec![line(dec!(0.005)), line(dec!(0.005))];
    assert_eq!(BillingPosition::net_total(&cents).unwrap(), dec!(0.01));
    assert_eq!(
        Invoice::from_positions(context(), cents, vec![])
            .unwrap()
            .netto_eur,
        dec!(0.02)
    );
}

#[test]
fn traces_require_an_exact_product_before_display_rounding() {
    use energy_billing::PositionTrace;
    use rust_decimal::Decimal;
    let tiny = Decimal::new(1, 28);
    for (quantity, price) in [(tiny, dec!(0.5)), (Decimal::MAX, dec!(2))] {
        assert!(PositionTrace::commodity(quantity, "kWh", price, "contract").is_err());
        assert!(PositionTrace::tax(price, quantity, "contract").is_err());
    }
    assert_eq!(
        PositionTrace::commodity(tiny + tiny, "kWh", dec!(0.5), "contract")
            .unwrap()
            .gross_eur,
        tiny
    );
}

#[test]
fn priced_positions_refuse_overflow_and_precision_loss_before_invoice_rounding() {
    use rust_decimal::Decimal;
    let tiny = Decimal::new(1, 28);
    for (quantity, price) in [(tiny, dec!(0.5)), (Decimal::MAX, dec!(2))] {
        for result in [
            BillingPosition::debit(
                "Energy",
                quantity,
                "kWh",
                price,
                PositionCategory::Commodity,
            ),
            BillingPosition::credit("Energy", quantity, "kWh", price, PositionCategory::Credit),
        ] {
            assert_eq!(result.unwrap_err().code(), "RATED_PRODUCT_UNREPRESENTABLE");
        }
    }
    let exact = BillingPosition::credit(
        "Energy",
        tiny + tiny,
        "kWh",
        dec!(0.50),
        PositionCategory::Credit,
    )
    .unwrap();
    assert_eq!(exact.net_eur, -tiny);
}

#[test]
fn a_revised_reading_settles_at_its_booked_rate_after_the_current_rate_changes() {
    let mut ctx = context();
    ctx.regulatory_rates.mwst_rate = dec!(0.07);
    let make = || {
        RatedPeriod::from_priced_positions(
            "tenant",
            "product",
            ctx.clone(),
            vec![(
                "source".into(),
                BillingPosition::debit(
                    "Supply",
                    dec!(100),
                    "kWh",
                    dec!(1),
                    PositionCategory::Commodity,
                )
                .unwrap(),
            )],
        )
        .unwrap()
    };
    let fresh = make();
    let charge = fresh.charges().next().unwrap();
    assert_eq!(charge.tax_rate, dec!(0.07));
    let booked = [(charge.reference.clone(), dec!(0.19))]
        .into_iter()
        .collect();
    let revised = make().with_booked_tax_rates(&booked).unwrap();
    let frozen = revised.charges().next().unwrap();
    assert_eq!(frozen.reference, charge.reference);
    assert_ne!(frozen.evidence_digest, charge.evidence_digest);
    assert_eq!(frozen.tax_rate, dec!(0.19));
    assert_eq!(revised.into_invoice().unwrap().brutto_eur, dec!(119));
    assert_eq!(fresh.into_invoice().unwrap().brutto_eur, dec!(107));
}

#[test]
fn replay_is_independent_of_document_number_and_scoped_to_the_source() {
    let baseline = sharing(context(), "tenant-a", dec!(4)).0;
    let first = credit(&baseline);
    let mut ctx = context();
    ctx.rechnungsnummer = "FINAL-2".into();
    let replay = sharing(ctx.clone(), "tenant-a", dec!(4)).0;
    assert_eq!(first.reference, credit(&replay).reference);
    assert_eq!(first.evidence_digest, credit(&replay).evidence_digest);
    let changed = sharing(ctx.clone(), "tenant-a", dec!(5)).0;
    assert_eq!(first.reference, credit(&changed).reference);
    assert_ne!(first.evidence_digest, credit(&changed).evidence_digest);
    assert_ne!(
        first.reference,
        credit(&sharing(ctx.clone(), "tenant-b", dec!(4)).0).reference
    );
    ctx.contract_id = Some("different-contract".into());
    assert_ne!(
        first.reference,
        credit(&sharing(ctx, "tenant-a", dec!(4)).0).reference
    );
}

#[test]
fn settlement_applies_the_gross_minimum_and_one_advance() {
    let mut ctx = context();
    ctx.minimum_invoice_eur_brutto = Some(dec!(500));
    ctx.minimum_invoice_mwst_rate = Some(dec!(0.07));
    ctx.abschlage.push(AbschlagDeduction {
        datum: date!(2026 - 07 - 01),
        betrag_eur: dec!(20),
        ust_satz: dec!(0.19),
        beschreibung: None,
    });
    let (rated, baseline) = sharing(ctx, "stadtwerk", dec!(123.456789));
    let invoice = rated.into_invoice().unwrap();
    assert_eq!(
        serde_json::to_value(&invoice).unwrap(),
        serde_json::to_value(&baseline).unwrap()
    );
    assert_eq!(invoice.brutto_eur, dec!(500));
    assert_eq!(invoice.zahlbetrag_eur, dec!(480));
}

#[test]
fn priced_dispatch_references_do_not_depend_on_batch_order() {
    let line =
        BillingPosition::debit("Flex", dec!(2), "kWh", dec!(0.15), PositionCategory::Fee).unwrap();
    let rated = |sources: &[&str]| {
        RatedPeriod::from_priced_positions(
            "stadtwerk",
            "VPP-1",
            context(),
            sources
                .iter()
                .map(|s| (s.to_string(), line.clone()))
                .collect(),
        )
    };
    let charge = |r: RatedPeriod| {
        r.charges()
            .map(|c| (c.reference.clone(), c.evidence_digest.clone()))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        charge(rated(&["dispatch-b"]).unwrap())[0],
        charge(rated(&["dispatch-a", "dispatch-b"]).unwrap())[1]
    );
    assert!(rated(&["duplicate", "duplicate"]).is_err());
    assert!(rated(&[" "]).is_err());
    for category in [PositionCategory::Abschlag, PositionCategory::Tax] {
        let p = BillingPosition {
            category,
            ..line.clone()
        };
        assert!(
            RatedPeriod::from_priced_positions(
                "stadtwerk",
                "VPP-1",
                context(),
                vec![("dispatch-a".into(), p)]
            )
            .is_err()
        );
    }
}

#[test]
fn zero_rated_reverse_charge_and_public_fees_keep_their_classification() {
    let base = BillingPosition::debit(
        "Supply",
        dec!(1),
        "kWh",
        dec!(1.005),
        PositionCategory::Commodity,
    )
    .unwrap();
    for (p, code) in [
        (base.clone().with_tax_rate(dec!(0)), "Z"),
        (base.clone().with_reverse_charge(), "AE"),
        (base.clone().with_out_of_scope(), "O"),
    ] {
        let rated = RatedPeriod::from_priced_positions(
            "stadtwerk",
            "supply",
            context(),
            vec![("source".into(), p)],
        )
        .unwrap();
        assert_eq!(rated.charges().next().unwrap().tax_category.code(), code);
        let invoice = rated.into_invoice().unwrap();
        assert_eq!(invoice.brutto_eur, dec!(1.01));
        assert_eq!(
            invoice.tax_subtotals(dec!(0.19)).unwrap()[0]
                .category
                .code(),
            code
        );
    }
    let ctx = BillingContext {
        reverse_charge: true,
        ..context()
    };
    let rated = RatedPeriod::from_priced_positions(
        "stadtwerk",
        "supply",
        ctx,
        vec![
            ("sale".into(), base.clone()),
            ("fee".into(), base.clone().with_out_of_scope()),
        ],
    )
    .unwrap();
    let codes: Vec<_> = rated.charges().map(|c| c.tax_category.code()).collect();
    assert_eq!(codes, ["AE", "O"]);
    for invalid in [
        base.clone().with_tax_rate(dec!(-0.1)),
        base.clone().with_out_of_scope().with_tax_rate(dec!(0.19)),
        base.clone().with_reverse_charge().with_tax_rate(dec!(0.19)),
        base.clone().with_reverse_charge().with_out_of_scope(),
        base.with_tag("kleinunternehmer-19-ustg")
            .with_reverse_charge(),
    ] {
        assert!(
            RatedPeriod::from_priced_positions(
                "stadtwerk",
                "supply",
                context(),
                vec![("source".into(), invalid)],
            )
            .is_err()
        );
    }
}

#[test]
fn custom_tax_providers_receive_original_quantities_on_both_tax_passes() {
    use energy_billing::{BillingEngine, BillingProvider, EngineError, MwStProvider};
    use std::sync::{Arc, Mutex};

    struct Tax(Arc<Mutex<Vec<bool>>>);
    impl BillingProvider for Tax {
        fn is_tax_pass(&self) -> bool {
            true
        }
        fn charged_tax_rate(&self) -> Option<rust_decimal::Decimal> {
            Some(dec!(0.19))
        }
        fn bill(
            &self,
            ctx: &BillingContext,
            quantities: &Quantities,
            prior: &[BillingPosition],
        ) -> Result<Vec<BillingPosition>, EngineError> {
            assert_eq!(
                quantities.electricity.as_ref().unwrap().arbeitsmenge_kwh,
                dec!(42)
            );
            self.0
                .lock()
                .unwrap()
                .push(prior.iter().any(|p| p.has_tag("mindestbetrag")));
            MwStProvider::new(dec!(0.19)).bill(ctx, quantities, prior)
        }
    }
    let calls = Arc::new(Mutex::new(Vec::new()));
    let engine = BillingEngine::new().add(Tax(calls.clone()));
    let ctx = BillingContext {
        minimum_invoice_eur_brutto: Some(dec!(119)),
        ..context()
    };
    let q = Quantities {
        electricity: Some(MeterInput {
            arbeitsmenge_kwh: dec!(42),
            ..Default::default()
        }),
        ..Default::default()
    };
    let invoice = engine.bill(ctx, &q).unwrap();
    assert_eq!(invoice.brutto_eur, dec!(119));
    assert_eq!(*calls.lock().unwrap(), [false, true]);
}
