use super::*;
use rust_decimal::dec;
use serde_json::{Value, json};

/// The operator guide's `n`th JSON example of the section.
fn example(n: usize) -> Value {
    let guide = include_str!("../../../../site/content/docs/services/netzbilanzd.md");
    let section = guide
        .split_once("### Redispatch without bilanzieller Ausgleich")
        .unwrap()
        .1;
    let block = section.split("```json\n").nth(n + 1).unwrap();
    serde_json::from_str(block.split_once("\n```").unwrap().0).unwrap()
}

#[test]
fn the_documented_payment_settles_to_the_documented_amount() {
    let parse = |body: Value| mako_service::json::from_value::<AufwendungsersatzRequest>(body);
    let mut body = example(0);
    let req = parse(body.clone()).unwrap();
    let r = aufwendungsersatz(req.anwendungsbereich, &req.viertelstunden).unwrap();
    assert_eq!(r.betrag_eur, dec!(31.04));

    // An absent price reaches the arithmetic as missing; a misspelled one is
    // refused as an unknown field.
    let row = body["viertelstunden"][0].as_object_mut().unwrap();
    let price = row.remove("rebap_eur_mwh").unwrap();
    let req = parse(body.clone()).unwrap();
    let error = refused(aufwendungsersatz(req.anwendungsbereich, &req.viertelstunden).unwrap_err());
    assert_eq!(error.code(), Some("bilanzausgleich_refused"));
    assert!(error.to_string().contains("reBAP"));
    body["viertelstunden"][0]["rebap"] = price;
    assert!(parse(body).is_err());
}

#[test]
fn the_documented_quarter_is_timely() {
    let mut req = mako_service::json::from_value::<QuartalRequest>(example(1)).unwrap();
    let quartal = Quartal::new(2027, 1).unwrap();
    let werte = quartalswerte(quartal, &req.anpassungen).unwrap();
    assert_eq!(werte.ausfallarbeit_mwh, dec!(5));
    assert_eq!(werte.rechtzeitig_mwh, dec!(5));
    assert!(req.anpassungen[0].tr_id.parse::<TrId>().is_ok());

    let mut other = req.anpassungen.clone();
    other[0].ausfallarbeit_kwh = dec!(5000.0);
    kanonisch(&mut other);
    kanonisch(&mut req.anpassungen);
    assert_eq!(json!(other), json!(req.anpassungen));
}
