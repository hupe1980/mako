//! Every processd request body is a typed struct read through
//! `mako_service::Json`.
//!
//! An untyped `serde_json::Value` body has no fields, so the extractor's
//! unknown-key refusal has nothing to refuse against, and `axum::Json` has no
//! such refusal at all: a misspelt `malo_id` would be read as an absent one.
//! For each route below an unknown key and a missing mandatory field are a
//! `422`, and a well-formed body gets past the extractor — for the supply
//! routes all the way to `makod`, whose received command is checked.

use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

const SUBMISSION_DAY: time::Date = time::macros::date!(2026 - 11 - 20);

/// A `marktd` that accepts any subscription.
async fn marktd() -> String {
    let app = axum::Router::new().fallback(|| async { axum::http::StatusCode::OK });
    serve(app).await
}

/// A `makod` that accepts every command and records what it was sent.
async fn makod(received: Arc<Mutex<Vec<Value>>>) -> String {
    let app = axum::Router::new().route(
        "/api/v1/commands",
        axum::routing::post(move |axum::Json(cmd): axum::Json<Value>| {
            let received = Arc::clone(&received);
            async move {
                let command = cmd["command"].clone();
                received.lock().unwrap().push(cmd);
                axum::Json(json!({
                    "process_id": uuid::Uuid::new_v4(),
                    "command": command,
                    "idempotency_key": null,
                }))
            }
        }),
    );
    serve(app).await
}

async fn serve(app: axum::Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}")
}

/// processd with the demo configuration, a stand-in `makod` and a pool with no
/// database behind it.
async fn processd(received: Arc<Mutex<Vec<Value>>>) -> String {
    processd_on(received, SUBMISSION_DAY).await
}

async fn processd_on(received: Arc<Mutex<Vec<Value>>>, submission_day: time::Date) -> String {
    let mut cfg: toml::Value =
        toml::from_str(include_str!("../../../../deploy/demo/processd.toml"))
            .expect("the demo configuration parses");
    cfg["marktd"]["url"] = toml::Value::String(marktd().await);
    cfg["makod"]["url"] = toml::Value::String(makod(received).await);
    let app = mako_service::build_for_test::<processd::Processd>(
        cfg.try_into()
            .expect("the demo configuration is a processd one"),
    )
    .await
    .expect("the router builds");
    serve(app.layer(axum::Extension(processd::server::SubmissionDay(
        submission_day,
    ))))
    .await
}

async fn send(method: reqwest::Method, url: String, body: &Value) -> (u16, Value) {
    let resp = reqwest::Client::new()
        .request(method, url)
        .json(body)
        .send()
        .await
        .expect("answered");
    let status = resp.status().as_u16();
    let body = resp.json().await.unwrap_or(Value::Null);
    (status, body)
}

/// `body` with `key` added (`Some`) or removed (`None`).
fn with(body: &Value, key: &str, value: Option<Value>) -> Value {
    let mut body = body.clone();
    let obj = body.as_object_mut().expect("an object");
    match value {
        Some(v) => obj.insert(key.to_owned(), v),
        None => obj.remove(key),
    };
    body
}

/// An unknown key is refused naming it, and each mandatory field is refused
/// when left out.
async fn assert_refusals(method: reqwest::Method, url: &str, valid: &Value, mandatory: &[&str]) {
    let typo = with(valid, "malo_idd", Some(json!("51238696012")));
    let (status, body) = send(method.clone(), url.to_owned(), &typo).await;
    assert_eq!(status, 422, "{url}: unknown key: {body}");
    assert_eq!(body["code"], "unknown_field", "{url}: {body}");
    assert_eq!(body["paths"], json!(["malo_idd"]), "{url}: {body}");

    for field in mandatory {
        let missing = with(valid, field, None);
        let (status, body) = send(method.clone(), url.to_owned(), &missing).await;
        assert_eq!(status, 422, "{url}: without {field}: {body}");
        assert!(
            body["detail"]
                .as_str()
                .is_some_and(|d| d.contains(&format!("missing field `{field}`"))),
            "{url}: without {field}: {body}"
        );
    }
}

