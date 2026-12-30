//! Run the contract lifecycle checks against disposable PostgreSQL containers with `just test-vertragd-db`.

mod konto;
mod supply;

use sqlx::PgPool;
use uuid::Uuid;
use vertragd::pg::{self, Initiator};

const SCHEMA: &str = include_str!("../../migrations/0001_schema.sql");

pub(crate) async fn test_pool() -> (PgPool, PgContainer) {
    let (pool, container) = mako_test_support::postgres::postgres(10).await;
    sqlx::raw_sql(SCHEMA)
        .execute(&pool)
        .await
        .expect("apply schema");
    mako_service::outbox::ensure_schema(&pool)
        .await
        .expect("outbox schema");
    (pool, container)
}

/// The commands of `kind` this tenant owes, not yet delivered or dead-lettered.
pub(crate) async fn owed(pool: &PgPool, tenant: &str, kind: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM event_outbox
          WHERE kind = 'command' AND ce_type = $2 AND starts_with(event_id, $1 || '/')
            AND delivered_at IS NULL AND dead_lettered_at IS NULL",
    )
    .bind(tenant)
    .bind(kind)
    .fetch_one(pool)
    .await
    .unwrap()
}

/// A Kunde with the name and address an Anmeldung's `SG12 NAD+Z09`/`Z04`
/// names him by.
pub(crate) async fn make_kunde(pool: &PgPool, tenant: &str) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO kunden (id, tenant, kundentyp, haushaltskunde, geschaeftspartner)
         VALUES ($1, $2, 'B2C', true, $3)",
    )
    .bind(id)
    .bind(tenant)
    .bind(serde_json::json!({
        "_typ": "GESCHAEFTSPARTNER",
        "vorname": "Erika",
        "nachname": "Mustermann",
        "adresse": {
            "strasse": "Hauptstraße", "hausnummer": "1",
            "postleitzahl": "50667", "ort": "Köln", "landescode": "DE"
        }
    }))
    .execute(pool)
    .await
    .expect("insert kunde");
    id
}

pub(crate) fn vertrag_input(erp_id: &str) -> pg::CreateVersorgungsvertragInput {
    let d = time::macros::date!(2026 - 10 - 01);
    pg::CreateVersorgungsvertragInput {
        rahmenvertrag_id: None,
        kundentyp: "B2C".to_owned(),
        verbraucher: None,
        vertragsart: None,
        bundle_code: None,
        vertragsbeginn: d,
        vertragsende: None,
        kuendigungsfrist_monate: None,
        preisgarantie_bis: None,
        abrechnungszyklus: None,
        auto_renewal: None,
        renewal_monate: None,
        standort_bezeichnung: None,
        standort_adresse: None,
        zahlungsziel_tage: None,
        erp_contract_id: Some(erp_id.to_owned()),
        notizen: None,
        komponenten: vec![pg::CreateKomponenteInput {
            sparte: "STROM".to_owned(),
            malo_id: Some(MALO.to_owned()),
            melo_id: None,
            nb_mp_id: Some("9900000000001".to_owned()),
            bilanzkreis: None,
            product_code: "STROM-BASIS-2026".to_owned(),
            lieferbeginn: d,
            lieferende: None,
            jahresverbrauch_kwh: None,
            lieferbeginn_anlass: Some(vertragd::domain::Lieferbeginnanlass::Wechsel),
            netznutzungsvertrag: None,
            netznutzung_zahler: None,
            gemeinderabatt_prozent: None,
            enfg_grundlage: Some("ZG1".to_owned()),
            enfg_grund: None,
            sharing_community_id: None,
            fulfillment_data: None,
            sect14a: None,
            vorversorger: None,
            kuendigung_beim_vorversorger: None,
        }],
        eog_quelle: None,
    }
}

/// A MaLo-ID valid under both check-digit schemes in use across the workspace.
const MALO: &str = "51238696012";

// ── D3 — idempotent creation prevents a duplicate Lieferbeginn ────────────────

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn reposting_same_erp_contract_id_dispatches_no_second_lieferbeginn() {
    let (pool, _pg) = test_pool().await;
    let tenant = "9800000000002";
    let kunde = make_kunde(&pool, tenant).await;
    let input = vertrag_input("ERP-CONTRACT-1");

    let first = pg::insert_versorgungsvertrag(&pool, kunde, tenant, tenant, &input)
        .await
        .expect("first create");
    assert!(first.is_new, "first POST is a genuine insert");
    assert_eq!(
        first.komponenten.len(),
        1,
        "one component to dispatch on first create"
    );

    // Re-POST the same erp_contract_id — the handler dispatches over
    // `komponenten`, which MUST be empty so no second UTILMD fires.
    let second = pg::insert_versorgungsvertrag(&pool, kunde, tenant, tenant, &input)
        .await
        .expect("idempotent replay");
    assert!(!second.is_new, "second POST is a conflict replay");
    assert_eq!(second.id, first.id, "same contract returned");
    assert!(
        second.komponenten.is_empty(),
        "an idempotent replay dispatches nothing — this is what stops the duplicate Lieferbeginn"
    );

    let events: Vec<serde_json::Value> =
        sqlx::query_scalar("SELECT envelope FROM event_outbox WHERE ce_type = $1")
            .bind(mako_events::vertrag::ERSTELLT)
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(events.len(), 1);
    let event = &events[0];
    assert_eq!(event["subject"], first.id.to_string());
    assert_eq!(
        event["dataschema"],
        "urn:open-utility-stack:product-lifecycle:1"
    );
    assert_eq!(
        event["data"]["contract"],
        format!("mako:vertrag/{}", first.vertrags_nr)
    );
    assert_eq!(event["data"]["product"]["id"], event["subject"]);
    assert_eq!(event["data"]["state"], "created");
    assert!(event["data"].get("client_reference").is_none());
    assert!(event["data"].get("previous_state").is_none());
    let invalid_number =
        sqlx::query("UPDATE versorgungsvertraege SET vertrags_nr='VV 01' WHERE id=$1")
            .bind(first.id)
            .execute(&pool)
            .await
            .expect_err("a contract number must fit its qualified reference");
    assert_eq!(
        invalid_number
            .as_database_error()
            .and_then(|e| e.constraint()),
        Some("vv_contract_number")
    );
    let komp_count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM vertragskomponenten WHERE vertrag_id = $1")
            .bind(first.id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(komp_count, 1, "no duplicate component rows either");
}

/// Bring a freshly created contract into the state billing actually sees.
///
/// `insert_versorgungsvertrag` leaves both rows `ANGELEGT`; the buyer projection
/// (like `fetch_vertrag_by_malo`) deliberately only resolves *active* supply,
/// because a contract that has not started has no invoice to carry a buyer.
pub(crate) async fn activate(pool: &PgPool, vertrag_id: Uuid) {
    sqlx::query("UPDATE versorgungsvertraege SET status='AKTIV' WHERE id=$1")
        .bind(vertrag_id)
        .execute(pool)
        .await
        .expect("activate contract");
    sqlx::query("UPDATE vertragskomponenten SET status='AKTIV' WHERE vertrag_id=$1")
        .bind(vertrag_id)
        .execute(pool)
        .await
        .expect("activate component");
}

// ── BG-7 buyer projection — the join billingd's e-invoice depends on ─────────

/// `fetch_rechnungsempfaenger_by_malo` must resolve the Kunde behind a MaLo.
///
/// `billingd` holds no customer master: without this projection its EN 16931
/// buyer is synthesised from the MaLo-ID and the invoice fails XRechnung on
/// BR-DE-8 (BT-52 city) and BR-DE-9 (BT-53 post code). The whole chain is SQL —
/// a three-table join plus a status filter — so nothing but a real database
/// proves it. The BO4E address is read out of `geschaeftspartner` JSONB, which a
/// compile-time check cannot verify either.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_bg7_buyer_resolves_from_the_kunde_behind_the_malo() {
    let (pool, _pg) = test_pool().await;
    let tenant = "9800000000009";
    let kunde = make_kunde(&pool, tenant).await;

    // A real BO4E `Geschaeftspartner`: a natural person is named by
    // `vorname`/`nachname`, an organisation by `organisationsname`, and BO4E
    // defines no `name1` — a reader probing for one leaves BT-44 empty here.
    // The `kontaktwege` entry is deliberate: `rubo4e` types `kontaktwert` as a
    // `Decimal`, so a naive typed read of this object fails *whole* and
    // silently empties the buyer.
    sqlx::query(
        "UPDATE kunden SET geschaeftspartner = $2::jsonb, umsatzsteuer_id = $3 WHERE id = $1",
    )
    .bind(kunde)
    .bind(
        r#"{"_typ":"GESCHAEFTSPARTNER","vorname":"Erika","nachname":"Mustermann",
            "kontaktwege":[{"_typ":"KONTAKTWEG","kontaktart":"E_MAIL",
                            "kontaktwert":"erika@example.test",
                            "istBevorzugterKontaktweg":true}],
            "adresse":{"strasse":"Beispielweg","hausnummer":"7",
                       "postleitzahl":"10115","ort":"Berlin","landescode":"DE"}}"#,
    )
    .bind("DE987654321")
    .execute(&pool)
    .await
    .expect("populate kunde master data");
    // § 13b flag: master data, projected with the buyer so billingd can derive
    // reverse charge without a second lookup.
    let evidence = serde_json::json!([{"reference":"buyer-file-17","valid_from":"2026-01-01","valid_until":"2026-12-31"}]);
    let update = serde_json::from_value(
        serde_json::json!({"stromwiederverkaeufer":true,"electricity_reseller_evidence":evidence}),
    )
    .unwrap();
    assert!(
        pg::update_kunde(&pool, kunde, tenant, &update)
            .await
            .unwrap()
    );

    let v =
        pg::insert_versorgungsvertrag(&pool, kunde, tenant, tenant, &vertrag_input("ERP-BG7-1"))
            .await
            .expect("create contract");
    activate(&pool, v.id).await;

    let buyer = pg::fetch_rechnungsempfaenger_by_malo(&pool, MALO, tenant)
        .await
        .expect("query succeeds")
        .expect("a Kunde is on file for this MaLo");

    assert_eq!(buyer.name.as_deref(), Some("Erika Mustermann"));
    // Straße and Hausnummer are separate BO4E fields and one BT-50 line.
    assert_eq!(buyer.line1.as_deref(), Some("Beispielweg 7"));
    assert_eq!(buyer.post_code.as_deref(), Some("10115"));
    assert_eq!(buyer.city.as_deref(), Some("Berlin"));
    assert_eq!(buyer.country.as_deref(), Some("DE"));
    assert_eq!(buyer.vat_id.as_deref(), Some("DE987654321"));
    assert!(
        buyer.stromwiederverkaeufer,
        "the § 13b flag must travel with the BG-7 projection",
    );
    assert_eq!(
        serde_json::to_value(&buyer.electricity_reseller_evidence).unwrap(),
        evidence
    );
    // Where the document is *sent*. No EN 16931 BT carries it, and resolving it
    // separately from the party the document is addressed to is how a notice
    // ends up addressed to one person and delivered to another.
    assert_eq!(
        buyer.email.as_deref(),
        Some("erika@example.test"),
        "the bevorzugter E_MAIL Kontaktweg reaches the projection — and the object it sits \
         in still parses, which a naive typed read of `kontaktwert` would not manage",
    );

    // Tenant-scoped: another tenant must not read this customer's address.
    assert!(
        pg::fetch_rechnungsempfaenger_by_malo(&pool, MALO, "9800000000008")
            .await
            .expect("query succeeds")
            .is_none(),
        "the buyer projection must not leak across tenants",
    );

    // An unknown MaLo is absent, not an error — billingd falls back to the stub.
    assert!(
        pg::fetch_rechnungsempfaenger_by_malo(&pool, "99999999044", tenant)
            .await
            .expect("query succeeds")
            .is_none(),
    );
}

/// A Kunde with no master data yields a buyer with empty terms, not an error.
///
/// `geschaeftspartner` is nullable and operator-populated. billingd must be able
/// to tell "no Kunde" (fall back to the supply-site stub) from "a Kunde with
/// nothing filled in", and neither may fail the billing run.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_kunde_without_master_data_yields_empty_buyer_terms() {
    let (pool, _pg) = test_pool().await;
    let tenant = "9800000000010";
    let kunde = make_kunde(&pool, tenant).await;
    let v =
        pg::insert_versorgungsvertrag(&pool, kunde, tenant, tenant, &vertrag_input("ERP-BG7-2"))
            .await
            .expect("create contract");
    activate(&pool, v.id).await;
    sqlx::query("UPDATE kunden SET geschaeftspartner=NULL WHERE id=$1")
        .bind(kunde)
        .execute(&pool)
        .await
        .expect("clear the master data");

    let buyer = pg::fetch_rechnungsempfaenger_by_malo(&pool, MALO, tenant)
        .await
        .expect("query succeeds")
        .expect("the Kunde row exists even with no master data");
    assert!(buyer.name.is_none() && buyer.city.is_none() && buyer.post_code.is_none());
    // `make_kunde` records a B2C party; no consent is recorded.
    assert!(!buyer.unternehmer);
    assert_eq!(buyer.zustimmung_sonstige_erechnung, None);
}

/// The Unternehmer status (§ 14 Abs. 2 Satz 2 Nr. 1 UStG) belongs to the party
/// the invoice names: a B2B Rechnungsempfänger on a contract recorded as `B2C`
/// is classified by its own `kundentyp`, not the contract's. The three
/// e-invoicing consents travel in the same block, and an unrecorded one stays
/// `None` — never a default either way.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_rechnungsempfaenger_is_classified_by_its_own_kundentyp() {
    let (pool, _pg) = test_pool().await;
    let tenant = "9800000000013";
    let kunde = make_kunde(&pool, tenant).await;
    sqlx::query(
        "UPDATE kunden SET kundentyp = 'B2B_RLM', haushaltskunde = false, \
         zustimmung_sonstige_erechnung = true, edi_zustimmung = false WHERE id = $1",
    )
    .bind(kunde)
    .execute(&pool)
    .await
    .expect("record a B2B party");
    // `vertrag_input` records the contract as `B2C`.
    let v =
        pg::insert_versorgungsvertrag(&pool, kunde, tenant, tenant, &vertrag_input("ERP-BG7-UN"))
            .await
            .expect("create contract");
    activate(&pool, v.id).await;

    let buyer = pg::fetch_rechnungsempfaenger_by_malo(&pool, MALO, tenant)
        .await
        .expect("query succeeds")
        .expect("a Kunde is on file for this MaLo");
    assert!(
        buyer.unternehmer,
        "a B2B Rechnungsempfänger on a B2C contract is an Unternehmer"
    );
    assert_eq!(buyer.zustimmung_sonstige_erechnung, Some(true));
    assert_eq!(buyer.edi_zustimmung, Some(false));
    assert_eq!(
        buyer.edi_extrahierbar, None,
        "an unrecorded extractability stays unrecorded"
    );
}

/// A Sammelrechnung's buyer is the Rahmenvertrag holder, not a site's customer.
///
/// The bundled B2B document is addressed to the framework-contract holder, so
/// `billingd` cannot derive it from the MaLo list it enumerates. This is the
/// second projection over `kunden`, reached by a different join.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_rahmenvertrag_holder_resolves_as_the_bundled_invoice_buyer() {
    let (pool, _pg) = test_pool().await;
    let tenant = "9800000000011";
    let kunde = make_kunde(&pool, tenant).await;
    sqlx::query("UPDATE kunden SET geschaeftspartner = $2::jsonb WHERE id = $1")
        .bind(kunde)
        .bind(
            r#"{"_typ":"GESCHAEFTSPARTNER","organisationsname":"Musterfiliale GmbH",
                "adresse":{"strasse":"Zentrale","hausnummer":"1",
                           "postleitzahl":"20095","ort":"Hamburg","landescode":"DE"}}"#,
        )
        .execute(&pool)
        .await
        .expect("populate holder master data");

    let rv_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO rahmenvertraege (id, customer_id, tenant, gueltig_von)
         VALUES ($1, $2, $3, DATE '2026-01-01')",
    )
    .bind(rv_id)
    .bind(kunde)
    .bind(tenant)
    .execute(&pool)
    .await
    .expect("insert rahmenvertrag");

    let buyer = pg::fetch_rechnungsempfaenger_by_rahmenvertrag(&pool, rv_id, tenant)
        .await
        .expect("query succeeds")
        .expect("the holder is on file");
    assert_eq!(buyer.name.as_deref(), Some("Musterfiliale GmbH"));
    assert_eq!(buyer.city.as_deref(), Some("Hamburg"));

    assert!(
        pg::fetch_rechnungsempfaenger_by_rahmenvertrag(&pool, rv_id, "9800000000012")
            .await
            .expect("query succeeds")
            .is_none(),
        "the holder projection must not leak across tenants",
    );
}

