//! A master-data write and the CloudEvent that announces it commit together.
//!
//! processd, makod and the ERP learn of a change only through the event, so a
//! write that commits while its event is lost is a change nobody downstream
//! ever sees — and the caller, answered `500`, retries a write that already
//! happened. Each test makes the event INSERT fail (`event_outbox` renamed away,
//! as a lost event looks from inside the transaction), drives the handler over
//! HTTP and checks that the business write rolled back with it.
//!
//! The inbound CloudEvent ingest has the converse shape: its idempotency marker
//! must not commit without the Stammdatenänderung it reports, or makod's
//! redelivery is deduplicated away and the change is never applied.
use mako_test_support::postgres::postgres;
use marktd::daemon::Marktd;
use sqlx::PgPool;

/// The demo configuration's tenant — the isolation key the router writes under.
pub(super) const TENANT: &str = "stadtwerke-musterstadt";
/// The Stadtwerk's Netzbetreiber, under its own MP-ID.
const NB: &str = "9900357000004";

pub(super) struct Harness {
    pub(super) pool: PgPool,
    pub(super) base: String,
    pub(super) http: reqwest::Client,
    _pg: testcontainers::ContainerAsync<testcontainers_modules::postgres::Postgres>,
}

pub(super) async fn harness() -> Harness {
    let (pool, pg) = postgres(4).await;
    let cfg = super::router_builds::load("../../deploy/demo/marktd.toml");
    let app = mako_service::build_for_test_on::<Marktd>(cfg, pool.clone())
        .await
        .expect("the router builds on the database");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Harness {
        pool,
        base: format!("http://{addr}"),
        http: reqwest::Client::new(),
        _pg: pg,
    }
}

impl Harness {
    async fn sql(&self, stmt: &'static str) {
        sqlx::raw_sql(stmt)
            .execute(&self.pool)
            .await
            .unwrap_or_else(|e| panic!("{stmt}: {e}"));
    }

    /// `stmt` with `$1` bound to the tenant.
    async fn sql_tenant(&self, stmt: &'static str) {
        sqlx::query(stmt)
            .bind(TENANT)
            .execute(&self.pool)
            .await
            .unwrap_or_else(|e| panic!("{stmt}: {e}"));
    }

    async fn scalar(&self, q: &'static str) -> Option<String> {
        sqlx::query_scalar::<_, Option<String>>(q)
            .fetch_optional(&self.pool)
            .await
            .unwrap_or_else(|e| panic!("{q}: {e}"))
            .flatten()
    }

    pub(super) async fn ingest(&self, event: &serde_json::Value) -> reqwest::Response {
        self.ingest_signed(event, event["id"].as_str().unwrap())
            .await
    }

    async fn ingest_signed(&self, event: &serde_json::Value, signed_id: &str) -> reqwest::Response {
        let body = event.to_string();
        let mut req = self
            .http
            .post(format!("{}/api/v1/events", self.base))
            .header("content-type", "application/cloudevents+json");
        for (name, value) in mako_service::webhook::headers(
            b"dev-webhook-secret",
            signed_id,
            time::OffsetDateTime::now_utc().unix_timestamp(),
            body.as_bytes(),
        )
        .expect("sign fixture")
        {
            req = req.header(name, value);
        }
        req.body(body).send().await.expect("answered")
    }

    async fn lose_events(&self) {
        self.sql("ALTER TABLE event_outbox RENAME TO event_outbox_away")
            .await;
    }

    async fn restore_events(&self) {
        self.sql("ALTER TABLE event_outbox_away RENAME TO event_outbox")
            .await;
    }