#[tokio::test]
async fn start_supply_body_is_typed() {
    let received = Arc::new(Mutex::new(Vec::new()));
    let base = processd(Arc::clone(&received)).await;
    let url = format!("{base}/api/v1/start-supply");
    let valid = json!({
        "malo_id": "51238696012",
        "lieferbeginn_datum": "2099-01-01",
        "transaktionsgrund": "E03",
        "bilanzkreis": "11XBK-STD------Y",
        "haushaltskunde": true,
        "enfg_grundlage": "ZG1",
        "kunde": {
            "vorname": "Erika",
            "nachname": "Mustermann",
            "anschrift": {
                "strasse": "Hauptstraße", "hausnummer": "1",
                "postleitzahl": "50667", "ort": "Köln", "landescode": "DE"
            }
        },
    });
    assert_refusals(
        reqwest::Method::POST,
        &url,
        &valid,
        &["malo_id", "lieferbeginn_datum", "transaktionsgrund"],
    )
    .await;
    // `SG4 STS+7` admits `E01` and `E03` on the 55001 (UTILMD AHB Strom 2.2
    // Kap. 8.2, S. 73); any other code is refused before makod.
    for foreign in ["E02", "ZT5", "e03", ""] {
        let body = with(&valid, "transaktionsgrund", Some(json!(foreign)));
        let (status, body) = send(reqwest::Method::POST, url.clone(), &body).await;
        assert_eq!(status, 422, "{foreign:?}: {body}");
        assert_eq!(body["code"], "TRANSAKTIONSGRUND_UNZULAESSIG", "{body}");
    }
    // The Kunde's facts are Muss on the 55001 (UTILMD AHB Strom 2.2 Kap. 8.2,
    // S. 83–86): every missing one is named, and one the column cannot carry
    // is refused.
    let mut ohne = valid.clone();
    for key in ["haushaltskunde", "enfg_grundlage", "kunde"] {
        ohne.as_object_mut().expect("an object").remove(key);
    }
    let (status, body) = send(reqwest::Method::POST, url.clone(), &ohne).await;
    assert_eq!(status, 422, "{body}");
    assert_eq!(body["code"], "ANMELDEDATEN_UNVOLLSTAENDIG", "{body}");
    assert_eq!(body["fehlend"].as_array().map(Vec::len), Some(3), "{body}");
    let zf9 = with(&valid, "enfg_grundlage", Some(json!("ZF9")));
    let (status, body) = send(reqwest::Method::POST, url.clone(), &zf9).await;
    assert_eq!(status, 422, "{body}");
    assert_eq!(body["code"], "ANMELDEDATEN_UNGUELTIG", "{body}");
    assert!(
        received.lock().unwrap().is_empty(),
        "a refusal reached makod"
    );

    let on = |date: &str| with(&valid, "lieferbeginn_datum", Some(json!(date)));
    let (status, bad) = send(reqwest::Method::POST, url.clone(), &on("bad-date")).await;
    assert_eq!(status, 422, "{bad}");
    assert!(bad.get("earliest_lieferbeginn").is_none());
    let (status, early) = send(
        reqwest::Method::POST,
        url.clone(),
        &on(&SUBMISSION_DAY.to_string()),
    )
    .await;
    assert_eq!(status, 422, "{early}");
    assert_eq!(early["code"], "VORLAUFFRIST_VIOLATION");
    let offered = early["earliest_lieferbeginn"].as_str().unwrap();
    assert_eq!(offered, "2026-11-24");
    assert_eq!(early["berlin_date"], "2026-11-20");
    let parsed = time::Date::parse(
        offered,
        time::macros::format_description!("[year]-[month]-[day]"),
    )
    .unwrap();
    let (status, previous) = send(
        reqwest::Method::POST,
        url.clone(),
        &on(&parsed.previous_day().unwrap().to_string()),
    )
    .await;
    assert_eq!(status, 422, "{previous}");
    assert_eq!(previous["earliest_lieferbeginn"], offered);
    assert!(received.lock().unwrap().is_empty());
    let (status, body) = send(reqwest::Method::POST, url, &on(offered)).await;
    assert_eq!(status, 202, "{body}");
    let sent = received.lock().unwrap();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["command"], "gpke.lieferbeginn.anmelden");
    // makod reads the payload as its door type, which refuses an undeclared
    // key and an absent Muss field.
    let door: mako_markt::commands::GpkeLieferbeginnAnmelden =
        mako_service::json_from_value(sent[0]["payload"].clone()).expect("makod's 55001 body");
    assert_eq!(door.malo_id, "51238696012");
    assert_eq!(door.transaktionsgrund, "E03");
    assert_eq!(door.bilanzkreis, "11XBK-STD------Y");
    assert!(door.maengel().is_empty(), "{:?}", door.maengel());
}

