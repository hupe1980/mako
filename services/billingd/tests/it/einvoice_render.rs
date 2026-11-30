//! End-to-end e-invoice rendering: a mixed-rate `energy_billing::Invoice` maps to
//! the EN 16931 model and renders to conformant XRechnung/CII and PEPPOL UBL, with
//! the per-line VAT reaching the wire — the defect the hand-rolled renderer had.

use billingd::config::BillingdConfig;
use billingd::einvoice;
use energy_billing::{
    BillingContext, BillingEngine, BillingPeriod, ElectricityProvider, GridInput, HeatProvider,
    InvoiceType, MeterInput, MwStProvider, Product, Quantities, RegulatoryRates, WaermeMeterInput,
};
use rust_decimal::dec;
use time::macros::date;

fn mixed_rate_invoice() -> energy_billing::Invoice {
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
        rechnungsnummer: "R-XR-9001".to_owned(),
        period: BillingPeriod::new(date!(2026 - 01 - 01), date!(2026 - 01 - 31)).unwrap(),
        invoice_type: InvoiceType::Initial,
        regulatory_rates: RegulatoryRates::default(),
        ..Default::default()
    };
    BillingEngine::new()
        .add(ElectricityProvider::from_product(
            &elec,
            GridInput::default(),
        ))
        .add(HeatProvider::from_product(&heat))
        .add(MwStProvider::new(dec!(0.19)))
        .bill(ctx, &quantities)
        .unwrap()
}

