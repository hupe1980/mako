//! What a quotation may quote, and what it must refuse instead.
//!
//! An Angebot is a binding offer. Every invariant here exists because the
//! alternative is a number the customer signs for and the invoice then
//! contradicts: a tier that does not apply to the quantity, a band that was
//! never priced, a levy from a past year, a gross figure at a rate the product
//! does not carry.
//!
//! These run without a database: the pricing takes the product's stored JSON
//! and the position, and nothing else.

use productd::handlers::{
    PricingContext, behg_gas_fuer_stichtag, compute_cost_breakdown, grund, pricing_context_fuer,
};
use productd::pg::AngebotPositionInput;
use rust_decimal::{Decimal, dec};

/// A product carrying nothing but the price positions under test.
fn produkt(tarifpreise: serde_json::Value) -> serde_json::Value {
    serde_json::json!({ "tarifpreise": tarifpreise })
}

/// One Preisposition of `preistyp` with the given tiers.
fn preisposition(preistyp: &str, staffeln: serde_json::Value) -> serde_json::Value {
    serde_json::json!({ "preistyp": preistyp, "preisstaffeln": staffeln })
}

/// One Preisstaffel. `None` bounds are unbounded on that side.
fn staffel(von: Option<i64>, bis: Option<i64>, preis: &str) -> serde_json::Value {
    let mut o = serde_json::Map::new();
    if let Some(v) = von {
        o.insert("staffelgrenzeVon".into(), serde_json::json!(v));
    }
    if let Some(b) = bis {
        o.insert("staffelgrenzeBis".into(), serde_json::json!(b));
    }
    o.insert("preis".into(), serde_json::json!(preis));
    serde_json::Value::Object(o)
}

/// A single untiered price, the shape most products carry.
fn flat(preistyp: &str, preis: &str) -> serde_json::Value {
    preisposition(preistyp, serde_json::json!([staffel(None, None, preis)]))
}

fn position(sparte: &str, jahresverbrauch_kwh: Decimal) -> AngebotPositionInput {
    AngebotPositionInput {
        product_code: "STROM-B2B-12".to_owned(),
        sparte: sparte.to_owned(),
        malo_id: Some("51238696012".to_owned()),
        melo_id: None,
        nb_mp_id: None,
        standort_bezeichnung: None,
        jahresverbrauch_kwh,
        jahresverbrauch_ht_kwh: None,
        jahresverbrauch_nt_kwh: None,
        leistung_kw: None,
        szenario_tag: None,
        nne_arbeitspreis_ct_per_kwh: None,
        nne_grundpreis_eur_per_year: None,
        nne_leistungspreis_eur_per_kw_year: None,
        ka_ct_per_kwh: None,
        // Zero unless a test is about levies, so the supply figure under test
        // is not buried in statutory ones.
        stromsteuer_ct_per_kwh: Some(Decimal::ZERO),
        energiesteuer_gas_ct_per_kwh: None,
        behg_gas_ct_per_kwh: None,
    }
}

/// No CO₂ price and no reverse charge — the default a Strom quotation runs in.
const PLAIN: PricingContext = PricingContext {
    behg_gas_ct_per_kwh: Err(String::new()),
    co2kostaufg_preis: Err(String::new()),
    reverse_charge_13b: false,
    steuerjahr: Some(2026),
};

// ── Preisstaffeln ─────────────────────────────────────────────────────────────

/// The tier that applies to the quantity is the one that prices it.
///
/// Taking the first tier unconditionally quoted 8 000 kWh at the rate of the
/// tier that ends at 2 000 — an over-quote of 640 EUR/a on a binding offer, and
/// one no later invoice would ever reproduce.
#[test]
fn a_tiered_arbeitspreis_is_priced_by_the_quantity() {
    let data = produkt(serde_json::json!([preisposition(
        "ARBEITSPREIS_EINTARIF",
        serde_json::json!([
            staffel(Some(0), Some(2000), "32"),
            staffel(Some(2001), None, "24"),
        ])
    )]));
    let bd = compute_cost_breakdown(&data, &position("STROM", dec!(8000)), None, &PLAIN)
        .expect("the open top tier prices 8 000 kWh");

    assert_eq!(bd.supply_netto_eur, dec!(1920), "8 000 kWh × 24 ct");
    assert_ne!(
        bd.supply_netto_eur,
        dec!(2560),
        "the 0–2 000 tier must not price a quantity it does not cover"
    );
    assert_eq!(bd.arbeitspreis_ct_per_kwh, Some(dec!(24)));
}

