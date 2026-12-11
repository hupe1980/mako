//! ContinuousBalancing profile invariants.
mod difference;
mod group_list;

use hydrogen_market_messages::Balance;

const DOCUMENT: &str = include_str!("balance.json");

#[test]
fn preserves_the_reported_quantity() {
    let balance = Balance::parse(DOCUMENT).unwrap();
    assert_eq!(
        balance.balancing_data.balancing_figures[0].values[0].quantity,
        "0.12345678901234567890123456789"
    );
}

#[test]
fn rejects_other_subtypes_and_malformed_participant_codes() {
    for document in [
        DOCUMENT.replace("BGBalanceCumulative", "BGBalanceDifference"),
        DOCUMENT.replace("ContinuousBalancing", "DifferenceQuantities"),
        DOCUMENT.replace("9700600000000", "WMGV"),
    ] {
        assert!(Balance::parse(&document).is_err());
    }
}

#[test]
fn zero_cumulative_balances_require_helper_at_any_decimal_scale() {
    let source = DOCUMENT.replace("0.12345678901234567890123456789", "QUANTITY");
    for zero in ["0", "-0", "0.000", "-0.00E+99", "0e-1000"] {
        let doc = source.replace("QUANTITY", zero);
        assert!(Balance::parse(&doc).is_ok());
        assert!(matches!(
            Balance::parse(&doc.replace("Helper", "Causer")),
            Err(hydrogen_market_messages::Error::ZeroCumulativeCauser)
        ));
    }
    let tiny = source
        .replace("QUANTITY", "-1e-1000")
        .replace("Helper", "Causer");
    assert!(Balance::parse(&tiny).is_ok());
}
