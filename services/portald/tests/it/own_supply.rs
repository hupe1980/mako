//! A Marktlokation had another customer before this one.
//!
//! edmd, billingd, accountingd and outputd key their data by `malo_id`, so the
//! predecessor's consumption, invoices, balance and letters lie under the id
//! the successor is authorised for. The upstreams here hold both customers' data
//! and ignore every filter; the whole route table is driven against them.

use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use axum::response::IntoResponse as _;
use http_body_util::BodyExt as _;
use serde_json::{Value, json};
use time::{Date, Duration};

use super::authorization_guard::{app_on, call, routes};

const MALO: &str = "51238696012";
/// Marks everything that is the predecessor's.
const OLD: &str = "PREDECESSOR";
const OWN_INVOICE: &str = "0195f6c2-0000-7000-8000-00000000000a";
const OLD_INVOICE: &str = "0195f6c2-0000-7000-8000-00000000000b";
const OWN_LETTER: &str = "0195f6c2-0000-7000-8000-00000000000c";
const OLD_LETTER: &str = "0195f6c2-0000-7000-8000-00000000000d";
const VERTRAG: &str = "0195f6c2-0000-4000-8000-0000000000aa";
const KOMPONENTE: &str = "0195f6c2-0000-4000-8000-0000000000ab";
const OFFER: &str = "0195f6c2-0000-4000-8000-0000000000ac";

/// The customer's next invoice, withheld by billingd's risk gate.
const HELD_INVOICE: &str = "0195f6c2-0000-4000-8000-0000000000ad";

fn day(n: i64) -> Date {
    mako_fristen::heute() + Duration::days(n)
}

fn invoice(id: &str) -> Value {
    let own = id != OLD_INVOICE;
    json!({
        "id": id, "malo_id": MALO,
        "vertrags_nr": if own { "VV-OWN" } else { OLD },
        "rechnungsnummer": if own { "RE-OWN" } else { OLD },
        "created_at": "2026-01-01T00:00:00Z",
        "dispatched_at": (id != HELD_INVOICE).then_some("2026-01-01T00:00:00Z"),
    })
}

fn letter(id: &str) -> Value {
    let own = id == OWN_LETTER;
    json!({
        "document_id": id, "malo_id": MALO, "kind": "INVOICE", "kunden_nr": null,
        "subject_ref": if own { "RE-OWN" } else { OLD },
    })
}

type Log = Arc<Mutex<Vec<(String, Value)>>>;