// ── D2 — Stornierung state guard ──────────────────────────────────────────────

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn stornierung_is_refused_on_an_active_contract() {
    let (pool, _pg) = test_pool().await;
    let tenant = "9800000000002";
    let kunde = make_kunde(&pool, tenant).await;
    let inserted =
        pg::insert_versorgungsvertrag(&pool, kunde, tenant, tenant, &vertrag_input("ERP-2"))
            .await
            .expect("create");

    // ANGELEGT → Stornierung allowed.
    let mut tx = pool.begin().await.unwrap();
    let storno = pg::storniere_vertrag_tx(&mut tx, inserted.id, tenant, "svc-test")
        .await
        .expect("stornieren an ANGELEGT contract");
    tx.commit().await.unwrap();
    assert_eq!(storno.status, "STORNIERT");
    assert_eq!(
        storno.beendet.iter().map(|k| k.id).collect::<Vec<_>>(),
        inserted
            .komponenten
            .iter()
            .map(|k| k.id)
            .collect::<Vec<_>>(),
        "the caller is handed every component it has to announce"
    );
    let status: String =
        sqlx::query_scalar("SELECT status FROM versorgungsvertraege WHERE id = $1")
            .bind(inserted.id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(status, "STORNIERT");

    // Now force a second contract to AKTIV and prove Stornierung is refused.
    let active =
        pg::insert_versorgungsvertrag(&pool, kunde, tenant, tenant, &vertrag_input("ERP-3"))
            .await
            .expect("create");
    sqlx::query("UPDATE versorgungsvertraege SET status = 'AKTIV' WHERE id = $1")
        .bind(active.id)
        .execute(&pool)
        .await
        .unwrap();
    let mut tx = pool.begin().await.unwrap();
    let err = pg::storniere_vertrag_tx(&mut tx, active.id, tenant, "svc-test").await;
    drop(tx);
    assert!(
        matches!(err, Err(pg::StornierungError::NichtStornierbar)),
        "Stornierung of an AKTIV contract must be refused (that path is Kündigung): {err:?}"
    );
    let still_active: String =
        sqlx::query_scalar("SELECT status FROM versorgungsvertraege WHERE id = $1")
            .bind(active.id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(still_active, "AKTIV", "the active contract is untouched");
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn strom_contract_persists_a_y_balance_group() {
    let (pool, _pg) = test_pool().await;
    let tenant = "9800000000002";
    let kunde = make_kunde(&pool, tenant).await;
    let mut input = vertrag_input("ERP-Y");
    let group = "11YBK-BEISPIEL-1";
    input.komponenten[0].bilanzkreis = Some(group.to_owned());
    let contract = pg::insert_versorgungsvertrag(&pool, kunde, tenant, tenant, &input)
        .await
        .expect("store the Y-EIC");
    let stored: String = sqlx::query_scalar(
        "SELECT bilanzkreis FROM vertragskomponenten WHERE tenant = $1 AND vertrag_id = $2",
    )
    .bind(tenant)
    .bind(contract.id)
    .fetch_one(&pool)
    .await
    .expect("read the supply component");
    assert_eq!(stored, group);
}

// ── D18 — tenant-scoped mutation ──────────────────────────────────────────────

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn update_vertrag_status_is_tenant_scoped() {
    let (pool, _pg) = test_pool().await;
    let tenant = "9800000000002";
    let other = "9800000000099";
    let kunde = make_kunde(&pool, tenant).await;
    let inserted =
        pg::insert_versorgungsvertrag(&pool, kunde, tenant, tenant, &vertrag_input("ERP-4"))
            .await
            .expect("create");

    // A caller presenting the wrong tenant cannot mutate this contract.
    pg::update_vertrag_status(&pool, inserted.id, other, "GEKÜNDIGT")
        .await
        .expect("query runs");
    let status: String =
        sqlx::query_scalar("SELECT status FROM versorgungsvertraege WHERE id = $1")
            .bind(inserted.id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_ne!(status, "GEKÜNDIGT", "wrong-tenant update must not apply");

    // The right tenant succeeds.
    pg::update_vertrag_status(&pool, inserted.id, tenant, "GEKÜNDIGT")
        .await
        .expect("right-tenant update");
    let status: String =
        sqlx::query_scalar("SELECT status FROM versorgungsvertraege WHERE id = $1")
            .bind(inserted.id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(status, "GEKÜNDIGT");
}
/// The Postgres container guard a test holds until it ends — dropping it removes
fn agg_input(
    price: &str,
    von: time::Date,
    bis: Option<time::Date>,
) -> pg::UpsertAggregatorvertragInput {
    use std::str::FromStr as _;
    pg::UpsertAggregatorvertragInput {
        vpp_id: "VPP-1".to_owned(),
        malo_id: "51238696012".to_owned(),
        aggregator_mp_id: "9900357000004".to_owned(),
        capacity_price_eur_per_kwh: rust_decimal::Decimal::from_str(price).unwrap(),
        vertragsbeginn: von,
        vertragsende: bis,
        customer_id: None,
    }
}

/// §41e EnWG: a SteuerbareRessource may have at most one Aggregatorvertrag in
/// force at any instant. The `agg_no_overlap` GiST exclusion constraint enforces
/// it in SQL — the predecessor table keyed only on `(sr_id, tenant, valid_from)`
/// and happily stored two overlapping contracts.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn overlapping_aggregatorvertraege_are_refused() {
    let (pool, _c) = test_pool().await;
    let t = "9900357000004";

    // 2026-01-01 .. open-ended
    pg::upsert_aggregatorvertrag(
        &pool,
        t,
        "C1234567890123456789012345678901",
        &agg_input("0.12", time::macros::date!(2026 - 01 - 01), None),
    )
    .await
    .expect("first contract inserted");

    // Starts inside the open-ended window -> must be refused.
    let err = pg::upsert_aggregatorvertrag(
        &pool,
        t,
        "C1234567890123456789012345678901",
        &agg_input("0.15", time::macros::date!(2026 - 06 - 01), None),
    )
    .await
    .expect_err("overlapping contract must be refused");
    assert!(
        format!("{err:?}").contains("agg_no_overlap"),
        "expected the exclusion constraint to fire, got: {err:?}"
    );
}

/// A back-to-back succession (`[a, b)` then `[b, …)`) must be accepted — the
/// range is half-open, so touching endpoints do not overlap.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn back_to_back_aggregatorvertraege_are_allowed() {
    use std::str::FromStr as _;

    let (pool, _c) = test_pool().await;
    let t = "9900357000004";
    let sr = "C1234567890123456789012345678901";

    pg::upsert_aggregatorvertrag(
        &pool,
        t,
        sr,
        &agg_input(
            "0.12",
            time::macros::date!(2026 - 01 - 01),
            Some(time::macros::date!(2026 - 07 - 01)),
        ),
    )
    .await
    .expect("first contract");

    pg::upsert_aggregatorvertrag(
        &pool,
        t,
        sr,
        &agg_input("0.15", time::macros::date!(2026 - 07 - 01), None),
    )
    .await
    .expect("succeeding contract must be accepted");

    // The lookup must select by the dispatch date, not by "latest".
    let before =
        pg::find_active_aggregatorvertrag(&pool, t, sr, time::macros::date!(2026 - 03 - 01))
            .await
            .unwrap()
            .expect("contract in force in March");
    assert_eq!(
        before.capacity_price_eur_per_kwh,
        rust_decimal::Decimal::from_str("0.12").unwrap()
    );

    let after =
        pg::find_active_aggregatorvertrag(&pool, t, sr, time::macros::date!(2026 - 09 - 01))
            .await
            .unwrap()
            .expect("contract in force in September");
    assert_eq!(
        after.capacity_price_eur_per_kwh,
        rust_decimal::Decimal::from_str("0.15").unwrap()
    );
}

/// The § 42b GGV operator resolves to a BG-7 buyer by community id.
///
/// The bundled GGV Sammelrechnung bills the operator, who is a Kunde behind
/// `ggv_betreiber` — the one buyer path keyed by a GGV id rather than a MaLo
/// or a contract. The chain is SQL (mapping row → kunden JSONB projection),
/// so a real database proves it; the upsert's move-the-pointer semantics and
/// the missing-Kunde refusal are pinned alongside.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_ggv_bundle_buyer_resolves_from_the_betreiber_kunde() {
    let (pool, _pg) = test_pool().await;
    let tenant = "9800000000009";
    let kunde = make_kunde(&pool, tenant).await;
    sqlx::query("UPDATE kunden SET geschaeftspartner = $2::jsonb WHERE id = $1")
        .bind(kunde)
        .bind(
            r#"{"_typ":"GESCHAEFTSPARTNER","organisationsname":"WEG Sonnenhof Verwaltungs-GmbH",
                "adresse":{"strasse":"Solarweg","hausnummer":"1",
                           "postleitzahl":"10115","ort":"Berlin","landescode":"DE"}}"#,
        )
        .execute(&pool)
        .await
        .expect("populate operator master data");

    // A Kunde that does not exist (or belongs to another tenant) is refused
    // with `false`, not written: the handler answers 404 from this.
    assert!(
        !pg::upsert_ggv_betreiber(&pool, tenant, "GGV-SONNENHOF", Uuid::new_v4())
            .await
            .expect("upsert against missing kunde"),
        "an unknown customer_id must be refused",
    );
    assert!(
        !pg::upsert_ggv_betreiber(&pool, "9800000000001", "GGV-SONNENHOF", kunde)
            .await
            .expect("upsert across tenants"),
        "another tenant's Kunde must be refused",
    );
    assert!(
        pg::fetch_rechnungsempfaenger_by_ggv(&pool, "GGV-SONNENHOF", tenant)
            .await
            .expect("fetch before mapping")
            .is_none(),
        "no Betreiber recorded yet",
    );

    assert!(
        pg::upsert_ggv_betreiber(&pool, tenant, "GGV-SONNENHOF", kunde)
            .await
            .expect("record the operator"),
    );
    let buyer = pg::fetch_rechnungsempfaenger_by_ggv(&pool, "GGV-SONNENHOF", tenant)
        .await
        .expect("fetch the bundle buyer")
        .expect("the operator is the buyer");
    assert_eq!(
        buyer.name.as_deref(),
        Some("WEG Sonnenhof Verwaltungs-GmbH")
    );
    assert_eq!(buyer.line1.as_deref(), Some("Solarweg 1"));
    assert_eq!(buyer.post_code.as_deref(), Some("10115"));
    assert_eq!(buyer.city.as_deref(), Some("Berlin"));

    // Re-PUT moves the pointer — the mapping is operator-correctable, unlike
    // the append-only stores; the previous operator leaves no residue.
    let kunde2 = make_kunde(&pool, tenant).await;
    sqlx::query("UPDATE kunden SET geschaeftspartner = $2::jsonb WHERE id = $1")
        .bind(kunde2)
        .bind(r#"{"_typ":"GESCHAEFTSPARTNER","organisationsname":"Hausverwaltung Neu GmbH"}"#)
        .execute(&pool)
        .await
        .expect("populate second operator");
    assert!(
        pg::upsert_ggv_betreiber(&pool, tenant, "GGV-SONNENHOF", kunde2)
            .await
            .expect("move the pointer"),
    );
    let moved = pg::fetch_rechnungsempfaenger_by_ggv(&pool, "GGV-SONNENHOF", tenant)
        .await
        .expect("fetch after move")
        .expect("the new operator answers");
    assert_eq!(moved.name.as_deref(), Some("Hausverwaltung Neu GmbH"));

    // Tenant scoping on the read side too.
    assert!(
        pg::fetch_rechnungsempfaenger_by_ggv(&pool, "GGV-SONNENHOF", "9800000000001")
            .await
            .expect("cross-tenant read")
            .is_none(),
        "another tenant must not see this community's operator",
    );
}

/// §40b EnWG: the billing feed must contain a component the MaKo confirmed.
///
/// Nothing ever promotes a component from BESTAETIGT to AKTIV, so requiring
/// AKTIV alone left the feed to billingd permanently empty — every scheduled
/// invoice for every customer simply never ran.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_confirmed_component_is_a_billing_candidate() {
    let (pool, _pg) = test_pool().await;
    let tenant = "9800000000002";
    let kunde = make_kunde(&pool, tenant).await;
    let created =
        pg::insert_versorgungsvertrag(&pool, kunde, tenant, tenant, &vertrag_input("ERP-BILL-1"))
            .await
            .expect("create");

    // Fresh contract: nothing is in supply yet.
    assert!(
        pg::list_billing_candidates(&pool, tenant)
            .await
            .expect("list")
            .is_empty(),
        "an ANGELEGT component is not billable"
    );

    // The state a confirmed MaKo Lieferbeginn actually leaves behind.
    sqlx::query("UPDATE versorgungsvertraege SET status='AKTIV' WHERE id=$1")
        .bind(created.id)
        .execute(&pool)
        .await
        .expect("activate contract");
    sqlx::query("UPDATE vertragskomponenten SET status='BESTAETIGT' WHERE vertrag_id=$1")
        .bind(created.id)
        .execute(&pool)
        .await
        .expect("confirm component");

    let candidates = pg::list_billing_candidates(&pool, tenant)
        .await
        .expect("list");
    assert_eq!(candidates.len(), 1, "the confirmed component is billable");
    assert_eq!(candidates[0].malo_id, MALO);
}

/// A component whose supply ended stays a billing candidate,
/// flagged `beendet`, so billingd issues its Schlussrechnung without anybody
/// asking. The window is twelve weeks: past it the § 40c Abs. 2 EnWG six weeks
/// are long gone and the stuck-period watch, not the feed, carries the case.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn an_ended_supply_is_a_candidate_for_twelve_weeks() {
    let (pool, _pg) = test_pool().await;
    let tenant = "9800000000002";
    let kunde = make_kunde(&pool, tenant).await;
    let created =
        pg::insert_versorgungsvertrag(&pool, kunde, tenant, tenant, &vertrag_input("ERP-END-1"))
            .await
            .expect("create");
    // The state `close_due_supply` leaves behind a move-out last month.
    sqlx::query("UPDATE versorgungsvertraege SET status='ABGELAUFEN' WHERE id=$1")
        .bind(created.id)
        .execute(&pool)
        .await
        .expect("close contract");
    sqlx::query(
        "UPDATE vertragskomponenten
            SET status='BEENDET', lieferbeginn = heute() - 400, lieferende = heute() - 30
          WHERE vertrag_id=$1",
    )
    .bind(created.id)
    .execute(&pool)
    .await
    .expect("end component");

    let candidates = pg::list_billing_candidates(&pool, tenant)
        .await
        .expect("list");
    assert_eq!(candidates.len(), 1, "a supply ended last month is billable");
    assert!(
        candidates[0].beendet,
        "and is flagged for its Schlussrechnung"
    );

    sqlx::query("UPDATE vertragskomponenten SET lieferende = heute() - 91 WHERE vertrag_id=$1")
        .bind(created.id)
        .execute(&pool)
        .await
        .expect("age component");
    assert!(
        pg::list_billing_candidates(&pool, tenant)
            .await
            .expect("list")
            .is_empty(),
        "the ordinary feed covers twelve weeks"
    );
    let ended = mako_fristen::heute() - time::Duration::days(91);
    let recovered = pg::billing_candidates_in_window(&pool, tenant, ended, ended)
        .await
        .unwrap();
    assert_eq!(recovered.len(), 1);
    assert_eq!(recovered[0].lieferende, Some(ended));
    assert!(
        pg::billing_candidates_in_window(&pool, "another-tenant", ended, ended)
            .await
            .unwrap()
            .is_empty()
    );
}

// ── Kündigung — the whole termination is one transaction ─────────────────────

/// Terminating a contract must set the term it now actually has, enqueue the
/// Lieferende UTILMD *and* the Schlussablesung, and record that the § 41 Abs. 8
/// Nr. 2 EnWG Textform confirmation is owed.
///
/// All of it is SQL — an UPDATE, two conditional enqueues keyed on a unique
/// index, and a status guard — so only a real database proves it. The previous
/// implementation left `vertragsende` untouched, which meant a terminated
/// contract went on advertising its old term to billingd and the portal.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_kuendigung_ends_the_term_and_enqueues_both_obligations() {
    let (pool, _pg) = test_pool().await;
    let tenant = "9800000000010";
    let kunde = make_kunde(&pool, tenant).await;
    let created =
        pg::insert_versorgungsvertrag(&pool, kunde, tenant, tenant, &vertrag_input("K-1"))
            .await
            .expect("create");
    activate(&pool, created.id).await;

    let vertrag = pg::fetch_vertrag(&pool, created.id, tenant)
        .await
        .expect("fetch")
        .expect("exists");
    let lieferende = time::macros::date!(2027 - 03 - 31);
    let input = pg::KuendigungInput {
        lieferende,
        grund: vertragd::domain::Kuendigungsgrund::Ordentlich,
        preisanpassung_wirksam_zum: None,
        eingang: None,
        bemerkung: None,
    };

    let mut tx = pool.begin().await.expect("begin");
    let result = pg::kuendige_vertrag(
        &mut tx,
        &vertrag,
        &input,
        time::macros::date!(2026 - 10 - 01),
    )
    .await
    .expect("kuendigen");
    pg::mark_kuendigung_bestaetigt(&mut *tx, created.id, tenant)
        .await
        .expect("confirm");
    tx.commit().await.expect("commit");

    assert_eq!(
        result.dispatched.len(),
        1,
        "the STROM component is dispatched"
    );

    // Supply does not end today. The customer is supplied until 2027-03-31 and
    // has to be invoiced for it, so the component stays billable until then —
    // marking it BEENDET at once took the remaining months and the
    // Schlussrechnung out of the § 40b feed.
    let komp: (String, Option<time::Date>) =
        sqlx::query_as("SELECT status, lieferende FROM vertragskomponenten WHERE vertrag_id=$1")
            .bind(created.id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(komp.0, "AKTIV", "supply runs until the Lieferende");
    assert_eq!(komp.1, Some(lieferende), "and the date it ends is recorded");
    assert_eq!(
        pg::list_billing_candidates(&pool, tenant)
            .await
            .expect("candidates")
            .len(),
        1,
        "a terminated contract stays billable until supply actually ends"
    );

    let after = pg::fetch_vertrag(&pool, created.id, tenant)
        .await
        .expect("refetch")
        .expect("exists");
    assert_eq!(after.status, "GEKÜNDIGT");
    assert_eq!(
        after.vertragsende,
        Some(lieferende),
        "the contract now ends when supply does"
    );
    assert_eq!(after.kuendigung_zum, Some(lieferende));
    assert!(
        !after.auto_renewal,
        "a terminated contract must not renew itself while its notice runs out"
    );
    assert!(
        after.kuendigungsbestaetigung_am.is_some(),
        "§ 41 Abs. 8 Nr. 2 EnWG: the Textform confirmation is recorded as owed"
    );

    let kinds: Vec<String> = sqlx::query_scalar(
        "SELECT ce_type FROM event_outbox
              WHERE kind = 'command' AND starts_with(event_id, $1 || '/') ORDER BY ce_type",
    )
    .bind(tenant)
    .fetch_all(&pool)
    .await
    .expect("tasks");
    assert!(
        kinds.contains(&"LIEFERENDE".to_owned()),
        "the NB is told supply ends: {kinds:?}"
    );
    assert!(
        kinds.contains(&"ABLESUNG_ENDE".to_owned()),
        "the Schlussablesung is ordered independently of the UTILMD: {kinds:?}"
    );
}

/// Kündigen a contract as `kuendige_vertrag` + the handler do, in one transaction.
async fn kuendige(pool: &PgPool, vertrag_id: Uuid, tenant: &str, lieferende: time::Date) {
    let vertrag = pg::fetch_vertrag(pool, vertrag_id, tenant)
        .await
        .expect("fetch")
        .expect("exists");
    let input = pg::KuendigungInput {
        lieferende,
        grund: vertragd::domain::Kuendigungsgrund::Ordentlich,
        preisanpassung_wirksam_zum: None,
        eingang: None,
        bemerkung: None,
    };
    let mut tx = pool.begin().await.expect("begin");
    pg::kuendige_vertrag(
        &mut tx,
        &vertrag,
        &input,
        time::macros::date!(2026 - 10 - 01),
    )
    .await
    .expect("kuendigen");
    tx.commit().await.expect("commit");
}

/// The armed (neither performed nor parked) tasks of one kind, with the date
/// each carries.
async fn armed(pool: &PgPool, tenant: &str, kind: &str) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT COALESCE(envelope->'body'->>'lieferende_datum', envelope->'body'->>'geplant_am')
           FROM event_outbox
          WHERE kind = 'command' AND starts_with(event_id, $1 || '/') AND ce_type = $2
            AND delivered_at IS NULL AND dead_lettered_at IS NULL
          ORDER BY created_at",
    )
    .bind(tenant)
    .bind(kind)
    .fetch_all(pool)
    .await
    .expect("armed tasks")
}

/// A withdrawn Kündigung stops its Lieferende.
///
/// The Kündigung queued a `LIEFERENDE` UTILMD and an `ABLESUNG_ENDE` reading
/// order. Left armed, the worker de-registers a customer whose termination was
/// withdrawn and orders a Schlussablesung for a supply that does not end.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_widerruf_parks_the_queued_lieferende_and_its_ablesung() {
    let (pool, _pg) = test_pool().await;
    let tenant = "9800000000030";
    let kunde = make_kunde(&pool, tenant).await;
    let created =
        pg::insert_versorgungsvertrag(&pool, kunde, tenant, tenant, &vertrag_input("W-1"))
            .await
            .expect("create");
    activate(&pool, created.id).await;
    kuendige(
        &pool,
        created.id,
        tenant,
        time::macros::date!(2027 - 03 - 31),
    )
    .await;
    assert_eq!(armed(&pool, tenant, "LIEFERENDE").await.len(), 1);
    assert_eq!(armed(&pool, tenant, "ABLESUNG_ENDE").await.len(), 1);

    let mut tx = pool.begin().await.expect("begin");
    let outcome = pg::widerruf_kuendigung(&mut tx, created.id, tenant)
        .await
        .expect("widerrufen");
    tx.commit().await.expect("commit");

    assert!(
        armed(&pool, tenant, "LIEFERENDE").await.is_empty(),
        "the Lieferende UTILMD for the withdrawn date must not reach the NB"
    );
    assert!(
        armed(&pool, tenant, "ABLESUNG_ENDE").await.is_empty(),
        "nor the Schlussablesung for a supply that no longer ends"
    );
    assert!(
        outcome.lieferende_bereits_versandt.is_empty(),
        "nothing had left the queue"
    );
}

