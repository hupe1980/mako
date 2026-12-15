//! The participant credit and the community balance must cover the same Berlin day.

use crate::router_builds::{app, call, json_request};
use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use serde_json::json;
use time::{Duration, format_description::well_known::Rfc3339, macros::datetime};

const PLANT: &str = "DE0001234567890000000000000000001";
const MEMBER: &str = "DE0001234567890000000000000000002";
const PLANT_MALO: &str = "51238696129";
const MEMBER_MALO: &str = "51238696012";

#[tokio::test]
#[ignore = "requires Docker (PostgreSQL and filesystem Iceberg warehouse)"]
async fn both_balances_cover_short_and_long_days_and_refuse_partial_quarters() {
    let (app, pool, _pg) = app().await.expect("sharing requires PostgreSQL");
    let rule = json!({"COMMUNITY_SHARE":{
        "plant":PLANT,"tenant":MEMBER,"key":{"kind":"EQUAL_SHARES"},
        "sources":{(PLANT):PLANT_MALO,(MEMBER):MEMBER_MALO}
    }});
    sqlx::query(
        "INSERT INTO virtual_meter_configs
        (virtual_malo_id, rule_type, rule_json, sparte, valid_from, tenant)
        VALUES ('10001234558','COMMUNITY_SHARE',$1,'STROM','2026-03-29','stadtwerke-musterstadt')",
    )
    .bind(rule)
    .execute(&pool)
    .await
    .unwrap();
    let community = format!("/api/v1/sharing/{PLANT}/allocation");
    let participant = format!("/api/v1/sharing/participants/{MEMBER_MALO}/allocation");
    let read = |route: &str, from: &str, to: &str| {
        call(
            app.clone(),
            Request::get(format!("{route}?from={from}&to={to}"))
                .body(Body::empty())
                .unwrap(),
        )
    };
    for (from, to) in [
        ("2026-03-28T23:00:00.001Z", "2026-03-29T22:00:00Z"),
        ("2026-10-24T22:00:00Z", "2026-10-25T22:59:59Z"),
    ] {
        for route in [
            community.as_str(),
            participant.as_str(),
            "/api/v1/virtual/10001234558/lastgang",
        ] {
            let (status, error) = read(route, from, to).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{route} {error}");
            assert_eq!(error["code"], "sharing_window_unaligned");
            assert_eq!(error["from"], from);
            assert_eq!(error["until"], to);
        }
    }

    for (from, to, count) in [
        (
            datetime!(2026-03-28 23:00 UTC),
            datetime!(2026-03-29 22:00 UTC),
            92,
        ),
        (
            datetime!(2026-10-24 22:00 UTC),
            datetime!(2026-10-25 23:00 UTC),
            100,
        ),
    ] {
        for (malo, melo, obis, amount) in [
            (PLANT_MALO, PLANT, "1-0:2.29.0", "4"),
            (MEMBER_MALO, MEMBER, "1-0:1.29.0", "3"),
        ] {
            let reads: Vec<_> = (0..count)
                .map(|i| {
                    let at = from + Duration::minutes(i * 15);
                    json!({"melo_id":melo,"dtm_from":at.format(&Rfc3339).unwrap(),
                    "dtm_to":(at+Duration::minutes(15)).format(&Rfc3339).unwrap(),
                    "quantity_kwh":if i==0 && melo==PLANT {"-2"}else{amount},"quality":"MEASURED"})
                })
                .collect();
            let body = json!({"sparte":"STROM","obis_code":obis,"reads":reads});
            let (status, data) = call(
                app.clone(),
                json_request("POST", &format!("/api/v1/meter-reads/{malo}/bulk"), &body),
            )
            .await;
            assert!(status.is_success(), "{status} {data}");
        }
        let start = from.format(&Rfc3339).unwrap();
        let end = to.format(&Rfc3339).unwrap();
        let (status, member) = read(&participant, &start, &end).await;
        assert_eq!(status, StatusCode::OK, "{member}");
        let (status, group) = read(&community, &start, &end).await;
        assert_eq!(status, StatusCode::OK, "{group}");
        assert_eq!(member["interval_count"], count);
        assert_eq!(
            member["trace"]["values"].as_array().unwrap().len(),
            count as usize
        );
        assert_eq!(
            group["production"].as_array().unwrap().len(),
            count as usize
        );
        for (key, expected) in [
            ("total_production_kwh", (count - 1) * 4 - 2),
            ("total_pool_kwh", (count - 1) * 4),
            ("total_allocated_kwh", (count - 1) * 3),
            ("unallocated_kwh", count - 1),
        ] {
            assert_eq!(
                group[key]
                    .as_str()
                    .unwrap()
                    .parse::<rust_decimal::Decimal>()
                    .unwrap(),
                expected.into(),
                "{key}"
            );
            assert_eq!(member[key], group[key], "{key}");
        }
        assert_eq!(
            member["allocated_kwh"],
            group["participants"][0]["allocated_kwh"]
        );
        assert_eq!(
            member["consumption_kwh"]
                .as_str()
                .unwrap()
                .parse::<rust_decimal::Decimal>()
                .unwrap(),
            (count * 3).into()
        );
        assert_eq!(
            member["net_grid_draw_kwh"]
                .as_str()
                .unwrap()
                .parse::<rust_decimal::Decimal>()
                .unwrap(),
            3.into()
        );
    }
}
