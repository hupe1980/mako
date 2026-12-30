//! The online Vertragsschluss end to end: the order with its Bestellnachweis,
//! the schema's § 312j Abs. 4 BGB `CHECK`, the operator's acceptance and the
//! consumer's Widerruf.
//!
//! The router runs as built, against a fake `productd` serving one frozen
//! offer. The tests without a database need none — the refusal they check
//! happens before the first query; the rest are `#[ignore]`d and run by
//! `just test-vertragd-db`.

use std::sync::Arc;

use serde_json::{Value, json};
use sqlx::PgPool;
use time::OffsetDateTime;
use uuid::Uuid;

use super::dispatch_integration::test_pool;

const TENANT: &str = "9900357000004";
const MALO: &str = "51238696012";
const ANGEBOT_SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const PRODUCT_VERSION: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

/// The frozen offer the fake `productd` serves.
fn angebot(id: Uuid, gueltig_bis: OffsetDateTime) -> Value {
    json!({
        "id": id,
        "lf_mp_id": TENANT,
        "product_code": "STROM-OEKO-24",
        "product_version": PRODUCT_VERSION,
        "sparte": "STROM",
        "items": [{"id":"supply-1","malo_id":MALO,
        "nb_mp_id": "9900000000001",
        "verbrauch_kwh": "3500",

        // Tomorrow, so the Widerrufsfrist's bound — not the offer's — is what a Lieferbeginn
        // inside the Widerrufsfrist meets.

        "preise": [
            { "art": "ARBEITSPREIS_GESAMT_BRUTTO", "bezeichnung": "Arbeitspreis",
              "einheit": "ct/kWh", "wert": "34.90", "quelle": "productd" }
        ]}],
        "gewuenschter_lieferbeginn":"2027-03-01",
        "lieferbeginn_fruehestens": mako_fristen::heute().next_day().unwrap().to_string(),
        "jahreskosten_brutto_eur": "1350.00",
        "abschlag_monat_brutto_eur": "112.50",
        "gueltig_bis": gueltig_bis
            .format(&time::format_description::well_known::Rfc3339).unwrap(),
        "content_sha256": ANGEBOT_SHA,
        "created_at": "2026-11-15T19:00:00+01:00",
    })
}

/// A fake `productd` answering `GET /api/v1/endkunden-angebote/{id}` with
/// [`angebot`]; its base URL.
async fn fake_productd(gueltig_bis: OffsetDateTime) -> String {
    productd_for(gueltig_bis, false).await
}

async fn productd_for(gueltig_bis: OffsetDateTime, two_points: bool) -> String {
    use axum::{extract::Path, routing::get};
    let app = axum::Router::new().route(
        "/api/v1/endkunden-angebote/{id}",
        get(move |Path(id): Path<Uuid>| async move {
            let mut offer = angebot(id, gueltig_bis);
            if two_points {
                let mut second = offer["items"][0].clone();
                second["id"] = json!("supply-2");
                second["malo_id"] = json!("51238696020");
                second["verbrauch_kwh"] = json!("1600");
                offer["items"].as_array_mut().unwrap().push(second);
            }
            axum::Json(offer)
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await });
    format!("http://{addr}")
}

fn config(policy: &str, productd: &str) -> vertragd::config::VertragdConfig {
    let key = super::inbound_marker::KEY;
    toml::from_str(&format!(
        r#"
        tenant       = "{TENANT}"
        inbound_secret = "{key}"
        lf_mp_id     = "{TENANT}"
        processd_url = "http://127.0.0.1:1"
        accountingd_url = "http://127.0.0.1:1"
        edmd_url     = "http://127.0.0.1:1"
        outputd_url  = "http://127.0.0.1:1"
        productd_url = "{productd}"
        allow_insecure_no_auth = true

        [database]
        url = "postgres://unused"

        [absender]
        name = "Stadtwerke Musterstadt GmbH"
        email = "service@stadtwerke.example"

        [policy]
        {policy}
        "#
    ))
    .expect("the test configuration parses")
}

/// The router as `build` mounts it, served on a free port; its base URL.
async fn serve(pool: PgPool, cfg: vertragd::config::VertragdConfig) -> String {
    let enforcer = Arc::new(
        mako_service::cedar::CedarEnforcer::from_policy_str(include_str!(
            "../../policies/vertragd.cedar"
        ))
        .unwrap(),
    );
    let ctx = Arc::new(vertragd::handlers::Ctx {
        pool,
        cfg: Arc::new(cfg),
        http: reqwest::Client::new(),
    });
    let app = vertragd::handlers::router(ctx, enforcer).layer(axum::Extension(
        mako_service::oidc::OidcVerifier::disabled(TENANT),
    ));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await });
    format!("http://{addr}")
}

fn lazy_pool() -> PgPool {
    sqlx::postgres::PgPoolOptions::new()
        .acquire_timeout(std::time::Duration::from_millis(200))
        .connect_lazy("postgres://nobody@127.0.0.1:1/none")
        .unwrap()
}

/// A complete consumer order accepting the fake offer.
fn order(angebot_id: Uuid, dokumente: &[(&str, String)]) -> Value {
    json!({
        "items": [{ "id": "supply-1", "malo_id": MALO, "anmeldung": { "lieferbeginn_anlass": "WECHSEL", "enfg_grundlage": "ZG1" } }],
        "bestellreferenz": "WEB-2026-000123",
        "angebot_ref": { "id": angebot_id, "sha256": ANGEBOT_SHA },
        "kunde": {
            "kundentyp": "B2C",
            "geschaeftspartner": {
                "_typ": "GESCHAEFTSPARTNER",
                "vorname": "Erika", "nachname": "Mustermann",
                "adresse": { "strasse": "Hauptstraße", "hausnummer": "1",
                             "postleitzahl": "50667", "ort": "Köln", "landescode": "DE" }
            },
            "email": "erika@example.org"
        },
        "verbraucher": true,
        "gewuenschter_lieferbeginn": "2027-03-01",
        "kuendigungsfrist_monate": 1,
        "angezeigte_informationen": {
            "wesentliche_eigenschaften": "Ökostrom aus Wasserkraft",
            "gesamtpreis": "1.350,00 EUR/Jahr",
            "personalisierter_preis": false,
            "zusaetzliche_kosten": "keine",
            "gesamtpreis_pro_abrechnungszeitraum": "112,50 EUR/Monat",
            "laufzeit_kuendigung": "unbefristet, Kündigungsfrist 1 Monat",
            "mindestdauer": "keine",
            "sha256": "cd".repeat(32)
        },
        "button_beschriftung": "zahlungspflichtig bestellen",
        "dokumente": dokumente.iter().map(|(art, sha)| json!({ "art": art, "sha256": sha }))
            .collect::<Vec<_>>(),
        "belehrung_angezeigt": true,
        "wertersatz_info_angezeigt": true,
        "lieferung_in_widerrufsfrist_verlangt": { "verlangt": true, "text_sha256": "06".repeat(32) },
        "bestellt_am": "2026-11-15T19:02:11+01:00",
        "kanal": "WEBSITE"
    })
}

