//! Consumer test compiled in the pinned esales checkout by just check-esales.
use axum::{body::Body, http::Request};
use customerd::api::events::notice_event;
use esales_lead::retention::ContractEvent;
use esales_service::{
    config::InboxSender,
    inbox::{self, Accepts, Contract},
    profiles::{OrderOutcome, ProductLifecycle, ProductNotice},
};
mod common;
use serde_json::Value;

#[tokio::test]
async fn signed_mako_deliveries() {
    let key = common::EVENT_SECRET;
    let app = common::router(common::state().await);
    let mut cases = std::collections::BTreeSet::new();
    let senders = [InboxSender {
        name: "mako".into(),
        secrets: vec![key.to_string().into()],
        contracts: [
            Accepts::Order,
            Accepts::ProductLifecycle,
            Accepts::Erasure,
            Accepts::ProductNotice,
        ]
        .into_iter()
        .collect(),
    }];
    let mut counts = std::collections::BTreeMap::new();
    for file in std::fs::read_dir(std::env::var("MAKO_SALES_FIXTURES").unwrap()).unwrap() {
        let row: Value =
            serde_json::from_slice(&std::fs::read(file.unwrap().path()).unwrap()).unwrap();
        let body = row["body"].as_str().unwrap().as_bytes();
        let headers: Vec<(String, String)> =
            serde_json::from_value(row["headers"].clone()).unwrap();
        let event: Value = serde_json::from_slice(body).unwrap();
        let id = event["id"].as_str().unwrap();
        let data = &event["data"];
        let profile = data["profile"].as_str().unwrap();
        let now = common::TODAY.midnight().assume_utc().unix_timestamp();
        for attempt in 0..2 {
            let mut request =
                Request::post("/events").header("content-type", "application/cloudevents+json");
            for (name, value) in &headers {
                request = request.header(name, value);
            }
            let req = request.body(Body::from(body.to_vec())).unwrap();
            if attempt == 0 {
                let mut changed = body.to_vec();
                changed.push(b' ');
                assert!(inbox::authenticate(&senders, req.headers(), &changed, now).is_err());
            }
            let sender = inbox::authenticate(&senders, req.headers(), body, now + attempt).unwrap();
            let verified = inbox::admit(sender, body).unwrap_or_else(|e| panic!("{id}: {e}"));
            match (profile, verified.contract()) {
                ("order@1", Contract::Order) => {
                    verified.data_as::<OrderOutcome>().unwrap();
                    if data["items"].as_array().unwrap().len() == 2 && data["state"] == "partial" {
                        cases.insert("partial");
                    }
                }
                ("product-lifecycle@1", Contract::ProductLifecycle) => {
                    verified.data_as::<ProductLifecycle>().unwrap();
                }
                ("erasure@1", Contract::Erasure) => {}
                ("product-notice@1", Contract::ProductNotice) => {
                    let notice = verified.data_as::<ProductNotice>().unwrap();
                    let actual = notice_event(&verified, &notice).unwrap();
                    let day = notice.effective.date;
                    let expected = match data["notice"].as_str().unwrap() {
                        "price-change" => ContractEvent::Preisaenderung {
                            effective: day,
                            pass_through_only: data["pass_through"]
                                .as_array()
                                .is_some_and(|a| !a.is_empty()),
                        },
                        "term-ends" => ContractEvent::Ablauf { ends: day },
                        "renewed" => ContractEvent::Autoerneuerung { at: day },
                        other => panic!("unexpected notice {other}"),
                    };
                    assert_eq!(actual, expected);
                    let before = common::emitted(esales_events::retention::DUE).await.len();
                    let (status, result) = common::send(&app, req).await;
                    assert_eq!(status, 200, "{id}: {result}");
                    let after = common::emitted(esales_events::retention::DUE).await.len();
                    if attempt == 1 {
                        assert_eq!(result["outcome"], "duplicate", "{result}");
                        assert_eq!(before, after);
                    } else if data["notice"] == "price-change" {
                        if data["pass_through"] == serde_json::json!(["vat-rate"]) {
                            cases.insert("vat");
                            assert_eq!(after, before);
                        } else {
                            cases.insert("price");
                            assert_eq!(after, before + 1);
                        }
                    } else {
                        cases.insert(if data["notice"] == "renewed" {
                            "renewed"
                        } else {
                            "term-ends"
                        });
                    }
                }
                wrong => panic!("wrong route: {wrong:?}"),
            }
        }
        *counts.entry(profile.to_owned()).or_insert(0) += 1;
    }
    eprintln!("{counts:?}");
    assert_eq!(counts.len(), 4);
    assert_eq!(
        cases,
        ["partial", "vat", "price", "renewed", "term-ends"].into()
    );
}