/// The upstreams, with the customer supplied from `begin`; every request but the
/// ownership check is logged as `(method path?query, body)`.
async fn upstreams(begin: Date) -> (String, Log) {
    let log = Log::default();
    let seen = Arc::clone(&log);
    let app = axum::Router::new().fallback(move |req: Request<Body>| {
        let seen = Arc::clone(&seen);
        async move {
            let path = req.uri().path().to_owned();
            if path.ends_with("/kunden/authenticate") {
                return axum::Json(json!({
                    "customer_id": VERTRAG, "kundentyp": "B2C", "kunden_nr": "K-OWN",
                    "malo_id": MALO, "sole_occupant": false,
                    "supplies": [{
                        "vertrag_id": VERTRAG, "komponente_id": KOMPONENTE,
                        "vertrags_nr": "VV-OWN", "sparte": "STROM",
                        "lieferbeginn": begin, "lieferende": null,
                    }],
                }))
                .into_response();
            }
            let line = format!("{} {}", req.method(), req.uri());
            let query = req.uri().query().unwrap_or_default().to_owned();
            let bytes = req.into_body().collect().await.expect("body").to_bytes();
            seen.lock()
                .unwrap()
                .push((line, serde_json::from_slice(&bytes).unwrap_or_default()));
            let last = path.rsplit('/').next().unwrap_or_default();
            let answer = match path.as_str() {
                "/api/v1/billing" => {
                    json!([
                        invoice(HELD_INVOICE),
                        invoice(OLD_INVOICE),
                        invoice(OWN_INVOICE)
                    ])
                }
                "/api/v1/documents" => json!([letter(OLD_LETTER), letter(OWN_LETTER)]),
                p if p.ends_with("/xrechnung") => return "<xml/>".into_response(),
                p if p.starts_with("/api/v1/billing/") => invoice(last),
                p if p.ends_with("/content") => return "pdf".into_response(),
                p if p.starts_with("/api/v1/documents/") => letter(last),
                // 50 EUR carried in from the predecessor, 12 EUR of one's own.
                p if p.ends_with("/kontoauszug") => {
                    let first_day = query == format!("from={begin}&to={begin}");
                    json!({ "eroeffnungssaldo_ct": 5000,
                            "schlusssaldo_ct": if first_day { 5000 } else { 6200 },
                            "balance_ct": 6200, "entries": [] })
                }
                p if p.ends_with("/balance") => {
                    json!({ "balance_ct": 6200, "balance_eur": "62.00", "status": "overdue" })
                }
                _ => json!({ "ok": true }),
            };
            axum::Json(answer).into_response()
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), log)
}

async fn get(app: &axum::Router, path: &str) -> (StatusCode, Value) {
    let (status, body) = call(
        app,
        &Method::GET,
        &format!("/api/v1/portal/{MALO}/{path}"),
        None,
        true,
    )
    .await;
    (status, serde_json::from_str(&body).unwrap_or_default())
}

#[tokio::test]
async fn a_successor_reads_nothing_of_the_predecessor_on_any_route() {
    let begin = day(-20);
    let (base, log) = upstreams(begin).await;
    let app = app_on(&base).await;
    for (method, path, body) in routes() {
        let (_, answer) = call(&app, &method, path, body, true).await;
        assert!(!answer.contains(OLD), "{method} {path}: {answer}");
    }

    // The lists keep what is the customer's own.
    let (_, invoices) = get(&app, "invoices").await;
    assert_eq!(invoices.as_array().map(Vec::len), Some(1), "{invoices}");
    assert!(
        log.lock()
            .unwrap()
            .iter()
            .any(|(line, _)| line.contains("/api/v1/billing?") && line.contains("issued=true")),
        "the page is cut from issued invoices"
    );
    let (_, letters) = get(&app, "dokumente").await;
    assert_eq!(letters.as_array().map(Vec::len), Some(1), "{letters}");
    for (path, expected) in [
        (
            format!("invoices/{OLD_INVOICE}/download"),
            StatusCode::NOT_FOUND,
        ),
        (
            format!("invoices/{HELD_INVOICE}/download"),
            StatusCode::NOT_FOUND,
        ),
        (format!("invoices/{OWN_INVOICE}/download"), StatusCode::OK),
        (format!("dokumente/{OLD_LETTER}"), StatusCode::NOT_FOUND),
        (format!("dokumente/{OWN_LETTER}"), StatusCode::OK),
    ] {
        assert_eq!(get(&app, &path).await.0, expected, "{path}");
    }

    // The balance brought in by the predecessor is nobody's here.
    let (_, balance) = get(&app, "balance").await;
    assert_eq!(balance["balance_ct"], 1200, "{balance}");
    assert_eq!(balance["balance_eur"], "12.00");
    let (_, statement) = get(&app, "kontoauszug").await;
    assert_eq!(statement["eroeffnungssaldo_ct"], 0, "{statement}");
    assert_eq!(statement["schlusssaldo_ct"], 1200);
    assert_eq!(statement["balance_ct"], 1200);

    // Asked for a year, edmd is asked from the first supplied day on.
    log.lock().unwrap().clear();
    let (status, _) = get(&app, &format!("lastgang?from={}&to={}", day(-365), day(0))).await;
    assert_eq!(status, StatusCode::OK);
    let asked = log.lock().unwrap()[0].0.clone();
    let start = mako_fristen::berlin_midnight(begin)
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap()
        .replace(':', "%3A");
    assert!(asked.contains(&format!("from={start}&")), "{asked}");
    let (status, refusal) = get(&app, &format!("lastgang?to={}", day(-21))).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(refusal["code"], "no_supply_in_period");
}

#[tokio::test]
async fn before_lieferbeginn_the_contract_is_all_there_is() {
    let (base, log) = upstreams(day(10)).await;
    let app = app_on(&base).await;
    for path in [
        "lastgang".to_owned(),
        "invoices".to_owned(),
        format!("invoices/{OWN_INVOICE}/download"),
        "balance".to_owned(),
        "kontoauszug".to_owned(),
        "vorauszahlung".to_owned(),
        "eeg".to_owned(),
        "versorgung".to_owned(),
    ] {
        let (status, body) = get(&app, &path).await;
        assert_eq!(status, StatusCode::CONFLICT, "{path}: {body}");
        assert_eq!(body["code"], "supply_not_started", "{path}");
    }
    let sepa = format!("/api/v1/portal/{MALO}/sepa");
    let body = r#"{"iban":"DE02120300000000202051"}"#;
    let (status, answer) = call(&app, &Method::PUT, &sepa, Some(body), true).await;
    assert_eq!(status, StatusCode::CONFLICT, "{answer}");
    assert!(
        log.lock().unwrap().is_empty(),
        "no upstream was asked: {:?}",
        log.lock().unwrap()
    );
    let (status, dashboard) = get(&app, "dashboard").await;
    assert_eq!(status, StatusCode::OK);
    for tile in ["balance", "last_invoice", "meter_summary", "versorgung"] {
        assert!(dashboard[tile].is_null(), "{tile}: {dashboard}");
    }
    // Nothing of this customer's yet is an answer, not a failure.
    assert_eq!(dashboard["unavailable"], json!([]), "{dashboard}");
    assert_eq!(get(&app, "vertrag").await.0, StatusCode::OK);
}

/// The customer names the offer they accepted; a product is not theirs to name.
#[tokio::test]
async fn a_tariff_switch_carries_an_offer_and_no_product() {
    let (base, log) = upstreams(day(-20)).await;
    let app = app_on(&base).await;
    let path = format!("/api/v1/portal/{MALO}/tarifwechsel");
    let post = async |body: Value| {
        call(&app, &Method::POST, &path, Some(&body.to_string()), true)
            .await
            .0
    };
    let ab = day(40);
    let free = json!({ "new_product_code": "STAFF", "wirksamkeit": ab });
    assert_eq!(post(free).await, StatusCode::UNPROCESSABLE_ENTITY);
    let both = json!({ "angebot_id": OFFER, "new_product_code": "STAFF", "wirksamkeit": ab });
    assert_eq!(post(both).await, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(log.lock().unwrap().is_empty());

    let offer = json!({ "angebot_id": OFFER, "wirksamkeit": ab });
    assert_eq!(post(offer).await, StatusCode::ACCEPTED);
    let sent = log.lock().unwrap().clone();
    assert_eq!(
        sent,
        [(
            format!("POST /api/v1/vertraege/{VERTRAG}/tarifwechsel/angebot"),
            json!({ "komp_id": KOMPONENTE, "angebot_id": OFFER, "wirksamkeit": ab, "grund": null }),
        )]
    );
}
