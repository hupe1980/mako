//! Settlement SQL and HTTP tests. Run `just test-einsd-db` with Docker available.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use mako_test_support::postgres::{Database, postgres};
use sqlx::PgPool;
use tower::ServiceExt as _;

const SCHEMA: &str = include_str!("../../migrations/0001_schema.sql");

async fn test_pool() -> Database {
    let (pool, container) = postgres(10).await;
    sqlx::raw_sql(SCHEMA)
        .execute(&pool)
        .await
        .expect("apply schema");
    // Every plant needs an operator to be settled — see `regelbesteuert`.
    seed_operator(&pool, "EB-1", "REGELBESTEUERUNG").await;
    (pool, container)
}

/// Insert an Anlagenbetreiber directly.
async fn seed_operator(pool: &PgPool, einspeiser_id: &str, ust_status: &str) {
    seed_operator_for(pool, einspeiser_id, TENANT, ust_status).await;
}

async fn seed_operator_for(pool: &PgPool, einspeiser_id: &str, tenant: &str, ust_status: &str) {
    sqlx::query(
        "INSERT INTO einspeiser (einspeiser_id, tenant, name, ust_status,
                                 bank_iban, bank_bic, zahlungsempfaenger)
         VALUES ($1, $2, $1, $3, 'DE02120300000000202051', 'BYLADEM1001', $1)
         ON CONFLICT (einspeiser_id, tenant) DO UPDATE SET ust_status = EXCLUDED.ust_status",
    )
    .bind(einspeiser_id)
    .bind(tenant)
    .bind(ust_status)
    .execute(pool)
    .await
    .unwrap_or_else(|e| panic!("seed operator {einspeiser_id}: {e}"));
}

const TENANT: &str = "9900357000004";

fn test_config() -> einsd::config::EinsdConfig {
    einsd::config::EinsdConfig {
        database: mako_service::config::DatabaseConfig {
            url: String::new(),
            migration_url: None,
            pool_size: 10,
            min_connections: 0,
            acquire_timeout_secs: 30,
            idle_timeout_secs: 600,
            max_lifetime_secs: 1_800,
        },
        http: mako_service::config::HttpConfig::on_port(9180),
        tenant: TENANT.to_owned(),
        erp_webhook_url: None,
        erp_hmac_secret: None,
        edmd_url: None,
        edmd_api_key: None,
        accountingd_url: None,
        accountingd_api_key: None,
        marktd_url: None,
        marktd_api_key: None,
        alert_interval_secs: None,
        jahresmarktwert_url: None,
        jahresmarktwert_import_interval_secs: None,
        auto_settle_from_day: None,
        auto_settle_catchup_months: None,
        mcp: Default::default(),
        oidc: None,
        allow_insecure_no_auth: true,
        beihilfevorbehalt: Default::default(),
        policy: Default::default(),
    }
}

/// Build the real router over a test pool, with auth disabled.
///
/// `OidcVerifier::disabled` admits every caller as `dev-admin` holding every
/// market role, so these tests exercise routing, extractors and SQL rather than
/// the Cedar decision — which [`the_policy_gates_settlement_writes_by_role`]
/// covers separately, against the policy itself.
fn test_router(pool: PgPool) -> axum::Router {
    test_router_with(pool, test_config())
}

/// [`test_router`] over `cfg`.
fn test_router_with(pool: PgPool, cfg: einsd::config::EinsdConfig) -> axum::Router {
    let cfg = std::sync::Arc::new(cfg);
    let http = std::sync::Arc::new(reqwest::Client::new());
    let cedar = std::sync::Arc::new(
        mako_service::cedar::CedarEnforcer::from_policy_str(include_str!(
            "../../policies/einsd.cedar"
        ))
        .expect("einsd.cedar parses"),
    );
    let oidc = mako_service::oidc::OidcVerifier::disabled(TENANT);
    let mcp_state = std::sync::Arc::new(einsd::mcp_server::EinsdMcpState {
        pool: pool.clone(),
        tenant: TENANT.to_owned(),
        auth: mako_service::mcp_auth::McpAuth::from_auth_config(&Default::default(), TENANT),
        cfg: std::sync::Arc::clone(&cfg),
        http_client: std::sync::Arc::clone(&http),
    });
    let einrichtung = std::sync::Arc::new(mako_service::setup_report::<einsd::Einsd>(&cfg));
    einsd::routes::build_router(einsd::routes::RouterDeps {
        cfg,
        http_client: http,
        cedar,
        oidc,
        pool,
        mcp_state,
        shutdown: mako_service::shutdown::token(),
        einrichtung,
    })
}

/// A minimal registerable plant.
/// A regelbesteuerter Anlagenbetreiber.
///
/// Every settlement needs one: the Umsatzsteuer of a Gutschrift is the operator's
/// declared status, so `build_settle_input` takes the operator rather than
/// deriving a rate from the plant.
fn regelbesteuert() -> einsd::pg_einspeiser::Einspeiser {
    einsd::pg_einspeiser::Einspeiser {
        einspeiser_id: "EB-1".to_owned(),
        name: "Testbetreiber".to_owned(),
        mastr_akteur_id: None,
        ust_status: "REGELBESTEUERUNG".to_owned(),
        bank_iban: Some("DE02120300000000202051".to_owned()),
        bank_bic: Some("BYLADEM1001".to_owned()),
        zahlungsempfaenger: Some("Testbetreiber".to_owned()),
        zahlungsempfaenger_anschrift: None,
    }
}

fn anlage_json(tr_id: &str) -> serde_json::Value {
    serde_json::json!({
        "tr_id": tr_id,
        "malo_id": "51238696781",
        "eeg_gesetz": 2023,
        "inbetriebnahme": "2024-06-01",
        "leistung_kwp": "9.5",
        "erzeugungsart": "SOLAR_AUFDACH",
        "verguetungssatz_ct": "8.11",
        "settlement_model": "VERGUETUNG",
        "einspeiser_id": "EB-1",
    })
}

/// § 36i with § 100 Abs. 8 EEG 2027: support of a tendered turbine built late
/// ends 20 years after the 36th month from its award, not after commissioning.
#[tokio::test]
#[ignore = "requires Docker"]
async fn a_late_tendered_turbine_is_supported_from_the_36th_month_after_its_award() {
    let (pool, _db) = test_pool().await;
    let app = test_router(pool.clone());
    let mut plant = anlage_json("TR-WIND-36I");
    for (key, value) in [
        ("erzeugungsart", "WIND_ONSHORE"),
        ("settlement_model", "AUSSCHREIBUNG"),
        ("ausschreibungs_zuschlag_id", "WIN-2024-001234"),
        ("zuschlagswert_ct", "7.35"),
        ("gebotstermin", "2024-05-01"),
        ("inbetriebnahme", "2027-10-20"),
    ] {
        plant[key] = value.into();
    }
    let (status, body) = post_json(&app, "/api/v1/anlagen", plant.clone()).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert!(body.contains("zuschlag_datum"), "{body}");
    plant["zuschlag_datum"] = "2024-08-20".into();
    let mut ohne_gebotstermin = plant.clone();
    ohne_gebotstermin
        .as_object_mut()
        .unwrap()
        .remove("gebotstermin");
    let (status, body) = post_json(&app, "/api/v1/anlagen", ohne_gebotstermin).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert!(body.contains("gebotstermin"), "{body}");
    // An award follows the Gebotstermin of its round.
    let mut vertauscht = plant.clone();
    vertauscht["gebotstermin"] = "2024-08-21".into();
    let (status, body) = post_json(&app, "/api/v1/anlagen", vertauscht).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert!(
        body.contains("gebotstermin 2024-08-21") && body.contains("zuschlag_datum 2024-08-20"),
        "{body}"
    );
    let (status, body) = post_json(&app, "/api/v1/anlagen", plant).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let ende: time::Date =
        sqlx::query_scalar("SELECT foerderendedatum FROM eeg_anlagen WHERE tr_id = 'TR-WIND-36I'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(ende, time::macros::date!(2047 - 08 - 20));
}

#[tokio::test]
#[ignore = "requires Docker"]
async fn onshore_pilot_status_requires_wind_on_registration_and_direct_writes() {
    let (pool, _db) = test_pool().await;
    let app = test_router(pool.clone());
    let mut plant = anlage_json("TR-PILOT");
    plant["pilot_wind_basis"] = "ONSHORE_RESEARCH".into();
    let (status, body) = post_json(&app, "/api/v1/anlagen", plant.clone()).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert!(body.contains("WIND_ONSHORE"));
    plant["erzeugungsart"] = "WIND_ONSHORE".into();
    let (status, body) = post_json(&app, "/api/v1/anlagen", plant).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let mut replacement = anlage_json("TR-PILOT");
    replacement["erzeugungsart"] = "WIND_OFFSHORE".into();
    replacement["pilot_wind_basis"] = "ONSHORE_PROTOTYPE".into();
    let uri = "/api/v1/anlagen/TR-PILOT";
    let (status, body) = put_json(&app, uri, replacement.clone()).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    replacement["pilot_wind_basis"] = "OFFSHORE_PILOT".into();
    let (status, body) = put_json(&app, uri, replacement).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let error = sqlx::query(
        "UPDATE eeg_anlagen SET erzeugungsart = 'SOLAR_AUFDACH' WHERE tenant = $1 AND tr_id = $2",
    )
    .bind(TENANT)
    .bind("TR-PILOT")
    .execute(&pool)
    .await
    .unwrap_err();
    assert_eq!(
        error.as_database_error().and_then(|e| e.constraint()),
        Some("pilot_wind_technology")
    );
}

/// A tendered onshore wind row carries its `zuschlag_datum` and `gebotstermin`
/// whoever writes it: the Förderende is derived from both, and a writer that
/// bypasses `validate::check` would leave a row the derivation cannot read.
#[tokio::test]
#[ignore = "requires Docker"]
async fn a_tendered_wind_row_without_its_award_dates_is_refused_by_the_schema() {
    let (pool, _db) = test_pool().await;
    let insert = |tr_id: &'static str,
                  zuschlag_id: Option<&'static str>,
                  zuschlag_datum: Option<time::Date>,
                  gebotstermin: Option<time::Date>| {
        let pool = pool.clone();
        async move {
            sqlx::query(
                "INSERT INTO eeg_anlagen
                   (tr_id, tenant, malo_id, eeg_gesetz, inbetriebnahme, leistung_kwp,
                    erzeugungsart, verguetungssatz_ct, settlement_model, direktverm_aw_ct,
                    ausschreibungs_zuschlag_id, zuschlag_datum, gebotstermin,
                    foerderendedatum, einspeiser_id)
                 VALUES
                   ($1, $2, '51238696781', 2023, '2024-06-01', 80,
                    'WIND_ONSHORE', 8.00, 'DIREKTVERMARKTUNG', 8.00,
                    $3, $4, $5, '2044-12-31', 'EB-1')",
            )
            .bind(tr_id)
            .bind(TENANT)
            .bind(zuschlag_id)
            .bind(zuschlag_datum)
            .bind(gebotstermin)
            .execute(&pool)
            .await
        }
    };
    let award = Some("WIN-2024-001234");
    let zuschlag = Some(time::macros::date!(2024 - 08 - 20));
    let termin = Some(time::macros::date!(2024 - 05 - 01));
    for (tr_id, zuschlag_datum, gebotstermin) in [
        ("TR-W-OHNE-TERMIN", zuschlag, None),
        ("TR-W-OHNE-DATUM", None, termin),
        ("TR-W-OHNE-BEIDE", None, None),
        // The Gebotstermin after its own award: the dates are swapped.
        ("TR-W-VERTAUSCHT", termin, zuschlag),
    ] {
        let error = insert(tr_id, award, zuschlag_datum, gebotstermin)
            .await
            .unwrap_err();
        assert_eq!(
            error.as_database_error().and_then(|e| e.constraint()),
            Some("wind_onshore_zuschlag_termine"),
            "{tr_id}: {error}"
        );
    }
    insert("TR-W-VOLL", award, zuschlag, termin)
        .await
        .expect("a row with both dates is admitted");
    insert("TR-W-OHNE-ZUSCHLAG", None, None, None)
        .await
        .expect("a wind row without an award id is not bound");
    let error = sqlx::query(
        "UPDATE eeg_anlagen SET gebotstermin = NULL WHERE tenant = $1 AND tr_id = 'TR-W-VOLL'",
    )
    .bind(TENANT)
    .execute(&pool)
    .await
    .unwrap_err();
    assert_eq!(
        error.as_database_error().and_then(|e| e.constraint()),
        Some("wind_onshore_zuschlag_termine")
    );
}

async fn router_with_metering(
    pool: &PgPool,
    energy: serde_json::Value,
) -> (axum::Router, tokio::task::JoinHandle<()>) {
    let edmd = axum::Router::new().route(
        "/api/v1/energy/{malo}",
        axum::routing::get(async move || axum::Json(energy)),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut cfg = test_config();
    cfg.edmd_url = Some(format!("http://{}", listener.local_addr().unwrap()));
    let stub = tokio::spawn(async move { axum::serve(listener, edmd).await.unwrap() });
    let app = test_router_with(pool.clone(), cfg);
    (app, stub)
}

async fn post_json(app: &axum::Router, uri: &str, body: serde_json::Value) -> (StatusCode, String) {
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(uri)
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .expect("router responds");
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .expect("body");
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

async fn put_json(app: &axum::Router, uri: &str, body: serde_json::Value) -> (StatusCode, String) {
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri(uri)
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .expect("router responds");
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .expect("body");
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

async fn get_json(app: &axum::Router, uri: &str) -> (StatusCode, String) {
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(uri)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("router responds");
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .expect("body");
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

/// Insert a plant directly.
///
/// `foerderendedatum` is nullable — a KWKG plant has none, because § 8 KWKG caps
/// the Zuschlag in Vollbenutzungsstunden rather than on a date. These fixtures
/// are EEG plants, for which the service derives it at registration from the
/// commissioning date, so a direct insert supplies it too.
async fn seed_plant(pool: &PgPool, tr_id: &str, tenant: &str, extra_cols: &str, extra_vals: &str) {
    // The plant's operator is per tenant, so a second tenant needs its own.
    seed_operator_for(pool, "EB-1", tenant, "REGELBESTEUERUNG").await;
    let sql = format!(
        "INSERT INTO eeg_anlagen
           (tr_id, tenant, malo_id, eeg_gesetz, inbetriebnahme, leistung_kwp,
            erzeugungsart, verguetungssatz_ct, settlement_model, foerderendedatum,
            einspeiser_id{extra_cols})
         VALUES ($1, $2, '51238696781', 2023, '2024-06-01', 9.5,
                 'SOLAR_AUFDACH', 8.11, 'VERGUETUNG', '2044-12-31',
                 'EB-1'{extra_vals})"
    );
    sqlx::query(mako_service::sql::dynamic(sql))
        .bind(tr_id)
        .bind(tenant)
        .execute(pool)
        .await
        .unwrap_or_else(|e| panic!("seed plant {tr_id}: {e}"));
}

// ── Schema ↔ code agreement ───────────────────────────────────────────────────

/// The compliance projection reads the stored factors for the CHP energy limit.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn compliance_status_query_names_only_real_columns() {
    let (pool, _pg) = test_pool().await;
    seed_plant(&pool, "P1", TENANT, ", kwk_foerderdauer_h", ", 30000").await;

    // The exact projection the MCP tool issues.
    let row = sqlx::query(
        r"SELECT tr_id, erzeugungsart, leistung_kwp, eeg_gesetz,
                 mastr_registriert, mastr_nummer, mastr_datum, status,
                 inbetriebnahme, foerderendedatum,
                 kwk_strom_kwh_gesamt, kwk_foerderdauer_h
          FROM eeg_anlagen WHERE tr_id = $1 AND tenant = $2",
    )
    .bind("P1")
    .bind(TENANT)
    .fetch_optional(&pool)
    .await;
    assert!(row.is_ok(), "compliance projection must run: {row:?}");
    assert!(row.unwrap().is_some());
}

/// The receipts upsert must be able to match its own index.
///
/// `sr_unique_initial` is a *partial* unique index (`WHERE is_correction =
/// false`). Postgres cannot infer a partial index from the column list alone, so
/// an `ON CONFLICT (cols)` without the predicate raises "no unique or exclusion
/// constraint matching the ON CONFLICT specification" — which is what the
/// award-expired settlement path did on every call.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn receipt_upsert_matches_the_partial_unique_index() {
    let (pool, _pg) = test_pool().await;
    seed_plant(&pool, "P1", TENANT, "", "").await;

    let upsert = r"INSERT INTO settlement_receipts
                     (id, tr_id, tenant, billing_year, billing_month,
                      settlement_model, einspeisemenge_kwh, settlement_eur, status)
                   VALUES ($1, 'P1', $2, 2026, 7, 'VERGUETUNG', 100, 8.11, $3)
                   ON CONFLICT (tr_id, tenant, billing_year, billing_month)
                       WHERE is_correction = false DO UPDATE
                   SET status = EXCLUDED.status, settled_at = now()";

    for status in ["calculated", "foerderung_beendet"] {
        sqlx::query(upsert)
            .bind(uuid::Uuid::new_v4())
            .bind(TENANT)
            .bind(status)
            .execute(&pool)
            .await
            .unwrap_or_else(|e| panic!("upsert must match the partial index: {e}"));
    }

    let (count, status): (i64, String) =
        sqlx::query_as("SELECT count(*), max(status) FROM settlement_receipts WHERE tr_id = 'P1'")
            .fetch_one(&pool)
            .await
            .expect("read back");
    assert_eq!(count, 1, "second upsert must update, not insert");
    assert_eq!(status, "foerderung_beendet");
}

/// A correction and its original coexist — the index only constrains originals.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_correction_may_coexist_with_the_receipt_it_corrects() {
    let (pool, _pg) = test_pool().await;
    seed_plant(&pool, "P1", TENANT, "", "").await;

    let original = uuid::Uuid::new_v4();
    for (id, is_corr, corr_of) in [
        (original, false, None),
        (uuid::Uuid::new_v4(), true, Some(original)),
    ] {
        sqlx::query(
            "INSERT INTO settlement_receipts
               (id, tr_id, tenant, billing_year, billing_month, settlement_model,
                einspeisemenge_kwh, settlement_eur, status, is_correction,
                correction_of, correction_reason)
             VALUES ($1, 'P1', $2, 2026, 7, 'VERGUETUNG', 100, 8.11,
                     'calculated', $3, $4, $5)",
        )
        .bind(id)
        .bind(TENANT)
        .bind(is_corr)
        .bind(corr_of)
        .bind(if is_corr {
            Some("Messwertkorrektur: Zaehlerstand revidiert")
        } else {
            None
        })
        .execute(&pool)
        .await
        .expect("both receipts must be storable");
    }

    // § 147 AO / GoBD: the audit trail must say why the original was superseded.
    let reason: Option<String> = sqlx::query_scalar(
        "SELECT correction_reason FROM settlement_receipts WHERE is_correction = true",
    )
    .fetch_one(&pool)
    .await
    .expect("read correction");
    assert_eq!(
        reason.as_deref(),
        Some("Messwertkorrektur: Zaehlerstand revidiert"),
        "the stated reason must survive to the audit trail"
    );
}

/// State changes must leave a transition row.
///
/// The settlement path updated `eeg_anlagen.settlement_state` in place, so the
/// prior state was unrecoverable and `get_settlement_state_history` always
/// returned empty. The CTE below is the one the service now issues.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_state_change_records_the_transition_it_came_from() {
    let (pool, _pg) = test_pool().await;
    seed_plant(&pool, "P1", TENANT, ", settlement_state", ", 'aktiv'").await;

    let previous: Option<String> = sqlx::query_scalar(
        r"WITH prev AS (
              SELECT settlement_state FROM eeg_anlagen
              WHERE tr_id = $1 AND tenant = $2
              FOR UPDATE
          ), upd AS (
              UPDATE eeg_anlagen SET settlement_state = $3, updated_at = now()
              WHERE tr_id = $1 AND tenant = $2
          )
          SELECT settlement_state FROM prev",
    )
    .bind("P1")
    .bind(TENANT)
    .bind("sanktioniert")
    .fetch_optional(&pool)
    .await
    .expect("snapshot update")
    .flatten();

    assert_eq!(
        previous.as_deref(),
        Some("aktiv"),
        "the CTE must yield the pre-update state, not the new one"
    );

    let now: String =
        sqlx::query_scalar("SELECT settlement_state FROM eeg_anlagen WHERE tr_id = 'P1'")
            .fetch_one(&pool)
            .await
            .expect("read state");
    assert_eq!(
        now, "sanktioniert",
        "and the update must still have applied"
    );
}

// ── HTTP surface ──────────────────────────────────────────────────────────────

/// § 52 Abs. 1 Nr. 11 EEG 2023 — the penalty for a missing Marktstammdatenregister
/// entry accrues from the day the Netzbetreiber registered the plant and noted
/// the entry missing, so `mastr_violation_start` is set on the first registration
/// without one, **kept** across later writes that still lack one (the clock does
/// not restart), and cleared once the entry is confirmed.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_mastr_violation_clock_starts_once_and_clears_on_confirmation() {
    let (pool, _pg) = test_pool().await;
    let app = test_router(pool.clone());

    let violation_start = async |tr_id: &str| -> Option<time::Date> {
        sqlx::query_scalar::<_, Option<time::Date>>(
            "SELECT mastr_violation_start FROM eeg_anlagen WHERE tr_id = $1",
        )
        .bind(tr_id)
        .fetch_one(&pool)
        .await
        .expect("read the violation clock")
    };

    let mut ohne = anlage_json("P-MASTR");
    ohne["mastr_registriert"] = serde_json::json!(false);
    let (status, body) = post_json(&app, "/api/v1/anlagen", ohne.clone()).await;
    assert!(status.is_success(), "register: {status} {body}");
    let started = violation_start("P-MASTR").await.expect("clock started");

    // A second write that still reports no MaStR entry must not restart it: the
    // penalty runs from when the entry was first missing, not from the last save.
    let (status, body) = post_json(&app, "/api/v1/anlagen", ohne).await;
    assert!(status.is_success(), "re-register: {status} {body}");
    assert_eq!(
        violation_start("P-MASTR").await,
        Some(started),
        "the clock runs from the first registration without an entry"
    );

    // Confirming the entry ends the violation outright.
    let mut mit = anlage_json("P-MASTR");
    mit["mastr_registriert"] = serde_json::json!(true);
    mit["mastr_nummer"] = serde_json::json!("SEE900000000001");
    let (status, body) = post_json(&app, "/api/v1/anlagen", mit).await;
    assert!(status.is_success(), "confirm: {status} {body}");
    assert_eq!(
        violation_start("P-MASTR").await,
        None,
        "a confirmed MaStR entry clears the violation"
    );

    // A plant registered with the entry present never starts a clock at all.
    let mut sofort = anlage_json("P-MASTR-OK");
    sofort["mastr_registriert"] = serde_json::json!(true);
    let (status, body) = post_json(&app, "/api/v1/anlagen", sofort).await;
    assert!(status.is_success(), "register confirmed: {status} {body}");
    assert_eq!(violation_start("P-MASTR-OK").await, None);
}

/// Registering and reading a plant through the real router.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_registered_plant_is_readable_over_http() {
    let (pool, _pg) = test_pool().await;
    let app = test_router(pool);

    let (status, body) = post_json(&app, "/api/v1/anlagen", anlage_json("P-HTTP")).await;
    assert!(
        status.is_success(),
        "register must succeed: {status} {body}"
    );

    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/anlagen/P-HTTP")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("router responds");
    assert_eq!(res.status(), StatusCode::OK);
}

/// §25 EEG 2023: the Förderende is derived at registration, not left to the caller.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn registration_derives_the_foerderende_from_the_commissioning_date() {
    let (pool, _pg) = test_pool().await;
    let app = test_router(pool.clone());
    let (status, body) = post_json(&app, "/api/v1/anlagen", anlage_json("P-FD")).await;
    assert!(status.is_success(), "{status} {body}");

    let ende: Option<time::Date> =
        sqlx::query_scalar("SELECT foerderendedatum FROM eeg_anlagen WHERE tr_id = 'P-FD'")
            .fetch_one(&pool)
            .await
            .expect("read foerderendedatum");

    // §25 Abs. 1: 20 years plus the remainder of the commissioning year.
    assert_eq!(
        ende,
        Some(time::macros::date!(2044 - 12 - 31)),
        "commissioned 2024-06-01 → end of the 20th following year"
    );
}

/// The feed-in Gutschrift VAT is the *operator's* declared § 19 UStG election,
/// held once on `einspeiser` and never per plant. Switching it reaches every one
/// of the operator's plants in the same call: two plants of one operator can
/// never bill two different VAT rates. § 12 Abs. 3 UStG (hardware supply) never
/// applies to feed-in.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_operators_ust_status_drives_the_gutschrift_vat_for_all_its_plants() {
    let (pool, _pg) = test_pool().await;
    let app = test_router(pool.clone());

    // One operator, two plants.
    let (status, body) = post_json(&app, "/api/v1/anlagen", anlage_json("P-A")).await;
    assert!(status.is_success(), "register P-A: {status} {body}");
    let (status, body) = post_json(&app, "/api/v1/anlagen", anlage_json("P-B")).await;
    assert!(status.is_success(), "register P-B: {status} {body}");

    // (1) Regelbesteuerung — 500 kWh x 8.11 ct = 40.55 EUR net x 19 % = 7.7045,
    // stored as the 7.70 EUR the Gutschrift states (BT-110 derived once).
    for tr_id in ["P-A", "P-B"] {
        let steuer = settle_and_read_steuer(&app, tr_id, 7).await;
        assert_eq!(
            steuer,
            rust_decimal::Decimal::new(770, 2),
            "{tr_id}: Regelbesteuerung bills 19 %"
        );
    }

    // (2) The operator declares § 19 Kleinunternehmer. One PUT, both plants.
    let (status, body) = put_json(
        &app,
        "/api/v1/einspeiser/EB-1",
        serde_json::json!({
            "name": "Testbetreiber",
            "ust_status": "KLEINUNTERNEHMER",
        }),
    )
    .await;
    assert!(status.is_success(), "switch to §19: {status} {body}");

    for tr_id in ["P-A", "P-B"] {
        let steuer = settle_and_read_steuer(&app, tr_id, 8).await;
        assert!(
            steuer.is_zero(),
            "{tr_id}: §19 Kleinunternehmer bills no USt, got {steuer}"
        );
    }

    // A requested reverse charge or an undeclared status cannot issue an ordinary VAT document.
    for (status, evidence) in [
        ("REVERSE_CHARGE", "reseller_evidence_missing"),
        ("UNDECLARED", "purchase_vat_undeclared"),
    ] {
        seed_operator(&pool, "EB-1", status).await;
        let (http, body) = post_json(
            &app,
            "/api/v1/anlagen/P-A/settle/2026/9",
            serde_json::json!({"einspeisemenge_kwh":"500"}),
        )
        .await;
        assert!(http.is_success(), "{body}");
        let result: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert!(result["gutschrift_nummer"].is_null());
        assert_eq!(result["payout_hold_reason"], evidence);
    }
    // (3) The election is stored once, not copied onto the plants.
    let copies: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM information_schema.columns
         WHERE table_name = 'eeg_anlagen' AND column_name = 'ust_status'",
    )
    .fetch_one(&pool)
    .await
    .expect("introspect");
    assert_eq!(copies, 0, "the plant table must not carry a VAT status");
}

/// Settle one plant for `month` 2026 and return the Gutschrift's USt amount.
async fn settle_and_read_steuer(
    app: &axum::Router,
    tr_id: &str,
    month: u8,
) -> rust_decimal::Decimal {
    let (status, body) = post_json(
        app,
        &format!("/api/v1/anlagen/{tr_id}/settle/2026/{month}"),
        serde_json::json!({ "einspeisemenge_kwh": "500" }),
    )
    .await;
    assert!(status.is_success(), "settle {tr_id}: {status} {body}");
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    serde_json::from_value(v["gutschrift_steuer_eur"].clone()).expect("steuer present")
}