/// BO4E states tier bounds as `0 – 1000, 1001 – 2000` and rules that a quantity
/// between two tiers „rutscht in die obere Zone", so it is priced — not left
/// without a tier at all.
#[test]
fn a_quantity_between_two_tiers_takes_the_upper_zone() {
    let data = produkt(serde_json::json!([preisposition(
        "ARBEITSPREIS_EINTARIF",
        serde_json::json!([
            staffel(Some(0), Some(1000), "30"),
            staffel(Some(1001), Some(2000), "25"),
        ])
    )]));
    let bd = compute_cost_breakdown(&data, &position("STROM", dec!(1000.6)), None, &PLAIN)
        .expect("the upper zone prices it");
    assert_eq!(bd.arbeitspreis_ct_per_kwh, Some(dec!(25)));
}

/// A quantity above every stated tier has no price in the product at all, and
/// the quotation says so instead of inventing one.
#[test]
fn a_quantity_above_every_tier_is_refused() {
    let data = produkt(serde_json::json!([preisposition(
        "ARBEITSPREIS_EINTARIF",
        serde_json::json!([staffel(Some(0), Some(2000), "32")])
    )]));
    let err = compute_cost_breakdown(&data, &position("STROM", dec!(8000)), None, &PLAIN)
        .expect_err("no tier covers 8 000 kWh");
    assert_eq!(err.grund, grund::KEINE_PREISSTAFFEL);
}

// ── Zweitarif ─────────────────────────────────────────────────────────────────

/// HT and NT are each priced against their own volume.
#[test]
fn a_zweitarif_product_prices_both_bands() {
    let data = produkt(serde_json::json!([
        flat("ARBEITSPREIS_HT", "30"),
        flat("ARBEITSPREIS_NT", "20"),
    ]));
    let mut pos = position("STROM", dec!(10000));
    pos.jahresverbrauch_ht_kwh = Some(dec!(6000));
    pos.jahresverbrauch_nt_kwh = Some(dec!(4000));

    let bd = compute_cost_breakdown(&data, &pos, None, &PLAIN).expect("both bands price");
    assert_eq!(
        bd.supply_netto_eur,
        dec!(2600),
        "6 000 × 30 ct + 4 000 × 20 ct"
    );
    assert_ne!(
        bd.supply_netto_eur,
        dec!(3000),
        "the whole volume must not be quoted at HT"
    );
    assert_eq!(bd.arbeitspreis_ht_ct_per_kwh, Some(dec!(30)));
    assert_eq!(bd.arbeitspreis_nt_ct_per_kwh, Some(dec!(20)));
    assert_eq!(
        bd.arbeitspreis_ct_per_kwh,
        Some(dec!(26)),
        "the headline rate is the volume-weighted average, not HT"
    );
}

#[test]
fn annual_consumption_cannot_quote_pv_and_additional_supply() {
    let data = produkt(serde_json::json!([
        flat("SOLAR_ARBEITSPREIS", "25"),
        flat("ZUSATZSTROM_ARBEITSPREIS", "40"),
    ]));
    let err = compute_cost_breakdown(&data, &position("SOLAR", dec!(1000)), None, &PLAIN)
        .expect_err("the PV and additional quantities are unknown");
    assert_eq!(err.grund, grund::SOLAR_SPLIT_REQUIRED);
}

/// Without the split there is no NT volume to price, so the quotation is
/// refused rather than quoted at HT for the whole year.
#[test]
fn a_zweitarif_product_without_the_split_is_refused() {
    let data = produkt(serde_json::json!([
        flat("ARBEITSPREIS_HT", "30"),
        flat("ARBEITSPREIS_NT", "20"),
    ]));
    let err = compute_cost_breakdown(&data, &position("STROM", dec!(10000)), None, &PLAIN)
        .expect_err("no HT/NT split");
    assert_eq!(err.grund, grund::HT_NT_AUFTEILUNG_FEHLT);
}