/// A 44001 body as a Lieferant's full contract states it.
fn gas_anmeldung() -> Value {
    let partei = json!({
        "vorname": "Erika",
        "nachname": "Mustermann",
        "anschrift": {
            "strasse": "Hauptstraße", "hausnummer": "1",
            "postleitzahl": "50667", "ort": "Köln", "landescode": "DE"
        }
    });
    json!({
        "malo_id": "51238696012",
        "process_date": "20990101",
        "transaktionsgrund": "E03",
        "bilanzkreis": "9870000000006",
        "abrechnungsintervall_monate": 12,
        "haushaltskunde": true,
        "netznutzungsvertrag": "LIEFERANT_NB",
        "netznutzung_zahler": "LIEFERANT",
        "gemeinderabatt_prozent": "0",
        "kunde": partei,
        "ablesekarte": partei,
    })
}

#[tokio::test]
async fn start_supply_gas_body_is_typed() {
    let received = Arc::new(Mutex::new(Vec::new()));
    let base = processd(Arc::clone(&received)).await;
    let url = format!("{base}/api/v1/start-supply-gas");
    let valid = gas_anmeldung();
    assert_refusals(
        reqwest::Method::POST,
        &url,
        &valid,
        &["malo_id", "process_date"],
    )
    .await;

    // A date the Mindestvorlauffrist cannot be checked against is refused,
    // not forwarded unchecked.
    let bad_date = with(&valid, "process_date", Some(json!("2099-01-01")));
    let (status, body) = send(reqwest::Method::POST, url.clone(), &bad_date).await;
    assert_eq!(status, 422, "{body}");
    assert_eq!(body["code"], "INVALID_DATE", "{body}");

    // Every contract fact the 44001 column makes Muss is named when left out.
    for key in [
        "transaktionsgrund",
        "abrechnungsintervall_monate",
        "haushaltskunde",
        "netznutzungsvertrag",
        "netznutzung_zahler",
        "gemeinderabatt_prozent",
        "kunde",
        "ablesekarte",
    ] {
        let (status, body) =
            send(reqwest::Method::POST, url.clone(), &with(&valid, key, None)).await;
        assert_eq!(status, 422, "without {key}: {body}");
        assert_eq!(body["code"], "ANMELDEDATEN_UNVOLLSTAENDIG", "{body}");
        assert!(
            body["fehlend"].as_array().is_some_and(|f| f
                .iter()
                .any(|x| x.as_str().is_some_and(|x| x.starts_with(key)))),
            "without {key}: {body}"
        );
    }
    // A value the column cannot carry is named too.
    let (status, body) = send(
        reqwest::Method::POST,
        url.clone(),
        &with(&valid, "abrechnungsintervall_monate", Some(json!(2))),
    )
    .await;
    assert_eq!(status, 422, "{body}");
    assert_eq!(body["code"], "ANMELDEDATEN_UNGUELTIG", "{body}");
    assert!(
        received.lock().unwrap().is_empty(),
        "a refusal reached makod"
    );

    let (status, body) = send(reqwest::Method::POST, url, &valid).await;
    assert_eq!(status, 202, "{body}");
    let sent = received.lock().unwrap();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["marktrolle"], "LFG");
    // makod's own body type, field for field: it refuses any other key.
    let forwarded: mako_markt::commands::GeliLieferbeginnAnmelden =
        mako_service::json_from_value(sent[0]["payload"].clone())
            .expect("the body makod's geli.lieferbeginn.anmelden reads");
    assert_eq!(forwarded.malo_id, "51238696012");
    assert_eq!(forwarded.transaktionsgrund, "E03");
    assert_eq!(forwarded.bilanzkreis, "9870000000006");
    assert!(forwarded.maengel().is_empty());
}