/// § 21 Abs. 1 Satz 1 Nr. 1 EEG 2023 — the Einspeisevergütung mit gesetzlich
/// bestimmtem anzulegenden Wert exists only „für Strom aus Anlagen mit einer
/// installierten Leistung von bis zu 100 Kilowatt".
///
/// A larger plant left on `VERGUETUNG` is **unpaid**, not penalised: § 52 Abs. 1
/// Nr. 4 charges a § 10b breach, which only a plant *in* Direktvermarktung can
/// commit. The settlement records `kein_anspruch` at EUR 0 and issues no
/// Gutschrift; a 100 kW plant beside it settles normally, because the wording is
/// „bis zu".
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_plant_over_100_kw_on_the_einspeiseverguetung_has_no_claim() {
    let (pool, _pg) = test_pool().await;
    let app = test_router(pool.clone());
    seed_operator(&pool, "EB-1", "REGELBESTEUERUNG").await;

    let with_kwp = |tr_id: &str, kwp: &str| {
        let mut v = anlage_json(tr_id);
        v["leistung_kwp"] = serde_json::json!(kwp);
        v
    };
    for (tr_id, kwp) in [("P-150KW", "150"), ("P-100KW", "100")] {
        let (status, body) = post_json(&app, "/api/v1/anlagen", with_kwp(tr_id, kwp)).await;
        assert!(status.is_success(), "{tr_id}: {status} {body}");
    }

    let settle = async |tr_id: &str| -> serde_json::Value {
        let (status, body) = post_json(
            &app,
            &format!("/api/v1/anlagen/{tr_id}/settle/2026/3"),
            serde_json::json!({ "einspeisemenge_kwh": "5000" }),
        )
        .await;
        assert!(status.is_success(), "settle {tr_id}: {status} {body}");
        serde_json::from_str(&body).expect("settle response is JSON")
    };

    let refused = settle("P-150KW").await;
    assert_eq!(refused["status"], "kein_anspruch");
    assert_eq!(
        refused["settlement_eur"].as_str().map(str::to_owned),
        Some("0".to_owned()),
        "nothing is owed: {refused}"
    );
    assert!(
        refused["gutschrift_nummer"].is_null(),
        "no §14 UStG Gutschrift for a settlement that owes nothing: {refused}"
    );

    let paid = settle("P-100KW").await;
    assert_eq!(
        paid["status"], "calculated",
        "the wording is bis zu 100 Kilowatt, so 100 itself is inside: {paid}"
    );
}

/// A plant cannot exist without an operator.
///
/// § 7 Abs. 1 EEG 2023 puts the payment on the Netzbetreiber, so a plant nobody
/// can be paid for is not one this service can act on. Refusing at registration
/// rather than at settlement means the Gutschrift path has no VAT-less branch
/// to guess down.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_plant_cannot_be_registered_without_an_operator() {
    let (pool, _pg) = test_pool().await;
    let app = test_router(pool.clone());

    let mut body = anlage_json("P-ORPHAN");
    body.as_object_mut().unwrap().remove("einspeiser_id");
    let (status, resp) = post_json(&app, "/api/v1/anlagen", body).await;
    assert!(!status.is_success(), "no einspeiser_id: {status} {resp}");

    let mut body = anlage_json("P-GHOST");
    body["einspeiser_id"] = serde_json::json!("EB-NOBODY");
    let (status, resp) = post_json(&app, "/api/v1/anlagen", body).await;
    assert!(
        !status.is_success(),
        "unknown einspeiser_id: {status} {resp}"
    );
    assert!(
        resp.contains("einspeiser_id"),
        "the refusal must name the field, got {resp}"
    );
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn settling_an_unknown_plant_is_not_found() {
    let (pool, _pg) = test_pool().await;
    let app = test_router(pool);
    let (status, _) = post_json(
        &app,
        "/api/v1/anlagen/NOPE/settle/2026/7",
        serde_json::json!({ "einspeisemenge_kwh": "100" }),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

// ── Authorization ─────────────────────────────────────────────────────────────

/// The Cedar policy is what actually decides; these assert its shape.
///
/// Every REST route was open for the whole of the service's life while the
/// README advertised OIDC and Cedar. The policy now exists — these pin the
/// decisions it must make, so a later edit that widens them fails here.
#[test]
fn the_policy_gates_settlement_writes_by_role() {
    use mako_service::cedar::{CedarEnforcer, CedarPrincipal};

    let enforcer = CedarEnforcer::from_policy_str(include_str!("../../policies/einsd.cedar"))
        .expect("einsd.cedar parses");

    let with_roles = |roles: &[&str]| CedarPrincipal {
        sub: "user-1".to_owned(),
        tenant: TENANT.to_owned(),
        roles: roles.iter().map(|r| (*r).to_owned()).collect(),
    };

    // Reads are open to any authenticated caller inside the tenant.
    for action in ["read-anlage", "read-settlement", "read-marktdaten"] {
        assert!(
            enforcer
                .check(&with_roles(&["MSB"]), action, TENANT)
                .is_ok(),
            "{action} must be readable without a market write role"
        );
    }

    // Settling obliges the operator to pay the Anlagenbetreiber, so it is held
    // to the roles that carry that obligation.
    assert!(
        enforcer
            .check(&with_roles(&["NB"]), "run-settlement", TENANT)
            .is_ok(),
        "NB must be able to settle"
    );
    assert!(
        enforcer
            .check(&with_roles(&["MSB"]), "run-settlement", TENANT)
            .is_err(),
        "a metering operator must not be able to settle"
    );

    // Corrections re-open a closed period and are narrower again.
    assert!(
        enforcer
            .check(&with_roles(&["NB"]), "correct-settlement", TENANT)
            .is_ok(),
        "NB must be able to correct"
    );
    assert!(
        enforcer
            .check(&with_roles(&["LF"]), "correct-settlement", TENANT)
            .is_err(),
        "LF may settle but must not correct"
    );
}

/// Cedar is default-deny: another tenant's data is unreachable with no forbid rule.
#[test]
fn the_policy_denies_cross_tenant_access() {
    use mako_service::cedar::{CedarEnforcer, CedarPrincipal};

    let enforcer = CedarEnforcer::from_policy_str(include_str!("../../policies/einsd.cedar"))
        .expect("policy parses");
    let other_tenant = CedarPrincipal {
        sub: "user-1".to_owned(),
        tenant: "9999999999999".to_owned(),
        roles: vec!["NB".to_owned()],
    };

    for action in ["read-anlage", "run-settlement", "correct-settlement"] {
        assert!(
            enforcer.check(&other_tenant, action, TENANT).is_err(),
            "{action} must not cross a tenant boundary"
        );
    }
}

// ── Tenant isolation ──────────────────────────────────────────────────────────

/// Two tenants may register the same `tr_id` without colliding.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_same_plant_id_in_two_tenants_is_two_plants() {
    let (pool, _pg) = test_pool().await;
    for tenant in ["T1", "T2"] {
        seed_plant(&pool, "SHARED", tenant, "", "").await;
    }

    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM eeg_anlagen WHERE tr_id = 'SHARED'")
        .fetch_one(&pool)
        .await
        .expect("count");
    assert_eq!(count, 2);
}

/// The tariff reference table ships seeded — a lookup against an empty table
/// would silently return no rate rather than the statutory one.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_statutory_rate_table_is_seeded_by_the_schema() {
    let (pool, _pg) = test_pool().await;
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM eeg_verguetungssaetze")
        .fetch_one(&pool)
        .await
        .expect("count rates");
    assert!(count > 0, "eeg_verguetungssaetze must ship seeded");
}

// ── Auction metadata (§22, §22b, §39n) ────────────────────────────────────────

/// The award facts must survive registration, and the **awarded** value must be
/// the one the settlement uses.
///
/// Two invariants meet here. Every field of `AusschreibungMetadata` has to be
/// carried from the registration — defaulting any of them makes §22b
/// Bürgerenergie and §39n Innovationsausschreibung unreachable however the plant
/// was registered. And the plant carries **two** AW columns: a tender plant
/// registered with `zuschlagswert_ct` — the field named after its award, which
/// is what an operator reaches for — must not settle at AW = 0 and report that
/// as a `calculated` result.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn auction_metadata_survives_registration() {
    let (pool, _pg) = test_pool().await;
    let app = test_router(pool.clone());

    let mut body = anlage_json("P-AUCTION");
    body["settlement_model"] = serde_json::json!("AUSSCHREIBUNG");
    body["ausschreibungs_zuschlag_id"] = serde_json::json!("SEE-2024-001234");
    body["zuschlagswert_ct"] = serde_json::json!("7.35");
    body["gebotstermin"] = serde_json::json!("2024-02-01");
    body["zuschlag_datum"] = serde_json::json!("2024-03-01");
    body["ist_innovationsausschreibung"] = serde_json::json!(true);
    body["ist_buergerenergie"] = serde_json::json!(true);

    let (status, resp) = post_json(&app, "/api/v1/anlagen", body).await;
    assert!(status.is_success(), "{status} {resp}");

    // The awarded value is what settles the plant.
    let anlage = einsd::pg::fetch_anlage(&pool, TENANT, "P-AUCTION")
        .await
        .expect("fetch")
        .expect("plant exists");
    let input = einsd::pg::build_settle_input(
        TENANT,
        &anlage,
        &regelbesteuert(),
        2026,
        6,
        einsd::pg::SettleOverrides {
            einspeisemenge_kwh: Some(rust_decimal::Decimal::from(100_000)),
            // A post-2023 award settles on the Jahresmarktwert; the EPEX
            // monthly average is no stand-in for it.
            jahresmarktwert_ct_kwh: Some(rust_decimal::Decimal::from(4)),
            ..Default::default()
        },
    );
    let mut tx = pool.begin().await.expect("begin");
    let res = einsd::pg::run_settlement(&mut tx, input.expect("build settle input"))
        .await
        .expect("settle");
    tx.commit().await.expect("commit");
    assert_eq!(res.status, "calculated");
    assert!(
        res.settlement_eur
            .is_some_and(|e| e > rust_decimal::Decimal::ZERO),
        "the awarded AW of 7,35 ct against a 4,00 ct Marktwert owes a Marktprämie, got {:?}",
        res.settlement_eur
    );

    let row: (
        Option<rust_decimal::Decimal>,
        Option<time::Date>,
        bool,
        bool,
    ) = sqlx::query_as(
        "SELECT zuschlagswert_ct, zuschlag_datum,
                ist_innovationsausschreibung, ist_buergerenergie
         FROM eeg_anlagen WHERE tr_id = 'P-AUCTION'",
    )
    .fetch_one(&pool)
    .await
    .expect("read award metadata");

    assert_eq!(row.0, Some(rust_decimal::Decimal::new(735, 2)));
    assert_eq!(row.1, Some(time::macros::date!(2024 - 03 - 01)));
    assert!(row.2, "§39n Innovationsausschreibung must round-trip");
    assert!(row.3, "§22b Bürgerenergie must round-trip");
}

// ── Jahresabrechnung ─────────────────────────────────────────────────────────

/// An incomplete year is reported as provisional, naming the months missing.
///
/// Summing eleven months and presenting the result as the year is the failure
/// mode worth guarding: the total looks plausible and nothing marks it short.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn an_incomplete_year_is_provisional_and_names_the_gaps() {
    let (pool, _pg) = test_pool().await;
    seed_plant(&pool, "P1", TENANT, "", "").await;

    // Settle January, February and April — March and May..December are missing.
    // The § 52 Pflichtzahlung is stored cumulatively: each row carries the
    // running claim to date.
    for (month, pflicht) in [(1i16, "2.50"), (2, "5.00"), (4, "7.50")] {
        sqlx::query(
            "INSERT INTO settlement_receipts
               (id, tr_id, tenant, billing_year, billing_month, settlement_model,
                einspeisemenge_kwh, settlement_eur, pflichtzahlung_eur, status)
             VALUES ($1, 'P1', $2, 2026, $3, 'VERGUETUNG', 100, 8.11, $4::numeric, 'calculated')",
        )
        .bind(uuid::Uuid::new_v4())
        .bind(TENANT)
        .bind(month)
        .bind(pflicht)
        .execute(&pool)
        .await
        .expect("seed receipt");
    }

    let ja = einsd::pg::run_jahresabrechnung(&pool, TENANT, "P1", 2026)
        .await
        .expect("build Jahresabrechnung");

    assert_eq!(ja.months_settled, 3);
    assert_eq!(ja.status, "vorlaeufig");
    assert_eq!(ja.missing_months, vec![3, 5, 6, 7, 8, 9, 10, 11, 12]);
    assert_eq!(ja.einspeisemenge_kwh, rust_decimal::Decimal::from(300));
    assert_eq!(ja.settlement_eur, rust_decimal::Decimal::new(2433, 2));

    // §52 Pflichtzahlungen are a separate claim and are not netted into the
    // Vergütung total; the year's figure is the last cumulative reading.
    assert_eq!(ja.pflichtzahlung_eur, rust_decimal::Decimal::new(750, 2));
}

/// A full year is final and lists no gaps.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_complete_year_is_final() {
    let (pool, _pg) = test_pool().await;
    seed_plant(&pool, "P1", TENANT, "", "").await;

    for month in 1i16..=12 {
        sqlx::query(
            "INSERT INTO settlement_receipts
               (id, tr_id, tenant, billing_year, billing_month, settlement_model,
                einspeisemenge_kwh, settlement_eur, verlaengerungsanspruch_qh, status)
             VALUES ($1, 'P1', $2, 2026, $3, 'VERGUETUNG', 100, 8.11, 4, 'calculated')",
        )
        .bind(uuid::Uuid::new_v4())
        .bind(TENANT)
        .bind(month)
        .execute(&pool)
        .await
        .expect("seed receipt");
    }

    let ja = einsd::pg::run_jahresabrechnung(&pool, TENANT, "P1", 2026)
        .await
        .expect("build Jahresabrechnung");

    assert_eq!(ja.months_settled, 12);
    assert_eq!(ja.status, "endgueltig");
    assert!(ja.missing_months.is_empty());
    // §51a accrues across the year: 12 × 4 quarter-hours.
    assert_eq!(ja.verlaengerungsanspruch_qh, 48);
}

/// A correction supersedes its original rather than adding to the year.
///
/// The partial unique index means the corrected month keeps one non-correction
/// receipt; counting the correction as well would double the month.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_correction_does_not_double_count_its_month() {
    let (pool, _pg) = test_pool().await;
    seed_plant(&pool, "P1", TENANT, "", "").await;

    let original = uuid::Uuid::new_v4();
    for (id, is_corr, corr_of) in [
        (original, false, None),
        (uuid::Uuid::new_v4(), true, Some(original)),
    ] {
        sqlx::query(
            "INSERT INTO settlement_receipts
               (id, tr_id, tenant, billing_year, billing_month, settlement_model,
                einspeisemenge_kwh, settlement_eur, status, is_correction, correction_of)
             VALUES ($1, 'P1', $2, 2026, 3, 'VERGUETUNG', 100, 8.11,
                     'calculated', $3, $4)",
        )
        .bind(id)
        .bind(TENANT)
        .bind(is_corr)
        .bind(corr_of)
        .execute(&pool)
        .await
        .expect("seed receipts");
    }

    let ja = einsd::pg::run_jahresabrechnung(&pool, TENANT, "P1", 2026)
        .await
        .expect("build Jahresabrechnung");

    assert_eq!(ja.months_settled, 1, "March counts once, not twice");
    assert_eq!(ja.einspeisemenge_kwh, rust_decimal::Decimal::from(100));
    assert_eq!(ja.correction_count, 1, "but the correction is visible");
}

/// Re-running replaces the stored statement rather than accumulating rows.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn rerunning_replaces_the_stored_statement() {
    let (pool, _pg) = test_pool().await;
    seed_plant(&pool, "P1", TENANT, "", "").await;

    for _ in 0..2 {
        einsd::pg::run_jahresabrechnung(&pool, TENANT, "P1", 2026)
            .await
            .expect("build Jahresabrechnung");
    }

    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM jahresabrechnungen WHERE tr_id = 'P1'")
            .fetch_one(&pool)
            .await
            .expect("count");
    assert_eq!(count, 1);
}

/// §51: the epex_spot_prices store round-trips ¼h prices (incl. negatives) and
/// the range fetch returns them ordered — the input to the negativpreis overlay.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn spot_prices_upsert_and_range_fetch() {
    use rust_decimal::dec;
    use time::macros::datetime;
    let (pool, _pg) = test_pool().await;
    let base = datetime!(2026-06-01 00:00 UTC);
    let prices: Vec<einsd::pg::SpotPrice> = (0..8)
        .map(|n| einsd::pg::SpotPrice {
            delivery_start: base + time::Duration::minutes(15 * n),
            resolution_min: 15,
            // QH 2..5 are negative.
            price_ct_kwh: if (2..6).contains(&n) {
                dec!(-1.5)
            } else {
                dec!(4.0)
            },
        })
        .collect();

    let upserted = einsd::pg::upsert_spot_prices(&pool, &prices, "test")
        .await
        .expect("bulk upsert");
    assert_eq!(upserted, 8);

    // Idempotent: re-upsert updates, does not duplicate (PK on delivery_start).
    einsd::pg::upsert_spot_prices(&pool, &prices, "test")
        .await
        .expect("re-upsert");
    let total: i64 = sqlx::query_scalar("SELECT count(*) FROM epex_spot_prices")
        .fetch_one(&pool)
        .await
        .expect("count");
    assert_eq!(total, 8);

    let fetched = einsd::pg::fetch_spot_prices(&pool, base, base + time::Duration::hours(2))
        .await
        .expect("range fetch");
    assert_eq!(fetched.len(), 8);
    let negatives = fetched.iter().filter(|(_, p)| p.is_sign_negative()).count();
    assert_eq!(negatives, 4);
    // Ordered ascending.
    assert!(fetched.windows(2).all(|w| w[0].0 <= w[1].0));
}

/// §51 matches feed-in quarter-hours against a spot row by start instant, and
/// the store permits hourly rows. Returning them unexpanded matched only the
/// `:00` quarter, so three quarters of every negative hour were paid in full.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn an_hourly_spot_row_covers_all_four_of_its_quarter_hours() {
    use rust_decimal::dec;
    use time::macros::datetime;
    let (pool, _pg) = test_pool().await;
    let base = datetime!(2026-06-01 00:00 UTC);
    let prices: Vec<einsd::pg::SpotPrice> = (0..2)
        .map(|n| einsd::pg::SpotPrice {
            delivery_start: base + time::Duration::hours(n),
            resolution_min: 60,
            price_ct_kwh: if n == 0 { dec!(-1.5) } else { dec!(4.0) },
        })
        .collect();
    einsd::pg::upsert_spot_prices(&pool, &prices, "test")
        .await
        .expect("bulk upsert");

    let fetched = einsd::pg::fetch_spot_prices(&pool, base, base + time::Duration::hours(2))
        .await
        .expect("range fetch");
    assert_eq!(fetched.len(), 8, "two hours are eight quarter-hours");
    let negatives: Vec<_> = fetched
        .iter()
        .filter(|(_, p)| p.is_sign_negative())
        .map(|(t, _)| *t)
        .collect();
    assert_eq!(
        negatives,
        (0..4)
            .map(|n| base + time::Duration::minutes(15 * n))
            .collect::<Vec<_>>(),
        "the whole negative hour is negative, not just its first quarter"
    );
    // The window is half-open: an hourly row starting at the boundary must not
    // spill past it.
    let clipped = einsd::pg::fetch_spot_prices(&pool, base, base + time::Duration::hours(1))
        .await
        .expect("clipped fetch");
    assert_eq!(clipped.len(), 4);
    let from = base + time::Duration::minutes(45);
    let slice = einsd::pg::fetch_spot_prices(&pool, from, from + time::Duration::minutes(30))
        .await
        .expect("window straddling two hourly products");
    assert_eq!(
        slice,
        [(from, dec!(-1.5)), (base + time::Duration::HOUR, dec!(4.0))]
    );
}

/// `POST /settle` is idempotent — the receipt is an upsert — but the plant-level
/// counters are running totals over the whole Förderdauer. Accruing on every
/// settle burnt the §44b quota, over-extended the §51a Förderende and expired
/// the KWKG limit from an operator merely re-running a month.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn re_settling_a_month_does_not_accrue_the_counters_twice() {
    use rust_decimal::dec;
    let (pool, _pg) = test_pool().await;
    seed_plant(&pool, "TR-RESETTLE", TENANT, "", "").await;

    let settle = |qh: u64| {
        let pool = pool.clone();
        async move {
            let anlage = einsd::pg::fetch_anlage(&pool, TENANT, "TR-RESETTLE")
                .await
                .expect("fetch")
                .expect("plant exists");
            let input = einsd::pg::build_settle_input(
                TENANT,
                &anlage,
                &regelbesteuert(),
                2026,
                6,
                einsd::pg::SettleOverrides {
                    einspeisemenge_kwh: Some(dec!(1000)),
                    negative_price_quarter_hours: Some(qh),
                    kwh_during_negative_epex: Some(dec!(10)),
                    ..Default::default()
                },
            );
            let mut tx = pool.begin().await.expect("begin");
            let res = einsd::pg::run_settlement(&mut tx, input.expect("build settle input"))
                .await
                .expect("settle");
            tx.commit().await.expect("commit");
            res
        }
    };

    let first = settle(96).await;
    let qh_after_first: i64 =
        sqlx::query_scalar("SELECT negative_price_qh_gesamt FROM eeg_anlagen WHERE tr_id = $1")
            .bind("TR-RESETTLE")
            .fetch_one(&pool)
            .await
            .expect("read counter");
    assert_eq!(qh_after_first, 96);

    // Same month, same numbers: nothing more is owed to the counter.
    let second = settle(96).await;
    let qh_after_second: i64 =
        sqlx::query_scalar("SELECT negative_price_qh_gesamt FROM eeg_anlagen WHERE tr_id = $1")
            .bind("TR-RESETTLE")
            .fetch_one(&pool)
            .await
            .expect("read counter");
    assert_eq!(qh_after_second, 96, "re-settling must not double-accrue");
    assert_eq!(
        first.id, second.id,
        "the upsert keeps the receipt's id, and the caller must be told the real one"
    );

    // A correction that raises the claim moves the counter by the difference only.
    settle(120).await;
    let qh_after_correction: i64 =
        sqlx::query_scalar("SELECT negative_price_qh_gesamt FROM eeg_anlagen WHERE tr_id = $1")
            .bind("TR-RESETTLE")
            .fetch_one(&pool)
            .await
            .expect("read counter");
    assert_eq!(qh_after_correction, 120);

    // And one that lowers it gives the difference back.
    settle(96).await;
    let qh_after_lowering: i64 =
        sqlx::query_scalar("SELECT negative_price_qh_gesamt FROM eeg_anlagen WHERE tr_id = $1")
            .bind("TR-RESETTLE")
            .fetch_one(&pool)
            .await
            .expect("read counter");
    assert_eq!(qh_after_lowering, 96);
}

/// A plant settled before the ÜNB Marktwert existed gets a `price_missing`
/// receipt. Counting that as settled left it out of every later batch, so it
/// was simply never paid.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_price_missing_receipt_leaves_the_plant_unsettled() {
    let (pool, _pg) = test_pool().await;
    seed_plant(&pool, "TR-RETRY", TENANT, "", "").await;
    seed_plant(&pool, "TR-DONE", TENANT, "", "").await;

    for (tr_id, status) in [("TR-RETRY", "price_missing"), ("TR-DONE", "calculated")] {
        sqlx::query(
            "INSERT INTO settlement_receipts
                 (tr_id, tenant, billing_year, billing_month, settlement_model, status)
             VALUES ($1, $2, 2026, 6, 'VERGUETUNG', $3)",
        )
        .bind(tr_id)
        .bind(TENANT)
        .bind(status)
        .execute(&pool)
        .await
        .expect("seed receipt");
    }

    let unsettled = einsd::pg::list_unsettled(&pool, TENANT, 2026, 6)
        .await
        .expect("list_unsettled");
    let ids: Vec<&str> = unsettled.iter().map(|a| a.tr_id.as_str()).collect();
    assert_eq!(ids, vec!["TR-RETRY"]);
}

/// §36h Abs. 2: recording a Standortgüte re-evaluation persists it and flags
/// reconciliation when the Gütefaktor moves more than 2 percentage points.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn wind_reevaluation_records_and_flags_reconciliation() {
    use rust_decimal::dec;
    let (pool, _pg) = test_pool().await;
    seed_plant(
        &pool,
        "W1",
        TENANT,
        ", wind_guetegrad, wind_korrekturfaktor",
        ", 0.90, 1.06",
    )
    .await;

    // Year-6 re-evaluation: 0.90 → 0.95 is a 5 pp move (> 2 pp) → reconcile.
    let (recon1, prev1) =
        einsd::pg::record_wind_reevaluation(&pool, TENANT, "W1", 6, dec!(0.95), None)
            .await
            .expect("record")
            .expect("plant exists");
    assert!(recon1);
    assert_eq!(prev1, Some(dec!(0.90)));

    // Year-11 re-evaluation vs the year-6 value: 0.95 → 0.96 is 1 pp → no reconcile.
    let (recon2, prev2) =
        einsd::pg::record_wind_reevaluation(&pool, TENANT, "W1", 11, dec!(0.96), None)
            .await
            .expect("record")
            .expect("plant exists");
    assert!(!recon2);
    assert_eq!(prev2, Some(dec!(0.95)));

    // Both re-evaluations persisted (one per effective year).
    let json: serde_json::Value = sqlx::query_scalar(
        "SELECT wind_guetefaktor_reevaluations FROM eeg_anlagen WHERE tr_id='W1'",
    )
    .fetch_one(&pool)
    .await
    .expect("fetch reevals");
    assert_eq!(json.as_array().map(Vec::len), Some(2));
}
/// §§53b–53c EEG 2023 — the recorded facts cut the anzulegender Wert, and the
/// schema refuses amounts the statutes do not provide for.
///
/// The pure engine already proves the arithmetic. What only a real database can
/// prove is the seam: that the settlement path finds these rows at all, that the
/// deduction amounts come from the statute rather than from a column, and that
/// the CHECKs stop a data-entry error from inventing a reduction.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn statutory_aw_cuts_are_driven_by_recorded_facts_not_stored_rates() {
    let (pool, _pg) = test_pool().await;
    let app = test_router(pool.clone());

    // Baseline: 500 kWh × 8.11 ct = 40.55 EUR.
    let (status, body) = post_json(&app, "/api/v1/anlagen", anlage_json("P-AW")).await;
    assert!(status.is_success(), "register: {status} {body}");
    let (status, body) = post_json(
        &app,
        "/api/v1/anlagen/P-AW/settle/2026/7",
        serde_json::json!({ "einspeisemenge_kwh": "500" }),
    )
    .await;
    assert!(status.is_success(), "baseline settle: {status} {body}");
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    let baseline: rust_decimal::Decimal =
        serde_json::from_value(v["settlement_eur"].clone()).expect("settlement present");
    assert_eq!(baseline, rust_decimal::Decimal::new(4055, 2));

    // §53b: a Regionalnachweis is on file for the period → AW 8.11 → 8.01.
    sqlx::query(
        "INSERT INTO eeg_regionalnachweise (tr_id, tenant, nachweis_ref, effective_from)
         VALUES ('P-AW', $1, 'HKNR-RN-2026-0001', '2026-01-01')",
    )
    .bind(TENANT)
    .execute(&pool)
    .await
    .expect("record the Regionalnachweis");

    // §53c: a granted Stromsteuerbefreiung of 2.05 ct/kWh → AW 8.01 → 5.96.
    sqlx::query(
        "INSERT INTO eeg_stromsteuerbefreiungen
             (tr_id, tenant, befreiung_ct_kwh, rechtsgrundlage, effective_from)
         VALUES ('P-AW', $1, 2.05, '§9 Abs. 1 Nr. 1 StromStG', '2026-01-01')",
    )
    .bind(TENANT)
    .execute(&pool)
    .await
    .expect("record the Stromsteuerbefreiung");

    let (status, body) = post_json(
        &app,
        "/api/v1/anlagen/P-AW/settle/2026/8",
        serde_json::json!({ "einspeisemenge_kwh": "500" }),
    )
    .await;
    assert!(status.is_success(), "reduced settle: {status} {body}");
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    let reduced: rust_decimal::Decimal =
        serde_json::from_value(v["settlement_eur"].clone()).expect("settlement present");
    // 500 kWh × 5.96 ct = 29.80 EUR
    assert_eq!(
        reduced,
        rust_decimal::Decimal::new(2980, 2),
        "§53b (0,1 ct) and §53c (2,05 ct) must both cut the AW"
    );

    // The §53c cap is the full §3 StromStG rate — an exemption cannot exceed the
    // tax it exempts from.
    let over_cap = sqlx::query(
        "INSERT INTO eeg_stromsteuerbefreiungen
             (tr_id, tenant, befreiung_ct_kwh, rechtsgrundlage, effective_from)
         VALUES ('P-AW', $1, 3.00, 'bogus', '2026-01-01')",
    )
    .bind(TENANT)
    .execute(&pool)
    .await;
    assert!(
        over_cap.is_err_and(|e| e.to_string().contains("sst_max_vollsatz")),
        "a Stromsteuerbefreiung above 2,05 ct/kWh must be rejected by the CHECK"
    );

    // A §54 row that records no defect deducts nothing and is a data-entry error.
    let no_defect = sqlx::query(
        "INSERT INTO eeg_sect54_solar_defekte (tr_id, tenant, effective_from)
         VALUES ('P-AW', $1, '2026-01-01')",
    )
    .bind(TENANT)
    .execute(&pool)
    .await;
    assert!(
        no_defect.is_err(),
        "a §54 row with no defect set must be rejected by the CHECK"
    );

    // A reversed validity period is not a period.
    let reversed = sqlx::query(
        "INSERT INTO eeg_regionalnachweise
             (tr_id, tenant, nachweis_ref, effective_from, effective_until)
         VALUES ('P-AW', $1, 'HKNR-RN-BAD', '2026-06-01', '2026-01-01')",
    )
    .bind(TENANT)
    .execute(&pool)
    .await;
    assert!(
        reversed.is_err(),
        "effective_until < effective_from must be rejected"
    );
}