/// A Kündigung withdrawn and re-issued to a new date queues the new date.
///
/// The Lieferende key carries the date and is enqueued superseding: keyed on
/// the component alone, the re-issue collides with the first task's key and
/// `ON CONFLICT DO NOTHING` drops it — the NB is told the withdrawn date.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_reissued_kuendigung_queues_its_new_date() {
    let (pool, _pg) = test_pool().await;
    let tenant = "9800000000031";
    let kunde = make_kunde(&pool, tenant).await;
    let created =
        pg::insert_versorgungsvertrag(&pool, kunde, tenant, tenant, &vertrag_input("W-2"))
            .await
            .expect("create");
    activate(&pool, created.id).await;
    kuendige(
        &pool,
        created.id,
        tenant,
        time::macros::date!(2027 - 03 - 31),
    )
    .await;

    let mut tx = pool.begin().await.expect("begin");
    pg::widerruf_kuendigung(&mut tx, created.id, tenant)
        .await
        .expect("widerrufen");
    tx.commit().await.expect("commit");

    kuendige(
        &pool,
        created.id,
        tenant,
        time::macros::date!(2027 - 04 - 30),
    )
    .await;
    assert_eq!(
        armed(&pool, tenant, "LIEFERENDE").await,
        vec!["2027-05-01".to_owned()],
        "exactly one Lieferende, zum the day after the last day now in force"
    );
    assert_eq!(
        armed(&pool, tenant, "ABLESUNG_ENDE").await,
        vec!["2027-05-01".to_owned()]
    );

    // …and a withdrawal followed by a re-issue to the *same* date queues it
    // again rather than colliding with the parked one.
    let mut tx = pool.begin().await.expect("begin");
    pg::widerruf_kuendigung(&mut tx, created.id, tenant)
        .await
        .expect("widerrufen");
    tx.commit().await.expect("commit");
    kuendige(
        &pool,
        created.id,
        tenant,
        time::macros::date!(2027 - 04 - 30),
    )
    .await;
    assert_eq!(
        armed(&pool, tenant, "LIEFERENDE").await,
        vec!["2027-05-01".to_owned()]
    );
}

/// Creating a contract enqueues exactly one Lieferbeginn, and re-posting the
/// same `erp_contract_id` enqueues none — the unique `dedupe_key` is the guard,
/// so it only holds against a real database.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_registration_is_enqueued_once_however_often_the_contract_is_posted() {
    let (pool, _pg) = test_pool().await;
    let tenant = "9800000000011";
    let kunde = make_kunde(&pool, tenant).await;
    let input = vertrag_input("D-1");

    let first = pg::insert_versorgungsvertrag(&pool, kunde, tenant, tenant, &input)
        .await
        .expect("create");
    assert_eq!(first.dispatched, 1);
    let second = pg::insert_versorgungsvertrag(&pool, kunde, tenant, tenant, &input)
        .await
        .expect("replay");
    assert_eq!(second.dispatched, 0, "a replay registers nothing again");

    assert_eq!(
        owed(&pool, tenant, "LIEFERBEGINN").await,
        1,
        "one queued UTILMD, not two"
    );

    // The contract is now waiting on the NB, which is what the API reports.
    let v = pg::fetch_vertrag(&pool, first.id, tenant)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(v.status, "IN_BEARBEITUNG");

    // Delivered once, and the follow-up lands with the delivery: the
    // component is ANGEMELDET under the process processd answered with.
    let (peer, calls) = peers().await;
    drain(&pool, &worker_against(tenant, &peer)).await;
    assert_eq!(
        calls
            .lock()
            .unwrap()
            .iter()
            .filter(|c| *c == "start-supply")
            .count(),
        1
    );
    let (status, process): (String, Option<String>) = sqlx::query_as(
        "SELECT status, mako_process_id FROM vertragskomponenten WHERE vertrag_id = $1",
    )
    .bind(first.id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(status, "ANGEMELDET");
    assert_eq!(process.as_deref(), Some("P-1"));
    assert_eq!(owed(&pool, tenant, "LIEFERBEGINN").await, 0);
}

/// A component the market already refused keeps that answer under the
/// contract's Stornierung: flipping it to STORNIERT would turn an order item
/// announced `failed` into `cancelled`.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn stornierung_leaves_a_refused_component_as_the_market_answered_it() {
    let (pool, _pg) = test_pool().await;
    let tenant = "9800000000031";
    let kunde = make_kunde(&pool, tenant).await;
    let mut input = vertrag_input("S-ABGELEHNT");
    input
        .komponenten
        .push(gas_vertrag("unused", true).komponenten.remove(0));
    let created = pg::insert_versorgungsvertrag(&pool, kunde, tenant, tenant, &input)
        .await
        .expect("create");
    let refused = created.komponenten[0].id;
    sqlx::query("UPDATE vertragskomponenten SET status = 'ABGELEHNT' WHERE id = $1")
        .bind(refused)
        .execute(&pool)
        .await
        .unwrap();

    let mut tx = pool.begin().await.unwrap();
    let storno = pg::storniere_vertrag_tx(&mut tx, created.id, tenant, "svc-test")
        .await
        .expect("storniere");
    tx.commit().await.unwrap();

    assert_eq!(
        storno.status, "ABGELEHNT",
        "the contract ends as its components derive it"
    );
    assert_eq!(
        storno.beendet.iter().map(|k| k.id).collect::<Vec<_>>(),
        vec![created.komponenten[1].id],
        "only the component still waiting on its Anmeldung ends"
    );
    let status: String = sqlx::query_scalar("SELECT status FROM vertragskomponenten WHERE id = $1")
        .bind(refused)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(status, "ABGELEHNT");
}

/// A Stornierung before supply began must also withdraw the registration still
/// waiting in the queue — otherwise the worker registers a contract the
/// customer cancelled.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn stornierung_withdraws_a_registration_that_has_not_left_the_queue() {
    let (pool, _pg) = test_pool().await;
    let tenant = "9800000000012";
    let kunde = make_kunde(&pool, tenant).await;
    let created =
        pg::insert_versorgungsvertrag(&pool, kunde, tenant, tenant, &vertrag_input("S-1"))
            .await
            .expect("create");

    let mut tx = pool.begin().await.unwrap();
    pg::storniere_vertrag_tx(&mut tx, created.id, tenant, "svc-test")
        .await
        .expect("storniere");
    tx.commit().await.unwrap();

    assert_eq!(
        owed(&pool, tenant, "LIEFERBEGINN").await,
        0,
        "nothing is left to register"
    );
}

/// Once the Lieferende has passed, supply ends and the contract closes.
/// Without the transition a terminated contract sits in GEKÜNDIGT for ever
/// with components nominally still in supply.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn supply_that_has_run_out_closes_its_contract() {
    let (pool, _pg) = test_pool().await;
    let tenant = "9800000000016";
    let kunde = make_kunde(&pool, tenant).await;
    // Supply that actually started: the schema refuses a Lieferende before the
    // Lieferbeginn, which is the point of the constraint.
    let mut input = vertrag_input("C-1");
    input.vertragsbeginn = time::macros::date!(2020 - 01 - 01);
    input.komponenten[0].lieferbeginn = time::macros::date!(2020 - 01 - 01);
    let created = pg::insert_versorgungsvertrag(&pool, kunde, tenant, tenant, &input)
        .await
        .expect("create");
    activate(&pool, created.id).await;

    let missing = sqlx::query(
        "UPDATE vertragskomponenten SET status='BEENDET', lieferende=NULL WHERE vertrag_id=$1",
    )
    .bind(created.id)
    .execute(&pool)
    .await
    .unwrap_err();
    assert_eq!(
        missing
            .as_database_error()
            .and_then(|error| error.code())
            .as_deref(),
        Some("23514")
    );

    for state in ["ABGELEHNT", "STORNIERT", "AKTIV"] {
        sqlx::query(
            "UPDATE vertragskomponenten SET status=$1, lieferende=heute() WHERE vertrag_id=$2",
        )
        .bind(state)
        .bind(created.id)
        .execute(&pool)
        .await
        .unwrap();
        vertragd::workers::ablauf(&pool, &worker_config(tenant))
            .await
            .unwrap();
        let row = pg::fetch_vertrag(&pool, created.id, tenant)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.status, "AKTIV", "no ended supply for {state}");
    }

    // A Lieferende in the past ends it.
    sqlx::query("UPDATE vertragskomponenten SET lieferende = heute() - 1 WHERE vertrag_id=$1")
        .bind(created.id)
        .execute(&pool)
        .await
        .unwrap();
    vertragd::workers::ablauf(&pool, &worker_config(tenant))
        .await
        .unwrap();

    let after = pg::fetch_vertrag(&pool, created.id, tenant)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(after.status, "ABGELAUFEN");
    assert!(
        after.completed_at.is_some(),
        "the § 147 AO retention clock starts here"
    );
    let feed = pg::list_billing_candidates(&pool, tenant).await.unwrap();
    assert!(
        feed.len() == 1 && feed[0].beendet,
        "and the component stays in the billing feed, flagged ended, until its \
         Schlussrechnung is issued: {feed:?}"
    );
}

/// A contract closes together with its `de.mako.vertrag.belieferung.beendet` row, or not
/// at all: closed alone, it is no longer due on the next run, so nothing would
/// ever announce it.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_contract_closes_only_with_its_event() {
    let (pool, _pg) = test_pool().await;
    mako_service::outbox::ensure_schema(&pool)
        .await
        .expect("outbox schema");
    let tenant = "9800000000016";
    let kunde = make_kunde(&pool, tenant).await;
    let mut input = vertrag_input("C-EVT");
    input.vertragsbeginn = time::macros::date!(2020 - 01 - 01);
    input.komponenten[0].lieferbeginn = time::macros::date!(2020 - 01 - 01);
    let created = pg::insert_versorgungsvertrag(&pool, kunde, tenant, tenant, &input)
        .await
        .expect("create");
    activate(&pool, created.id).await;
    sqlx::query("UPDATE vertragskomponenten SET lieferende = '2020-06-30' WHERE vertrag_id=$1")
        .bind(created.id)
        .execute(&pool)
        .await
        .unwrap();
    // A pending component blocks completion even after the electricity supply ends.
    let gas: Uuid = sqlx::query_scalar(
        "INSERT INTO vertragskomponenten
        (vertrag_id, tenant, sparte, lf_mp_id, lieferbeginn) VALUES ($1,$2,'GAS',$2,'2020-01-01')
        RETURNING id",
    )
    .bind(created.id)
    .bind(tenant)
    .fetch_one(&pool)
    .await
    .unwrap();
    vertragd::workers::ablauf(&pool, &worker_config(tenant))
        .await
        .unwrap();
    sqlx::query(
        "UPDATE vertragskomponenten SET status='AKTIV', lieferende='2020-03-31' WHERE id=$1",
    )
    .bind(gas)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO vertragskomponenten
        (vertrag_id, tenant, sparte, lf_mp_id, lieferbeginn, lieferende, status)
        VALUES ($1,$2,'WAERME',$2,'2020-01-01','2022-12-31','ABGELEHNT')",
    )
    .bind(created.id)
    .bind(tenant)
    .execute(&pool)
    .await
    .unwrap();
    vertragd::workers::ablauf(&pool, &worker_config("other"))
        .await
        .unwrap();
    pg::update_vertrag_status(&pool, created.id, tenant, "ABGELAUFEN")
        .await
        .unwrap();

    // The enqueue fails.
    sqlx::query("ALTER TABLE event_outbox RENAME TO event_outbox_away")
        .execute(&pool)
        .await
        .unwrap();
    assert!(
        vertragd::workers::ablauf(&pool, &worker_config(tenant))
            .await
            .is_err()
    );
    sqlx::query("ALTER TABLE event_outbox_away RENAME TO event_outbox")
        .execute(&pool)
        .await
        .unwrap();
    let status = pg::fetch_vertrag(&pool, created.id, tenant)
        .await
        .unwrap()
        .unwrap()
        .status;
    assert_ne!(
        status, "ABGELAUFEN",
        "a contract closed without its event is never announced"
    );

    let cfg = worker_config(tenant);
    tokio::try_join!(
        vertragd::workers::ablauf(&pool, &cfg),
        vertragd::workers::ablauf(&pool, &cfg)
    )
    .expect("overlapping expiry sweeps");
    let status = pg::fetch_vertrag(&pool, created.id, tenant)
        .await
        .unwrap()
        .unwrap()
        .status;
    assert_eq!(status, "ABGELAUFEN");
    vertragd::workers::ablauf(&pool, &worker_config(tenant))
        .await
        .unwrap();
    let events: Vec<serde_json::Value> =
        sqlx::query_scalar("SELECT envelope FROM event_outbox WHERE ce_type = $1")
            .bind(mako_events::vertrag::BELIEFERUNG_BEENDET)
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(events.len(), 1);
    let event = &events[0];
    let id = created.id.to_string();
    assert_eq!(event["subject"], id);
    assert_eq!(event["partitionkey"], id);
    assert_eq!(event["correlationid"], id);
    assert_eq!(event["source"], mako_service::source("vertragd", tenant));
    assert_eq!(event["tenantid"], tenant);
    assert_eq!(event["dataclassification"], "confidential");
    assert_eq!(event["dataregulation"], "GDPR");
    assert_eq!(event["datacategory"], "standard");
    assert_eq!(
        event["dataschema"],
        "urn:open-utility-stack:product-lifecycle:1"
    );
    assert_eq!(
        event["data"],
        serde_json::json!({
            "profile": "product-lifecycle@1", "state": "terminated","previous_state":"active",
            "contract": format!("mako:vertrag/{}", created.vertrags_nr),
            "effective": {"date": "2020-06-30", "zone": "Europe/Berlin"},
            "product": {"id": id, "number": created.vertrags_nr},
            "sector": "other",
            "extensions": {"de.mako": {"type": mako_events::vertrag::BELIEFERUNG_BEENDET,
                                       "vertrag_id": id, "status":"ABGELAUFEN"}}
        })
    );
}

// ── Outbound queue bookkeeping ───────────────────────────────────────────────

/// A failing command is given up on after the shared budget, is listed for the
/// operator, and can be put back — by this tenant only.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_failing_task_dead_letters_then_can_be_requeued() {
    let (pool, _pg) = test_pool().await;
    let tenant = "9800000000017";
    let kunde = make_kunde(&pool, tenant).await;
    pg::insert_versorgungsvertrag(&pool, kunde, tenant, tenant, &vertrag_input("O-1"))
        .await
        .expect("create");
    assert_eq!(owed(&pool, tenant, "LIEFERBEGINN").await, 1);

    // processd answers 503 every time.
    let app = axum::Router::new().route(
        "/api/v1/start-supply",
        axum::routing::post(|| async { axum::http::StatusCode::SERVICE_UNAVAILABLE }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let peer = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    drain(&pool, &worker_against(tenant, &peer)).await;

    let dead = vertragd::outbound::list_dead_lettered(&pool, tenant, 10)
        .await
        .unwrap();
    assert_eq!(
        dead.len(),
        1,
        "the budget is spent and the operator sees it"
    );
    assert_eq!(dead[0].ce_type, "LIEFERBEGINN");
    assert_eq!(dead[0].attempts, FAST_ATTEMPTS);
    let id = dead[0].id;

    // Another tenant cannot requeue it.
    assert!(
        !vertragd::outbound::retry_dead_lettered(&pool, "9800000000099", id)
            .await
            .unwrap()
    );
    assert!(
        vertragd::outbound::retry_dead_lettered(&pool, tenant, id)
            .await
            .unwrap()
    );
    assert!(
        vertragd::outbound::list_dead_lettered(&pool, tenant, 10)
            .await
            .unwrap()
            .is_empty(),
        "the requeued task is no longer the operator's problem"
    );
    assert_eq!(owed(&pool, tenant, "LIEFERBEGINN").await, 1);
}

// ── The valid-time product assignment ────────────────────────────────────────

/// A billing period containing a Tarifwechsel must come back as **two** slices
/// that tile it exactly — that is the whole reason the assignment is temporal.
/// Asking only for the current product billed the entire period at whichever
/// tariff happened to be in force on the day the run executed.
///
/// The slice boundaries are SQL — a `daterange` overlap plus a `GREATEST`/`CASE`
/// clip — so only a real database proves them.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_period_containing_a_tarifwechsel_comes_back_as_two_tiling_slices() {
    let (pool, _pg) = test_pool().await;
    let tenant = "9800000000020";
    let kunde = make_kunde(&pool, tenant).await;
    let created =
        pg::insert_versorgungsvertrag(&pool, kunde, tenant, tenant, &vertrag_input("P-1"))
            .await
            .expect("create");
    let komp = created.komponenten[0].id;

    // The contract opened on STROM-BASIS-2026 from its Lieferbeginn.
    let mut conn = pool.acquire().await.unwrap();
    pg::produkte::tarifwechsel(
        &mut conn,
        tenant,
        komp,
        "STROM-NEU",
        time::macros::date!(2026 - 11 - 15),
        Some("Tarifwechsel"),
        Initiator::Lieferant,
        false,
        None,
    )
    .await
    .expect("tarifwechsel");

    let slices = pg::malo_slices(
        &pool,
        tenant,
        MALO,
        time::macros::date!(2026 - 11 - 01),
        time::macros::date!(2026 - 11 - 30),
    )
    .await
    .expect("slices");

    assert_eq!(slices.len(), 2, "the switch splits the period");
    assert_eq!(slices[0].product_code, "STROM-BASIS-2026");
    assert_eq!(slices[0].gueltig_von, time::macros::date!(2026 - 11 - 01));
    assert_eq!(
        slices[0].gueltig_bis,
        Some(time::macros::date!(2026 - 11 - 15)),
        "exclusive end — the 15th belongs to the new product, not to both"
    );
    assert_eq!(slices[1].product_code, "STROM-NEU");
    assert_eq!(slices[1].gueltig_von, time::macros::date!(2026 - 11 - 15));

    // The slices tile the period exactly: no day billed twice, none unpriced.
    let covered: i64 = slices
        .iter()
        .map(|s| (s.gueltig_bis.unwrap() - s.gueltig_von).whole_days())
        .sum();
    assert_eq!(covered, 30, "November has 30 days, each covered once");
}

