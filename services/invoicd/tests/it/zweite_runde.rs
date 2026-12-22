//! The second round of the ESA invoice check, end to end through the webhook.
//!
//! A refused invoice is answered by the MSB with a COMDIS 29001 claiming it is
//! correct; the ESA owes another answer under `E_0266` (EBD 4.3 Kap. 8.27.3,
//! S. 634), whose Prüfschritt 1 — „Konnte der MSB alle Einwände des
//! Rechnungsempfängers entkräften?" — is a person's judgement. The walk holds
//! there until one is recorded, and the recorded judgement decides it.

use std::sync::{Arc, Mutex};

use axum::extract::State;
use axum::response::IntoResponse as _;
use rubo4e::current::{
    Adresse, Betrag, Geschaeftspartner, Menge, Mengeneinheit, Preis, Rechnung, Rechnungsposition,
    Steuerbetrag, Zeitraum, ZusatzAttribut,
};
use rust_decimal::Decimal;
use secrecy::SecretString;
use uuid::Uuid;

use invoicd::handler::{HandlerState, erneut_pruefen, handle_webhook};
use invoicd::pg::feststellungen::{Feststellungen, feststellen, gehaltene_rechnung};

const TENANT: &str = "9900111000002";
const SIGNING_KEY: &str = "test-invoice-delivery";
const RECEIVED_AT: &str = "2026-03-31T22:30:00Z";
const MSB: &str = "9900357000004";

/// marktd and makod in one: the order is known, no offer is on record, and
/// every command makod is sent is kept.
async fn peer(commands: Arc<Mutex<Vec<serde_json::Value>>>) -> String {
    use axum::routing::{get, post};
    let app = axum::Router::new()
        .route(
            "/api/v1/esa/subscriptions/{r}",
            get(|| async { axum::Json(serde_json::json!({ "messprodukt": "9991000000044" })) }),
        )
        .route(
            "/api/v1/commands",
            post(
                move |headers: axum::http::HeaderMap,
                      axum::Json(mut body): axum::Json<serde_json::Value>| {
                    let commands = Arc::clone(&commands);
                    async move {
                        let command = body["command"].clone();
                        body["observed_idempotency_key"] =
                            serde_json::json!(headers["idempotency-key"].to_str().unwrap());
                        commands.lock().unwrap().push(body);
                        axum::Json(serde_json::json!({
                            "process_id": Uuid::new_v4(),
                            "command": command,
                            "idempotency_key": null,
                        }))
                    }
                },
            ),
        )
        .fallback(|| async { axum::http::StatusCode::NOT_FOUND });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}")
}

fn d(s: &str) -> Decimal {
    s.parse().unwrap()
}

fn betrag(s: &str) -> Option<Betrag> {
    Some(Betrag {
        wert: Some(d(s)),
        ..Betrag::default()
    })
}

fn standard() -> Option<Vec<ZusatzAttribut>> {
    Some(vec![ZusatzAttribut {
        name: Some(invoic_checker::ustg::STEUERKATEGORIE_ATTRIBUT.to_owned()),
        wert: Some(serde_json::Value::from("S")),
        ..ZusatzAttribut::default()
    }])
}

fn partei(name: &str) -> Option<Box<Geschaeftspartner>> {
    Some(Box::new(Geschaeftspartner {
        organisationsname: Some(name.to_owned()),
        umsatzsteuer_id: Some("DE999999999".to_owned()),
        adresse: Some(Adresse {
            ort: Some("Köln".to_owned()),
            postleitzahl: Some("50667".to_owned()),
            ..Adresse::default()
        }),
        ..Geschaeftspartner::default()
    }))
}