/// §24 Abs. 1 EEG 2023 — a merge the statute does not support is refused.
///
/// Zusammenlegung changes the plant size that §21 Abs. 1 / §22 read, so a merge
/// of two plants §24 keeps apart moves the survivor into a tariff band and past
/// a tender threshold it never qualified for — for the rest of its Förderdauer,
/// and indistinguishably from a legitimate merge once written.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_merger_outside_sect24_is_refused() {
    let (pool, _pg) = test_pool().await;
    let app = test_router(pool.clone());

    // Two rooftop PV plants, same site, three months apart → §24 fuses them.
    for (tr, ibn) in [("P-24-A", "2024-01-15"), ("P-24-B", "2024-03-15")] {
        let mut a = anlage_json(tr);
        a["inbetriebnahme"] = serde_json::json!(ibn);
        let (status, body) = post_json(&app, "/api/v1/anlagen", a).await;
        assert!(status.is_success(), "register {tr}: {status} {body}");
    }
    sqlx::query("UPDATE eeg_anlagen SET standort_id = 'FLST-1' WHERE tenant = $1")
        .bind(TENANT)
        .execute(&pool)
        .await
        .expect("set the shared site");

    // A third plant on a different site, well outside the twelve-month window.
    let mut c = anlage_json("P-24-C");
    c["inbetriebnahme"] = serde_json::json!("2020-05-01");
    let (status, body) = post_json(&app, "/api/v1/anlagen", c).await;
    assert!(status.is_success(), "register C: {status} {body}");
    sqlx::query("UPDATE eeg_anlagen SET standort_id = 'FLST-9' WHERE tr_id = 'P-24-C'")
        .execute(&pool)
        .await
        .expect("set the other site");

    // Different site, no proximity asserted → Satz 1 Nr. 1 refuses.
    let (status, body) = post_json(
        &app,
        "/api/v1/anlagen/P-24-C/zusammenlegen",
        serde_json::json!({ "parent_tr_id": "P-24-A" }),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "a merge across sites must be refused: {body}"
    );
    assert!(
        body.contains("Satz1Nr1StandortVerschieden"),
        "the refusal must name the rule that decided: {body}"
    );

    // Proximity asserted, but still six years apart → Satz 1 Nr. 4 refuses.
    let (status, body) = post_json(
        &app,
        "/api/v1/anlagen/P-24-C/zusammenlegen",
        serde_json::json!({
            "parent_tr_id": "P-24-A",
            "unmittelbare_raeumliche_naehe": true
        }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert!(
        body.contains("Satz1Nr4AusserhalbZwoelfMonatsfenster"),
        "the twelve-month window must be the stated reason: {body}"
    );

    // The child must still be settleable — a refused merge changes nothing.
    let status: String =
        sqlx::query_scalar("SELECT status FROM eeg_anlagen WHERE tr_id = 'P-24-C'")
            .fetch_one(&pool)
            .await
            .expect("read status");
    assert_eq!(
        status, "aktiv",
        "a refused merge must not deregister the child"
    );

    // Same site, three months apart → permitted.
    let (status, body) = post_json(
        &app,
        "/api/v1/anlagen/P-24-B/zusammenlegen",
        serde_json::json!({ "parent_tr_id": "P-24-A", "combined_leistung_kwp": "19.0" }),
    )
    .await;
    assert!(
        status.is_success(),
        "a §24 merger must be permitted: {status} {body}"
    );
    let merged: String =
        sqlx::query_scalar("SELECT status FROM eeg_anlagen WHERE tr_id = 'P-24-B'")
            .fetch_one(&pool)
            .await
            .expect("read status");
    assert_eq!(merged, "abgemeldet");
}

/// The §§53b–54 facts are recordable and inspectable through the API, and
/// §54 Abs. 3 Satz 2/3 lapses by closing the period rather than deleting it.
///
/// These rows silently shrink a Gutschrift, so the seam that matters is whether
/// a settlement run picks up exactly what the GET reports — and whether a late
/// Nachweis stops the deduction going forward without erasing that the plant was
/// ever short.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn aw_reduction_facts_are_recorded_inspected_and_lapse_correctly() {
    let (pool, _pg) = test_pool().await;
    let app = test_router(pool.clone());

    let (status, body) = post_json(&app, "/api/v1/anlagen", anlage_json("P-API")).await;
    assert!(status.is_success(), "register: {status} {body}");

    // Nothing on file → nothing cutting the AW.
    let (status, body) = get_json(&app, "/api/v1/anlagen/P-API/aw-reduktionen?on=2026-07-01").await;
    assert!(status.is_success(), "empty GET: {status} {body}");
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert!(
        v["reduktionen"].as_array().expect("array").is_empty(),
        "a plant with no facts on file has no AW cuts: {body}"
    );

    // §53b — record a Regionalnachweis. No amount is accepted; it is statutory.
    let (status, body) = post_json(
        &app,
        "/api/v1/anlagen/P-API/aw-reduktionen/regionalnachweis",
        serde_json::json!({ "nachweis_ref": "HKNR-RN-2026-0007", "effective_from": "2026-01-01" }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "record §53b: {body}");
    assert!(
        body.contains("0.1"),
        "the response must state the statutory rate: {body}"
    );

    // The open-ended record covers generation up to 31.12.2026 and no later day,
    // and one naming a later day is refused (§ 101 Abs. 1 Satz 1 EEG 2027).
    for (tag, gilt) in [("2026-12-31", true), ("2027-01-01", false)] {
        let pfad = format!("/api/v1/anlagen/P-API/aw-reduktionen?on={tag}");
        let (_, body) = get_json(&app, &pfad).await;
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        let reduktionen = v["reduktionen"].as_array().expect("array");
        assert_eq!(!reduktionen.is_empty(), gilt, "{tag}: {body}");
    }
    let (status, body) = post_json(
        &app,
        "/api/v1/anlagen/P-API/aw-reduktionen/regionalnachweis",
        serde_json::json!({
            "nachweis_ref": "HKNR-RN-2027",
            "effective_from": "2026-06-01",
            "effective_until": "2027-06-30"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");

    // §54 Abs. 3 — record the missing Agri-PV Nutzungsnachweis.
    let (status, body) = post_json(
        &app,
        "/api/v1/anlagen/P-API/aw-reduktionen/sect54-defekt",
        serde_json::json!({
            "agri_nutzungsnachweis_fehlt": true,
            "effective_from": "2026-01-01",
            "bnetza_ref": "BNetzA-54-2026-PV-004"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "record §54: {body}");
    let created: serde_json::Value = serde_json::from_str(&body).unwrap();
    let defekt_id = created["id"].as_str().expect("id").to_owned();

    // A §54 row recording no defect deducts nothing and is refused.
    let (status, _) = post_json(
        &app,
        "/api/v1/anlagen/P-API/aw-reduktionen/sect54-defekt",
        serde_json::json!({ "effective_from": "2026-01-01" }),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "a defect-free §54 row must be refused"
    );

    // A reversed period is refused with a reason, not a constraint name.
    let (status, body) = post_json(
        &app,
        "/api/v1/anlagen/P-API/aw-reduktionen/regionalnachweis",
        serde_json::json!({
            "nachweis_ref": "HKNR-RN-BAD",
            "effective_from": "2026-06-01",
            "effective_until": "2026-01-01"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        body.contains("before effective_from"),
        "explain why: {body}"
    );

    // Both cuts are now visible, with their statutory amounts.
    let (status, body) = get_json(&app, "/api/v1/anlagen/P-API/aw-reduktionen?on=2026-07-01").await;
    assert!(status.is_success(), "{body}");
    assert!(
        body.contains("§53b") && body.contains("§54 Abs. 3"),
        "both cuts listed: {body}"
    );

    // …and the settlement agrees: AW 8.11 − 0.1 (§53b) − 2.5 (§54 Abs. 3) = 5.51.
    let (status, body) = post_json(
        &app,
        "/api/v1/anlagen/P-API/settle/2026/7",
        serde_json::json!({ "einspeisemenge_kwh": "1000" }),
    )
    .await;
    assert!(status.is_success(), "settle: {status} {body}");
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    let eur: rust_decimal::Decimal =
        serde_json::from_value(v["settlement_eur"].clone()).expect("settlement");
    assert_eq!(
        eur,
        rust_decimal::Decimal::new(5510, 2),
        "the settlement must apply exactly the cuts the GET reported"
    );

    // §54 Abs. 3 Satz 2/3 — the Nachweis arrives; the deduction lapses.
    let (status, body) = post_json(
        &app,
        &format!(
            "/api/v1/anlagen/P-API/aw-reduktionen/sect54-defekt/{defekt_id}/nachweis-erbracht"
        ),
        serde_json::json!({ "effective_until": "2026-07-31" }),
    )
    .await;
    assert!(status.is_success(), "close the §54 period: {status} {body}");

    // August: only §53b remains.
    let (status, body) = get_json(&app, "/api/v1/anlagen/P-API/aw-reduktionen?on=2026-08-01").await;
    assert!(status.is_success(), "{body}");
    assert!(
        body.contains("§53b"),
        "§53b is open-ended and stays: {body}"
    );
    assert!(
        !body.contains("§54 Abs. 3"),
        "a supplied Nachweis must stop the §54 deduction going forward: {body}"
    );

    // July still carries it — the row was closed, not deleted, so the §147 AO
    // trail still shows the plant was short then.
    let (_, body) = get_json(&app, "/api/v1/anlagen/P-API/aw-reduktionen?on=2026-07-01").await;
    assert!(
        body.contains("§54 Abs. 3"),
        "closing a period must not erase the past: {body}"
    );
}

// ── §51 — the regime is the commissioning date ────────────────────────────────

/// Two plants, identical but for their commissioning date, settle differently.
///
/// The Solarspitzengesetz took effect on 25.02.2025, inside a calendar year and
/// inside the EEG 2023 range. A 200 kWp plant commissioned in 2024 is under the
/// exemption of the Fassung that governs it (§51 Abs. 2 EEG 2023 as enacted:
/// below 400 kW) and must be paid in full; the same plant commissioned in June
/// 2025 is above the 100-kW exemption and is reduced. Reading §51 off the law
/// *year* collapsed the two and under-paid the 2024 plant every month it fed in
/// at a negative price.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_sect51_regime_follows_the_commissioning_date() {
    use rust_decimal::dec;
    let (pool, _pg) = test_pool().await;

    let settle = |tr_id: &'static str, ibn: &'static str| {
        let pool = pool.clone();
        async move {
            sqlx::query(
                // 200 kWp is over the § 21 Abs. 1 Satz 1 Nr. 1 ceiling, so the
                // plant is necessarily in Direktvermarktung. The Marktwert is
                // overridden to zero below, which makes MP = AW and keeps the
                // arithmetic identical to a statutory rate.
                "INSERT INTO eeg_anlagen
                   (tr_id, tenant, malo_id, eeg_gesetz, inbetriebnahme, leistung_kwp,
                    erzeugungsart, verguetungssatz_ct, settlement_model, direktverm_aw_ct,
                    foerderendedatum, einspeiser_id)
                 VALUES ($1, $2, '51238696781', 2023, $3::date, 200,
                         'SOLAR_FREIFLAECHE', 8.11, 'DIREKTVERMARKTUNG', 8.11,
                         '2045-12-31', 'EB-1')",
            )
            .bind(tr_id)
            .bind(TENANT)
            .bind(ibn)
            .execute(&pool)
            .await
            .expect("seed");

            let anlage = einsd::pg::fetch_anlage(&pool, TENANT, tr_id)
                .await
                .expect("fetch")
                .expect("plant exists");
            let input = einsd::pg::build_settle_input(
                TENANT,
                &anlage,
                &regelbesteuert(),
                2026,
                6,
                einsd::pg::SettleOverrides {
                    einspeisemenge_kwh: Some(dec!(1000)),
                    kwh_during_negative_epex: Some(dec!(50)),
                    negative_price_quarter_hours: Some(96),
                    jahresmarktwert_ct_kwh: Some(dec!(0)),
                    ..Default::default()
                },
            );
            let mut tx = pool.begin().await.expect("begin");
            let res = einsd::pg::run_settlement(&mut tx, input.expect("build settle input"))
                .await
                .expect("settle");
            tx.commit().await.expect("commit");
            res
        }
    };

    let alt = settle("TR-51-2024", "2024-06-01").await;
    assert_eq!(
        alt.einspeisemenge_kwh,
        Some(dec!(1000)),
        "a 200 kWp plant commissioned in 2024 is inside the 400 kW exemption"
    );

    let neu = settle("TR-51-2025", "2025-06-01").await;
    assert_eq!(
        neu.einspeisemenge_kwh,
        Some(dec!(950)),
        "the same plant under the Solarspitzengesetz is reduced from 100 kW up"
    );

    // §51a follows §51: only the reduced plant accrues an extension claim.
    let qh: i64 = sqlx::query_scalar(
        "SELECT negative_price_qh_gesamt FROM eeg_anlagen WHERE tr_id = $1 AND tenant = $2",
    )
    .bind("TR-51-2025")
    .bind(TENANT)
    .fetch_one(&pool)
    .await
    .expect("read counter");
    assert_eq!(qh, 96);
}

/// A bid on the last staged day governs both a supplied reduction and the automatic overlay.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn tender_settlement_requires_the_round_and_uses_it_for_metered_and_supplied_quantities() {
    use rust_decimal::dec;
    use time::{Duration, format_description::well_known::Rfc3339};
    let (pool, _pg) = test_pool().await;
    let (from, to) = einsd::handlers::billing_month_range(2026, 6).unwrap();
    let mut at = from;
    let mut readings = Vec::new();
    let mut prices = Vec::new();
    while at < to {
        readings.push(serde_json::json!({"start": at.format(&Rfc3339).unwrap(), "end": (at + Duration::minutes(15)).format(&Rfc3339).unwrap(), "kwh": "1"}));
        prices.push(einsd::pg::SpotPrice {
            delivery_start: at,
            resolution_min: 15,
            price_ct_kwh: if at == from + Duration::HOUR {
                dec!(-1)
            } else {
                dec!(1)
            },
        });
        at += Duration::minutes(15);
    }
    let energy =
        serde_json::json!({"coverage_pct": 100, "billable_pct": 100, "intervals": readings});
    let (app, stub) = router_with_metering(&pool, energy).await;
    let mut plant = anlage_json("P-TENDER");
    for (field, value) in [
        ("inbetriebnahme", "2025-06-01"),
        ("settlement_model", "AUSSCHREIBUNG"),
        ("leistung_kwp", "350"),
        ("ausschreibungs_zuschlag_id", "SEE-2025-02"),
        ("zuschlagswert_ct", "8"),
        ("zuschlag_datum", "2025-03-01"),
    ] {
        plant[field] = value.into();
    }
    plant["sect9_fernsteuerbarkeit"] = true.into();
    let (status, body) = post_json(&app, "/api/v1/anlagen", plant).await;
    assert!(status.is_success(), "{body}");
    let route = "/api/v1/anlagen/P-TENDER/settle/2026/6";
    let supplied = serde_json::json!({"einspeisemenge_kwh":"2880","kwh_during_negative_epex":"50","negative_price_quarter_hours":8});
    let (status, body) = post_json(&app, route, supplied.clone()).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert!(body.contains("gebotstermin"), "{body}");
    let receipts: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM settlement_receipts WHERE tr_id = 'P-TENDER' AND tenant = $1",
    )
    .bind(TENANT)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(receipts, 0);
    sqlx::query("UPDATE eeg_anlagen SET gebotstermin = '2025-02-24' WHERE tenant = $1 AND tr_id = 'P-TENDER'").bind(TENANT).execute(&pool).await.unwrap();
    einsd::pg::upsert_marktwert(
        &pool,
        einsd::pg::MarktwertImport {
            year: 2026,
            serie: eeg_billing::Marktwertserie::Jahresmarktwert,
            month: None,
            erzeugungsart: "SOLAR",
            avg_ct_kwh: dec!(2),
            vorlaeufig: true,
            source: "test",
        },
    )
    .await
    .unwrap();
    let eligible = |body: &str| -> rust_decimal::Decimal {
        let result: serde_json::Value = serde_json::from_str(body).unwrap();
        assert_eq!(result["status"], "calculated", "{body}");
        serde_json::from_value(result["einspeisemenge_kwh"].clone()).unwrap()
    };
    let (status, body) = post_json(&app, route, supplied).await;
    assert!(status.is_success(), "{body}");
    assert_eq!(
        eligible(&body),
        dec!(2880),
        "the staged cohort exempts 350 kW"
    );
    sqlx::query(
        "UPDATE eeg_anlagen SET leistung_kwp = 550 WHERE tenant = $1 AND tr_id = 'P-TENDER'",
    )
    .bind(TENANT)
    .execute(&pool)
    .await
    .unwrap();
    einsd::pg::upsert_spot_prices(&pool, &prices, "test")
        .await
        .unwrap();
    let automatic = serde_json::json!({"einspeisemenge_kwh":"2880"});
    let (status, body) = post_json(&app, route, automatic.clone()).await;
    assert!(status.is_success(), "{body}");
    assert_eq!(
        eligible(&body),
        dec!(2880),
        "an isolated negative quarter does not qualify"
    );
    sqlx::query("UPDATE eeg_anlagen SET gebotstermin = '2025-02-25' WHERE tenant = $1 AND tr_id = 'P-TENDER'").bind(TENANT).execute(&pool).await.unwrap();
    let (status, body) = post_json(&app, route, automatic).await;
    assert!(status.is_success(), "{body}");
    assert_eq!(
        eligible(&body),
        dec!(2879),
        "the next tender cohort loses that quarter"
    );
    stub.abort();
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn biogas_tender_reconciles_slots_before_issuing_a_receipt() {
    use rust_decimal::{Decimal, dec};
    use time::{Duration, format_description::well_known::Rfc3339};
    let (pool, _pg) = test_pool().await;
    let (from, to) = einsd::handlers::billing_month_range(2026, 10).unwrap();
    let mut readings = Vec::new();
    let mut prices = Vec::new();
    let mut at = from;
    while at < to {
        let end = at + Duration::minutes(15);
        readings.push(serde_json::json!({"start":at.format(&Rfc3339).unwrap(), "end":end.format(&Rfc3339).unwrap(), "kwh":"1"}));
        if at == from || at >= from + Duration::HOUR {
            prices.push(einsd::pg::SpotPrice {
                delivery_start: at,
                resolution_min: if at == from { 60 } else { 15 },
                price_ct_kwh: if at == from { dec!(2) } else { dec!(2.001) },
            });
        }
        at = end;
    }
    let energy = serde_json::json!({"coverage_pct":100, "billable_pct":100,"intervals":readings});
    let (app, stub) = router_with_metering(&pool, energy).await;
    let mut plant = anlage_json("P-BIOGAS");
    for (field, value) in [
        ("erzeugungsart", "BIOGAS"),
        ("inbetriebnahme", "2025-06-01"),
        ("leistung_kwp", "85"),
        ("settlement_model", "AUSSCHREIBUNG"),
        ("ausschreibungs_zuschlag_id", "BIO-2025-04"),
        ("zuschlagswert_ct", "10"),
        ("gebotstermin", "2025-04-01"),
        ("zuschlag_datum", "2025-05-01"),
    ] {
        plant[field] = value.into();
    }
    plant["is_biogas_sect51b"] = true.into();
    plant["sect9_fernsteuerbarkeit"] = true.into();
    let (status, body) = post_json(&app, "/api/v1/anlagen", plant).await;
    assert!(status.is_success(), "{body}");
    let route = "/api/v1/anlagen/P-BIOGAS/settle/2026/10";
    let overrides = serde_json::json!({"einspeisemenge_kwh":"2980", "kwh_during_negative_epex":"0","negative_price_quarter_hours":0});
    einsd::pg::upsert_marktwert(
        &pool,
        einsd::pg::MarktwertImport {
            year: 2026,
            serie: eeg_billing::Marktwertserie::Jahresmarktwert,
            month: None,
            erzeugungsart: "BIOGAS",
            avg_ct_kwh: dec!(1),
            vorlaeufig: false,
            source: "test",
        },
    )
    .await
    .unwrap();
    let last = prices.pop().unwrap();
    einsd::pg::upsert_spot_prices(&pool, &prices, "test")
        .await
        .unwrap();
    let (status, body) = post_json(&app, route, overrides.clone()).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    einsd::pg::upsert_spot_prices(&pool, &[last], "test")
        .await
        .unwrap();
    let (status, body) = post_json(
        &app,
        route,
        serde_json::json!({"einspeisemenge_kwh":"2976"}),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM settlement_receipts WHERE tenant = $1 AND tr_id = 'P-BIOGAS'",
    )
    .bind(TENANT)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(count, 0);
    let (status, body) = post_json(&app, route, overrides).await;
    assert!(status.is_success(), "{body}");
    let (eur, lines): (Decimal, serde_json::Value) = sqlx::query_as("SELECT settlement_eur, positions_json FROM settlement_receipts WHERE tenant = $1 AND tr_id = 'P-BIOGAS'").bind(TENANT).fetch_one(&pool).await.unwrap();
    assert_eq!(eur, dec!(267.84), "2976 regular kWh at 9 ct/kWh");
    let low = lines
        .as_array()
        .unwrap()
        .iter()
        .find(|line| line["legal_basis"] == "§51b EEG 2023")
        .expect("zero-AW receipt line");
    assert_eq!(
        low["kwh"].as_str().unwrap().parse::<Decimal>().unwrap(),
        dec!(4)
    );
    stub.abort();
}

/// A correction that carries no §51 figures must not hand back the extension.
///
/// The accrual row holds the period's absolute contribution, so `None` has to mean
/// "unchanged". Recording it as "this period had no negative-price quarter-hours"
/// would reverse the §51a Förderende extension the original settlement earned.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_correction_without_sect51_figures_keeps_the_accrual() {
    use rust_decimal::dec;
    let (pool, _pg) = test_pool().await;
    sqlx::query(
        "INSERT INTO eeg_anlagen
           (tr_id, tenant, malo_id, eeg_gesetz, inbetriebnahme, leistung_kwp,
            erzeugungsart, verguetungssatz_ct, settlement_model, direktverm_aw_ct,
            foerderendedatum, einspeiser_id)
         VALUES ('TR-KORR', $1, '51238696781', 2023, '2025-06-01', 500,
                 'SOLAR_FREIFLAECHE', 8.11, 'DIREKTVERMARKTUNG', 8.11, '2045-12-31', 'EB-1')",
    )
    .bind(TENANT)
    .execute(&pool)
    .await
    .expect("seed");

    let run = |overrides: einsd::pg::SettleOverrides| {
        let pool = pool.clone();
        async move {
            let anlage = einsd::pg::fetch_anlage(&pool, TENANT, "TR-KORR")
                .await
                .expect("fetch")
                .expect("plant exists");
            let input = einsd::pg::build_settle_input(
                TENANT,
                &anlage,
                &regelbesteuert(),
                2026,
                6,
                overrides,
            );
            let mut tx = pool.begin().await.expect("begin");
            let res = einsd::pg::run_settlement(&mut tx, input.expect("build settle input"))
                .await
                .expect("settle");
            tx.commit().await.expect("commit");
            res
        }
    };

    run(einsd::pg::SettleOverrides {
        einspeisemenge_kwh: Some(dec!(1000)),
        kwh_during_negative_epex: Some(dec!(50)),
        negative_price_quarter_hours: Some(192),
        jahresmarktwert_ct_kwh: Some(dec!(0)),
        ..Default::default()
    })
    .await;

    let qh_after_initial: i64 = sqlx::query_scalar(
        "SELECT negative_price_qh_gesamt FROM eeg_anlagen WHERE tr_id = 'TR-KORR'",
    )
    .fetch_one(&pool)
    .await
    .expect("read counter");
    assert_eq!(qh_after_initial, 192);

    // A meter-reading correction: the kWh changed, §51 was not re-derived.
    let korr = run(einsd::pg::SettleOverrides {
        einspeisemenge_kwh: Some(dec!(900)),
        jahresmarktwert_ct_kwh: Some(dec!(0)),
        correction: Some(einsd::pg::Korrektur {
            original_id: None,
            reason: eeg_billing::scheme::CorrectionReason::MeterDataCorrected,
            detail: Some("Ersatzwert durch Messwert ersetzt".to_owned()),
        }),
        ..Default::default()
    })
    .await;
    assert_eq!(korr.status, "calculated");

    let qh_after_correction: i64 = sqlx::query_scalar(
        "SELECT negative_price_qh_gesamt FROM eeg_anlagen WHERE tr_id = 'TR-KORR'",
    )
    .fetch_one(&pool)
    .await
    .expect("read counter");
    assert_eq!(
        qh_after_correction, 192,
        "a correction silent about §51 must leave the §51a claim standing"
    );

    // The chain is visible: the history lists both rows and says which is which.
    let receipts = einsd::pg::list_settlement_receipts(&pool, TENANT, "TR-KORR", None, None, 10)
        .await
        .expect("list receipts");
    assert_eq!(receipts.len(), 2);
    assert!(
        receipts.iter().any(|r| r.is_correction),
        "the correction must be marked as one: {receipts:?}"
    );
    assert!(
        receipts.iter().any(|r| r
            .correction_reason
            .as_deref()
            .is_some_and(|s| s.contains("Ersatzwert"))),
        "the stated reason belongs in the § 147 AO audit trail: {receipts:?}"
    );
}

/// The §48 Abs. 2a Volleinspeisung rates must actually be in the table.
///
/// `verguetungsform` is part of the key on both sides: the § 48 Abs. 2a
/// Volleinspeisung value and the Überschuss value of the same band and window
/// are two different rates, and a lookup that omits the Vergütungsform would
/// pick between them by row order.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn volleinspeisung_rates_survive_the_seed_and_are_selectable() {
    use rust_decimal::dec;
    let (pool, _pg) = test_pool().await;

    let ueberschuss = einsd::pg::lookup_verguetungssatz(
        &pool,
        "SOLAR_AUFDACH",
        "UEBERSCHUSS",
        dec!(9.5),
        "2024-06-01",
    )
    .await
    .expect("lookup");
    // § 48 Abs. 2 Nr. 1 base 8,60 ct, one § 49 step, less the § 53 Abs. 1 Nr. 2
    // deduction: 8,51 − 0,4.
    assert_eq!(ueberschuss, Some(dec!(8.1100)), "§48 Abs. 2 Nr. 1 EEG 2023");

    let voll = einsd::pg::lookup_verguetungssatz(
        &pool,
        "SOLAR_AUFDACH",
        "VOLLEINSPEISUNG",
        dec!(9.5),
        "2024-06-01",
    )
    .await
    .expect("lookup");
    // (8,60 + 4,80) × 0,99 = 13,266 → 13,27, less 0,4.
    assert_eq!(
        voll,
        Some(dec!(12.8700)),
        "§48 Abs. 2 Nr. 1 + Abs. 2a Nr. 1 EEG 2023"
    );
}

/// A KWKG plant must not be given an EEG twenty-year Förderende.
///
/// § 8 KWKG measures the Förderdauer of every KWK plant in Vollbenutzungsstunden
/// (Abs. 1–3) and caps „pro Kalenderjahr […] für **bis zu**" a falling number of
/// them (Abs. 4). Both are counters against generation and Abs. 4 is a ceiling
/// rather than a draw rate, so no date follows from either: the register stores
/// none and `kwk_foerderdauer_h` ends the Zuschlag. Writing a date derived from
/// the Abs. 4 caps would terminate a plant that runs fewer hours a year than the
/// cap allows — five years early for a 30 000-h plant at 2 000 h/a.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn an_hour_capped_kwkg_plant_has_no_calendar_foerderende() {
    let (pool, _pg) = test_pool().await;
    let app = test_router(pool.clone());
    // Every plant names its Anlagenbetreiber (§ 7 Abs. 1 EEG 2023: the claim is
    // the operator's, not the installation's), so the register refuses one
    // without an `einspeiser_id`.
    seed_operator(&pool, "EB-1", "REGELBESTEUERUNG").await;

    let (status, body) = post_json(
        &app,
        "/api/v1/anlagen",
        serde_json::json!({
            "tr_id": "TR-KWK-H",
            "malo_id": "51238696781",
            "einspeiser_id": "EB-1",
            "eeg_gesetz": 0,
            "inbetriebnahme": "2024-06-01",
            "leistung_kwp": "5000",
            "erzeugungsart": "KWKG",
            "verguetungssatz_ct": "3.00",
            "verguetungsform": "KWK_ZUSCHLAG",
            "settlement_model": "KWKG_ZUSCHLAG",
            "kwk_foerderdauer_h": 30000,
        }),
    )
    .await;
    assert!(status.is_success(), "register: {status} {body}");

    let anlage = einsd::pg::fetch_anlage(&pool, TENANT, "TR-KWK-H")
        .await
        .expect("fetch")
        .expect("plant exists");
    assert_eq!(
        anlage.foerderendedatum, None,
        "§ 8 KWKG gives a KWK plant no calendar Förderende"
    );
    assert_eq!(
        anlage.kwk_foerderdauer_h,
        Some(30_000),
        "the Vollbenutzungsstunden are what end it"
    );
}

/// The 180-day Förderende alert fires once per plant, not once per sweep.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_foerderende_alert_is_emitted_once_per_plant() {
    let (pool, _pg) = test_pool().await;
    sqlx::query(
        "INSERT INTO eeg_anlagen
           (tr_id, tenant, malo_id, eeg_gesetz, inbetriebnahme, leistung_kwp,
            erzeugungsart, verguetungssatz_ct, settlement_model, foerderendedatum, einspeiser_id)
         VALUES ('TR-ALERT', $1, '51238696781', 2023, '2005-06-01', 9.5,
                 'SOLAR_AUFDACH', 8.11, 'VERGUETUNG', heute() + 30, 'EB-1')",
    )
    .bind(TENANT)
    .execute(&pool)
    .await
    .expect("seed");

    let first = einsd::pg::list_expiring_unalerted(&pool, TENANT, 180)
        .await
        .expect("list");
    assert_eq!(first.len(), 1, "the plant is inside the window");

    einsd::pg::mark_foerderung_alert_sent(&pool, TENANT, "TR-ALERT")
        .await
        .expect("mark");

    let second = einsd::pg::list_expiring_unalerted(&pool, TENANT, 180)
        .await
        .expect("list");
    assert!(
        second.is_empty(),
        "the next sweep must not re-emit the same alert"
    );

    // The dashboard view is deliberately unfiltered — it shows the whole window.
    let all = einsd::reads::list_expiring(&pool, TENANT, &Default::default())
        .await
        .expect("list");
    assert_eq!(all.gesamt, 1);
}

/// The three lists of plants that need a person are paged and count every
/// match: a park of thousands is one page on the wire, the number beside it is
/// the park's, and paging reaches each plant once.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_list_of_plants_is_a_page_and_counts_every_match() {
    use einsd::reads::{HorizonQuery, PageQuery};
    let (pool, _pg) = test_pool().await;
    // Equal dates and equal sizes: the tr_id breaks the tie, so no plant is
    // skipped or listed twice at a page boundary.
    sqlx::query(
        "INSERT INTO eeg_anlagen
           (tr_id, tenant, malo_id, eeg_gesetz, inbetriebnahme, leistung_kwp,
            erzeugungsart, verguetungssatz_ct, settlement_model, foerderendedatum, einspeiser_id,
            mastr_registriert)
         SELECT 'TR-' || lpad(n::text, 3, '0'), $1, '51238696781',
                CASE WHEN n % 2 = 0 THEN 2023 ELSE 2017 END, '2005-06-01', 10,
                'SOLAR_AUFDACH', 8.11, 'VERGUETUNG', heute() + 30, 'EB-1', false
           FROM generate_series(1, 120) n",
    )
    .bind(TENANT)
    .execute(&pool)
    .await
    .expect("seed");

    let mut lists: [Vec<String>; 3] = Default::default();
    let mut nach: [Option<String>; 3] = Default::default();
    for _ in 0..3 {
        let expiring = einsd::reads::list_expiring(
            &pool,
            TENANT,
            &HorizonQuery {
                nach: nach[0].take(),
                ..Default::default()
            },
        )
        .await
        .expect("expiring");
        let page = |nach: Option<String>| PageQuery { limit: None, nach };
        let unsettled =
            einsd::reads::list_unsettled_plants(&pool, TENANT, 2026, 10, &page(nach[1].take()))
                .await
                .expect("unsettled");
        let mastr = einsd::reads::list_plants_without_mastr(&pool, TENANT, &page(nach[2].take()))
            .await
            .expect("without MaStR");
        assert_eq!(
            [expiring.gesamt, unsettled.gesamt, mastr.gesamt],
            [120, 120, 120]
        );
        assert_eq!(
            mastr.total_monthly_penalty_eur,
            rust_decimal::dec!(6000),
            "60 plants of 10 kW under the EEG 2023 at 10 EUR/kW, not one page's"
        );
        assert!(expiring.plants.len() <= 50);
        nach = [expiring.weiter, unsettled.weiter, mastr.weiter];
        lists[0].extend(expiring.plants.into_iter().map(|p| p.tr_id));
        lists[1].extend(unsettled.plants.into_iter().map(|p| p.tr_id));
        lists[2].extend(mastr.plants.into_iter().map(|p| p.tr_id));
    }
    assert_eq!(nach, [None, None, None]);
    for list in &mut lists {
        assert_eq!(list.len(), 120);
        list.sort();
        list.dedup();
        assert_eq!(list.len(), 120, "each plant is listed once");
    }

    let refused = einsd::reads::list_expiring(
        &pool,
        TENANT,
        &HorizonQuery {
            nach: Some("TR-UNKNOWN".into()),
            ..Default::default()
        },
    )
    .await;
    assert!(refused.is_err(), "an unknown cursor is no empty last page");
}

/// § 102 EEG 2027 — while the declaration runs, a Bestandsanlage forgoes the
/// feed-in during negative prices and is paid 0,6 ct/kWh more for the rest.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_running_sect102_declaration_reprices_the_month() {
    use rust_decimal::dec;
    let (pool, _pg) = test_pool().await;
    // A 2019 plant: EEG 2017 regime, 6-hour rule, 500 kW exemption. At 300 kWp it
    // would never be reduced — until it opts in.
    sqlx::query(
        "INSERT INTO eeg_anlagen
           (tr_id, tenant, malo_id, eeg_gesetz, inbetriebnahme, leistung_kwp,
            erzeugungsart, verguetungssatz_ct, settlement_model, direktverm_aw_ct,
            foerderendedatum, imesys_rollout_datum, sect51_optin_erklaert_am, einspeiser_id)
         VALUES ('TR-OPTIN', $1, '51238696781', 2017, '2019-06-01', 300,
                 'SOLAR_FREIFLAECHE', 8.00, 'DIREKTVERMARKTUNG', 8.00, '2039-12-31',
                 '2026-09-01', '2026-03-01', 'EB-1')",
    )
    .bind(TENANT)
    .execute(&pool)
    .await
    .expect("seed");

    let settle = |year: i16, month: i16, sect102_optin: bool| {
        let pool = pool.clone();
        async move {
            let anlage = einsd::pg::fetch_anlage(&pool, TENANT, "TR-OPTIN")
                .await
                .expect("fetch")
                .expect("plant exists");
            let input = einsd::pg::build_settle_input(
                TENANT,
                &anlage,
                &regelbesteuert(),
                year,
                month,
                einsd::pg::SettleOverrides {
                    einspeisemenge_kwh: Some(dec!(1000)),
                    kwh_during_negative_epex: Some(dec!(100)),
                    negative_price_quarter_hours: Some(96),
                    sect102_optin,
                    jahresmarktwert_ct_kwh: Some(dec!(0)),
                    ..Default::default()
                },
            );
            let mut tx = pool.begin().await.expect("begin");
            let res = einsd::pg::run_settlement(&mut tx, input.expect("build settle input"))
                .await
                .expect("settle");
            tx.commit().await.expect("commit");
            res
        }
    };

    let ohne = settle(2027, 1, false).await;
    assert_eq!(
        ohne.settlement_eur,
        Some(dec!(80.00)),
        "the EEG 2017 regime: 300 kWp is under the 500 kW exemption"
    );
    // 900 kWh outside negative prices × (8,00 + 0,60) ct.
    let mit = settle(2027, 2, true).await;
    assert_eq!(mit.settlement_eur, Some(dec!(77.40)));
}