/// A future-dated Tarifwechsel is simply a slice that starts in the future —
/// there is no pending state and nothing applies it on the day.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_future_tarifwechsel_is_invisible_until_it_starts() {
    let (pool, _pg) = test_pool().await;
    let tenant = "9800000000021";
    let kunde = make_kunde(&pool, tenant).await;
    let created =
        pg::insert_versorgungsvertrag(&pool, kunde, tenant, tenant, &vertrag_input("P-2"))
            .await
            .expect("create");
    let komp = created.komponenten[0].id;

    let mut conn = pool.acquire().await.unwrap();
    pg::produkte::tarifwechsel(
        &mut conn,
        tenant,
        komp,
        "STROM-NEU",
        time::macros::date!(2027 - 01 - 01),
        None,
        Initiator::Lieferant,
        false,
        None,
    )
    .await
    .expect("schedule");

    let vorher = pg::produkte::produkt_am(&pool, komp, time::macros::date!(2026 - 12 - 31))
        .await
        .unwrap()
        .expect("a product is in force");
    assert_eq!(vorher.product_code, "STROM-BASIS-2026");
    let nachher = pg::produkte::produkt_am(&pool, komp, time::macros::date!(2027 - 01 - 01))
        .await
        .unwrap()
        .expect("a product is in force");
    assert_eq!(nachher.product_code, "STROM-NEU");

    // And its § 41 Abs. 5 notice is owed, with the previous product named.
    let offen = pg::offene_preisanpassungen(&pool, tenant, time::macros::date!(2026 - 10 - 01))
        .await
        .expect("query");
    assert_eq!(offen.len(), 1);
    assert_eq!(offen[0].neues_produkt, "STROM-NEU");
    assert_eq!(
        offen[0].bisheriges_produkt.as_deref(),
        Some("STROM-BASIS-2026")
    );
    assert!(
        offen[0].haushaltskunde,
        "the query carries the § 3 Nr. 57 fact the notice period depends on"
    );
}

/// The database itself must refuse two products for one component on one day.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn overlapping_product_slices_are_unrepresentable() {
    let (pool, _pg) = test_pool().await;
    let tenant = "9800000000022";
    let kunde = make_kunde(&pool, tenant).await;
    let created =
        pg::insert_versorgungsvertrag(&pool, kunde, tenant, tenant, &vertrag_input("P-3"))
            .await
            .expect("create");
    let komp = created.komponenten[0].id;

    let clash = sqlx::query(
        "INSERT INTO komponenten_produkte (tenant, komp_id, product_code, gueltig_von, gueltig_bis)
         VALUES ($1, $2, 'STROM-X', DATE '2026-11-01', DATE '2027-01-01')",
    )
    .bind(tenant)
    .bind(komp)
    .execute(&pool)
    .await;
    assert!(
        clash.is_err(),
        "kp_no_overlap must refuse a slice overlapping the initial one"
    );

    // Abutting is not overlapping: the half-open range makes the end date the
    // first day of the next slice.
    let ok = sqlx::query(
        "UPDATE komponenten_produkte SET gueltig_bis = DATE '2027-01-01' WHERE komp_id = $1",
    )
    .bind(komp)
    .execute(&pool)
    .await;
    assert!(ok.is_ok());
    sqlx::query(
        "INSERT INTO komponenten_produkte (tenant, komp_id, product_code, gueltig_von)
         VALUES ($1, $2, 'STROM-X', DATE '2027-01-01')",
    )
    .bind(tenant)
    .bind(komp)
    .execute(&pool)
    .await
    .expect("abutting slices are fine");
}

/// A change dated behind a later one would silently reprice a period the
/// operator already decided about — and, for an announced change, one the
/// customer has been told about.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_replay_is_idempotent_and_a_backdated_change_is_refused() {
    let (pool, _pg) = test_pool().await;
    let tenant = "9800000000023";
    let kunde = make_kunde(&pool, tenant).await;
    let created =
        pg::insert_versorgungsvertrag(&pool, kunde, tenant, tenant, &vertrag_input("P-4"))
            .await
            .expect("create");
    let komp = created.komponenten[0].id;
    let mut conn = pool.acquire().await.unwrap();

    let wechsel = |c: &str, d: time::Date| (c.to_owned(), d);
    for (code, d) in [
        wechsel("STROM-NEU", time::macros::date!(2027 - 01 - 01)),
        wechsel("STROM-NEU", time::macros::date!(2027 - 01 - 01)),
    ] {
        pg::produkte::tarifwechsel(
            &mut conn,
            tenant,
            komp,
            &code,
            d,
            None,
            Initiator::Lieferant,
            false,
            None,
        )
        .await
        .expect("a replay of the same change must succeed");
    }
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM komponenten_produkte WHERE komp_id = $1")
        .bind(komp)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(n, 2, "the initial slice plus one change — not two changes");

    let backdated = pg::produkte::tarifwechsel(
        &mut conn,
        tenant,
        komp,
        "STROM-ALT",
        time::macros::date!(2026 - 12 - 01),
        None,
        Initiator::Lieferant,
        true,
        None,
    )
    .await;
    assert!(
        backdated.is_err(),
        "backdating behind a later change would reprice a decided period"
    );
}

// ── § 41 Abs. 5 EnWG — the notice, and who owes it ───────────────────────────

/// A deployment that renders the Preisänderungsanzeige itself, so the price
/// lines are the document's content.
fn worker_config_rendernd(tenant: &str) -> vertragd::config::VertragdConfig {
    let mut cfg = worker_config(tenant);
    cfg.outputd_url = Some("http://outputd.invalid".to_owned());
    cfg
}

/// A deployment with no `outputd`, so the CloudEvent is the notice.
fn worker_config(tenant: &str) -> vertragd::config::VertragdConfig {
    serde_json::from_value(serde_json::json!({
        "database": { "url": "postgres://unused-by-the-worker" },
        "tenant": tenant,
        "lf_mp_id": tenant,
        "processd_url": "http://processd.invalid",
        "accountingd_url": "http://accountingd.invalid",
        "edmd_url": "http://edmd.invalid",
        "allow_insecure_no_auth": true,
    }))
    .expect("worker config")
}

/// The announced price lines a valid notice states (§ 41 Abs. 5 Satz 3 EnWG).
fn umfang() -> serde_json::Value {
    serde_json::json!([{
        "bezeichnung": "Arbeitspreis",
        "einheit": "ct/kWh",
        "bisher": "31.20",
        "neu": "34.90",
    }])
}

async fn schedule_slice(
    pool: &PgPool,
    tenant: &str,
    komp: Uuid,
    ab: time::Date,
    initiator: Initiator,
    preise: Option<serde_json::Value>,
) {
    let mut conn = pool.acquire().await.unwrap();
    pg::produkte::tarifwechsel(
        &mut conn,
        tenant,
        komp,
        "STROM-NEU",
        ab,
        Some("Anpassung der Beschaffungskosten"),
        initiator,
        false,
        preise.as_ref(),
    )
    .await
    .expect("schedule");
}

async fn angekuendigt(pool: &PgPool, komp: Uuid) -> Vec<(bool, i32, Option<String>)> {
    sqlx::query_as::<_, (bool, i32, Option<String>)>(
        "SELECT preisanpassung_notif_sent, notif_versuche, notif_letzter_fehler
           FROM komponenten_produkte WHERE komp_id = $1 AND grund <> 'Vertragsschluss'",
    )
    .bind(komp)
    .fetch_all(pool)
    .await
    .expect("slice state")
}

async fn anzeigen(pool: &PgPool) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM event_outbox WHERE ce_type = $1")
        .bind(mako_events::vertrag::PREISAENDERUNG_ANKUENDIGUNG)
        .fetch_one(pool)
        .await
        .expect("count")
}

/// A slice whose notice cannot be made valid must not be recorded as notified.
///
/// This deployment renders the document, so the price lines are its content and
/// a slice scheduled without them cannot be announced. The change takes effect
/// on its Wirksamkeit whatever the worker did, so marking it sent before a
/// notice exists leaves the customer with a higher price, no
/// Preisänderungsanzeige, no § 41 Abs. 5 Satz 4 Sonderkündigungsrecht — and
/// nothing anywhere saying so. The attempt is recorded on the slice and the
/// sweep keeps owing it.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_notice_that_cannot_be_rendered_is_never_recorded_as_sent() {
    let (pool, _pg) = test_pool().await;
    mako_service::outbox::ensure_schema(&pool)
        .await
        .expect("outbox schema");
    let tenant = "9800000000030";
    let kunde = make_kunde(&pool, tenant).await;
    let created =
        pg::insert_versorgungsvertrag(&pool, kunde, tenant, tenant, &vertrag_input("P-41-1"))
            .await
            .expect("create");
    let komp = created.komponenten[0].id;
    let wirksam = mako_fristen::heute() + time::Duration::days(90);

    // Scheduled without the Umfang the rendered notice has to state.
    schedule_slice(&pool, tenant, komp, wirksam, Initiator::Lieferant, None).await;

    let cfg = worker_config_rendernd(tenant);
    vertragd::workers::preisanpassung(&pool, &cfg)
        .await
        .expect("the sweep survives a notice it cannot issue");

    let state = angekuendigt(&pool, komp).await;
    assert_eq!(state.len(), 1);
    let (sent, versuche, fehler) = &state[0];
    assert!(
        !sent,
        "no notice exists, so the slice must still owe one — this is the flag that decides \
         whether the customer is ever told"
    );
    assert_eq!(*versuche, 1, "the failed attempt is counted");
    assert!(
        fehler.as_deref().is_some_and(|f| f.contains("§ 41 Abs. 5")),
        "the recorded reason names what is missing, got {fehler:?}"
    );
    assert_eq!(
        anzeigen(&pool).await,
        0,
        "an announcement that states no Umfang is not a Preisänderungsanzeige and is not sent"
    );

    // And the sweep keeps owing it: a second run tries again.
    vertragd::workers::preisanpassung(&pool, &cfg)
        .await
        .expect("second sweep");
    assert_eq!(
        angekuendigt(&pool, komp).await[0].1,
        2,
        "retried, not dropped"
    );
}

/// Where the CloudEvent is the notice, the change is announced without price
/// lines — and the event says the Umfang is missing from it.
///
/// § 41 Abs. 5 Satz 3 EnWG is about what the *customer* is told, and the ERP
/// composing the letter holds the price sheets it is told from. Refusing the
/// change here would break that integration without any customer learning more.
/// `umfang_vollstaendig` is what keeps the absence from reading as "nothing
/// changed": a letter that states no Umfang is not a valid notice on any
/// channel, and the composer is the one who can still fix that.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_cloudevent_notice_is_issued_without_price_lines() {
    let (pool, _pg) = test_pool().await;
    mako_service::outbox::ensure_schema(&pool)
        .await
        .expect("outbox schema");
    let tenant = "9800000000038";
    let kunde = make_kunde(&pool, tenant).await;
    let created =
        pg::insert_versorgungsvertrag(&pool, kunde, tenant, tenant, &vertrag_input("P-41-8"))
            .await
            .expect("create");
    let komp = created.komponenten[0].id;
    let wirksam = mako_fristen::heute() + time::Duration::days(90);
    schedule_slice(&pool, tenant, komp, wirksam, Initiator::Lieferant, None).await;

    vertragd::workers::preisanpassung(&pool, &worker_config(tenant))
        .await
        .expect("sweep");

    assert!(
        angekuendigt(&pool, komp).await[0].0,
        "the notice went out — the ERP composes the letter"
    );
    assert_eq!(anzeigen(&pool).await, 1);
    let envelope: serde_json::Value =
        sqlx::query_scalar("SELECT envelope FROM event_outbox WHERE ce_type = $1")
            .bind(mako_events::vertrag::PREISAENDERUNG_ANKUENDIGUNG)
            .fetch_one(&pool)
            .await
            .expect("envelope");
    assert_eq!(
        envelope["dataschema"],
        "urn:open-utility-stack:product-notice:1"
    );
    assert_eq!(envelope["data"]["notice"], "price-change");
    assert!(envelope["data"].get("pass_through").is_none());
    let data = &envelope["data"]["extensions"]["de.mako"];
    assert_eq!(
        data.pointer("/umfang_vollstaendig"),
        Some(&serde_json::json!(false)),
        "the event says this service states no Umfang, so the composer must"
    );
    assert_eq!(
        data.pointer("/sonderkuendigungsrecht/besteht"),
        Some(&serde_json::json!(true)),
        "the § 41 Abs. 5 Satz 4 termination right is stated either way"
    );
    super::capture_sales_events(&pool).await;
}

/// With the Umfang stated, the notice goes out — once — and the slice is then
/// marked, in the same transaction that enqueued it.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn an_issuable_notice_is_sent_once_and_then_marked() {
    let (pool, _pg) = test_pool().await;
    mako_service::outbox::ensure_schema(&pool)
        .await
        .expect("outbox schema");
    let tenant = "9800000000031";
    let kunde = make_kunde(&pool, tenant).await;
    let created =
        pg::insert_versorgungsvertrag(&pool, kunde, tenant, tenant, &vertrag_input("P-41-2"))
            .await
            .expect("create");
    let komp = created.komponenten[0].id;
    let wirksam = mako_fristen::heute() + time::Duration::days(90);
    schedule_slice(
        &pool,
        tenant,
        komp,
        wirksam,
        Initiator::Lieferant,
        Some(umfang()),
    )
    .await;

    let cfg = worker_config(tenant);
    tokio::try_join!(
        vertragd::workers::preisanpassung(&pool, &cfg),
        vertragd::workers::preisanpassung(&pool, &cfg),
    )
    .expect("concurrent sweeps");

    assert!(angekuendigt(&pool, komp).await[0].0, "the notice went out");
    assert_eq!(anzeigen(&pool).await, 1);

    // The § 41 Abs. 5 Satz 4 termination right is stated in the notice itself.
    let envelope: serde_json::Value =
        sqlx::query_scalar("SELECT envelope FROM event_outbox WHERE ce_type = $1")
            .bind(mako_events::vertrag::PREISAENDERUNG_ANKUENDIGUNG)
            .fetch_one(&pool)
            .await
            .expect("envelope");
    let data = &envelope["data"]["extensions"]["de.mako"];
    assert_eq!(
        data.pointer("/sonderkuendigungsrecht/besteht"),
        Some(&serde_json::json!(true))
    );
    assert!(
        data.pointer("/umfang/0/neu").is_some(),
        "the notice carries the Umfang, so a recipient composing its own letter has it"
    );

    let revision = || {
        sqlx::query_scalar::<_, Uuid>(
            "SELECT notice_id FROM komponenten_produkte WHERE komp_id=$1 AND gueltig_von=$2",
        )
        .bind(komp)
        .bind(wirksam)
        .fetch_one(&pool)
    };
    let initial_revision = revision().await.unwrap();
    schedule_slice(
        &pool,
        tenant,
        komp,
        wirksam,
        Initiator::Lieferant,
        Some(umfang()),
    )
    .await;
    assert_eq!(revision().await.unwrap(), initial_revision);
    vertragd::workers::preisanpassung(&pool, &cfg)
        .await
        .expect("second sweep");
    assert_eq!(anzeigen(&pool).await, 1, "one change, one announcement");
    let mut vat = umfang();
    vat[0]["pass_through"] = serde_json::json!("vat-rate");
    schedule_slice(
        &pool,
        tenant,
        komp,
        wirksam,
        Initiator::Lieferant,
        Some(vat),
    )
    .await;
    vertragd::workers::preisanpassung(&pool, &worker_config_rendernd(tenant))
        .await
        .unwrap();
    assert_ne!(
        revision().await.unwrap(),
        initial_revision,
        "revised terms need a distinct document delivery key"
    );
    assert_eq!(anzeigen(&pool).await, 2);
    let pass: serde_json::Value = sqlx::query_scalar("SELECT envelope->'data' FROM event_outbox WHERE ce_type=$1 AND envelope->'data' ? 'pass_through'")
        .bind(mako_events::vertrag::PREISAENDERUNG_ANKUENDIGUNG).fetch_one(&pool).await.unwrap();
    assert_eq!(pass["pass_through"], serde_json::json!(["vat-rate"]));
    assert_eq!(
        pass["extensions"]["de.mako"]["sonderkuendigungsrecht"]["besteht"],
        false
    );
    super::capture_sales_events(&pool).await;
}

/// A tariff the customer asked for is not announced as one the supplier
/// imposed.
///
/// § 41 Abs. 5 Satz 1 EnWG binds a supplier exercising a reserved right to
/// change the contract, and Satz 4 gives the termination right *because* the
/// supplier exercised it. Announcing a customer's own switch tells them they
/// may cancel when the law gives them no such right.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_customer_initiated_switch_is_not_announced() {
    let (pool, _pg) = test_pool().await;
    mako_service::outbox::ensure_schema(&pool)
        .await
        .expect("outbox schema");
    let tenant = "9800000000032";
    let kunde = make_kunde(&pool, tenant).await;
    let created =
        pg::insert_versorgungsvertrag(&pool, kunde, tenant, tenant, &vertrag_input("P-41-3"))
            .await
            .expect("create");
    let komp = created.komponenten[0].id;
    let wirksam = mako_fristen::heute() + time::Duration::days(90);
    schedule_slice(&pool, tenant, komp, wirksam, Initiator::Kunde, None).await;

    let heute = mako_fristen::heute();
    assert!(
        pg::offene_preisanpassungen(&pool, tenant, heute)
            .await
            .expect("query")
            .is_empty(),
        "a switch the customer asked for owes no § 41 Abs. 5 notice, whatever the flag says"
    );

    vertragd::workers::preisanpassung(&pool, &worker_config(tenant))
        .await
        .expect("sweep");
    assert_eq!(
        anzeigen(&pool).await,
        0,
        "no Preisänderungsanzeige, and so no Sonderkündigungsrecht the customer does not have"
    );
}

/// A pending supplier notice survives a replay. Changing its initiator would
/// remove the customer's price notice and its termination right from the queue.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_replay_cannot_cancel_a_pending_price_change_notice() {
    let (pool, _pg) = test_pool().await;
    let tenant = "9800000000039";
    let kunde = make_kunde(&pool, tenant).await;
    let created =
        pg::insert_versorgungsvertrag(&pool, kunde, tenant, tenant, &vertrag_input("P-41-9"))
            .await
            .expect("create");
    let komp = created.komponenten[0].id;
    let heute = mako_fristen::heute();
    let wirksam = heute + time::Duration::days(90);
    schedule_slice(
        &pool,
        tenant,
        komp,
        wirksam,
        Initiator::Lieferant,
        Some(umfang()),
    )
    .await;
    assert_eq!(
        pg::offene_preisanpassungen(&pool, tenant, heute)
            .await
            .expect("query")
            .len(),
        1,
        "the supplier's price rise owes a notice"
    );

    let mut conn = pool.acquire().await.unwrap();
    let umgeschrieben = pg::produkte::tarifwechsel(
        &mut conn,
        tenant,
        komp,
        "STROM-NEU",
        wirksam,
        None,
        Initiator::Kunde,
        true,
        None,
    )
    .await;
    assert!(
        umgeschrieben.is_err(),
        "a pending Preisänderungsanzeige must not be cancelled by relabelling the change"
    );

    let offen = pg::offene_preisanpassungen(&pool, tenant, heute)
        .await
        .expect("query");
    assert_eq!(offen.len(), 1, "the notice is still owed");
    assert!(
        offen[0].angekuendigte_preise.is_some(),
        "and it still states the Umfang it was scheduled with"
    );

    // The ordinary replay — same initiator, a corrected product — still works,
    // and the obligation stays open.
    pg::produkte::tarifwechsel(
        &mut conn,
        tenant,
        komp,
        "STROM-NEU-KORRIGIERT",
        wirksam,
        None,
        Initiator::Lieferant,
        false,
        None,
    )
    .await
    .expect("a replay that keeps the initiator is the idempotent case");
    let offen = pg::offene_preisanpassungen(&pool, tenant, heute)
        .await
        .expect("query");
    assert_eq!(offen.len(), 1);
    assert_eq!(offen[0].neues_produkt, "STROM-NEU-KORRIGIERT");
}

