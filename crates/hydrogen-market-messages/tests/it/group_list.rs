use hydrogen_market_messages::{Balance, Error, MarketMessage};
use serde_json::{Value, json};

fn document() -> Value {
    let entry = json!({
        "internalAccount":"group-a","clusterId":"north",
        "from":"2027-01-01T00:00:00Z","to":"2028-01-01T00:00:00Z",
        "marketPartner":{"marketPartnerCode":"9700123456789","marketPartnerName":"Köln",
        "marketPartnerFrom":"2026-03-15T00:00:00Z","marketPartnerTo":"2027-11-15T00:00:00Z"}
    });
    json!({
        "message":{"type":"BALANCINGGROUPLIST","subType":"Default","version":"0.9","documentNumber":"list-1","creationDateTime":"2027-01-01T12:00:00Z"},
        "parties":{"sender":{"partnerCode":"9700987654321","partnerRole":"HydrogenMarketAreaManager"},
        "recipient":{"partnerCode":"9700123456789","partnerRole":"HydrogenGridOperator"}},
        "balancingGroupList":[entry.clone(),entry]
    })
}

#[test]
fn preserves_both_periods_and_counts_unicode_characters() {
    let mut doc = document();
    let name = "ü".repeat(64);
    doc["balancingGroupList"][1]["marketPartner"]["marketPartnerName"] = json!(name);
    let wire = doc.to_string();
    let MarketMessage::BalancingGroupList(list) = MarketMessage::parse(&wire).unwrap() else {
        panic!("expected group list")
    };
    let entry = &list.balancing_group_list[1];
    assert_eq!(entry.market_partner.market_partner_name, name);
    assert_eq!(
        entry.market_partner.market_partner_from,
        "2026-03-15T00:00:00Z"
    );
    assert_eq!(entry.from, "2027-01-01T00:00:00Z");
    assert!(Balance::parse(&wire).is_err());
}

#[test]
fn refuses_invalid_entries_roles_and_versions() {
    for (pointer, value) in [
        ("/balancingGroupList", json!([])),
        (
            "/parties/recipient/partnerRole",
            json!("BalancingGroupResponsibleParty"),
        ),
        ("/balancingGroupList/1/to", json!("2026-01-01T00:00:00Z")),
        (
            "/balancingGroupList/1/from",
            json!("2027-03-01T00:00:00+01:00"),
        ),
        (
            "/balancingGroupList/1/marketPartner/marketPartnerTo",
            json!("2026-01-01T00:00:00Z"),
        ),
        (
            "/balancingGroupList/1/marketPartner/marketPartnerName",
            json!("ü".repeat(65)),
        ),
        (
            "/balancingGroupList/1/marketPartner/marketPartnerCode",
            json!("wholesaler"),
        ),
    ] {
        let mut doc = document();
        *doc.pointer_mut(pointer).unwrap() = value;
        assert!(MarketMessage::parse(&doc.to_string()).is_err(), "{pointer}");
    }
    let mut future = document();
    future["message"]["version"] = json!("1.0");
    assert!(
        matches!(MarketMessage::parse(&future.to_string()),Err(Error::UnsupportedProfile{family,subtype,version}) if family=="BALANCINGGROUPLIST" && subtype=="Default" && version=="1.0")
    );
}

#[test]
#[ignore = "requires the pinned upstream message checkout"]
fn published_group_list_and_missing_cluster_match_their_verdicts() {
    let root =
        std::path::PathBuf::from(std::env::var_os("MAKO_H2_CHECKOUT").expect("upstream checkout"))
            .join("examples/messages/balancinggrouplist/v0.9/default");
    let read = |name| std::fs::read_to_string(root.join(name)).unwrap();
    assert!(matches!(
        MarketMessage::parse(&read("DEFAULT_BALANCINGGROUPLIST.valid.json")),
        Ok(MarketMessage::BalancingGroupList(_))
    ));
    assert!(matches!(
        MarketMessage::parse(&read(
            "invalid/DEFAULT_BALANCINGGROUPLIST.invalid-missing-cluster.json"
        )),
        Err(Error::Json(_))
    ));
}