// ── §9 / §52 — compliance the registry can actually see ──────────────────────

/// §9 Abs. 2 Nr. 2 EEG — a 50 kW plant on the 60 % Leistungsbegrenzung is
/// compliant, and must not be charged a §52 Abs. 1 Nr. 1 Pflichtzahlung.
///
/// §9 is staged: from 100 kW only Fernsteuerbarkeit satisfies it, the 25–100 kW
/// band may take the 60 % cap instead, and below 25 kW the cap alone is enough.
/// The old check was a flat "≥ 25 kW without a Fernsteuerbarkeit date", which
/// billed 10 €/kW/month — 500 € here — to a plant that had done exactly what the
/// statute offers it.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_sixty_percent_cap_is_not_a_sect52_violation() {
    use rust_decimal::dec;
    let (pool, _pg) = test_pool().await;

    // Each plant is commissioned after 24.02.2025: § 100 Abs. 3b EEG 2023 spares
    // one commissioned from 01.01.2023 up to that day the cap question at all.
    // `model` decides whether § 9 Abs. 2 Satz 1 Nr. 2 lit. b and Nr. 3 apply at
    // all: they bind „Anlagen, die der Einspeisevergütung oder dem
    // Mieterstromzuschlag … zugeordnet sind". Nr. 1 and Nr. 2 lit. a do not care.
    let settle =
        |tr_id: &'static str, kwp: &'static str, model: &'static str, fern: bool, cap: bool| {
            let pool = pool.clone();
            async move {
                sqlx::query(
                    "INSERT INTO eeg_anlagen
                   (tr_id, tenant, malo_id, eeg_gesetz, inbetriebnahme, leistung_kwp,
                    erzeugungsart, verguetungssatz_ct, settlement_model, direktverm_aw_ct,
                    foerderendedatum, sect9_fernsteuerbarkeit, sect9_begrenzung_60,
                    einspeiser_id)
                 VALUES ($1, $2, '51238696781', 2023, '2025-06-01', $3::numeric,
                         'SOLAR_FREIFLAECHE', 8.11, $4, 8.11,
                         '2044-12-31', $5, $6, 'EB-1')",
                )
                .bind(tr_id)
                .bind(TENANT)
                .bind(kwp)
                .bind(model)
                .bind(fern)
                .bind(cap)
                .execute(&pool)
                .await
                .expect("seed");

                let anlage = einsd::pg::fetch_anlage(&pool, TENANT, tr_id)
                    .await
                    .expect("fetch")
                    .expect("plant exists");
                let input = einsd::pg::build_settle_input(
                    TENANT,
                    &anlage,
                    &regelbesteuert(),
                    2026,
                    6,
                    einsd::pg::SettleOverrides {
                        einspeisemenge_kwh: Some(dec!(1000)),
                        jahresmarktwert_ct_kwh: Some(dec!(0)),
                        ..Default::default()
                    },
                );
                let mut tx = pool.begin().await.expect("begin");
                let res = einsd::pg::run_settlement(&mut tx, input.expect("build settle input"))
                    .await
                    .expect("settle");
                tx.commit().await.expect("commit");
                res
            }
        };

    let pflichtzahlung = |tr_id: &'static str| {
        let pool = pool.clone();
        async move {
            sqlx::query_scalar::<_, Option<rust_decimal::Decimal>>(
                "SELECT pflichtzahlung_eur FROM settlement_receipts WHERE tr_id = $1",
            )
            .bind(tr_id)
            .fetch_one(&pool)
            .await
            .expect("read receipt")
        }
    };

    // 50 kW in der Direktvermarktung with the ferngesteuerte Reduzierung — lit. b
    // does not reach it, so lit. a alone is the whole obligation.
    settle("TR-S9-DV-FERN", "50", "DIREKTVERMARKTUNG", true, false).await;
    assert!(
        pflichtzahlung("TR-S9-DV-FERN")
            .await
            .is_none_or(|p| p.is_zero()),
        "a directly-marketed 50 kW plant owes only § 9 Abs. 2 Satz 1 Nr. 2 lit. a"
    );

    // The same plant with the 60 % cap instead — lit. a is still open.
    settle("TR-S9-DV-CAP", "50", "DIREKTVERMARKTUNG", false, true).await;
    assert!(
        pflichtzahlung("TR-S9-DV-CAP")
            .await
            .is_some_and(|p| p > dec!(0)),
        "the 60 % cap does not discharge lit. a"
    );

    // 50 kW in der Einspeisevergütung with the Fernsteuerbarkeit alone — lit. b
    // is owed as well, „a) … und b) …".
    settle("TR-S9-EV-FERN", "50", "VERGUETUNG", true, false).await;
    assert!(
        pflichtzahlung("TR-S9-EV-FERN")
            .await
            .is_some_and(|p| p > dec!(0)),
        "Nr. 2 joins lit. a and lit. b with „und\", so the cap is owed too"
    );

    // Both routes — compliant.
    settle("TR-S9-EV-BOTH", "50", "VERGUETUNG", true, true).await;
    assert!(
        pflichtzahlung("TR-S9-EV-BOTH")
            .await
            .is_none_or(|p| p.is_zero()),
        "carrying both routes discharges Nr. 2"
    );

    // 10 kW in der Direktvermarktung — Nr. 3 names only geförderte Anlagen und
    // KWK-Anlagen, so § 9 Abs. 2 asks this plant for nothing.
    settle("TR-S9-SMALL-DV", "10", "DIREKTVERMARKTUNG", false, false).await;
    assert!(
        pflichtzahlung("TR-S9-SMALL-DV")
            .await
            .is_none_or(|p| p.is_zero()),
        "Nr. 3 does not reach a directly-marketed plant below 25 kW"
    );

    // 150 kW on the 60 % cap — Nr. 1 knows no cap route.
    settle("TR-S9-BIG", "150", "DIREKTVERMARKTUNG", false, true).await;
    assert!(
        pflichtzahlung("TR-S9-BIG")
            .await
            .is_some_and(|p| p > dec!(0)),
        "from 100 kW only the ferngesteuerte Reduzierung satisfies § 9"
    );
}

/// §21 Abs. 1 Satz 1 Nr. 3 EEG — the Ausfallvergütung is the ordinary rate minus
/// 20 % (§53 Abs. 3), and running past its Höchstdauern is a §52 Abs. 1 Nr. 5
/// Pflichtverstoß.
///
/// Both are the engine's own arithmetic: the deduction is applied to the stored
/// rate rather than expected in it, and the months are counted from the receipts.
/// A caller that stored a pre-reduced rate would otherwise be deducted twice, and
/// a plant parked on the Ausfallvergütung would run past its Höchstdauern unseen.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_ausfallverguetung_is_reduced_and_time_limited() {
    use rust_decimal::dec;
    let (pool, _pg) = test_pool().await;
    sqlx::query(
        "INSERT INTO eeg_anlagen
           (tr_id, tenant, malo_id, eeg_gesetz, inbetriebnahme, leistung_kwp,
            erzeugungsart, verguetungssatz_ct, settlement_model, foerderendedatum,
            sect9_fernsteuerbarkeit, einspeiser_id)
         VALUES ('TR-AV', $1, '51238696781', 2023, '2024-06-01', 500,
                 'SOLAR_FREIFLAECHE', 10.00, 'AUSFALLVERGUETUNG', '2044-12-31',
                 true, 'EB-1')",
    )
    .bind(TENANT)
    .execute(&pool)
    .await
    .expect("seed");

    let settle = |month: i16| {
        let pool = pool.clone();
        async move {
            let anlage = einsd::pg::fetch_anlage(&pool, TENANT, "TR-AV")
                .await
                .expect("fetch")
                .expect("plant exists");
            let mut tx = pool.begin().await.expect("begin");
            let nutzung =
                einsd::pg::ausfallverguetung_nutzung(&mut tx, "TR-AV", TENANT, 2026, month)
                    .await
                    .expect("usage");
            let input = einsd::pg::build_settle_input(
                TENANT,
                &anlage,
                &regelbesteuert(),
                2026,
                month,
                einsd::pg::SettleOverrides {
                    einspeisemenge_kwh: Some(dec!(1000)),
                    ausfallverguetung: nutzung,
                    ..Default::default()
                },
            );
            let res = einsd::pg::run_settlement(&mut tx, input.expect("build settle input"))
                .await
                .expect("settle");
            tx.commit().await.expect("commit");
            res
        }
    };

    // §53 Abs. 3: 10,00 ct − 20 % = 8,00 ct → 1000 kWh = 80,00 EUR.
    let m1 = settle(1).await;
    assert_eq!(
        m1.settlement_eur,
        Some(dec!(80.00)),
        "the Ausfallvergütung is the ordinary rate reduced by 20 %"
    );

    // Months 1–3 are within the Höchstdauer — no Pflichtzahlung yet.
    settle(2).await;
    let m3 = settle(3).await;
    let pflicht3: Option<rust_decimal::Decimal> = sqlx::query_scalar(
        "SELECT pflichtzahlung_eur FROM settlement_receipts
          WHERE tr_id = 'TR-AV' AND billing_month = 3",
    )
    .fetch_one(&pool)
    .await
    .expect("read receipt");
    assert!(
        pflicht3.is_none_or(|p| p.is_zero()),
        "three consecutive months is exactly the limit, not past it"
    );
    assert_eq!(m3.settlement_eur, Some(dec!(80.00)));

    // The fourth consecutive month exceeds §21 Abs. 1 Satz 1 Nr. 3.
    settle(4).await;
    let pflicht4: Option<rust_decimal::Decimal> = sqlx::query_scalar(
        "SELECT pflichtzahlung_eur FROM settlement_receipts
          WHERE tr_id = 'TR-AV' AND billing_month = 4",
    )
    .fetch_one(&pool)
    .await
    .expect("read receipt");
    assert!(
        pflicht4.is_some_and(|p| p > dec!(0)),
        "a fourth consecutive month is a §52 Abs. 1 Nr. 5 Pflichtverstoß, got {pflicht4:?}"
    );
}

/// §52 Abs. 1 Nr. 9 EEG — a Veräußerungsform switch that was never notified.
///
/// The registry indexes exactly this predicate; this test pins that the
/// settlement queries it.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn an_unnotified_veraeusserungsform_switch_is_charged() {
    use rust_decimal::dec;
    let (pool, _pg) = test_pool().await;
    sqlx::query(
        "INSERT INTO eeg_anlagen
           (tr_id, tenant, malo_id, eeg_gesetz, inbetriebnahme, leistung_kwp,
            erzeugungsart, verguetungssatz_ct, settlement_model, foerderendedatum,
            sect9_fernsteuerbarkeit, sect9_begrenzung_60,
            last_veraeusserungsform_switch, einspeiser_id)
         VALUES ('TR-21C', $1, '51238696781', 2023, '2024-06-01', 50,
                 'SOLAR_FREIFLAECHE', 8.11, 'VERGUETUNG', '2044-12-31',
                 true, true, '2026-05-01', 'EB-1')",
    )
    .bind(TENANT)
    .execute(&pool)
    .await
    .expect("seed");

    let anlage = einsd::pg::fetch_anlage(&pool, TENANT, "TR-21C")
        .await
        .expect("fetch")
        .expect("plant exists");
    let verstoesse = einsd::sect52::derive_pflichtverstoesse(
        &anlage,
        &[],
        einsd::sect52::Sect52Context {
            billing_date: time::macros::date!(2026 - 06 - 01),
            ausfallverguetung: einsd::sect52::AusfallverguetungNutzung::default(),
        },
    );
    assert!(
        verstoesse
            .iter()
            .any(|v| v.typ == eeg_billing::SanktionsTyp::ZuordnungsWechselNichtGemeldet),
        "the unnotified switch must be detected: {verstoesse:?}"
    );

    // A declared Nulleinspeisung owes neither § 9 nor § 21c from 2027, and only
    // for the months it covers whole (§ 100 Abs. 10 EEG).
    sqlx::query(
        "UPDATE eeg_anlagen SET nulleinspeisung_erklaert_am = '2026-10-15',
                nulleinspeisung_beendet_am = '2027-06-10',
                sect9_fernsteuerbarkeit = false, sect9_begrenzung_60 = false
          WHERE tr_id = 'TR-21C'",
    )
    .execute(&pool)
    .await
    .expect("declare");
    let nulleinspeiser = einsd::pg::fetch_anlage(&pool, TENANT, "TR-21C")
        .await
        .expect("fetch")
        .expect("plant exists");
    for (billing_date, verstoesse) in [
        (time::macros::date!(2026 - 12 - 01), 2),
        (time::macros::date!(2027 - 01 - 01), 0),
        (time::macros::date!(2027 - 05 - 01), 0),
        (time::macros::date!(2027 - 06 - 01), 2),
    ] {
        let found = einsd::sect52::derive_pflichtverstoesse(
            &nulleinspeiser,
            &[],
            einsd::sect52::Sect52Context {
                billing_date,
                ausfallverguetung: einsd::sect52::AusfallverguetungNutzung::default(),
            },
        );
        assert_eq!(found.len(), verstoesse, "{billing_date}: {found:?}");
    }
    sqlx::query(
        "UPDATE eeg_anlagen SET nulleinspeisung_erklaert_am = NULL,
                nulleinspeisung_beendet_am = NULL,
                sect9_fernsteuerbarkeit = true, sect9_begrenzung_60 = true
          WHERE tr_id = 'TR-21C'",
    )
    .execute(&pool)
    .await
    .expect("reset");

    // Once the notification is recorded, the violation lapses.
    sqlx::query(
        "UPDATE eeg_anlagen SET veraeusserungsform_notification_sent_at = now()
          WHERE tr_id = 'TR-21C'",
    )
    .execute(&pool)
    .await
    .expect("notify");
    let anlage = einsd::pg::fetch_anlage(&pool, TENANT, "TR-21C")
        .await
        .expect("fetch")
        .expect("plant exists");
    let verstoesse = einsd::sect52::derive_pflichtverstoesse(
        &anlage,
        &[],
        einsd::sect52::Sect52Context {
            billing_date: time::macros::date!(2026 - 06 - 01),
            ausfallverguetung: einsd::sect52::AusfallverguetungNutzung::default(),
        },
    );
    assert!(verstoesse.is_empty(), "got {verstoesse:?}");
    let _ = dec!(0);
}

/// Anlage 1 Nr. 2 EEG 2023 — which Marktwert a plant settles on is its **vintage**,
/// not whichever figure the operator happened to load.
///
/// Two identical Direktvermarktung plants, same AW, same kWh, same month. One was
/// commissioned in 2021 (Satz 1 → Monatsmarktwert of Nr. 3), the other in 2024
/// (Satz 2 → Jahresmarktwert of Nr. 4). Load both series at different figures and
/// the two settlements must differ accordingly. Before the split one table held
/// both and whichever row existed was applied to every plant.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_marktwert_series_follows_the_plants_vintage() {
    use rust_decimal::dec;
    let (pool, _pg) = test_pool().await;
    sqlx::query(
        "INSERT INTO eeg_anlagen
           (tr_id, tenant, malo_id, eeg_gesetz, inbetriebnahme, leistung_kwp,
            erzeugungsart, verguetungssatz_ct, settlement_model, direktverm_aw_ct,
            foerderendedatum, einspeiser_id)
         VALUES
           ('TR-MW-ALT', $1, '51238696781', 2021, '2021-06-01', 80,
            'SOLAR_FREIFLAECHE', 8.00, 'DIREKTVERMARKTUNG', 8.00, '2041-12-31', 'EB-1'),
           ('TR-MW-NEU', $1, '51238696781', 2023, '2024-06-01', 80,
            'SOLAR_FREIFLAECHE', 8.00, 'DIREKTVERMARKTUNG', 8.00, '2044-12-31', 'EB-1')",
    )
    .bind(TENANT)
    .execute(&pool)
    .await
    .expect("seed");

    // Nr. 3 (monthly) at 3 ct, Nr. 4 (annual, provisional) at 5 ct.
    einsd::pg::upsert_marktwert(
        &pool,
        einsd::pg::MarktwertImport {
            year: 2026,
            serie: eeg_billing::Marktwertserie::Monatsmarktwert,
            month: Some(6),
            erzeugungsart: "SOLAR",
            avg_ct_kwh: dec!(3),
            vorlaeufig: false,
            source: "test",
        },
    )
    .await
    .expect("import Monatsmarktwert");
    einsd::pg::upsert_marktwert(
        &pool,
        einsd::pg::MarktwertImport {
            year: 2026,
            serie: eeg_billing::Marktwertserie::Jahresmarktwert,
            month: None,
            erzeugungsart: "SOLAR",
            avg_ct_kwh: dec!(5),
            vorlaeufig: true,
            source: "test",
        },
    )
    .await
    .expect("import Jahresmarktwert");

    let settle = |tr_id: &'static str| {
        let pool = pool.clone();
        async move {
            let anlage = einsd::pg::fetch_anlage(&pool, TENANT, tr_id)
                .await
                .expect("fetch")
                .expect("plant exists");
            let input = einsd::pg::build_settle_input(
                TENANT,
                &anlage,
                &regelbesteuert(),
                2026,
                6,
                einsd::pg::SettleOverrides {
                    einspeisemenge_kwh: Some(dec!(1000)),
                    ..Default::default()
                },
            );
            let mut tx = pool.begin().await.expect("begin");
            let res = einsd::pg::run_settlement(&mut tx, input.expect("build settle input"))
                .await
                .expect("settle");
            tx.commit().await.expect("commit");
            res
        }
    };

    let premium = settle("TR-MW-ALT").await;
    assert_eq!(premium.settlement_eur, Some(dec!(50.00)));
    assert!(premium.payout_hold_reason.is_none());
    assert!(
        premium.gutschrift_nummer.is_none(),
        "a genuine grant carries no VAT invoice"
    );
    let plant = einsd::pg::fetch_anlage(&pool, TENANT, "TR-MW-ALT")
        .await
        .unwrap()
        .unwrap();
    let mut tx = pool.begin().await.unwrap();
    einsd::handlers::enqueue_settlement_ce(
        &mut tx,
        &test_config(),
        &plant,
        &regelbesteuert(),
        &premium,
        2026,
        6,
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let history =
        einsd::pg::list_settlement_receipts(&pool, TENANT, "TR-MW-ALT", Some(2026), Some(6), 1)
            .await
            .unwrap();
    let line = &history[0].rated_charges[0];
    assert_eq!(line["tax_category"], "O");
    assert_eq!(line["tax_exemption"]["code"], "VATEX-EU-O");
    assert!(line.get("tax_rate").is_none());
    // 8 − 5 = 3 ct on 1000 kWh = 30 EUR.
    assert_eq!(
        settle("TR-MW-NEU").await.settlement_eur,
        Some(dec!(30.00)),
        "a 2024 plant settles on the Jahresmarktwert (Satz 2)"
    );

    // The 2024 plant was priced on a provisional figure, so it is on the
    // Nachbewertung list and the 2021 plant is not.
    let offen = einsd::pg::list_marktwert_nachbewertung(&pool, TENANT, 2026)
        .await
        .expect("list");
    let ids: Vec<&str> = offen.iter().filter_map(|r| r["tr_id"].as_str()).collect();
    assert_eq!(
        ids,
        ["TR-MW-NEU"],
        "only the plant settled on a provisional Jahresmarktwert needs recomputing"
    );
}