/// A supplier-initiated change already in force whose notice never went out is
/// a breach, and the sweep has to be able to find it — the announcement query
/// only ever looks forward.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn an_unannounced_change_already_in_force_is_reported() {
    let (pool, _pg) = test_pool().await;
    let tenant = "9800000000033";
    let kunde = make_kunde(&pool, tenant).await;
    let heute = mako_fristen::heute();
    // Supply that started before today, so a change can already be in force.
    let mut input = vertrag_input("P-41-4");
    let start = heute - time::Duration::days(60);
    input.vertragsbeginn = start;
    input.komponenten[0].lieferbeginn = start;
    let created = pg::insert_versorgungsvertrag(&pool, kunde, tenant, tenant, &input)
        .await
        .expect("create");
    let komp = created.komponenten[0].id;

    // Written around the API, which refuses to schedule this.
    schedule_slice(
        &pool,
        tenant,
        komp,
        heute - time::Duration::days(1),
        Initiator::Lieferant,
        None,
    )
    .await;

    let breach = pg::unangekuendigt_wirksame(&pool, tenant, heute)
        .await
        .expect("query");
    assert_eq!(breach.len(), 1, "the price changed and nobody was told");
    assert_eq!(breach[0].komp_id, komp);
    assert!(
        pg::offene_preisanpassungen(&pool, tenant, heute)
            .await
            .expect("query")
            .is_empty(),
        "it can no longer be announced — its Wirksamkeit has passed"
    );
}

// ── DSGVO Art. 17 ─────────────────────────────────────────────────────────────

/// A live contract refuses erasure; each portal login needs its own pseudonym.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn erasure_waits_for_the_contract_to_end_and_survives_several_logins() {
    let (pool, _pg) = test_pool().await;
    let tenant = "9800000000013";
    let kunde = make_kunde(&pool, tenant).await;
    for sub in ["auth0|ceo", "auth0|buchhaltung"] {
        assert!(matches!(
            pg::upsert_identitaet(
                &pool,
                kunde,
                tenant,
                &pg::UpsertIdentitaetInput {
                    oidc_sub: sub.to_owned(),
                    email: Some(format!("{sub}@example.test")),
                    display_name: None,
                    standort_filter: None,
                },
                2,
            )
            .await
            .expect("identity"),
            pg::PortalWrite::Saved(_)
        ));
    }
    for scope in [tenant, "other-tenant"] {
        let other = make_kunde(&pool, scope).await;
        pg::insert_versorgungsvertrag(&pool, other, scope, tenant, &vertrag_input("other-account"))
            .await
            .unwrap();
    }
    let created =
        pg::insert_versorgungsvertrag(&pool, kunde, tenant, tenant, &vertrag_input("G-1"))
            .await
            .expect("create");
    activate(&pool, created.id).await;

    let refused = pg::anonymize_kunde(&pool, kunde, tenant, "dpo", None, false)
        .await
        .expect("query");
    match refused {
        vertragd::pg::gdpr::ErasureOutcome::Refused {
            laufende_vertraege, ..
        } => assert_eq!(laufende_vertraege.len(), 1, "the running contract is named"),
        other => panic!("erasure must wait for the contract to end, got {other:?}"),
    }

    sqlx::query("UPDATE versorgungsvertraege SET status='ABGELAUFEN' WHERE id=$1")
        .bind(created.id)
        .execute(&pool)
        .await
        .unwrap();

    sqlx::query("ALTER TABLE event_outbox RENAME TO unavailable_outbox")
        .execute(&pool)
        .await
        .unwrap();
    assert!(
        pg::anonymize_kunde(&pool, kunde, tenant, "dpo", None, false)
            .await
            .is_err()
    );
    let audit_count = || {
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM anonymization_log WHERE tenant=$1 AND customer_id=$2",
        )
        .bind(tenant)
        .bind(kunde)
        .fetch_one(&pool)
    };
    assert_eq!(audit_count().await.unwrap(), 0);
    sqlx::query("ALTER TABLE unavailable_outbox RENAME TO event_outbox")
        .execute(&pool)
        .await
        .unwrap();

    let erase = || {
        pg::anonymize_kunde(
            &pool,
            kunde,
            tenant,
            "dpo",
            Some("operator-only evidence"),
            false,
        )
    };
    let (a, b) = tokio::try_join!(erase(), erase()).expect("both erasure requests succeed");
    for outcome in [a, b] {
        assert!(matches!(
            outcome,
            pg::gdpr::ErasureOutcome::Anonymized { .. }
        ));
    }
    assert_eq!(audit_count().await.unwrap(), 1);
    let events: Vec<serde_json::Value> =
        sqlx::query_scalar("SELECT envelope FROM event_outbox WHERE ce_type=$1")
            .bind(mako_events::vertrag::PARTY_ERASED)
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(events.len(), 1);
    let event = &events[0];
    assert_eq!(event["dataschema"], "urn:open-utility-stack:erasure:1");
    assert!(event.get("subject").is_none());
    assert!(event.get("partitionkey").is_none());
    assert_eq!(event["correlationid"], event["id"]);
    assert_eq!(
        event["data"],
        serde_json::json!({
            "profile":"erasure@1", "subject":{"kind":"party","scheme":"mako","id":kunde},
            "also_known_as":[{"kind":"contract","scheme":"mako","id":format!("mako:vertrag/{}",created.vertrags_nr)}],
            "basis":"request","erased_at":event["time"]
        })
    );
    let private = serde_json::json!({"notizen": "late update"});
    let patch = serde_json::from_value(private.clone()).unwrap();
    assert!(
        !pg::update_kunde(&pool, kunde, tenant, &patch)
            .await
            .unwrap()
    );
    assert!(
        !pg::upsert_person(&pool, kunde, tenant, private.clone())
            .await
            .unwrap()
    );
    assert!(
        !pg::upsert_zahlungsinformation(&pool, kunde, tenant, &private)
            .await
            .unwrap()
    );
    let framework = pg::insert_rahmenvertrag(&pool, kunde, tenant, &framework_input())
        .await
        .unwrap_err();
    let supply =
        pg::insert_versorgungsvertrag(&pool, kunde, tenant, tenant, &vertrag_input("late"))
            .await
            .unwrap_err();
    for error in [framework, supply] {
        assert!(error.is::<pg::vertraege::ContractOwnerConflict>());
    }
    // A direct import bypasses the service. A repeat erasure must still clean it.
    sqlx::query("UPDATE kunden SET notizen='new private note' WHERE id=$1")
        .bind(kunde)
        .execute(&pool)
        .await
        .unwrap();
    erase().await.unwrap();
    assert_eq!(audit_count().await.unwrap(), 2);

    let subs: Vec<String> =
        sqlx::query_scalar("SELECT oidc_sub FROM kunden_identitaeten WHERE customer_id=$1")
            .bind(kunde)
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(subs.len(), 2);
    assert!(subs.iter().all(|s| s.starts_with("anon:")));
    assert_ne!(subs[0], subs[1], "each login gets its own pseudonym");

    let emails: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM kunden_identitaeten WHERE customer_id=$1 AND email IS NOT NULL",
    )
    .bind(kunde)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(emails, 0);

    // The contract row survives for § 147 Abs. 3 AO, without its personal data.
    let (adresse, count): (Option<serde_json::Value>, i64) = sqlx::query_as(
        "SELECT standort_adresse, count(*) OVER () FROM versorgungsvertraege WHERE customer_id=$1",
    )
    .bind(kunde)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(count, 1, "the commercial record is retained");
    assert!(adresse.is_none(), "the supply address is personal data too");
    super::capture_sales_events(&pool).await;
}

// ── Sammelrechnung site enumeration ──────────────────────────────────────────

fn framework_input() -> pg::CreateRahmenvertragInput {
    pg::CreateRahmenvertragInput {
        gueltig_von: time::macros::date!(2026 - 01 - 01),
        gueltig_bis: None,
        kuendigungsfrist_monate: None,
        auto_renewal: None,
        renewal_monate: None,
        preisanpassungsformel: None,
        portfolio_rabatt_prozent: None,
        rechnungsstellung: Some("SAMMEL".to_owned()),
        sammelrechnung_intervall: None,
        erp_rahmenvertrag_id: Some("RV-1".to_owned()),
        angebot_id: None,
        notizen: None,
    }
}

/// Every site of a Rahmenvertrag must report the product **that site** is on.
/// Reading the contract's `bundle_code` here gave billingd a bundle name where
/// it needed a tariff, and gave every site of the framework the same one.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn each_sammelrechnung_site_reports_its_own_product() {
    let (pool, _pg) = test_pool().await;
    let tenant = "9800000000014";
    let kunde = make_kunde(&pool, tenant).await;
    let rahmen = pg::insert_rahmenvertrag(&pool, kunde, tenant, &framework_input())
        .await
        .expect("rahmenvertrag");

    for (i, (malo, produkt)) in [
        (MALO, "STROM-NORD-2026"),
        ("51238696782", "STROM-SUED-2026"),
    ]
    .into_iter()
    .enumerate()
    {
        let mut input = vertrag_input(&format!("RV-SITE-{i}"));
        // Supply a year ahead of the run date, not on a fixed calendar date
        // that the run date eventually passes.
        let start = mako_fristen::heute() + time::Duration::days(365);
        input.vertragsbeginn = start;
        input.komponenten[0].lieferbeginn = start;
        input.rahmenvertrag_id = Some(rahmen);
        input.bundle_code = Some("KONZERN-BUNDLE".to_owned());
        input.standort_bezeichnung = Some(format!("Werk {i}"));
        input.komponenten[0].malo_id = Some(malo.to_owned());
        input.komponenten[0].product_code = produkt.to_owned();
        let created = pg::insert_versorgungsvertrag(&pool, kunde, tenant, tenant, &input)
            .await
            .expect("site");
        activate(&pool, created.id).await;
    }

    // The sites' supply starts in the future, so no product is in force today —
    // and they must still be enumerated, because a bundle that silently omits a
    // site under-bills it.
    let sites = pg::list_rahmenvertrag_malos(&pool, rahmen, tenant)
        .await
        .expect("sites");
    assert_eq!(
        sites.len(),
        2,
        "every site of the framework contract appears"
    );
    assert!(
        sites.iter().all(|s| s.product_code.is_none()),
        "supply has not started, so no product is in force today"
    );

    // Once supply is running, each site reports its own product — reading the
    // contract's `bundle_code` here named a bundle where billing needed a
    // tariff, and gave every site of the framework the same one.
    sqlx::query("UPDATE komponenten_produkte SET gueltig_von = heute() - 1")
        .execute(&pool)
        .await
        .unwrap();
    let mut sites = pg::list_rahmenvertrag_malos(&pool, rahmen, tenant)
        .await
        .expect("sites");
    sites.sort_by(|a, b| a.product_code.cmp(&b.product_code));
    assert_eq!(sites[0].product_code.as_deref(), Some("STROM-NORD-2026"));
    assert_eq!(sites[1].product_code.as_deref(), Some("STROM-SUED-2026"));
    assert!(
        sites
            .iter()
            .all(|s| s.product_code.as_deref() != Some("KONZERN-BUNDLE")),
        "the bundle name is not a tariff"
    );
}

// ── Auto-renewal (§ 309 Nr. 9 lit. b BGB) ────────────────────────────────────

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn notice_dates_distinguish_fixed_terms_renewal_and_price_guarantees() {
    let (pool, _pg) = test_pool().await;
    mako_service::outbox::ensure_schema(&pool).await.unwrap();
    let tenant = "notice-dates";
    let customer = make_kunde(&pool, tenant).await;
    let today = mako_fristen::heute();
    let guarantee = today + time::Duration::days(5);
    let term = today + time::Duration::days(15);
    let cfg = worker_config(tenant);
    for renew in [false, true] {
        let mut input = vertrag_input(if renew { "renew" } else { "fixed" });
        input.vertragsende = Some(term);
        input.auto_renewal = Some(renew);
        input.renewal_monate = Some(12);
        input.preisgarantie_bis = Some(guarantee);
        let created = pg::insert_versorgungsvertrag(&pool, customer, tenant, tenant, &input)
            .await
            .unwrap();
        activate(&pool, created.id).await;
    }
    for _ in 0..3 {
        vertragd::workers::ablauf(&pool, &cfg).await.unwrap();
        vertragd::workers::auto_renewal(&pool, &cfg).await.unwrap();
    }
    let events: Vec<serde_json::Value>=sqlx::query_scalar("SELECT envelope->'data' FROM event_outbox WHERE envelope->>'dataschema'='urn:open-utility-stack:product-notice:1' ORDER BY envelope#>>'{data,notice}'")
        .fetch_all(&pool).await.unwrap();
    assert_eq!(events.len(), 2);
    for (event, (notice, effective)) in events
        .iter()
        .zip([("renewed", term.next_day().unwrap()), ("term-ends", term)])
    {
        assert_eq!(event["notice"], notice);
        assert_eq!(
            event["effective"],
            serde_json::json!({"date":effective.to_string(),"zone":"Europe/Berlin"})
        );
        assert!(event.get("pass_through").is_none());
    }
    super::capture_sales_events(&pool).await;
}

/// A consumer contract that renews must end up **unbefristet** with at most a
/// month's notice. Extending it by another fixed term is the clause § 309 Nr. 9
/// lit. b BGB forbids, and it is the customer who discovers that.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_consumer_contract_renews_into_an_open_ended_one() {
    let (pool, _pg) = test_pool().await;
    let tenant = "9800000000015";
    let kunde = make_kunde(&pool, tenant).await;
    let mut input = vertrag_input("R-1");
    input.vertragsende = Some(time::macros::date!(2026 - 10 - 31));
    input.auto_renewal = Some(true);
    input.renewal_monate = Some(12);
    input.kuendigungsfrist_monate = Some(3);
    let created = pg::insert_versorgungsvertrag(&pool, kunde, tenant, tenant, &input)
        .await
        .expect("create");
    activate(&pool, created.id).await;

    let today = time::macros::date!(2026 - 11 - 01);
    let overdue = pg::find_auto_renewal_overdue(&pool, tenant, today)
        .await
        .expect("overdue");
    assert_eq!(overdue.len(), 1);
    assert!(
        overdue[0].haushaltskunde,
        "the query carries the § 3 Nr. 57 fact"
    );

    let neu = vertragd::domain::verlaengerung(
        overdue[0].haushaltskunde,
        overdue[0].vertragsende,
        overdue[0].renewal_monate,
        today,
    );
    pg::apply_auto_renewal(&pool, created.id, neu)
        .await
        .expect("renew");

    let after = pg::fetch_vertrag(&pool, created.id, tenant)
        .await
        .unwrap()
        .unwrap();
    assert!(
        after.vertragsende.is_none(),
        "the term is gone, not extended"
    );
    assert_eq!(after.kuendigungsfrist_monate, 1, "§ 309 Nr. 9 lit. b BGB");
    assert!(
        !after.auto_renewal,
        "an open-ended contract has nothing left to renew"
    );
}

/// The operator's customer search: three letters of a surname find it, a
/// Kundennummer prefix finds it, a whole MaLo-ID of a Lieferstelle finds it,
/// a typed `%` matches only a literal percent sign, and another tenant's
/// customer is never a hit.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_customer_search_finds_by_name_number_and_malo_and_nothing_wider() {
    let (pool, _pg) = test_pool().await;
    let erika = make_kunde(&pool, "t1").await;
    sqlx::query(
        r#"UPDATE kunden SET kunden_nr = 'K-10042',
               person = '{"vorname": "Erika", "nachname": "Mustermann"}'
           WHERE id = $1"#,
    )
    .bind(erika)
    .execute(&pool)
    .await
    .expect("name");
    pg::insert_versorgungsvertrag(&pool, erika, "t1", "t1", &vertrag_input("ERP-SEARCH"))
        .await
        .expect("contract");
    let other_tenant = make_kunde(&pool, "t2").await;
    sqlx::query(r#"UPDATE kunden SET person = '{"nachname": "Mustermann"}' WHERE id = $1"#)
        .bind(other_tenant)
        .execute(&pool)
        .await
        .expect("name");

    let names = |hits: &[pg::kunden::KundeTreffer]| -> Vec<Option<String>> {
        hits.iter().map(|h| h.name.clone()).collect()
    };
    let by_surname = pg::kunden::search_kunden(&pool, "t1", "mus", 21)
        .await
        .expect("search");
    assert_eq!(
        names(&by_surname),
        vec![Some("Erika Mustermann".to_owned())]
    );
    assert_eq!(by_surname[0].lieferstellen, 1);

    let by_number = pg::kunden::search_kunden(&pool, "t1", "K-100", 21)
        .await
        .expect("search");
    assert_eq!(by_number.len(), 1);

    let by_malo = pg::kunden::search_kunden(&pool, "t1", MALO, 21)
        .await
        .expect("search");
    assert_eq!(
        by_malo.len(),
        1,
        "a Lieferstelle's MaLo-ID finds its customer"
    );

    let wildcard = pg::kunden::search_kunden(&pool, "t1", "%%%", 21)
        .await
        .expect("search");
    assert!(
        wildcard.is_empty(),
        "a typed % is a literal, never „everyone\""
    );
    let any_word_any_case = pg::kunden::search_kunden(&pool, "t1", "ERI", 21)
        .await
        .expect("search");
    assert_eq!(
        any_word_any_case.len(),
        1,
        "the first name, typed in capitals"
    );
    let mid_word = pg::kunden::search_kunden(&pool, "t1", "ter", 21)
        .await
        .expect("search");
    assert!(
        mid_word.is_empty(),
        "a match starts a word, never inside one"
    );
    // A customer matching both the MaLo and the text occupies one place on
    // the page. The ID breaks ties even when no customer number is assigned.
    let second = make_kunde(&pool, "t1").await;
    let third = make_kunde(&pool, "t1").await;
    sqlx::query(
        "UPDATE kunden SET kunden_nr = NULL, person = jsonb_build_object('nachname', $1::text)
          WHERE id = ANY($2)",
    )
    .bind(MALO)
    .bind(&[erika, second, third][..])
    .execute(&pool)
    .await
    .expect("matching names");
    let mut ordered = [erika, second, third];
    ordered.sort();
    for limit in [2, 3, 4] {
        let page = pg::kunden::search_kunden(&pool, "t1", MALO, limit)
            .await
            .expect("combined search");
        assert_eq!(
            page.iter().map(|hit| hit.id.as_str()).collect::<Vec<_>>(),
            ordered
                .iter()
                .take(limit as usize)
                .map(ToString::to_string)
                .collect::<Vec<_>>()
        );
        for hit in page {
            assert_eq!(hit.lieferstellen, i64::from(hit.id == erika.to_string()));
        }
    }
}

