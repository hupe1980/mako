use hydrogen_market_messages::{Balance, Error, MarketMessage};
use serde_json::{Value, json};

fn document() -> Value {
    let mut doc: Value = serde_json::from_str(include_str!("balance.json")).unwrap();
    doc["message"]["subType"] = json!("DifferenceQuantities");
    doc["balancingData"]["balancingFigures"] = json!([]);
    for (kind, quality, quantity) in [
        ("BGBalanceDifference", "final", 3),
        ("BGBalance", "closed", -2),
        ("BGBalancePostmonthly", "final", 1),
    ] {
        doc["balancingData"]["balancingFigures"]
            .as_array_mut()
            .unwrap()
            .push(json!({
                "quantityType":kind,"values":[{"periodStart":"2028-10-29T01:00:00Z",
                "periodEnd":"2028-10-29T02:00:00Z","quantity":quantity,"quality":quality}]
            }));
    }
    doc
}

#[test]
fn selects_the_declared_version_and_computes_the_exact_hourly_difference() {
    let doc = document()
        .to_string()
        .replace(
            "\"quantity\":-2",
            "\"quantity\":-0.000000000000000000000001",
        )
        .replace("\"quantity\":1", "\"quantity\":1.000000000000000000000001")
        .replace("\"quantity\":3", "\"quantity\":1.000000000000000000000002");
    assert!(matches!(
        MarketMessage::parse(&doc),
        Ok(MarketMessage::DifferenceQuantities(_))
    ));
    assert!(Balance::parse(&doc).is_err());
    assert!(
        matches!(MarketMessage::parse(&doc.replace("000002", "000003")), Err(Error::DifferenceMismatch(hour)) if hour == "2028-10-29T01:00:00Z")
    );
    let future = r#"{"message":{"type":"BALANCING","subType":"DifferenceQuantities","version":"1.0"},"newBody":{}}"#;
    assert!(
        matches!(MarketMessage::parse(future), Err(Error::UnsupportedProfile {version, ..}) if version == "1.0")
    );
}

#[test]
fn refuses_a_mismatched_period_quality_designation_or_unbounded_exponent() {
    for (field, value) in [
        ("periodStart", json!("2028-10-29T00:00:00Z")),
        ("quality", json!("preliminary")),
        ("helperCauser", json!("Helper")),
    ] {
        let mut doc = document();
        doc["balancingData"]["balancingFigures"][0]["values"][0][field] = value;
        assert!(MarketMessage::parse(&doc.to_string()).is_err());
    }
    assert!(
        MarketMessage::parse(
            &document()
                .to_string()
                .replace("\"quantity\":3", "\"quantity\":3e999999999")
        )
        .is_err()
    );
}

#[test]
#[ignore = "requires the pinned upstream message checkout"]
fn published_balancing_examples_select_the_expected_profile() {
    let checkout =
        std::path::PathBuf::from(std::env::var_os("MAKO_H2_CHECKOUT").expect("upstream checkout"));
    for (directory, expected) in [("continuousbalancing", 5), ("differencequantities", 2)] {
        let path = checkout
            .join("examples/messages/balancing/v0.9")
            .join(directory);
        let mut count = 0;
        for entry in path.read_dir().unwrap() {
            let path = entry.unwrap().path();
            if !path
                .file_name()
                .unwrap()
                .to_string_lossy()
                .ends_with(".valid.json")
            {
                continue;
            }
            let doc = std::fs::read_to_string(&path).unwrap();
            let message =
                MarketMessage::parse(&doc).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
            assert!(matches!(
                (directory, message),
                ("continuousbalancing", MarketMessage::ContinuousBalancing(_))
                    | (
                        "differencequantities",
                        MarketMessage::DifferenceQuantities(_)
                    )
            ));
            count += 1;
        }
        assert_eq!(count, expected);
    }
}