    async fn events(&self, ce_type: &str) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM event_outbox WHERE ce_type = $1")
            .bind(ce_type)
            .fetch_one(&self.pool)
            .await
            .expect("count events")
    }

    /// Send with the event INSERT failing; the answer must be a `500` with an
    /// `error_id`, never a bare status.
    async fn send_losing_the_event(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<serde_json::Value>,
    ) {
        self.lose_events().await;
        let mut req = self.http.request(method, format!("{}{path}", self.base));
        if let Some(b) = body {
            req = req.json(&b);
        }
        let resp = req.send().await.expect("answered");
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        self.restore_events().await;
        assert_eq!(status, 500, "{path}: {text}");
        let problem: serde_json::Value = serde_json::from_str(&text).expect("a problem body");
        assert!(
            problem["error_id"].as_str().is_some(),
            "{path}: a failed enqueue answers with an error_id: {text}"
        );
    }
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_konfigurationsprodukte_put_rolls_back_without_its_event() {
    let h = harness().await;
    h.sql_tenant("INSERT INTO steuerbare_ressourcen (sr_id, tenant) VALUES ('C1234567890', $1)")
        .await;
    h.send_losing_the_event(
        reqwest::Method::PUT,
        "/api/v1/steuerbare-ressourcen/C1234567890/konfigurationsprodukte",
        Some(serde_json::json!({
            "konfigurationsprodukte": [{ "produktcode": "FLEX-PRODUCT-001" }]
        })),
    )
    .await;
    assert_eq!(
        h.scalar("SELECT konfigurationsprodukte::text FROM steuerbare_ressourcen")
            .await,
        None,
        "the Konfigurationsprodukte must not commit without their event"
    );
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_konfigurationsprodukt_delete_rolls_back_without_its_event() {
    let h = harness().await;
    h.sql_tenant(
        "INSERT INTO steuerbare_ressourcen (sr_id, tenant, konfigurationsprodukte) \
         VALUES ('C1234567890', $1, '[{\"produktcode\": \"FLEX-PRODUCT-001\"}]')",
    )
    .await;
    h.send_losing_the_event(
        reqwest::Method::DELETE,
        "/api/v1/steuerbare-ressourcen/C1234567890/konfigurationsprodukte/FLEX-PRODUCT-001",
        None,
    )
    .await;
    assert_eq!(
        h.scalar(
            "SELECT jsonb_array_length(konfigurationsprodukte)::text FROM steuerbare_ressourcen"
        )
        .await
        .as_deref(),
        Some("1"),
        "the removal must not commit without its event"
    );
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_geraet_konfiguration_put_rolls_back_without_its_event() {
    let h = harness().await;
    h.sql_tenant("INSERT INTO geraete (geraet_id, tenant, zaehler_id) VALUES ('G-1', $1, 'Z-1')")
        .await;
    h.send_losing_the_event(
        reqwest::Method::PUT,
        "/api/v1/zaehler/Z-1/geraete/G-1/konfigurationen",
        Some(serde_json::json!({
            "konfigurationen": [{ "parameter": "FIRMWARE_VERSION", "wert": "1.2.3", "notiz": null }]
        })),
    )
    .await;
    assert_eq!(
        h.scalar("SELECT jsonb_array_length(geraet_konfigurationen)::text FROM geraete")
            .await
            .as_deref(),
        Some("0"),
        "the Konfiguration must not commit without its event"
    );
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_melo_put_rolls_back_without_its_event() {
    let h = harness().await;
    h.send_losing_the_event(
        reqwest::Method::PUT,
        "/api/v1/melos/DE0000000000000000000000000000042",
        Some(serde_json::json!({
            "malo_id": null,
            "data": { "messlokationsId": "DE0000000000000000000000000000042" }
        })),
    )
    .await;
    assert_eq!(
        h.scalar("SELECT melo_id FROM melo").await,
        None,
        "the MeLo must not commit without its event"
    );
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_partner_put_rolls_back_without_its_event() {
    let h = harness().await;
    h.send_losing_the_event(
        reqwest::Method::PUT,
        "/api/v1/partners/9900357000004",
        Some(serde_json::json!({ "display_name": "Demo NB", "marktrolle": "NB" })),
    )
    .await;
    assert_eq!(
        h.scalar("SELECT mp_id FROM partners").await,
        None,
        "the partner must not commit without its event"
    );
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_partner_read_exposes_the_dated_sector_used_by_validation() {
    let h = harness().await;
    let url = format!("{}/api/v1/partners/{NB}", h.base);
    let response = h
        .http
        .put(&url)
        .json(&serde_json::json!({"marktrolle": "NB", "sparte": "STROM"}))
        .send()
        .await
        .unwrap();
    assert!(
        response.status().is_success(),
        "{}",
        response.text().await.unwrap()
    );
    let partner = h
        .http
        .get(url)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<serde_json::Value>()
        .await
        .unwrap();
    assert_eq!(partner["mp_id"], NB);
    assert_eq!(partner["marktrolle"], "NB");
    assert_eq!(partner["sparte"], "STROM");
    let at = partner["updated_at"].as_str().expect("recorded instant");
    time::OffsetDateTime::parse(at, &time::format_description::well_known::Rfc3339).unwrap();
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn registering_a_supplier_queues_only_outstanding_current_price_sheets_of_this_tenant() {
    let h = harness().await;
    h.sql_tenant(
        "INSERT INTO pricat_versions (tenant, nb_mp_id, valid_from, data, dispatch_done_at)
         VALUES ($1, '9900357000004', '2026-01-01', '{}', now()),
                ($1, '9900357000004', '2026-10-01', '{}', now()),
                ($1, '9900001000002', '2026-10-01', '{}', now()),
                ($1, '9900001000003', '2026-10-01', '{}', now()),
                ('other', '9900357000004', '2026-10-01', '{}', now())",
    )
    .await;
    h.sql("INSERT INTO pricat_dispatch_log (pricat_version_id, tenant, nb_mp_id, lf_mp_id)
           SELECT id, tenant, nb_mp_id, '9911111111111' FROM pricat_versions WHERE nb_mp_id = '9900001000003'").await;
    let url = format!("{}/api/v1/partners/9911111111111", h.base);
    let put = || {
        h.http
            .put(&url)
            .json(&serde_json::json!({"marktrolle": "LF"}))
            .send()
    };
    let (a, b) = tokio::join!(put(), put());
    let mut versions = Vec::new();
    for response in [a, b] {
        let body = response
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<serde_json::Value>()
            .await
            .unwrap();
        versions.push(body["version"].as_i64().unwrap());
    }
    versions.sort_unstable();
    assert_eq!(versions, [1, 2]);
    let queued: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT tenant, nb_mp_id, valid_from::text FROM pricat_versions
         WHERE dispatch_queued_at IS NOT NULL AND dispatch_done_at IS NULL ORDER BY nb_mp_id",
    )
    .fetch_all(&h.pool)
    .await
    .unwrap();
    let row = |nb: &str| (TENANT.to_owned(), nb.to_owned(), "2026-10-01".to_owned());
    assert_eq!(queued, [row("9900001000002"), row(NB)]);
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn an_nb_contract_put_rolls_back_without_its_event() {
    let h = harness().await;
    h.sql("INSERT INTO malo (malo_id, sparte, data) VALUES ('51238696012', 'STROM', '{}')")
        .await;
    h.send_losing_the_event(
        reqwest::Method::PUT,
        "/api/v1/nb-contracts/NNV-1",
        Some(serde_json::json!({
            "malo_id": "51238696012",
            "nb_mp_id": NB,
            "sparte": "STROM",
            "netzebene": "NSP",
            "bilanzierungsmethode": "SLP",
            "billing_schedule": "MONTHLY",
            "netznutzer_mp_id": "9900357000004",
            "valid_from": "2026-01-01"
        })),
    )
    .await;
    assert_eq!(
        h.scalar("SELECT contract_id FROM nb_contracts").await,
        None,
        "the contract must not commit without its event"
    );
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_netzzugang_antrag_and_its_status_roll_back_without_their_event() {
    let h = harness().await;
    let antrag = serde_json::json!({
        "antrag_typ": "zaehlpunktanordnung",
        "aktion": "bestellung",
        "netzanschluss_id": "NA-1",
        "nb_mp_id": NB,
        "antragsteller_ref": "REF-1"
    });
    h.send_losing_the_event(
        reqwest::Method::PUT,
        "/api/v1/netzzugang/antraege",
        Some(antrag.clone()),
    )
    .await;
    assert_eq!(
        h.scalar("SELECT id::text FROM netzzugang_antraege").await,
        None,
        "the Antrag must not commit without its event"
    );

    // The status change has the same shape.
    let resp = h
        .http
        .put(format!("{}/api/v1/netzzugang/antraege", h.base))
        .json(&antrag)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    let id = h
        .scalar("SELECT id::text FROM netzzugang_antraege")
        .await
        .unwrap();
    h.send_losing_the_event(
        reqwest::Method::PATCH,
        &format!("/api/v1/netzzugang/antraege/{id}/status"),
        Some(serde_json::json!({ "status": "uebermittelt" })),
    )
    .await;
    assert_eq!(
        h.scalar("SELECT status FROM netzzugang_antraege")
            .await
            .as_deref(),
        Some("erfasst"),
        "the status must not commit without its event"
    );
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_package_clearing_reply_cannot_write_master_data() {
    let h = harness().await;
    h.sql("INSERT INTO malo (malo_id, sparte, data, netzebene) VALUES ('51238696012', 'STROM', '{}', 'NSP')").await;
    let mut event = serde_json::json!({
        "dataclassification":"confidential", "datacategory":"standard", "dataregulation":"GDPR",
        "specversion": "1.0", "id": "package-reply", "source": mako_service::cloudevent::engine_source(TENANT),
        "time": "2026-12-12T08:00:00Z", "type": mako_events::mako::PROCESS_COMPLETED,
        "subject": "6f1c1e8e-0000-4000-8000-000000000001", "makopid": 55692,
        "data": {"pid": 55692, "malo_id": "51238696012", "objekt": "PAKET_ID",
                 "stammdaten_patch": {"netzebene": "MSP"}}
    });
    let refused = h.ingest(&event).await;
    assert_eq!(refused.status(), 422);
    assert_eq!(
        refused.json::<serde_json::Value>().await.unwrap()["code"],
        "clearing_reply_has_patch"
    );
    assert_eq!(
        h.scalar("SELECT netzebene FROM malo").await.as_deref(),
        Some("NSP")
    );
    event["data"]
        .as_object_mut()
        .unwrap()
        .remove("stammdaten_patch");
    assert_eq!(h.ingest(&event).await.status(), 202);
    assert_eq!(h.events(mako_events::markt::STAMMDATEN_GEAENDERT).await, 0);
}

/// The ingest's idempotency marker commits with the Stammdatenänderung it
/// carries: a failed apply answers `500`, so makod redelivers and the
/// redelivery applies it — instead of a `202` whose marker swallows every
/// redelivery as a duplicate.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_failed_stammdaten_apply_leaves_the_event_redeliverable() {
    let h = harness().await;
    h.sql_tenant(
        "INSERT INTO nelo (nelo_id, tenant, sparte, nb_mp_id) \
         VALUES ('E1234567890', $1, 'STROM', $1)",
    )
    .await;
    let event = serde_json::json!({
        "dataclassification":"confidential", "datacategory":"standard", "dataregulation":"GDPR",
        "specversion": "1.0",
        "id": "evt-stammdaten-1",
        "source": mako_service::cloudevent::engine_source(TENANT),
        "time": "2026-11-10T08:00:00Z",
        "type": mako_events::mako::PROCESS_COMPLETED,
        "subject": "6f1c1e8e-0000-4000-8000-000000000001",
        "makopid": 55_175,
        "data": {
            "malo_id": "E1234567890",
            "objekt": "NETZLOKATION",
            "sender": TENANT,
            "aenderungsdatum": "20261110",
            "stammdaten_patch": { "netzebene": "MSP" }
        }
    });
    let mismatched = h.ingest_signed(&event, "different-delivery").await;
    assert_eq!(mismatched.status(), 400);
    assert_eq!(
        mismatched.json::<serde_json::Value>().await.unwrap()["code"],
        "webhook_id_mismatch"
    );
    h.sql("ALTER TABLE nelo RENAME TO nelo_away").await;
    let first = h.ingest(&event).await;
    let first_status = first.status();
    h.sql("ALTER TABLE nelo_away RENAME TO nelo").await;
    assert_eq!(
        first_status, 500,
        "a Stammdatenänderung that could not be applied must be redelivered"
    );

    let second = h.ingest(&event).await;
    assert_eq!(second.status(), 202);
    assert_eq!(
        h.scalar("SELECT netzebene FROM nelo").await.as_deref(),
        Some("MSP"),
        "the redelivery applies the change"
    );
    let forwarded = h.scalar("SELECT envelope->>'time' FROM event_outbox WHERE ce_type = 'de.mako.engine.process.completed'").await;
    assert_eq!(
        forwarded.as_deref(),
        event["time"].as_str(),
        "redelivery preserves the receipt instant"
    );
    assert_eq!(h.events(mako_events::markt::STAMMDATEN_GEAENDERT).await, 1);
}

/// A Netzlokation's Stammdatenänderung (55615, „NB an LF") applies only from
/// its Netzbetreiber; another partner gets `403` and the column keeps its
/// value.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_nelo_change_from_another_party_is_refused() {
    let h = harness().await;
    h.sql_tenant(
        "INSERT INTO nelo (nelo_id, tenant, sparte, nb_mp_id, netzebene) \
         VALUES ('E1234567890', $1, 'STROM', $1, 'NSP')",
    )
    .await;
    let event = |id: &str, sender: &str| {
        serde_json::json!({
            "dataclassification":"confidential", "datacategory":"standard", "dataregulation":"GDPR",
            "specversion": "1.0", "id": id, "source": mako_service::cloudevent::engine_source(TENANT),
            "time": "2026-11-10T08:00:00Z", "type": mako_events::mako::PROCESS_COMPLETED,
            "subject": "6f1c1e8e-0000-4000-8000-000000000001", "makopid": 55_615,
            "data": {"pid": 55_615, "malo_id": "E1234567890", "objekt": "NETZLOKATION",
                     "sender": sender, "aenderungsdatum": "20261110",
                     "stammdaten_patch": {"netzebene": "MSP"}}
        })
    };
    assert_eq!(
        h.ingest(&event("nelo-foreign", "9900777000007"))
            .await
            .status(),
        403
    );
    assert_eq!(
        h.scalar("SELECT netzebene FROM nelo").await.as_deref(),
        Some("NSP")
    );
    assert_eq!(h.ingest(&event("nelo-nb", TENANT)).await.status(), 202);
    assert_eq!(
        h.scalar("SELECT netzebene FROM nelo").await.as_deref(),
        Some("MSP")
    );
}

/// A received Änderung der Lokationsbündelstruktur applies only from the
/// Marktlokation's recorded Netzbetreiber, on the begin of its Zeitraum — a
/// 55173 carries no Änderungsdatum; from anyone else it is refused with a
/// `403` makod dead-letters, and nothing changes.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_structure_change_applies_only_from_the_recorded_netzbetreiber() {
    let h = harness().await;
    h.sql("INSERT INTO malo (malo_id, sparte, data) VALUES ('51238696012', 'STROM', '{}')")
        .await;
    h.sql_tenant(
        "INSERT INTO malo_grid (malo_id, tenant, nb_mp_id, sparte) \
         VALUES ('51238696012', $1, '9900555000005', 'STROM')",
    )
    .await;
    let event = |id: &str, sender: &str| {
        serde_json::json!({
            "dataclassification":"confidential", "datacategory":"standard", "dataregulation":"GDPR",
            "specversion": "1.0", "id": id, "source": mako_service::cloudevent::engine_source(TENANT),
            "time": "2026-12-12T08:00:00Z", "type": mako_events::mako::PROCESS_COMPLETED,
            "subject": "6f1c1e8e-0000-4000-8000-000000000001", "makopid": 55_173,
            "data": {"pid": 55_173, "malo_id": "51238696012", "objekt": "LOKATIONSBUENDEL",
                     "sender": sender, "aenderungsdatum": "",
                     "stammdaten_patch": {"lokationsbuendel": {"zeitraeume": [{
                         "ab": "2027-01-01", "struktur": "9992000000026",
                         "objekte": [{"typ": "MALO", "id": "51238696012",
                                      "objektcode": "9992000001016"}]}]}}}
        })
    };
    let refused = h.ingest(&event("bundle-foreign", "9900777000007")).await;
    assert_eq!(refused.status(), 403);
    assert_eq!(
        h.scalar("SELECT lokationsbuendel_objektcode FROM malo")
            .await,
        None
    );
    assert_eq!(
        h.events(mako_events::markt::MALO_STAMMDATEN_GEAENDERT)
            .await,
        0
    );

    let applied = h.ingest(&event("bundle-nb", "9900555000005")).await;
    assert_eq!(applied.status(), 202);
    assert_eq!(
        h.scalar("SELECT lokationsbuendel_objektcode FROM malo")
            .await
            .as_deref(),
        Some("9992000001016")
    );
    assert_eq!(
        h.events(mako_events::markt::MALO_STAMMDATEN_GEAENDERT)
            .await,
        1
    );
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn an_anmeldung_uses_the_process_subject_across_signed_deliveries() {
    let h = harness().await;
    let origin = uuid::Uuid::new_v4();
    let mut event = serde_json::json!({
        "dataclassification":"confidential", "datacategory":"standard", "dataregulation":"GDPR",
        "specversion": "1.0", "id": "application-1", "source": mako_service::cloudevent::engine_source(TENANT),
        "time": "2026-11-10T08:00:00Z", "type": mako_events::mako::PROCESS_INITIATED,
        "makopid": 55_001, "data": {"malo_id": "51238696012", "new_supplier": "9911111111111",
        "grid_operator": NB, "process_date": "20261201", "fixed_term": {"end": "20270101", "reason": "E03"}}
    });
    for subject in [serde_json::Value::Null, serde_json::json!("unknown")] {
        event["subject"] = subject;
        let response = h.ingest(&event).await;
        assert_eq!(response.status(), 422);
        assert_eq!(
            response.json::<serde_json::Value>().await.unwrap()["code"],
            "invalid_process_subject"
        );
    }
    event["subject"] = serde_json::json!(origin);
    assert_eq!(h.ingest(&event).await.status(), 202);
    let original = event.clone();
    let mut conflicting = event.clone();
    conflicting["id"] = serde_json::json!("application-1-changed-receipt");
    conflicting["time"] = serde_json::json!("2026-11-10T09:00:00Z");
    let response = h.ingest(&conflicting).await;
    assert_eq!(response.status(), 409);
    assert_eq!(
        response.json::<serde_json::Value>().await.unwrap()["code"],
        "application_receipt_conflict"
    );
    let supply = marktd::pg::PgVersorgungsStatusRepository::new(h.pool.clone())
        .find(&"51238696012".parse().unwrap(), TENANT)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        supply.zuordnungen[0].received_at,
        Some(time::macros::datetime!(2026-11-10 08:00 UTC))
    );
    event["type"] = serde_json::json!(mako_events::mako::PROCESS_COMPLETED);
    event["makopid"] = serde_json::json!(55_002);
    event["data"]["pid"] = serde_json::json!(55_002);
    event["data"]["accepted"] = serde_json::json!(true);
    event["data"]["outcome"] = serde_json::json!("accepted");
    let mut conflicting = event.clone();
    conflicting["id"] = serde_json::json!("confirmation-2");
    conflicting["data"]["outcome"] = serde_json::json!("rejected");
    assert_eq!(h.ingest(&conflicting).await.status(), 422);
    event["id"] = serde_json::json!("confirmation-1");
    event["subject"] = serde_json::json!(uuid::Uuid::new_v4());
    assert_eq!(h.ingest(&event).await.status(), 202);
    assert_eq!(
        h.scalar("SELECT status FROM lf_zuordnung").await.as_deref(),
        Some("Angekuendigt")
    );
    event["id"] = serde_json::json!("confirmation-2");
    event["subject"] = serde_json::json!(origin);
    assert_eq!(h.ingest(&event).await.status(), 202);
    assert_eq!(h.ingest(&event).await.status(), 202);
    assert_eq!(
        h.scalar("SELECT status FROM lf_zuordnung").await.as_deref(),
        Some("Aktiv")
    );
    let mut replay = original;
    replay["id"] = serde_json::json!("another-delivery-of-the-application");
    assert_eq!(h.ingest(&replay).await.status(), 202);
    assert_eq!(
        h.scalar("SELECT count(*)::text FROM lf_zuordnung")
            .await
            .as_deref(),
        Some("1")
    );
    assert_eq!(
        h.scalar("SELECT zuordnungsende::text FROM lf_zuordnung")
            .await
            .as_deref(),
        Some("2026-12-31")
    );
    assert_eq!(h.events(mako_events::markt::VERSORGUNG_CHANGED).await, 2);
    let unmeasured = uuid::Uuid::new_v4();
    let mut application = serde_json::json!({
        "dataclassification":"confidential", "datacategory":"standard", "dataregulation":"GDPR",
        "specversion":"1.0", "id":"unmeasured-1", "source":mako_service::cloudevent::engine_source(TENANT), "subject":unmeasured,
        "time":"2026-11-11T08:00:00Z", "type":mako_events::mako::PROCESS_INITIATED, "makopid":55_077,
        "data":{"malo_id":"51238696012","new_supplier":"9911111111111","grid_operator":NB,
                "process_date":"20261205","transaktionsgrund_ergaenzung":"ZW2"}
    });
    let parent = "51238696012".parse().unwrap();
    let supply = marktd::pg::PgVersorgungsStatusRepository::new(h.pool.clone());
    assert_eq!(h.ingest(&application).await.status(), 202);
    let at = supply.find(&parent, TENANT).await.unwrap().unwrap();
    assert_eq!(at.zuordnungen.len(), 1);
    assert_eq!(at.unmeasured_applications.len(), 1);
    assert_eq!(at.unmeasured_applications[0].process_id, unmeasured);
    assert_eq!(
        at.unmeasured_applications[0].received_at,
        time::macros::datetime!(2026-11-11 08:00 UTC)
    );
    application["type"] = serde_json::json!(mako_events::mako::PROCESS_COMPLETED);
    application["id"] = serde_json::json!("unmeasured-declined");
    application["makopid"] = serde_json::json!(55_080);
    application["data"]["pid"] = serde_json::json!(55_080);
    application["data"]["accepted"] = serde_json::json!(false);
    application["data"]["outcome"] = serde_json::json!("rejected");
    assert_eq!(h.ingest(&application).await.status(), 202);
    assert!(
        supply
            .find(&parent, TENANT)
            .await
            .unwrap()
            .unwrap()
            .unmeasured_applications
            .is_empty()
    );
}

/// fristen-and-deadlines/SR-026 — the receipt and recipient are bound to the dated Tranche.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_signed_existing_tranche_switch_projects_only_its_dated_parent() {
    let h = harness().await;
    let tranche = "10001234558";
    let malo = "51238696012";
    let origin = uuid::Uuid::new_v4();
    h.sql_tenant("INSERT INTO versorgungsstatus (tenant,malo_id,nb_mp_id,lieferstatus) VALUES ($1,'51238696012','9900357000004','Beliefert')").await;
    h.sql_tenant("INSERT INTO lf_zuordnung (tenant,malo_id,tranche_id,lf_mp_id,prozent,status,zuordnungsbeginn) VALUES ($1,'51238696012','10001234558','9900000000001',37.5,'Aktiv','2026-10-01')").await;
    let dated = |date| {
        h.http.get(format!(
            "{}/api/v1/versorgung/{tranche}?tranche_on={date}",
            h.base
        ))
    };
    assert_eq!(dated("2026-09-30").send().await.unwrap().status(), 404);
    let mut event = serde_json::json!({
        "dataclassification":"confidential", "datacategory":"standard", "dataregulation":"GDPR",
        "specversion":"1.0", "id":"existing-tranche", "source":mako_service::cloudevent::engine_source(TENANT), "subject":origin,
        "time":"2026-11-10T08:00:00Z", "type":mako_events::mako::PROCESS_INITIATED, "makopid":55_077,
        "data":{"malo_id":tranche, "transaktionsgrund_ergaenzung":"ZW1", "new_supplier":"9900000000003","grid_operator":NB,"process_date":"20261201"}
    });
    assert_eq!(h.ingest(&event).await.status(), 202);
    let supply: serde_json::Value = dated("2026-12-01")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(supply["malo_id"], malo);
    let pending = supply["zuordnungen"]
        .as_array()
        .unwrap()
        .iter()
        .find(|z| z["process_id"] == origin.to_string())
        .unwrap();
    assert_eq!(pending["tranche_id"], tranche);
    assert_eq!(
        pending["prozent"]
            .as_str()
            .unwrap()
            .parse::<rust_decimal::Decimal>()
            .unwrap(),
        rust_decimal::Decimal::new(375, 1)
    );
    assert!(pending["received_at"].is_string());
    event["type"] = serde_json::json!(mako_events::mako::PROCESS_COMPLETED);
    event["makopid"] = serde_json::json!(55_078);
    event["data"]["pid"] = serde_json::json!(55_078);
    event["data"]["accepted"] = serde_json::json!(true);
    event["data"]["outcome"] = serde_json::json!("accepted");
    event["id"] = serde_json::json!("tranche-confirmation");
    event["data"]["confirmed_tranche"] =
        serde_json::json!({"parent":malo,"id":tranche,"basis":"ZD1","percentage":"38.5"});
    assert_eq!(h.ingest(&event).await.status(), 500);
    event["data"]["confirmed_tranche"]["percentage"] = serde_json::json!("37.5");
    assert_eq!(h.ingest(&event).await.status(), 202);
    for (date, holder) in [
        ("2026-11-30", "9900000000001"),
        ("2026-12-01", "9900000000003"),
    ] {
        let supply: mako_markt::repository::VersorgungsStatusRecord = dated(date)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let on = time::Date::parse(
            date,
            time::macros::format_description!("[year]-[month]-[day]"),
        )
        .unwrap();
        assert_eq!(
            supply.named_tranche_on(tranche, on).unwrap().lf_mp_id,
            holder
        );
    }
    assert_eq!(
        h.scalar("SELECT count(*)::text FROM versorgungsstatus")
            .await
            .as_deref(),
        Some("1")
    );
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_bounded_anmeldung_cancels_only_its_confirmed_future_assignments() {
    let h = harness().await;
    h.sql_tenant("INSERT INTO versorgungsstatus (tenant,malo_id,nb_mp_id,lieferstatus) VALUES ($1,'51238696012','9900357000004','Beliefert')").await;
    h.sql_tenant("INSERT INTO lf_zuordnung (tenant,malo_id,lf_mp_id,prozent,status,zuordnungsbeginn,zuordnungsende)
        VALUES ($1,'51238696012','9900000000001',100,'Abgeloest','2026-12-10','2026-12-31'),
               ($1,'51238696012','9900000000003',100,'Aktiv','2027-01-01',NULL),
               ($1,'51238696012','9911111111111',100,'Angekuendigt','2026-12-15',NULL)").await;
    let origin = uuid::Uuid::new_v4();
    let mut event = serde_json::json!({"dataclassification":"confidential", "datacategory":"standard", "dataregulation":"GDPR",
        "specversion":"1.0", "id":"bounded-in","source":mako_service::cloudevent::engine_source(TENANT),"subject":origin,
        "type":mako_events::mako::PROCESS_INITIATED, "time":"2026-11-10T08:00:00Z","makopid":55_001,
        "data":{"malo_id":"51238696012","new_supplier":"9900357000004","grid_operator":NB,"process_date":"20261201","fixed_term":{"end":"20270101","reason":"E03"}}});
    assert_eq!(h.ingest(&event).await.status(), 202);
    let malo = "51238696012".parse().unwrap();
    let repo = marktd::pg::PgVersorgungsStatusRepository::new(h.pool.clone());
    let supply = repo.find(&malo, TENANT).await.unwrap().unwrap();
    let earlier = time::macros::date!(2026 - 12 - 01);
    let end = time::macros::date!(2027 - 01 - 01);
    let owed: Vec<_> = supply
        .displaced_after(earlier, Some(end), None)
        .map(|d| d.lf_mp_id.as_str())
        .collect();
    assert_eq!(owed, ["9900000000001"]);
    event["type"] = serde_json::json!(mako_events::mako::PROCESS_COMPLETED);
    event["id"] = serde_json::json!("bounded-confirmed");
    event["makopid"] = serde_json::json!(55_002);
    event["data"]["pid"] = serde_json::json!(55_002);
    event["data"]["accepted"] = serde_json::json!(true);
    event["data"]["outcome"] = serde_json::json!("accepted");
    event["data"]["displaced_assignments"] = serde_json::json!([{"supplier":"9900000000003","location":"51238696012","tranche":false,"start":"2027-01-01"}]);
    assert_eq!(h.ingest(&event).await.status(), 500);
    event["data"]["displaced_assignments"] = serde_json::json!([{"supplier":"9900000000001","location":"51238696012","tranche":false,"start":"2026-12-10"}]);
    let writer = uuid::Uuid::new_v4();
    sqlx::query(
        "UPDATE lf_zuordnung SET process_id = $1 WHERE tenant = $2 AND lf_mp_id = '9900000000001'",
    )
    .bind(writer)
    .bind(TENANT)
    .execute(&h.pool)
    .await
    .unwrap();
    event["data"]["displaced_assignments"][0]["original_application"] = serde_json::json!(origin);
    assert_eq!(h.ingest(&event).await.status(), 500);
    event["data"]["displaced_assignments"][0]["original_application"] = serde_json::json!(writer);
    assert_eq!(h.ingest(&event).await.status(), 202);
    let supply = repo.find(&malo, TENANT).await.unwrap().unwrap();
    assert_eq!(
        supply
            .single_assignment_on(time::macros::date!(2026 - 12 - 15))
            .unwrap()
            .lf_mp_id,
        "9900357000004"
    );
    assert_eq!(
        supply.single_assignment_on(end).unwrap().lf_mp_id,
        "9900000000003"
    );
    assert_eq!(supply.angekuendigte().count(), 1);
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn each_source_can_publish_its_own_event_id_once() {
    let h = harness().await;
    let mut event = serde_json::json!({
        "dataclassification":"confidential", "datacategory":"standard", "dataregulation":"GDPR",
        "specversion": "1.0", "id": "delivery-1", "source": "/makod/first",
        "type": mako_events::mako::MESSAGE_SENT, "time":"2026-12-01T12:00:00Z", "data": {}
    });
    let mut missing = event.clone();
    missing
        .as_object_mut()
        .unwrap()
        .remove("dataclassification");
    assert_eq!(h.ingest(&missing).await.status(), 422);
    assert_eq!(h.events(mako_events::mako::MESSAGE_SENT).await, 0);
    for source in [
        "/makod/first",
        "/makod/second",
        "/makod/first",
        "/makod/second",
    ] {
        event["source"] = serde_json::json!(source);
        let response = h.ingest(&event).await;
        assert_eq!(response.status(), 202, "{}", response.text().await.unwrap());
    }
    let mut changed = event.clone();
    changed["data"]["x"] = serde_json::json!("changed");
    let conflict = h.ingest(&changed).await;
    assert_eq!(conflict.status(), 409);
    assert_eq!(
        conflict.json::<serde_json::Value>().await.unwrap()["code"],
        "event_delivery_conflict"
    );
    assert_eq!(h.ingest(&event).await.status(), 202);
    assert_eq!(h.events(mako_events::mako::MESSAGE_SENT).await, 2);

    event["id"] = serde_json::json!("concurrent");
    changed["id"] = event["id"].clone();
    let (a, b) = tokio::join!(h.ingest(&event), h.ingest(&changed));
    let mut statuses = [a.status().as_u16(), b.status().as_u16()];
    statuses.sort();
    assert_eq!(statuses, [202, 409]);
    assert_eq!(h.events(mako_events::mako::MESSAGE_SENT).await, 3);
}
