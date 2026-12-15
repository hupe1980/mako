//! Which § 42c / § 42b community a Marktlokation takes part in — the lookup
//! `GET /api/v1/sharing/participants/{malo_id}/allocation` resolves before it
//! allocates, against real PostgreSQL.

use edmd::domain::virtual_meter::VirtualMeterRule;
use metering::allocation::community::AllocationKey;

/// **Invariant: a MaLo is a participant only where it sources the rule's
/// tenant.**
///
/// The plant's MaLo is named in every participant's `sources`, so a match on
/// any source would make the plant a participant of its own community and
/// credit it an allocation. A MaLo two communities name is reported for both,
/// so the endpoint can refuse rather than pick one.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL + filesystem Iceberg warehouse)"]
async fn a_participant_is_found_by_its_own_malo_and_not_by_the_plants() {
    let (_repo, pool, _pg, _wh) = crate::meterstore_integration::setup().await;
    let tenant = "9910000000010";
    let melo = |n: u8| -> metering::MeloId {
        format!("DE00012345678900000000000000000{n:02}")
            .parse()
            .expect("a MeLo")
    };
    let malo = |id: &str| -> metering::MaloId { id.parse().expect("a MaLo") };
    let plant_malo = malo("51238696129");
    let tenant_a = malo("51238696012");
    let tenant_b = malo("51238696020");

    for (vid, tenant_melo, tenant_malo, plant) in [
        ("VIRT-A", melo(2), tenant_a, melo(1)),
        ("VIRT-B", melo(3), tenant_b, melo(1)),
        // The same MaLo in a second community.
        ("VIRT-A2", melo(2), tenant_a, melo(11)),
    ] {
        let rule = VirtualMeterRule::CommunityShare {
            members: None,
            additional_plants: vec![],
            plant,
            tenant: tenant_melo,
            key: AllocationKey::EqualShares,
            sources: [(plant, plant_malo), (tenant_melo, tenant_malo)]
                .into_iter()
                .collect(),
        };
        sqlx::query(
            "INSERT INTO virtual_meter_configs
               (virtual_malo_id, display_name, rule_type, rule_json, sparte, valid_from, tenant)
             VALUES ($1,$1,$2,$3,'STROM','2026-06-01',$4)",
        )
        .bind(vid)
        .bind(rule.kind())
        .bind(serde_json::to_value(&rule).expect("a rule serialises"))
        .bind(tenant)
        .execute(&pool)
        .await
        .expect("insert the rule");
    }

    let from = time::macros::datetime!(2026-07-01 00:00 UTC);
    let to = from + time::Duration::minutes(15);
    let of = |m| {
        let pool = pool.clone();
        async move {
            edmd::server::community_participations(&pool, tenant, &m, from, to)
                .await
                .expect("lookup")
        }
    };
    assert_eq!(of(tenant_b).await, vec![(melo(1), melo(3))]);
    assert_eq!(
        of(tenant_a).await,
        vec![(melo(1), melo(2)), (melo(11), melo(2))],
        "a MaLo in two communities is reported in both"
    );
    assert!(
        of(plant_malo).await.is_empty(),
        "the plant's MaLo is no participant"
    );
    assert!(
        edmd::server::community_participations(&pool, "9910000000099", &tenant_b, from, to)
            .await
            .expect("lookup")
            .is_empty(),
        "another tenant's rules are not this tenant's communities"
    );
}