/// The Transaktionsgrund is a code the 44001 column admits, read from
/// the profile. A misspelt `e03` is no Einzug that skips the binding
/// Vorlauffrist, and a code of another column is no Transaktionsgrund here.
#[tokio::test]
async fn start_supply_gas_refuses_a_transaktionsgrund_outside_the_column() {
    let received = Arc::new(Mutex::new(Vec::new()));
    let base = processd(Arc::clone(&received)).await;
    let url = format!("{base}/api/v1/start-supply-gas");
    let admitted = processd::server::transaktionsgruende_44001(SUBMISSION_DAY);
    assert_eq!(
        admitted,
        ["E01", "E02", "E03", "ZD2"],
        "UTILMD AHB Gas 1.2 S. 45"
    );
    for code in ["e03", "Z36", ""] {
        let (status, body) = send(
            reqwest::Method::POST,
            url.clone(),
            &with(&gas_anmeldung(), "transaktionsgrund", Some(json!(code))),
        )
        .await;
        assert_eq!(status, 422, "{code:?}: {body}");
        assert_eq!(
            body["code"], "TRANSAKTIONSGRUND_UNZULAESSIG",
            "{code:?}: {body}"
        );
    }
    // AWH GeLi Gas 1.2 ch. 1.7 pp. 16–17: both endpoints are excluded.
    // Submitted Fri 20.11.2026, the ten full WT end Fri 04.12.
    let submit = async |date: &str, grund: &str| {
        let mut body = gas_anmeldung();
        body["process_date"] = json!(date);
        body["transaktionsgrund"] = json!(grund);
        send(reqwest::Method::POST, url.clone(), &body).await
    };
    let (status, body) = submit("20261204", "E03").await;
    assert_eq!(status, 422, "{body}");
    assert_eq!(body["code"], "VORLAUFFRIST_VIOLATION", "{body}");
    let offered = body["earliest_lieferbeginn"].as_str().unwrap();
    assert_eq!(offered, "2026-12-05");
    assert!(received.lock().unwrap().is_empty());
    let (status, accepted) = submit(&offered.replace('-', ""), "E03").await;
    assert_eq!(status, 202, "{accepted}");
    assert!(accepted["vorlauffrist_hinweis"].is_null());
    let (status, move_in) = submit("20261121", "E01").await;
    assert_eq!(status, 202, "{move_in}");
    assert!(move_in["vorlauffrist_hinweis"].as_str().is_some());
    let (status, eog) = submit("20261121", "ZD2").await;
    assert_eq!(status, 202, "{eog}");
    assert!(eog["vorlauffrist_hinweis"].is_null());
}

#[tokio::test]
async fn end_supply_body_is_typed() {
    let received = Arc::new(Mutex::new(Vec::new()));
    let base = processd(Arc::clone(&received)).await;
    let url = format!("{base}/api/v1/end-supply");
    let valid = json!({
        "malo_id": "51238696012",
        "lieferende_datum": "2099-01-01",
        "transaktionsgrund": "ZT5",
    });
    assert_refusals(
        reqwest::Method::POST,
        &url,
        &valid,
        &["malo_id", "lieferende_datum", "transaktionsgrund"],
    )
    .await;
    assert!(
        received.lock().unwrap().is_empty(),
        "a refusal reached makod"
    );

    let (status, body) = send(reqwest::Method::POST, url, &valid).await;
    assert_eq!(status, 202, "{body}");
    let sent = received.lock().unwrap();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["command"], "gpke.lieferende.anmelden");
    assert_eq!(sent[0]["marktrolle"], "LF");
    assert_eq!(sent[0]["payload"], valid);
}