/// A split that does not add up to the quoted year describes a different
/// consumption from the one being priced.
#[test]
fn an_ht_nt_split_that_does_not_add_up_is_refused() {
    let data = produkt(serde_json::json!([
        flat("ARBEITSPREIS_HT", "30"),
        flat("ARBEITSPREIS_NT", "20"),
    ]));
    let mut pos = position("STROM", dec!(10000));
    pos.jahresverbrauch_ht_kwh = Some(dec!(6000));
    pos.jahresverbrauch_nt_kwh = Some(dec!(3000));
    let err = compute_cost_breakdown(&data, &pos, None, &PLAIN).expect_err("9 000 ≠ 10 000");
    assert_eq!(err.grund, grund::HT_NT_AUFTEILUNG_FEHLT);
}

// ── Leistungspreis ────────────────────────────────────────────────────────────

/// The demand charge dominates an RLM offer; a product that carries one cannot
/// be quoted for a position that states no demand.
#[test]
fn a_leistungspreis_product_without_a_demand_is_refused() {
    let data = produkt(serde_json::json!([
        flat("ARBEITSPREIS_EINTARIF", "12"),
        flat("LEISTUNGSPREIS", "800"),
    ]));
    let err = compute_cost_breakdown(&data, &position("STROM", dec!(500000)), None, &PLAIN)
        .expect_err("no leistung_kw");
    assert_eq!(err.grund, grund::LEISTUNG_FEHLT);
}

/// With a demand it is priced from the tier that covers that demand in kW —
/// not from the tier that covers the consumption in kWh.
#[test]
fn a_leistungspreis_tier_is_selected_by_the_demand() {
    let data = produkt(serde_json::json!([preisposition(
        "LEISTUNGSPREIS",
        serde_json::json!([
            staffel(Some(0), Some(100), "900"),
            staffel(Some(101), None, "700"),
        ])
    )]));
    let mut pos = position("STROM", dec!(500000));
    pos.leistung_kw = Some(dec!(250));
    let bd = compute_cost_breakdown(&data, &pos, None, &PLAIN).expect("the 101+ tier applies");
    assert_eq!(
        bd.supply_netto_eur,
        dec!(21000),
        "700 ct/kW/month × 250 kW × 12"
    );
}

// ── Umsatzsteuer ──────────────────────────────────────────────────────────────

/// The gross figure follows the product's own rate — the same field and scale
/// `billingd` bills from — so the offer and the invoice cannot disagree.
#[test]
fn the_gross_figure_follows_the_products_own_rate() {
    let mut data = produkt(serde_json::json!([flat("ARBEITSPREIS_EINTARIF", "20")]));
    data["mwst_rate_override"] = serde_json::json!("0.07");

    let bd = compute_cost_breakdown(&data, &position("WAERME", dec!(1000)), None, &PLAIN)
        .expect("priced");
    assert_eq!(bd.total_netto_eur, dec!(200));
    assert_eq!(bd.mwst_satz, dec!(0.07));
    assert_eq!(bd.total_brutto_eur, dec!(214));
}

/// Without an override the standard rate of § 12 Abs. 1 UStG applies.
#[test]
fn the_default_rate_is_the_standard_rate() {
    let data = produkt(serde_json::json!([flat("ARBEITSPREIS_EINTARIF", "20")]));
    let bd = compute_cost_breakdown(&data, &position("STROM", dec!(1000)), None, &PLAIN)
        .expect("priced");
    assert_eq!(bd.mwst_satz, dec!(0.19));
    assert_eq!(bd.total_brutto_eur, dec!(238));
}

/// § 13b Abs. 2 Nr. 5 Buchst. b i.V.m. Abs. 5 UStG: the Wiederverkäufer owes
/// the tax, so the quotation states none and gross equals net.
#[test]
fn a_reverse_charge_quotation_states_no_umsatzsteuer() {
    let data = produkt(serde_json::json!([flat("ARBEITSPREIS_EINTARIF", "20")]));
    let ctx = PricingContext {
        behg_gas_ct_per_kwh: Err(String::new()),
        co2kostaufg_preis: Err(String::new()),
        reverse_charge_13b: true,
        steuerjahr: Some(2026),
    };
    let bd =
        compute_cost_breakdown(&data, &position("STROM", dec!(1000)), None, &ctx).expect("priced");
    assert_eq!(bd.mwst_satz, Decimal::ZERO);
    assert_eq!(bd.total_brutto_eur, bd.total_netto_eur);
}