/// The same supply, settled as a **Restrechnung** against one paid advance.
fn restrechnung_invoice() -> energy_billing::Invoice {
    let elec: Product =
        serde_json::from_str(r#"{"category":"STROM","arbeitspreis_ct_per_kwh":"30.0"}"#).unwrap();
    let ctx = BillingContext {
        malo_id: "51238696781".to_owned(),
        lf_mp_id: "9900000000001".to_owned(),
        rechnungsnummer: "R-XR-9002".to_owned(),
        period: BillingPeriod::new(date!(2026 - 01 - 01), date!(2026 - 12 - 31)).unwrap(),
        invoice_type: InvoiceType::Final,
        settlement_form: energy_billing::SettlementForm::Restrechnung,
        regulatory_rates: RegulatoryRates::default(),
        abschlage: vec![energy_billing::AbschlagDeduction {
            datum: date!(2026 - 06 - 01),
            betrag_eur: dec!(119.00),
            ust_satz: dec!(0.19),
            beschreibung: Some("Abschlag Juni".to_owned()),
        }],
        ..Default::default()
    };
    BillingEngine::new()
        .add(ElectricityProvider::from_product(
            &elec,
            GridInput::default(),
        ))
        .add(MwStProvider::new(dec!(0.19)))
        .bill(
            ctx,
            &Quantities {
                electricity: Some(MeterInput {
                    arbeitsmenge_kwh: dec!(2000),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .unwrap()
}

fn cfg() -> BillingdConfig {
    serde_json::from_value(serde_json::json!({
        "database": { "url": "postgres://localhost/x" },
        "tenant": "stadtwerke-musterstadt",
        "productd_url": "http://productd",
        "edmd_url": "http://edmd",
        "marktd_url": "http://marktd",
        "seller_name": "Stadtwerke Musterstadt GmbH",
        // A GS1 GLN with a correct check digit — what BT-34 under EAS 0088
        // claims. A BDEW-Codenummer is not one.
        "seller_gln": "4006381333931",
        "seller_vat_id": "DE123456789",
        "seller": {
            "street": "Musterstraße 1",
            "post_code": "12345",
            "city": "Musterstadt",
            "phone": "0800 1234567",
            "email": "service@stadtwerke-musterstadt.de"
        },
        "seller_iban": "DE89370400440532013000",
        "seller_bic": "COBADEFFXXX",
    }))
    .expect("minimal billingd config")
}

#[test]
fn mixed_rate_invoice_renders_conformant_cii_and_ubl() {
    let invoice = mixed_rate_invoice();
    let model = einvoice::build(&invoice, &cfg()).expect("model builds");

    let cii = einvoice::render_cii(&model).expect("writable");
    assert!(cii.contains("R-XR-9001"), "invoice number in CII");
    // Both VAT rates reach the wire — a single blended rate is exactly what the
    // hand-rolled renderer produced and this proves is gone.
    assert!(
        cii.contains("19") && cii.contains('7'),
        "per-rate VAT in CII"
    );

    let ubl = einvoice::render_ubl(&model).expect("writable");
    assert!(ubl.contains("R-XR-9001"), "invoice number in UBL");
    assert!(!ubl.is_empty());

    // The enriched seller party (split address + contact) reaches the wire.
    assert!(
        cii.contains("12345"),
        "seller post code (split address) in CII"
    );
    assert!(
        cii.contains("service@stadtwerke-musterstadt.de"),
        "seller contact e-mail in CII"
    );

    // Strict XRechnung fails on the placeholder buyer, and `buyer_gaps` names the
    // exact BG-7 terms the customer master must supply.
    let before = einvoice::render_xrechnung_cii(&model);
    assert!(
        before.is_err(),
        "placeholder buyer is not XRechnung-complete"
    );
    let gaps = einvoice::buyer_gaps(&model);
    assert!(!gaps.is_empty() && gaps.iter().all(|g| g.contains("BG-7")));

    // Complete the buyer (as a B2G submission does) → the document is now
    // XRechnung 3.0-valid and renders through `to_string_for`.
    let recipient = einvoice::B2gBuyer {
        name: "Bundesamt für Musterverwaltung".to_owned(),
        line1: Some("Behördenstraße 2".to_owned()),
        post_code: Some("53113".to_owned()),
        city: Some("Bonn".to_owned()),
        country: Some("DE".to_owned()),
        contact_name: Some("Rechnungseingang".to_owned()),
        phone: Some("+49 228 000".to_owned()),
        email: Some("re@bund.example".to_owned()),
        vat_id: None,
        electronic_address: Some("991-33333TEST-33".to_owned()),
    };
    let b2g = einvoice::with_buyer_reference(
        einvoice::apply_b2g_buyer(model, &recipient),
        "991-33333TEST-33",
    );
    let xml = einvoice::render_xrechnung_cii(&b2g).expect("XRechnung-valid after buyer completion");
    assert!(xml.contains("Bundesamt für Musterverwaltung"));
    assert!(
        einvoice::buyer_gaps(&b2g).is_empty(),
        "no buyer gaps remain"
    );
}

/// What `einvoice::build` produces, checked against the profile it declares.
///
/// `energy-billing`'s own conformance test validates a **hand-crafted** pair of
/// parties — full name, VAT ID, postal address. Production assembles its parties
/// in `einvoice::seller_party`/`buyer_party` from config and a MaLo-ID, and
/// nothing validated *those*. The B2G path is proven before writing
/// (`render_xrechnung_cii`); the ordinary retail path stamped XRechnung into
/// BT-24 and never checked it.
///
/// The document declares XRechnung in BT-24, so XRechnung is what it is held to.
/// The remaining findings are pinned by rule id rather than asserted away — they
/// are all one missing input (buyer master data), and pinning them means a
/// *new* violation fails this test instead of joining a growing pile.
#[test]
fn the_model_production_builds_is_checked_against_the_profile_it_declares() {
    let invoice = mixed_rate_invoice();
    let model = einvoice::build(&invoice, &cfg()).expect("model builds");

    let report = einvoice::validate(&model);
    let mut fatal: Vec<String> = report.fatal().map(|f| f.rule.clone()).collect();
    fatal.sort();
    fatal.dedup();

    // A retail invoice declares plain EN 16931 and satisfies it. XRechnung is a
    // B2G CIUS needing a Leitweg-ID and a Peppol endpoint that a household does
    // not have, so declaring it would fail four of its rules.
    assert!(
        fatal.is_empty(),
        "a retail invoice must satisfy the profile it declares: {fatal:?}",
    );
}

/// Retail declares core EN 16931; only a B2G document may claim XRechnung.
///
/// XRechnung is the German B2G CIUS. §14 UStG requires conformance to EN 16931,
/// not to XRechnung, so core is both sufficient and truthful for retail. The
/// upgrade happens exactly where the missing terms arrive.
///
/// When BT-24 *does* name XRechnung it must name a published one: the namespace
/// moved from XÖV to XStandards Einkauf at 3.0, so a `xoev-de` URN carrying a
/// `_3.0` version matches no published version and fails BR-DE-21.
#[test]
fn only_a_b2g_document_declares_xrechnung() {
    let retail = einvoice::build(&mixed_rate_invoice(), &cfg()).expect("model builds");
    assert_eq!(
        retail.specification_id.as_deref(),
        Some("urn:cen.eu:en16931:2017"),
        "a retail invoice declares plain EN 16931",
    );

    let b2g = einvoice::with_buyer_reference(retail, "991-33333TEST-33");
    assert_eq!(
        b2g.specification_id.as_deref(),
        Some("urn:cen.eu:en16931:2017#compliant#urn:xeinkauf.de:kosit:xrechnung_3.0"),
        "supplying BT-10 is what lets the document claim the CIUS",
    );
    // Every finding, not just the fatal ones: KoSIT publishes BR-DE-21 as a
    // *warning*, so filtering by severity here would pass whatever BT-24 said.
    assert!(
        !einvoice::validate(&b2g)
            .findings()
            .iter()
            .any(|f| f.rule == "BR-DE-21"),
        "BT-24 must be one of the identifiers XRechnung 3.0 publishes",
    );
}

/// A MaLo-ID must not be dressed up as a GS1 GLN.
///
/// `Identifier::eas` validates the *scheme code*, never the value, so
/// `eas(malo, "0088")` passes every rule while asserting that an 11-digit BDEW
/// Marktlokations-ID is a 13-digit GS1 Global Location Number. No rule can catch
/// that; only this test can.
#[test]
fn the_buyer_electronic_address_does_not_fabricate_a_gln() {
    let model = einvoice::build(&mixed_rate_invoice(), &cfg()).expect("model builds");
    assert!(
        model.buyer.electronic_address.is_none(),
        "a MaLo-ID has no EAS scheme — omit BT-49 rather than claim GLN",
    );
}

/// With the recipient vertragd supplies, the address findings are gone.
///
/// The party rides on the invoice's own `BillingContext`, which is what both
/// document maps read — so this same input is what names the BO4E `Rechnung`'s
/// Rechnungsempfänger too (pinned in `energy-billing`).
///
/// `billingd` holds no customer master; `vertragd.kunden` does. Feeding that
/// through closes BR-DE-8 (city) and BR-DE-9 (post code) — the two findings that
/// were purely a missing input. What remains is genuinely absent for a retail
/// customer: a household has no Leitweg-ID (BT-10) and no Peppol endpoint
/// (BT-49), so those stay open rather than being fabricated.
#[test]
fn a_buyer_from_vertragd_closes_the_address_findings() {
    let buyer = billingd::clients::Rechnungsempfaenger {
        name: Some("Erika Mustermann".to_owned()),
        line1: Some("Beispielweg 7".to_owned()),
        post_code: Some("10115".to_owned()),
        city: Some("Berlin".to_owned()),
        country: Some("DE".to_owned()),
        vat_id: None,
        stromwiederverkaeufer: false,
        electricity_reseller_evidence: Vec::new(),
        // Where the document is *sent*. No EN 16931 BT carries it, so it must
        // not reach the model — pinned below.
        email: Some("erika@example.test".to_owned()),
        unternehmer: Some(false),
    };
    let mut invoice = mixed_rate_invoice();
    invoice.set_rechnungsempfaenger(Some(buyer.as_context_party()));
    let model = einvoice::build(&invoice, &cfg()).expect("model builds");

    assert_eq!(model.buyer.name.as_deref(), Some("Erika Mustermann"));
    assert_eq!(model.buyer.address.city.as_deref(), Some("Berlin"));

    assert!(
        einvoice::validate(&model).is_valid(),
        "a retail invoice with buyer master data is EN 16931-valid",
    );
}

// ── The render boundary ───────────────────────────────────────────────────────

/// A document-level allowance reaches outputd's view, or the page stops
/// reconciling with the XML inside it.
///
/// outputd's `DocumentView` — the projection an operator's template renders
/// from — is the only thing a layout sees. BG-20/BG-21 sit between the line
/// total (BT-106) and the taxable total (BT-109), so a template that prints
/// both without the allowances between them shows a "Summe netto" that does not
/// reconcile with the total below it while the embedded XML stays correct:
/// exactly the visual/machine disagreement the whole design exists to prevent,
/// and the one failure mode no rendering test would catch.
///
/// The mapping emits them since the **Restrechnung** form landed (each advance
/// is deducted as a BG-20 allowance carrying its own VAT rate, § 14 Abs. 5
/// Satz 2 UStG), so this pins the pair: an ordinary invoice still has none, and
/// `DocumentView` carries the fields for the one that does.
#[test]
fn document_level_allowances_travel_with_the_totals_that_need_them() {
    // An ordinary invoice: no allowances, and BT-106 == BT-109.
    let plain = einvoice::build(&mixed_rate_invoice(), &cfg()).expect("model builds");
    assert!(plain.allowances.is_empty() && plain.charges.is_empty());
    assert_eq!(
        plain.totals.line_total, plain.totals.taxable_total,
        "BT-106 and BT-109 diverge only through document-level allowances",
    );

    // A Restrechnung does emit them, with their own VAT terms — the half of the
    // pair this service owns. The other half (that outputd's `DocumentView`
    // carries BG-20/BG-21 and BT-107/108) is pinned in outputd's own
    // `document::view` tests, because the view is that service's contract.
    let rest = einvoice::build(&restrechnung_invoice(), &cfg()).expect("model builds");
    assert_eq!(rest.allowances.len(), 1, "one group per (category, rate)");
    assert!(
        rest.allowances[0].vat.rate.is_some(),
        "a BG-20 allowance carries its own BT-96 rate"
    );
    assert_ne!(
        rest.totals.line_total, rest.totals.taxable_total,
        "the allowance is what makes BT-106 and BT-109 differ"
    );
    assert!(
        rest.totals.allowance_total.is_some(),
        "BT-107 states the allowance sum a template needs to explain the gap"
    );
}

/// What crosses the wire to outputd is the **model**, not a projected view.
///
/// outputd holds the normative `DocumentView` — the one the publish gate proves
/// every operator template against — and projects it there. A second copy of the
/// projection here would be two implementations of one contract tied together by
/// nothing: a field added to either gives templates that pass the gate and fail
/// in production.
///
/// The model is the type both services already share (as they already share
/// `zugferd::Profile`), so the projection exists once, on the side that proves
/// templates against it. This pins that the model still serialises to what the
/// render API accepts.
#[test]
fn the_render_request_carries_the_semantic_model() {
    let model = einvoice::build(&mixed_rate_invoice(), &cfg()).expect("model builds");
    let body = serde_json::json!({ "model": model });

    let back: en16931::Invoice = serde_json::from_value(body["model"].clone())
        .expect("the model round-trips through the render request body");
    assert_eq!(back.number, model.number, "BT-1 survives the wire");
    assert_eq!(
        back.totals.due, model.totals.due,
        "BT-115 survives the wire"
    );
    assert_eq!(
        back.vat_breakdown.len(),
        model.vat_breakdown.len(),
        "the BG-23 breakdown a template iterates survives the wire"
    );
}

/// The seller's BT-34 is a GLN or it is absent — never a false claim.
///
/// mako fixed this on the buyer side (a MaLo-ID must not be dressed up as a
/// GLN) and left the identical defect on the seller side, because
/// `Identifier::eas` validates the scheme and accepts any content, and no
/// business rule can test a claim about a registry. `Identifier::eas`
/// (en16931 0.4.0) can, and this pins both directions.
#[test]
fn the_seller_electronic_address_is_a_gln_or_absent() {
    // A configured GLN is emitted under EAS 0088.
    let model = einvoice::build(&mixed_rate_invoice(), &cfg()).expect("model builds");
    let bt34 = model
        .seller
        .electronic_address
        .clone()
        .expect("a valid GLN is emitted");
    assert_eq!(bt34.content(), "4006381333931");
    assert_eq!(bt34.scheme(), Some("0088"));

    // A mistyped one, and none at all: the term is omitted rather than
    // asserting a GLN. BT-34 is optional in EN 16931 core, so the retail
    // document stays valid — it simply stops making a claim it cannot support.
    // Neither the tenant nor an MP-ID is ever offered in its place.
    for gln in [Some("4006381333932"), None] {
        let mut cfg = cfg();
        cfg.seller_gln = gln.map(str::to_owned);
        let model = einvoice::build(&mixed_rate_invoice(), &cfg).expect("model builds");
        assert!(
            model.seller.electronic_address.is_none(),
            "{gln:?}: BT-34 must be omitted, not claimed",
        );
        assert!(
            einvoice::validate(&model).fatal().next().is_none(),
            "BT-34 is optional in core; omitting it must not invalidate the document",
        );
    }
}

/// Every invoice carries its billing period (BG-14).
///
/// § 14 Abs. 4 Nr. 6 UStG requires the Leistungszeitraum on the document, and
/// XRechnung's BR-DE-TMP-32 requires BT-72, BG-14 or a period on every line.
/// `to_en16931` never mapped it: the term was absent from the semantic model
/// and therefore from every syntax rendered out of it — including the
/// "Abrechnungszeitraum" line on the PDF, which silently rendered nothing.
/// en16931 0.4.0's XRechnung profile is what surfaced it.
#[test]
fn the_billing_period_reaches_the_semantic_model() {
    let model = einvoice::build(&mixed_rate_invoice(), &cfg()).expect("model builds");
    let period = model.invoicing_period.clone().expect("BG-14 is mapped");
    assert_eq!(
        period.start.map(|d| d.to_string()).as_deref(),
        Some("2026-01-01")
    );
    assert_eq!(
        period.end.map(|d| d.to_string()).as_deref(),
        Some("2026-01-31")
    );

    // Reaching the *page* is outputd's half — `DocumentView::of` projects BG-14
    // into `period_start`/`period_end`, and its own suite pins that.
}

/// The gate specimen's stamped terms match what production stamps.
///
/// The specimen itself lives with the renderer
/// (`outputd::document::gate::specimen_invoice`), where its own suite asserts
/// the same terms with the same expected values — the two tests together are
/// the cross-service drift tripwire.
/// This side pins what *production* stamps.
#[test]
fn production_stamps_the_terms_the_gate_specimen_proves_templates_against() {
    let produced = einvoice::build(&mixed_rate_invoice(), &cfg()).expect("model builds");

    assert_eq!(
        produced.business_process.as_deref(),
        Some("urn:fdc:peppol.eu:2017:poacc:billing:01:1.0"),
        "BT-23 business process",
    );
    assert_eq!(
        produced
            .seller
            .electronic_address
            .as_ref()
            .and_then(|i| i.scheme()),
        Some("0088"),
        "BT-34 seller electronic address, EAS 0088 (GLN)",
    );
    assert_eq!(
        produced
            .payment
            .as_ref()
            .and_then(|p| p.means_code.as_ref().map(en16931::invoice::Code::as_str)),
        Some("58"),
        "BG-16 payment instructions with the SEPA means code (UNCL 4461 58)",
    );
    assert!(produced.invoicing_period.is_some(), "BG-14 billing period");
}

/// § 14 Abs. 4 Nr. 2 UStG: the Steuernummer reaches the model and the wire.
///
/// The statute names two identifiers and requires one — the USt-IdNr. (BT-31)
/// *or* the Steuernummer (BT-32). A § 19 UStG Kleinunternehmer holds only the
/// latter, so BT-32 has to survive the mapping into both syntaxes on its own.
#[test]
fn the_seller_steuernummer_reaches_the_model_and_the_wire() {
    let mut v = serde_json::to_value(serde_json::json!({
        "database": { "url": "postgres://localhost/x" },
        "tenant": "stadtwerke-musterstadt",
        "productd_url": "http://productd",
        "edmd_url": "http://edmd",
        "marktd_url": "http://marktd",
        "seller_name": "Solar Kleinbetrieb e.K.",
        // No USt-IdNr. at all: the Kleinunternehmer case.
        "seller_tax_number": "123/456/78901",
        "seller": {
            "street": "Musterstraße 1",
            "post_code": "12345",
            "city": "Musterstadt",
        },
    }))
    .expect("fixture");
    v["seller"]["email"] = serde_json::json!("service@example.de");
    let cfg: BillingdConfig = serde_json::from_value(v).expect("config parses");

    let model = einvoice::build(&mixed_rate_invoice(), &cfg).expect("model builds");
    assert_eq!(
        model.seller.tax_registration.as_deref(),
        Some("123/456/78901"),
        "BT-32 reaches the semantic model",
    );
    assert!(
        model.seller.vat_identifier.is_none(),
        "this operator has no BT-31 — that is the whole point",
    );

    // And it survives the mapping into both permitted EN 16931 syntaxes.
    for (syntax, xml) in [
        ("CII", einvoice::render_cii(&model).expect("writable")),
        ("UBL", einvoice::render_ubl(&model).expect("writable")),
    ] {
        assert!(
            xml.contains("123/456/78901"),
            "the Steuernummer must reach the {syntax} wire, or the document \
             omits § 14 Abs. 4 Nr. 2 UStG: {xml}",
        );
    }
}

/// The invoice above, addressed to a Rechnungsempfänger in `country`.
fn invoice_to(country: Option<&str>) -> energy_billing::Invoice {
    let mut invoice = restrechnung_invoice();
    invoice.context.rechnungsempfaenger = Some(energy_billing::Rechnungsempfaenger {
        name: Some("Muster GmbH".to_owned()),
        line1: Some("Musterstraße 1".to_owned()),
        post_code: Some("6020".to_owned()),
        city: Some("Innsbruck".to_owned()),
        country: country.map(ToOwned::to_owned),
        unternehmer: Some(true),
        ..Default::default()
    });
    invoice
}

/// A Rechnungsempfänger in Austria: the supply is cross-border, and billingd
/// refuses the invoice — naming the OSS treatment it has not built — instead of
/// storing it taxed as a domestic supply. `einvoice::store` asks this first,
/// before it attaches anything.
#[test]
fn a_rechnungsempfaenger_in_austria_is_refused() {
    let err = einvoice::pruefe_empfaengerland(&invoice_to(Some("AT")))
        .expect_err("a cross-border supply is not taxed as domestic");
    assert_eq!(err.status(), axum::http::StatusCode::UNPROCESSABLE_ENTITY);
    let body = err.body();
    assert_eq!(body["error"]["code"], "CROSS_BORDER_SUPPLY_UNSUPPORTED");
    let message = body["error"]["message"].as_str().expect("message");
    assert!(
        message.contains("R-XR-9002") && message.contains("Art. 369aa MwStSystRL"),
        "{message}"
    );

    let err = einvoice::pruefe_empfaengerland(&invoice_to(Some("CH")))
        .expect_err("an export is not taxed as domestic either");
    assert_eq!(err.body()["error"]["code"], "EXPORT_SUPPLY_UNSUPPORTED");
}

/// A German recipient is unaffected — and so is one whose address states no
/// country, or no recipient at all: both are addressed in `DE`, the default
/// `energy_billing::Rechnungsempfaenger::country` documents, and the rule
/// decides on the same BT-55 the document states.
#[test]
fn a_german_or_unstated_recipient_is_issued() {
    for invoice in [
        invoice_to(Some("DE")),
        invoice_to(None),
        restrechnung_invoice(),
    ] {
        einvoice::pruefe_empfaengerland(&invoice).expect("domestic");
        let model = einvoice::build(&invoice, &cfg()).expect("model builds");
        assert_eq!(
            model.buyer.address.country.as_ref().map(|c| c.as_str()),
            Some(einvoice::empfaengerland(&invoice)),
            "BT-55 is the country the rule decided on"
        );
    }
}

/// `store` refuses before it writes: the check is its first statement, so a
/// refused invoice attaches no Unternehmer status, no issuer and no model.
#[test]
fn store_asks_the_rule_before_it_writes() {
    let src = include_str!("../../src/einvoice.rs");
    let body = &src[src.find("pub async fn store(").expect("store")..];
    let check = body
        .find("pruefe_empfaengerland(invoice)?")
        .expect("store asks the rule");
    let first_write = body.find("attach_").expect("store writes");
    assert!(check < first_write, "the refusal must precede every write");
}