/// The search is answered from `kunden_suche` with the pattern bound as a
/// parameter, as sqlx sends it: a B-tree `LIKE` index needs a constant prefix
/// at plan time, so a generic plan over one would read every customer per
/// keystroke at two million of them.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_customer_search_is_an_index_lookup_with_a_bound_pattern() {
    let (pool, _pg) = test_pool().await;
    // A tenant of 50 000 customers, analysed — on an empty table every plan
    // is an index scan on the tenant and proves nothing.
    sqlx::query(
        r#"INSERT INTO kunden (tenant, kunden_nr, kundentyp, person)
           SELECT 't1', 'K-' || g, 'B2C',
                  jsonb_build_object('vorname', 'Vorname' || g, 'nachname', 'Nachname' || g)
             FROM generate_series(1, 50000) g"#,
    )
    .execute(&pool)
    .await
    .expect("customers");
    sqlx::query("ANALYZE kunden")
        .execute(&pool)
        .await
        .expect("analyze");
    let mut conn = pool.acquire().await.expect("connection");
    sqlx::query("SET plan_cache_mode = force_generic_plan")
        .execute(&mut *conn)
        .await
        .expect("set");
    sqlx::query(
        "PREPARE suche(text, text) AS \
         SELECT id FROM kunden WHERE tenant = $1 AND suchtext LIKE $2 ESCAPE '\\'",
    )
    .execute(&mut *conn)
    .await
    .expect("prepare");
    let plan: Vec<(String,)> = sqlx::query_as("EXPLAIN EXECUTE suche('t1', '% mus%')")
        .fetch_all(&mut *conn)
        .await
        .expect("explain");
    let plan = plan
        .into_iter()
        .map(|(l,)| l)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(plan.contains("kunden_suche"), "{plan}");
}

/// The operator's view of one customer: the card's fields, every Lieferstelle
/// with its dates and status, and nothing from another tenant.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_kunde_view_lists_each_lieferstelle_and_stays_in_its_tenant() {
    let (pool, _pg) = test_pool().await;
    let erika = make_kunde(&pool, "t1").await;
    sqlx::query(
        r#"UPDATE kunden SET kunden_nr = 'K-10042',
               person = '{"vorname": "Erika", "nachname": "Mustermann"}'
           WHERE id = $1"#,
    )
    .bind(erika)
    .execute(&pool)
    .await
    .expect("name");
    pg::insert_versorgungsvertrag(&pool, erika, "t1", "t1", &vertrag_input("ERP-VIEW"))
        .await
        .expect("contract");

    let view = pg::kunden::fetch_kunde_view(&pool, erika, "t1")
        .await
        .expect("read")
        .expect("found");
    assert_eq!(view.name.as_deref(), Some("Erika Mustermann"));
    assert_eq!(view.kunden_nr.as_deref(), Some("K-10042"));
    assert_eq!(view.lieferstellen.len(), 1);
    assert_eq!(view.lieferstellen_gesamt, 1);
    let stelle = &view.lieferstellen[0];
    assert_eq!(stelle.malo_id, MALO);
    assert_eq!(
        stelle.lieferbeginn, "2026-10-01",
        "a business date stays YYYY-MM-DD"
    );
    assert_eq!(stelle.lieferende, None);

    assert!(
        pg::kunden::fetch_kunde_view(&pool, erika, "t2")
            .await
            .expect("read")
            .is_none(),
        "another tenant's customer is not found"
    );
}

/// Every Lieferstelle in ANGEMELDET is listed with its customer, however
/// recent: whether it is late is makod's deadline, not an age counted here —
/// a threshold of days hid every Anmeldung younger than it.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn every_anmeldung_is_listed_with_its_customer_and_no_age_filter() {
    let (pool, _pg) = test_pool().await;
    let erika = make_kunde(&pool, "t1").await;
    sqlx::query(r#"UPDATE kunden SET person = '{"vorname": "Erika", "nachname": "Mustermann"}' WHERE id = $1"#)
        .bind(erika)
        .execute(&pool)
        .await
        .expect("name");
    pg::insert_versorgungsvertrag(&pool, erika, "t1", "t1", &vertrag_input("ERP-ANM"))
        .await
        .expect("contract");
    sqlx::query("UPDATE vertragskomponenten SET status = 'ANGEMELDET', updated_at = now() WHERE malo_id = $1")
        .bind(MALO)
        .execute(&pool)
        .await
        .expect("angemeldet");

    let seite = pg::list_anmeldungen(&pool, "t1", false, 200)
        .await
        .expect("list");
    assert_eq!(
        seite.anmeldungen.len(),
        1,
        "an Anmeldung made a moment ago is listed"
    );
    assert_eq!(seite.gesamt, 1);
    assert_eq!(seite.anmeldungen[0].malo_id, MALO);
    assert_eq!(
        seite.anmeldungen[0].name.as_deref(),
        Some("Erika Mustermann")
    );
    let ohne = pg::list_anmeldungen(&pool, "t1", true, 200)
        .await
        .expect("list");
    assert_eq!(ohne.gesamt, 1, "no makod process carries it yet");
    sqlx::query("UPDATE vertragskomponenten SET mako_process_id = gen_random_uuid()::TEXT WHERE malo_id = $1")
        .bind(MALO)
        .execute(&pool)
        .await
        .expect("accepted");
    let ohne = pg::list_anmeldungen(&pool, "t1", true, 200)
        .await
        .expect("list");
    assert_eq!(ohne.gesamt, 0, "a process carries it now");
    let andere = pg::list_anmeldungen(&pool, "t2", false, 200)
        .await
        .expect("list");
    assert!(andere.anmeldungen.is_empty());
    assert_eq!(andere.gesamt, 0, "an empty page counts nothing");

    // A worklist page names its rows in one call: the known MaLo resolves, an
    // unknown one is absent, and another tenant sees neither.
    let namen = pg::kunden_zu_malos(&pool, "t1", &[MALO.to_owned(), "41203768152".to_owned()])
        .await
        .expect("names");
    assert_eq!(namen.len(), 1);
    assert_eq!(namen[0].name.as_deref(), Some("Erika Mustermann"));
    assert_eq!(namen[0].status, "ANGEMELDET");
    assert!(
        pg::kunden_zu_malos(&pool, "t2", &[MALO.to_owned()])
            .await
            .expect("names")
            .is_empty()
    );
}

pub(crate) type PgContainer =
    testcontainers::ContainerAsync<testcontainers_modules::postgres::Postgres>;

// ── Messstellenverträge (§ 9, § 10 MsbG) ─────────────────────────────────────

/// The WiM Kündigung MSB is answered from this row, so two simultaneously
/// active contracts for the same MSB and Messlokation are not representable:
/// the answer would depend on row order.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_second_overlapping_messstellenvertrag_is_refused() {
    use vertragd::pg::{UpsertMessstellenvertragInput, upsert_messstellenvertrag};

    let (pool, _pg) = test_pool().await;
    let tenant = "9900357000004";
    let melo = "DE0000000001234567890000000000001";
    let msb = "9900000000003";

    upsert_messstellenvertrag(
        &pool,
        tenant,
        melo,
        msb,
        &UpsertMessstellenvertragInput {
            vertragsbeginn: time::macros::date!(2024 - 01 - 01),
            kuendigungsfrist_monate: 1,
            customer_id: None,
            kuendigung_zum: None,
            kuendigung_eingang: None,
            frueher_moeglich: None,
            beendet_am: None,
        },
    )
    .await
    .expect("first contract");

    // A second MSB at the same Messlokation is lawful — an MSB-Wechsel is
    // exactly that — as long as the terms do not overlap.
    let other = upsert_messstellenvertrag(
        &pool,
        tenant,
        melo,
        "4012345000023",
        &UpsertMessstellenvertragInput {
            vertragsbeginn: time::macros::date!(2024 - 01 - 01),
            kuendigungsfrist_monate: 1,
            customer_id: None,
            kuendigung_zum: None,
            kuendigung_eingang: None,
            frueher_moeglich: None,
            beendet_am: None,
        },
    )
    .await;
    assert!(other.is_ok(), "a different MSB is a different contract");

    // A second *open* term for the same MSB is what the exclusion constraint
    // refuses, and the repository must reach it rather than quietly rewriting
    // the running contract — the handler answers 409 from this error.
    let clash = upsert_messstellenvertrag(
        &pool,
        tenant,
        melo,
        msb,
        &UpsertMessstellenvertragInput {
            vertragsbeginn: time::macros::date!(2025 - 06 - 01),
            kuendigungsfrist_monate: 1,
            customer_id: None,
            kuendigung_zum: None,
            kuendigung_eingang: None,
            frueher_moeglich: None,
            beendet_am: None,
        },
    )
    .await;
    assert!(
        clash.is_err(),
        "msv_no_overlap must refuse a second open term for the same MSB"
    );

    // The same MSB returning after its first contract ended is an ordinary
    // MSB-Wechsel each way. The second term is a second row, and the first
    // survives: it is the evidence that the MSB held the Messlokation then.
    upsert_messstellenvertrag(
        &pool,
        tenant,
        melo,
        msb,
        &UpsertMessstellenvertragInput {
            vertragsbeginn: time::macros::date!(2024 - 01 - 01),
            kuendigungsfrist_monate: 1,
            customer_id: None,
            kuendigung_zum: None,
            kuendigung_eingang: None,
            frueher_moeglich: None,
            beendet_am: Some(time::macros::date!(2025 - 06 - 30)),
        },
    )
    .await
    .expect("end the first term");
    upsert_messstellenvertrag(
        &pool,
        tenant,
        melo,
        msb,
        &UpsertMessstellenvertragInput {
            vertragsbeginn: time::macros::date!(2026 - 01 - 01),
            kuendigungsfrist_monate: 1,
            customer_id: None,
            kuendigung_zum: None,
            kuendigung_eingang: None,
            frueher_moeglich: None,
            beendet_am: None,
        },
    )
    .await
    .expect("a later, non-overlapping term is a second contract");

    let terms: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM messstellenvertraege
         WHERE tenant = $1 AND melo_id = $2 AND msb_mp_id = $3",
    )
    .bind(tenant)
    .bind(melo)
    .bind(msb)
    .fetch_one(&pool)
    .await
    .expect("count");
    assert_eq!(terms, 2, "the earlier contract must not be overwritten");

    // Which of the two answers a Kündigung follows the Stichtag, not the row
    // order: the later term must not speak for a day before it began.
    use vertragd::pg::find_messstellenvertrag;
    let waehrend_des_ersten = find_messstellenvertrag(
        &pool,
        tenant,
        melo,
        msb,
        time::macros::date!(2025 - 01 - 15),
    )
    .await
    .expect("lookup")
    .expect("row");
    assert_eq!(
        waehrend_des_ersten.vertragsbeginn,
        time::macros::date!(2024 - 01 - 01)
    );
    let heute = find_messstellenvertrag(
        &pool,
        tenant,
        melo,
        msb,
        time::macros::date!(2026 - 06 - 01),
    )
    .await
    .expect("lookup")
    .expect("row");
    assert_eq!(
        heute.vertragsbeginn,
        time::macros::date!(2026 - 01 - 01),
        "the running term answers once it has begun"
    );
}

/// `E_0200` needs three distinct readings, and the store must keep them apart:
/// no row (`ZC9`), a live contract with its next admissible date (`E15`/`Z12`),
/// and one already terminated (`Z34`).
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_contract_round_trips_the_three_e0200_readings() {
    use vertragd::pg::{
        UpsertMessstellenvertragInput, find_messstellenvertrag, record_kuendigung,
        upsert_messstellenvertrag,
    };

    let (pool, _pg) = test_pool().await;
    let tenant = "9900357000004";
    let melo = "DE0000000001234567890000000000002";
    let msb = "9900000000003";

    assert!(
        find_messstellenvertrag(
            &pool,
            tenant,
            melo,
            msb,
            time::macros::date!(2026 - 03 - 15)
        )
        .await
        .expect("lookup")
        .is_none(),
        "no contract is the ZC9 case, not an error"
    );

    upsert_messstellenvertrag(
        &pool,
        tenant,
        melo,
        msb,
        &UpsertMessstellenvertragInput {
            vertragsbeginn: time::macros::date!(2024 - 01 - 01),
            kuendigungsfrist_monate: 3,
            customer_id: None,
            kuendigung_zum: None,
            kuendigung_eingang: None,
            frueher_moeglich: None,
            beendet_am: None,
        },
    )
    .await
    .expect("upsert");

    let stichtag = time::macros::date!(2026 - 03 - 15);
    let live = find_messstellenvertrag(&pool, tenant, melo, msb, stichtag)
        .await
        .expect("lookup")
        .expect("row");
    assert_eq!(
        live.naechstmoeglich(stichtag, false),
        Some(time::macros::date!(2026 - 06 - 15)),
        "a business customer keeps the contractual three months"
    );
    assert_eq!(
        live.naechstmoeglich(stichtag, true),
        Some(time::macros::date!(2026 - 04 - 15)),
        "§ 309 Nr. 9 lit. c BGB caps a consumer at one month"
    );

    assert!(
        record_kuendigung(
            &pool,
            tenant,
            melo,
            msb,
            time::macros::date!(2026 - 03 - 15),
            time::macros::date!(2026 - 06 - 15),
        )
        .await
        .expect("record")
    );
    let gekuendigt = find_messstellenvertrag(&pool, tenant, melo, msb, stichtag)
        .await
        .expect("lookup")
        .expect("row");
    assert_eq!(
        gekuendigt.kuendigung_zum,
        Some(time::macros::date!(2026 - 06 - 15))
    );
    assert_eq!(
        gekuendigt.naechstmoeglich(stichtag, false),
        None,
        "a terminated contract has no next date — E_0200 answers Z34"
    );

    // A Stichtag before the contract began has no contract to answer about, and
    // that is the ZC9 case — distinct from the Z29 one above, which reports a
    // term that existed and ended.
    assert!(
        find_messstellenvertrag(
            &pool,
            tenant,
            melo,
            msb,
            time::macros::date!(2023 - 12 - 31)
        )
        .await
        .expect("lookup")
        .is_none(),
        "a term recorded for a later start must not answer for an earlier day"
    );
}

/// A ready database for tests that build the daemon from its URL.
pub(crate) async fn pg_container() -> (PgPool, String, PgContainer) {
    use sqlx::ConnectOptions as _;
    let (pool, container) = mako_test_support::postgres::postgres(10).await;
    let url = pool.connect_options().to_url_lossy().to_string();
    (pool, url, container)
}

// ── Leader election for the daily lifecycle workers ──────────────────────────

/// Two replicas must not both run a lifecycle worker in the same cycle.
///
/// Before this, `spawn_all` spawned three unguarded loops: every replica ran
/// every worker every 23 hours. Per-contract idempotency serialises repeats of
/// the same run, but two instances that read the same unmarked slice in the same
/// second both build a § 41 Abs. 5 EnWG Preisanpassungsanzeige and both enqueue
/// it — a doubled statutory notice to the customer, and a doubled outbound task
/// behind it.
///
/// The lock is session-level, so this test needs two *connections*: it takes one
/// from the pool exactly as a second replica would.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn only_one_replica_runs_a_lifecycle_worker() {
    let (pool, _pg) = test_pool().await;

    for worker in vertragd::workers::Worker::all() {
        let key = worker.lock_key();
        let mut first = pg::try_worker_lock(&pool, key)
            .await
            .unwrap_or_else(|| panic!("{} must win an uncontended lock", worker.name()));

        // The second replica does not get it, and does not block waiting either.
        assert!(
            pg::try_worker_lock(&pool, key).await.is_none(),
            "{}: a second replica must skip the cycle, not run it too",
            worker.name()
        );

        // …and once the holder is done the lock is free again, so the next
        // cycle is not locked out until a pod restarts.
        pg::release_worker_lock(&mut first, key).await;
        drop(first);
        let mut again = pg::try_worker_lock(&pool, key)
            .await
            .unwrap_or_else(|| panic!("{}: the lock must be reusable", worker.name()));
        pg::release_worker_lock(&mut again, key).await;
    }
}

/// The three workers hold **three different** locks: a slow Preisanpassung run
/// must not stop the Ablauf sweep from closing supply that has run out.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_lifecycle_workers_do_not_contend_with_one_another() {
    let (pool, _pg) = test_pool().await;

    let mut held = Vec::new();
    for worker in vertragd::workers::Worker::all() {
        let key = worker.lock_key();
        let guard = pg::try_worker_lock(&pool, key).await.unwrap_or_else(|| {
            panic!(
                "{} must not contend with a worker already running",
                worker.name()
            )
        });
        held.push((key, guard));
    }
    for (key, mut guard) in held {
        pg::release_worker_lock(&mut guard, key).await;
    }
}

/// `run_once_locked` reports the skip rather than silently doing the work.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_locked_out_worker_reports_the_skip() {
    let (pool, _pg) = test_pool().await;
    let worker = vertragd::workers::Worker::Preisanpassung;
    let mut held = pg::try_worker_lock(&pool, worker.lock_key())
        .await
        .expect("hold the lock as the other replica");

    let cfg = worker_config("9900000000001");
    let ran = worker
        .run_once_locked(&pool, &cfg)
        .await
        .expect("a skipped cycle is not an error");
    assert!(
        !ran,
        "the cycle must be skipped while another replica holds it"
    );

    pg::release_worker_lock(&mut held, worker.lock_key()).await;
    drop(held);

    let ran = worker
        .run_once_locked(&pool, &cfg)
        .await
        .expect("the cycle runs once the lock is free");
    assert!(ran, "the lock is released, so this replica runs the cycle");
}

// ── Reading-order dedupe key carries the reading date ────────────────────────

/// A Kündigung withdrawn and re-issued to a different Lieferende must move the
/// Schlussablesung with it.
///
/// The reading order's key carries its date (`ABLESUNG_ENDE:{komp}:{datum}`):
/// keyed on the component alone, the second enqueue would collide with the
/// first and vanish, `edmd` would keep the order for the *withdrawn* date, and
/// the Schlussrechnung would be built from a reading on the wrong day — with
/// nothing logged, because "already queued" is indistinguishable from success.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_reading_order_is_keyed_by_its_date() {
    use vertragd::outbound;

    let (pool, _pg) = test_pool().await;
    let tenant = "9900000000001";
    let kunde = make_kunde(&pool, tenant).await;
    let vertrag =
        pg::insert_versorgungsvertrag(&pool, kunde, tenant, tenant, &vertrag_input("ERP-ABL-1"))
            .await
            .expect("create contract");
    let komp = vertrag.komponenten.first().expect("one component").id;

    let first = time::macros::date!(2027 - 03 - 31);
    let second = time::macros::date!(2027 - 06 - 30);

    let mut conn = pool.acquire().await.expect("connection");
    assert!(
        outbound::enqueue_superseding(
            &mut conn,
            tenant,
            &outbound::ablesung(komp, "51238696781", "STROM", true, first),
        )
        .await
        .expect("first order"),
    );

    // A replay of the *same* date is still one order.
    assert!(
        !outbound::enqueue_superseding(
            &mut conn,
            tenant,
            &outbound::ablesung(komp, "51238696781", "STROM", true, first),
        )
        .await
        .expect("replay"),
        "a same-date re-enqueue is a replay, not a second reading order"
    );

    // A different date is a different order, and it must be written.
    assert!(
        outbound::enqueue_superseding(
            &mut conn,
            tenant,
            &outbound::ablesung(komp, "51238696781", "STROM", true, second),
        )
        .await
        .expect("re-issued order"),
        "a re-issued Kündigung must reach edmd with the new Lieferende"
    );

    // …and exactly one order is pending: the superseded one is gone rather than
    // dispatched alongside it.
    let pending: Vec<(String, serde_json::Value)> = sqlx::query_as(
        "SELECT event_id, envelope->'body' FROM event_outbox
          WHERE kind = 'command' AND ce_type = 'ABLESUNG_ENDE'
            AND starts_with(event_id, $1 || '/ABLESUNG_ENDE:' || $2::text)
            AND delivered_at IS NULL AND dead_lettered_at IS NULL",
    )
    .bind(tenant)
    .bind(komp)
    .fetch_all(&pool)
    .await
    .expect("read queue");
    assert_eq!(pending.len(), 1, "{pending:?}");
    assert_eq!(
        pending[0].1["geplant_am"].as_str(),
        Some("2027-06-30"),
        "edmd must be told the date that now applies: {pending:?}"
    );
    assert!(
        pending[0].0.ends_with(":2027-06-30"),
        "the key names the date: {}",
        pending[0].0
    );
}