/// The rate is a fraction of the net, never a percentage: `19` would quote
/// twenty times the price, so it is refused rather than interpreted.
#[test]
fn a_percentage_in_the_rate_field_is_refused() {
    let mut data = produkt(serde_json::json!([flat("ARBEITSPREIS_EINTARIF", "20")]));
    data["mwst_rate_override"] = serde_json::json!("19");
    let err = compute_cost_breakdown(&data, &position("STROM", dec!(1000)), None, &PLAIN)
        .expect_err("19 is not a rate");
    assert_eq!(err.grund, grund::MWST_SATZ_UNGUELTIG);
}

// ── Steuern und Umlagen ───────────────────────────────────────────────────────

/// A rate is read from its dated series for the Stichtag's year; a year the
/// series has not read refuses instead of carrying a rate nobody checked for
/// it, and a rate the position states still wins.
#[test]
fn a_tax_rate_comes_from_the_stichtag_year_or_refuses() {
    let data = produkt(serde_json::json!([flat("ARBEITSPREIS_EINTARIF", "20")]));
    for sparte in ["STROM", "GAS"] {
        let mut pos = position(sparte, dec!(1000));
        pos.stromsteuer_ct_per_kwh = None;
        pos.energiesteuer_gas_ct_per_kwh = None;
        let err = compute_cost_breakdown(&data, &pos, None, &jahr(2028))
            .expect_err("2028 has no read rate");
        assert_eq!(err.grund, grund::STEUERSATZ_FEHLT, "{sparte}");
        assert!(err.detail.contains("2028"), "{}", err.detail);
        assert!(
            compute_cost_breakdown(&data, &pos, None, &jahr(2027)).is_ok(),
            "{sparte} 2027"
        );
        pos.stromsteuer_ct_per_kwh = Some(dec!(2.05));
        pos.energiesteuer_gas_ct_per_kwh = Some(dec!(0.55));
        assert!(
            compute_cost_breakdown(&data, &pos, None, &jahr(2028)).is_ok(),
            "{sparte} stated"
        );
    }
}

fn jahr(j: i32) -> PricingContext {
    PricingContext {
        steuerjahr: Some(j),
        behg_gas_ct_per_kwh: Ok(dec!(1)),
        co2kostaufg_preis: Ok((dec!(60), "test")),
        ..PLAIN.clone()
    }
}

/// § 3 StromStG: 20,50 EUR/MWh; § 16 Abs. 2 StromStG: 1 EUR/MWh for 2027.
#[test]
fn the_stromsteuer_default_is_the_statutory_rate() {
    let data = produkt(serde_json::json!([flat("ARBEITSPREIS_EINTARIF", "20")]));
    let mut pos = position("STROM", dec!(1000));
    pos.stromsteuer_ct_per_kwh = None;
    let bd = compute_cost_breakdown(&data, &pos, None, &PLAIN).expect("priced");
    assert_eq!(bd.levies_eur, dec!(20.50), "2,05 ct/kWh × 1 000 kWh");
    let bd = compute_cost_breakdown(&data, &pos, None, &jahr(2027)).expect("priced");
    assert_eq!(bd.levies_eur, dec!(1.00), "0,1 ct/kWh × 1 000 kWh in 2027");
}

/// A Gas quotation is priced with the CO₂ certificate price of its Stichtag.
/// Certificates have been auctioned since 2026 (§ 10 Abs. 1 BEHG), so a
/// quotation with neither a series price nor a stated one is refused instead of
/// carrying a past year's Festpreis.
#[test]
fn a_gas_position_needs_a_certificate_price() {
    let data = produkt(serde_json::json!([flat("ARBEITSPREIS_EINTARIF", "5")]));
    let err = compute_cost_breakdown(&data, &position("GAS", dec!(1000)), None, &PLAIN)
        .expect_err("no CO₂ price anywhere");
    assert_eq!(err.grund, grund::BEHG_PREIS_FEHLT);

    // 55 EUR/t against the EBeV Erdgas factor of 0,18139464 kg CO₂/kWh_Hs.
    let ctx = PricingContext {
        behg_gas_ct_per_kwh: Ok(dec!(0.99767)),
        co2kostaufg_preis: Ok((dec!(60), "test")),
        reverse_charge_13b: false,
        steuerjahr: Some(2026),
    };
    let bd = compute_cost_breakdown(&data, &position("GAS", dec!(1000)), None, &ctx)
        .expect("the series price prices it");
    assert_eq!(
        bd.levies_eur,
        dec!(15.48),
        "§ 2 Abs. 3 Satz 1 Nr. 4 EnergieStG 0,55 ct + BEHG 0,99767 ct, × 1 000 kWh"
    );
}