/// An ESA invoice stating every § 14 Abs. 4 UStG Angabe: one position, 10 EUR
/// at 19 %.
fn rechnung() -> Rechnung {
    let heute = time::macros::date!(2026 - 04 - 01);
    let von = heute - time::Duration::days(40);
    let bis = heute - time::Duration::days(10);
    let zeitraum = Some(Zeitraum {
        startdatum: Some(von),
        enddatum: Some(bis),
        ..Zeitraum::default()
    });
    Rechnung {
        rechnungsnummer: Some("RE-ESA-0001".to_owned()),
        rechnungsersteller: partei("Messstellenbetrieb GmbH"),
        rechnungsempfaenger: partei("Energieservice AG"),
        rechnungsdatum: Some((heute - time::Duration::days(5)).midnight().assume_utc()),
        faelligkeitsdatum: Some((heute + time::Duration::days(40)).midnight().assume_utc()),
        rechnungsperiode: zeitraum.clone(),
        rechnungspositionen: Some(vec![Rechnungsposition {
            positionsnummer: Some(1),
            artikel_id: Some("9990001100002".to_owned()),
            positions_menge: Some(Menge {
                wert: Some(d("1")),
                einheit: Some(Mengeneinheit::Stueck),
                ..Menge::default()
            }),
            einzelpreis: Some(Preis {
                wert: Some(d("10")),
                ..Preis::default()
            }),
            gesamtpreis: betrag("10"),
            lieferungszeitraum: zeitraum,
            steuerbetrag: Some(Steuerbetrag {
                steuersatz: Some(d("19")),
                zusatz_attribute: standard(),
                ..Steuerbetrag::default()
            }),
            ..Rechnungsposition::default()
        }]),
        steuerbetraege: Some(vec![Steuerbetrag {
            steuersatz: Some(d("19")),
            basiswert: Some(d("10")),
            steuerwert: Some(d("1.90")),
            zusatz_attribute: standard(),
            ..Steuerbetrag::default()
        }]),
        gesamtnetto: betrag("10"),
        gesamtsteuer: betrag("1.90"),
        gesamtbrutto: betrag("11.90"),
        zu_zahlen: betrag("11.90"),
        ..Rechnung::default()
    }
}

async fn webhook(state: &HandlerState, process_id: Uuid, data: serde_json::Value) {
    let received = if data["pid"] == 29001 {
        "2026-04-21T20:00:00Z"
    } else {
        RECEIVED_AT
    };
    let status = webhook_at(state, process_id, data, received).await;
    assert!(status.is_success(), "{status}");
}

async fn webhook_at(
    state: &HandlerState,
    process_id: Uuid,
    data: serde_json::Value,
    received: &str,
) -> axum::http::StatusCode {
    let id = Uuid::new_v4().to_string();
    let body = serde_json::to_vec(&serde_json::json!({
        "specversion": "1.0",
        "id": id,
        "source": mako_service::source("marktd",TENANT),
        "dataclassification": "confidential", "dataregulation": "GDPR", "datacategory": "standard",
        "type": mako_events::mako::PROCESS_INITIATED,
        "subject": process_id,
        "time": received,
        "data": data,
    }))
    .unwrap();
    let mut headers = axum::http::HeaderMap::new();
    for (name, value) in mako_service::webhook::configured_headers(
        SIGNING_KEY,
        &id,
        time::OffsetDateTime::now_utc().unix_timestamp(),
        &body,
    )
    .unwrap()
    {
        headers.insert(name, value.parse().unwrap());
    }
    handle_webhook(State(state.clone()), headers, axum::body::Bytes::from(body))
        .await
        .into_response()
        .status()
}

async fn receipt(pool: &sqlx::PgPool, process_id: Uuid) -> (Uuid, String, serde_json::Value) {
    sqlx::query_as("SELECT id, outcome, offen FROM invoic_receipts WHERE process_id = $1")
        .bind(process_id)
        .fetch_one(pool)
        .await
        .unwrap()
}

fn schritte(offen: &serde_json::Value) -> Vec<u64> {
    offen
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|o| o["pruefschritt"].as_u64())
        .collect()
}

async fn test_state(pool: &sqlx::PgPool) -> (HandlerState, Arc<Mutex<Vec<serde_json::Value>>>) {
    let commands = Arc::new(Mutex::new(Vec::new()));
    let peer = peer(Arc::clone(&commands)).await;
    let key = SecretString::from("test");
    let state = HandlerState {
        marktd: mako_markt::marktd_client::MarktdClient::new(
            &peer,
            key.clone(),
            reqwest::Client::new(),
        ),
        makod: mako_markt::makod_client::MakodClient::new(peer.clone(), key),
        check_config: Arc::new(invoic_checker::CheckConfig::default()),
        inbound_secret: Arc::new(Some(SecretString::from(SIGNING_KEY))),
        auto_dispute_threshold_raw: 0,
        pool: pool.clone(),
        tenant: TENANT.to_owned(),
        marktrolle: invoicd::config::EmpfaengerRolle::Esa,
    };
    (state, commands)
}