/// Anlage 1 Nr. 2 Satz 1 keys on the **Zuschlag** date too, so a plant
/// commissioned in 2024 on a 2022 award stays on the Monatsmarktwert.
///
/// And a plant that finds no figure in its own series is `price_missing` — it
/// never falls through to the other one, which is the substitution the split
/// exists to prevent.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_zuschlag_date_decides_and_the_other_series_is_not_a_fallback() {
    use rust_decimal::dec;
    let (pool, _pg) = test_pool().await;
    sqlx::query(
        "INSERT INTO eeg_anlagen
           (tr_id, tenant, malo_id, eeg_gesetz, inbetriebnahme, leistung_kwp,
            erzeugungsart, verguetungssatz_ct, settlement_model, direktverm_aw_ct,
            zuschlag_datum, gebotstermin, foerderendedatum, einspeiser_id)
         VALUES
           ('TR-MW-ZU',  $1, '51238696781', 2023, '2024-06-01', 80,
            'SOLAR_FREIFLAECHE', 8.00, 'DIREKTVERMARKTUNG', 8.00,
            '2022-11-01', '2022-09-01', '2044-12-31', 'EB-1'),
           ('TR-MW-GAP', $1, '51238696781', 2023, '2024-06-01', 80,
            'WIND_ONSHORE', 8.00, 'DIREKTVERMARKTUNG', 8.00,
            NULL, NULL, '2044-12-31', 'EB-1')",
    )
    .bind(TENANT)
    .execute(&pool)
    .await
    .expect("seed");

    // Only the monthly series exists, and only for solar.
    einsd::pg::upsert_marktwert(
        &pool,
        einsd::pg::MarktwertImport {
            year: 2026,
            serie: eeg_billing::Marktwertserie::Monatsmarktwert,
            month: Some(6),
            erzeugungsart: "SOLAR",
            avg_ct_kwh: dec!(3),
            vorlaeufig: false,
            source: "test",
        },
    )
    .await
    .expect("import Monatsmarktwert");

    let settle = |tr_id: &'static str| {
        let pool = pool.clone();
        async move {
            let anlage = einsd::pg::fetch_anlage(&pool, TENANT, tr_id)
                .await
                .expect("fetch")
                .expect("plant exists");
            let input = einsd::pg::build_settle_input(
                TENANT,
                &anlage,
                &regelbesteuert(),
                2026,
                6,
                einsd::pg::SettleOverrides {
                    einspeisemenge_kwh: Some(dec!(1000)),
                    ..Default::default()
                },
            );
            let mut tx = pool.begin().await.expect("begin");
            let res = einsd::pg::run_settlement(&mut tx, input.expect("build settle input"))
                .await
                .expect("settle");
            tx.commit().await.expect("commit");
            res
        }
    };

    assert_eq!(
        settle("TR-MW-ZU").await.settlement_eur,
        Some(dec!(50.00)),
        "a 2022 Zuschlag keeps the plant on the Monatsmarktwert however late it was commissioned"
    );
    assert_eq!(
        settle("TR-MW-GAP").await.status,
        "price_missing",
        "no Jahresmarktwert exists, and the Monatsmarktwert is not a substitute for it"
    );
}

/// Anlage 1 Nr. 3.3.1 EEG 2023 makes „MW" of a Wind an Land, Wind auf See or
/// Solar plant its own Energieträger's value, the spot price weighted by that
/// Energieträger's Online-Hochrechnung; only the Nr. 3.2 Energieträger take
/// „der tatsächliche Monatsmittelwert des Spotmarktpreises". So a solar plant
/// with no `SOLAR` row is `price_missing` — the `DEFAULT` row and the EPEX mean
/// are not its MW — while a Biomasse plant takes the spot mean. A row stored
/// under a solar Bauform would never be read, so it is refused.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_solar_plant_takes_no_spot_mean_as_its_monatsmarktwert() {
    use rust_decimal::dec;
    let (pool, _pg) = test_pool().await;
    sqlx::query(
        "INSERT INTO eeg_anlagen
           (tr_id, tenant, malo_id, eeg_gesetz, inbetriebnahme, leistung_kwp,
            erzeugungsart, verguetungssatz_ct, settlement_model, direktverm_aw_ct,
            foerderendedatum, einspeiser_id)
         VALUES
           ('TR-MW-PV',  $1, '51238696781', 2021, '2021-06-01', 80,
            'SOLAR_FREIFLAECHE', 8.00, 'DIREKTVERMARKTUNG', 8.00, '2041-12-31', 'EB-1'),
           ('TR-MW-BIO', $1, '51238696781', 2021, '2021-06-01', 80,
            'WASSERKRAFT', 8.00, 'DIREKTVERMARKTUNG', 8.00, '2041-12-31', 'EB-1')",
    )
    .bind(TENANT)
    .execute(&pool)
    .await
    .expect("seed");
    let import = |erzeugungsart: &'static str, ct| {
        let pool = pool.clone();
        async move {
            einsd::pg::upsert_marktwert(
                &pool,
                einsd::pg::MarktwertImport {
                    year: 2026,
                    serie: eeg_billing::Marktwertserie::Monatsmarktwert,
                    month: Some(6),
                    erzeugungsart,
                    avg_ct_kwh: ct,
                    vorlaeufig: false,
                    source: "test",
                },
            )
            .await
        }
    };
    import("DEFAULT", dec!(3)).await.expect("DEFAULT row");
    let settle = |tr_id: &'static str| {
        let pool = pool.clone();
        async move {
            let anlage = einsd::pg::fetch_anlage(&pool, TENANT, tr_id)
                .await
                .expect("fetch")
                .expect("plant exists");
            let input = einsd::pg::build_settle_input(
                TENANT,
                &anlage,
                &regelbesteuert(),
                2026,
                6,
                einsd::pg::SettleOverrides {
                    einspeisemenge_kwh: Some(dec!(1000)),
                    epex_avg_ct_kwh: Some(dec!(4)),
                    ..Default::default()
                },
            )
            .expect("build settle input");
            let mut tx = pool.begin().await.expect("begin");
            let res = einsd::pg::run_settlement(&mut tx, input)
                .await
                .expect("settle");
            tx.commit().await.expect("commit");
            res
        }
    };

    assert_eq!(
        settle("TR-MW-PV").await.status,
        "price_missing",
        "neither the DEFAULT row nor the EPEX mean is „MW Solar“"
    );
    // 8 − 3 (the DEFAULT spot row) = 5 ct on 1000 kWh.
    assert_eq!(
        settle("TR-MW-BIO").await.settlement_eur,
        Some(dec!(50.00)),
        "Nr. 3.2: Wasserkraft takes the spot mean"
    );

    let err = import("SOLAR_FREIFLAECHE", dec!(2))
        .await
        .expect_err("a Bauform row would never be read");
    assert!(format!("{err:#}").contains("SOLAR"), "{err:#}");
    import("SOLAR", dec!(2)).await.expect("MW Solar");
    // 8 − 2 = 6 ct on 1000 kWh.
    assert_eq!(settle("TR-MW-PV").await.settlement_eur, Some(dec!(60.00)));
}

/// § 53c cuts the AW by „die Höhe der pro Kilowattstunde gewährten
/// Stromsteuerbefreiung", so the figure has to be one per plant and day, and a
/// month has to have one figure. A retried POST must not double the row, two
/// rows on one day or overlapping periods are refused by the schema, a later
/// row closes the open one in the same transaction, and a month the figure
/// changes in is refused rather than settled at the `billing_date` rate.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_sect53c_figure_is_one_per_day_and_one_per_month() {
    use rust_decimal::dec;
    use time::macros::date;
    let (pool, _pg) = test_pool().await;
    seed_plant(&pool, "P-SST", TENANT, "", "").await;
    let record = |ct, von, bis| {
        let pool = pool.clone();
        async move {
            einsd::pg::record_stromsteuerbefreiung(
                &pool,
                TENANT,
                "P-SST",
                ct,
                "§9 Abs. 1 Nr. 1 StromStG",
                von,
                bis,
            )
            .await
        }
    };
    let count = || {
        let pool = pool.clone();
        async move {
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM eeg_stromsteuerbefreiungen WHERE tr_id = 'P-SST'",
            )
            .fetch_one(&pool)
            .await
            .expect("count")
        }
    };

    let a = record(dec!(2.05), date!(2026 - 01 - 01), None)
        .await
        .expect("first figure");
    assert!(a.neu);
    // A retried POST returns the row on file.
    let again = record(dec!(2.05), date!(2026 - 01 - 01), None)
        .await
        .expect("retry");
    assert_eq!((again.id, again.neu), (a.id, false));
    assert_eq!(count().await, 1, "a retry must not double the row");

    // A different figure on the same day is refused, by the writer and the schema.
    record(dec!(1.00), date!(2026 - 01 - 01), None)
        .await
        .expect_err("two figures on one day");
    let raw = sqlx::query(
        "INSERT INTO eeg_stromsteuerbefreiungen
             (tr_id, tenant, befreiung_ct_kwh, rechtsgrundlage, effective_from)
         VALUES ('P-SST', $1, 1.00, 'x', '2026-01-01')",
    )
    .bind(TENANT)
    .execute(&pool)
    .await;
    assert!(raw.is_err(), "the schema refuses a second row on one day");
    let overlap = sqlx::query(
        "INSERT INTO eeg_stromsteuerbefreiungen
             (tr_id, tenant, befreiung_ct_kwh, rechtsgrundlage, effective_from)
         VALUES ('P-SST', $1, 1.00, 'x', '2026-02-01')",
    )
    .bind(TENANT)
    .execute(&pool)
    .await;
    assert!(
        overlap.is_err_and(|e| e.to_string().contains("sst_keine_ueberlappung")),
        "the schema refuses a period overlapping the open row"
    );

    // A later figure closes the open one the day before it starts.
    let b = record(dec!(1.50), date!(2026 - 04 - 15), None)
        .await
        .expect("correction");
    assert_eq!(b.geschlossen, Some(a.id));
    let until: Option<time::Date> =
        sqlx::query_scalar("SELECT effective_until FROM eeg_stromsteuerbefreiungen WHERE id = $1")
            .bind(a.id)
            .fetch_one(&pool)
            .await
            .expect("read");
    assert_eq!(until, Some(date!(2026 - 04 - 14)));
    // A figure overlapping a later one is refused.
    record(dec!(1.00), date!(2026 - 03 - 01), None)
        .await
        .expect_err("overlaps the row from 15.04.");

    // March has one figure; April changes on the 15th and is refused.
    let settle = |month| {
        let pool = pool.clone();
        async move {
            let anlage = einsd::pg::fetch_anlage(&pool, TENANT, "P-SST")
                .await
                .expect("fetch")
                .expect("plant");
            let input = einsd::pg::build_settle_input(
                TENANT,
                &anlage,
                &regelbesteuert(),
                2026,
                month,
                einsd::pg::SettleOverrides {
                    einspeisemenge_kwh: Some(dec!(1000)),
                    ..Default::default()
                },
            )
            .expect("input");
            let mut tx = pool.begin().await.expect("begin");
            einsd::pg::run_settlement(&mut tx, input).await
        }
    };
    assert_eq!(settle(3).await.expect("March").status, "calculated");
    let err = settle(4).await.expect_err("April has two §53c figures");
    let msg = format!("{err:#}");
    assert!(msg.contains("§53c") && msg.contains("2026-04-15"), "{msg}");
}

/// § 44b Abs. 1 Satz 3 EEG 2023, in the Fassung § 101 Abs. 2 Satz 2 applies
/// until the Commission's approval of 18.09.2025 — that of 24.02.2025 —
/// exempts a § 44 plant from the 45 %-Quote and nothing else. A 120 kW plant on 90 %
/// Gülle is a Güllekleinanlage (§ 44 Abs. 2 Nr. 2: „höchstens 150 Kilowatt")
/// and is not capped; the same plant on Energiepflanzen is; a tendered plant
/// is capped before the approval and spared after it, because the Nr. 2 limb
/// for a „Zuschlag nach § 39" is the current Fassung's. The settlement and the MCP quota tool read one predicate.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_sect44b_quote_spares_a_sect44_plant_and_no_other() {
    use rust_decimal::dec;
    let (pool, _pg) = test_pool().await;
    for (tr_id, brennstoff, guelle, leistung, modell, zuschlag) in [
        (
            "TR-GUELLE",
            "GUELLE",
            dec!(0.90),
            dec!(120),
            "DIREKTVERMARKTUNG",
            None,
        ),
        (
            "TR-NAWARO",
            "PFLANZLICHE_BIOMASSE",
            dec!(0.10),
            dec!(120),
            "DIREKTVERMARKTUNG",
            None,
        ),
        (
            "TR-ZUSCHLAG",
            "PFLANZLICHE_BIOMASSE",
            dec!(0.10),
            dec!(500),
            "AUSSCHREIBUNG",
            Some("B-2025-1"),
        ),
    ] {
        sqlx::query(
            "INSERT INTO eeg_anlagen
               (tr_id, tenant, malo_id, eeg_gesetz, inbetriebnahme, leistung_kwp,
                erzeugungsart, verguetungssatz_ct, settlement_model, direktverm_aw_ct,
                ausschreibungs_zuschlag_id, gebotstermin, zuschlag_datum, foerderendedatum,
                einspeiser_id, biomasse_hauptbrennstoff, biomasse_guelle_anteil,
                biogas_quota_kwh_ytd, biogas_quota_ytd_year)
             VALUES ($1, $2, '51238696781', 2023, '2024-06-01', $3,
                     'BIOGAS', 19.00, $4, 19.00, $5, '2025-10-01', '2025-12-10',
                     '2044-12-31', 'EB-1', $6, $7, 5000000, 2026)",
        )
        .bind(tr_id)
        .bind(TENANT)
        .bind(leistung)
        .bind(modell)
        .bind(zuschlag)
        .bind(brennstoff)
        .bind(guelle)
        .execute(&pool)
        .await
        .unwrap_or_else(|e| panic!("seed {tr_id}: {e}"));
    }
    // The Commission approved § 44b Abs. 1 Satz 3 on 18.09.2025: June 2025
    // settles under the Fassung of 24.02.2025, March 2026 under the current one.
    for (tr_id, jahr, monat, gekappt) in [
        ("TR-GUELLE", 2026, 3, false),
        ("TR-NAWARO", 2026, 3, true),
        ("TR-ZUSCHLAG", 2025, 6, true),
        ("TR-ZUSCHLAG", 2026, 3, false),
    ] {
        sqlx::query(
            "UPDATE eeg_anlagen SET biogas_quota_kwh_ytd = 5000000, biogas_quota_ytd_year = $2
              WHERE tr_id = $1",
        )
        .bind(tr_id)
        .bind(jahr)
        .execute(&pool)
        .await
        .expect("quota used up");
        let periode = einsd::pg::abrechnungsmonat(jahr, monat).expect("month");
        let anlage = einsd::pg::fetch_anlage(&pool, TENANT, tr_id)
            .await
            .expect("fetch")
            .expect("plant");
        assert_eq!(
            einsd::pg::sect44b_quote_gilt_fuer(&anlage, periode),
            Ok(gekappt),
            "{tr_id} {jahr}-{monat}: the MCP predicate"
        );
        let input = einsd::pg::build_settle_input(
            TENANT,
            &anlage,
            &regelbesteuert(),
            jahr,
            monat,
            einsd::pg::SettleOverrides {
                einspeisemenge_kwh: Some(dec!(10000)),
                jahresmarktwert_ct_kwh: Some(dec!(5)),
                ..Default::default()
            },
        )
        .expect("input");
        let mut tx = pool.begin().await.expect("begin");
        einsd::pg::run_settlement(&mut tx, input)
            .await
            .expect("settle");
        tx.commit().await.expect("commit");
        let positions: serde_json::Value = sqlx::query_scalar(
            "SELECT positions_json FROM settlement_receipts
              WHERE tr_id = $1 AND billing_year = $2 AND billing_month = $3",
        )
        .bind(tr_id)
        .bind(jahr)
        .bind(monat)
        .fetch_one(&pool)
        .await
        .expect("receipt");
        let quote = positions.to_string().contains("§44b Abs. 1");
        assert_eq!(
            quote, gekappt,
            "{tr_id} {jahr}-{monat}: the settlement — {positions}"
        );
    }
}

/// § 39i Abs. 1 Satz 1 EEG 2023 reads the award year in Nr. 1 and 4 and the
/// Gebotstermin in Nr. 2 and 3. A tendered Biogasanlage is settled against the
/// Nummer its two dates name: a Gebotstermin of 01.10.2025 awarded on
/// 10.12.2025 is Nr. 3 (30 %), so a 28 % share keeps the claim. Without its
/// Gebotstermin, or named by Nr. 3 and Nr. 4 at once (awarded in 2026), the
/// cap is not decided and the period is refused: the award date alone does not
/// state the Gebotstermin. From 2027 one cap covers all three.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_sect39i_cap_reads_the_gebotstermin_and_the_award_year() {
    use rust_decimal::dec;
    let (pool, _pg) = test_pool().await;
    for (tr_id, gebotstermin, zuschlag) in [
        ("TR-NR3", Some("2025-10-01"), "2025-12-10"),
        ("TR-OHNE", None, "2025-12-10"),
        ("TR-BEIDE", Some("2025-10-01"), "2026-01-20"),
    ] {
        sqlx::query(
            "INSERT INTO eeg_anlagen
               (tr_id, tenant, malo_id, eeg_gesetz, inbetriebnahme, leistung_kwp,
                erzeugungsart, verguetungssatz_ct, settlement_model, direktverm_aw_ct,
                ausschreibungs_zuschlag_id, gebotstermin, zuschlag_datum, foerderendedatum,
                einspeiser_id, biomasse_hauptbrennstoff, biomasse_getreide_mais_anteil)
             VALUES ($1, $2, '51238696781', 2023, '2026-03-01', 500, 'BIOGAS', 19.00,
                     'AUSSCHREIBUNG', 19.00, 'B-1', $3::date, $4::date, '2046-12-31', 'EB-1',
                     'PFLANZLICHE_BIOMASSE', 0.28)",
        )
        .bind(tr_id)
        .bind(TENANT)
        .bind(gebotstermin)
        .bind(zuschlag)
        .execute(&pool)
        .await
        .unwrap_or_else(|e| panic!("seed {tr_id}: {e}"));
    }
    let settle = |tr_id: &'static str, jahr: i16| {
        let pool = pool.clone();
        async move {
            let anlage = einsd::pg::fetch_anlage(&pool, TENANT, tr_id)
                .await
                .expect("fetch")
                .expect("plant");
            let input = einsd::pg::build_settle_input(
                TENANT,
                &anlage,
                &regelbesteuert(),
                jahr,
                4,
                einsd::pg::SettleOverrides {
                    einspeisemenge_kwh: Some(dec!(1000)),
                    jahresmarktwert_ct_kwh: Some(dec!(5)),
                    ..Default::default()
                },
            )
            .expect("input");
            let mut tx = pool.begin().await.expect("begin");
            einsd::pg::run_settlement(&mut tx, input).await
        }
    };
    assert_eq!(
        settle("TR-NR3", 2026).await.expect("Nr. 3").status,
        "calculated"
    );
    for tr_id in ["TR-OHNE", "TR-BEIDE"] {
        let err = settle(tr_id, 2026).await.expect_err(tr_id);
        assert!(einsd::settle::is_refusal(&err), "{tr_id}: {err:#}");
        assert!(format!("{err:#}").contains("§ 39i"), "{tr_id}: {err:#}");
    }
    // From 2027 the cap is 60 % whatever the dates say. What still needs the
    // Gebotstermin is the § 51 cohort.
    let err = settle("TR-OHNE", 2027).await.expect_err("no Gebotstermin");
    assert!(!format!("{err:#}").contains("§ 39i"), "{err:#}");
    for tr_id in ["TR-NR3", "TR-BEIDE"] {
        let receipt = settle(tr_id, 2027).await.expect(tr_id);
        assert_ne!(receipt.status, "kein_anspruch", "{tr_id}");
    }
}

/// A § 51b plant settled for September 2025 — the month the Commission's
/// approval of 18.09.2025 falls in — is refused (`422`), as § 44b and § 50a
/// are: § 51b reaches the days from the 18th and not those before, and one
/// settlement of the month cannot state both. August and October settle.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_sect51b_plant_is_refused_for_the_month_of_the_approval() {
    use rust_decimal::dec;
    let (pool, _pg) = test_pool().await;
    // 100 kW keeps the plant below the § 44b 45 %-Quote (Satz 1: „mehr als 100
    // Kilowatt"), so September is refused by the engine's § 51b gate alone.
    sqlx::query(
        "INSERT INTO eeg_anlagen
           (tr_id, tenant, malo_id, eeg_gesetz, inbetriebnahme, leistung_kwp,
            erzeugungsart, verguetungssatz_ct, settlement_model, direktverm_aw_ct,
            ausschreibungs_zuschlag_id, is_biogas_sect51b, gebotstermin, zuschlag_datum,
            foerderendedatum, einspeiser_id)
         VALUES ('TR-51B-SEP', $1, '51238696781', 2023, '2025-06-01', 100, 'BIOGAS', 18.00,
                 'AUSSCHREIBUNG', 18.00, 'B-1', true, '2025-04-01', '2025-06-10',
                 '2045-12-31', 'EB-1')",
    )
    .bind(TENANT)
    .execute(&pool)
    .await
    .expect("seed");
    let settle = |monat: i16| {
        let pool = pool.clone();
        async move {
            let anlage = einsd::pg::fetch_anlage(&pool, TENANT, "TR-51B-SEP")
                .await
                .expect("fetch")
                .expect("plant");
            let input = einsd::pg::build_settle_input(
                TENANT,
                &anlage,
                &regelbesteuert(),
                2025,
                monat,
                einsd::pg::SettleOverrides {
                    sect51b_low_price_kwh: Some(dec!(0)),
                    einspeisemenge_kwh: Some(dec!(1000)),
                    jahresmarktwert_ct_kwh: Some(dec!(5)),
                    ..Default::default()
                },
            )
            .expect("input");
            let mut tx = pool.begin().await.expect("begin");
            einsd::pg::run_settlement(&mut tx, input).await
        }
    };
    let err = settle(9)
        .await
        .expect_err("September 2025 holds the approval");
    assert!(einsd::settle::is_refusal(&err), "{err:#}");
    assert!(format!("{err:#}").contains("51b"), "{err:#}");
    assert_eq!(settle(8).await.expect("August").status, "calculated");
    assert_eq!(settle(10).await.expect("October").status, "calculated");

    // A plant no § 101 Abs. 2 provision reaches settles September as usual: the
    // approval splits only the periods whose rules it changes.
    seed_plant(&pool, "P-SOLAR-SEP", TENANT, "", "").await;
    let anlage = einsd::pg::fetch_anlage(&pool, TENANT, "P-SOLAR-SEP")
        .await
        .expect("fetch")
        .expect("plant");
    let input = einsd::pg::build_settle_input(
        TENANT,
        &anlage,
        &regelbesteuert(),
        2025,
        9,
        einsd::pg::SettleOverrides {
            einspeisemenge_kwh: Some(dec!(1000)),
            ..Default::default()
        },
    )
    .expect("input");
    let mut tx = pool.begin().await.expect("begin");
    let res = einsd::pg::run_settlement(&mut tx, input)
        .await
        .expect("a solar plant's September");
    assert_eq!(res.status, "calculated");
}

/// § 51b needs the Gebotstermin: § 100 Abs. 37 Satz 2 excludes a plant awarded
/// in a Gebotstermin after 31.12.2022 and before 24.02.2025, so a § 51b plant
/// without one is refused for a period after the approval. § 50a Abs. 1 Satz 1
/// sets 65 EUR/kW/Jahr before the approval of 18.09.2025 and 100 after it, so
/// a stored 100 is refused for June 2025, paid for March 2026, and a month the
/// approval falls inside is refused.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_fassung_inputs_are_refused_when_missing_or_overstated() {
    use rust_decimal::dec;
    let (pool, _pg) = test_pool().await;
    sqlx::query(
        "INSERT INTO eeg_anlagen
           (tr_id, tenant, malo_id, eeg_gesetz, inbetriebnahme, leistung_kwp,
            erzeugungsart, verguetungssatz_ct, settlement_model, direktverm_aw_ct,
            ausschreibungs_zuschlag_id, is_biogas_sect51b, foerderendedatum, einspeiser_id)
         VALUES
           ('TR-51B', $1, '51238696781', 2023, '2024-06-01', 500, 'BIOGAS', 18.00,
            'AUSSCHREIBUNG', 18.00, 'B-1', true, '2044-12-31', 'EB-1'),
           ('TR-FLEX', $1, '51238696781', 2023, '2024-06-01', 500, 'BIOGAS', 100,
            'FLEXIBILITAET_ZUSCHLAG', NULL, NULL, false, '2044-12-31', 'EB-1')",
    )
    .bind(TENANT)
    .execute(&pool)
    .await
    .expect("seed");
    let settle = |tr_id: &'static str, jahr: i16, monat: i16| {
        let pool = pool.clone();
        async move {
            let anlage = einsd::pg::fetch_anlage(&pool, TENANT, tr_id)
                .await
                .expect("fetch")
                .expect("plant");
            let input = einsd::pg::build_settle_input(
                TENANT,
                &anlage,
                &regelbesteuert(),
                jahr,
                monat,
                einsd::pg::SettleOverrides {
                    einspeisemenge_kwh: Some(dec!(1000)),
                    jahresmarktwert_ct_kwh: Some(dec!(5)),
                    ..Default::default()
                },
            )
            .expect("input");
            let mut tx = pool.begin().await.expect("begin");
            einsd::pg::run_settlement(&mut tx, input).await
        }
    };
    // § 51b without a Gebotstermin after the approval; 100 EUR/kW before it;
    // September 2025, which the approval falls inside.
    for (tr_id, jahr, monat) in [
        ("TR-51B", 2026, 3),
        ("TR-FLEX", 2025, 6),
        ("TR-FLEX", 2025, 9),
    ] {
        let err = settle(tr_id, jahr, monat).await.expect_err(tr_id);
        assert!(
            einsd::settle::is_refusal(&err),
            "{tr_id} {jahr}-{monat}: {err:#}"
        );
    }
    // 500 kW × 100 EUR / 12 from the approval on.
    let flex = settle("TR-FLEX", 2026, 3).await.expect("100 EUR/kW/Jahr");
    assert_eq!(flex.settlement_eur, Some(dec!(4166.66667)));
    assert!(flex.payout_hold_reason.is_some());
    assert!(flex.gutschrift_nummer.is_none());
    sqlx::query("UPDATE eeg_anlagen SET verguetungssatz_ct = 65 WHERE tr_id = 'TR-FLEX'")
        .execute(&pool)
        .await
        .expect("update");
    let flex = settle("TR-FLEX", 2025, 6).await.expect("65 EUR/kW/Jahr");
    // 500 kW × 65 EUR / 12.
    assert_eq!(flex.settlement_eur, Some(dec!(2708.33333)));
}

/// The §52 Pflichtverstoß register supplies the three things a bare derivation
/// cannot state, and every one of them moves money.
///
/// - **`beginn`** — §52 Abs. 2 charges „pro Kalendermonat, in dem ganz oder
///   zeitweise ein Pflichtverstoß … vorliegt". Without a start date the charge
///   is one month; a breach open since January is six by June.
/// - **`behoben_am`** — Abs. 3 Satz 1 Nr. 1 drops the rate to 2 €/kW „zurück bis
///   zum Beginn", a fifth of the charge. It was unreachable before the register:
///   `nachtraeglich_erfuellt` was hardcoded `false`.
/// - **cured before the month** — a breach closed in May is not charged in June.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_pflichtverstoss_register_drives_the_sect52_charge() {
    use rust_decimal::dec;
    let (pool, _pg) = test_pool().await;
    // 100 kW so the §21 Abs. 1 Satz 1 Nr. 1 ceiling is not crossed and the plant
    // settles normally; §9 is satisfied, so the only breach is the recorded one.
    sqlx::query(
        "INSERT INTO eeg_anlagen
           (tr_id, tenant, malo_id, eeg_gesetz, inbetriebnahme, leistung_kwp,
            erzeugungsart, verguetungssatz_ct, settlement_model, foerderendedatum,
            sect9_fernsteuerbarkeit, mastr_registriert, einspeiser_id)
         VALUES ('TR-REG', $1, '51238696781', 2023, '2024-06-01', 100,
                 'SOLAR_FREIFLAECHE', 8.11, 'VERGUETUNG', '2044-12-31',
                 true, true, 'EB-1')",
    )
    .bind(TENANT)
    .execute(&pool)
    .await
    .expect("seed");

    let settle = |year: i16, month: i16| {
        let pool = pool.clone();
        async move {
            let anlage = einsd::pg::fetch_anlage(&pool, TENANT, "TR-REG")
                .await
                .expect("fetch")
                .expect("plant exists");
            let input = einsd::pg::build_settle_input(
                TENANT,
                &anlage,
                &regelbesteuert(),
                year,
                month,
                einsd::pg::SettleOverrides {
                    einspeisemenge_kwh: Some(dec!(1000)),
                    ..Default::default()
                },
            );
            let mut tx = pool.begin().await.expect("begin");
            einsd::pg::run_settlement(&mut tx, input.expect("build settle input"))
                .await
                .expect("settle");
            tx.commit().await.expect("commit");
            let p: Option<rust_decimal::Decimal> = sqlx::query_scalar(
                "SELECT pflichtzahlung_eur FROM settlement_receipts
                  WHERE tr_id = 'TR-REG' AND billing_year = $1 AND billing_month = $2",
            )
            .bind(year)
            .bind(month)
            .fetch_one(&pool)
            .await
            .expect("read receipt");
            p
        }
    };

    // Nothing recorded, nothing derived → no §52 charge at all.
    assert!(
        settle(2026, 6).await.is_none_or(|p| p.is_zero()),
        "a compliant plant owes nothing"
    );

    // §52 Abs. 1 Nr. 3 — the §9 Abs. 8 iMSys Messeinrichtung. einsd cannot derive
    // it; without the register it could never be charged at all.
    let record = |typ, beginn| {
        let pool = pool.clone();
        async move {
            let mut conn = pool.acquire().await.expect("conn");
            einsd::pg::open_pflichtverstoss(&mut conn, TENANT, "TR-REG", typ, beginn, false, None)
                .await
                .expect("record the breach");
        }
    };
    let cure = |typ, am| {
        let pool = pool.clone();
        async move {
            let mut conn = pool.acquire().await.expect("conn");
            einsd::pg::close_pflichtverstoss(&mut conn, TENANT, "TR-REG", typ, am)
                .await
                .expect("record the cure")
                .expect("a breach was open");
        }
    };
    record(
        eeg_billing::SanktionsTyp::IMssAnforderungNichtErfuellt,
        time::macros::date!(2026 - 01 - 01),
    )
    .await;

    // January to June inclusive is six months at 10 EUR/kW on 100 kW.
    assert_eq!(
        settle(2026, 6).await,
        Some(dec!(6000)),
        "six calendar months at 10 EUR/kW on a 100 kW plant"
    );

    // Cured in June: Abs. 3 Satz 1 Nr. 1 reprices the whole run at 2 EUR/kW.
    cure(
        eeg_billing::SanktionsTyp::IMssAnforderungNichtErfuellt,
        time::macros::date!(2026 - 06 - 20),
    )
    .await;
    assert_eq!(
        settle(2026, 6).await,
        Some(dec!(1200)),
        "§52 Abs. 3 Satz 1 Nr. 1 reduces Nr. 3 to 2 EUR/kW back to the beginning"
    );

    // July is after the cure, so the breach does not reach that month at all.
    assert!(
        settle(2026, 7).await.is_none_or(|p| p.is_zero()),
        "a breach cured in June is not charged in July"
    );
}