/// A quotation with Lieferbeginn 01.01.2027 and only a 2026 auction point is
/// refused: a 2026 point never prices 2027, and § 10 BEHG fixes no 2027 price,
/// so without a 2027 acquisition price there is none.
#[test]
fn a_2027_lieferbeginn_is_not_priced_at_the_last_2026_auction_point() {
    let stichtag = time::macros::date!(2027 - 01 - 01);
    let punkt_2026 = Some((time::macros::date!(2026 - 12 - 16), dec!(65)));
    let behg = behg_gas_fuer_stichtag(stichtag, punkt_2026);
    assert!(behg.is_err(), "{behg:?}");

    let data = produkt(serde_json::json!([flat("ARBEITSPREIS_EINTARIF", "5")]));
    let ctx = PricingContext {
        behg_gas_ct_per_kwh: behg,
        co2kostaufg_preis: Err(String::new()),
        reverse_charge_13b: false,
        steuerjahr: Some(2026),
    };
    let err = compute_cost_breakdown(&data, &position("GAS", dec!(1000)), None, &ctx)
        .expect_err("no 2027 CO₂ price");
    assert_eq!(err.grund, grund::BEHG_PREIS_FEHLT);
    assert!(err.detail.contains("2027"), "{}", err.detail);
}

/// Supplier auction prices must lie in the delivery year’s corridor.
#[test]
fn a_2027_point_is_checked_against_the_statutory_prices() {
    let stichtag = time::macros::date!(2027 - 03 - 01);
    let ok = behg_gas_fuer_stichtag(
        stichtag,
        Some((time::macros::date!(2027 - 02 - 10), dec!(60))),
    )
    .expect("inside the corridor");
    let faktor = energy_billing::rates::erdgas_emissionsfaktor_kg_per_kwh(2027).unwrap();
    assert_eq!(ok, dec!(60) * faktor / dec!(10));

    assert!(
        behg_gas_fuer_stichtag(
            stichtag,
            Some((time::macros::date!(2027 - 02 - 10), dec!(70))),
        )
        .is_err()
    );
}

/// In a year § 10 BEHG prices, the series point of that year wins, and without
/// one the table prices it.
#[test]
fn a_tabled_year_takes_its_own_point_or_the_table() {
    let d2026 = time::macros::date!(2026 - 09 - 01);
    let faktor = energy_billing::rates::erdgas_emissionsfaktor_kg_per_kwh(2026).unwrap();
    assert_eq!(
        behg_gas_fuer_stichtag(d2026, Some((time::macros::date!(2026 - 08 - 26), dec!(63))),),
        Ok(dec!(63) * faktor / dec!(10))
    );
    assert_eq!(
        behg_gas_fuer_stichtag(time::macros::date!(2025 - 06 - 01), None),
        Ok(energy_billing::behg_ct_per_kwh_for_year(2025).unwrap())
    );
}