/// `geli.lieferende.anmelden` is licensed to `LFG` alone and reads the
/// Marktlokation, `process_date` and the Transaktionsgrund, so that is what
/// reaches `makod`.
#[tokio::test]
async fn end_supply_gas_body_is_typed() {
    let received = Arc::new(Mutex::new(Vec::new()));
    let base = processd(Arc::clone(&received)).await;
    let url = format!("{base}/api/v1/end-supply-gas");
    let valid = json!({
        "malo_id": "51238696012",
        "process_date": "20990101",
        "transaktionsgrund": "ZT5",
    });
    assert_refusals(
        reqwest::Method::POST,
        &url,
        &valid,
        &["malo_id", "process_date", "transaktionsgrund"],
    )
    .await;
    assert!(
        received.lock().unwrap().is_empty(),
        "a refusal reached makod"
    );

    let (status, body) = send(reqwest::Method::POST, url, &valid).await;
    assert_eq!(status, 202, "{body}");
    assert_eq!(body["process_date"], "20990101", "{body}");
    let sent = received.lock().unwrap();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["command"], "geli.lieferende.anmelden");
    assert_eq!(sent[0]["marktrolle"], "LFG");
    assert_eq!(sent[0]["payload"], valid);
}

/// AWH GeLi Gas 1.2 ch. 1.7 pp. 16–17: seven Werktage include the last supplied Gastag.
#[tokio::test]
async fn end_supply_gas_returns_the_first_exclusive_wechsel_end() {
    let received = Arc::new(Mutex::new(Vec::new()));
    let base = processd_on(Arc::clone(&received), time::macros::date!(2016 - 07 - 04)).await;
    let url = format!("{base}/api/v1/end-supply-gas");
    let submit = async |date: &str, grund: &str| {
        send(
            reqwest::Method::POST,
            url.clone(),
            &json!({"malo_id":"51238696012","process_date":date,"transaktionsgrund":grund}),
        )
        .await
    };
    let (status, invalid_location) = send(
        reqwest::Method::POST,
        url.clone(),
        &json!({"malo_id":"wrong","process_date":"20160713","transaktionsgrund":"E03"}),
    )
    .await;
    assert_eq!(status, 422, "{invalid_location}");
    assert_eq!(invalid_location["code"], "INVALID_MALO_ID");
    assert!(invalid_location.get("earliest_possible").is_none());
    let (status, invalid) = submit("201607xx", "E03").await;
    assert_eq!(status, 422, "{invalid}");
    assert!(invalid.get("earliest_possible").is_none());
    let (status, early) = submit("20160713", "E03").await;
    assert_eq!(status, 422, "{early}");
    assert_eq!(early["code"], "VORLAUFFRIST_VIOLATION");
    assert_eq!(early["field"], "process_date");
    assert_eq!(early["berlin_date"], "2016-07-04");
    assert_eq!(early["earliest_possible"], "20160714");
    assert!(received.lock().unwrap().is_empty());
    let (status, accepted) = submit(early["earliest_possible"].as_str().unwrap(), "E03").await;
    assert_eq!(status, 202, "{accepted}");
    let (status, cancellation) = submit("20160705", "ZG9").await;
    assert_eq!(status, 202, "{cancellation}");
    let sent = received.lock().unwrap();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0]["payload"]["process_date"], "20160714");
    assert_eq!(sent[1]["payload"]["process_date"], "20160705");
}

/// The identification is refused before the database; a well-formed one gets
/// past the extractor and fails only at the absent database (`500`).
#[cfg(any(feature = "role-nb-strom", feature = "role-nb-gas"))]
#[tokio::test]
async fn neuanlage_identifikation_body_is_typed() {
    let base = processd(Arc::new(Mutex::new(Vec::new()))).await;
    let url = format!(
        "{base}/api/v1/neuanlage/{}/identifikation",
        uuid::Uuid::new_v4()
    );
    let valid = json!({ "malo_id": "51238696012" });
    assert_refusals(reqwest::Method::PUT, &url, &valid, &["malo_id"]).await;

    let (status, body) = send(reqwest::Method::PUT, url.clone(), &json!({ "malo_id": "" })).await;
    assert_eq!(status, 422, "{body}");
    assert_eq!(body["code"], "MISSING_MALO_ID", "{body}");

    for invalid in [
        json!({"malo_id": "51238696782"}),
        json!({"malo_id": "51238696012", "inspection": {"first_commissioning": true}}),
    ] {
        let (status, body) = send(reqwest::Method::PUT, url.clone(), &invalid).await;
        assert_eq!(status, 422, "{body}");
    }

    let (status, body) = send(reqwest::Method::PUT, url, &valid).await;
    assert_eq!(status, 500, "past the extractor, at the database: {body}");
}