/// COMDIS redelivery resumes the saved answer after the decision evidence is gone.
async fn retry_interrupted_second_round(
    state: &HandlerState,
    commands: &Mutex<Vec<serde_json::Value>>,
    held: &invoicd::pg::feststellungen::GehalteneRechnung,
    id: Uuid,
) -> String {
    let events =
        || sqlx::query_scalar::<_, i64>("SELECT count(*) FROM event_outbox").fetch_one(&state.pool);
    let initial_events = events().await.unwrap();
    let attempts = commands.lock().unwrap().len();
    sqlx::query(
        "ALTER TABLE event_outbox ADD CONSTRAINT refuse_test_conclusion CHECK (false) NOT VALID",
    )
    .execute(&state.pool)
    .await
    .unwrap();
    assert!(erneut_pruefen(state, held).await.is_err());
    sqlx::query("ALTER TABLE event_outbox DROP CONSTRAINT refuse_test_conclusion")
        .execute(&state.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE invoic_receipts SET feststellungen='{}' WHERE id=$1")
        .bind(id)
        .execute(&state.pool)
        .await
        .unwrap();
    assert!(
        gehaltene_rechnung(&state.pool, TENANT, id)
            .await
            .unwrap()
            .is_none()
    );
    let notice = serde_json::json!({"pid":29001, "invoice_ref":held.data["invoice_ref"], "sender_mp_id":MSB, "comdis_ref":"COMDIS-1"});
    webhook(state, held.process_id, notice.clone()).await;
    webhook(state, held.process_id, notice).await;
    let sent = commands.lock().unwrap().clone();
    assert_eq!(sent.len(), attempts + 2);
    assert_eq!(sent[attempts], sent[attempts + 1]);
    assert_eq!(events().await.unwrap(), initial_events + 1);
    receipt(&state.pool, held.process_id).await.1
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_comdis_opens_the_second_round_and_a_judgement_decides_it() {
    let (pool, _pg) = super::pg_pool().await;
    let (state, commands) = test_state(&pool).await;
    let route = invoicd::routing::route_for(31009).expect("31009 is answered");
    let letzter = || {
        commands.lock().unwrap().last().unwrap()["command"]
            .as_str()
            .unwrap()
            .to_owned()
    };

    // Round one: the invoice arrives and the walk holds at 310 and 320.
    let process_id = Uuid::new_v4();
    let invoice = serde_json::json!({
        "pid": 31009,
        "invoice_ref": "RE-ESA-0001",
        "sender_mp_id": MSB,
        "receiver_gln": TENANT,
        "bestellung_ref": "ORDERS-17007-1",
        "rechnungstyp": "KON",
        "rechnung": serde_json::to_value(rechnung()).unwrap(),
    });
    webhook(&state, process_id, invoice.clone()).await;
    let (id, outcome, offen) = receipt(&pool, process_id).await;
    let held = invoicd::pg::feststellungen::gehaltene_rechnung(&pool, TENANT, id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        held.received_at,
        time::macros::datetime!(2026-03-31 22:30 UTC)
    );
    assert_eq!(
        mako_fristen::berlin_date(held.received_at),
        time::macros::date!(2026 - 04 - 01)
    );

    assert_eq!(outcome, "Offen");
    assert_eq!(schritte(&offen), vec![310, 320], "{offen}");

    // The ESA states the service was not performed: the walk refuses (A10).
    let mut f = Feststellungen::default();
    f.leistung_erbracht.insert(1, false);
    f.preis_wie_angebot.insert(1, true);
    assert!(
        feststellen(
            &pool,
            TENANT,
            id,
            &f,
            "keine Werte erhalten",
            "esa",
            time::OffsetDateTime::now_utc()
        )
        .await
        .unwrap()
    );
    let held = gehaltene_rechnung(&pool, TENANT, id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(erneut_pruefen(&state, &held).await.unwrap(), "Dispute");
    assert_eq!(letzter(), route.reject, "the refusal goes out");

    // The MSB insists with a COMDIS 29001: the second round holds at
    // Prüfschritt 1, nothing is sent.
    let gesendet = commands.lock().unwrap().len();
    webhook(
        &state,
        process_id,
        serde_json::json!({
            "pid": 29001,
            "invoice_ref": "RE-ESA-0001",
            "sender_mp_id": MSB,
            "comdis_ref": "COMDIS-1",
        }),
    )
    .await;
    let (_, outcome, offen) = receipt(&pool, process_id).await;
    assert_eq!(outcome, "Offen");
    assert_eq!(schritte(&offen), vec![1], "{offen}");
    assert_eq!(
        commands.lock().unwrap().len(),
        gesendet,
        "nothing is sent while open"
    );

    assert_eq!(erneut_pruefen(&state, &held).await.unwrap(), "Offen");
    assert_eq!(
        commands.lock().unwrap().len(),
        gesendet,
        "a stale round-one check cannot answer round two"
    );
    let retry = invoicd::pg::receipts::dispatch_target(&pool, id, TENANT)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(retry.round, 2);
    let stale = serde_json::json!({"obsolete":"answer"});
    let stale_event = mako_service::CloudEvent::new("urn:test", "test.stale", "test", stale);
    assert!(matches!(
        invoicd::pg::receipts::conclude(
            &pool,
            TENANT,
            process_id,
            1,
            Some(time::OffsetDateTime::now_utc()),
            &stale_event
        )
        .await,
        Err(sqlx::Error::RowNotFound)
    ));

    invoicd::pg::receipts::mark_dispatched(
        &pool,
        TENANT,
        process_id,
        1,
        time::OffsetDateTime::now_utc(),
    )
    .await
    .unwrap();
    let retry = invoicd::pg::receipts::dispatch_target(&pool, id, TENANT)
        .await
        .unwrap()
        .unwrap();
    assert!(
        !retry.already_dispatched,
        "a late confirmation of round one cannot mark round two dispatched"
    );

    // The ESA judges the objection rebutted — the values have arrived after
    // all — and the second round accepts.
    let mut f = Feststellungen {
        einwaende_entkraeftet: Some(true),
        ..Feststellungen::default()
    };
    f.leistung_erbracht.insert(1, true);
    assert!(
        feststellen(
            &pool,
            TENANT,
            id,
            &f,
            "Werte nachgeliefert",
            "esa",
            time::OffsetDateTime::now_utc()
        )
        .await
        .unwrap()
    );
    let held = gehaltene_rechnung(&pool, TENANT, id)
        .await
        .unwrap()
        .unwrap();
    let outcome = retry_interrupted_second_round(&state, &commands, &held, id).await;
    assert!(outcome == "Ok" || outcome == "Warn", "{outcome}");
    assert_eq!(letzter(), route.accept, "the Zahlungsavis goes out");
    let (runde, erste): (i16, Option<serde_json::Value>) = sqlx::query_as(
        "SELECT runde, erste_runde_antwort FROM invoic_receipts WHERE process_id = $1",
    )
    .bind(process_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    let count = commands.lock().unwrap().len();
    webhook(&state, process_id, invoice.clone()).await;
    assert_eq!(
        webhook_at(&state, process_id, invoice, "2026-05-03T00:00:00Z").await,
        axum::http::StatusCode::CONFLICT
    );
    assert_eq!(
        commands.lock().unwrap().len(),
        count,
        "a later delivery does not issue another market answer"
    );
    assert_eq!(runde, 2);
    assert!(erste.is_some(), "the first round's answer stays on record");
}

/// The judgement „nicht entkräftet" refuses with `E_0266`'s `A25`.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn objections_not_rebutted_refuse_with_a25() {
    let (pool, _pg) = super::pg_pool().await;
    let (state, commands) = test_state(&pool).await;
    let process_id = Uuid::new_v4();
    let mut f = Feststellungen::default();
    f.leistung_erbracht.insert(1, false);
    f.preis_wie_angebot.insert(1, true);
    webhook(
        &state,
        process_id,
        serde_json::json!({
            "pid": 31009, "invoice_ref": "RE-ESA-0001", "sender_mp_id": MSB,
            "receiver_gln": TENANT, "bestellung_ref": "ORDERS-17007-1", "rechnungstyp": "KON",
            "rechnung": serde_json::to_value(rechnung()).unwrap(),
        }),
    )
    .await;
    let (id, _, _) = receipt(&pool, process_id).await;
    feststellen(
        &pool,
        TENANT,
        id,
        &f,
        "keine Werte",
        "esa",
        time::OffsetDateTime::now_utc(),
    )
    .await
    .unwrap();
    let held = gehaltene_rechnung(&pool, TENANT, id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(erneut_pruefen(&state, &held).await.unwrap(), "Dispute");
    webhook(
        &state,
        process_id,
        serde_json::json!({ "pid": 29001, "invoice_ref": "RE-ESA-0001", "sender_mp_id": MSB, "comdis_ref": "COMDIS-1" }),
    )
    .await;
    let f = Feststellungen {
        einwaende_entkraeftet: Some(false),
        ..Feststellungen::default()
    };
    feststellen(
        &pool,
        TENANT,
        id,
        &f,
        "COMDIS belegt nichts",
        "esa",
        time::OffsetDateTime::now_utc(),
    )
    .await
    .unwrap();
    let held = gehaltene_rechnung(&pool, TENANT, id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        retry_interrupted_second_round(&state, &commands, &held, id).await,
        "Dispute"
    );
    let last = commands.lock().unwrap().last().unwrap().clone();
    assert_eq!(last["payload"]["process_id"], process_id.to_string());
    assert_eq!(last["payload"]["antwort_code"], "A25", "{last}");
    assert_eq!(last["payload"]["antwort_codeliste"], "E_0266", "{last}");
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn comdis_uses_the_addressed_invoice_and_its_dispatched_first_round_family() {
    use invoicd::pg::feststellungen::{ZweiteRunde, zweite_runde_eroeffnen};

    let (pool, _pg) = super::pg_pool().await;
    let (state, commands) = test_state(&pool).await;
    for (pid, first, second) in [
        (31001_i16, "E_0406", None),
        (31002, "E_3018", None),
        (31011, "E_0503", None),
        (31011, "E_1007", None),
        (31009, "E_0519", None),
        (31009, "E_0566", None),
        (31011, "E_0264", None),
        (31009, "E_0270", Some("E_0276")),
        (31009, "E_0273", Some("E_0277")),
    ] {
        let process_id = Uuid::new_v4();
        let invoice_ref = format!("RE-{process_id}");
        let answer = serde_json::json!({"antwort_codeliste":first});
        sqlx::query(
            "INSERT INTO invoic_receipts
            (tenant,process_id,pid,invoice_ref,sender_mp_id,rechnung,bo4e_version,
             outcome,dispatched_at,antwort,received_at,initial_event_handled)
            VALUES ($1,$2,$3,$4,$5,'{}','202607','Dispute',now(),$6,now(),true)",
        )
        .bind(TENANT)
        .bind(process_id)
        .bind(pid)
        .bind(&invoice_ref)
        .bind(MSB)
        .bind(&answer)
        .execute(&pool)
        .await
        .unwrap();
        if let Some(expected) = second {
            for (document, sender) in [("another document", MSB), (&*invoice_ref, TENANT)] {
                assert!(matches!(
                    zweite_runde_eroeffnen(&pool, TENANT, process_id, "COMDIS-1", document, sender)
                        .await
                        .unwrap(),
                    ZweiteRunde::ConflictingReference
                ));
            }
            for _ in 0..2 {
                let ZweiteRunde::Offen(held) = zweite_runde_eroeffnen(
                    &pool,
                    TENANT,
                    process_id,
                    "COMDIS-1",
                    &invoice_ref,
                    MSB,
                )
                .await
                .unwrap() else {
                    panic!("matching first refusal opens the second round");
                };
                assert_eq!(held.second_family.unwrap().erneut, expected);
            }
            assert!(matches!(
                zweite_runde_eroeffnen(
                    &pool,
                    TENANT,
                    process_id,
                    "another COMDIS",
                    &invoice_ref,
                    MSB
                )
                .await
                .unwrap(),
                ZweiteRunde::ConflictingReference
            ));
        } else {
            let comdis = serde_json::json!({
                "pid":29001, "invoice_ref":invoice_ref,"comdis_ref":"COMDIS-1","sender_mp_id":MSB
            });
            for _ in 0..2 {
                webhook(&state, process_id, comdis.clone()).await;
            }
            let kept: (i16,serde_json::Value,String) = sqlx::query_as(
                "SELECT runde,antwort,outcome FROM invoic_receipts WHERE tenant=$1 AND process_id=$2")
                .bind(TENANT).bind(process_id).fetch_one(&pool).await.unwrap();
            assert_eq!(kept, (1, answer, "Dispute".into()));
            let reviews:Vec<(String,serde_json::Value)> = sqlx::query_as("SELECT failure_reason,raw_event FROM invoic_dlq WHERE tenant=$1 AND process_id=$2 AND resolved_at IS NULL")
                .bind(TENANT).bind(process_id).fetch_all(&pool).await.unwrap();
            assert_eq!(reviews.len(), 1);
            assert!(reviews[0].0.contains(&format!("PID {pid}")));
            assert!(reviews[0].0.contains(first));
            assert_eq!(reviews[0].1, comdis);
        }
    }
    assert!(commands.lock().unwrap().is_empty());
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_disputed_gas_invoice_never_dispatches_a_strom_refusal() {
    let (pool, _pg) = super::pg_pool().await;
    let (state, commands) = test_state(&pool).await;
    let process = Uuid::new_v4();
    let mut document = rechnung();
    document.rechnungsnummer = Some(process.to_string());
    document.gesamtnetto = betrag("50");
    let invoice = serde_json::json!({"pid":31002, "invoice_ref":process.to_string(),
        "sender_mp_id":"9800505300009", "receiver_gln":"9870000000006","rechnung":document});
    for _ in 0..2 {
        webhook(&state, process, invoice.clone()).await;
    }
    let (_, outcome, open) = receipt(&pool, process).await;
    assert_eq!(outcome, "Offen");
    assert_eq!(open[0]["code"], "invoice_refusal_evidence_required");
    assert!(commands.lock().unwrap().is_empty());
}

/// PID overview 4.0, pp. 26, 28 (12100–12135, 12190–12220); EBD 4.3 ch. 11.2.1.1 p. 700 and ch. 11.3.1.1 p. 707.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn mmm_answers_only_a_proven_finding_from_the_original_invoice_family() {
    let (pool, _pg) = super::pg_pool().await;
    let (state, commands) = test_state(&pool).await;
    for (pids, recipients, tree, list) in [
        (
            [31005, 31006],
            &[TENANT, "9870000000006"][..],
            "E_0801",
            "GS_002",
        ),
        ([31007, 31008], &["9870000000006"][..], "E_0802", "G_0080"),
    ] {
        for pid in pids {
            for receiver in recipients {
                for (issued, future) in [
                    (time::macros::datetime!(2026-03-31 22:00 UTC), false),
                    (time::macros::datetime!(2026-04-01 22:00 UTC), true),
                ] {
                    let process = Uuid::new_v4();
                    let mut document = rechnung();
                    document.rechnungsdatum = Some(issued);
                    document.rechnungsnummer = Some(process.to_string());
                    let invoice = serde_json::json!({"pid":pid,"invoice_ref":process.to_string(),
                    "sender_mp_id":MSB,"receiver_gln":receiver,"rechnung":document});
                    let before = commands.lock().unwrap().len();
                    for _ in 0..2 {
                        webhook(&state, process, invoice.clone()).await;
                    }
                    let (_, outcome, open) = receipt(&pool, process).await;
                    let sent = commands.lock().unwrap();
                    if future {
                        assert_eq!(outcome, "Dispute");
                        assert_eq!(sent.len(), before + 1);
                        let body = &sent.last().unwrap()["payload"];
                        assert_eq!(body["process_id"], process.to_string());
                        assert_eq!(body["antwort_codeliste"], list);
                        assert_eq!(body["remadv_pid"], 33002);
                        assert_eq!(body["antwort_code"], "Z43");
                    } else {
                        assert_eq!(outcome, "Offen");
                        assert_eq!(open[0]["code"], "mmm_evidence_required");
                        assert_eq!(open[0]["decision_tree"], tree);
                        assert_eq!(sent.len(), before);
                    }
                }
            }
        }
    }
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn redelivery_concludes_the_saved_answer_when_its_original_evidence_is_unavailable() {
    let (pool, _pg) = super::pg_pool().await;
    let (state, commands) = test_state(&pool).await;
    let process = Uuid::new_v4();
    let invoice = serde_json::json!({"pid":31009,"invoice_ref":"RE-ESA-REPLAY",
        "sender_mp_id":MSB,"receiver_gln":TENANT,"bestellung_ref":"ORDERS-17007-1",
        "rechnungstyp":"KON","rechnung":rechnung()});
    webhook(&state, process, invoice.clone()).await;
    let (id, _, _) = receipt(&pool, process).await;
    let mut facts = Feststellungen::default();
    facts.leistung_erbracht.insert(1, false);
    facts.preis_wie_angebot.insert(1, true);
    assert!(
        feststellen(
            &pool,
            TENANT,
            id,
            &facts,
            "Keine Werte erhalten",
            "esa",
            time::OffsetDateTime::now_utc()
        )
        .await
        .unwrap()
    );
    let held = gehaltene_rechnung(&pool, TENANT, id)
        .await
        .unwrap()
        .unwrap();
    sqlx::query(
        "ALTER TABLE event_outbox ADD CONSTRAINT refuse_test_conclusion CHECK (false) NOT VALID",
    )
    .execute(&pool)
    .await
    .unwrap();
    assert!(erneut_pruefen(&state, &held).await.is_err());
    let (_, outcome, _) = receipt(&pool, process).await;
    assert_eq!(outcome, "Dispute");
    assert_eq!(commands.lock().unwrap().len(), 1);
    sqlx::query("ALTER TABLE event_outbox DROP CONSTRAINT refuse_test_conclusion")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE invoic_receipts SET feststellungen='{}' WHERE id=$1")
        .bind(id)
        .execute(&pool)
        .await
        .unwrap();
    let mut foreign = invoice.clone();
    foreign["sender_mp_id"] = serde_json::json!(TENANT);
    assert_eq!(
        webhook_at(&state, process, foreign, RECEIVED_AT).await,
        axum::http::StatusCode::CONFLICT
    );
    webhook(&state, process, invoice.clone()).await;
    webhook(&state, process, invoice).await;
    let sent = commands.lock().unwrap().clone();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0], sent[1]);
    let concluded: bool =
        sqlx::query_scalar("SELECT dispatched_at IS NOT NULL FROM invoic_receipts WHERE id=$1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(concluded);
    let events: i64 = sqlx::query_scalar("SELECT count(*) FROM event_outbox")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(events, 1);
}

/// On redelivery, an ambiguous original still holds; an absent reference sends one A01.
#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn cancellation_matches_one_original_before_issuing_an_answer() {
    let (pool, _guard) = super::pg_pool().await;
    let (state, commands) = test_state(&pool).await;
    for _ in 0..2 {
        sqlx::query("INSERT INTO invoic_receipts
            (tenant,process_id,pid,invoice_ref,rechnungsnummer,sender_mp_id,receiver_gln,rechnung,bo4e_version,outcome,received_at)
            VALUES ($1,$2,31009,'ORIGINAL','ORIGINAL',$3,$4,'{}','202607','Ok',now())")
            .bind(TENANT).bind(Uuid::new_v4()).bind(MSB).bind(TENANT).execute(&pool).await.unwrap();
    }
    let mut invoice = rechnung();
    invoice.ist_storno = None;
    invoice.original_rechnungsnummer = Some("ORIGINAL".to_owned());
    let event = |number: &str, invoice: Rechnung| {
        serde_json::json!({
            "pid": 31004, "invoice_ref": number, "sender_mp_id": MSB, "receiver_gln": TENANT, "rechnung": invoice,
        })
    };
    let process = Uuid::new_v4();
    invoice.rechnungsnummer = Some("CANCEL-1".to_owned());
    let ambiguous = event("CANCEL-1", invoice.clone());
    webhook(&state, process, ambiguous.clone()).await;
    webhook(&state, process, ambiguous).await;
    let (_, outcome, open) = receipt(&pool, process).await;
    assert_eq!(outcome, "Offen");
    assert_eq!(schritte(&open), [10]);
    assert!(commands.lock().unwrap().is_empty());

    invoice.original_rechnungsnummer = None;
    invoice.rechnungsnummer = Some("CANCEL-2".to_owned());
    let process = Uuid::new_v4();
    let missing = event("CANCEL-2", invoice);
    webhook(&state, process, missing.clone()).await;
    webhook(&state, process, missing).await;
    assert_eq!(receipt(&pool, process).await.1, "Dispute");
    let sent = commands.lock().unwrap();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["command"], "invoic.stornorechnung.ablehnen");
    assert_eq!(sent[0]["payload"]["antwort_code"], "A01");
    assert_eq!(sent[0]["payload"]["antwort_codeliste"], "E_0267");
}