/// The §52 claim rides the settlement CloudEvent, and its name says it is the
/// **running total**.
///
/// §52 Abs. 2 charges per Kilowatt and Kalendermonat, so the figure on a receipt
/// grows while the breach subsists and a later one supersedes the earlier. A
/// consumer that summed twelve monthly events would charge the year twelve times
/// over, which is why the field is `pflichtzahlung_kumuliert_eur` and not
/// `pflichtzahlung_eur`.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_sect52_claim_reaches_the_cloudevent_as_a_running_total() {
    use rust_decimal::dec;
    let (pool, _pg) = test_pool().await;
    sqlx::query(
        "INSERT INTO eeg_anlagen
           (tr_id, tenant, malo_id, eeg_gesetz, inbetriebnahme, leistung_kwp,
            erzeugungsart, verguetungssatz_ct, settlement_model, foerderendedatum,
            sect9_fernsteuerbarkeit, mastr_registriert, einspeiser_id)
         VALUES ('TR-CE52', $1, '51238696781', 2023, '2024-06-01', 100,
                 'SOLAR_FREIFLAECHE', 8.11, 'VERGUETUNG', '2044-12-31',
                 true, true, 'EB-1')",
    )
    .bind(TENANT)
    .execute(&pool)
    .await
    .expect("seed");
    let mut conn = pool.acquire().await.expect("conn");
    einsd::pg::open_pflichtverstoss(
        &mut conn,
        TENANT,
        "TR-CE52",
        eeg_billing::SanktionsTyp::IMssAnforderungNichtErfuellt,
        time::macros::date!(2026 - 04 - 01),
        false,
        None,
    )
    .await
    .expect("record");

    let anlage = einsd::pg::fetch_anlage(&pool, TENANT, "TR-CE52")
        .await
        .expect("fetch")
        .expect("plant exists");
    let input = einsd::pg::build_settle_input(
        TENANT,
        &anlage,
        &regelbesteuert(),
        2026,
        6,
        einsd::pg::SettleOverrides {
            einspeisemenge_kwh: Some(dec!(1000)),
            ..Default::default()
        },
    );
    let mut tx = pool.begin().await.expect("begin");
    let res = einsd::pg::run_settlement(&mut tx, input.expect("build settle input"))
        .await
        .expect("settle");
    tx.commit().await.expect("commit");

    // April, May, June at 10 EUR/kW on 100 kW.
    assert_eq!(res.pflichtzahlung_kumuliert_eur, Some(dec!(3000)));
    assert_eq!(
        res.settlement_eur,
        Some(dec!(81.10)),
        "the Vergütung is untouched — §52 Abs. 6 Aufrechnung is the ledger's call"
    );
}

/// The receipt states the running § 52 claim, so a month owes only what it
/// adds. A breach running April–June on 100 kW adds 1 000 EUR a month; with the
/// § 52 Abs. 6 Satz 2 set-off elected each increment is netted once against the
/// month's § 19 Abs. 1 claim, what the claim does not cover stays owed, and the
/// sum set off and owed is the claim. Without the election the payout is whole
/// and the increment is owed apart from it (Abs. 6 Satz 1).
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_running_sect52_claim_is_set_off_one_month_at_a_time() {
    use rust_decimal::{Decimal, dec};
    let (pool, _pg) = test_pool().await;
    for tr_id in ["TR-AUF", "TR-GES"] {
        sqlx::query(
            "INSERT INTO eeg_anlagen
               (tr_id, tenant, malo_id, eeg_gesetz, inbetriebnahme, leistung_kwp,
                erzeugungsart, verguetungssatz_ct, settlement_model, foerderendedatum,
                sect9_fernsteuerbarkeit, mastr_registriert, einspeiser_id)
             VALUES ($2, $1, '51238696781', 2023, '2024-06-01', 100,
                     'SOLAR_FREIFLAECHE', 8.11, 'VERGUETUNG', '2044-12-31',
                     true, true, 'EB-1')",
        )
        .bind(TENANT)
        .bind(tr_id)
        .execute(&pool)
        .await
        .expect("seed");
        let mut conn = pool.acquire().await.expect("conn");
        einsd::pg::open_pflichtverstoss(
            &mut conn,
            TENANT,
            tr_id,
            eeg_billing::SanktionsTyp::IMssAnforderungNichtErfuellt,
            time::macros::date!(2026 - 04 - 01),
            false,
            None,
        )
        .await
        .expect("record");
    }
    let settle = |tr_id: &'static str, month: i16, kwh: Decimal, aufrechnen: bool| {
        let pool = pool.clone();
        async move {
            let anlage = einsd::pg::fetch_anlage(&pool, TENANT, tr_id)
                .await
                .expect("fetch")
                .expect("plant");
            let input = einsd::pg::build_settle_input(
                TENANT,
                &anlage,
                &regelbesteuert(),
                2026,
                month,
                einsd::pg::SettleOverrides {
                    einspeisemenge_kwh: Some(kwh),
                    sect52_aufrechnen: aufrechnen,
                    ..Default::default()
                },
            )
            .expect("input");
            let mut tx = pool.begin().await.expect("begin");
            let res = einsd::pg::run_settlement(&mut tx, input)
                .await
                .expect("settle");
            tx.commit().await.expect("commit");
            res
        }
    };

    // 20 000 kWh × 8,11 ct = 1 622 EUR covers April's 1 000 EUR increment.
    let april = settle("TR-AUF", 4, dec!(20000), true).await;
    let s = april.sect52.expect("a claim runs");
    assert_eq!(
        (s.monat_eur, s.aufgerechnet_eur, s.rest_eur),
        (dec!(1000), dec!(1000), dec!(0))
    );
    assert_eq!(
        april.settlement_eur,
        Some(dec!(1622.00)),
        "the § 19 claim is stated whole"
    );
    // A re-settle of April reaches the same increment, not a second one.
    let again = settle("TR-AUF", 4, dec!(20000), true)
        .await
        .sect52
        .expect("claim");
    assert_eq!(again.monat_eur, dec!(1000));
    // May: 5 000 kWh = 405,50 EUR covers part of the increment.
    let may = settle("TR-AUF", 5, dec!(5000), true)
        .await
        .sect52
        .expect("claim");
    assert_eq!(may.anspruch_kumuliert_eur, dec!(2000));
    assert_eq!(
        (may.monat_eur, may.aufgerechnet_eur, may.rest_eur),
        (dec!(1000), dec!(405.50), dec!(594.50))
    );
    let june = settle("TR-AUF", 6, dec!(20000), true)
        .await
        .sect52
        .expect("claim");
    assert_eq!(june.monat_eur, dec!(1000));
    let (netted, owed): (Decimal, Decimal) = sqlx::query_as(
        "SELECT sum(aufgerechnet_eur), sum(rest_eur) FROM eeg_sect52_monate WHERE tr_id = 'TR-AUF'",
    )
    .fetch_one(&pool)
    .await
    .expect("sum");
    assert_eq!(
        netted + owed,
        dec!(3000),
        "the months add up to the claim, once"
    );

    // Without the election nothing is set off.
    let gesondert = settle("TR-GES", 4, dec!(20000), false).await;
    let s = gesondert.sect52.expect("claim");
    assert_eq!((s.aufgerechnet_eur, s.rest_eur), (dec!(0), dec!(1000)));
    assert_eq!(gesondert.settlement_eur, Some(dec!(1622.00)));
}

/// §52 Abs. 3 Satz 1 Nr. 1 names **Nummern 1, 3, 4 and 11** and no others, so a
/// cure does not reduce every breach.
///
/// Nr. 8 (§21b Abs. 3, no viertelstündliche Messung) is the counter-example: it
/// can be cured, the register records that it was, and the charge stays at
/// 10 EUR/kW. Reading Abs. 3 as a general „fixed it, pay less" rule would
/// undercharge four fifths of it.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_cure_reduces_only_the_four_nummern_abs3_names() {
    use rust_decimal::dec;
    let (pool, _pg) = test_pool().await;
    sqlx::query(
        "INSERT INTO eeg_anlagen
           (tr_id, tenant, malo_id, eeg_gesetz, inbetriebnahme, leistung_kwp,
            erzeugungsart, verguetungssatz_ct, settlement_model, foerderendedatum,
            sect9_fernsteuerbarkeit, mastr_registriert, einspeiser_id)
         VALUES ('TR-ABS3', $1, '51238696781', 2023, '2024-06-01', 100,
                 'SOLAR_FREIFLAECHE', 8.11, 'VERGUETUNG', '2044-12-31',
                 true, true, 'EB-1')",
    )
    .bind(TENANT)
    .execute(&pool)
    .await
    .expect("seed");

    let mut conn = pool.acquire().await.expect("conn");
    einsd::pg::open_pflichtverstoss(
        &mut conn,
        TENANT,
        "TR-ABS3",
        eeg_billing::SanktionsTyp::VeraeusserungsformNachweispflichtVerletzt,
        time::macros::date!(2026 - 04 - 01),
        false,
        Some("Ist-Einspeisung nicht viertelstündlich gemessen"),
    )
    .await
    .expect("record");
    einsd::pg::close_pflichtverstoss(
        &mut conn,
        TENANT,
        "TR-ABS3",
        eeg_billing::SanktionsTyp::VeraeusserungsformNachweispflichtVerletzt,
        time::macros::date!(2026 - 06 - 10),
    )
    .await
    .expect("cure")
    .expect("a breach was open");

    let anlage = einsd::pg::fetch_anlage(&pool, TENANT, "TR-ABS3")
        .await
        .expect("fetch")
        .expect("plant exists");
    let input = einsd::pg::build_settle_input(
        TENANT,
        &anlage,
        &regelbesteuert(),
        2026,
        6,
        einsd::pg::SettleOverrides {
            einspeisemenge_kwh: Some(dec!(1000)),
            ..Default::default()
        },
    );
    let mut tx = pool.begin().await.expect("begin");
    einsd::pg::run_settlement(&mut tx, input.expect("build settle input"))
        .await
        .expect("settle");
    tx.commit().await.expect("commit");

    let pflicht: Option<rust_decimal::Decimal> = sqlx::query_scalar(
        "SELECT pflichtzahlung_eur FROM settlement_receipts WHERE tr_id = 'TR-ABS3'",
    )
    .fetch_one(&pool)
    .await
    .expect("read receipt");
    // April, May, June — three months, still at the full rate.
    assert_eq!(
        pflicht,
        Some(dec!(3000)),
        "Nr. 8 is not on the §52 Abs. 3 Satz 1 Nr. 1 list, so the cure does not reduce it"
    );
}

/// § 52 Abs. 1 Nr. 4 EEG 2023 charges a breach of **§ 10b**, not the size of the
/// plant.
///
/// § 10b Abs. 1 binds the operator of a plant over 25 kW **that direct-markets**
/// to fit the Abruf- und Fernsteuereinrichtung and grant the
/// Direktvermarktungsunternehmen the authority to use it. Two things follow, and
/// this pins both — „over 100 kW on an Einspeisevergütung model" is a different
/// statute and not a Pflichtverstoß at all:
///
/// 1. A plant over 100 kW left on `VERGUETUNG` owes **nothing**. It has no
///    § 21 Abs. 1 Satz 1 Nr. 1 claim, so it is unpaid (`kein_anspruch`), and
///    charging it 10 €/kW/Monat on top would be 2 500 € a month for a fact the
///    EEG does not contain.
/// 2. A plant in Direktvermarktung with a recorded § 10b breach does owe it.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn sect52_nr4_charges_a_sect10b_breach_not_a_plant_over_100_kw() {
    use rust_decimal::dec;
    let (pool, _pg) = test_pool().await;
    sqlx::query(
        "INSERT INTO eeg_anlagen
           (tr_id, tenant, malo_id, eeg_gesetz, inbetriebnahme, leistung_kwp,
            erzeugungsart, verguetungssatz_ct, settlement_model, direktverm_aw_ct,
            foerderendedatum, sect9_fernsteuerbarkeit, einspeiser_id)
         VALUES
           ('TR-10B-VERG', $1, '51238696781', 2023, '2024-06-01', 250,
            'SOLAR_FREIFLAECHE', 8.11, 'VERGUETUNG', NULL,
            '2044-12-31', true, 'EB-1'),
           ('TR-10B-DV',   $1, '51238696781', 2023, '2024-06-01', 250,
            'SOLAR_FREIFLAECHE', 8.11, 'DIREKTVERMARKTUNG', 8.11,
            '2044-12-31', true, 'EB-1')",
    )
    .bind(TENANT)
    .execute(&pool)
    .await
    .expect("seed");

    // The § 10b breach is a **finding**, not a plant column: § 10b Abs. 5 leaves
    // the Nachweis to the Netzbetreiber and the Direktvermarktungsunternehmen,
    // so it is filed in the register. Filed against both plants on purpose —
    // only the one that actually direct-markets can breach it.
    for tr_id in ["TR-10B-VERG", "TR-10B-DV"] {
        let mut conn = pool.acquire().await.expect("conn");
        einsd::pg::open_pflichtverstoss(
            &mut conn,
            TENANT,
            tr_id,
            eeg_billing::SanktionsTyp::Sect10bVorgabenVerletzt,
            time::macros::date!(2026 - 01 - 01),
            false,
            Some("Fernsteuerbarkeit vom Direktvermarkter nicht nachgewiesen"),
        )
        .await
        .expect("record the §10b breach");
    }

    let settle = |tr_id: &'static str| {
        let pool = pool.clone();
        async move {
            let anlage = einsd::pg::fetch_anlage(&pool, TENANT, tr_id)
                .await
                .expect("fetch")
                .expect("plant exists");
            let input = einsd::pg::build_settle_input(
                TENANT,
                &anlage,
                &regelbesteuert(),
                2026,
                6,
                einsd::pg::SettleOverrides {
                    einspeisemenge_kwh: Some(dec!(1000)),
                    jahresmarktwert_ct_kwh: Some(dec!(0)),
                    ..Default::default()
                },
            );
            let mut tx = pool.begin().await.expect("begin");
            let res = einsd::pg::run_settlement(&mut tx, input.expect("build settle input"))
                .await
                .expect("settle");
            tx.commit().await.expect("commit");
            res
        }
    };

    let unpaid = settle("TR-10B-VERG").await;
    assert_eq!(
        unpaid.status, "kein_anspruch",
        "§21 Abs. 1 Satz 1 Nr. 1: 250 kW is over the ceiling"
    );
    assert_eq!(unpaid.settlement_eur, Some(dec!(0)));
    let pflicht: Option<rust_decimal::Decimal> = sqlx::query_scalar(
        "SELECT pflichtzahlung_eur FROM settlement_receipts WHERE tr_id = 'TR-10B-VERG'",
    )
    .fetch_one(&pool)
    .await
    .expect("read receipt");
    assert!(
        pflicht.is_none_or(|p| p.is_zero()),
        "a plant on the Einspeisevergütung cannot breach §10b even with a record filed \
         against it, got {pflicht:?}"
    );

    settle("TR-10B-DV").await;
    let pflicht: Option<rust_decimal::Decimal> = sqlx::query_scalar(
        "SELECT pflichtzahlung_eur FROM settlement_receipts WHERE tr_id = 'TR-10B-DV'",
    )
    .fetch_one(&pool)
    .await
    .expect("read receipt");
    assert!(
        pflicht.is_some_and(|p| p > dec!(0)),
        "a direct-marketing plant with a recorded §10b breach owes Nr. 4, got {pflicht:?}"
    );
}

/// §36e / §37e / §39e EEG 2023 — a lapsed Zuschlag stops the settlement.
///
/// The expiry is derived from `zuschlag_erloeschen_datum` against the billing
/// period rather than stored as a flag: a flag needs a worker to set it, and a
/// branch waiting on one nothing writes is a branch that never runs.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_lapsed_zuschlag_stops_the_settlement_on_its_date() {
    use rust_decimal::dec;
    let (pool, _pg) = test_pool().await;
    sqlx::query(
        "INSERT INTO eeg_anlagen
           (tr_id, tenant, malo_id, eeg_gesetz, inbetriebnahme, leistung_kwp,
            erzeugungsart, verguetungssatz_ct, settlement_model, foerderendedatum,
            sect9_fernsteuerbarkeit, ausschreibungs_zuschlag_id, direktverm_aw_ct,
            gebotstermin, zuschlag_erloeschen_datum, einspeiser_id)
         VALUES ('TR-ZUSCHLAG', $1, '51238696781', 2023, '2024-06-01', 2000,
                 'SOLAR_FREIFLAECHE', 0, 'AUSSCHREIBUNG', '2044-12-31',
                 true, 'BNETZA-2024-0815', 7.00, '2024-01-01',
                 '2026-07-01', 'EB-1')",
    )
    .bind(TENANT)
    .execute(&pool)
    .await
    .expect("seed");

    let settle = |month: i16| {
        let pool = pool.clone();
        async move {
            let anlage = einsd::pg::fetch_anlage(&pool, TENANT, "TR-ZUSCHLAG")
                .await
                .expect("fetch")
                .expect("plant exists");
            let input = einsd::pg::build_settle_input(
                TENANT,
                &anlage,
                &regelbesteuert(),
                2026,
                month,
                einsd::pg::SettleOverrides {
                    einspeisemenge_kwh: Some(dec!(100000)),
                    jahresmarktwert_ct_kwh: Some(dec!(4.00)),
                    ..Default::default()
                },
            );
            let mut tx = pool.begin().await.expect("begin");
            let res = einsd::pg::run_settlement(&mut tx, input.expect("build settle input"))
                .await
                .expect("settle");
            tx.commit().await.expect("commit");
            res
        }
    };

    // June — the award still stands, so the Marktprämie is paid.
    let juni = settle(6).await;
    assert_eq!(juni.status, "calculated");
    assert!(juni.settlement_eur.is_some_and(|e| e > dec!(0)));

    // July — the award has lapsed; nothing is settled and no Gutschrift is issued.
    let juli = settle(7).await;
    assert_eq!(juli.status, "foerderung_beendet");
    assert_eq!(juli.settlement_eur, Some(dec!(0)));
    assert_eq!(juli.gutschrift_nummer, None);
}

/// §51 Abs. 3 EEG — an Ausfallvergütung claim falls 5 % per calendar day of an
/// unreported negative-price period.
///
/// The operator must report, with the §71 Abs. 1 Nr. 1 data, what it fed in while
/// the Spotmarktpreis was continuously negative. Where nothing establishes that
/// quantity, the month's claim is cut per day such a period touched. A figure
/// derived from the NB's own metering counts as established.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn an_unreported_negative_period_cuts_the_ausfallverguetung() {
    use rust_decimal::dec;
    let (pool, _pg) = test_pool().await;
    sqlx::query(
        "INSERT INTO eeg_anlagen
           (tr_id, tenant, malo_id, eeg_gesetz, inbetriebnahme, leistung_kwp,
            erzeugungsart, verguetungssatz_ct, settlement_model, foerderendedatum,
            sect9_fernsteuerbarkeit, einspeiser_id)
         VALUES ('TR-513', $1, '51238696781', 2023, '2024-06-01', 500,
                 'SOLAR_FREIFLAECHE', 10.00, 'AUSFALLVERGUETUNG', '2044-12-31',
                 true, 'EB-1')",
    )
    .bind(TENANT)
    .execute(&pool)
    .await
    .expect("seed");

    // Two calendar days (Berlin) carry a negative quarter-hour.
    let prices: Vec<einsd::pg::SpotPrice> = ["2026-06-10T12:00:00Z", "2026-06-11T12:00:00Z"]
        .iter()
        .map(|t| einsd::pg::SpotPrice {
            delivery_start: time::OffsetDateTime::parse(
                t,
                &time::format_description::well_known::Rfc3339,
            )
            .expect("parse"),
            resolution_min: 15,
            price_ct_kwh: dec!(-1.5),
        })
        .collect();
    einsd::pg::upsert_spot_prices(&pool, &prices, "test")
        .await
        .expect("load prices");

    let from = time::macros::datetime!(2026-05-31 22:00 UTC);
    let to = time::macros::datetime!(2026-06-30 22:00 UTC);
    let tage = einsd::pg::negative_price_calendar_days(&pool, from, to)
        .await
        .expect("count days");
    assert_eq!(tage, 2, "two calendar days carry a negative price");

    let anlage = einsd::pg::fetch_anlage(&pool, TENANT, "TR-513")
        .await
        .expect("fetch")
        .expect("plant exists");
    let input = einsd::pg::build_settle_input(
        TENANT,
        &anlage,
        &regelbesteuert(),
        2026,
        6,
        einsd::pg::SettleOverrides {
            einspeisemenge_kwh: Some(dec!(1000)),
            sect51_abs3_unreported_days: tage,
            ..Default::default()
        },
    );
    let mut tx = pool.begin().await.expect("begin");
    let res = einsd::pg::run_settlement(&mut tx, input.expect("build settle input"))
        .await
        .expect("settle");
    tx.commit().await.expect("commit");

    // §53 Abs. 3 first: 10,00 ct − 20 % = 8,00 ct → 80,00 EUR.
    // §51 Abs. 3 then: two days → −10 % → 72,00 EUR.
    assert_eq!(res.settlement_eur, Some(dec!(72.00)));
}

/// A registration the settlement could not honestly act on is refused.
///
/// The worst of them was a Marktprämie model with no anzulegender Wert: the
/// formula is `max(0, AW − Marktwert)`, so every month settled to EUR 0 with
/// status `calculated` and emitted a payout CloudEvent for that amount —
/// indistinguishable downstream from a month in which nothing was owed.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn an_unsettleable_registration_is_refused_with_the_field_named() {
    let (pool, _pg) = test_pool().await;
    let app = test_router(pool.clone());

    let cases: [(&str, serde_json::Value, &str); 6] = [
        (
            "unqualified contract",
            serde_json::json!({"feed_in_contract":"GEN-1"}),
            "feed_in_contract",
        ),
        (
            "Direktvermarktung without an AW",
            serde_json::json!({ "settlement_model": "DIREKTVERMARKTUNG" }),
            "direktverm_aw_ct",
        ),
        (
            "zero capacity",
            serde_json::json!({ "leistung_kwp": "0" }),
            "leistung_kwp",
        ),
        (
            "Mieterstrom without its Zuschlag",
            serde_json::json!({ "settlement_model": "MIETERSTROM" }),
            "mieter_zuschlag_ct",
        ),
        (
            // Complete as a KWK registration, so the statute-coherence check is
            // the one that has to catch it rather than a missing field.
            "a solar plant on the KWKG model",
            serde_json::json!({
                "settlement_model": "KWKG_ZUSCHLAG",
                "kwk_anlagenart": "NEU",
            }),
            "disagree",
        ),
        (
            "an EEG plant marked as KWKG",
            serde_json::json!({ "eeg_gesetz": 0 }),
            "eeg_gesetz",
        ),
    ];

    for (name, patch, expected) in cases {
        let mut body = anlage_json("P-INVALID");
        for (k, v) in patch.as_object().expect("patch is an object") {
            body[k] = v.clone();
        }
        let (status, resp) = post_json(&app, "/api/v1/anlagen", body).await;
        assert_eq!(
            status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{name} must be refused, got {status}: {resp}"
        );
        assert!(
            resp.contains(expected),
            "{name}: the message must name `{expected}`, got {resp}"
        );
    }

    // Nothing was stored by any of them.
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM eeg_anlagen WHERE tr_id = 'P-INVALID'")
        .fetch_one(&pool)
        .await
        .expect("count");
    assert_eq!(n, 0);
}

/// The annual statement must equal what was actually paid.
///
/// It summed only the non-correction receipts, on the reasoning that a correction
/// must not be *added* to its month. True — but a correction does not supersede
/// its original in place either: it is a separate row and the original stays
/// exactly as it was. The statement therefore reported the superseded amounts,
/// and the one artifact whose stated purpose is to agree with the receipts
/// disagreed with precisely the ones that were paid.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_annual_statement_follows_the_corrections() {
    use rust_decimal::dec;
    let (pool, _pg) = test_pool().await;
    // Commissioned in November, so only November and December are owed.
    sqlx::query(
        "INSERT INTO eeg_anlagen
           (tr_id, tenant, malo_id, eeg_gesetz, inbetriebnahme, leistung_kwp,
            erzeugungsart, verguetungssatz_ct, settlement_model, foerderendedatum,
            sect9_begrenzung_60, einspeiser_id)
         VALUES ('TR-JA', $1, '51238696781', 2023, '2026-11-01', 9.5,
                 'SOLAR_AUFDACH', 10.00, 'VERGUETUNG', '2046-12-31', true, 'EB-1')",
    )
    .bind(TENANT)
    .execute(&pool)
    .await
    .expect("seed");

    let settle = |month: i16, kwh: rust_decimal::Decimal, korrektur: bool| {
        let pool = pool.clone();
        async move {
            let anlage = einsd::pg::fetch_anlage(&pool, TENANT, "TR-JA")
                .await
                .expect("fetch")
                .expect("plant exists");
            let input = einsd::pg::build_settle_input(
                TENANT,
                &anlage,
                &regelbesteuert(),
                2026,
                month,
                einsd::pg::SettleOverrides {
                    einspeisemenge_kwh: Some(kwh),
                    correction: korrektur.then(|| einsd::pg::Korrektur {
                        original_id: None,
                        reason: eeg_billing::scheme::CorrectionReason::MeterDataCorrected,
                        detail: Some("Ersatzwert ersetzt".to_owned()),
                    }),
                    ..Default::default()
                },
            );
            let mut tx = pool.begin().await.expect("begin");
            einsd::pg::run_settlement(&mut tx, input.expect("build settle input"))
                .await
                .expect("settle");
            tx.commit().await.expect("commit");
        }
    };

    settle(11, dec!(1000), false).await; // 100,00 EUR
    settle(12, dec!(1000), false).await; // 100,00 EUR
    settle(11, dec!(1200), true).await; // corrected to 120,00 EUR

    let ja = einsd::pg::run_jahresabrechnung(&pool, TENANT, "TR-JA", 2026)
        .await
        .expect("statement");

    assert_eq!(
        ja.settlement_eur,
        dec!(220.00),
        "November must contribute its corrected 120,00 EUR, not the superseded 100,00"
    );
    assert_eq!(ja.einspeisemenge_kwh, dec!(2200));
    assert_eq!(ja.correction_count, 1);
    assert_eq!(ja.months_settled, 2);

    // A plant commissioned in November is not missing January through October.
    assert!(
        ja.missing_months.is_empty(),
        "only entitled months can be missing, got {:?}",
        ja.missing_months
    );
    assert_eq!(
        ja.status, "endgueltig",
        "both entitled months are settled, so the year is final"
    );
}

