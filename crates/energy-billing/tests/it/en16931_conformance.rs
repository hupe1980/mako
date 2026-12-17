//! `Invoice::to_en16931` produces a semantic model that passes the real EN 16931
//! business rules — including per-line VAT (BT-151/152) that reconciles with the
//! BG-23 breakdown on a **mixed-rate** invoice (the defect the hand-rolled
//! renderer had).

#![cfg(feature = "en16931")]

use en16931::identifier::Identifier;
use en16931::invoice::{Code, Party, PostalAddress};
use en16931::validation::validate;
use energy_billing::{
    BillingContext, BillingEngine, BillingPeriod, ElectricityProvider, GridInput, HeatProvider,
    InvoiceType, MeterInput, MwStProvider, Product, Quantities, RegulatoryRates, WaermeMeterInput,
};
use rust_decimal::dec;
use time::macros::date;

fn party(name: &str, eas: &str) -> Party {
    Party {
        name: Some(name.to_owned()),
        vat_identifier: Some("DE123456789".to_owned()),
        electronic_address: Some(Identifier::schemed(eas, "0204")),
        address: PostalAddress {
            line1: Some("Musterstraße 1".to_owned()),
            city: Some("Berlin".to_owned()),
            post_code: Some("10115".to_owned()),
            country: Some(Code::from("DE")),
            ..Default::default()
        },
        ..Default::default()
    }
}

