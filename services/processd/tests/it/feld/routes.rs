//! The Feldauftrag as a workforce tool uses it: over HTTP, from the published
//! kinds to the recorded result.
//!
//! Run with `just test-processd-db`.

use serde_json::{Value, json};
use tower::ServiceExt as _;

async fn call(app: &axum::Router, method: &str, uri: &str, body: Value) -> (u16, Value) {
    let res = app
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .method(method)
                .uri(uri)
                .header("content-type", "application/json")
                .body(axum::body::Body::from(if body.is_null() {
                    Vec::new()
                } else {
                    body.to_string().into_bytes()
                }))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = res.status().as_u16();
    let body = axum::body::to_bytes(res.into_body(), 1 << 20)
        .await
        .unwrap();
    (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_workforce_tool_takes_an_order_from_opening_to_result() {
    let (pool, _pg) = mako_test_support::postgres::postgres(4).await;
    let marktd = {
        let app = axum::Router::new().fallback(|| async { axum::http::StatusCode::OK });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        url
    };
    let mut cfg: toml::Value =
        toml::from_str(include_str!("../../../../../deploy/demo/processd.toml")).expect("parses");
    cfg["database"]["url"] = toml::Value::String(mako_test_support::postgres::database_url(&pool));
    if let Some(db) = cfg["database"].as_table_mut() {
        db.remove("migration_url");
    }
    cfg["marktd"]["url"] = toml::Value::String(marktd);
    let app = mako_service::build_for_test_on::<processd::Processd>(
        cfg.try_into().expect("a processd configuration"),
        pool.clone(),
    )
    .await
    .expect("the router builds");

    const ORDERS: &str = "/api/v1/feldauftraege";
    let (status, arten) = call(&app, "GET", &format!("{ORDERS}/arten"), Value::Null).await;
    assert_eq!(status, 200, "{arten}");
    assert_eq!(arten["arten"].as_array().unwrap().len(), 5);

    let open = |ort: Value| {
        json!({
            "art": "zaehlereinbau", "rolle": "MSB", "sparte": "STROM", "einsatzort": ort,
            "external_ref": "MT-1",
        })
    };
    for (ort, code) in [
        (json!({ "plz": "10115" }), "einsatzort_fehlt"),
        (json!({ "melo_id": "DE1" }), "melo_id_ungueltig"),
    ] {
        let (status, body) = call(&app, "POST", ORDERS, open(ort)).await;
        assert_eq!((status, body["code"].as_str()), (422, Some(code)), "{body}");
    }
    let place = json!({ "strasse": "Musterstraße 12", "ort": "Berlin", "bundesland": "BE" });
    let (status, order) = call(&app, "POST", ORDERS, open(place.clone())).await;
    assert_eq!(status, 201, "{order}");
    assert_eq!(order["status"], "vergeben");
    assert_eq!(order["meldung"], "keine");
    let (status, body) = call(&app, "POST", ORDERS, open(place)).await;
    assert_eq!(
        (status, body["code"].as_str()),
        (409, Some("external_ref_taken"))
    );

    let (_, found) = call(
        &app,
        "GET",
        &format!("{ORDERS}?external_ref=MT-1"),
        Value::Null,
    )
    .await;
    assert_eq!(found["auftraege"][0]["id"], order["id"], "{found}");
    for (rolle, count) in [("MSB", 1), ("NB", 0)] {
        let (_, page) = call(
            &app,
            "GET",
            &format!("{ORDERS}?rolle={rolle}&zu_tun=false"),
            Value::Null,
        )
        .await;
        assert_eq!(page["auftraege"].as_array().unwrap().len(), count, "{page}");
    }
    let (status, _) = call(&app, "GET", &format!("{ORDERS}?oeffen=true"), Value::Null).await;
    assert_eq!(status, 400, "an unknown filter is refused, not ignored");

    let report = format!("{ORDERS}/{}/ergebnis", order["id"].as_str().unwrap());
    let mut result = json!({
        "ausgang": "erledigt", "besuch_am": mako_fristen::heute().to_string(), "bericht": "MT-1",
        "angaben": { "eingebaut": { "geraetenummer": "1EMH00", "zaehlerstaende":
            [{ "obis": "1-0:1.8.0", "stand": "0,0" }] } },
    });
    let (status, body) = call(&app, "POST", &report, result.clone()).await;
    assert_eq!(
        (status, body["code"].as_str()),
        (422, Some("ergebnis_ungueltig")),
        "{body}"
    );
    assert_eq!(
        body["fehler"][0]["pfad"], "/angaben/eingebaut/zaehlerstaende/0/stand",
        "{body}"
    );
    result["angaben"]["eingebaut"]["zaehlerstaende"][0]["stand"] = "0.0".into();
    let mut tomorrow = result.clone();
    tomorrow["besuch_am"] = (mako_fristen::heute() + time::Duration::days(1))
        .to_string()
        .into();
    let (status, body) = call(&app, "POST", &report, tomorrow).await;
    assert_eq!(
        (status, body["code"].as_str()),
        (422, Some("besuch_in_zukunft")),
        "{body}"
    );
    for _ in 0..2 {
        let (status, body) = call(&app, "POST", &report, result.clone()).await;
        assert_eq!(
            (status, body["status"].as_str()),
            (200, Some("erledigt")),
            "{body}"
        );
        assert_eq!(
            body["ergebnis"], result,
            "the result is kept as it was posted"
        );
    }
    result["bericht"] = "MT-2".into();
    let (status, body) = call(&app, "POST", &report, result).await;
    assert_eq!(
        (status, body["code"].as_str()),
        (409, Some("auftrag_abgeschlossen")),
        "{body}"
    );
}