/// A corrected-away KWKG month has to give the Vollbenutzungsstunden back.
///
/// The cumulative `kwk_strom_kwh_gesamt` is what §8 KWKG measures the 30 000
/// Vollbenutzungsstunden against, so kWh a correction removed must leave it again.
/// The accrual has to be guarded on the *delta*: guarding on the period's new
/// contribution drops the negative delta of a month corrected to zero, leaving the
/// counter burning kWh the plant was never paid for.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_corrected_away_kwkg_month_releases_the_counter() {
    use rust_decimal::dec;
    let (pool, _pg) = test_pool().await;
    seed_plant(
        &pool,
        "TR-KWK",
        TENANT,
        ", kwk_foerderdauer_h, verguetungsform",
        ", 30000, 'KWK_ZUSCHLAG'",
    )
    .await;
    sqlx::query(
        "UPDATE eeg_anlagen
            SET erzeugungsart = 'KWKG', settlement_model = 'KWKG_ZUSCHLAG', eeg_gesetz = 0
          WHERE tr_id = 'TR-KWK'",
    )
    .execute(&pool)
    .await
    .expect("make it a KWKG plant");

    let settle = |kwh: rust_decimal::Decimal| {
        let pool = pool.clone();
        async move {
            let anlage = einsd::pg::fetch_anlage(&pool, TENANT, "TR-KWK")
                .await
                .expect("fetch")
                .expect("plant exists");
            let input = einsd::pg::build_settle_input(
                TENANT,
                &anlage,
                &regelbesteuert(),
                2026,
                6,
                einsd::pg::SettleOverrides {
                    einspeisemenge_kwh: Some(kwh),
                    ..Default::default()
                },
            );
            let mut tx = pool.begin().await.expect("begin");
            let res = einsd::pg::run_settlement(&mut tx, input.expect("build settle input"))
                .await
                .expect("settle");
            tx.commit().await.expect("commit");
            res
        }
    };

    let counter = || {
        let pool = pool.clone();
        async move {
            sqlx::query_scalar::<_, Option<rust_decimal::Decimal>>(
                "SELECT kwk_strom_kwh_gesamt FROM eeg_anlagen WHERE tr_id = 'TR-KWK'",
            )
            .fetch_one(&pool)
            .await
            .expect("read counter")
            .unwrap_or_default()
        }
    };

    // Every quantity here stays under the § 8 Abs. 4 KWKG Jahreskontingent —
    // for this 9,5 kW plant in 2026 that is 9,5 × 3 300 h = 31 350 kWh — so the
    // annual cap cannot clip a month and confound what this test is about. The
    // cap has its own tests; this one is only about the release.
    settle(dec!(20000)).await;
    assert_eq!(counter().await, dec!(20000));

    // A correction that lowers the month gives the difference back.
    settle(dec!(8000)).await;
    assert_eq!(counter().await, dec!(8000), "a lowered month must release");

    // And one that removes the month entirely releases all of it — this is the
    // case the `period.kwk_kwh > 0` guard silently dropped.
    settle(dec!(0)).await;
    assert_eq!(
        counter().await,
        dec!(0),
        "a month corrected away must not keep burning the §8 KWKG limit"
    );
}

/// **§ 7 Abs. 1 and Abs. 2 KWKG are different claims, and neither is a default.**
///
/// Abs. 1 prices KWK-Strom „der in ein Netz der allgemeinen Versorgung
/// eingespeist wird" at 8 down to 3,4 ct; Abs. 2 prices KWK-Strom that is not at
/// 5,41 down to 1 ct, and which Nummer of § 6 Abs. 3 opens the claim decides
/// which of its three ladders applies. Assuming Abs. 1 where the register does
/// not say pays a plant up to eight times the figure its own Absatz gives it.
///
/// The § 7 computation also has to reach a plant that carries a stored rate.
/// Only a KWKAusV award — a figure the plant won, named by its
/// `ausschreibungs_zuschlag_id` — displaces the ladder.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_kwk_verwendung_decides_the_sect7_ladder() {
    use rust_decimal::dec;
    let (pool, _pg) = test_pool().await;
    seed_plant(
        &pool,
        "TR-KWKV",
        TENANT,
        ", kwk_foerderdauer_h, kwk_anlagenart, verguetungsform",
        ", 30000, 'NEU', 'KWK_ZUSCHLAG'",
    )
    .await;
    // 200 kW spans the first three bands of both ladders, so the two disagree.
    sqlx::query(
        "UPDATE eeg_anlagen
            SET erzeugungsart = 'KWKG', settlement_model = 'KWKG_ZUSCHLAG', eeg_gesetz = 0,
                leistung_kwp = 200, verguetungssatz_ct = 0
          WHERE tr_id = 'TR-KWKV'",
    )
    .execute(&pool)
    .await
    .expect("make it a 200 kW KWKG plant");

    // 1 000 kWh a month, so the settled EUR is the ct/kWh rate times ten.
    let settle = || {
        let pool = pool.clone();
        async move {
            let anlage = einsd::pg::fetch_anlage(&pool, TENANT, "TR-KWKV")
                .await
                .expect("fetch")
                .expect("plant exists");
            let input = einsd::pg::build_settle_input(
                TENANT,
                &anlage,
                &regelbesteuert(),
                2026,
                6,
                einsd::pg::SettleOverrides {
                    einspeisemenge_kwh: Some(dec!(1000)),
                    ..Default::default()
                },
            )
            .expect("build settle input");
            let mut tx = pool.begin().await.expect("begin");
            let res = einsd::pg::run_settlement(&mut tx, input).await;
            match res {
                Ok(r) => {
                    tx.commit().await.expect("commit");
                    Ok(r.settlement_eur)
                }
                Err(e) => {
                    tx.rollback().await.expect("rollback");
                    Err(format!("{e:#}"))
                }
            }
        }
    };
    let set_verwendung = |v: Option<&'static str>| {
        let pool = pool.clone();
        async move {
            sqlx::query("UPDATE eeg_anlagen SET kwk_verwendung = $1 WHERE tr_id = 'TR-KWKV'")
                .bind(v)
                .execute(&pool)
                .await
                .expect("set kwk_verwendung");
        }
    };

    // With no Verwendung and no stored rate there is nothing to settle on, and
    // the refusal names the column rather than paying 0 ct/kWh in silence.
    let msg = settle().await.expect_err("an unpriceable plant is refused");
    assert!(msg.contains("kwk_verwendung"), "{msg}");

    // § 7 Abs. 1: 50×8 + 50×6 + 100×5 over 200 kW = 6 ct → 60.00 EUR.
    set_verwendung(Some("NETZ_DER_ALLGEMEINEN_VERSORGUNG")).await;
    assert_eq!(settle().await.expect("prices"), Some(dec!(60.00)));

    // § 7 Abs. 2 Nr. 2: 50×4 + 50×3 + 100×2 over 200 kW = 2,75 ct → 27.50 EUR,
    // less than half the Abs. 1 figure for the same plant.
    set_verwendung(Some("NICHT_EINGESPEIST_KUNDENANLAGE")).await;
    assert_eq!(settle().await.expect("prices"), Some(dec!(27.50)));

    // A rate stored on the plant row does not displace the ladder.
    sqlx::query("UPDATE eeg_anlagen SET verguetungssatz_ct = 3.00 WHERE tr_id = 'TR-KWKV'")
        .execute(&pool)
        .await
        .expect("store a rate");
    assert_eq!(settle().await.expect("prices"), Some(dec!(27.50)));

    // A KWKAusV award does: it is a figure the plant won, not a § 7 value.
    sqlx::query(
        "UPDATE eeg_anlagen
            SET ausschreibungs_zuschlag_id = 'KWKAusV-2026-1', zuschlagswert_ct = 5.50
          WHERE tr_id = 'TR-KWKV'",
    )
    .execute(&pool)
    .await
    .expect("record the award");
    assert_eq!(settle().await.expect("prices"), Some(dec!(55.00)));
}

/// Two overlapping settlements of the same plant must not each spend the same
/// remaining §8 KWKG contingent.
///
/// The cumulative counters — `kwk_strom_kwh_gesamt` (§8 KWKG Vollbenutzungs-
/// stunden), `biogas_quota_kwh_ytd` (§44b) and `negative_price_qh_gesamt` (§51a)
/// — are read from the plant row and *also* written from it, so they must be
/// re-read inside the settling transaction. Computed from a snapshot taken
/// outside it, two overlapping runs spend the same remaining contingent twice.
///
/// The receipt upsert only serialises runs for the *same* month; a catch-up
/// sweep, a correction and an operator re-settle all overlap across months.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn overlapping_settlements_cannot_overspend_the_kwkg_contingent() {
    use rust_decimal::dec;
    let (pool, _pg) = test_pool().await;
    seed_plant(
        &pool,
        "TR-RACE",
        TENANT,
        ", kwk_foerderdauer_h, verguetungsform",
        ", 30000, 'KWK_ZUSCHLAG'",
    )
    .await;
    // 30 000 h × 9,5 kW = 285 000 kWh; 280 000 already paid leaves 5 000.
    sqlx::query(
        "UPDATE eeg_anlagen
            SET erzeugungsart = 'KWKG', settlement_model = 'KWKG_ZUSCHLAG', eeg_gesetz = 0,
                kwk_strom_kwh_gesamt = 280000
          WHERE tr_id = 'TR-RACE'",
    )
    .execute(&pool)
    .await
    .expect("make it a KWKG plant near its limit");

    // Both runs take their snapshot of the plant before either commits — the
    // interleaving any two overlapping settlements produce.
    let snapshot_a = einsd::pg::fetch_anlage(&pool, TENANT, "TR-RACE")
        .await
        .expect("fetch")
        .expect("plant exists");
    let snapshot_b = einsd::pg::fetch_anlage(&pool, TENANT, "TR-RACE")
        .await
        .expect("fetch")
        .expect("plant exists");

    let settle = |anlage: einsd::pg::AnlageRow, month: i16| {
        let pool = pool.clone();
        async move {
            let input = einsd::pg::build_settle_input(
                TENANT,
                &anlage,
                &regelbesteuert(),
                2026,
                month,
                einsd::pg::SettleOverrides {
                    einspeisemenge_kwh: Some(dec!(4000)),
                    ..Default::default()
                },
            );
            let mut tx = pool.begin().await.expect("begin");
            let res = einsd::pg::run_settlement(&mut tx, input.expect("build settle input"))
                .await
                .expect("settle");
            tx.commit().await.expect("commit");
            res
        }
    };

    let first = settle(snapshot_a, 5).await;
    let second = settle(snapshot_b, 6).await;

    let paid: rust_decimal::Decimal = first.einspeisemenge_kwh.unwrap_or_default()
        + second.einspeisemenge_kwh.unwrap_or_default();
    assert_eq!(
        paid,
        dec!(5000),
        "only the 5 000 kWh left under the §8 KWKG limit may be settled, got {paid}"
    );

    let counter: rust_decimal::Decimal = sqlx::query_scalar::<_, Option<rust_decimal::Decimal>>(
        "SELECT kwk_strom_kwh_gesamt FROM eeg_anlagen WHERE tr_id = 'TR-RACE'",
    )
    .fetch_one(&pool)
    .await
    .expect("read counter")
    .unwrap_or_default();
    assert_eq!(
        counter,
        dec!(285000),
        "the cumulative counter must not exceed the statutory maximum"
    );
}

/// A correction overwrites nothing, so it must not append a snapshot of a
/// receipt that is still there.
///
/// `settlement_receipt_history` exists because a re-settle of a month overwrites
/// the initial receipt in place. A **correction** is a separate row — the
/// original stays live in `settlement_receipts` — so snapshotting it copies a
/// row nobody is about to lose. `ON CONFLICT DO NOTHING` does not dedupe them
/// either: the table's only unique key is its own surrogate `id`. Three
/// corrections therefore left three identical snapshots of one untouched
/// receipt in the § 147 AO / GoBD trail.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn corrections_do_not_duplicate_the_untouched_original_in_the_audit_trail() {
    use rust_decimal::dec;
    let (pool, _pg) = test_pool().await;
    seed_plant(&pool, "TR-HIST", TENANT, "", "").await;

    let settle = |kwh: rust_decimal::Decimal, correction: bool| {
        let pool = pool.clone();
        async move {
            let anlage = einsd::pg::fetch_anlage(&pool, TENANT, "TR-HIST")
                .await
                .expect("fetch")
                .expect("plant exists");
            let korrektur = correction.then_some(einsd::pg::Korrektur {
                original_id: None,
                reason: eeg_billing::scheme::CorrectionReason::MeterDataCorrected,
                detail: None,
            });
            let input = einsd::pg::build_settle_input(
                TENANT,
                &anlage,
                &regelbesteuert(),
                2026,
                6,
                einsd::pg::SettleOverrides {
                    einspeisemenge_kwh: Some(kwh),
                    correction: korrektur,
                    ..Default::default()
                },
            );
            let mut tx = pool.begin().await.expect("begin");
            let res = einsd::pg::run_settlement(&mut tx, input.expect("build settle input"))
                .await
                .expect("settle");
            tx.commit().await.expect("commit");
            res
        }
    };

    let history = || {
        let pool = pool.clone();
        async move {
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM settlement_receipt_history WHERE tr_id = 'TR-HIST'",
            )
            .fetch_one(&pool)
            .await
            .expect("count history")
        }
    };

    // The initial settlement overwrites nothing yet.
    settle(dec!(1000), false).await;
    assert_eq!(history().await, 0, "nothing was superseded yet");

    // Re-settling the month overwrites the initial receipt in place — that is
    // exactly what the history table is for.
    settle(dec!(1100), false).await;
    assert_eq!(history().await, 1, "the overwritten calculation is kept");

    // Corrections are separate rows. The initial receipt stays live and
    // untouched, so no further snapshot is owed.
    settle(dec!(1200), true).await;
    settle(dec!(1300), true).await;
    assert_eq!(
        history().await,
        1,
        "a correction supersedes nothing in place and must not re-snapshot the original"
    );

    // And the original really is still there, unchanged by the corrections.
    let initial: rust_decimal::Decimal = sqlx::query_scalar(
        "SELECT einspeisemenge_kwh FROM settlement_receipts
          WHERE tr_id = 'TR-HIST' AND is_correction = false",
    )
    .fetch_one(&pool)
    .await
    .expect("initial receipt still present");
    assert_eq!(initial, dec!(1100));
}

/// An expired award overwrites the month's receipt through the same write as
/// every other outcome: the receipt it replaces is kept in
/// `settlement_receipt_history`, and the period's accrual drops to zero.
///
/// Without both, a month settled first and expired later loses its original
/// calculation from the § 147 AO trail, and its §51a quarter-hours stay in the
/// plant's running total beside a receipt that pays nothing.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn an_award_expiry_over_a_settled_month_is_snapshotted_and_accrues_nothing() {
    use rust_decimal::dec;
    let (pool, _pg) = test_pool().await;
    seed_plant(&pool, "TR-EXPIRY", TENANT, "", "").await;

    let settle = |award_expired: bool| {
        let pool = pool.clone();
        async move {
            let anlage = einsd::pg::fetch_anlage(&pool, TENANT, "TR-EXPIRY")
                .await
                .expect("fetch")
                .expect("plant exists");
            let mut input = einsd::pg::build_settle_input(
                TENANT,
                &anlage,
                &regelbesteuert(),
                2026,
                6,
                einsd::pg::SettleOverrides {
                    einspeisemenge_kwh: Some(dec!(1000)),
                    negative_price_quarter_hours: Some(96),
                    kwh_during_negative_epex: Some(dec!(10)),
                    ..Default::default()
                },
            )
            .expect("build settle input");
            input.award_expired = award_expired;
            let mut tx = pool.begin().await.expect("begin");
            let res = einsd::pg::run_settlement(&mut tx, input)
                .await
                .expect("settle");
            tx.commit().await.expect("commit");
            res
        }
    };

    let first = settle(false).await;
    assert_ne!(first.status, "foerderung_beendet");

    let expired = settle(true).await;
    assert_eq!(expired.status, "foerderung_beendet");
    assert_eq!(
        expired.id, first.id,
        "the upsert keeps the receipt's id, and the caller must be told the real one"
    );

    let history: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM settlement_receipt_history WHERE tr_id = 'TR-EXPIRY'",
    )
    .fetch_one(&pool)
    .await
    .expect("count history");
    assert_eq!(history, 1, "the overwritten calculation is kept");

    let (accrued_qh, accrued_biogas, accrued_kwk): (
        i64,
        rust_decimal::Decimal,
        rust_decimal::Decimal,
    ) = sqlx::query_as(
        "SELECT negative_price_qh, biogas_kwh, kwk_kwh FROM settlement_period_accruals
              WHERE tr_id = 'TR-EXPIRY' AND billing_year = 2026 AND billing_month = 6",
    )
    .fetch_one(&pool)
    .await
    .expect("read period accrual");
    assert_eq!(
        (accrued_qh, accrued_biogas, accrued_kwk),
        (0, rust_decimal::Decimal::ZERO, rust_decimal::Decimal::ZERO),
        "a period without Förderung contributes nothing"
    );
    let qh_total: i64 =
        sqlx::query_scalar("SELECT negative_price_qh_gesamt FROM eeg_anlagen WHERE tr_id = $1")
            .bind("TR-EXPIRY")
            .fetch_one(&pool)
            .await
            .expect("read counter");
    assert_eq!(
        qh_total, 0,
        "the first settle's §51a quarter-hours are given back"
    );
}

// ── GET /settlements?year=&month= actually filters ───────────────────────────

/// `SettlementsQuery` accepted `limit` alone, so `?year=2025&month=3` was
/// dropped on the floor: the caller asking for one Abrechnungsmonat got the
/// whole history back with a 200 and nothing to tell them the filter had not
/// been applied. A wrong answer that looks like a right one.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_settlements_query_filters_by_year_and_month() {
    let (pool, _pg) = test_pool().await;

    for (year, month) in [(2025i16, 3i16), (2025, 4), (2026, 3)] {
        sqlx::query(
            "INSERT INTO settlement_receipts
                 (tr_id, tenant, billing_year, billing_month, settlement_model, status)
             VALUES ('TR-FILTER', $1, $2, $3, 'DIREKTVERMARKTUNG', 'calculated')",
        )
        .bind(TENANT)
        .bind(year)
        .bind(month)
        .execute(&pool)
        .await
        .expect("seed receipt");
    }

    let period = |rows: &[einsd::pg::SettlementReceipt]| -> Vec<(i64, i64)> {
        rows.iter()
            .map(|r| (i64::from(r.billing_year), i64::from(r.billing_month)))
            .collect()
    };

    let all = einsd::pg::list_settlement_receipts(&pool, TENANT, "TR-FILTER", None, None, 50)
        .await
        .expect("unfiltered");
    assert_eq!(all.len(), 3);

    // Both filters: exactly one Abrechnungsmonat.
    let one =
        einsd::pg::list_settlement_receipts(&pool, TENANT, "TR-FILTER", Some(2025), Some(3), 50)
            .await
            .expect("year+month");
    assert_eq!(period(&one), vec![(2025, 3)]);

    // Year alone: every month of it.
    let year =
        einsd::pg::list_settlement_receipts(&pool, TENANT, "TR-FILTER", Some(2025), None, 50)
            .await
            .expect("year only");
    assert_eq!(period(&year), vec![(2025, 4), (2025, 3)]);

    // Month alone: that month across years — the year-on-year comparison.
    let month = einsd::pg::list_settlement_receipts(&pool, TENANT, "TR-FILTER", None, Some(3), 50)
        .await
        .expect("month only");
    assert_eq!(period(&month), vec![(2026, 3), (2025, 3)]);
}

/// …and the HTTP surface honours it, rather than deserialising the parameters
/// into a struct that has no field for them.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_settlements_endpoint_honours_year_and_month() {
    let (pool, _pg) = test_pool().await;
    for (year, month) in [(2025i16, 3i16), (2026, 7)] {
        sqlx::query(
            "INSERT INTO settlement_receipts
                 (tr_id, tenant, billing_year, billing_month, settlement_model, status)
             VALUES ('TR-HTTP', $1, $2, $3, 'DIREKTVERMARKTUNG', 'calculated')",
        )
        .bind(TENANT)
        .bind(year)
        .bind(month)
        .execute(&pool)
        .await
        .expect("seed receipt");
    }

    let app = test_router(pool.clone());
    let (status, body) = get_json(
        &app,
        "/api/v1/anlagen/TR-HTTP/settlements?year=2026&month=7",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let answer: serde_json::Value = serde_json::from_str(&body).expect("an Abrechnungen object");
    let rows = answer["settlements"].as_array().expect("the receipts");
    assert_eq!(rows.len(), 1, "the filter must be applied: {body}");
    assert_eq!(rows[0]["billing_year"], 2026);
    assert_eq!(rows[0]["billing_month"], 7);

    // An out-of-range month is refused rather than silently matching nothing.
    let (status, _) = get_json(&app, "/api/v1/anlagen/TR-HTTP/settlements?month=13").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // An unknown parameter is refused rather than ignored — the same failure
    // mode one level up.
    let (status, _) = get_json(&app, "/api/v1/anlagen/TR-HTTP/settlements?jahr=2026").await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "a misspelt filter must not silently return everything"
    );
}

fn eeg2027_genehmigung() -> eeg_billing::Beihilfegenehmigung {
    eeg_billing::Beihilfegenehmigung {
        eingang: time::macros::date!(2027 - 02 - 10),
        gilt_ab: time::macros::date!(2027 - 01 - 01),
        gilt_bis: None,
        bundesanzeiger: "BAnz AT (Fixture)".to_owned(),
    }
}

async fn payout_events(pool: &PgPool, tr_id: &str) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM event_outbox WHERE envelope->>'subject' = $1")
        .bind(tr_id)
        .fetch_one(pool)
        .await
        .unwrap()
}

/// § 104 Abs. 1 EEG 2027 (BGBl. 2026 I Nr. 426 S. 46) holds only claims founded
/// after 31.12.2026. A plant commissioned in 2024 must be paid for January 2027
/// with no approval recorded: holding it would withhold a payment that is due.
/// Its § 53c reduction is still read from the EEG 2023 (§ 100 Abs. 1).
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn an_existing_plant_is_paid_in_january_2027_without_an_approval() {
    let (pool, _pg) = test_pool().await;
    seed_plant(&pool, "P-BESTAND", TENANT, "", "").await;
    einsd::pg::record_stromsteuerbefreiung(
        &pool,
        TENANT,
        "P-BESTAND",
        rust_decimal::Decimal::new(1, 1),
        "§9 Abs. 1 Nr. 1 StromStG",
        time::macros::date!(2027 - 01 - 01),
        None,
    )
    .await
    .expect("record Stromsteuerbefreiung");
    let app = test_router(pool.clone());
    let (status, body) = post_json(
        &app,
        "/api/v1/anlagen/P-BESTAND/settle/2027/1",
        serde_json::json!({ "einspeisemenge_kwh": "500" }),
    )
    .await;
    assert!(status.is_success(), "{status} {body}");
    let (status, nummer, positions): (String, Option<String>, serde_json::Value) = sqlx::query_as(
        "SELECT status, gutschrift_nummer, positions_json FROM settlement_receipts
          WHERE tr_id = 'P-BESTAND' AND billing_year = 2027 AND billing_month = 1",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(status, "calculated");
    assert!(nummer.is_some(), "the payment carries its Gutschrift");
    assert!(
        positions.to_string().contains("§53c EEG 2023"),
        "{positions}"
    );
}

async fn settle_january(
    pool: &PgPool,
    cfg: &einsd::config::EinsdConfig,
    tr_id: &str,
) -> einsd::pg::SettleResult {
    let anlage = einsd::pg::fetch_anlage(pool, TENANT, tr_id)
        .await
        .unwrap()
        .unwrap();
    einsd::settle::settle_plant(
        pool,
        cfg,
        &reqwest::Client::new(),
        &anlage,
        2027,
        1,
        einsd::settle::SettleRequest {
            einspeisemenge_kwh: Some(rust_decimal::Decimal::from(500)),
            epex_avg_ct_kwh: Some(rust_decimal::Decimal::from(6)),
            ..Default::default()
        },
    )
    .await
    .expect("the month settles")
}

/// A provisional Jahresmarktwert Solar for 2027.
async fn marktwert_2027(pool: &PgPool) {
    sqlx::query(
        "INSERT INTO marktwert_preise
            (billing_year, art, erzeugungsart, avg_ct_kwh, vorlaeufig)
         VALUES (2027, 'JAHRESMARKTWERT', 'SOLAR', 4.5, true)",
    )
    .execute(pool)
    .await
    .expect("seed Jahresmarktwert");
}

/// § 100 Abs. 7 EEG 2023 pays only a plant with a tariff claim on 31.12.2020.
/// The register refuses `POST_EEG_SPOT` without that fact, so no month can be
/// settled on an assumption.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_payment_after_support_needs_the_claim_of_2020() {
    let (pool, _pg) = test_pool().await;
    seed_plant(&pool, "P-OFFEN", TENANT, "", "").await;
    let setze = |anspruch: Option<bool>| {
        sqlx::query(
            "UPDATE eeg_anlagen SET settlement_model = 'POST_EEG_SPOT',
                    verguetungsanspruch_ende_2020 = $1",
        )
        .bind(anspruch)
        .execute(&pool)
    };
    for anspruch in [None, Some(false)] {
        assert!(setze(anspruch).await.is_err(), "{anspruch:?}");
    }
    setze(Some(true))
        .await
        .expect("a recorded claim is accepted");
}

/// The payment after the support is founded the day the support ends. One that
/// ends on 31.12.2026 founds its claim under the EEG 2027: January 2027 is
/// computed and held — no Gutschrift, no payout event — until an approval is
/// recorded, and the release pays it exactly once. A plant whose support ended
/// a year earlier is paid as before.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_claim_founded_in_2027_is_held_until_its_approval_releases_it() {
    let (pool, _pg) = test_pool().await;
    mako_service::outbox::ensure_schema(&pool)
        .await
        .expect("outbox schema");
    marktwert_2027(&pool).await;
    for (tr_id, ab, ende) in [
        (
            "P-NEU",
            time::macros::date!(2006 - 06 - 01),
            time::macros::date!(2026 - 12 - 31),
        ),
        (
            "P-ALT",
            time::macros::date!(2005 - 06 - 01),
            time::macros::date!(2025 - 12 - 31),
        ),
    ] {
        seed_plant(&pool, tr_id, TENANT, "", "").await;
        sqlx::query(
            "UPDATE eeg_anlagen SET settlement_model = 'POST_EEG_SPOT', eeg_gesetz = 2004,
                    inbetriebnahme = $3, foerderendedatum = $2,
                    verguetungsanspruch_ende_2020 = true
              WHERE tr_id = $1",
        )
        .bind(tr_id)
        .bind(ende)
        .bind(ab)
        .execute(&pool)
        .await
        .unwrap();
    }
    let http = reqwest::Client::new();
    let mut cfg = test_config();
    cfg.erp_webhook_url = Some("http://127.0.0.1:1/erp".to_owned());
    let alt = settle_january(&pool, &cfg, "P-ALT").await;
    assert_eq!(alt.status, "calculated");
    // 500 kWh × (4.5 − 0.601 published for 2027) ct.
    assert_eq!(alt.settlement_eur, Some(rust_decimal::dec!(19.495)));
    let neu = settle_january(&pool, &cfg, "P-NEU").await;
    assert_eq!(neu.status, "gehalten");
    assert!(neu.settlement_eur.is_some(), "the held amount is stated");
    assert!(neu.gutschrift_nummer.is_none());
    assert_eq!(payout_events(&pool, "P-NEU").await, 0);

    // Without an approval the release leaves it held.
    einsd::settle::freigeben(&pool, &cfg, &http).await;
    assert_eq!(payout_events(&pool, "P-NEU").await, 0);

    cfg.beihilfevorbehalt.genehmigungen = vec![eeg2027_genehmigung()];
    let frei = settle_january(&pool, &cfg, "P-NEU").await;
    assert_eq!(frei.status, "calculated");
    assert!(frei.gutschrift_nummer.is_some());
    assert_eq!(payout_events(&pool, "P-NEU").await, 1);
    einsd::settle::freigeben(&pool, &cfg, &http).await;
    assert_eq!(payout_events(&pool, "P-NEU").await, 1, "paid once");
}