/// § 4 Abs. 1 Nr. 2 CO2KostAufG: the price a 2026 quotation discloses is the
/// midpoint of the § 10 Abs. 2 Satz 4 BEHG corridor, 60 EUR/t, whatever the
/// auctions cleared at. The supplier's own CO₂ cost stays at its 63 EUR/t
/// point — the disclosure sits beside the price and never changes it.
#[test]
fn a_2026_gas_quotation_discloses_60_eur_per_t_after_a_63_auction_point() {
    let ctx = pricing_context_fuer(
        time::macros::date!(2026 - 09 - 01),
        Some((time::macros::date!(2026 - 08 - 26), dec!(63))),
        false,
    );
    let faktor = energy_billing::rates::erdgas_emissionsfaktor_kg_per_kwh(2026).unwrap();
    assert_eq!(ctx.behg_gas_ct_per_kwh, Ok(dec!(63) * faktor / dec!(10)));

    let data = produkt(serde_json::json!([flat("ARBEITSPREIS_EINTARIF", "5")]));
    let bd =
        compute_cost_breakdown(&data, &position("GAS", dec!(1000)), None, &ctx).expect("priced");
    assert_eq!(bd.co2kostaufg_preis_eur_per_t, Some(dec!(60)));
    assert!(
        bd.co2kostaufg_rechtsgrundlage
            .is_some_and(|q| q.contains("§ 4 Abs. 1 Nr. 2 CO2KostAufG")),
        "{:?}",
        bd.co2kostaufg_rechtsgrundlage
    );
}

/// § 4 Abs. 1 Nr. 3 CO2KostAufG: from 2027 the disclosed price is the UBA's
/// published auction average (§ 4 Abs. 2) — 65 EUR/t for 2027. A 2028 quotation
/// discloses none and says why; it is still quoted, because the figure changes
/// no amount.
#[test]
fn a_gas_quotation_discloses_the_published_price_or_says_why_not() {
    let data = produkt(serde_json::json!([flat("ARBEITSPREIS_EINTARIF", "5")]));
    let mut pos = position("GAS", dec!(1000));
    pos.energiesteuer_gas_ct_per_kwh = Some(dec!(0.55));
    pos.behg_gas_ct_per_kwh = Some(dec!(1.1));
    let preis = |stichtag| {
        let ctx = pricing_context_fuer(stichtag, None, false);
        compute_cost_breakdown(&data, &pos, None, &ctx)
            .expect("a missing disclosure figure changes no amount")
    };
    let bd = preis(time::macros::date!(2027 - 03 - 01));
    assert_eq!(bd.co2kostaufg_preis_eur_per_t, Some(dec!(65)));
    assert_eq!(bd.co2kostaufg_hinweis, None);
    let bd = preis(time::macros::date!(2028 - 03 - 01));
    assert_eq!(bd.co2kostaufg_preis_eur_per_t, None);
    assert_eq!(bd.co2kostaufg_rechtsgrundlage, None);
    let hinweis = bd.co2kostaufg_hinweis.expect("the position says why");
    assert!(hinweis.contains("§ 4 Abs. 2"), "{hinweis}");
}

/// Fernwärme bears neither Strom- nor Energiesteuer on the delivery itself, so
/// nothing statutory is added to it.
#[test]
fn waerme_carries_no_stromsteuer() {
    let data = produkt(serde_json::json!([flat("ARBEITSPREIS_EINTARIF", "12")]));
    let mut pos = position("WAERME", dec!(20000));
    pos.stromsteuer_ct_per_kwh = None;
    let bd = compute_cost_breakdown(&data, &pos, None, &PLAIN).expect("priced");
    assert_eq!(bd.levies_eur, Decimal::ZERO);
}

// ── Rabatt ────────────────────────────────────────────────────────────────────

/// A variant's discount moves the Arbeitspreis and nothing else: the grid fee,
/// the Konzessionsabgabe and the statutory levies are not the supplier's to
/// discount.
#[test]
fn a_discount_touches_only_the_arbeitspreis() {
    let data = produkt(serde_json::json!([
        flat("ARBEITSPREIS_EINTARIF", "20"),
        flat("GRUNDPREIS", "50"),
    ]));
    let mut pos = position("STROM", dec!(1000));
    pos.nne_arbeitspreis_ct_per_kwh = Some(dec!(8));
    pos.stromsteuer_ct_per_kwh = None;

    let bd = compute_cost_breakdown(&data, &pos, Some(dec!(10)), &PLAIN).expect("priced");
    assert_eq!(
        bd.arbeitspreis_ct_per_kwh,
        Some(dec!(18)),
        "20 ct less 10 %"
    );
    assert_eq!(
        bd.supply_netto_eur,
        dec!(362.50),
        "1 000 kWh × 18 ct + 365 days × 50 ct"
    );
    assert_eq!(bd.nne_netto_eur, dec!(80), "the grid fee is not discounted");
    assert_eq!(bd.levies_eur, dec!(20.50), "nor is the Stromsteuer");
}