// ── The outbound worker: a delivered call is never repeated ──────────────────

/// Calls one stand-in peer received, per path.
type Calls = std::sync::Arc<std::sync::Mutex<Vec<String>>>;

/// `processd`, `edmd` and `accountingd` in one stand-in: each records the call
/// and answers the way the real service does — `start-supply` and
/// `reading-orders` with a JSON body, `PUT /accounts/…` with `204` and none.
async fn peers() -> (String, Calls) {
    peers_with_ack(serde_json::json!({ "process_id": "P-1" })).await
}

async fn peers_with_ack(ack: serde_json::Value) -> (String, Calls) {
    use axum::{
        Json,
        http::StatusCode,
        routing::{post, put},
    };
    let calls: Calls = std::sync::Arc::default();
    let record = |calls: Calls, what: &'static str| {
        move || {
            calls.lock().unwrap().push(what.to_owned());
        }
    };
    let (a, b, c) = (
        record(calls.clone(), "start-supply"),
        record(calls.clone(), "reading-orders"),
        record(calls.clone(), "accounts"),
    );
    let app = axum::Router::new()
        .route(
            "/api/v1/start-supply",
            post(move || async move {
                a();
                Json(ack)
            }),
        )
        .route(
            "/api/v1/reading-orders",
            post(move || async move {
                b();
                Json(serde_json::json!({ "id": Uuid::new_v4() }))
            }),
        )
        .route(
            "/api/v1/accounts/{malo}",
            put(move || async move {
                c();
                StatusCode::NO_CONTENT
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), calls)
}

fn worker_against(tenant: &str, peer: &str) -> vertragd::config::VertragdConfig {
    let mut cfg = worker_config(tenant);
    cfg.processd_url = peer.to_owned();
    cfg.edmd_url = peer.to_owned();
    cfg.accountingd_url = peer.to_owned();
    cfg
}

/// The attempt budget the tests drain under.
const FAST_ATTEMPTS: i16 = 3;

/// Run every outbound worker until nothing is due, making every retry due at
/// once so the backoff cannot hide a repeat.
async fn drain(pool: &PgPool, cfg: &vertragd::config::VertragdConfig) {
    let fast = mako_service::outbox::OutboxConfig {
        max_attempts: FAST_ATTEMPTS,
        backoff: vec![std::time::Duration::ZERO],
        lease: std::time::Duration::ZERO,
        ..Default::default()
    };
    let workers: Vec<_> = vertragd::outbound::workers(pool, cfg)
        .into_iter()
        .map(|w| w.with_config(fast.clone()))
        .collect();
    for _ in 0..20 {
        let mut handled = 0;
        for w in &workers {
            handled += w.flush_once().await.expect("flush");
        }
        if handled == 0 {
            return;
        }
    }
}

/// A follow-up write that fails after a successful POST does not repeat the
/// POST.
///
/// The UTILMD 55001 and the reading order have reached their peer once the
/// call answered; the follow-up only records that locally. Retrying the claimed
/// task because the follow-up failed sends the NB a second Anmeldung and
/// `edmd` a second reading order.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_failed_follow_up_does_not_repeat_a_delivered_call() {
    let (pool, _pg) = test_pool().await;
    let tenant = "9800000000032";
    let kunde = make_kunde(&pool, tenant).await;
    let created =
        pg::insert_versorgungsvertrag(&pool, kunde, tenant, tenant, &vertrag_input("F-1"))
            .await
            .expect("create");
    let komp = created.komponenten[0].id;
    vertragd::outbound::enqueue(
        &mut pool.acquire().await.unwrap(),
        tenant,
        &vertragd::outbound::ablesung(
            komp,
            MALO,
            "STROM",
            false,
            time::macros::date!(2026 - 10 - 01),
        ),
    )
    .await
    .expect("enqueue the Beginnablesung");

    // Every follow-up write to the component fails from here on.
    sqlx::raw_sql(
        "CREATE FUNCTION refuse() RETURNS trigger LANGUAGE plpgsql AS
           $$ BEGIN RAISE EXCEPTION 'follow-up refused'; END $$;
         CREATE TRIGGER refuse BEFORE UPDATE ON vertragskomponenten
           FOR EACH ROW EXECUTE FUNCTION refuse();",
    )
    .execute(&pool)
    .await
    .expect("install the refusing trigger");

    let (peer, calls) = peers().await;
    drain(&pool, &worker_against(tenant, &peer)).await;

    let calls = calls.lock().unwrap().clone();
    assert_eq!(
        calls.iter().filter(|c| *c == "start-supply").count(),
        1,
        "one UTILMD 55001, however the follow-up went: {calls:?}"
    );
    assert_eq!(
        calls.iter().filter(|c| *c == "reading-orders").count(),
        1,
        "one reading order: {calls:?}"
    );
    let open: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM event_outbox
          WHERE kind = 'command' AND starts_with(event_id, $1 || '/')
            AND delivered_at IS NULL",
    )
    .bind(tenant)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(open, 0, "a delivered task is complete");
    let noted: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM event_outbox
          WHERE starts_with(event_id, $1 || '/') AND last_error LIKE '%follow-up%'",
    )
    .bind(tenant)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(noted >= 1, "the failed follow-up is recorded on the task");
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_delivered_anmeldung_requires_a_process_reference_without_resending() {
    let (pool, _pg) = test_pool().await;
    let tenant = "missing-ack";
    let lf = "9800000000032";
    let kunde = make_kunde(&pool, tenant).await;
    let created = pg::insert_versorgungsvertrag(&pool, kunde, tenant, lf, &vertrag_input("ACK"))
        .await
        .unwrap();
    let (peer, calls) = peers_with_ack(serde_json::json!({"process_id":" "})).await;
    let mut worker = worker_against(tenant, &peer);
    worker.lf_mp_id = lf.into();
    drain(&pool, &worker).await;
    drain(&pool, &worker).await;
    assert_eq!(
        calls
            .lock()
            .unwrap()
            .iter()
            .filter(|c| *c == "start-supply")
            .count(),
        1
    );
    let status: (String, Option<String>) = sqlx::query_as(
        "SELECT status, mako_process_id FROM vertragskomponenten WHERE vertrag_id=$1",
    )
    .bind(created.id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(status, ("ANGELEGT".into(), None));
    assert_eq!(owed(&pool, tenant, "LIEFERBEGINN").await, 0);
    let error: String = sqlx::query_scalar(
        "SELECT last_error FROM event_outbox WHERE starts_with(event_id, $1 || '/') AND ce_type='LIEFERBEGINN'"
    ).bind(tenant).fetch_one(&pool).await.unwrap();
    assert!(error.contains("process_id"));
}

/// A `204` from `accountingd` is a success.
///
/// `PUT /api/v1/accounts/{malo_id}` answers `204 No Content`, and parsing an
/// empty body as JSON turned the created account into eight retries and a
/// dead-letter.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_204_completes_the_abrechnungskonto_task() {
    let (pool, _pg) = test_pool().await;
    let tenant = "9800000000033";
    let kunde = make_kunde(&pool, tenant).await;
    let created =
        pg::insert_versorgungsvertrag(&pool, kunde, tenant, tenant, &vertrag_input("A-1"))
            .await
            .expect("create");
    sqlx::query("DELETE FROM event_outbox WHERE starts_with(event_id, $1 || '/')")
        .bind(tenant)
        .execute(&pool)
        .await
        .unwrap();
    vertragd::outbound::enqueue(
        &mut pool.acquire().await.unwrap(),
        tenant,
        &vertragd::outbound::abrechnungskonto(created.komponenten[0].id, MALO, tenant),
    )
    .await
    .expect("enqueue");

    let (peer, calls) = peers().await;
    drain(&pool, &worker_against(tenant, &peer)).await;

    let (completed, attempts, dead): (bool, i16, bool) = sqlx::query_as(
        "SELECT delivered_at IS NOT NULL, attempts, dead_lettered_at IS NOT NULL
           FROM event_outbox WHERE starts_with(event_id, $1 || '/')",
    )
    .bind(tenant)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(completed, "the account was created; the task is done");
    assert_eq!(attempts, 1, "on the first attempt");
    assert!(!dead);
    assert_eq!(calls.lock().unwrap().len(), 1);
}

// ── The GeLi Gas Anmeldung NN 44001 carries the contract's facts ──────────────

/// A gas component of `vertrag_input`, with or without the 44001's facts.
fn gas_vertrag(erp_id: &str, facts: bool) -> pg::CreateVersorgungsvertragInput {
    use mako_markt::utilmd_stammdaten::{NetznutzungZahler, Netznutzungsvertrag};
    let mut input = vertrag_input(erp_id);
    input.abrechnungszyklus = Some("MONATLICH".to_owned());
    let k = &mut input.komponenten[0];
    k.sparte = "GAS".to_owned();
    k.nb_mp_id = Some("9800000000001".to_owned());
    k.product_code = "GAS-BASIS-2026".to_owned();
    if facts {
        k.lieferbeginn_anlass = Some(vertragd::domain::Lieferbeginnanlass::Wechsel);
        k.netznutzungsvertrag = Some(Netznutzungsvertrag::LieferantNb);
        k.netznutzung_zahler = Some(NetznutzungZahler::Lieferant);
        k.gemeinderabatt_prozent = Some(rust_decimal::Decimal::ZERO);
    } else {
        k.lieferbeginn_anlass = None;
    }
    input
}

/// The Kunde as vertragd stores him: a BO4E `Geschaeftspartner` with an address.
async fn gas_kunde(pool: &PgPool, tenant: &str) -> Uuid {
    let id = make_kunde(pool, tenant).await;
    sqlx::query("UPDATE kunden SET geschaeftspartner=$2 WHERE id=$1")
        .bind(id)
        .bind(serde_json::json!({
            "_typ": "GESCHAEFTSPARTNER",
            "vorname": "Erika",
            "nachname": "Mustermann",
            "adresse": {
                "strasse": "Hauptstraße", "hausnummer": "1",
                "postleitzahl": "50667", "ort": "Köln", "landescode": "DE"
            }
        }))
        .execute(pool)
        .await
        .expect("store the Geschaeftspartner");
    id
}

/// The Lieferbeginn task of a gas contract is the `start-supply-gas` body
/// processd reads, with every contract fact of the 44001 in it.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_gas_contract_enqueues_the_full_anmeldung() {
    let (pool, _pg) = test_pool().await;
    let tenant = "t-gas";
    let kunde = gas_kunde(&pool, tenant).await;
    let created =
        pg::insert_versorgungsvertrag(&pool, kunde, tenant, tenant, &gas_vertrag("GAS-1", true))
            .await
            .expect("a full gas contract is created");
    assert_eq!(created.dispatched, 1);

    let payload: serde_json::Value = sqlx::query_scalar(
        "SELECT envelope FROM event_outbox
          WHERE starts_with(event_id, $1 || '/') AND ce_type = 'LIEFERBEGINN'",
    )
    .bind(tenant)
    .fetch_one(&pool)
    .await
    .expect("the task");
    assert_eq!(payload["path"], "/api/v1/start-supply-gas");
    let req: processd::server::StartSupplyGasRequest =
        mako_service::json_from_value(payload["body"].clone()).expect("processd's request");
    assert_eq!(req.transaktionsgrund.as_deref(), Some("E03"));
    assert_eq!(req.abrechnungsintervall_monate, Some(1));
    assert_eq!(req.haushaltskunde, Some(true));
    let k = req.kunde.expect("the Kunde");
    assert_eq!(k.nachname.as_deref(), Some("Mustermann"));
    assert!(k.anmeldung_maengel().is_empty());
}

/// The Lieferbeginn task of a Strom contract is the `start-supply` body
/// processd reads, with the `SG4 STS+7` its Anlass decides and the Kunde's
/// facts the 55001 makes Muss (UTILMD AHB Strom 2.2 Kap. 8.2); a contract
/// without its Anlass or its Grundlage nach EnFG is refused naming them, and
/// nothing is written.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_strom_contract_enqueues_the_full_anmeldung() {
    let (pool, _pg) = test_pool().await;
    let tenant = "t-strom";
    let kunde = make_kunde(&pool, tenant).await;
    let mut input = vertrag_input("STROM-1");
    input.komponenten[0].lieferbeginn_anlass = Some(vertragd::domain::Lieferbeginnanlass::Umzug);
    let created = pg::insert_versorgungsvertrag(&pool, kunde, tenant, tenant, &input)
        .await
        .expect("a full Strom contract is created");
    assert_eq!(created.dispatched, 1);
    let payload: serde_json::Value = sqlx::query_scalar(
        "SELECT envelope FROM event_outbox
          WHERE starts_with(event_id, $1 || '/') AND ce_type = 'LIEFERBEGINN'",
    )
    .bind(tenant)
    .fetch_one(&pool)
    .await
    .expect("the task");
    assert_eq!(payload["path"], "/api/v1/start-supply");
    let req: processd::server::StartSupplyRequest =
        mako_service::json_from_value(payload["body"].clone()).expect("processd's request");
    assert_eq!(req.transaktionsgrund, "E01");
    assert_eq!(req.haushaltskunde, Some(true));
    assert_eq!(req.enfg_grundlage.as_deref(), Some("ZG1"));
    let k = req.kunde.expect("the Kunde");
    assert!(k.anmeldung_maengel().is_empty());

    let mut ohne = vertrag_input("STROM-2");
    ohne.komponenten[0].lieferbeginn_anlass = None;
    ohne.komponenten[0].enfg_grundlage = None;
    let err = pg::insert_versorgungsvertrag(&pool, kunde, tenant, tenant, &ohne)
        .await
        .expect_err("refused");
    let msg = err.to_string();
    for named in ["lieferbeginn_anlass", "enfg_grundlage", "55001"] {
        assert!(msg.contains(named), "{named}: {msg}");
    }
    let n: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM versorgungsvertraege WHERE tenant=$1 AND erp_contract_id='STROM-2'",
    )
    .bind(tenant)
    .fetch_one(&pool)
    .await
    .expect("count");
    assert_eq!(n, 0);
}

/// A gas contract that does not state the 44001's facts is refused naming
/// them, and nothing is written.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_gas_contract_without_the_anmeldung_facts_is_refused() {
    let (pool, _pg) = test_pool().await;
    let tenant = "t-gas-2";
    let kunde = make_kunde(&pool, tenant).await;
    sqlx::query("UPDATE kunden SET geschaeftspartner=NULL WHERE id=$1")
        .bind(kunde)
        .execute(&pool)
        .await
        .expect("a Kunde without a name");
    let err =
        pg::insert_versorgungsvertrag(&pool, kunde, tenant, tenant, &gas_vertrag("GAS-2", false))
            .await
            .expect_err("refused");
    let msg = err.to_string();
    for named in [
        "lieferbeginn_anlass",
        "netznutzungsvertrag",
        "gemeinderabatt_prozent",
        "the name",
    ] {
        assert!(msg.contains(named), "{named}: {msg}");
    }
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM versorgungsvertraege WHERE tenant=$1")
        .bind(tenant)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(n, 0, "the transaction rolled back");
}

// ── The § 14a EnWG module state ──────────────────────────────────────────────

/// **Invariant: a MaLo's § 14a module state is stored and served per period.**
///
/// `billingd` selects the Modul 1/2/3 reductions from this answer, so a
/// change of module inside a billing period must come back as two slices that
/// tile it, and a combination BK8-22/010-A does not offer must come back as
/// recorded — the billing engine refuses it, the store does not drop a module.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_sect14a_module_state_is_stored_and_served_per_period() {
    use pg::Sect14aModul::{Modul1, Modul2, Modul3};
    let (pool, _pg) = test_pool().await;
    let tenant = "9800000000021";
    let kunde = make_kunde(&pool, tenant).await;
    pg::insert_versorgungsvertrag(&pool, kunde, tenant, tenant, &vertrag_input("S-1"))
        .await
        .expect("create");
    let record = |module: Vec<pg::Sect14aModul>, ab| {
        let pool = pool.clone();
        async move {
            pg::record_sect14a(
                &pool,
                tenant,
                MALO,
                &pg::Sect14aInput {
                    module,
                    gueltig_ab: ab,
                },
            )
            .await
        }
    };

    record(vec![Modul1], time::macros::date!(2026 - 10 - 01))
        .await
        .expect("Modul 1");
    // Modul 3 beside Modul 1 from mid-November, stated in any order.
    let stored = record(
        vec![Modul3, Modul1, Modul3],
        time::macros::date!(2026 - 11 - 15),
    )
    .await
    .expect("Modul 1 + 3");
    assert_eq!(stored, vec!["MODUL_1", "MODUL_3"], "sorted, each once");

    let slices = pg::malo_sect14a(
        &pool,
        tenant,
        MALO,
        time::macros::date!(2026 - 11 - 01),
        time::macros::date!(2026 - 11 - 30),
    )
    .await
    .expect("slices");
    assert_eq!(slices.len(), 2, "the change splits the period: {slices:?}");
    assert_eq!(slices[0].module, vec!["MODUL_1"]);
    assert_eq!(
        slices[0].gueltig_bis,
        Some(time::macros::date!(2026 - 11 - 15))
    );
    assert_eq!(slices[1].module, vec!["MODUL_1", "MODUL_3"]);
    assert_eq!(
        slices[1].gueltig_bis,
        Some(time::macros::date!(2026 - 12 - 01)),
        "clipped to the asked period, exclusive"
    );

    // A history is not rewritten from before a later state.
    let refused = record(vec![Modul2], time::macros::date!(2026 - 11 - 01)).await;
    assert!(
        matches!(refused, Err(pg::Sect14aError::SpaetererStand(_))),
        "{refused:?}"
    );

    // An unoffered combination is recorded as stated.
    record(vec![Modul2, Modul3], time::macros::date!(2026 - 12 - 01))
        .await
        .expect("recorded as stated");
    let december = pg::malo_sect14a(
        &pool,
        tenant,
        MALO,
        time::macros::date!(2026 - 12 - 01),
        time::macros::date!(2026 - 12 - 31),
    )
    .await
    .expect("slices");
    assert_eq!(december.len(), 1);
    assert_eq!(december[0].module, vec!["MODUL_2", "MODUL_3"]);

    assert!(matches!(
        record(Vec::new(), time::macros::date!(2027 - 01 - 01)).await,
        Err(pg::Sect14aError::KeinModul)
    ));
    assert!(matches!(
        pg::record_sect14a(
            &pool,
            tenant,
            "51238696020",
            &pg::Sect14aInput {
                module: vec![Modul1],
                gueltig_ab: time::macros::date!(2026 - 10 - 01),
            },
        )
        .await,
        Err(pg::Sect14aError::KeineKomponente(_))
    ));
}