/// A single engine billing electricity (19 %) and Fernwärme (7 % via override)
/// maps to an EN 16931 invoice that is valid, with a distinct BT-152 per line and
/// a two-entry BG-23 breakdown that reconciles.
#[test]
fn mixed_rate_invoice_maps_to_conformant_en16931() {
    let elec: Product =
        serde_json::from_str(r#"{"category":"STROM","arbeitspreis_ct_per_kwh":"30.0"}"#).unwrap();
    let heat: Product = serde_json::from_str(
        r#"{"category":"WAERME","waerme_arbeitspreis_ct_per_kwh":"10.0","mwst_rate_override":"0.07"}"#,
    )
    .unwrap();

    let quantities = Quantities {
        electricity: Some(MeterInput {
            arbeitsmenge_kwh: dec!(100),
            ..Default::default()
        }),
        heat: Some(WaermeMeterInput {
            kwh_waerme: dec!(200),
            months: Some(dec!(1)),
            ..Default::default()
        }),
        ..Default::default()
    };

    let ctx = BillingContext {
        malo_id: "51238696781".to_owned(),
        lf_mp_id: "9900000000001".to_owned(),
        rechnungsnummer: "R-EN16931-001".to_owned(),
        period: BillingPeriod::new(date!(2026 - 01 - 01), date!(2026 - 01 - 31)).unwrap(),
        invoice_type: InvoiceType::Initial,
        regulatory_rates: RegulatoryRates::default(),
        ..Default::default()
    };

    let invoice = BillingEngine::new()
        .add(ElectricityProvider::from_product(
            &elec,
            GridInput::default(),
        ))
        .add(HeatProvider::from_product(&heat))
        .add(MwStProvider::new(dec!(0.19)))
        .bill(ctx, &quantities)
        .unwrap();

    let en = invoice
        .to_en16931(
            &en16931::profiles::XRECHNUNG,
            party("Stadtwerke Musterstadt GmbH", "9900000000001"),
            party("Kunde", "51238696781"),
        )
        .expect("a single-category invoice renders");

    // The real EN 16931 rule engine — arithmetic (BR-CO-*), VAT categories
    // (BR-S-*, BR-Z-*) and totals must all hold.
    let report = validate(&en);
    assert!(
        report.is_valid(),
        "en16931 findings: {:?}",
        report.fatal().map(|f| &f.rule).collect::<Vec<_>>()
    );

    // Per-line VAT: at least one 19 % line and one 7 % line (the fix — a single
    // blended rate is exactly what this proves is gone).
    let rates: Vec<_> = en
        .lines
        .iter()
        .filter_map(|l| l.vat.rate.map(|r| r.as_fraction()))
        .collect();
    assert!(rates.contains(&dec!(0.19)), "a 19 % line: {rates:?}");
    assert!(rates.contains(&dec!(0.07)), "a 7 % line: {rates:?}");

    // BG-23: two buckets (19 % and 7 %), taxable amounts summing to the line total.
    assert_eq!(en.vat_breakdown.len(), 2, "one BG-23 entry per rate");
}

/// §13b UStG reverse charge: every line is `AE`, the BG-23 breakdown is a single
/// `AE` entry with zero tax, and it carries the § 14a Abs. 5 UStG statement
/// (BR-AE-10). Deriving the category from the rate alone made these lines `Z` —
/// a zero-rated supply, which says the opposite about who owes the VAT.
#[test]
fn reverse_charge_invoice_maps_to_ae_lines_and_breakdown() {
    use energy_billing::en16931_map::{SECT13B_EXEMPTION_REASON, VATEX_REVERSE_CHARGE};

    let elec: Product = serde_json::from_str(
        r#"{"category":"STROM","grundpreis_ct_per_day":"30.0","arbeitspreis_ct_per_kwh":"30.0"}"#,
    )
    .unwrap();
    let quantities = Quantities {
        electricity: Some(MeterInput {
            arbeitsmenge_kwh: dec!(100000),
            ..Default::default()
        }),
        ..Default::default()
    };
    let ctx = BillingContext {
        malo_id: "51238696781".to_owned(),
        lf_mp_id: "9900000000001".to_owned(),
        rechnungsnummer: "R-EN16931-13B".to_owned(),
        period: BillingPeriod::new(date!(2026 - 01 - 01), date!(2026 - 01 - 31)).unwrap(),
        invoice_type: InvoiceType::Initial,
        regulatory_rates: RegulatoryRates::default(),
        // §13b Abs. 2 Nr. 5 lit. b UStG — the customer is a Stromwiederverkäufer.
        reverse_charge: true,
        ..Default::default()
    };

    let invoice = BillingEngine::new()
        .add(ElectricityProvider::from_product(
            &elec,
            GridInput::default(),
        ))
        .add(MwStProvider::new(dec!(0.19)))
        .bill(ctx, &quantities)
        .unwrap();
    assert_eq!(invoice.mwst_eur, dec!(0), "the supplier invoices net");

    let en = invoice
        .to_en16931(
            &en16931::profiles::XRECHNUNG,
            party("Stadtwerke Musterstadt GmbH", "9900000000001"),
            party("Reseller GmbH", "51238696781"),
        )
        .expect("a single-category invoice renders");

    let report = validate(&en);
    assert!(
        report.is_valid(),
        "en16931 findings: {:?}",
        report.fatal().map(|f| &f.rule).collect::<Vec<_>>()
    );

    assert!(!en.lines.is_empty());
    for line in &en.lines {
        assert_eq!(
            line.vat.category.as_str(),
            "AE",
            "every line is AE, never Z"
        );
    }
    assert_eq!(en.vat_breakdown.len(), 1);
    let ae = &en.vat_breakdown[0];
    assert_eq!(ae.category.as_str(), "AE");
    assert_eq!(ae.tax_amount.into_decimal(), dec!(0));
    assert_eq!(
        ae.exemption_reason.as_deref(),
        Some(SECT13B_EXEMPTION_REASON)
    );
    assert_eq!(
        ae.exemption_reason_code.as_ref().map(Code::as_str),
        Some(VATEX_REVERSE_CHARGE)
    );
}

/// EN 16931 BR-O-11 … BR-O-14 require a separate document for category O.
#[test]
fn a_public_law_fee_cannot_share_a_document_with_a_taxable_supply() {
    use energy_billing::*;
    use rust_decimal::dec;
    use time::macros::date;

    let tariff: Product = serde_json::from_str(
        r#"{"category":"WASSER","wasser_grundpreis_eur_per_month":"8.0",
             "wasser_mengenpreis_eur_per_m3":"2.10","schmutzwasser_eur_per_m3":"2.60",
             "abwasser_regime":"PUBLIC_LAW_FEE"}"#,
    )
    .unwrap();
    let rates = RegulatoryRates::default();
    let ctx = BillingContext {
        malo_id: "51238696781".to_owned(),
        lf_mp_id: "9900000000001".to_owned(),
        rechnungsnummer: "W-2026-001".to_owned(),
        period: BillingPeriod::new(date!(2026 - 01 - 01), date!(2026 - 01 - 31)).unwrap(),
        invoice_type: InvoiceType::Initial,
        regulatory_rates: rates.clone(),
        ..Default::default()
    };
    let invoice = tariff
        .build_engine(&GridInput::default(), &rates)
        .bill(
            ctx,
            &Quantities {
                wasser: Some(WasserMeterInput {
                    frischwasser_m3: dec!(120),
                    months: Some(dec!(1)),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .expect("a combined paper statement is lawful and still bills");

    // The engine warns; the paper document is fine.
    assert!(
        invoice
            .warnings
            .iter()
            .any(|w| w.code == "GEBUEHR_UND_ENTGELT_AUF_EINEM_BELEG")
    );

    // The Gebühr is `O`, the Trinkwasser is `S` at the reduced rate.
    let subs = invoice.tax_subtotals(rates.mwst_rate).unwrap();
    assert!(
        subs.iter().any(|s| s.category == VatCategory::OutOfScope),
        "the public-law fee must be O, not Z: {subs:?}"
    );
    assert!(subs.iter().any(|s| s.rate_percent == dec!(7)));

    // …and the e-invoice is refused, with the reason.
    let err = invoice
        .to_en16931(
            &en16931::profiles::XRECHNUNG,
            party("Stadtwerke Musterstadt GmbH", "9900000000001"),
            party("Kunde", "51238696781"),
        )
        .expect_err("BR-O-11 ff. forbids mixing O with any other category");
    assert!(format!("{err:?}").contains("EN16931_KATEGORIE_O_NICHT_KOMBINIERBAR"));
}

#[test]
fn a_commercial_out_of_scope_fee_has_no_line_rate_or_party_vat_ids() {
    let fee = energy_billing::BillingPosition::debit(
        "Mahngebühr",
        dec!(1),
        "Stück",
        dec!(2.50),
        energy_billing::PositionCategory::Fee,
    )
    .unwrap()
    .with_out_of_scope();
    let mut invoice = energy_billing::Invoice::from_positions(
        BillingContext {
            rechnungsnummer: "RE-77".into(),
            lf_mp_id: "9900357000004".into(),
            period: BillingPeriod::new(date!(2026 - 07 - 01), date!(2026 - 07 - 31)).unwrap(),
            ..Default::default()
        },
        vec![fee],
        vec![],
    )
    .unwrap();
    let model = invoice
        .to_en16931(
            &en16931::profiles::EN16931,
            party("Stadtwerk", "9900357000004"),
            party("Kunde", "51238696012"),
        )
        .unwrap();
    assert!(model.seller.vat_identifier.is_none() && model.buyer.vat_identifier.is_none());
    assert_eq!(
        model.seller.identifiers[0].content(),
        invoice.context.lf_mp_id
    );
    assert_eq!(model.lines[0].vat.category.as_str(), "O");
    assert!(model.lines[0].vat.rate.is_none());
    assert_eq!(
        model.vat_breakdown[0]
            .exemption_reason_code
            .as_ref()
            .map(Code::as_str),
        Some("VATEX-EU-O")
    );
    let report = validate(&model);
    assert!(report.is_valid(), "{report:?}");

    invoice.context.settlement_form = energy_billing::SettlementForm::Restrechnung;
    invoice.context.abschlage = vec![energy_billing::AbschlagDeduction {
        datum: date!(2026 - 07 - 01),
        betrag_eur: dec!(1.19),
        ust_satz: dec!(0.19),
        beschreibung: None,
    }];
    let error = invoice
        .to_en16931(
            &en16931::profiles::EN16931,
            party("Stadtwerk", "9900357000004"),
            party("Kunde", "51238696012"),
        )
        .unwrap_err();
    assert!(
        matches!(error, energy_billing::EngineError::ValidationBlocked { warnings }
        if warnings.iter().any(|w| w.code == "EN16931_KATEGORIE_O_NICHT_KOMBINIERBAR"))
    );
}

/// The privatised form is an ordinary taxable supply, so it renders.
#[test]
fn a_private_law_wastewater_charge_renders_normally() {
    use energy_billing::*;
    use rust_decimal::dec;
    use time::macros::date;

    let tariff: Product = serde_json::from_str(
        r#"{"category":"WASSER","wasser_mengenpreis_eur_per_m3":"2.10",
             "schmutzwasser_eur_per_m3":"2.60","abwasser_regime":"PRIVATE_LAW_CHARGE"}"#,
    )
    .unwrap();
    let rates = RegulatoryRates::default();
    let ctx = BillingContext {
        malo_id: "51238696781".to_owned(),
        lf_mp_id: "9900000000001".to_owned(),
        rechnungsnummer: "W-2026-002".to_owned(),
        period: BillingPeriod::new(date!(2026 - 01 - 01), date!(2026 - 01 - 31)).unwrap(),
        invoice_type: InvoiceType::Initial,
        regulatory_rates: rates.clone(),
        ..Default::default()
    };
    let invoice = tariff
        .build_engine(&GridInput::default(), &rates)
        .bill(
            ctx,
            &Quantities {
                wasser: Some(WasserMeterInput {
                    frischwasser_m3: dec!(120),
                    months: Some(dec!(1)),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .unwrap();
    let en = invoice
        .to_en16931(
            &en16931::profiles::XRECHNUNG,
            party("Stadtwerke Musterstadt GmbH", "9900000000001"),
            party("Kunde", "51238696781"),
        )
        .expect("7 % and 19 % coexist happily");
    let report = validate(&en);
    assert!(report.is_valid(), "en16931 findings: {:?}", report);
}

/// `BillingContext::settlement_form` selects how a settling invoice presents
/// the advances. It selected nothing: the field was declared, documented and
/// read by no code path, so every e-invoice went out as an Endrechnung with a
/// flat BT-113 — including the ones the BMF recommends the other form for
/// (Schreiben v. 15.10.2024, Rn. 48), and the ones whose advances were invoiced
/// at a different rate from the settlement.
#[test]
fn both_settlement_forms_render_and_agree_on_what_is_due() {
    use energy_billing::*;
    use rust_decimal::dec;
    use time::macros::date;

    let tariff: Product = serde_json::from_str(
        r#"{"category":"STROM","arbeitspreis_ct_per_kwh":"30.0","grundpreis_ct_per_day":"30.0"}"#,
    )
    .unwrap();
    let rates = RegulatoryRates::default();
    let abschlaege = vec![
        AbschlagDeduction {
            datum: date!(2026 - 03 - 01),
            betrag_eur: dec!(119.00),
            ust_satz: dec!(0.19),
            beschreibung: Some("Abschlag März".to_owned()),
        },
        AbschlagDeduction {
            datum: date!(2026 - 06 - 01),
            betrag_eur: dec!(238.00),
            ust_satz: dec!(0.19),
            beschreibung: Some("Abschlag Juni".to_owned()),
        },
    ];
    let ctx = |form| BillingContext {
        malo_id: "51238696781".to_owned(),
        lf_mp_id: "9900000000001".to_owned(),
        rechnungsnummer: "JAHR-2026-001".to_owned(),
        period: BillingPeriod::new(date!(2026 - 01 - 01), date!(2026 - 12 - 31)).unwrap(),
        invoice_type: InvoiceType::Final,
        settlement_form: form,
        regulatory_rates: rates.clone(),
        abschlage: abschlaege.clone(),
        ..Default::default()
    };
    let q = Quantities {
        electricity: Some(MeterInput {
            arbeitsmenge_kwh: dec!(3500),
            ..Default::default()
        }),
        ..Default::default()
    };
    let bill = |form| {
        tariff
            .build_engine(&GridInput::default(), &rates)
            .bill(ctx(form), &q)
            .unwrap()
    };
    let end = bill(SettlementForm::Endrechnung);
    let rest = bill(SettlementForm::Restrechnung);

    // The engine's own totals are the same either way — the form changes the
    // document, not the money.
    assert_eq!(end.zahlbetrag_eur, rest.zahlbetrag_eur);
    assert_eq!(end.abschlag_total_eur, dec!(357.00));

    let render = |inv: &Invoice| {
        inv.to_en16931(
            &en16931::profiles::XRECHNUNG,
            party("Stadtwerke Musterstadt GmbH", "9900000000001"),
            party("Kunde", "51238696781"),
        )
        .expect("renders")
    };
    let en_end = render(&end);
    let en_rest = render(&rest);

    // Both are valid EN 16931 documents.
    for (name, en) in [("Endrechnung", &en_end), ("Restrechnung", &en_rest)] {
        let report = validate(en);
        assert!(report.is_valid(), "{name}: {report:?}");
    }

    // Endrechnung: the full supply is taxed, the advances are the paid amount.
    assert!(en_end.totals.paid.is_some());
    assert!(en_end.allowances.is_empty());

    // Restrechnung: the advances ride as document-level allowances carrying
    // their own VAT rate, nothing is stated as paid, and the taxable base is
    // the residual — 357,00 gross of advance is 300,00 net off the base.
    assert!(en_rest.totals.paid.is_none());
    assert_eq!(
        en_rest.allowances.len(),
        1,
        "one group per (category, rate)"
    );
    assert_eq!(
        en_rest.allowances[0].amount.into_decimal(),
        dec!(300.00),
        "the allowance is the advances' net, not their gross"
    );

    // …and both documents ask the customer for the same money.
    assert_eq!(
        en_end.totals.due.into_decimal(),
        en_rest.totals.due.into_decimal(),
    );
}

/// The statutory statements survive into the electronic invoice.
///
/// An `Info` position charges nothing, so it is not a BG-25 line — but the law
/// requires the disclosure *auf der Rechnung*, and for a B2G or B2B recipient
/// the XRechnung **is** the invoice. Each becomes its own BT-22 note.
///
/// A Gas supply is the case that carries the most of them: the CO2KostAufG § 3
/// Abs. 1 figures beside the levy line it prices.
#[test]
fn the_statutory_disclosures_reach_bt22_notes() {
    use energy_billing::GasMeterInput;

    let gas: Product = serde_json::from_str(
        r#"{"category":"GAS","gas_grundpreis_ct_per_day":"0",
             "gas_arbeitspreis_ct_per_kwh_hs":"7.5"}"#,
    )
    .unwrap();

    let ctx = BillingContext {
        malo_id: "51238696781".to_owned(),
        lf_mp_id: "9900000000001".to_owned(),
        rechnungsnummer: "R-EN16931-CO2".to_owned(),
        period: BillingPeriod::new(date!(2026 - 01 - 01), date!(2026 - 01 - 31)).unwrap(),
        invoice_type: InvoiceType::Initial,
        regulatory_rates: RegulatoryRates {
            behg_gas_ct_per_kwh: Ok(
                energy_billing::behg_ct_per_kwh_from_price(dec!(60), 2026).unwrap()
            ),
            ..RegulatoryRates::default()
        },
        ..Default::default()
    };
    let quantities = Quantities {
        gas: Some(GasMeterInput {
            kwh_hs: Some(dec!(1000)),
            ..Default::default()
        }),
        ..Default::default()
    };

    let invoice = gas
        .build_engine(&GridInput::default(), &ctx.regulatory_rates)
        .bill(ctx, &quantities)
        .expect("a gas invoice");

    // The disclosures are on the mako invoice…
    assert!(
        invoice.positions.iter().any(|p| p.has_tag("co2kostaufg")),
        "the § 3 statement must be billed"
    );

    let en = invoice
        .to_en16931(
            &en16931::profiles::XRECHNUNG,
            party("Stadtwerke Musterstadt GmbH", "9900000000001"),
            party("Kunde", "51238696781"),
        )
        .expect("a gas invoice renders");

    // …and they must survive into the semantic model.
    let notes: Vec<&str> = en.notes.iter().filter_map(|n| n.note.as_deref()).collect();
    for nr in [1, 3, 4, 5] {
        let basis = format!("CO2KostAufG \u{a7} 3 Abs. 1 Nr. {nr}");
        assert!(
            notes.iter().any(|n| n.contains(&basis)),
            "BT-22 must carry {basis}; notes: {notes:?}"
        );
    }

    // Adding notes must not disturb the arithmetic the rule engine checks.
    let report = validate(&en);
    assert!(
        report.is_valid(),
        "en16931 findings: {:?}",
        report.fatal().map(|f| &f.rule).collect::<Vec<_>>()
    );
}

/// A document type 381 states its amounts **positive** — the document kind
/// carries the sign, so `InvoiceType::CreditNote` over category-`Credit`
/// positions renders the same way a Stornorechnung does.
#[test]
fn a_credit_note_states_positive_line_amounts() {
    use energy_billing::EegMeterInput;

    let tariff: Product =
        serde_json::from_str(r#"{"category":"EEG","eeg_verguetungssatz_ct_per_kwh":"8.20"}"#)
            .unwrap();
    let rates = RegulatoryRates::default();
    let ctx = BillingContext {
        malo_id: "51238696781".to_owned(),
        lf_mp_id: "9900000000001".to_owned(),
        rechnungsnummer: "GS-EN-001".to_owned(),
        period: BillingPeriod::new(date!(2026 - 01 - 01), date!(2026 - 01 - 31)).unwrap(),
        invoice_type: InvoiceType::CreditNote,
        regulatory_rates: rates.clone(),
        ..Default::default()
    };
    let quantities = Quantities {
        eeg: Some(EegMeterInput {
            einspeisung_kwh: dec!(280),
            ..Default::default()
        }),
        ..Default::default()
    };
    let invoice = tariff
        .build_engine(&GridInput::default(), &rates)
        .bill(ctx, &quantities)
        .unwrap();

    let en = invoice
        .to_en16931(
            &en16931::profiles::XRECHNUNG,
            party("Stadtwerke Musterstadt GmbH", "9900000000001"),
            party("Anlagenbetreiber", "51238696781"),
        )
        .expect("a Gutschrift renders");

    assert_eq!(
        en.type_code.as_ref().map(Code::as_str),
        Some("381"),
        "a Gutschrift is a credit note"
    );
    assert!(!en.lines.is_empty(), "the credit note has lines to check");
    for line in &en.lines {
        assert!(
            line.net_amount.into_decimal() >= dec!(0),
            "BT-131 is stated positive beside the .abs()-ed BT-146 unit price: {:?}",
            line.net_amount
        );
    }
    // A credit note is 381 **or** negative, never both: the type carries the
    // direction, so BT-115 is stated positive too. Both at once reverses the
    // document twice, and PEPPOL rejects it (DK-R-016: no negative
    // PayableAmount).
    assert!(
        en.totals.due.into_decimal() >= dec!(0),
        "BT-115 on a 381 is stated positive: {:?}",
        en.totals.due
    );
    let report = validate(&en);
    assert!(
        report.is_valid(),
        "en16931 findings: {:?}",
        report.fatal().map(|f| &f.rule).collect::<Vec<_>>()
    );
}

/// BG-22 and BG-23 are **derived**, never left at whatever the builder held: the
/// reconciliation that derives them is the thing that makes BR-CO-10..16 hold,
/// so its failure has to reach the caller rather than ship a document stating
/// amounts nothing computed.
#[test]
fn the_mapped_document_carries_derived_totals() {
    let elec: Product =
        serde_json::from_str(r#"{"category":"STROM","arbeitspreis_ct_per_kwh":"30.0"}"#).unwrap();
    let rates = RegulatoryRates::default();
    let ctx = BillingContext {
        malo_id: "51238696781".to_owned(),
        lf_mp_id: "9900000000001".to_owned(),
        rechnungsnummer: "R-TOTALS-001".to_owned(),
        period: BillingPeriod::new(date!(2026 - 01 - 01), date!(2026 - 01 - 31)).unwrap(),
        invoice_type: InvoiceType::Initial,
        regulatory_rates: rates.clone(),
        ..Default::default()
    };
    let quantities = Quantities {
        electricity: Some(MeterInput {
            arbeitsmenge_kwh: dec!(1000),
            ..Default::default()
        }),
        ..Default::default()
    };
    let invoice = elec
        .build_engine(&GridInput::default(), &rates)
        .bill(ctx, &quantities)
        .unwrap();
    let netto = invoice.netto_eur;
    let brutto = invoice.brutto_eur;

    let en = invoice
        .to_en16931(
            &en16931::profiles::XRECHNUNG,
            party("Stadtwerke Musterstadt GmbH", "9900000000001"),
            party("Kunde", "51238696781"),
        )
        .expect("the document reconciles");

    assert!(
        !en.vat_breakdown.is_empty(),
        "BG-23 is derived from the lines"
    );
    assert_eq!(
        en.totals.taxable_total.into_decimal(),
        netto.round_dp_with_strategy(2, rust_decimal::RoundingStrategy::MidpointAwayFromZero),
        "BT-109 is the engine's netto"
    );
    assert_eq!(
        en.totals.gross_total.into_decimal(),
        brutto.round_dp_with_strategy(2, rust_decimal::RoundingStrategy::MidpointAwayFromZero),
        "BT-112 is the engine's brutto"
    );
}
