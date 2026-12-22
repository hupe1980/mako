//! The participant credit and the community balance must cover the same Berlin day.

use crate::router_builds::{app, call, json_request};
use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use rust_decimal::Decimal;
use serde_json::{Value, json};
use std::collections::HashMap;
use time::{Duration, OffsetDateTime, format_description::well_known::Rfc3339, macros::datetime};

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

/// The § 42c months metering publishes, computed by an independent generator:
/// two plants in contract order, surplus, truncation, a clamped reading, the
/// 25-hour and the 23-hour day, and one corrected delivery. Stored readings
/// must reproduce every credit, every residual and every member's
/// supplementary supply, before and after the correction.
///
/// `tests/fixtures/sharing-month.json` is metering 0.39's
/// `tests/fixtures/sharing/month.json`, unchanged.
#[tokio::test]
#[ignore = "requires Docker (PostgreSQL and filesystem Iceberg warehouse)"]
async fn the_published_sharing_months_are_reproduced() {
    let shared: Value = serde_json::from_str(include_str!("../fixtures/sharing-month.json"))
        .expect("the fixture is JSON");
    let (app, pool, _pg) = app().await.expect("sharing requires PostgreSQL");
    let malos: HashMap<&str, &str> = shared["plants"]
        .as_array()
        .unwrap()
        .iter()
        .map(|plant| plant["melo"].as_str().unwrap())
        .chain(texts(&shared["members"]))
        .zip([
            "51238696129",
            "51238696137",
            "51238696145",
            "51238696153",
            "51238696161",
        ])
        .collect();
    let key = |plant: &Value| {
        let mut key = plant["key"].clone();
        let kind = key.as_object_mut().unwrap().remove("type").unwrap();
        key["kind"] = kind;
        key
    };
    let (first, second) = (&shared["plants"][0], &shared["plants"][1]);
    for (index, member) in texts(&shared["members"]).enumerate() {
        let sources: HashMap<_, _> = texts(&first["melo"])
            .chain(texts(&second["melo"]))
            .chain([member])
            .map(|melo| (melo, malos[melo]))
            .collect();
        let rule = json!({"COMMUNITY_SHARE":{
            "plant":first["melo"],"tenant":member,"key":key(first),"members":first["members"],
            "additional_plants":[{"plant":second["melo"],"members":second["members"],"key":key(second)}],
            "sources":sources
        }});
        sqlx::query(
            "INSERT INTO virtual_meter_configs
            (virtual_malo_id, rule_type, rule_json, sparte, valid_from, tenant)
            VALUES ($1,'COMMUNITY_SHARE',$2,'STROM','2026-10-01','stadtwerke-musterstadt')",
        )
        .bind(format!("MEMBER{index}"))
        .bind(rule)
        .execute(&pool)
        .await
        .unwrap();
    }

    for month in shared["months"].as_array().unwrap() {
        let from = OffsetDateTime::parse(month["from"].as_str().unwrap(), &Rfc3339).unwrap();
        let window = format!(
            "from={}&to={}",
            month["from"].as_str().unwrap(),
            month["to"].as_str().unwrap()
        );
        let deliver = async |melo: &str, obis: &str, start: usize, values: &[&str]| {
            let reads: Vec<_> = values
                .iter()
                .enumerate()
                .map(|(i, kwh)| {
                    let at = from + Duration::minutes(15 * i64::try_from(start + i).unwrap());
                    json!({"melo_id":melo,"dtm_from":at.format(&Rfc3339).unwrap(),
                    "dtm_to":(at+Duration::minutes(15)).format(&Rfc3339).unwrap(),
                    "quantity_kwh":kwh,"quality":"MEASURED"})
                })
                .collect();
            let body = json!({"sparte":"STROM","obis_code":obis,"reads":reads});
            let route = format!("/api/v1/meter-reads/{}/bulk", malos[melo]);
            let (status, reply) = call(app.clone(), json_request("POST", &route, &body)).await;
            assert!(status.is_success(), "{melo}: {status} {reply}");
        };
        let erste = month["first_delivery"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let mut lieferungen = Vec::new();
        for (series, obis) in [("generation", "1-0:2.29.0"), ("consumption", "1-0:1.29.0")] {
            for (melo, values) in month[series].as_object().unwrap() {
                let mut values: Vec<_> = texts(values).collect();
                for part in erste.iter().filter(|part| part["member"] == melo.as_str()) {
                    let at = usize::try_from(part["index"].as_u64().unwrap()).unwrap();
                    for (offset, value) in texts(&part["values"]).enumerate() {
                        values[at + offset] = value;
                    }
                }
                lieferungen.push((melo, obis, values));
            }
        }
        futures::future::join_all(
            lieferungen
                .iter()
                .map(|(melo, obis, values)| deliver(melo, obis, 0, values)),
        )
        .await;
        if !erste.is_empty() {
            assert_month(&app, first, &window, &malos, &month["expected_first"]).await;
            for part in &erste {
                let member = part["member"].as_str().unwrap();
                let at = usize::try_from(part["index"].as_u64().unwrap()).unwrap();
                let count = part["values"].as_array().unwrap().len();
                let corrected: Vec<_> = texts(&month["consumption"][member])
                    .skip(at)
                    .take(count)
                    .collect();
                deliver(member, "1-0:1.29.0", at, &corrected).await;
            }
        }
        assert_month(&app, first, &window, &malos, &month["expected"]).await;
    }
}

/// Every text of a JSON array, or the text itself.
fn texts(value: &Value) -> impl Iterator<Item = &str> {
    value
        .as_array()
        .map_or(std::slice::from_ref(value), Vec::as_slice)
        .iter()
        .map(|v| v.as_str().expect("a text"))
}

async fn assert_month(
    app: &axum::Router,
    plant: &Value,
    window: &str,
    malos: &HashMap<&str, &str>,
    expected: &Value,
) {
    let kwh = |value: &Value| {
        value
            .as_str()
            .unwrap_or_else(|| panic!("no figure: {value}"))
            .parse::<Decimal>()
            .unwrap()
    };
    let get = async |route: String| {
        let (status, body) = call(
            app.clone(),
            Request::get(&route).body(Body::empty()).unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{route}: {body}");
        body
    };
    let community = get(format!(
        "/api/v1/sharing/{}/allocation?{window}",
        plant["melo"].as_str().unwrap()
    ))
    .await;
    for (ours, theirs) in [
        ("total_pool_kwh", "pool"),
        ("total_allocated_kwh", "allocated"),
        ("unallocated_kwh", "residual"),
    ] {
        assert_eq!(kwh(&community[ours]), kwh(&expected[theirs]), "{theirs}");
    }
    for (melo, plant) in expected["plants"].as_object().unwrap() {
        let summe = |feld: &dyn Fn(&Value) -> Decimal| -> Decimal {
            community["production"]
                .as_array()
                .unwrap()
                .iter()
                .map(|quarter| feld(&quarter["plants"][melo]))
                .sum()
        };
        for feld in ["generation", "pool", "allocated", "residual"] {
            assert_eq!(
                summe(&|p| kwh(&p[feld])),
                kwh(&plant[feld]),
                "{melo} {feld}"
            );
        }
        for (member, credit) in plant["credits"].as_object().unwrap() {
            let credited = summe(&|p| kwh(&p["credits"][member]));
            assert_eq!(credited, kwh(credit), "{melo} -> {member}");
        }
    }
    futures::future::join_all(expected["members"].as_object().unwrap().iter().map(
        async |(melo, member)| {
            let document = get(format!(
                "/api/v1/sharing/participants/{}/allocation?{window}",
                malos[melo.as_str()]
            ))
            .await;
            for (ours, theirs) in [
                ("consumption_kwh", "demand"),
                ("allocated_kwh", "allocated"),
                ("net_grid_draw_kwh", "supplementary_supply"),
            ] {
                assert_eq!(
                    kwh(&document[ours]),
                    kwh(&member[theirs]),
                    "{melo} {theirs}"
                );
            }
        },
    ))
    .await;
}