/// Register the four operator documents; their `(art, sha256)` with the
/// offer's Preisblatt.
async fn rechtsdokumente(http: &reqwest::Client, base: &str) -> Vec<(&'static str, String)> {
    let mut out = vec![("PREISBLATT", PRODUCT_VERSION.to_owned())];
    for art in [
        "AGB",
        "WIDERRUFSBELEHRUNG",
        "MUSTER_WIDERRUFSFORMULAR",
        "DATENSCHUTZ",
    ] {
        let r: Value = http
            .put(format!("{base}/api/v1/rechtsdokumente/{art}"))
            .json(&json!({ "text": format!("{art} der Stadtwerke, Fassung 1"), "gueltig_ab": "2026-11-01" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        out.push((art, r["sha256"].as_str().unwrap().to_owned()));
    }
    out
}

async fn post_order(
    http: &reqwest::Client,
    base: &str,
    key: Option<&str>,
    body: &Value,
) -> (u16, Value) {
    let mut req = http.post(format!("{base}/api/v1/bestellungen")).json(body);
    if let Some(k) = key {
        req = req.header("Idempotency-Key", k);
    }
    let resp = req.send().await.unwrap();
    let status = resp.status().as_u16();
    (status, resp.json().await.unwrap_or(Value::Null))
}

async fn count(pool: &PgPool, sql: &'static str) -> i64 {
    sqlx::query_scalar(sql).fetch_one(pool).await.unwrap()
}

async fn owed(pool: &PgPool, kind: &str) -> i64 {
    super::dispatch_integration::owed(pool, TENANT, kind).await
}

async fn events(pool: &PgPool, ce_type: &str) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM event_outbox WHERE kind <> 'command' AND ce_type = $1")
        .bind(ce_type)
        .fetch_one(pool)
        .await
        .unwrap()
}

// ── Without a database ────────────────────────────────────────────────────────

/// `[policy] vertragsschluss` has no default — the route refuses until the
/// operator decides.
#[tokio::test]
async fn an_unset_vertragsschluss_policy_refuses_the_route() {
    let base = serve(lazy_pool(), config("", "http://127.0.0.1:1")).await;
    let (status, body) = post_order(
        &reqwest::Client::new(),
        &base,
        Some("k1"),
        &order(Uuid::nil(), &[]),
    )
    .await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["code"], "policy_nicht_gesetzt");
}

/// The IETF `Idempotency-Key` draft: a missing key is a client error.
#[tokio::test]
async fn an_order_without_an_idempotency_key_is_refused() {
    let base = serve(
        lazy_pool(),
        config(
            r#"vertragsschluss = "mit_bestellung""#,
            "http://127.0.0.1:1",
        ),
    )
    .await;
    let (status, body) = post_order(
        &reqwest::Client::new(),
        &base,
        None,
        &order(Uuid::nil(), &[]),
    )
    .await;
    assert_eq!(status, 400, "{body}");
    assert_eq!(body["code"], "idempotency_key_missing");
}

/// The generic create route has no way to say `ONLINE` — the field is
/// unknown to its body, so `Json` refuses it before any write.
#[tokio::test]
async fn the_generic_route_cannot_create_an_online_consumer_contract() {
    let base = serve(lazy_pool(), config("", "http://127.0.0.1:1")).await;
    let resp = reqwest::Client::new()
        .post(format!("{base}/api/v1/kunden/{}/vertraege", Uuid::new_v4()))
        .json(&json!({
            "kundentyp": "B2C", "verbraucher": true, "abschlussweg": "ONLINE",
            "vertragsbeginn": "2027-03-01", "komponenten": []
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 422);
    let text = resp.text().await.unwrap();
    assert!(
        text.contains("abschlussweg"),
        "the refusal names the field: {text}"
    );
}

// ── Schema ────────────────────────────────────────────────────────────────────

/// An `ONLINE` consumer contract without a Bestellnachweis is refused
/// by the schema, whatever writes it.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_consumer_online_contract_without_bestellnachweis_is_refused() {
    let (pool, _pg) = test_pool().await;
    let kunde = super::dispatch_integration::make_kunde(&pool, TENANT).await;
    let err = sqlx::query(
        "INSERT INTO versorgungsvertraege
           (customer_id, tenant, vertragsbeginn, kundentyp, verbraucher, abschlussweg)
         VALUES ($1, $2, DATE '2027-03-01', 'B2C', true, 'ONLINE')",
    )
    .bind(kunde)
    .bind(TENANT)
    .execute(&pool)
    .await
    .expect_err("§ 312j Abs. 4 BGB: no consumer online contract without its record");
    assert!(
        err.to_string().contains("vv_online_verbraucher_nachweis"),
        "the CHECK refuses it by name: {err}"
    );
    // The same row for a business customer, or concluded otherwise, stands.
    for (verbraucher, weg) in [(false, "ONLINE"), (true, "SONSTIG")] {
        sqlx::query(
            "INSERT INTO versorgungsvertraege
               (customer_id, tenant, vertragsbeginn, kundentyp, verbraucher, abschlussweg)
             VALUES ($1, $2, DATE '2027-03-01', 'B2C', $3, $4)",
        )
        .bind(kunde)
        .bind(TENANT)
        .bind(verbraucher)
        .bind(weg)
        .execute(&pool)
        .await
        .unwrap();
    }
}

// ── The order ─────────────────────────────────────────────────────────────────

/// A complete order concludes the
/// contract with its Nachweis in one transaction — the Anmeldung, the two
/// documents, order outcomes and product creation — and its hash verifies. The
/// record is append-only. A replay returns the first answer; the same key
/// with another body is refused.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_complete_order_concludes_the_contract_with_its_nachweis() {
    let (pool, _pg) = test_pool().await;
    let productd = fake_productd(OffsetDateTime::now_utc() + time::Duration::days(14)).await;
    let base = serve(
        pool.clone(),
        config(r#"vertragsschluss = "mit_bestellung""#, &productd),
    )
    .await;
    let http = reqwest::Client::new();
    let docs = rechtsdokumente(&http, &base).await;
    let body = order(Uuid::new_v4(), &docs);

    let (status, first) = post_order(&http, &base, Some("k-1"), &body).await;
    assert_eq!(status, 201, "{first}");
    assert_eq!(first["status"], "ANGENOMMEN");
    let vertrag_id: Uuid = first["vertrag_id"].as_str().unwrap().parse().unwrap();
    let (weg, nachweis): (String, Option<Uuid>) = sqlx::query_as(
        "SELECT abschlussweg, bestellnachweis_id FROM versorgungsvertraege WHERE id = $1",
    )
    .bind(vertrag_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(weg, "ONLINE");
    assert!(nachweis.is_some());
    assert_eq!(
        owed(&pool, "LIEFERBEGINN").await,
        1,
        "the Anmeldung is queued"
    );
    assert_eq!(
        owed(&pool, "DOKUMENT").await,
        2,
        "Zusammenfassung and Bestätigung"
    );
    assert_eq!(
        events(&pool, "de.mako.vertrag.bestellung.eingegangen").await,
        1
    );
    let pair: Vec<Value> = sqlx::query_scalar(
        "SELECT envelope FROM event_outbox WHERE ce_type = 'de.mako.vertrag.bestellung.angenommen'
         ORDER BY envelope->>'dataschema'",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    let [order, product] = pair.as_slice() else {
        panic!("acceptance must emit two outcomes")
    };
    assert_eq!(order["dataschema"], "urn:open-utility-stack:order:1");
    assert_eq!(
        product["dataschema"],
        "urn:open-utility-stack:product-lifecycle:1"
    );
    assert_eq!(order["subject"], body["bestellreferenz"]);
    assert_eq!(order["data"]["state"], "inProgress");
    assert_eq!(order["data"]["items"][0]["id"], body["items"][0]["id"]);
    assert_eq!(
        order["data"]["items"][0]["product"]["id"],
        first["vertrag_id"]
    );
    assert_eq!(product["subject"], first["vertrag_id"]);
    assert_eq!(product["data"]["product"]["id"], product["subject"]);
    assert_eq!(product["data"]["client_reference"], order["subject"]);
    assert_eq!(product["data"]["state"], "created");
    assert!(product["data"].get("previous_state").is_none());
    assert!(product["data"]["product"].get("account").is_none());
    assert_eq!(order["correlationid"], first["bestellung_id"]);
    assert_eq!(order["causationid"], product["causationid"]);
    assert_eq!(order["correlationid"], product["correlationid"]);
    assert_ne!(order["id"], product["id"]);
    assert_eq!(
        order["data"]["extensions"]["de.mako"],
        product["data"]["extensions"]["de.mako"]
    );

    // The Nachweis: the stored hash is the hash of the stored bytes.
    let bestellung = first["bestellung_id"].as_str().unwrap();
    let n: Value = http
        .get(format!("{base}/api/v1/bestellungen/{bestellung}/nachweis"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(n["sha256"], n["sha256_neu_berechnet"]);
    assert_eq!(n["sha256"], first["bestellnachweis"]["sha256"]);
    let err = sqlx::query("UPDATE bestellnachweise SET button_beschriftung = 'Weiter'")
        .execute(&pool)
        .await
        .expect_err("the Bestellnachweis is append-only");
    assert!(err.to_string().contains("append-only"), "{err}");

    // Replay: the first answer, nothing new.
    let (status, again) = post_order(&http, &base, Some("k-1"), &body).await;
    assert_eq!((status, &again), (201, &first));
    assert_eq!(
        count(&pool, "SELECT count(*) FROM versorgungsvertraege").await,
        1
    );

    // Same key, another body.
    let mut other = body.clone();
    other["bestellreferenz"] = json!("WEB-2026-000124");
    let (status, refused) = post_order(&http, &base, Some("k-1"), &other).await;
    assert_eq!(status, 422, "{refused}");
    assert_eq!(refused["code"], "idempotency_key_reused");
}

/// One order replayed a hundred times concurrently yields one
/// Bestellung, one contract and one Anmeldung.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_hundred_concurrent_replays_conclude_one_contract() {
    let (pool, _pg) = test_pool().await;
    let productd = fake_productd(OffsetDateTime::now_utc() + time::Duration::days(14)).await;
    let base = serve(
        pool.clone(),
        config(r#"vertragsschluss = "mit_bestellung""#, &productd),
    )
    .await;
    let http = reqwest::Client::new();
    let body = order(Uuid::new_v4(), &rechtsdokumente(&http, &base).await);
    let mut runs = Vec::new();
    for _ in 0..100 {
        let (http, base, body) = (http.clone(), base.clone(), body.clone());
        runs.push(tokio::spawn(async move {
            post_order(&http, &base, Some("k-race"), &body).await
        }));
    }
    for r in runs {
        let (status, body) = r.await.unwrap();
        assert!(
            status == 201 || (status == 409 && body["code"] == "idempotency_request_in_flight"),
            "{status} {body}"
        );
    }
    assert_eq!(count(&pool, "SELECT count(*) FROM bestellungen").await, 1);
    assert_eq!(
        count(&pool, "SELECT count(*) FROM versorgungsvertraege").await,
        1
    );
    assert_eq!(owed(&pool, "LIEFERBEGINN").await, 1);
}

/// A refused order stores nothing and names why.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_refused_order_stores_nothing_and_names_why() {
    let (pool, _pg) = test_pool().await;
    let productd = fake_productd(OffsetDateTime::now_utc() + time::Duration::days(14)).await;
    let base = serve(
        pool.clone(),
        config(r#"vertragsschluss = "mit_bestellung""#, &productd),
    )
    .await;
    let http = reqwest::Client::new();
    let docs = rechtsdokumente(&http, &base).await;

    let mut unbekannt = docs.clone();
    unbekannt[1].1 = "ff".repeat(32);
    let (status, body) = post_order(
        &http,
        &base,
        Some("k-a"),
        &order(Uuid::new_v4(), &unbekannt),
    )
    .await;
    assert_eq!(
        (status, body["code"].as_str()),
        (422, Some("dokument_unbekannt")),
        "{body}"
    );

    let mut weiter = order(Uuid::new_v4(), &docs);
    weiter["button_beschriftung"] = json!("Weiter");
    let (status, body) = post_order(&http, &base, Some("k-b"), &weiter).await;
    assert_eq!(
        (status, body["code"].as_str()),
        (422, Some("bestellbutton_nicht_zulaessig"))
    );

    let mut leer = order(Uuid::new_v4(), &docs);
    leer["angezeigte_informationen"]["gesamtpreis"] = Value::Null;
    let (status, body) = post_order(&http, &base, Some("k-c"), &leer).await;
    assert_eq!(
        (status, body["code"].as_str()),
        (422, Some("bestellnachweis_unvollstaendig"))
    );
    assert_eq!(
        body["fehlend"],
        json!(["angezeigte_informationen.gesamtpreis"])
    );

    // Without the express request the Lieferbeginn waits for the end
    // of the Widerrufsfrist — 2027-03-01 is far enough, so ask for sooner.
    let mut ohne = order(Uuid::new_v4(), &docs);
    ohne["lieferung_in_widerrufsfrist_verlangt"] = json!({ "verlangt": false });
    ohne["gewuenschter_lieferbeginn"] = json!("2027-03-01");
    let (status, _) = post_order(&http, &base, Some("k-d"), &ohne).await;
    assert_eq!(status, 201, "a Lieferbeginn after the Frist is admitted");

    assert_eq!(
        count(&pool, "SELECT count(*) FROM bestellnachweise").await,
        1
    );
}

/// A registered document resolves by the hash an order cites, to the
/// bytes it was registered with; registering the same bytes again is a
/// replay, not a second version.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_registered_agb_resolves_by_its_hash() {
    let (pool, _pg) = test_pool().await;
    let base = serve(pool.clone(), config("", "http://127.0.0.1:1")).await;
    let http = reqwest::Client::new();
    let text = "AGB der Stadtwerke, Fassung 1";
    let put = |status: u16| {
        let http = http.clone();
        let base = base.clone();
        async move {
            let resp = http
                .put(format!("{base}/api/v1/rechtsdokumente/AGB"))
                .json(&json!({ "text": text, "gueltig_ab": "2026-11-01" }))
                .send()
                .await
                .unwrap();
            assert_eq!(resp.status().as_u16(), status);
            resp.json::<Value>().await.unwrap()
        }
    };
    let first = put(201).await;
    let again = put(200).await;
    assert_eq!(first["sha256"], again["sha256"]);
    let sha = first["sha256"].as_str().unwrap();
    let resp = http
        .get(format!("{base}/api/v1/rechtsdokumente/{sha}"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    assert_eq!(resp.text().await.unwrap(), text);
    assert_eq!(
        count(&pool, "SELECT count(*) FROM rechtsdokumente").await,
        1
    );
    let unknown = http
        .get(format!("{base}/api/v1/rechtsdokumente/{}", "ff".repeat(32)))
        .send()
        .await
        .unwrap();
    assert_eq!(unknown.status().as_u16(), 404);
}

/// § 357a Abs. 2 Satz 1 Nr. 1 BGB: without the consumer's express
/// request, supply cannot start inside the Widerrufsfrist; the answer names
/// the day after it ends. With the request the same date is admitted.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn without_the_request_supply_cannot_start_inside_the_widerrufsfrist() {
    let (pool, _pg) = test_pool().await;
    let productd = fake_productd(OffsetDateTime::now_utc() + time::Duration::days(14)).await;
    let base = serve(
        pool.clone(),
        config(r#"vertragsschluss = "mit_bestellung""#, &productd),
    )
    .await;
    let http = reqwest::Client::new();
    let docs = rechtsdokumente(&http, &base).await;
    let heute = mako_fristen::heute();
    let frist = mako_fristen::vorlauf::widerrufsfrist(
        heute,
        Some(heute),
        mako_fristen::HolidayCalendar::BdewMaKo,
    );
    // Inside the Widerrufsfrist, and no earlier than the Anmeldung's own lead
    // time allows — the order is held to both.
    let innerhalb = mako_fristen::vorlauf::fruehester_lieferbeginn(
        mako_fristen::Sparte::Strom,
        true,
        heute,
        mako_fristen::HolidayCalendar::BdewMaKo,
    )
    .expect("supply start");
    assert!(
        innerhalb <= frist.ende,
        "the lead time ends inside the Widerrufsfrist"
    );
    let innerhalb = innerhalb.to_string();

    let mut ohne = order(Uuid::new_v4(), &docs);
    ohne["lieferung_in_widerrufsfrist_verlangt"] = json!({ "verlangt": false });
    ohne["gewuenschter_lieferbeginn"] = json!(heute.to_string());
    let (status, body) = post_order(&http, &base, Some("k-ohne"), &ohne).await;
    assert_eq!(
        (status, body["code"].as_str()),
        (422, Some("lieferbeginn_zu_frueh")),
        "{body}"
    );
    assert_eq!(
        body["fruehestens"],
        frist.ende.next_day().unwrap().to_string()
    );
    assert_eq!(
        count(&pool, "SELECT count(*) FROM bestellnachweise").await,
        0
    );

    let offered = body["fruehestens"].clone();
    let proposal = http.get(format!("{base}/api/v1/lieferbeginn/fruehestens?sparte=STROM&verbraucher=true&belehrung_angezeigt=true"))
        .send().await.unwrap().error_for_status().unwrap().json::<Value>().await.unwrap();
    assert_eq!(proposal["fruehestens"], offered);
    let invalid = http
        .get(format!(
            "{base}/api/v1/lieferbeginn/fruehestens?sparte=UNKNOWN"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(invalid.status().as_u16(), 422);
    let invalid = invalid.json::<Value>().await.unwrap();
    assert_eq!(invalid["code"], "sparte_ungueltig");
    assert!(invalid.get("fruehestens").is_none());
    ohne["gewuenschter_lieferbeginn"] = json!(frist.ende.to_string());
    let (status, previous) = post_order(&http, &base, Some("k-ohne"), &ohne).await;
    assert_eq!(status, 422, "{previous}");
    assert_eq!(previous["fruehestens"], offered);
    ohne["gewuenschter_lieferbeginn"] = offered;
    let (status, accepted) = post_order(&http, &base, Some("k-ohne"), &ohne).await;
    assert_eq!(status, 201, "{accepted}");

    let mut mit = order(Uuid::new_v4(), &docs);
    mit["gewuenschter_lieferbeginn"] = json!(innerhalb);
    let (status, body) = post_order(&http, &base, Some("k-mit"), &mit).await;
    assert_eq!(status, 201, "the express request admits it: {body}");
}

/// A customer switches onto the frozen offer's product: the body carries none,
/// and neither a Preisgarantie nor today is up for choice.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_customer_switch_takes_its_product_from_the_offer() {
    use super::dispatch_integration::{activate, make_kunde, vertrag_input};
    let (pool, _pg) = test_pool().await;
    let base = serve(
        pool.clone(),
        config(
            "",
            &fake_productd(OffsetDateTime::now_utc() + time::Duration::days(3)).await,
        ),
    )
    .await;
    let kunde = make_kunde(&pool, TENANT).await;
    let heute = mako_fristen::heute();
    let contract = vertragd::pg::insert_versorgungsvertrag(
        &pool,
        kunde,
        TENANT,
        TENANT,
        &vertrag_input("switch"),
    )
    .await
    .unwrap();
    activate(&pool, contract.id).await;
    sqlx::query("UPDATE vertragskomponenten SET lieferbeginn=$2 WHERE vertrag_id=$1")
        .bind(contract.id)
        .bind(heute - time::Duration::days(30))
        .execute(&pool)
        .await
        .unwrap();
    let komp: Uuid = sqlx::query_scalar("SELECT id FROM vertragskomponenten WHERE vertrag_id=$1")
        .bind(contract.id)
        .fetch_one(&pool)
        .await
        .unwrap();
    let http = reqwest::Client::new();
    let post = async |body: Value| {
        let r = http
            .post(format!(
                "{base}/api/v1/vertraege/{}/tarifwechsel/angebot",
                contract.id
            ))
            .json(&body)
            .send()
            .await
            .unwrap();
        (
            r.status().as_u16(),
            r.json::<Value>().await.unwrap_or_default(),
        )
    };
    let tag = |n: i64| (heute + time::Duration::days(n)).to_string();
    let body =
        |ab: String| json!({ "komp_id": komp, "angebot_id": Uuid::nil(), "wirksamkeit": ab });

    let mut free = body(tag(40));
    free["new_product_code"] = json!("STROM-MITARBEITER");
    assert_eq!(post(free).await.0, 422, "a product is not the caller's");
    let (status, answer) = post(body(tag(0))).await;
    assert_eq!(status, 422, "{answer}");
    assert_eq!(answer["code"], "effective_date_not_future");

    sqlx::query("UPDATE versorgungsvertraege SET preisgarantie_bis=$2 WHERE id=$1")
        .bind(contract.id)
        .bind(heute + time::Duration::days(60))
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(post(body(tag(40))).await.0, 422, "the Preisgarantie holds");
    let (status, answer) = post(body(tag(61))).await;
    assert_eq!(status, 200, "{answer}");
    let slice: (String, String) = sqlx::query_as(
        "SELECT product_code, initiator FROM komponenten_produkte
          WHERE komp_id=$1 ORDER BY gueltig_von DESC LIMIT 1",
    )
    .bind(komp)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(slice, ("STROM-OEKO-24".to_owned(), "KUNDE".to_owned()));
}

/// Under `mit_annahme` the contract exists only after the operator's
/// acceptance, and an order refused closes with its event.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn under_mit_annahme_the_contract_exists_only_after_acceptance() {
    let (pool, _pg) = test_pool().await;
    let productd = fake_productd(OffsetDateTime::now_utc() + time::Duration::days(14)).await;
    let base = serve(
        pool.clone(),
        config(r#"vertragsschluss = "mit_annahme""#, &productd),
    )
    .await;
    let http = reqwest::Client::new();
    let docs = rechtsdokumente(&http, &base).await;
    let customer = super::dispatch_integration::make_kunde(&pool, TENANT).await;
    let mut input = order(Uuid::new_v4(), &docs);
    input["kunde"]["customer_id"] = json!(customer);
    let (status, b) = post_order(&http, &base, Some("k-1"), &input).await;
    assert_eq!(status, 202, "{b}");
    assert_eq!(
        count(&pool, "SELECT count(*) FROM versorgungsvertraege").await,
        0
    );
    assert!(matches!(
        vertragd::pg::anonymize_kunde(&pool, customer, TENANT, "operator", Some("override"), true)
            .await
            .unwrap(),
        vertragd::pg::gdpr::ErasureOutcome::PendingOrder
    ));
    let id = b["bestellung_id"].as_str().unwrap();
    let r: Value = http
        .post(format!("{base}/api/v1/bestellungen/{id}/annehmen"))
        .json(&json!({ "bonitaet_ref": "SCHUFA-4711" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(r["status"], "ANGENOMMEN", "{r}");
    assert_eq!(
        count(&pool, "SELECT count(*) FROM versorgungsvertraege").await,
        1
    );
    assert_eq!(owed(&pool, "LIEFERBEGINN").await, 1);

    let (_, b2) = post_order(&http, &base, Some("k-2"), &order(Uuid::new_v4(), &docs)).await;
    let id2 = b2["bestellung_id"].as_str().unwrap();
    let resp = http
        .post(format!("{base}/api/v1/bestellungen/{id2}/ablehnen"))
        .json(&json!({ "grund": "Bonität" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    assert_eq!(
        events(&pool, "de.mako.vertrag.bestellung.abgelehnt").await,
        1
    );
    assert_eq!(
        count(&pool, "SELECT count(*) FROM versorgungsvertraege").await,
        1
    );
}

// ── Widerruf ──────────────────────────────────────────────────────────────────

/// Conclude one order; the contract id.
async fn concluded(
    http: &reqwest::Client,
    base: &str,
    key: &str,
    bestellt_am: OffsetDateTime,
) -> Uuid {
    let mut body = order(Uuid::new_v4(), &rechtsdokumente(http, base).await);
    body["bestellt_am"] = json!(
        bestellt_am
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap()
    );
    let (status, r) = post_order(http, base, Some(key), &body).await;
    assert_eq!(status, 201, "{r}");
    r["vertrag_id"].as_str().unwrap().parse().unwrap()
}

/// The instant `tage` days ago.
fn vor_tagen(tage: i64) -> OffsetDateTime {
    OffsetDateTime::now_utc() - time::Duration::days(tage)
}

/// Move a contract's Vertragsschluss to `am`, the instant its order was placed
/// at; the Frist the function computes for it. The Belehrung is the order's
/// own day, so both ends of the Frist's start move together.
async fn zurueckdatieren(
    pool: &PgPool,
    vertrag: Uuid,
    am: OffsetDateTime,
) -> mako_fristen::vorlauf::Widerrufsfrist {
    sqlx::query("UPDATE versorgungsvertraege SET vertragsschluss_am = $2 WHERE id = $1")
        .bind(vertrag)
        .bind(am)
        .execute(pool)
        .await
        .unwrap();
    let schluss = mako_fristen::berlin_date(am);
    mako_fristen::vorlauf::widerrufsfrist(
        schluss,
        Some(schluss),
        mako_fristen::HolidayCalendar::BdewMaKo,
    )
}

fn widerruf(abgesendet: OffsetDateTime) -> Value {
    json!({
        "name": "Erika Mustermann",
        "vertrag": "VV-2026-00000001",
        "bestaetigung_an": "erika@example.org",
        "kanal": "WIDERRUFSFUNKTION",
        "abgesendet_am": abgesendet.format(&time::format_description::well_known::Rfc3339).unwrap(),
    })
}

async fn assert_withdrawal_events(pool: &PgPool, expected: &[(&str, &str)]) {
    let events: Vec<Value> = sqlx::query_scalar(
        "SELECT envelope FROM event_outbox WHERE ce_type = 'de.mako.vertrag.widerruf.eingegangen'
         ORDER BY envelope->>'dataschema'",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    assert_eq!(events.len(), expected.len());
    for (event, (profile, state)) in events.iter().zip(expected) {
        let data = &event["data"];
        if *profile == "local" {
            assert!(data.get("profile").is_none());
            assert_eq!(data["widerruf"]["rechtzeitig"], false);
            assert!(
                event["dataschema"]
                    .as_str()
                    .unwrap()
                    .ends_with("de.mako.vertrag.widerruf.eingegangen.json")
            );
            continue;
        }
        assert_eq!(data["profile"], *profile);
        assert_eq!(data["state"], *state);
        assert_eq!(data["reason"]["code"], "withdrawn");
        let fact = &data["extensions"]["de.mako"];
        assert_eq!(event["correlationid"], fact["bestellung_id"]);
        assert_eq!(event["causationid"], fact["widerruf"]["widerruf_id"]);
        assert_eq!(data["client_reference"], fact["bestellreferenz"]);
        if *profile == "order@1" {
            assert_eq!(event["subject"], data["client_reference"]);
            assert_eq!(data["items"][0]["id"], "supply-1");
        } else {
            assert_eq!(event["subject"], data["product"]["id"]);
            assert_eq!(data["effective"]["zone"], "Europe/Berlin");
        }
    }
    if let [order, product] = events.as_slice() {
        assert_ne!(order["id"], product["id"]);
        assert_eq!(order["correlationid"], product["correlationid"]);
        assert_eq!(order["causationid"], product["causationid"]);
    }
}

async fn post_widerruf(http: &reqwest::Client, url: String, body: &Value) -> (u16, Value) {
    let resp = http.post(url).json(body).send().await.unwrap();
    (resp.status().as_u16(), resp.json().await.unwrap())
}

/// Sent on the last day of the Frist
/// (§ 355 Abs. 1 Satz 5 BGB: the sending decides), before Lieferbeginn — the
/// Anmeldung is withdrawn on the Stornierung path, the contract is
/// `WIDERRUFEN`, the Eingangsbestätigung and the event are owed. A second
/// Widerruf is answered with the first.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_widerruf_sent_on_the_last_day_before_lieferbeginn_withdraws_the_anmeldung() {
    let (pool, _pg) = test_pool().await;
    let productd = fake_productd(OffsetDateTime::now_utc() + time::Duration::days(14)).await;
    let base = serve(
        pool.clone(),
        config(r#"vertragsschluss = "mit_bestellung""#, &productd),
    )
    .await;
    let http = reqwest::Client::new();
    let am = vor_tagen(40);
    let vertrag = concluded(&http, &base, "k-1", am).await;
    let frist = zurueckdatieren(&pool, vertrag, am).await;
    let letzter_tag = mako_fristen::berlin_at(frist.ende, time::macros::time!(21:30));

    let (status, r) = post_widerruf(
        &http,
        format!("{base}/api/v1/vertraege/{vertrag}/widerruf"),
        &widerruf(letzter_tag),
    )
    .await;
    assert_eq!(status, 201, "{r}");
    assert_eq!(r["rechtzeitig"], true);
    assert_eq!(r["wirkung"], "STORNIERT");
    assert_withdrawal_events(
        &pool,
        &[
            ("order@1", "cancelled"),
            ("product-lifecycle@1", "cancelled"),
        ],
    )
    .await;
    assert_eq!(
        r["wertersatz_geschuldet"],
        Value::Null,
        "nothing was delivered"
    );
    let status: String =
        sqlx::query_scalar("SELECT status FROM versorgungsvertraege WHERE id = $1")
            .bind(vertrag)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(status, "WIDERRUFEN");
    assert_eq!(
        owed(&pool, "LIEFERBEGINN").await,
        0,
        "the Anmeldung is parked"
    );
    assert_eq!(
        count(&pool, "SELECT count(*) FROM event_outbox WHERE event_id LIKE '%DOKUMENT:WIDERRUFSBESTAETIGUNG:%'").await,
        1
    );
    let (status, again) = post_widerruf(
        &http,
        format!("{base}/api/v1/vertraege/{vertrag}/widerruf"),
        &widerruf(letzter_tag),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(again["widerruf_id"], r["widerruf_id"]);
    assert_eq!(
        events(&pool, "de.mako.vertrag.widerruf.eingegangen").await,
        2
    );
    assert_eq!(
        events(&pool, mako_events::vertrag::LIEFERBEGINN_STORNIERT).await,
        0,
        "the Widerruf announces the cancellation itself, once"
    );
    super::capture_sales_events(&pool).await;
}

/// A Widerruf before Lieferbeginn withdraws no Anmeldung that already left
/// for the market: the component it ends names the open market process
/// (`storno_anmeldung`), announced for the person who has to stornieren it
/// — otherwise the Netzbetreiber's answer meets a withdrawn contract and
/// nobody is waiting on it. The contract records the credential that
/// recorded the Widerruf.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_widerruf_keeps_an_anmeldung_already_sent_on_record() {
    let (pool, _pg) = test_pool().await;
    let productd = fake_productd(OffsetDateTime::now_utc() + time::Duration::days(14)).await;
    let base = serve(
        pool.clone(),
        config(r#"vertragsschluss = "mit_bestellung""#, &productd),
    )
    .await;
    let http = reqwest::Client::new();
    let am = vor_tagen(40);
    let vertrag = concluded(&http, &base, "k-sent", am).await;
    let frist = zurueckdatieren(&pool, vertrag, am).await;
    sqlx::query(
        "UPDATE vertragskomponenten SET status = 'ANGEMELDET', mako_process_id = 'P-WIDERRUF'
          WHERE vertrag_id = $1",
    )
    .bind(vertrag)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("UPDATE versorgungsvertraege SET status = 'IN_BEARBEITUNG' WHERE id = $1")
        .bind(vertrag)
        .execute(&pool)
        .await
        .unwrap();

    let (status, r) = post_widerruf(
        &http,
        format!("{base}/api/v1/vertraege/{vertrag}/widerruf"),
        &widerruf(mako_fristen::berlin_at(
            frist.ende,
            time::macros::time!(21:30),
        )),
    )
    .await;
    assert_eq!(status, 201, "{r}");
    assert_eq!(r["wirkung"], "STORNIERT");

    let mark: Option<String> = sqlx::query_scalar(
        "SELECT storno_anmeldung FROM vertragskomponenten WHERE vertrag_id = $1",
    )
    .bind(vertrag)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(mark.as_deref(), Some("OFFEN"));
    let announced: Vec<Value> =
        sqlx::query_scalar("SELECT envelope FROM event_outbox WHERE ce_type = $1")
            .bind(mako_events::vertrag::STORNIERUNG_MARKTPROZESS)
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(announced.len(), 1, "{announced:?}");
    assert_eq!(announced[0]["data"]["process_id"], "P-WIDERRUF");
    assert_eq!(announced[0]["data"]["stand"], "offen");
    let (status, von): (String, Option<String>) =
        sqlx::query_as("SELECT status, storniert_von FROM versorgungsvertraege WHERE id = $1")
            .bind(vertrag)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(status, "WIDERRUFEN");
    assert!(von.is_some_and(|sub| !sub.is_empty()));
}

/// A Widerruf before Lieferbeginn on a contract the market already refused a
/// component of ends the contract `WIDERRUFEN` and over: the refused
/// component keeps the market's answer, the open one ends, and the contract
/// is completed — the Stornierung path stores `ABGELEHNT` without a
/// completion for such a contract, and a withdrawn contract left open is one
/// the closing worker never reaches. The withdrawal is announced once, by the
/// Widerruf.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_widerruf_on_a_contract_with_a_refused_component_completes_it() {
    let (pool, _pg) = test_pool().await;
    let productd = productd_for(OffsetDateTime::now_utc() + time::Duration::days(14), true).await;
    let base = serve(
        pool.clone(),
        config(r#"vertragsschluss = "mit_bestellung""#, &productd),
    )
    .await;
    let http = reqwest::Client::new();
    let am = vor_tagen(40);
    let mut body = order(Uuid::new_v4(), &rechtsdokumente(&http, &base).await);
    body["bestellt_am"] = json!(
        am.format(&time::format_description::well_known::Rfc3339)
            .unwrap()
    );
    let mut second = body["items"][0].clone();
    second["id"] = json!("supply-2");
    second["malo_id"] = json!("51238696020");
    body["items"].as_array_mut().unwrap().push(second);
    let (status, receipt) = post_order(&http, &base, Some("k-mix"), &body).await;
    assert_eq!(status, 201, "{receipt}");
    let vertrag: Uuid = receipt["vertrag_id"].as_str().unwrap().parse().unwrap();
    let frist = zurueckdatieren(&pool, vertrag, am).await;
    sqlx::query(
        "UPDATE vertragskomponenten SET status = 'ABGELEHNT'
          WHERE vertrag_id = $1 AND order_item_id = 'supply-1'",
    )
    .bind(vertrag)
    .execute(&pool)
    .await
    .unwrap();

    let (status, r) = post_widerruf(
        &http,
        format!("{base}/api/v1/vertraege/{vertrag}/widerruf"),
        &widerruf(mako_fristen::berlin_at(
            frist.ende,
            time::macros::time!(21:30),
        )),
    )
    .await;
    assert_eq!(status, 201, "{r}");
    assert_eq!(r["wirkung"], "STORNIERT");

    let (status, completed): (String, bool) = sqlx::query_as(
        "SELECT status, completed_at IS NOT NULL FROM versorgungsvertraege WHERE id = $1",
    )
    .bind(vertrag)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!((status.as_str(), completed), ("WIDERRUFEN", true));
    let komponenten: Vec<String> = sqlx::query_scalar(
        "SELECT status FROM vertragskomponenten WHERE vertrag_id = $1 ORDER BY order_item_id",
    )
    .bind(vertrag)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(komponenten, ["ABGELEHNT", "STORNIERT"]);
    assert_eq!(owed(&pool, "LIEFERBEGINN").await, 0);
    assert_withdrawal_events(
        &pool,
        &[
            ("order@1", "cancelled"),
            ("product-lifecycle@1", "cancelled"),
        ],
    )
    .await;
    assert_eq!(
        events(&pool, mako_events::vertrag::LIEFERBEGINN_STORNIERT).await,
        0,
        "the Widerruf announces the cancellation itself, once"
    );
}

/// One day late is recorded, its receipt confirmed, and refused with
/// the dates.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_late_widerruf_is_refused_with_the_dates() {
    let (pool, _pg) = test_pool().await;
    let productd = fake_productd(OffsetDateTime::now_utc() + time::Duration::days(14)).await;
    let base = serve(
        pool.clone(),
        config(r#"vertragsschluss = "mit_bestellung""#, &productd),
    )
    .await;
    let http = reqwest::Client::new();
    let am = vor_tagen(40);
    let vertrag = concluded(&http, &base, "k-1", am).await;
    let frist = zurueckdatieren(&pool, vertrag, am).await;
    let zu_spaet =
        mako_fristen::berlin_at(frist.ende.next_day().unwrap(), time::macros::time!(09:00));
    let (status, r) = post_widerruf(
        &http,
        format!("{base}/api/v1/vertraege/{vertrag}/widerruf"),
        &widerruf(zu_spaet),
    )
    .await;
    assert_eq!(status, 422, "{r}");
    assert_eq!(r["code"], "widerrufsfrist_abgelaufen");
    assert_withdrawal_events(&pool, &[("local", "")]).await;
    assert_eq!(r["frist"]["ende"], frist.ende.to_string());
    let status: String =
        sqlx::query_scalar("SELECT status FROM versorgungsvertraege WHERE id = $1")
            .bind(vertrag)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_ne!(status, "WIDERRUFEN");
    assert_eq!(
        count(
            &pool,
            "SELECT count(*) FROM widerrufe WHERE NOT rechtzeitig"
        )
        .await,
        1
    );
}

/// After Lieferbeginn supply ends on the
/// Lieferende path, and Wertersatz is owed because the record holds the
/// express request and the Nr. 3 information.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn after_lieferbeginn_supply_ends_on_the_lieferende_path() {
    let (pool, _pg) = test_pool().await;
    let productd = fake_productd(OffsetDateTime::now_utc() + time::Duration::days(14)).await;
    let base = serve(
        pool.clone(),
        config(r#"vertragsschluss = "mit_bestellung""#, &productd),
    )
    .await;
    let http = reqwest::Client::new();
    let am = vor_tagen(5);
    let vertrag = concluded(&http, &base, "k-1", am).await;
    zurueckdatieren(&pool, vertrag, am).await;
    // Supply has begun.
    sqlx::query("UPDATE versorgungsvertraege SET status = 'AKTIV' WHERE id = $1")
        .bind(vertrag)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE vertragskomponenten SET status = 'AKTIV', lieferbeginn = heute() - 2 WHERE vertrag_id = $1",
    )
    .bind(vertrag)
    .execute(&pool)
    .await
    .unwrap();
    let (status, r) = post_widerruf(
        &http,
        format!("{base}/api/v1/vertraege/{vertrag}/widerruf"),
        &widerruf(OffsetDateTime::now_utc() - time::Duration::minutes(5)),
    )
    .await;
    assert_eq!(status, 201, "{r}");
    assert_eq!(r["wirkung"], "LIEFERENDE");
    assert_withdrawal_events(&pool, &[("product-lifecycle@1", "pendingTerminate")]).await;
    assert_eq!(r["wertersatz_geschuldet"], true);
    assert_eq!(owed(&pool, "LIEFERENDE").await, 1);
    sqlx::query("UPDATE vertragskomponenten SET lieferende=heute()-1 WHERE vertrag_id=$1")
        .bind(vertrag)
        .execute(&pool)
        .await
        .unwrap();
    vertragd::workers::ablauf(&pool, &config("", ""))
        .await
        .unwrap();
    let ended: Value =
        sqlx::query_scalar("SELECT envelope->'data' FROM event_outbox WHERE ce_type=$1")
            .bind(mako_events::vertrag::BELIEFERUNG_BEENDET)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(ended["reason"]["code"], "withdrawn");
    assert_eq!(ended["extensions"]["de.mako"]["status"], "WIDERRUFEN");
    vertragd::workers::ablauf(&pool, &config("", ""))
        .await
        .unwrap();
    let remaining: i64 = sqlx::query_scalar("SELECT count(*) FROM event_outbox WHERE ce_type=$1")
        .bind(mako_events::vertrag::BELIEFERUNG_BEENDET)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(remaining, 1);
}

/// A Widerruf of an order not yet accepted closes it `WIDERRUFEN` —
/// no contract, no Anmeldung.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn an_unaccepted_bestellung_closes_widerrufen() {
    let (pool, _pg) = test_pool().await;
    let productd = fake_productd(OffsetDateTime::now_utc() + time::Duration::days(14)).await;
    let base = serve(
        pool.clone(),
        config(r#"vertragsschluss = "mit_annahme""#, &productd),
    )
    .await;
    let http = reqwest::Client::new();
    let docs = rechtsdokumente(&http, &base).await;
    let customer = super::dispatch_integration::make_kunde(&pool, TENANT).await;
    let mut input = order(Uuid::new_v4(), &docs);
    input["kunde"]["customer_id"] = json!(customer);
    let (status, b) = post_order(&http, &base, Some("k-1"), &input).await;
    assert_eq!(status, 202, "{b}");
    let id = b["bestellung_id"].as_str().unwrap();
    let (status, r) = post_widerruf(
        &http,
        format!("{base}/api/v1/bestellungen/{id}/widerruf"),
        &widerruf(OffsetDateTime::now_utc() - time::Duration::minutes(1)),
    )
    .await;
    assert_eq!(status, 201, "{r}");
    assert_eq!(r["wirkung"], "BESTELLUNG_GESCHLOSSEN");
    assert_withdrawal_events(&pool, &[("order@1", "cancelled")]).await;
    let status: String = sqlx::query_scalar("SELECT status FROM bestellungen WHERE id = $1::uuid")
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(status, "WIDERRUFEN");
    assert_eq!(
        count(&pool, "SELECT count(*) FROM versorgungsvertraege").await,
        0
    );
    let export = vertragd::pg::gdpr_export(&pool, customer, TENANT)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(export.bestellnachweise.len(), 1);
    assert_eq!(export.widerrufe.len(), 1);
    assert!(matches!(
        vertragd::pg::anonymize_kunde(&pool, customer, TENANT, "operator", None, false)
            .await
            .unwrap(),
        vertragd::pg::gdpr::ErasureOutcome::Anonymized {
            correspondence_until: Some(_),
            ..
        }
    ));
}

/// The order answer names the Kunde, a second order for that Kunde concludes
/// under the same one, and an order naming a Kunde this deployment does not
/// hold is refused before anything is stored.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_second_order_for_the_same_kunde_makes_no_second_kunde() {
    let (pool, _pg) = test_pool().await;
    let productd = fake_productd(OffsetDateTime::now_utc() + time::Duration::days(14)).await;
    let base = serve(
        pool.clone(),
        config(r#"vertragsschluss = "mit_bestellung""#, &productd),
    )
    .await;
    let http = reqwest::Client::new();
    let docs = rechtsdokumente(&http, &base).await;

    let (status, first) =
        post_order(&http, &base, Some("k-a"), &order(Uuid::new_v4(), &docs)).await;
    assert_eq!(status, 201, "{first}");
    let customer_id = first["customer_id"]
        .as_str()
        .expect("the answer names the Kunde");

    let mut second = order(Uuid::new_v4(), &docs);
    second["bestellreferenz"] = json!("WEB-2026-000124");
    second["kunde"]["customer_id"] = json!(customer_id);
    let (status, answer) = post_order(&http, &base, Some("k-b"), &second).await;
    assert_eq!(status, 201, "{answer}");
    assert_eq!(answer["customer_id"], customer_id);
    assert_ne!(answer["vertrag_id"], first["vertrag_id"]);
    assert_eq!(count(&pool, "SELECT COUNT(*) FROM kunden").await, 1);

    let mut unknown = order(Uuid::new_v4(), &docs);
    unknown["bestellreferenz"] = json!("WEB-2026-000125");
    unknown["kunde"]["customer_id"] = json!(Uuid::new_v4());
    let (status, refusal) = post_order(&http, &base, Some("k-c"), &unknown).await;
    assert_eq!(status, 422, "{refusal}");
    assert_eq!(refusal["code"], "kunde_unbekannt");
    assert_eq!(
        count(&pool, "SELECT COUNT(*) FROM versorgungsvertraege").await,
        2
    );

    let id = Uuid::parse_str(customer_id).unwrap();
    let export = vertragd::pg::gdpr_export(&pool, id, TENANT)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(export.bestellnachweise.len(), 2);
    assert_eq!(
        count(
            &pool,
            "SELECT count(*) FROM bestellungen WHERE auftrag ? 'kunde'"
        )
        .await,
        0
    );
    let result =
        vertragd::pg::anonymize_kunde(&pool, id, TENANT, "operator", Some("test override"), true)
            .await
            .unwrap();
    let vertragd::pg::gdpr::ErasureOutcome::Anonymized {
        correspondence_until: Some(until),
        ..
    } = result
    else {
        panic!("received orders remain in the evidence store")
    };
    assert_eq!(until.year(), mako_fristen::heute().year() + 6);
    let audit: (String,time::Date) = sqlx::query_as(
        "SELECT retention_basis,correspondence_until FROM anonymization_log WHERE tenant=$1 AND customer_id=$2"
    ).bind(TENANT).bind(id).fetch_one(&pool).await.unwrap();
    assert_eq!(
        audit,
        (vertragd::pg::gdpr::CORRESPONDENCE_BASIS.to_owned(), until)
    );
    let event: Value = sqlx::query_scalar("SELECT envelope FROM event_outbox WHERE ce_type=$1")
        .bind(mako_events::vertrag::PARTY_ERASED)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        event["data"]["retained"],
        json!([{
            "category": "received-correspondence",
            "basis": audit.0,
            "until": audit.1.to_string(),
        }])
    );
    assert_eq!(event["data"]["also_known_as"].as_array().unwrap().len(), 2);
    assert!(event["data"].get("confirm_to").is_none());
    super::capture_sales_events(&pool).await;
    for (statement, code) in [
        ("UPDATE anonymization_log SET requested_by='other'", "23001"),
        ("DELETE FROM anonymization_log", "23001"),
        ("INSERT INTO anonymization_log (tenant,customer_id,anonymized_fields,requested_by,correspondence_until)
          SELECT tenant,customer_id,anonymized_fields,requested_by,correspondence_until FROM anonymization_log", "23514"),
    ] {
        let error = sqlx::query(statement).execute(&pool).await.unwrap_err();
        assert_eq!(error.as_database_error().unwrap().code().as_deref(), Some(code));
    }
    // A later withdrawal extends the audited deadline once, even if all
    // editable personal data is already gone.
    sqlx::query("INSERT INTO widerrufe
        (tenant,vertrag_id,kanal,abgesendet_am,eingegangen_am,erklaerung,frist_ende,erloeschen,rechtzeitig)
        VALUES ($1,$2,'EMAIL',now(),now()+interval '1 year','{}',heute(),heute(),false)")
        .bind(TENANT)
        .bind(Uuid::parse_str(first["vertrag_id"].as_str().unwrap()).unwrap())
        .execute(&pool).await.unwrap();
    for _ in 0..2 {
        let result = vertragd::pg::anonymize_kunde(&pool, id, TENANT, "operator", None, true)
            .await
            .unwrap();
        assert!(
            matches!(result, vertragd::pg::gdpr::ErasureOutcome::Anonymized {
            correspondence_until: Some(date), ..
        } if date.year() == until.year() + 1)
        );
    }
    assert_eq!(
        count(&pool, "SELECT count(*) FROM anonymization_log").await,
        2
    );
    let dates: Vec<String> = sqlx::query_scalar(
        "SELECT envelope #>> '{data,retained,0,until}' FROM event_outbox WHERE ce_type=$1 ORDER BY 1"
    ).bind(mako_events::vertrag::PARTY_ERASED).fetch_all(&pool).await.unwrap();
    assert_eq!(
        dates,
        [until.to_string(), format!("{}-12-31", until.year() + 1)]
    );
    let (status, refusal) = post_order(&http, &base, Some("k-d"), &second).await;
    assert_eq!(status, 422);
    assert_eq!(refusal["code"], "kunde_unbekannt");
    assert_eq!(
        count(&pool, "SELECT count(*) FROM bestellnachweise").await,
        2
    );
}

/// A market Stornierung of an item's Anmeldung (55023) reports that item
/// `cancelled` to its order, once per decision. An order with no item left is
/// `cancelled` with reason `withdrawn`; an item that is still answered keeps
/// the order open, and a delivered sibling makes it `partial`. Without the
/// event the partner's order stays `inProgress` for an Anmeldung that no
/// longer exists.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_market_stornierung_reports_the_withdrawal_to_its_order() {
    let (pool, _pg) = test_pool().await;
    let productd = productd_for(OffsetDateTime::now_utc() + time::Duration::days(14), true).await;
    let base = serve(
        pool.clone(),
        config(r#"vertragsschluss = "mit_bestellung""#, &productd),
    )
    .await;
    let http = reqwest::Client::new();
    let docs = rechtsdokumente(&http, &base).await;
    // The second item's answer: a Stornierung too, or a confirmation.
    for (n, second_storniert, settled) in [(0, true, "cancelled"), (1, false, "partial")] {
        let mut body = order(Uuid::new_v4(), &docs);
        let reference = format!("storno-{n}");
        body["bestellreferenz"] = json!(reference);
        body["gewuenschter_lieferbeginn"] = json!(format!("2027-0{}-01", n + 3));
        let mut second = body["items"][0].clone();
        second["id"] = json!("supply-2");
        second["malo_id"] = json!("51238696020");
        body["items"].as_array_mut().unwrap().push(second);
        let (status, receipt) = post_order(&http, &base, Some(&reference), &body).await;
        assert_eq!(status, 201, "{receipt}");
        let id: Uuid = receipt["vertrag_id"].as_str().unwrap().parse().unwrap();
        for (index, storniert) in [true, second_storniert].into_iter().enumerate() {
            let item = format!("supply-{}", index + 1);
            let process = format!("{reference}-{item}");
            let row = sqlx::query(
                "UPDATE vertragskomponenten SET mako_process_id=$1
                  WHERE vertrag_id=$2 AND order_item_id=$3",
            )
            .bind(&process)
            .bind(id)
            .bind(&item)
            .execute(&pool)
            .await
            .unwrap();
            assert_eq!(row.rows_affected(), 1);
            let cause = Uuid::new_v4().to_string();
            let data = if storniert {
                json!({"process_id":process,"pid":55023,"accepted":true,"outcome":"cancelled","antwortcode":"E15","codeliste":"S_0086"})
            } else {
                json!({"process_id":process,"accepted":true})
            };
            let ce = json!({"dataclassification":"confidential", "datacategory":"standard", "dataregulation":"GDPR",
                "specversion":"1.0","source":mako_service::source("marktd", TENANT),"id":cause,
                "type":mako_events::mako::PROCESS_COMPLETED,"data":data});
            // The same delivery again, then the same decision under a new id.
            let mut repeated = ce.clone();
            repeated["id"] = json!(Uuid::new_v4());
            for delivery in [&ce, &ce, &repeated] {
                let res = super::inbound_marker::signed_event(
                    http.post(format!("{base}/api/v1/events")),
                    delivery,
                )
                .send()
                .await
                .unwrap();
                assert_eq!(res.status().as_u16(), 200, "{}", res.text().await.unwrap());
            }
            let ce_type = if storniert {
                mako_events::vertrag::LIEFERBEGINN_STORNIERT
            } else {
                mako_events::vertrag::LIEFERBEGINN_BESTAETIGT
            };
            let envelopes: Vec<Value> = sqlx::query_scalar(
                "SELECT envelope FROM event_outbox
                  WHERE ce_type=$1 AND envelope->>'correlationid'=$2
                    AND envelope->'data'->>'profile'='order@1'
                  ORDER BY created_at",
            )
            .bind(ce_type)
            .bind(receipt["bestellung_id"].as_str().unwrap())
            .fetch_all(&pool)
            .await
            .unwrap();
            let expected = if storniert { index + 1 } else { 1 };
            assert_eq!(envelopes.len(), expected, "{envelopes:?}");
            let event = envelopes
                .iter()
                .find(|e| e["causationid"] == cause.as_str())
                .expect("the decision's own order event");
            assert_eq!(event["dataschema"], "urn:open-utility-stack:order:1");
            assert_eq!(event["subject"], reference);
            assert_eq!(event["data"]["client_reference"], reference);
            let items = event["data"]["items"].as_array().unwrap();
            if index == 0 {
                assert_eq!(event["data"]["state"], "inProgress");
                assert!(event["data"].get("reason").is_none(), "{event}");
                assert_eq!(items[1]["state"], "inProgress");
            } else {
                assert_eq!(event["data"]["state"], settled);
                assert_eq!(
                    event["data"]["reason"]["code"],
                    if second_storniert {
                        "withdrawn"
                    } else {
                        "other"
                    }
                );
                assert_eq!(
                    items[1]["state"],
                    if second_storniert {
                        "cancelled"
                    } else {
                        "completed"
                    }
                );
            }
            assert_eq!(items[0]["id"], "supply-1");
            assert_eq!(items[0]["state"], "cancelled");
            assert!(items[0].get("effective").is_none());
            if storniert {
                let detail = &event["data"]["extensions"]["de.mako"];
                assert_eq!(detail["vertrag_id"], receipt["vertrag_id"]);
                assert!(detail["komp_id"].is_string(), "{detail}");
                assert_eq!(detail["anlass"], "marktantwort");
                assert_eq!(detail["antwortcode"], "E15");
                assert_eq!(detail["codeliste"], "S_0086");
            }
            // The product ends `cancelled` only with the Stornierung that
            // leaves the whole contract STORNIERT, and then once.
            let products = product_cancellations(&pool, id).await;
            if index == 1 && second_storniert {
                assert_eq!(products.len(), 1, "{products:?}");
                let product = &products[0];
                assert_eq!(product["causationid"], cause.as_str());
                assert_eq!(product["correlationid"], receipt["bestellung_id"]);
                assert_eq!(product["data"]["previous_state"], "created");
                assert_eq!(product["data"]["reason"]["code"], "withdrawn");
                assert_eq!(
                    product["data"]["extensions"]["de.mako"]["anlass"],
                    "marktantwort"
                );
            } else {
                assert!(products.is_empty(), "{products:?}");
            }
        }
    }
}

/// The `product-lifecycle@1` `cancelled` transitions announced for a contract
/// under `de.mako.vertrag.lieferbeginn.storniert`.
async fn product_cancellations(pool: &PgPool, contract: Uuid) -> Vec<Value> {
    sqlx::query_scalar(
        "SELECT envelope FROM event_outbox
          WHERE ce_type=$1 AND envelope->>'subject'=$2
            AND envelope->>'dataschema'='urn:open-utility-stack:product-lifecycle:1'
            AND envelope->'data'->>'state'='cancelled'",
    )
    .bind(mako_events::vertrag::LIEFERBEGINN_STORNIERT)
    .bind(contract.to_string())
    .fetch_all(pool)
    .await
    .unwrap()
}

/// The `product-lifecycle@1` events that opened a contract's product stream.
async fn product_creations(pool: &PgPool, contract: Uuid) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM event_outbox
          WHERE envelope->>'subject'=$1
            AND envelope->'data'->>'profile'='product-lifecycle@1'
            AND envelope->'data'->>'state'='created'",
    )
    .bind(contract.to_string())
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn post_stornieren(http: &reqwest::Client, base: &str, contract: Uuid) -> (u16, Value) {
    let res = http
        .post(format!("{base}/api/v1/vertraege/{contract}/stornieren"))
        .send()
        .await
        .unwrap();
    let status = res.status().as_u16();
    (status, res.json().await.unwrap_or(Value::Null))
}

/// The contract's own Stornierung reports every item it ends `cancelled` to
/// the order, in the transaction that sets the status, and ends the product
/// `cancelled`. Each event says `anlass` = `vertragsstornierung` and carries
/// no Antwortcode: the market has confirmed nothing. Without the events the
/// partner's order stays `inProgress` and the product `created` for a
/// contract that no longer exists. A later market confirmation of the same
/// Stornierung announces nothing further.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_contract_stornierung_reports_the_withdrawal_to_its_order() {
    let (pool, _pg) = test_pool().await;
    let productd = productd_for(OffsetDateTime::now_utc() + time::Duration::days(14), true).await;
    let base = serve(
        pool.clone(),
        config(r#"vertragsschluss = "mit_bestellung""#, &productd),
    )
    .await;
    let http = reqwest::Client::new();
    let docs = rechtsdokumente(&http, &base).await;
    let mut body = order(Uuid::new_v4(), &docs);
    body["bestellreferenz"] = json!("vertrag-storno");
    let mut second = body["items"][0].clone();
    second["id"] = json!("supply-2");
    second["malo_id"] = json!("51238696020");
    body["items"].as_array_mut().unwrap().push(second);
    let (status, receipt) = post_order(&http, &base, Some("vertrag-storno"), &body).await;
    assert_eq!(status, 201, "{receipt}");
    let id: Uuid = receipt["vertrag_id"].as_str().unwrap().parse().unwrap();
    assert_eq!(
        product_creations(&pool, id).await,
        1,
        "the product stream is open before it is cancelled"
    );

    let (status, answer) = post_stornieren(&http, &base, id).await;
    assert_eq!(status, 200, "{answer}");
    assert_eq!(answer["status"], "STORNIERT");

    let announced = || {
        let pool = pool.clone();
        async move {
            sqlx::query_scalar::<_, Value>(
                "SELECT envelope FROM event_outbox WHERE ce_type=$1 ORDER BY created_at",
            )
            .bind(mako_events::vertrag::LIEFERBEGINN_STORNIERT)
            .fetch_all(&pool)
            .await
            .unwrap()
        }
    };
    let events = announced().await;
    let orders: Vec<&Value> = events
        .iter()
        .filter(|e| e["data"]["profile"] == "order@1")
        .collect();
    assert_eq!(events.len(), 3, "{events:?}");
    assert_eq!(orders.len(), 2, "one per component ended: {events:?}");
    let mut components = Vec::new();
    for event in &orders {
        assert_eq!(event["dataschema"], "urn:open-utility-stack:order:1");
        assert_eq!(event["subject"], "vertrag-storno");
        assert_eq!(event["correlationid"], receipt["bestellung_id"]);
        assert_eq!(
            event["causationid"], receipt["bestellung_id"],
            "no inbound event caused it"
        );
        let data = &event["data"];
        assert_eq!(data["state"], "cancelled");
        assert_eq!(data["reason"]["code"], "withdrawn");
        let items = data["items"].as_array().unwrap();
        assert_eq!(items.len(), 2);
        assert!(items.iter().all(|i| i["state"] == "cancelled"), "{items:?}");
        let detail = &data["extensions"]["de.mako"];
        assert_eq!(detail["vertrag_id"], receipt["vertrag_id"]);
        assert_eq!(detail["anlass"], "vertragsstornierung");
        assert!(detail["antwortcode"].is_null(), "{detail}");
        assert!(detail["codeliste"].is_null(), "{detail}");
        components.push(detail["komp_id"].as_str().unwrap().to_owned());
    }
    components.sort();
    components.dedup();
    assert_eq!(components.len(), 2, "each component is announced once");

    let products = product_cancellations(&pool, id).await;
    assert_eq!(products.len(), 1, "{products:?}");
    let product = &products[0]["data"];
    assert_eq!(product["profile"], "product-lifecycle@1");
    assert_eq!(product["previous_state"], "created");
    assert_eq!(product["reason"]["code"], "withdrawn");
    assert_eq!(product["product"]["id"], receipt["vertrag_id"]);
    // The Berlin date is read on both sides of midnight, not compared to one
    // `heute()` taken after the request.
    assert_eq!(product["effective"]["zone"], "Europe/Berlin");
    let heute = mako_fristen::heute();
    let gestern = heute.previous_day().expect("a day before today");
    let effective = product["effective"]["date"].as_str().expect("a date");
    assert!(
        effective == heute.to_string() || effective == gestern.to_string(),
        "{effective}"
    );
    assert_eq!(
        product["extensions"]["de.mako"]["anlass"],
        "vertragsstornierung"
    );
    assert_eq!(products[0]["correlationid"], receipt["bestellung_id"]);

    // A second Stornierung is refused and announces nothing.
    let (status, _) = post_stornieren(&http, &base, id).await;
    assert_eq!(status, 409);
    assert_eq!(announced().await.len(), 3);

    // The receiver's confirmation for a component that already ended adds no
    // second announcement.
    sqlx::query(
        "UPDATE vertragskomponenten SET mako_process_id='P-SPAET'
          WHERE vertrag_id=$1 AND order_item_id='supply-1'",
    )
    .bind(id)
    .execute(&pool)
    .await
    .unwrap();
    let ce = json!({"dataclassification":"confidential", "datacategory":"standard", "dataregulation":"GDPR",
        "specversion":"1.0","source":mako_service::source("marktd", TENANT),"id":"ce-spaet",
        "type":mako_events::mako::PROCESS_COMPLETED,
        "data":{"process_id":"P-SPAET","pid":55023,"accepted":true,"outcome":"cancelled"}});
    let res = super::inbound_marker::signed_event(http.post(format!("{base}/api/v1/events")), &ce)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status().as_u16(), 200, "{}", res.text().await.unwrap());
    assert_eq!(announced().await.len(), 3);
}

/// A contract that was not created from an order has no order to report to:
/// its Stornierung is announced as the native payload, and its product —
/// opened by `de.mako.vertrag.erstellt` — ends `cancelled`.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_contract_stornierung_without_an_order_is_announced_natively() {
    use super::dispatch_integration::{make_kunde, vertrag_input};

    let (pool, _pg) = test_pool().await;
    let base = serve(pool.clone(), config("", "http://127.0.0.1:1")).await;
    let customer = make_kunde(&pool, TENANT).await;
    let contract = vertragd::pg::insert_versorgungsvertrag(
        &pool,
        customer,
        TENANT,
        TENANT,
        &vertrag_input("C-OHNE-BESTELLUNG"),
    )
    .await
    .unwrap();
    assert_eq!(product_creations(&pool, contract.id).await, 1);

    let http = reqwest::Client::new();
    let (status, answer) = post_stornieren(&http, &base, contract.id).await;
    assert_eq!(status, 200, "{answer}");

    let events: Vec<Value> = sqlx::query_scalar(
        "SELECT envelope FROM event_outbox WHERE ce_type=$1
          ORDER BY envelope->'data' ? 'profile'",
    )
    .bind(mako_events::vertrag::LIEFERBEGINN_STORNIERT)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(events.len(), 2, "{events:?}");
    let native = &events[0];
    assert!(native["data"].get("profile").is_none(), "{native}");
    assert_eq!(native["subject"], contract.id.to_string());
    assert_eq!(native["data"]["erp_contract_id"], "C-OHNE-BESTELLUNG");
    assert_eq!(
        native["data"]["komp_id"],
        contract.komponenten[0].id.to_string()
    );
    assert_eq!(native["data"]["anlass"], "vertragsstornierung");
    assert!(native["data"]["antwortcode"].is_null());
    assert!(native.get("causationid").is_none(), "{native}");
    let product = &events[1]["data"];
    assert_eq!(product["profile"], "product-lifecycle@1");
    assert_eq!(product["state"], "cancelled");
    assert_eq!(product["previous_state"], "created");
    assert_eq!(product["reason"]["code"], "withdrawn");
    assert_eq!(product["product"]["id"], contract.id.to_string());
    assert!(events[1].get("causationid").is_none());
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn one_frozen_offer_tracks_each_supply_point_until_the_order_is_settled() {
    let (pool, _pg) = test_pool().await;
    let productd = productd_for(OffsetDateTime::now_utc() + time::Duration::days(14), true).await;
    let base = serve(
        pool.clone(),
        config(r#"vertragsschluss = "mit_bestellung""#, &productd),
    )
    .await;
    let http = reqwest::Client::new();
    let docs = rechtsdokumente(&http, &base).await;
    for (n, answers, state) in [
        (0, [true, true], "completed"),
        (1, [false, true], "partial"),
        (2, [false, false], "failed"),
        (3, [true, false], "partial"),
    ] {
        let mut body = order(Uuid::new_v4(), &docs);
        let reference = format!("order-{n}");
        body["bestellreferenz"] = json!(reference);
        body["gewuenschter_lieferbeginn"] = json!(format!("2027-0{}-01", n + 3));
        let mut second = body["items"][0].clone();
        second["id"] = json!("supply-2");
        second["malo_id"] = json!("51238696020");
        body["items"].as_array_mut().unwrap().push(second);
        if n == 0 {
            // A checkout caller cannot grant a contract account authority over a supply point.
            let mut forged = body.clone();
            forged["items"][0]["account"] = json!("another-account");
            let (status, refusal) = post_order(&http, &base, Some("forged-account"), &forged).await;
            assert_eq!(status, 422, "{refusal}");
            assert!(refusal.to_string().contains("account"), "{refusal}");
            let mut invalid = body.clone();
            invalid["items"][1]["id"] = json!("supply-1");
            assert_eq!(
                post_order(&http, &base, Some("duplicate"), &invalid)
                    .await
                    .0,
                422
            );
            let mut incomplete = body.clone();
            incomplete["items"].as_array_mut().unwrap().pop();
            assert_eq!(
                post_order(&http, &base, Some("incomplete"), &incomplete)
                    .await
                    .0,
                422
            );
            assert_eq!(count(&pool, "SELECT count(*) FROM bestellungen").await, 0);
        }
        let (status, receipt) = post_order(&http, &base, Some(&reference), &body).await;
        assert_eq!(status, 201, "{receipt}");
        let id: Uuid = receipt["vertrag_id"].as_str().unwrap().parse().unwrap();
        for (index, accepted) in answers.into_iter().enumerate() {
            let item = format!("supply-{}", index + 1);
            let process = format!("{reference}-{item}");
            let row=sqlx::query("UPDATE vertragskomponenten SET mako_process_id=$1, lieferbeginn=$4 WHERE vertrag_id=$2 AND order_item_id=$3")
                .bind(&process).bind(id).bind(&item).bind(mako_fristen::heute() + time::Duration::days(index as i64 + 1)).execute(&pool).await.unwrap();
            assert_eq!(row.rows_affected(), 1);
            let cause = Uuid::new_v4().to_string();
            let data = if accepted {
                json!({"process_id":process,"accepted":true})
            } else {
                json!({"process_id":process,"accepted":false,"outcome":"rejected","antwortcode":"A02","codeliste":"E_0622"})
            };
            let ce = json!({"dataclassification":"confidential", "datacategory":"standard", "dataregulation":"GDPR",
        "specversion":"1.0","source":mako_service::source("marktd", TENANT),"id":cause,"type":mako_events::mako::PROCESS_COMPLETED,"data":data});
            for _ in 0..2 {
                let res = super::inbound_marker::signed_event(
                    http.post(format!("{base}/api/v1/events")),
                    &ce,
                )
                .send()
                .await
                .unwrap();
                assert_eq!(res.status().as_u16(), 200, "{}", res.text().await.unwrap());
            }
            // A distinct delivery of the same market decision must not advance the order again.
            let mut repeated = ce.clone();
            repeated["id"] = json!(Uuid::new_v4());
            let res = super::inbound_marker::signed_event(
                http.post(format!("{base}/api/v1/events")),
                &repeated,
            )
            .send()
            .await
            .unwrap();
            assert_eq!(res.status().as_u16(), 200);
            let count: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM event_outbox WHERE envelope->>'causationid'=$1",
            )
            .bind(repeated["id"].as_str().unwrap())
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(count, 0);
            let envelopes:Vec<Value>=sqlx::query_scalar("SELECT envelope FROM event_outbox WHERE envelope->>'causationid'=$1 AND ce_type IN ($2,$3)")
                .bind(&cause).bind(mako_events::vertrag::LIEFERBEGINN_BESTAETIGT).bind(mako_events::vertrag::LIEFERBEGINN_ABGELEHNT).fetch_all(&pool).await.unwrap();
            assert_eq!(envelopes.len(), if accepted { 2 } else { 1 });
            let event = envelopes
                .iter()
                .find(|e| e["data"]["profile"] == "order@1")
                .expect("one order outcome");
            assert_eq!(event["subject"], reference);
            assert_eq!(event["data"]["client_reference"], reference);
            assert_eq!(event["correlationid"], receipt["bestellung_id"]);
            assert_eq!(
                event["data"]["state"],
                if index == 0 { "inProgress" } else { state }
            );
            if answers[..=index].contains(&false) {
                assert_eq!(event["data"]["reason"]["code"], "market.rejected");
            }
            let activation: Option<Value> = sqlx::query_scalar(
                "SELECT envelope FROM event_outbox WHERE ce_type=$1 AND envelope->>'causationid'=$2",
            )
            .bind(mako_events::vertrag::AKTIV)
            .bind(&cause)
            .fetch_optional(&pool)
            .await
            .unwrap();
            if index == 1 && answers.contains(&true) {
                let activation = activation.expect("the supplied contract activates");
                assert_eq!(activation["subject"], receipt["vertrag_id"]);
                assert_eq!(activation["correlationid"], event["correlationid"]);
                assert_eq!(activation["data"]["state"], "active");
                assert_eq!(
                    activation["data"]["contract"],
                    format!(
                        "mako:vertrag/{}",
                        activation["data"]["product"]["number"].as_str().unwrap()
                    )
                );
                assert_eq!(activation["data"]["product"]["id"], receipt["vertrag_id"]);
                assert!(activation["data"]["product"].get("account").is_none());
                assert!(
                    activation["data"]["extensions"]["energy"]
                        .get("marktlokation")
                        .is_none()
                );
            } else {
                assert!(activation.is_none());
            }
            let items = event["data"]["items"].as_array().unwrap();
            assert_eq!(items.len(), 2);
            for (j, point) in items.iter().enumerate() {
                assert_eq!(point["id"], body["items"][j]["id"]);
                assert_eq!(point["action"], "add");
                if j <= index && answers[j] {
                    let start = mako_fristen::heute() + time::Duration::days(j as i64 + 1);
                    assert_eq!(
                        point["effective"],
                        json!({"date":start.to_string(),"zone":"Europe/Berlin"})
                    );
                } else {
                    assert!(point.get("effective").is_none());
                }
                assert_eq!(
                    point["state"],
                    if j > index {
                        "inProgress"
                    } else if answers[j] {
                        "completed"
                    } else {
                        "failed"
                    }
                );
            }
            if accepted {
                let product = envelopes
                    .iter()
                    .find(|e| e["data"]["profile"] == "product-lifecycle@1")
                    .unwrap();
                assert_ne!(product["id"], event["id"]);
                assert_eq!(product["data"]["product"]["id"], receipt["vertrag_id"]);
                assert!(product["data"]["product"].get("account").is_none());
                assert_eq!(product["subject"], receipt["vertrag_id"]);
                assert_eq!(product["correlationid"], event["correlationid"]);
                assert_eq!(
                    product["data"]["extensions"]["energy"]["marktlokation"],
                    body["items"][index]["malo_id"]
                );
            } else {
                assert_eq!(event["data"]["reason"]["code"], "market.rejected");
                assert_eq!(event["data"]["extensions"]["de.mako"]["antwortcode"], "A02");
            }
        }
        // Each scenario books the same points for a distinct term.
        sqlx::query("UPDATE vertragskomponenten SET lieferende=lieferbeginn,status='BEENDET' WHERE vertrag_id=$1 AND status='BESTAETIGT'").bind(id).execute(&pool).await.unwrap();
    }
    super::capture_sales_events(&pool).await;
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_framework_termination_and_its_withdrawal_keep_the_product_identity() {
    use super::dispatch_integration::{activate, make_kunde, vertrag_input};

    let (pool, _pg) = test_pool().await;
    let base = serve(pool.clone(), config("", "http://127.0.0.1:1")).await;
    let customer = make_kunde(&pool, TENANT).await;
    let framework = Uuid::new_v4();
    sqlx::query("INSERT INTO rahmenvertraege (id, customer_id, tenant, gueltig_von) VALUES ($1,$2,$3,heute())")
        .bind(framework).bind(customer).bind(TENANT).execute(&pool).await.unwrap();
    let mut input = vertrag_input("framework-site");
    input.rahmenvertrag_id = Some(framework);
    let contract = vertragd::pg::insert_versorgungsvertrag(&pool, customer, TENANT, TENANT, &input)
        .await
        .unwrap();
    activate(&pool, contract.id).await;
    let http = reqwest::Client::new();
    let end = mako_fristen::heute() + time::Duration::days(365);
    let terminated = http
        .post(format!(
            "{base}/api/v1/rahmenvertraege/{framework}/kuendigen"
        ))
        .json(&json!({"lieferende":end.to_string()}))
        .send()
        .await
        .unwrap();
    assert_eq!(terminated.status().as_u16(), 202);
    assert_eq!(terminated.json::<Value>().await.unwrap()["gekuendigt"], 1);
    let withdrawn = http
        .post(format!(
            "{base}/api/v1/vertraege/{}/widerruf-kuendigung",
            contract.id
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(withdrawn.status().as_u16(), 200);
    for (kind, previous, state, date) in [
        (
            mako_events::vertrag::GEKUENDIGT,
            "active",
            "pendingTerminate",
            end,
        ),
        (
            mako_events::vertrag::KUENDIGUNG_WIDERRUFEN,
            "pendingTerminate",
            "active",
            mako_fristen::heute(),
        ),
    ] {
        let event: Value = sqlx::query_scalar("SELECT envelope FROM event_outbox WHERE ce_type=$1")
            .bind(kind)
            .fetch_one(&pool)
            .await
            .unwrap();
        let data = &event["data"];
        assert_eq!(event["subject"], contract.id.to_string());
        assert_eq!(data["product"]["id"], event["subject"]);
        assert_eq!(data["state"], state);
        if state == "pendingTerminate" {
            assert_eq!(data["reason"]["code"], "terminated-by-customer");
        }
        assert_eq!(data["previous_state"], previous);
        assert_eq!(
            data["effective"],
            json!({"date":date.to_string(),"zone":"Europe/Berlin"})
        );
        assert!(data.get("client_reference").is_none());
    }
    let supplier = http
        .post(format!("{base}/api/v1/vertraege/{}/kuendigen", contract.id))
        .json(&json!({"lieferende":end.to_string(),"grund":"SUPPLIER_ORDINARY"}))
        .send()
        .await
        .unwrap();
    assert_eq!(
        supplier.status().as_u16(),
        202,
        "{}",
        supplier.text().await.unwrap()
    );
    let codes: Vec<String> = sqlx::query_scalar("SELECT envelope#>>'{data,reason,code}' FROM event_outbox WHERE ce_type=$1 ORDER BY envelope#>>'{data,reason,code}'")
        .bind(mako_events::vertrag::GEKUENDIGT).fetch_all(&pool).await.unwrap();
    assert_eq!(codes, ["terminated-by-customer", "terminated-by-supplier"]);
}

/// The contract, acceptance events and document requests are one order outcome.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn an_acceptance_retry_after_an_outbox_failure_issues_the_pair_once() {
    let (pool, _database) = test_pool().await;
    let productd = fake_productd(OffsetDateTime::now_utc() + time::Duration::days(14)).await;
    let base = serve(
        pool.clone(),
        config(r#"vertragsschluss = "mit_bestellung""#, &productd),
    )
    .await;
    let http = reqwest::Client::new();
    let body = order(Uuid::new_v4(), &rechtsdokumente(&http, &base).await);
    sqlx::query("ALTER TABLE event_outbox ADD CONSTRAINT hold_product CHECK (envelope->>'dataschema' <> 'urn:open-utility-stack:product-lifecycle:1')")
        .execute(&pool).await.unwrap();
    let (status, problem) = post_order(&http, &base, Some("retry-acceptance"), &body).await;
    assert_eq!(status, 500, "{problem}");
    for table in [
        "SELECT count(*) FROM bestellnachweise",
        "SELECT count(*) FROM versorgungsvertraege",
        "SELECT count(*) FROM bestellungen",
        "SELECT count(*) FROM event_outbox",
    ] {
        assert_eq!(count(&pool, table).await, 0, "{table}");
    }
    sqlx::query("ALTER TABLE event_outbox DROP CONSTRAINT hold_product")
        .execute(&pool)
        .await
        .unwrap();
    let (status, accepted) = post_order(&http, &base, Some("retry-acceptance"), &body).await;
    assert_eq!(status, 201, "{accepted}");
    assert_eq!(
        post_order(&http, &base, Some("retry-acceptance"), &body).await,
        (201, accepted)
    );
    assert_eq!(
        events(&pool, "de.mako.vertrag.bestellung.angenommen").await,
        2
    );
    assert_eq!(owed(&pool, "DOKUMENT").await, 2);
}