/// § 100 Abs. 1 EEG 2027 keeps a plant with an award from a 2026 Gebotstermin
/// on the EEG 2023 however late it is commissioned. A 2027 plant without one is
/// held, its amount open because the EEG 2027 is not tabled.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_2026_award_commissioned_in_2027_is_paid_and_a_new_plant_is_held() {
    let (pool, _pg) = test_pool().await;
    for tr_id in ["P-ZUSCHLAG", "P-2027"] {
        seed_plant(&pool, tr_id, TENANT, "", "").await;
    }
    sqlx::query("UPDATE eeg_anlagen SET inbetriebnahme = '2027-01-01'")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE eeg_anlagen SET gebotstermin = '2026-12-01' WHERE tr_id = 'P-ZUSCHLAG'")
        .execute(&pool)
        .await
        .unwrap();
    for (tr_id, status, betrag) in [
        ("P-ZUSCHLAG", "calculated", true),
        ("P-2027", "gehalten", false),
    ] {
        let r = settle_january(&pool, &test_config(), tr_id).await;
        assert_eq!(r.status, status, "{tr_id}");
        assert_eq!(r.settlement_eur.is_some(), betrag, "{tr_id}");
        assert_eq!(r.gutschrift_nummer.is_some(), betrag, "{tr_id}");
    }
}

/// MiSpeL Tz. 9 b) (BNetzA, Az. 618-25-02): the Pauschaloption applies „frühestens
/// für Netzeinspeisung ab dem ersten Kalendertag des Kalendermonats …, der auf
/// die beihilferechtliche Genehmigung der Europäischen Kommission zu § 19
/// Abs. 3c EEG … folgt". No approval exists, so a `PAUSCHAL` plant is refused
/// at every date; an `ABGRENZUNG` plant settles.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_pauschaloption_is_refused_until_the_commission_clears_it() {
    let (pool, _pg) = test_pool().await;
    seed_plant(
        &pool,
        "P-PAUSCH",
        TENANT,
        ", speicher_option",
        ", 'PAUSCHAL'",
    )
    .await;
    seed_plant(
        &pool,
        "P-ABGR",
        TENANT,
        ", speicher_option",
        ", 'ABGRENZUNG'",
    )
    .await;
    let app = test_router(pool.clone());

    let (status, body) = post_json(
        &app,
        "/api/v1/anlagen/P-PAUSCH/settle/2026/6",
        serde_json::json!({ "einspeisemenge_kwh": "500", "epex_avg_ct_kwh": "4" }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert!(body.contains("Tz. 9 b)"), "{body}");

    let (status, body) = post_json(
        &app,
        "/api/v1/anlagen/P-ABGR/settle/2026/6",
        serde_json::json!({ "einspeisemenge_kwh": "500", "epex_avg_ct_kwh": "4" }),
    )
    .await;
    assert!(status.is_success(), "{status} {body}");
}

/// A Jahresmarktwert plant with no Jahresmarktwert row is `price_missing`, not
/// priced at the EPEX monthly average: the monthly spot mean is not the
/// Jahresmarktwert of Anlage 1, and substituting it misprices every kWh.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_missing_jahresmarktwert_is_not_replaced_by_the_epex_average() {
    use rust_decimal::dec;
    let (pool, _pg) = test_pool().await;
    seed_plant(&pool, "P-JW", TENANT, ", direktverm_aw_ct", ", 7.35").await;
    sqlx::query(
        "UPDATE eeg_anlagen SET settlement_model = 'DIREKTVERMARKTUNG' WHERE tr_id = 'P-JW'",
    )
    .execute(&pool)
    .await
    .unwrap();
    let anlage = einsd::pg::fetch_anlage(&pool, TENANT, "P-JW")
        .await
        .unwrap()
        .unwrap();
    let input = einsd::pg::build_settle_input(
        TENANT,
        &anlage,
        &regelbesteuert(),
        2026,
        6,
        einsd::pg::SettleOverrides {
            einspeisemenge_kwh: Some(dec!(1000)),
            epex_avg_ct_kwh: Some(dec!(4)),
            ..Default::default()
        },
    )
    .expect("input");
    let mut tx = pool.begin().await.unwrap();
    let res = einsd::pg::run_settlement(&mut tx, input)
        .await
        .expect("settle");
    tx.commit().await.unwrap();
    assert_eq!(res.status, "price_missing", "{res:?}");
}

/// A settlement with no Inbetriebnahme is refused, not dated today: the
/// Inbetriebnahme decides the Marktwert series (Anlage 1 Nr. 2 EEG 2023).
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_settlement_without_an_inbetriebnahme_is_refused() {
    use rust_decimal::dec;
    let (pool, _pg) = test_pool().await;
    seed_plant(&pool, "P-IBN", TENANT, "", "").await;
    let anlage = einsd::pg::fetch_anlage(&pool, TENANT, "P-IBN")
        .await
        .unwrap()
        .unwrap();
    let mut input = einsd::pg::build_settle_input(
        TENANT,
        &anlage,
        &regelbesteuert(),
        2026,
        6,
        einsd::pg::SettleOverrides {
            einspeisemenge_kwh: Some(dec!(1000)),
            ..Default::default()
        },
    )
    .expect("input");
    input.inbetriebnahme = None;
    let mut tx = pool.begin().await.unwrap();
    let err = einsd::pg::run_settlement(&mut tx, input)
        .await
        .expect_err("no Inbetriebnahme, no Marktwert series");
    assert!(format!("{err:#}").contains("Inbetriebnahme"), "{err:#}");
}

// ── EnFG ledger (§§ 13, 14, 50 Nr. 1 EnFG) ────────────────────────────────────

const ZONE_A: &str = "10YDE-EON------1";
const ZONE_B: &str = "10YDE-RWENET---I";

/// A `calculated` receipt for March 2026.
async fn seed_receipt(pool: &PgPool, tr_id: &str, model: &str, eur: &str) -> uuid::Uuid {
    sqlx::query_scalar(
        "INSERT INTO settlement_receipts
             (tr_id, tenant, billing_year, billing_month, settlement_model, settlement_eur, status)
         VALUES ($1, $2, 2026, 3, $3, $4::numeric, 'calculated')
         RETURNING id",
    )
    .bind(tr_id)
    .bind(TENANT)
    .bind(model)
    .bind(eur)
    .fetch_one(pool)
    .await
    .unwrap_or_else(|e| panic!("seed receipt {tr_id}: {e}"))
}

fn zahlung(json: serde_json::Value) -> einsd::enfg::Zahlung {
    serde_json::from_value(json).expect("accountingd's wire shape")
}

fn melos(zones: &[(&str, &str)]) -> std::collections::BTreeMap<String, einsd::enfg::MeloFakten> {
    zones
        .iter()
        .map(|(melo, zone)| {
            (
                (*melo).to_owned(),
                einsd::enfg::MeloFakten {
                    regelzone: Some((*zone).to_owned()),
                    netzebene: Some("NSP".to_owned()),
                },
            )
        })
        .collect()
}

/// Of two settled receipts only the paid one
/// is booked, at the cents paid; a § 52 set-off lands as a § 14 item; a rebuild
/// books nothing twice.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_enfg_ledger_books_what_was_paid() {
    let (pool, _pg) = test_pool().await;
    seed_plant(&pool, "TR-PAID", TENANT, ", melo_id", ", 'MELO-A'").await;
    seed_plant(&pool, "TR-UNPAID", TENANT, ", melo_id", ", 'MELO-A2'").await;
    seed_receipt(&pool, "TR-PAID", "VERGUETUNG", "100.00000").await;
    seed_receipt(&pool, "TR-UNPAID", "VERGUETUNG", "55.55555").await;
    let stammdaten = melos(&[("MELO-A", ZONE_A), ("MELO-A2", ZONE_A)]);
    let zahlungen = [
        zahlung(serde_json::json!({
            "quelle": "AUSZAHLUNG", "id": "P-1", "tr_id": "TR-PAID", "malo_id": "51238696781",
            "billing_year": 2026, "billing_month": 3, "amount_ct": 7000,
            "gegenforderung": null, "erklaert_am": null, "end_to_end_ref": "E2E"
        })),
        zahlung(serde_json::json!({
            "quelle": "AUFRECHNUNG", "id": "A-1", "tr_id": "TR-PAID", "malo_id": "51238696781",
            "billing_year": 2026, "billing_month": 3, "amount_ct": 3000,
            "gegenforderung": "EEG_52_PFLICHTZAHLUNG", "erklaert_am": "2026-04-10",
            "end_to_end_ref": null
        })),
    ];
    let rows = einsd::enfg::build_month(&pool, TENANT, 2026, 3, &zahlungen, &stammdaten)
        .await
        .expect("booked");
    assert!(
        rows.iter().all(|r| r.tr_id == "TR-PAID"),
        "the unpaid receipt is not booked"
    );
    assert!(rows.iter().all(|r| r.uenb_regelzone == ZONE_A));
    let mut got: Vec<(&str, &str, String)> = rows
        .iter()
        .map(|r| {
            (
                r.posten.token(),
                r.quelle.as_str(),
                r.betrag_eur.normalize().to_string(),
            )
        })
        .collect();
    got.sort();
    assert_eq!(
        got,
        vec![
            ("EEG_19_ABS1", "AUFRECHNUNG", "30".to_owned()),
            ("EEG_19_ABS1", "AUSZAHLUNG", "70".to_owned()),
            ("SECT14_EEG52", "AUFRECHNUNG", "30".to_owned()),
        ]
    );
    let again = einsd::enfg::build_month(&pool, TENANT, 2026, 3, &zahlungen, &stammdaten)
        .await
        .expect("rebuilt");
    assert_eq!(again.len(), 3, "a rebuild books nothing twice");

    // The Mitteilung reads the booked month.
    let m = einsd::enfg::mitteilung_monat(&pool, TENANT, 2026, 3, &stammdaten)
        .await
        .expect("Mitteilung");
    assert_eq!(m.uenb_regelzone, ZONE_A);
    assert!(
        m.sect72_anlagen
            .iter()
            .any(|a| a.tr_id == "TR-PAID" && a.spannungsebene.as_deref() == Some("NSP"))
    );
}

/// A plant whose MeLo carries no Regelzone refuses the month with its
/// `tr_id`; plants in two Regelzonen refuse it too.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_enfg_ledger_refuses_an_unattributable_month() {
    let (pool, _pg) = test_pool().await;
    seed_plant(&pool, "TR-A", TENANT, ", melo_id", ", 'MELO-A'").await;
    seed_plant(&pool, "TR-B", TENANT, ", melo_id", ", 'MELO-B'").await;
    seed_plant(&pool, "TR-NOMELO", TENANT, "", "").await;
    for tr in ["TR-A", "TR-B", "TR-NOMELO"] {
        seed_receipt(&pool, tr, "VERGUETUNG", "1.00000").await;
    }
    let paid = |tr: &str| {
        zahlung(serde_json::json!({
            "quelle": "AUSZAHLUNG", "id": format!("P-{tr}"), "tr_id": tr,
            "amount_ct": 100, "gegenforderung": null
        }))
    };
    let stammdaten = melos(&[("MELO-A", ZONE_A), ("MELO-B", ZONE_B)]);

    let err = einsd::enfg::build_month(
        &pool,
        TENANT,
        2026,
        3,
        &[paid("TR-A"), paid("TR-NOMELO")],
        &stammdaten,
    )
    .await
    .expect_err("no Regelzone");
    assert!(err.to_string().contains("TR-NOMELO"), "{err}");

    let err = einsd::enfg::build_month(
        &pool,
        TENANT,
        2026,
        3,
        &[paid("TR-A"), paid("TR-B")],
        &stammdaten,
    )
    .await
    .expect_err("two Regelzonen");
    assert!(
        matches!(
            err,
            einsd::enfg::BuildFehler::Fachlich(einsd::enfg::EnfgFehler::MehrereRegelzonen { .. })
        ),
        "{err}"
    );
    let booked: i64 = sqlx::query_scalar("SELECT count(*) FROM enfg_ledger")
        .fetch_one(&pool)
        .await
        .expect("count");
    assert_eq!(booked, 0, "a refused month books nothing");

    // A month booked under one Regelzone refuses a later payment from another.
    einsd::enfg::build_month(&pool, TENANT, 2026, 3, &[paid("TR-A")], &stammdaten)
        .await
        .expect("one zone");
    let err = einsd::enfg::build_month(&pool, TENANT, 2026, 3, &[paid("TR-B")], &stammdaten)
        .await
        .expect_err("second zone after booking");
    assert!(err.to_string().contains("more than one Regelzone"), "{err}");
}

/// Every settlement receipt's CloudEvent names the receipt and the one it
/// corrects, so accountingd can pay a correction as the difference to its
/// chain — the period — instead of its whole amount again.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_correction_event_names_its_receipt_and_the_one_it_corrects() {
    let (pool, _pg) = test_pool().await;
    mako_service::outbox::ensure_schema(&pool)
        .await
        .expect("outbox schema");
    seed_plant(&pool, "TR-KORR", TENANT, "", "").await;
    let mut cfg = test_config();
    cfg.erp_webhook_url = Some("http://127.0.0.1:9/erp".to_owned());
    let app = test_router_with(pool.clone(), cfg);

    let (status, body) = post_json(
        &app,
        "/api/v1/anlagen/TR-KORR/settle/2026/3",
        serde_json::json!({ "einspeisemenge_kwh": "500" }),
    )
    .await;
    assert!(status.is_success(), "{status} {body}");
    let original: serde_json::Value = serde_json::from_str(&body).expect("json");
    let (status, body) = post_json(
        &app,
        "/api/v1/anlagen/TR-KORR/settlements/2026/3/correction",
        serde_json::json!({ "einspeisemenge_kwh": "600", "reason": "METER_DATA_CORRECTED" }),
    )
    .await;
    assert!(status.is_success(), "{status} {body}");
    let korrektur: serde_json::Value = serde_json::from_str(&body).expect("json");

    let daten: Vec<serde_json::Value> =
        sqlx::query_scalar("SELECT envelope->'data' FROM event_outbox ORDER BY created_at, id")
            .fetch_all(&pool)
            .await
            .expect("outbox");
    assert_eq!(daten.len(), 2, "{daten:?}");
    assert_eq!(daten[0]["receipt_id"], original["id"], "{daten:?}");
    assert!(daten[0]["korrektur_von"].is_null(), "{daten:?}");
    assert_eq!(daten[1]["receipt_id"], korrektur["id"], "{daten:?}");
    assert_eq!(daten[1]["korrektur_von"], original["id"], "{daten:?}");
    assert_eq!(daten[1]["billing_month"], 3, "{daten:?}");
    for (receipt, expected_kwh) in [(&original, 500), (&korrektur, 600)] {
        let id = receipt["id"].as_str().unwrap();
        let (status, body) = get_json(
            &app,
            &format!("/api/v1/anlagen/TR-KORR/settlements/2026/3/erklaerung?receipt_id={id}"),
        )
        .await;
        assert!(status.is_success(), "{body}");
        let explanation: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(
            explanation["einspeisemenge_kwh"]
                .as_str()
                .unwrap()
                .parse::<rust_decimal::Decimal>()
                .unwrap(),
            rust_decimal::Decimal::from(expected_kwh)
        );
    }
    // The chain's order is the order einsd wrote the receipts in.
    assert_eq!(daten[0]["ketten_folge"], 1, "{daten:?}");
    assert_eq!(daten[1]["ketten_folge"], 2, "{daten:?}");
}

/// A VAT election reverses the open balance at its original rate and opens a new credit.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn feed_in_rated_charges_preserve_vat_and_never_repeat_a_credit() {
    use serde_json::json;
    let (pool, _pg) = test_pool().await;
    seed_plant(&pool, "TR-RATING", TENANT, ", melo_id", ", 'MELO-RATING'").await;
    mako_service::outbox::ensure_schema(&pool).await.unwrap();
    let app = test_router_with(pool.clone(), test_config());
    let mut registration = anlage_json("TR-RATING");
    registration["melo_id"] = json!("MELO-RATING");
    registration["feed_in_contract"] = json!("mako:vertrag/GEN-1");
    let (status, body) = post_json(&app, "/api/v1/anlagen", registration.clone()).await;
    assert!(status.is_success(), "{body}");
    let run = async |kwh: &str| {
        let (status, body) = post_json(
            &app,
            "/api/v1/anlagen/TR-RATING/settle/2026/3",
            json!({"einspeisemenge_kwh":kwh}),
        )
        .await;
        assert!(status.is_success(), "{status} {body}");
    };
    run("500.123").await;
    let stale = einsd::pg::fetch_anlage(&pool, TENANT, "TR-RATING")
        .await
        .unwrap()
        .unwrap();
    registration["feed_in_contract"] = json!("mako:vertrag/GEN-2");
    let (status, body) = post_json(&app, "/api/v1/anlagen", registration.clone()).await;
    assert!(status.is_success(), "{body}");
    let refusal = einsd::settle::settle_plant(
        &pool,
        &test_config(),
        &reqwest::Client::new(),
        &stale,
        2026,
        4,
        einsd::settle::SettleRequest {
            einspeisemenge_kwh: Some(rust_decimal::dec!(500)),
            ..Default::default()
        },
    )
    .await
    .unwrap_err();
    assert!(
        refusal.to_string().contains("reload the plant"),
        "{refusal}"
    );
    run("600").await;
    seed_operator(&pool, "EB-1", "KLEINUNTERNEHMER").await;
    run("700").await;
    // Each concurrent repeat stores a receipt sequence. Neither authorizes another credit.
    tokio::join!(run("700"), run("700"));
    let (status, body) = get_json(&app, "/api/v1/anlagen/TR-RATING/settlements").await;
    assert!(status.is_success(), "{status} {body}");
    let history: serde_json::Value = serde_json::from_str(&body).unwrap();
    let lines = history["settlements"][0]["rated_charges"]
        .as_array()
        .unwrap();
    assert_eq!(lines.len(), 4, "{lines:?}");
    let [first, delta, reversal, replacement] = &lines[..] else {
        panic!("four lines")
    };
    assert_eq!(
        first["net_amount"],
        json!({"currency":"EUR","value":"-40.55998","scale":5})
    );
    assert_eq!(delta["net_amount"]["value"], "-8.10002");
    assert_eq!(reversal["net_amount"]["value"], "48.66");
    assert_eq!(replacement["net_amount"]["value"], "-56.77");
    for adjustment in [delta, reversal] {
        assert_eq!(adjustment["corrects"], first["client_reference"]);
        assert_eq!(adjustment["tax_rate"], "0.19");
        assert_eq!(adjustment["tax_category"], "S");
    }
    assert!(replacement.get("corrects").is_none());
    assert_eq!(replacement["tax_rate"], "0");
    assert_eq!(replacement["tax_category"], "E");
    assert!(
        replacement["tax_exemption"]["text"]
            .as_str()
            .unwrap()
            .contains("§19")
    );
    for line in lines {
        assert_eq!(line["profile"], "rated-charge@1");
        assert_eq!(
            line["service_period"],
            json!({"from":"2026-03-01","to":"2026-03-31","zone":"Europe/Berlin"})
        );
        assert_eq!(line["source_reference"], "mako:vertrag/GEN-1");
        assert_eq!(line["rating_evidence_digest"].as_str().unwrap().len(), 71);
        assert!(line.get("account").is_none());
        assert!(!line.to_string().contains("DE021203"));
    }
    if let Some(path) = std::env::var_os("MAKO_TEST_FEED_IN_CHARGES") {
        std::fs::write(path, serde_json::to_vec_pretty(lines).unwrap()).unwrap();
    }
    let events: i64 = sqlx::query_scalar("SELECT count(*) FROM event_outbox")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        events, 0,
        "private rating must not enqueue a second liability"
    );
    let metadata = melos(&[("MELO-RATING", ZONE_A)]);
    let payment = |id: &str, ct: i64| {
        zahlung(json!({"quelle":"AUSZAHLUNG","id":id,"tr_id":"TR-RATING","amount_ct":ct}))
    };
    // The historic gross was settled before the tax status changed. Only 40.56 EUR is support.
    let payments = [payment("initial", 4827), payment("difference", 850)];
    let ledger = einsd::enfg::build_month(&pool, TENANT, 2026, 3, &payments[..1], &metadata)
        .await
        .unwrap();
    assert_eq!(
        ledger
            .iter()
            .map(|row| row.betrag_eur)
            .sum::<rust_decimal::Decimal>(),
        rust_decimal::dec!(40.56)
    );
    for _ in 0..2 {
        let ledger = einsd::enfg::build_month(&pool, TENANT, 2026, 3, &payments, &metadata)
            .await
            .unwrap();
        assert_eq!(
            ledger
                .iter()
                .map(|row| row.betrag_eur)
                .sum::<rust_decimal::Decimal>(),
            rust_decimal::dec!(56.77)
        );
    }
    for (month, expected) in [(4_i16, "mako:vertrag/GEN-2"), (5, "TR-RATING")] {
        if month == 5 {
            registration
                .as_object_mut()
                .unwrap()
                .remove("feed_in_contract");
            let (status, body) = post_json(&app, "/api/v1/anlagen", registration.clone()).await;
            assert!(status.is_success(), "{body}");
        }
        let (status, body) = post_json(
            &app,
            &format!("/api/v1/anlagen/TR-RATING/settle/2026/{month}"),
            json!({"einspeisemenge_kwh":"500"}),
        )
        .await;
        assert!(status.is_success(), "{body}");
        let source: String = sqlx::query_scalar("SELECT documents->0->>'source_reference' FROM feed_in_ratings WHERE tenant=$1 AND tr_id='TR-RATING' AND billing_year=2026 AND billing_month=$2")
            .bind(TENANT).bind(month).fetch_one(&pool).await.unwrap();
        assert_eq!(source, expected);
    }
    seed_operator(&pool, "EB-2", "REGELBESTEUERUNG").await;
    sqlx::query(
        "UPDATE eeg_anlagen SET einspeiser_id = 'EB-2' WHERE tenant = $1 AND tr_id = 'TR-RATING'",
    )
    .bind(TENANT)
    .execute(&pool)
    .await
    .unwrap();
    let (status, _) = post_json(
        &app,
        "/api/v1/anlagen/TR-RATING/settle/2026/3",
        json!({"einspeisemenge_kwh":"700"}),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM feed_in_ratings WHERE tenant = $1 AND billing_month = 3",
    )
    .bind(TENANT)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(count, 3);
}

/// A period paid at its calculated amount and re-settled to `kein_anspruch`
/// announces the zero, so accountingd can claim back what it paid: a run that
/// decides the period owes nothing changes the chain's amount as much as one
/// that decides it owes more. The re-settle keeps the receipt's id and takes
/// the chain's next position.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_resettle_to_kein_anspruch_announces_the_zero() {
    let (pool, _pg) = test_pool().await;
    mako_service::outbox::ensure_schema(&pool)
        .await
        .expect("outbox schema");
    seed_plant(&pool, "TR-NULL", TENANT, "", "").await;
    let mut cfg = test_config();
    cfg.erp_webhook_url = Some("http://127.0.0.1:9/erp".to_owned());
    let app = test_router_with(pool.clone(), cfg);
    let settle = async || {
        let (status, body) = post_json(
            &app,
            "/api/v1/anlagen/TR-NULL/settle/2026/3",
            serde_json::json!({ "einspeisemenge_kwh": "500" }),
        )
        .await;
        assert!(status.is_success(), "{status} {body}");
        serde_json::from_str::<serde_json::Value>(&body).expect("json")
    };

    let paid = settle().await;
    assert_eq!(paid["status"], "calculated", "{paid}");
    // § 21 Abs. 1 Satz 1 Nr. 1 EEG 2023: above 100 kW the plant has no claim
    // to the Einspeisevergütung.
    sqlx::query("UPDATE eeg_anlagen SET leistung_kwp = 150 WHERE tr_id = 'TR-NULL'")
        .execute(&pool)
        .await
        .expect("raise the plant above 100 kW");
    let zero = settle().await;
    assert_eq!(zero["status"], "kein_anspruch", "{zero}");

    let daten: Vec<serde_json::Value> =
        sqlx::query_scalar("SELECT envelope->'data' FROM event_outbox ORDER BY created_at, id")
            .fetch_all(&pool)
            .await
            .expect("outbox");
    assert_eq!(daten.len(), 2, "the zero is announced too: {daten:?}");
    assert_eq!(daten[1]["status"], "kein_anspruch", "{daten:?}");
    assert_eq!(daten[1]["settlement_eur"], "0", "{daten:?}");
    assert_eq!(daten[1]["receipt_id"], daten[0]["receipt_id"], "{daten:?}");
    assert_eq!(daten[0]["ketten_folge"], 1, "{daten:?}");
    assert_eq!(daten[1]["ketten_folge"], 2, "{daten:?}");
    let history =
        einsd::pg::list_settlement_receipts(&pool, TENANT, "TR-NULL", Some(2026), Some(3), 1)
            .await
            .unwrap();
    let [credit, reversal] = &history[0].rated_charges[..] else {
        panic!("a credit and its single reversal")
    };
    assert_eq!(reversal["corrects"], credit["client_reference"]);
    assert_eq!(reversal["tax_category"], credit["tax_category"]);
    assert_eq!(reversal["net_amount"]["value"], "40.55");
    assert_eq!(credit["net_amount"]["value"], "-40.55");
}

/// The Zahlungsempfänger's postal address is checked at intake, stored, read
/// back, and carried by the settlement event as `zahlungsempfaenger_anschrift`
/// — the `Cdtr/PstlAdr` accountingd's pain.001 pays the Anlagenbetreiber with.
///
/// A given address without town or country, or with a country that is none,
/// is refused with a stable code and leaves the stored address as it was: an
/// address the pain.001 could not carry would see every payout go without it.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_payee_address_is_checked_stored_and_announced() {
    let (pool, _pg) = test_pool().await;
    mako_service::outbox::ensure_schema(&pool)
        .await
        .expect("outbox schema");
    seed_plant(&pool, "TR-ADR", TENANT, "", "").await;
    let mut cfg = test_config();
    cfg.erp_webhook_url = Some("http://127.0.0.1:9/erp".to_owned());
    let app = test_router_with(pool.clone(), cfg);

    let (status, body) = put_json(
        &app,
        "/api/v1/einspeiser/EB-1",
        serde_json::json!({
            "name": "Testbetreiber",
            "zahlungsempfaenger_anschrift": {
                "street": "Sonnenweg",
                "building_number": "7",
                "post_code": "80331",
                "town": "München",
                "country": "de",
            },
        }),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let erwartet = serde_json::json!({
        "town": "München",
        "country": "DE",
        "street": "Sonnenweg",
        "building_number": "7",
        "post_code": "80331",
        "country_subdivision": null,
    });

    for (koerper, code) in [
        (
            serde_json::json!({ "street": "Neue Straße", "town": "Berlin" }),
            "incomplete_postal_address",
        ),
        (
            serde_json::json!({ "town": "  ", "country": "DE" }),
            "incomplete_postal_address",
        ),
        (
            serde_json::json!({ "town": "Atlantis", "country": "ZZ" }),
            "invalid_country_code",
        ),
    ] {
        let (status, body) = put_json(
            &app,
            "/api/v1/einspeiser/EB-1",
            serde_json::json!({ "name": "Testbetreiber", "zahlungsempfaenger_anschrift": koerper }),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{koerper}: {body}"
        );
        let v: serde_json::Value = serde_json::from_str(&body).expect("json");
        assert_eq!(v["code"], code, "{koerper}: {v}");
    }

    // A body without an address keeps the stored one.
    let (status, body) = put_json(
        &app,
        "/api/v1/einspeiser/EB-1",
        serde_json::json!({ "name": "Testbetreiber", "bank_iban": "DE02120300000000202051" }),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let (status, body) = get_json(&app, "/api/v1/einspeiser/EB-1").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let v: serde_json::Value = serde_json::from_str(&body).expect("json");
    assert_eq!(v["zahlungsempfaenger_anschrift"], erwartet, "{v}");

    let (status, body) = post_json(
        &app,
        "/api/v1/anlagen/TR-ADR/settle/2026/3",
        serde_json::json!({ "einspeisemenge_kwh": "500" }),
    )
    .await;
    assert!(status.is_success(), "{status} {body}");
    let daten: Vec<serde_json::Value> =
        sqlx::query_scalar("SELECT envelope->'data' FROM event_outbox ORDER BY created_at, id")
            .fetch_all(&pool)
            .await
            .expect("outbox");
    assert_eq!(daten.len(), 1, "{daten:?}");
    assert_eq!(
        daten[0]["zahlungsempfaenger_anschrift"], erwartet,
        "{daten:?}"
    );
    assert_eq!(daten[0]["bank_iban"], "DE02120300000000202051", "{daten:?}");
}