/// umbrella-handoff/SR-217. A portal login cannot change customer or broaden its site scope through a customer update.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn portal_subject_ownership_survives_collisions_and_erasure() {
    use mako_service::oidc::{OidcVerifier, demo};
    use pg::PortalWrite;
    use std::sync::Arc;
    use tower::ServiceExt as _;
    let (pool, _db) = test_pool().await;
    let tenant = demo::TENANT;
    let other = "south";
    let owner = make_kunde(&pool, tenant).await;
    let second = make_kunde(&pool, tenant).await;
    let foreign = make_kunde(&pool, other).await;
    let mut login = pg::UpsertIdentitaetInput {
        oidc_sub: "oidc|shared".into(),
        email: None,
        display_name: None,
        standort_filter: Some("office".into()),
    };
    for (id, scope) in [(owner, tenant), (foreign, other)] {
        assert!(matches!(
            pg::upsert_identitaet(&pool, id, scope, &login, 1)
                .await
                .unwrap(),
            PortalWrite::Saved(_)
        ));
    }
    login.standort_filter = None;
    assert_eq!(
        pg::upsert_identitaet(&pool, second, tenant, &login, 1)
            .await
            .unwrap(),
        PortalWrite::SubjectTaken
    );
    assert_eq!(
        pg::upsert_identitaet(&pool, owner, other, &login, 1)
            .await
            .unwrap(),
        PortalWrite::CustomerNotFound
    );
    let primary: pg::CreateKundeInput = serde_json::from_value(serde_json::json!({
        "kundentyp":"B2C","oidc_sub":"oidc|shared","erp_customer_id":"primary"
    }))
    .unwrap();
    assert_eq!(
        pg::upsert_kunde(&pool, tenant, &primary, 1).await.unwrap(),
        PortalWrite::SubjectTaken
    );
    let updated = sqlx::query("UPDATE kunden SET erp_customer_id='primary' WHERE id IN ($1,$2)")
        .bind(owner)
        .bind(foreign)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(updated.rows_affected(), 2);
    assert_eq!(
        pg::upsert_kunde(&pool, tenant, &primary, 1).await.unwrap(),
        PortalWrite::Saved(owner)
    );
    assert_eq!(
        pg::fetch_identitaet_by_sub(&pool, &login.oidc_sub, tenant)
            .await
            .unwrap()
            .unwrap()
            .standort_filter
            .as_deref(),
        Some("office")
    );
    assert!(
        sqlx::query(
            "INSERT INTO kunden_identitaeten (tenant,customer_id,oidc_sub) VALUES ($1,$2,'another')"
        )
        .bind(other)
        .bind(owner)
        .execute(&pool)
        .await
        .is_err()
    );
    let identity: Uuid = sqlx::query_scalar("UPDATE kunden_identitaeten SET eingeladen_am=now(), letzter_login=now() WHERE customer_id=$1 RETURNING id")
        .bind(owner).fetch_one(&pool).await.unwrap();
    let mut cfg: vertragd::config::VertragdConfig =
        toml::from_str(include_str!("../../../../deploy/demo/vertragd.toml")).unwrap();
    cfg.allow_insecure_no_auth = false;
    let app = vertragd::handlers::router(
        Arc::new(vertragd::handlers::Ctx {
            pool: pool.clone(),
            cfg: Arc::new(cfg),
            http: reqwest::Client::new(),
        }),
        Arc::new(
            mako_service::cedar::CedarEnforcer::from_policy_str(include_str!(
                "../../policies/vertragd.cedar"
            ))
            .unwrap(),
        ),
    )
    .layer(axum::Extension(mako_service::oidc::ExpectedTenant(
        tenant.to_owned(),
    )))
    .layer(axum::Extension(OidcVerifier::from_jwks_for_testing(
        demo::ISSUER,
        demo::AUDIENCE,
        demo::jwks(),
    )));
    let operator = demo::persona("lf").unwrap();
    let erase = async |id: Uuid, persona: Option<&demo::Persona>| {
        let mut request = axum::http::Request::post(format!("/api/v1/kunden/{id}/anonymize"));
        if let Some(persona) = persona {
            request = request.header("authorization", format!("Bearer {}", demo::mint(persona)));
        }
        app.clone()
            .oneshot(request.body(axum::body::Body::empty()).unwrap())
            .await
            .unwrap()
            .status()
            .as_u16()
    };
    assert_eq!(erase(owner, None).await, 401);
    assert_eq!(erase(owner, demo::persona("nb")).await, 403);
    assert_eq!(erase(foreign, Some(operator)).await, 404);
    assert_eq!(erase(owner, Some(operator)).await, 200);
    let audits: Vec<(String, Uuid, String)> =
        sqlx::query_as("SELECT tenant, customer_id, requested_by FROM anonymization_log")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(
        audits,
        [(tenant.to_owned(), owner, operator.sub.to_owned())]
    );
    let remaining: Vec<Uuid> =
        sqlx::query_scalar("SELECT id FROM kunden WHERE erp_customer_id='primary'")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(remaining, [foreign]);
    assert_eq!(
        pg::upsert_identitaet(&pool, owner, tenant, &login, 1)
            .await
            .unwrap(),
        PortalWrite::CustomerNotFound
    );
    pg::update_letzter_login(&pool, identity, tenant)
        .await
        .unwrap();
    assert!(sqlx::query_scalar::<_, bool>("SELECT NOT aktiv AND eingeladen_am IS NULL AND letzter_login IS NULL FROM kunden_identitaeten WHERE id=$1")
        .bind(identity).fetch_one(&pool).await.unwrap());
    assert!(
        pg::fetch_kunde_by_sub(&pool, &login.oidc_sub, tenant)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        pg::fetch_identitaet_by_sub(&pool, &login.oidc_sub, other)
            .await
            .unwrap()
            .unwrap()
            .customer_id,
        foreign
    );
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn portal_subject_addition_and_reactivation_share_the_last_seat() {
    use pg::PortalWrite;
    let (pool, _db) = test_pool().await;
    let tenant = "north";
    let owner = make_kunde(&pool, tenant).await;
    let login = |sub: &str| pg::UpsertIdentitaetInput {
        oidc_sub: sub.into(),
        email: None,
        display_name: None,
        standort_filter: None,
    };
    let a = login("first");
    let b = login("second");
    assert!(matches!(
        pg::upsert_identitaet(&pool, owner, tenant, &a, 1)
            .await
            .unwrap(),
        PortalWrite::Saved(_)
    ));
    assert!(
        pg::deactivate_identitaet_by_sub(&pool, owner, tenant, &a.oidc_sub)
            .await
            .unwrap()
    );
    let (first, second) = tokio::try_join!(
        pg::upsert_identitaet(&pool, owner, tenant, &a, 1),
        pg::upsert_identitaet(&pool, owner, tenant, &b, 1)
    )
    .unwrap();
    assert!(matches!(
        (first, second),
        (PortalWrite::Saved(_), PortalWrite::LimitReached)
            | (PortalWrite::LimitReached, PortalWrite::Saved(_))
    ));
    assert_eq!(
        pg::list_identitaeten(&pool, owner, tenant)
            .await
            .unwrap()
            .len(),
        1
    );
}

/// A customer can have an inactive component at the visible site and active supply elsewhere.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn portal_subject_requires_active_supply_on_the_scoped_contract() {
    let (pool, _db) = test_pool().await;
    let tenant = "north";
    let owner = make_kunde(&pool, tenant).await;
    let login = pg::UpsertIdentitaetInput {
        oidc_sub: "oidc|office".into(),
        email: None,
        display_name: None,
        standort_filter: Some("office".into()),
    };
    assert!(matches!(
        pg::upsert_identitaet(&pool, owner, tenant, &login, 1)
            .await
            .unwrap(),
        pg::PortalWrite::Saved(_)
    ));
    let mut contract = vertrag_input("scoped");
    contract.standort_bezeichnung = Some("store".into());
    let created = pg::insert_versorgungsvertrag(&pool, owner, tenant, tenant, &contract)
        .await
        .unwrap();
    activate(&pool, created.id).await;
    let read = || pg::fetch_kunde_by_sub(&pool, &login.oidc_sub, tenant);
    let view = read().await.unwrap().unwrap();
    assert_eq!(view.contract_count, 0);
    assert!(view.active_malo_ids.is_empty());
    sqlx::query("UPDATE versorgungsvertraege SET standort_bezeichnung='office' WHERE id=$1")
        .bind(created.id)
        .execute(&pool)
        .await
        .unwrap();
    let view = read().await.unwrap().unwrap();
    assert_eq!(view.contract_count, 1);
    assert_eq!(view.active_malo_ids, [MALO]);
    assert!(
        pg::deactivate_identitaet_by_sub(&pool, owner, tenant, &login.oidc_sub)
            .await
            .unwrap()
    );
    assert!(read().await.unwrap().is_none());
}

/// A Marktlokation outlives its customers: the login learns its own supply
/// periods and that somebody else was supplied there, never whose or when.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_portal_login_learns_only_its_own_supply_periods() {
    use time::macros::date;
    let (pool, _db) = test_pool().await;
    let tenant = "north";
    let before = make_kunde(&pool, tenant).await;
    let after = make_kunde(&pool, tenant).await;
    let supply =
        async |kunde: Uuid, erp: &str, status: &str, ab: time::Date, bis: Option<time::Date>| {
            let contract =
                pg::insert_versorgungsvertrag(&pool, kunde, tenant, tenant, &vertrag_input(erp))
                    .await
                    .unwrap();
            sqlx::query(
                "UPDATE vertragskomponenten SET status=$2, lieferbeginn=$3, lieferende=$4
              WHERE vertrag_id=$1",
            )
            .bind(contract.id)
            .bind(status)
            .bind(ab)
            .bind(bis)
            .execute(&pool)
            .await
            .unwrap();
            contract.id
        };
    let read = async |kunde: Uuid| {
        pg::fetch_occupancy(&pool, tenant, kunde, MALO, None)
            .await
            .unwrap()
    };
    supply(
        before,
        "before",
        "BEENDET",
        date!(2025 - 01 - 01),
        Some(date!(2026 - 03 - 31)),
    )
    .await;
    assert!(read(before).await.sole_occupant);
    let own = supply(after, "after", "AKTIV", date!(2026 - 04 - 01), None).await;

    let view = read(after).await;
    assert!(!view.sole_occupant);
    let [s] = view.supplies.as_slice() else {
        panic!("one own supply: {:?}", view.supplies);
    };
    assert_eq!(
        (s.vertrag_id, s.lieferbeginn, s.lieferende),
        (own, date!(2026 - 04 - 01), None)
    );
    let view = read(before).await;
    assert!(!view.sole_occupant);
    assert_eq!(view.supplies.len(), 1);
    assert_eq!(view.supplies[0].lieferende, Some(date!(2026 - 03 - 31)));
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn contract_ownership_includes_the_tenant_on_every_foreign_key() {
    let (pool, _db) = test_pool().await;
    let unsafe_keys: Vec<String> = sqlx::query_scalar(
        "SELECT fk.conname::text FROM pg_constraint fk
         JOIN pg_attribute child ON child.attrelid=fk.conrelid AND child.attname='tenant'
         JOIN pg_attribute parent ON parent.attrelid=fk.confrelid AND parent.attname='tenant'
         WHERE fk.contype='f' AND fk.connamespace=current_schema()::regnamespace
           AND NOT EXISTS (SELECT 1 FROM unnest(fk.conkey, fk.confkey) AS link(src,dst)
                           WHERE link.src=child.attnum AND link.dst=parent.attnum)",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert!(unsafe_keys.is_empty(), "{unsafe_keys:?}");
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn contract_ownership_binds_frameworks_and_erp_retries() {
    let (pool, _db) = test_pool().await;
    let tenant = "9800000000014";
    let owner = make_kunde(&pool, tenant).await;
    let second = make_kunde(&pool, tenant).await;
    let foreign = make_kunde(&pool, "south").await;
    let mut framework = framework_input();
    framework.notizen = Some("private".into());
    let create = |id| pg::insert_rahmenvertrag(&pool, id, tenant, &framework);
    let parent = create(owner).await.unwrap();
    assert_eq!(create(owner).await.unwrap(), parent);
    assert!(
        create(second)
            .await
            .unwrap_err()
            .is::<pg::vertraege::ContractOwnerConflict>()
    );
    let mut input = vertrag_input("erp");
    input.standort_bezeichnung = Some("private".into());
    input.rahmenvertrag_id = Some(parent);
    for id in [second, foreign] {
        let err = pg::insert_versorgungsvertrag(&pool, id, tenant, tenant, &input)
            .await
            .unwrap_err();
        assert!(
            err.downcast_ref::<sqlx::Error>()
                .unwrap()
                .as_database_error()
                .unwrap()
                .is_foreign_key_violation()
        );
    }
    let count =
        || sqlx::query_scalar::<_, i64>("SELECT count(*) FROM event_outbox").fetch_one(&pool);
    let original = pg::insert_versorgungsvertrag(&pool, owner, tenant, tenant, &input)
        .await
        .unwrap();
    let before = count().await.unwrap();
    assert_eq!(
        pg::insert_versorgungsvertrag(&pool, owner, tenant, tenant, &input)
            .await
            .unwrap()
            .id,
        original.id
    );
    input.rahmenvertrag_id = None;
    for id in [owner, second] {
        let err = pg::insert_versorgungsvertrag(&pool, id, tenant, tenant, &input)
            .await
            .unwrap_err();
        assert!(err.is::<pg::vertraege::ContractOwnerConflict>());
    }
    assert_eq!(before, count().await.unwrap());
    sqlx::query("UPDATE kunden SET edi_zustimmung=true, edi_extrahierbar=true, zustimmung_sonstige_erechnung=true WHERE id=$1").bind(owner).execute(&pool).await.unwrap();
    pg::anonymize_kunde(&pool, owner, tenant, "dpo", Some("test"), true)
        .await
        .unwrap();
    assert!(
        sqlx::query_scalar::<_, bool>(
            "SELECT v.standort_bezeichnung IS NULL AND r.notizen IS NULL AND NOT k.sepa_erlaubt
             AND num_nonnulls(k.edi_zustimmung,k.edi_extrahierbar,k.zustimmung_sonstige_erechnung)=0
         FROM versorgungsvertraege v JOIN rahmenvertraege r ON r.id=v.rahmenvertrag_id
         JOIN kunden k ON k.id=v.customer_id WHERE v.id=$1 AND k.id=$2 AND r.id=$3"
        )
        .bind(original.id)
        .bind(owner)
        .bind(parent)
        .fetch_one(&pool)
        .await
        .unwrap()
    );
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn erasure_respects_metering_terms_aggregators_and_community_ownership() {
    use pg::gdpr::ErasureOutcome;
    use time::macros::date;

    let (pool, _pg) = test_pool().await;
    let tenant = "stadtwerk";
    let owner = make_kunde(&pool, tenant).await;
    let next = make_kunde(&pool, tenant).await;
    let other = make_kunde(&pool, "foreign").await;
    let start = date!(2022 - 01 - 01);
    let change = date!(2023 - 01 - 01);
    let meter = async |customer_id, vertragsbeginn, beendet_am| {
        pg::upsert_messstellenvertrag(
            &pool,
            tenant,
            "DE0000000001234567890000000000001",
            "9900357000004",
            &pg::UpsertMessstellenvertragInput {
                customer_id: Some(customer_id),
                vertragsbeginn,
                beendet_am,
                kuendigungsfrist_monate: 1,
                kuendigung_zum: None,
                kuendigung_eingang: None,
                frueher_moeglich: None,
            },
        )
        .await
        .unwrap()
    };
    let aggregate = async |customer_id, end| {
        let mut input = agg_input("0.12", start, end);
        input.customer_id = Some(customer_id);
        pg::upsert_aggregatorvertrag(&pool, tenant, "C1234567890123456789012345678901", &input)
            .await
            .unwrap()
    };
    let erase = async || {
        pg::anonymize_kunde(&pool, owner, tenant, "dpo", None, false)
            .await
            .unwrap()
    };
    let export = async |id| pg::gdpr_export(&pool, id, tenant).await.unwrap().unwrap();
    assert!(meter(other, start, None).await.is_none());
    let first = meter(owner, start, None).await.unwrap();
    assert!(meter(next, start, None).await.is_none());
    let agg = aggregate(owner, None).await.unwrap();
    assert!(aggregate(next, None).await.is_none());
    assert!(
        pg::upsert_ggv_betreiber(&pool, tenant, "community", owner)
            .await
            .unwrap()
    );
    assert!(
        pg::upsert_ggv_betreiber(&pool, "foreign", "community", other)
            .await
            .unwrap()
    );
    let snapshot = export(owner).await;
    assert_eq!(snapshot.ggv_ids, ["community"]);
    assert_eq!(snapshot.messstellenvertraege[0].id, first);
    assert_eq!(snapshot.aggregatorvertraege[0].id, agg);
    assert!(
        matches!(erase().await, ErasureOutcome::Refused { laufende_vertraege, .. } if laufende_vertraege.len()==2)
    );
    assert_eq!(meter(owner, start, Some(change)).await, Some(first));
    let successor = meter(next, change, None).await.unwrap();
    assert!(
        matches!(erase().await, ErasureOutcome::Refused { laufende_vertraege, .. } if laufende_vertraege.len()==1)
    );
    assert_eq!(aggregate(owner, Some(change)).await, Some(agg));
    for _ in 0..2 {
        assert!(matches!(erase().await, ErasureOutcome::Anonymized { .. }));
    }
    let snapshot = export(owner).await;
    assert!(snapshot.ggv_ids.is_empty());
    assert!(snapshot.messstellenvertraege.is_empty());
    assert!(snapshot.aggregatorvertraege.is_empty());
    assert!(meter(next, start, Some(change)).await.is_none());
    assert!(
        meter(owner, date!(2020 - 01 - 01), Some(start))
            .await
            .is_none()
    );
    assert!(aggregate(owner, Some(change)).await.is_none());
    assert!(
        !pg::upsert_ggv_betreiber(&pool, tenant, "community", owner)
            .await
            .unwrap()
    );
    assert_eq!(export(next).await.messstellenvertraege[0].id, successor);
    assert_eq!(
        pg::gdpr_export(&pool, other, "foreign")
            .await
            .unwrap()
            .unwrap()
            .ggv_ids,
        ["community"]
    );
}

/// A Preisgarantie override is justified by its log row, so the row cannot be
/// rewritten or removed once written: the database refuses both.
#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn the_preisgarantie_override_log_is_append_only() {
    let (pool, _db) = test_pool().await;
    sqlx::query(
        "INSERT INTO preisgarantie_override_log
           (tenant, vertrag_id, komp_id, preisgarantie_bis, wirksamkeit,
            old_product_code, new_product_code, operator_identity)
         VALUES ('stadtwerk', gen_random_uuid(), gen_random_uuid(), '2027-12-31',
                 '2027-01-01', 'FIX-24', 'FIX-12', 'operator')",
    )
    .execute(&pool)
    .await
    .unwrap();
    for statement in [
        "UPDATE preisgarantie_override_log SET operator_identity = 'other'",
        "DELETE FROM preisgarantie_override_log",
    ] {
        let error = sqlx::query(statement).execute(&pool).await.unwrap_err();
        assert_eq!(
            error.as_database_error().unwrap().code().as_deref(),
            Some("23001"),
            "{statement}"
        );
    }
}