/// A common gap or a common hourly grid cannot establish the credit for the requested quarters.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn all_sharing_reads_require_a_billable_electricity_value_for_every_quarter() {
    use crate::router_builds::{app, call, json_request};
    use axum::{
        body::Body,
        http::{Request, StatusCode},
    };
    use serde_json::json;
    const PLANT: &str = "DE0001234567890000000000000000001";
    const MEMBER: &str = "DE0001234567890000000000000000002";
    const PLANT_MALO: &str = "51238696129";
    const MEMBER_MALO: &str = "51238696012";

    let (app, pool, _pg) = app()
        .await
        .expect("sharing integration requires PostgreSQL");
    let rule = json!({"COMMUNITY_SHARE": {
        "plant": PLANT, "tenant": MEMBER, "key":{"kind":"EQUAL_SHARES"},
        "sources": {(PLANT): PLANT_MALO, (MEMBER): MEMBER_MALO},
    }});
    sqlx::query("INSERT INTO virtual_meter_configs
        (virtual_malo_id, display_name, rule_type, rule_json, sparte, valid_from, tenant)
        VALUES ('10001234558','Participant','COMMUNITY_SHARE',$1,'STROM','2026-06-01','stadtwerke-musterstadt')")
        .bind(rule).execute(&pool).await.expect("insert member");
    let community = format!("/api/v1/sharing/{PLANT}/allocation");
    let participant = format!("/api/v1/sharing/participants/{MEMBER_MALO}/allocation");
    let virtual_meter = "/api/v1/virtual/10001234558/lastgang";
    let get = |route: &str, bounds: &str| {
        call(
            app.clone(),
            Request::get(format!("{route}?{bounds}"))
                .body(Body::empty())
                .expect("GET"),
        )
    };
    let put = async |malo: &str,
                     melo: &str,
                     obis: &str,
                     start: &str,
                     end: &str,
                     kwh: &str,
                     quality: &str| {
        let body = json!({"sparte":"STROM","obis_code":obis,"reads":[{
            "melo_id":melo, "dtm_from":start, "dtm_to":end, "quantity_kwh":kwh, "quality":quality
        }]});
        let (status, reply) = call(
            app.clone(),
            json_request("POST", &format!("/api/v1/meter-reads/{malo}/bulk"), &body),
        )
        .await;
        assert!(status.is_success(), "{status} {reply}");
    };
    let (start, middle, last, end) = (
        "2026-07-01T00:00:00Z",
        "2026-07-01T00:15:00Z",
        "2026-07-01T00:30:00Z",
        "2026-07-01T00:45:00Z",
    );
    let bounds = format!("from={start}&to={end}");
    for (malo, melo, obis, kwh) in [
        (PLANT_MALO, PLANT, "1-0:2.29.0", "4"),
        (MEMBER_MALO, MEMBER, "1-0:1.29.0", "3"),
    ] {
        put(malo, melo, obis, start, middle, kwh, "MEASURED").await;
        put(malo, melo, obis, last, end, kwh, "MEASURED").await;
    }
    for route in [&community[..], &participant, virtual_meter] {
        let (status, error) = get(route, &bounds).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{route}: {error}");
        assert_eq!(error["code"], "sharing_quarter_unavailable", "{error}");
        assert_eq!(error["interval_from"], middle, "{error}");
        assert_eq!(error["melo_id"], PLANT, "{error}");
    }
    put(
        PLANT_MALO,
        PLANT,
        "1-0:2.29.0",
        middle,
        last,
        "0",
        "MEASURED",
    )
    .await;
    let (status, error) = get(&participant, &bounds).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{error}");
    assert_eq!(error["melo_id"], MEMBER, "{error}");
    assert_eq!(error["interval_from"], middle, "{error}");
    put(
        MEMBER_MALO,
        MEMBER,
        "1-0:1.29.0",
        middle,
        last,
        "2",
        "SUBSTITUTED",
    )
    .await;
    let (status, share) = get(&participant, &bounds).await;
    assert_eq!(status, StatusCode::OK, "{share}");
    assert_eq!(share["interval_count"], 3);
    let (status, bound) = get(&participant, &format!("{bounds}&community_id={PLANT}")).await;
    assert_eq!(status, StatusCode::OK, "{bound}");
    assert_eq!(bound, share);
    assert_eq!(
        get(&participant, &format!("{bounds}&community_id={MEMBER}"))
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(share["community_id"], PLANT);
    assert_eq!(
        share["allocated_kwh"]
            .as_str()
            .expect("credit")
            .parse::<rust_decimal::Decimal>()
            .unwrap(),
        rust_decimal::dec!(6)
    );
    assert_eq!(share["trace"]["from"], start);
    assert_eq!(share["trace"]["step_minutes"], 15);
    assert_eq!(share["trace"]["values"], json!(["3", "0", "3"]));
    let (status, grid) = get(&community, &bounds).await;
    assert_eq!(status, StatusCode::OK, "{grid}");
    assert_eq!(grid["production"][1]["quality"], "SUBSTITUTED");
    assert_eq!(grid["total_production_kwh"], share["total_production_kwh"]);
    let (status, draw) = get(virtual_meter, &bounds).await;
    assert_eq!(status, StatusCode::OK, "{draw}");
    assert_eq!(draw["interval_count"], 3, "{draw}");
    // The second plant can supply only the demand still open in the middle quarter.
    let second = "DE0001234567890000000000000000003";
    let second_malo = "51238696781";
    let agreements = json!([{"plant":second,"members":[MEMBER],"key":{"kind":"EQUAL_SHARES"}}]);
    sqlx::query("UPDATE virtual_meter_configs SET rule_json = jsonb_set(jsonb_set(rule_json,
        '{COMMUNITY_SHARE,additional_plants}', $1), ARRAY['COMMUNITY_SHARE','sources',$2], to_jsonb($3::text))
        WHERE tenant='stadtwerke-musterstadt' AND virtual_malo_id='10001234558'")
        .bind(agreements).bind(second).bind(second_malo).execute(&pool).await.unwrap();
    let (status, missing) = get(&participant, &bounds).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(missing["melo_id"], second);
    for (from, to) in [(start, middle), (middle, last), (last, end)] {
        put(second_malo, second, "1-0:2.29.0", from, to, "8", "MEASURED").await;
    }
    let (status, credited) = get(&participant, &bounds).await;
    assert_eq!(status, StatusCode::OK, "{credited}");
    assert_eq!(credited["trace"]["values"], json!(["3", "2", "3"]));
    assert_eq!(credited["allocated_kwh"], "8");
    let (status, community_doc) = get(&community, &bounds).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(community_doc["plant_order"], json!([PLANT, second]));
    assert_eq!(
        community_doc["production"][1]["plants"][second]["credits"][MEMBER]
            .as_str()
            .unwrap()
            .parse::<rust_decimal::Decimal>()
            .unwrap(),
        rust_decimal::Decimal::TWO
    );
    sqlx::query("UPDATE virtual_meter_configs SET rule_json = rule_json #- '{COMMUNITY_SHARE,additional_plants}'
        WHERE tenant='stadtwerke-musterstadt' AND virtual_malo_id='10001234558'").execute(&pool).await.unwrap();
    for (malo, melo, obis) in [
        (PLANT_MALO, PLANT, "1-0:2.29.0"),
        (MEMBER_MALO, MEMBER, "1-0:1.29.0"),
    ] {
        put(
            malo,
            melo,
            obis,
            "2026-07-02T00:00:00Z",
            "2026-07-02T01:00:00Z",
            "2",
            "MEASURED",
        )
        .await;
    }
    let (status, error) = get(
        &participant,
        "from=2026-07-02T00:00:00Z&to=2026-07-02T01:00:00Z",
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{error}");
    assert_eq!(error["interval_from"], "2026-07-02T00:00:00Z");
    for (malo, melo, obis, quality) in [
        (PLANT_MALO, PLANT, "1-0:2.29.0", "MEASURED"),
        (MEMBER_MALO, MEMBER, "1-0:1.29.0", "FAULTY"),
    ] {
        put(
            malo,
            melo,
            obis,
            "2026-07-03T00:00:00Z",
            "2026-07-03T00:15:00Z",
            "2",
            quality,
        )
        .await;
    }
    let (status, error) = get(
        &participant,
        "from=2026-07-03T00:00:00Z&to=2026-07-03T00:15:00Z",
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{error}");
    assert_eq!(error["code"], "sharing_quarter_unavailable");
    assert_eq!(error["melo_id"], MEMBER);
    // An aggregate and a sibling's named register under the same MaLo cannot
    // supply this participant or inflate its share once its own reading arrives.
    let start = "2026-07-04T00:00:00Z";
    let end = "2026-07-04T00:15:00Z";
    let bounds = format!("from={start}&to={end}");
    put(
        PLANT_MALO,
        PLANT,
        "1-0:2.29.0",
        start,
        end,
        "20",
        "MEASURED",
    )
    .await;
    put(
        MEMBER_MALO,
        "DE0001234567890000000000000000003",
        "1-0:1.29.0",
        start,
        end,
        "8",
        "MEASURED",
    )
    .await;
    let aggregate = json!({"sparte":"STROM","obis_code":"1-0:1.29.0","reads":[{
        "dtm_from":start, "dtm_to":end, "quantity_kwh":"12", "quality":"MEASURED"
    }]});
    let (status, reply) = call(
        app.clone(),
        json_request(
            "POST",
            &format!("/api/v1/meter-reads/{MEMBER_MALO}/bulk"),
            &aggregate,
        ),
    )
    .await;
    assert!(status.is_success(), "{reply}");
    let (status, error) = get(&participant, &bounds).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{error}");
    assert_eq!(error["code"], "sharing_quarter_unavailable");
    assert_eq!(error["melo_id"], MEMBER);
    put(
        MEMBER_MALO,
        MEMBER,
        "1-0:1.29.0",
        start,
        end,
        "3",
        "MEASURED",
    )
    .await;
    let (status, share) = get(&participant, &bounds).await;
    assert_eq!(status, StatusCode::OK, "{share}");
    assert_eq!(
        share["allocated_kwh"]
            .as_str()
            .unwrap()
            .parse::<rust_decimal::Decimal>()
            .unwrap(),
        rust_decimal::dec!(3)
    );
    let bounds = "from=2026-07-07T00:00:00Z&to=2026-07-07T00:15:00Z";
    let start = "2026-07-07T00:00:00Z";
    let end = "2026-07-07T00:15:00Z";
    put(
        PLANT_MALO,
        PLANT,
        "1-0:2.29.0",
        start,
        end,
        "-2",
        "MEASURED",
    )
    .await;
    let (status, reply) = call(app.clone(), json_request("POST", &format!("/api/v1/meter-reads/{MEMBER_MALO}/bulk"), &json!({
        "sparte":"STROM","reads":[{"melo_id":MEMBER, "dtm_from":start, "dtm_to":end, "quantity_kwh":"3", "quality":"MEASURED"}]
    }))).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    assert_eq!(reply["code"], "reading_refused");
    let (status, gap) = get(&participant, bounds).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{gap}");
    assert_eq!(gap["melo_id"], MEMBER);
    put(
        MEMBER_MALO,
        MEMBER,
        "1-0:1.29.0",
        start,
        end,
        "3",
        "MEASURED",
    )
    .await;
    for route in [&community[..], &participant] {
        let (status, data) = get(route, bounds).await;
        assert_eq!(status, StatusCode::OK, "{data}");
        assert_eq!(data["total_production_kwh"], "-2");
        assert_eq!(data["total_pool_kwh"], "0");
    }
    // A later off-grid plant reading cannot hide the participant's earlier gap.
    put(
        PLANT_MALO,
        PLANT,
        "1-0:2.29.0",
        "2026-07-05T00:00:00Z",
        "2026-07-05T00:15:00Z",
        "2",
        "MEASURED",
    )
    .await;
    put(
        PLANT_MALO,
        PLANT,
        "1-0:2.29.0",
        "2026-07-05T00:15:00Z",
        "2026-07-05T01:15:00Z",
        "8",
        "MEASURED",
    )
    .await;
    let (status, error) = get(
        &participant,
        "from=2026-07-05T00:00:00Z&to=2026-07-05T01:15:00Z",
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{error}");
    assert_eq!(error["interval_from"], "2026-07-05T00:00:00Z");
    assert_eq!(error["melo_id"], MEMBER);
    let (status, error) = get(
        &participant,
        "from=2026-07-01T00:00:01Z&to=2026-07-01T00:15:00Z",
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error["code"], "sharing_window_unaligned");
    assert_eq!(error["from"], "2026-07-01T00:00:01Z");
    assert_eq!(error["until"], "2026-07-01T00:15:00Z");
    assert_eq!(
        get(&participant, "as_of=2026-07-01T00:00:00Z").await.0,
        StatusCode::BAD_REQUEST
    );
    const SECOND: &str = "DE0001234567890000000000000000003";
    const SECOND_MALO: &str = "51238696020";
    let second = json!({"COMMUNITY_SHARE": {
        "plant": PLANT, "tenant": SECOND, "key":{"kind":"EQUAL_SHARES"},
        "sources": {(PLANT): PLANT_MALO, (SECOND): SECOND_MALO}
    }});
    sqlx::query(
        "INSERT INTO virtual_meter_configs
        (virtual_malo_id, rule_type, rule_json, sparte, valid_from, tenant)
        VALUES ('SECOND','COMMUNITY_SHARE',$1,'STROM','2026-07-08','stadtwerke-musterstadt')",
    )
    .bind(second)
    .execute(&pool)
    .await
    .unwrap();
    for (day, first, available, missing) in [
        ("2026-07-08", MEMBER_MALO, MEMBER, SECOND),
        ("2026-07-09", SECOND_MALO, SECOND, MEMBER),
    ] {
        let start = format!("{day}T00:00:00Z");
        let mid = format!("{day}T00:15:00Z");
        let end = format!("{day}T00:30:00Z");
        put(
            PLANT_MALO,
            PLANT,
            "1-0:2.29.0",
            &start,
            &mid,
            "4",
            "MEASURED",
        )
        .await;
        put(
            first,
            available,
            "1-0:1.29.0",
            &start,
            &mid,
            "2",
            "MEASURED",
        )
        .await;
        let (status, error) = get(&community, &format!("from={start}&to={end}")).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{error}");
        assert_eq!(error["interval_from"], start);
        assert_eq!(error["melo_id"], missing);
    }
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_sharing_rule_applies_on_its_berlin_days_and_keeps_its_recorded_terms() {
    use crate::router_builds::{app, call, json_request};
    use axum::{
        body::Body,
        http::{Request, StatusCode},
    };
    use serde_json::json;
    const PLANT: &str = "DE0001234567890000000000000000001";
    const MEMBER: &str = "DE0001234567890000000000000000002";
    const NEXT: &str = "DE0001234567890000000000000000003";
    let (app, pool, _pg) = app()
        .await
        .expect("sharing integration requires PostgreSQL");
    let rule = |melo: &str, malo: &str| {
        json!({"COMMUNITY_SHARE": {
            "plant":PLANT,"tenant":melo,"key":{"kind":"EQUAL_SHARES"},
            "sources":{(PLANT):"51238696129",(melo):malo}
        }})
    };
    let member = rule(MEMBER, "51238696012");
    let next = rule(NEXT, "51238696020");
    sqlx::query("INSERT INTO virtual_meter_configs
        (virtual_malo_id, rule_type, rule_json, sparte, valid_from, valid_to, tenant) VALUES
        ('10001234558','COMMUNITY_SHARE',$1,'STROM','2026-07-01','2026-07-01','stadtwerke-musterstadt'),
        ('NEXT','COMMUNITY_SHARE',$2,'STROM','2026-07-02',NULL,'stadtwerke-musterstadt')")
        .bind(&member).bind(&next).execute(&pool).await.expect("meter rules");
    let get = |route: &str, bounds: &str| {
        call(
            app.clone(),
            Request::get(format!("{route}?{bounds}"))
                .body(Body::empty())
                .expect("GET"),
        )
    };
    let community = format!("/api/v1/sharing/{PLANT}/allocation");
    let member_route = "/api/v1/sharing/participants/51238696012/allocation";
    let virtual_route = "/api/v1/virtual/10001234558/lastgang";
    let before = "from=2026-07-01T21:45:00Z&to=2026-07-01T22:00:00Z";
    let across = "from=2026-07-01T21:45:00Z&to=2026-07-01T22:15:00Z";
    let after = "from=2026-07-01T22:00:00Z&to=2026-07-01T22:15:00Z";
    for (malo, melo, obis, kwh) in [
        ("51238696129", PLANT, "1-0:2.29.0", "4"),
        ("51238696012", MEMBER, "1-0:1.29.0", "3"),
    ] {
        let body = json!({"sparte":"STROM","obis_code":obis,"reads":[{
            "melo_id":melo,"dtm_from":"2026-07-01T21:45:00Z","dtm_to":"2026-07-01T22:00:00Z",
            "quantity_kwh":kwh,"quality":"MEASURED"
        }]});
        let (status, reply) = call(
            app.clone(),
            json_request("POST", &format!("/api/v1/meter-reads/{malo}/bulk"), &body),
        )
        .await;
        assert!(status.is_success(), "{reply}");
    }
    let (status, roster) = get(&community, before).await;
    assert_eq!(status, StatusCode::OK, "{roster}");
    let members = roster["participants"]
        .as_array()
        .expect("allocation participants");
    assert_eq!(members.len(), 1);
    assert_eq!(members[0]["tenant_melo_id"], MEMBER);
    assert_eq!(
        members[0]["allocated_kwh"]
            .as_str()
            .unwrap()
            .parse::<rust_decimal::Decimal>()
            .unwrap(),
        rust_decimal::dec!(3)
    );
    for route in [community.as_str(), member_route, virtual_route] {
        let (status, response) = get(route, before).await;
        assert_eq!(status, StatusCode::OK, "{response}");
        let (status, problem) = get(route, across).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{problem}");
        assert_eq!(problem["code"], "sharing_roster_changes");
    }
    assert_eq!(get(member_route, after).await.0, StatusCode::NOT_FOUND);
    assert_eq!(get(virtual_route, after).await.0, StatusCode::NOT_FOUND);
    let mut post =
        json!({"virtual_malo_id":"10001234558","display_name":"Participant","rule_json":member});
    let write =
        |body: &serde_json::Value| call(app.clone(), json_request("POST", "/api/v1/virtual", body));
    assert_eq!(write(&post).await.0, StatusCode::CREATED);
    post["display_name"] = json!("Apartment 2");
    assert_eq!(write(&post).await.0, StatusCode::CREATED);
    let (status, problem) = call(
        app.clone(),
        Request::delete("/api/v1/virtual/10001234558")
            .body(Body::empty())
            .expect("DELETE"),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{problem}");
    assert_eq!(problem["code"], "sharing_rule_conflict");
    post["rule_json"]["COMMUNITY_SHARE"]["key"] = json!({"kind":"PROPORTIONAL"});
    let (status, problem) = write(&post).await;
    assert_eq!(status, StatusCode::CONFLICT, "{problem}");
    assert_eq!(problem["code"], "sharing_rule_conflict");
    let (stored, label, end): (serde_json::Value,String,time::Date) = sqlx::query_as(
        "SELECT rule_json,display_name,valid_to FROM virtual_meter_configs WHERE virtual_malo_id='10001234558' AND tenant='stadtwerke-musterstadt'")
        .fetch_one(&pool).await.expect("rule and dates persist");
    assert_eq!(stored, member);
    assert_eq!(label, "Apartment 2");
    assert_eq!(end, time::macros::date!(2026 - 07 - 01));
    // Commissioning an agreed historic start is explicit. Its recorded start
    // cannot be moved by a replay or a later amendment.
    let today: time::Date = sqlx::query_scalar("SELECT heute()")
        .fetch_one(&pool)
        .await
        .unwrap();
    let first = today - time::Duration::days(40);
    let mut terms = json!({"virtual_malo_id":"RENEWAL","display_name":"Renewal",
        "valid_from":first.to_string(),"rule_json":next});
    assert_eq!(write(&terms).await.0, StatusCode::CREATED);
    terms["valid_from"] = json!(today.to_string());
    assert_eq!(write(&terms).await.0, StatusCode::CONFLICT);
    terms["valid_from"] = json!(first.to_string());
    terms["valid_to"] = json!((today - time::Duration::days(1)).to_string());
    assert_eq!(write(&terms).await.0, StatusCode::CONFLICT);
    terms["valid_to"] = json!(today.to_string());
    assert_eq!(
        write(&terms).await.0,
        StatusCode::CREATED,
        "an open agreement may be closed today"
    );
    assert_eq!(write(&terms).await.0, StatusCode::CREATED, "replay");
    terms["valid_to"] = json!((today + time::Duration::days(1)).to_string());
    assert_eq!(write(&terms).await.0, StatusCode::CONFLICT);
    terms["virtual_malo_id"] = json!("SUCCESSOR");
    terms["valid_from"] = json!((today + time::Duration::days(1)).to_string());
    terms.as_object_mut().unwrap().remove("valid_to");
    terms["rule_json"]["COMMUNITY_SHARE"]["key"] = json!({"kind":"PROPORTIONAL"});
    assert_eq!(
        write(&terms).await.0,
        StatusCode::CREATED,
        "the following agreement has its own identity"
    );
}

/// Erasure removes the participant but cannot turn the surviving roster into evidence of a larger historic credit.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn erasure_preserves_only_unavailable_dates_and_retires_a_key_naming_the_subject() {
    use crate::router_builds::{app, call, json_request};
    use axum::{
        body::Body,
        http::{Request, StatusCode},
    };
    use serde_json::json;
    const ERASED: &str = "51238696012";
    const OTHER: &str = "51238696020";
    const REMOVED_MELO: &str = "DE0001234567890000000000000000002";
    const OTHER_MELO: &str = "DE0001234567890000000000000000003";
    const PLANTS: [&str; 4] = [
        "DE0001234567890000000000000000001",
        "DE0001234567890000000000000000011",
        "DE0001234567890000000000000000021",
        "DE0001234567890000000000000000031",
    ];
    let (app, pool, _pg) = app()
        .await
        .expect("sharing integration requires PostgreSQL");
    let today: time::Date = sqlx::query_scalar("SELECT heute()")
        .fetch_one(&pool)
        .await
        .unwrap();
    // A recently active member and its earlier, continuing peer on each plant.
    for (index, plant) in PLANTS.iter().copied().enumerate() {
        let key = match index {
            0 => json!({"kind":"EQUAL_SHARES"}),
            1 => json!({"kind":"CONSTANT","fractions":{(REMOVED_MELO):"0.4",(OTHER_MELO):"0.6"}}),
            _ => json!({"kind":"CASCADING","weights":{(REMOVED_MELO):"4",(OTHER_MELO):"6"}}),
        };
        for (malo, melo, age) in [(ERASED, REMOVED_MELO, 2), (OTHER, OTHER_MELO, 8)] {
            // The last plant has a stray key naming a member registered elsewhere.
            if index == 3 && malo == ERASED {
                continue;
            }
            let mut rule = json!({"COMMUNITY_SHARE":{"plant":plant,"tenant":melo,"key":key,
               "sources":{(plant):"51238696129",(melo):malo}}});
            if index == 3 {
                rule["COMMUNITY_SHARE"]["key"] = json!({"kind":"EQUAL_SHARES"});
                rule["COMMUNITY_SHARE"]["additional_plants"] =
                    json!([{"plant":PLANTS[0],"members":[REMOVED_MELO,OTHER_MELO],"key":key}]);
            }
            sqlx::query("INSERT INTO virtual_meter_configs (virtual_malo_id, rule_type, rule_json, sparte, valid_from, tenant)
                        VALUES ($1,'COMMUNITY_SHARE',$2,'STROM',$3,'stadtwerke-musterstadt')")
              .bind(format!("{index}-{malo}")).bind(rule)
              .bind(today-time::Duration::days(age)).execute(&pool).await.unwrap();
        }
    }
    sqlx::query("INSERT INTO virtual_meter_configs (virtual_malo_id, rule_type, rule_json, sparte, valid_from, tenant)
                 SELECT virtual_malo_id, rule_type, rule_json, sparte, valid_from, 'unrelated-tenant'
                 FROM virtual_meter_configs WHERE tenant='stadtwerke-musterstadt'")
        .execute(&pool).await.unwrap();
    let request = |malo: &str, body: serde_json::Value| {
        call(
            app.clone(),
            json_request("DELETE", &format!("/api/v1/gdpr/erasure/{malo}"), &body),
        )
    };
    let erase = || request(ERASED, json!({"reason":"integration"}));
    let forged = request(
        ERASED,
        json!({"reason":"integration","authorized_by":"someone-else"}),
    )
    .await;
    assert_eq!(forged.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        request("51238696782", json!({"reason":"integration"}))
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM gdpr_deletions")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 0);
    sqlx::query("ALTER TABLE virtual_meter_configs ADD CONSTRAINT fixture_keep_dates_empty CHECK (sharing_unavailable = '{}'::datemultirange)")
        .execute(&pool).await.unwrap();
    assert_eq!(erase().await.0, StatusCode::INTERNAL_SERVER_ERROR);
    let retained: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM virtual_meter_configs WHERE tenant='stadtwerke-musterstadt'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(retained, 7, "failed guard rolls back the erasure");
    sqlx::query("ALTER TABLE virtual_meter_configs DROP CONSTRAINT fixture_keep_dates_empty")
        .execute(&pool)
        .await
        .unwrap();
    let (status, report) = erase().await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert_eq!(erase().await.0, StatusCode::OK, "replay keeps the guard");
    let actor: String = sqlx::query_scalar(
        "SELECT authorized_by FROM gdpr_deletions WHERE tenant='stadtwerke-musterstadt' AND malo_id=$1"
    ).bind(ERASED).fetch_one(&pool).await.unwrap();
    assert_eq!(actor, "dev-admin");
    let survivor_count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM virtual_meter_configs WHERE tenant='stadtwerke-musterstadt'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(survivor_count, 4);
    let unrelated: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM virtual_meter_configs
         WHERE tenant='unrelated-tenant' AND sharing_unavailable = datemultirange()",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        unrelated, 7,
        "identical identifiers in another tenant remain independent"
    );
    let leaked: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM virtual_meter_configs WHERE tenant='stadtwerke-musterstadt'
          AND (rule_json::text LIKE '%' || $1 || '%' OR rule_json::text LIKE '%' || $2 || '%'))",
    )
    .bind(ERASED)
    .bind(REMOVED_MELO)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(
        !leaked,
        "neither the MaLo nor the MeLo survives in peer rule documents"
    );
    let next_day = today + time::Duration::days(1);
    for (malo, melo, obis, kwh) in [
        ("51238696129", PLANTS[0], "1-0:2.29.0", "4"),
        (OTHER, OTHER_MELO, "1-0:1.29.0", "3"),
    ] {
        let body = json!({"sparte":"STROM", "obis_code":obis, "reads":[{
            "melo_id":melo, "dtm_from":format!("{next_day}T12:00:00Z"), "dtm_to":format!("{next_day}T12:15:00Z"),
            "quantity_kwh":kwh,"quality":"MEASURED"
        }]});
        let (status, reply) = call(
            app.clone(),
            json_request("POST", &format!("/api/v1/meter-reads/{malo}/bulk"), &body),
        )
        .await;
        assert!(status.is_success(), "{reply}");
    }
    for (index, plant) in PLANTS.iter().enumerate() {
        for (days, blocked) in [(-5, index > 0), (-2, true), (0, true), (1, index > 0)] {
            let day = today + time::Duration::days(days);
            let url = format!(
                "/api/v1/sharing/{plant}/allocation?from={day}T12:00:00Z&to={day}T12:15:00Z"
            );
            let (status, body) =
                call(app.clone(), Request::get(url).body(Body::empty()).unwrap()).await;
            if day == next_day && index == 0 {
                assert_eq!(status, StatusCode::OK, "{body}");
                let members = body["participants"].as_array().expect("resumed allocation");
                assert_eq!(members.len(), 1);
                assert_eq!(members[0]["tenant_melo_id"], OTHER_MELO);
                assert_eq!(
                    members[0]["allocated_kwh"]
                        .as_str()
                        .unwrap()
                        .parse::<rust_decimal::Decimal>()
                        .unwrap(),
                    rust_decimal::dec!(3)
                );
                continue;
            }
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
            assert_eq!(
                body["code"],
                if blocked {
                    "sharing_roster_unavailable"
                } else {
                    "sharing_quarter_unavailable"
                },
                "{index} {day} {body}"
            );
            assert!(!body.to_string().contains(REMOVED_MELO));
        }
    }

    let get = |path: String| call(app.clone(), Request::get(path).body(Body::empty()).unwrap());
    let write =
        |body: &serde_json::Value| call(app.clone(), json_request("POST", "/api/v1/virtual", body));
    let retired = format!("/api/v1/virtual/1-{OTHER}");
    let (status, stored) = get(retired.clone()).await;
    assert_eq!(status, StatusCode::OK, "{stored}");
    assert_eq!(
        stored["valid_from"],
        (today - time::Duration::days(8)).to_string()
    );
    assert_eq!(stored.get("valid_to"), Some(&serde_json::Value::Null));
    assert_eq!(
        stored["rule_json"]["COMMUNITY_SHARE"]["key"]["fractions"],
        json!({(OTHER_MELO):"0.6"})
    );
    let mut agreement = json!({"virtual_malo_id":stored["virtual_malo_id"], "display_name":stored["display_name"],
        "legal_basis":stored["legal_basis"],"sparte":stored["sparte"],"rule_json":stored["rule_json"],
        "valid_from":stored["valid_from"], "valid_to":today.to_string()});
    let (status, reply) = write(&agreement).await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    assert_eq!(get(retired).await.1["valid_to"], today.to_string());

    agreement["virtual_malo_id"] = json!("SUCCESSOR");
    agreement["valid_from"] = json!(next_day.to_string());
    agreement["valid_to"] = serde_json::Value::Null;
    agreement["rule_json"]["COMMUNITY_SHARE"]["key"]["fractions"] = json!({(OTHER_MELO):"1"});
    let (status, reply) = write(&agreement).await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    let plant = PLANTS[1];
    let production = json!({"sparte":"STROM", "obis_code":"1-0:2.29.0","reads":[{
        "melo_id":plant,"dtm_from":format!("{next_day}T12:00:00Z"),"dtm_to":format!("{next_day}T12:15:00Z"),
        "quantity_kwh":"4","quality":"MEASURED"
    }]});
    let (status, reply) = call(
        app.clone(),
        json_request("POST", "/api/v1/meter-reads/51238696129/bulk", &production),
    )
    .await;
    assert!(status.is_success(), "{reply}");
    let allocation = |day: time::Date| {
        get(format!(
            "/api/v1/sharing/{plant}/allocation?from={day}T12:00:00Z&to={day}T12:15:00Z"
        ))
    };
    let (status, previous) = allocation(today).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{previous}");
    assert_eq!(previous["code"], "sharing_roster_unavailable");
    let (status, successor) = allocation(next_day).await;
    assert_eq!(status, StatusCode::OK, "{successor}");
    let members = successor["participants"]
        .as_array()
        .expect("successor participants");
    assert_eq!(members.len(), 1);
    assert_eq!(members[0]["virtual_malo_id"], "SUCCESSOR");
    assert_eq!(
        members[0]["allocated_kwh"]
            .as_str()
            .unwrap()
            .parse::<rust_decimal::Decimal>()
            .unwrap(),
        rust_decimal::dec!(3)
    );
}
