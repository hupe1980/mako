//! Real-PostgreSQL guards on the temporal invariants of the master data.
//!
//! Every "who was responsible on this date" question this hub answers —
//! which Netzbetreiber, which Messstellenbetreiber, which price sheet — is a
//! read that filters rows by a validity window. If two rows can cover the same
//! date, the query has two answers and returns whichever the planner reached
//! first. That is not a query bug: it is a missing constraint, and it is
//! invisible until a settlement is computed against the wrong tariff or an
//! Anmeldung is addressed to the wrong operator.
//!
//! These tests pin that the database refuses the overlap outright.
//!
//! Run with Docker via `just test-marktd-db`.

use sqlx::PgPool;

/// Seed a MaLo so the `rollenzuordnungen` foreign key is satisfiable.
async fn seed_malo(pool: &PgPool, malo_id: &str) {
    sqlx::query("INSERT INTO malo (malo_id, sparte, data) VALUES ($1, 'STROM', '{}'::jsonb)")
        .bind(malo_id)
        .execute(pool)
        .await
        .expect("seed malo");
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_malo_cannot_have_two_netzbetreiber_on_the_same_day() {
    let (pool, _pg) = crate::test_pool().await;
    let malo = "51238696012";
    seed_malo(&pool, malo).await;

    let insert = |from: &'static str, to: Option<&'static str>, gln: &'static str| {
        let pool = pool.clone();
        async move {
            sqlx::query(
                "INSERT INTO rollenzuordnungen
                     (malo_id, zuordnungstyp, rollencodenummer, valid_from, valid_to)
                 VALUES ($1, 'NB', $2, $3::date, $4::date)",
            )
            .bind(malo)
            .bind(gln)
            .bind(from)
            .bind(to)
            .execute(&pool)
            .await
        }
    };

    insert("2025-01-01", Some("2026-01-01"), "9900000000001")
        .await
        .expect("the first assignment is accepted");

    // Abuts exactly: [2025-01-01, 2026-01-01) then [2026-01-01, ∞). Half-open
    // windows must let a successor start on the day the predecessor ends.
    insert("2026-01-01", None, "9900000000002")
        .await
        .expect("an abutting successor is not an overlap");

    // Starts before the open-ended incumbent ends — admitted, it would leave
    // `GET /api/v1/malos/{id}` returning two Netzbetreiber for one MaLo.
    let err = insert("2026-06-01", None, "9900000000003")
        .await
        .expect_err("an overlapping assignment must be refused");
    assert!(
        err.to_string().contains("rollenzuordnungen_no_overlap"),
        "expected the exclusion constraint to reject it, got: {err}"
    );

    // A different role in the same window is fine — one NB and one MSB at once
    // is the normal case.
    sqlx::query(
        "INSERT INTO rollenzuordnungen
             (malo_id, zuordnungstyp, rollencodenummer, valid_from, valid_to)
         VALUES ($1, 'MSB', '9900000000004', '2026-06-01'::date, NULL)",
    )
    .bind(malo)
    .execute(&pool)
    .await
    .expect("a different Zuordnungstyp may overlap");
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_melo_cannot_have_two_messstellenbetreiber_on_the_same_day() {
    let (pool, _pg) = crate::test_pool().await;
    let melo = "DE0001112223334445556667778889990";
    sqlx::query("INSERT INTO melo (melo_id, data) VALUES ($1, '{}'::jsonb)")
        .bind(melo)
        .execute(&pool)
        .await
        .expect("seed melo");

    sqlx::query(
        "INSERT INTO melo_msb_zuordnungen (tenant, melo_id, msb_mp_id, valid_from, valid_to)
         VALUES ('9900357000004', $1, '9900000000011', '2025-06-01', NULL)",
    )
    .bind(melo)
    .execute(&pool)
    .await
    .expect("the current assignment is accepted");

    // A late-arriving backdated correction that does not close the incumbent
    // would make `find_msb_at` depend on row order — the WiM Teil 2 UC 4.1.1
    // historical Werteanfrage would route to whichever MSB came back first.
    let err = sqlx::query(
        "INSERT INTO melo_msb_zuordnungen (tenant, melo_id, msb_mp_id, valid_from, valid_to)
         VALUES ('9900357000004', $1, '9900000000010', '2024-01-01', NULL)",
    )
    .bind(melo)
    .execute(&pool)
    .await
    .expect_err("an unclosed backdated assignment must be refused");
    assert!(
        err.to_string().contains("melo_msb_no_overlap"),
        "expected the exclusion constraint to reject it, got: {err}"
    );
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_netzbetreiber_cannot_publish_two_price_sheets_valid_on_one_day() {
    let (pool, _pg) = crate::test_pool().await;

    sqlx::query(
        "INSERT INTO preisblaetter (nb_mp_id, valid_from, valid_to, data)
         VALUES ('9900000000001', '2026-01-01', '2027-01-01', '{}'::jsonb)",
    )
    .execute(&pool)
    .await
    .expect("the first sheet is accepted");

    let err = sqlx::query(
        "INSERT INTO preisblaetter (nb_mp_id, valid_from, valid_to, data)
         VALUES ('9900000000001', '2026-07-01', NULL, '{}'::jsonb)",
    )
    .execute(&pool)
    .await
    .expect_err("an overlapping price sheet must be refused");
    assert!(
        err.to_string().contains("preisblaetter_no_overlap"),
        "expected the exclusion constraint to reject it, got: {err}"
    );

    // A different NB in the same window is a different tariff, not a conflict.
    sqlx::query(
        "INSERT INTO preisblaetter (nb_mp_id, valid_from, valid_to, data)
         VALUES ('9900000000002', '2026-07-01', NULL, '{}'::jsonb)",
    )
    .execute(&pool)
    .await
    .expect("another NB's sheet is unaffected");
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn an_open_started_price_sheet_exists_at_most_once_per_party() {
    let (pool, _pg) = crate::test_pool().await;

    sqlx::query(
        "INSERT INTO preisblaetter (nb_mp_id, valid_from, data)
         VALUES ('9900000000001', NULL, '{\"v\":1}'::jsonb)",
    )
    .execute(&pool)
    .await
    .expect("the open-started sheet is accepted");

    // Under the default NULLS DISTINCT this second insert succeeded, and the
    // point-in-time read (`ORDER BY valid_from DESC NULLS LAST LIMIT 1`) then
    // returned an arbitrary one of the two.
    let err = sqlx::query(
        "INSERT INTO preisblaetter (nb_mp_id, valid_from, data)
         VALUES ('9900000000001', NULL, '{\"v\":2}'::jsonb)",
    )
    .execute(&pool)
    .await
    .expect_err("a second open-started sheet must be refused");
    let msg = err.to_string();
    assert!(
        msg.contains("preisblaetter_nb_mp_id_valid_from_key")
            || msg.contains("preisblaetter_no_overlap"),
        "expected a uniqueness/overlap rejection, got: {msg}"
    );
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_tariff_window_must_be_a_real_interval() {
    let (pool, _pg) = crate::test_pool().await;
    sqlx::query(
        "INSERT INTO zaehler_register
             (id, zaehler_id, tenant, bezeichnung, zaehlerauspraegung, einheit, valid_from)
         VALUES ('00000000-0000-0000-0000-000000000001', 'Z1', '9900357000004',
                 'HT', 'HT', 'KWH', '2026-01-01')",
    )
    .execute(&pool)
    .await
    .expect("seed register");

    // A start after the end crosses midnight: NT 22:00–06:00 is one row.
    sqlx::query(
        "INSERT INTO zaehler_saisons
             (register_id, saison, wochentage, zeit_von, zeit_bis, saison_von, saison_bis)
         VALUES ('00000000-0000-0000-0000-000000000001', 'WINTER',
                 ARRAY[1,2,3,4,5]::smallint[], '22:00', '06:00', '10-01', '04-01')",
    )
    .execute(&pool)
    .await
    .expect("a midnight-crossing window is accepted");

    // A zero-length window classifies no reading at all, so the energy would
    // go missing rather than be mis-priced — a silent shortfall on the invoice.
    let err = sqlx::query(
        "INSERT INTO zaehler_saisons
             (register_id, saison, wochentage, zeit_von, zeit_bis, saison_von, saison_bis)
         VALUES ('00000000-0000-0000-0000-000000000001', 'SOMMER',
                 ARRAY[1,2,3,4,5]::smallint[], '07:00', '07:00', '04-01', '10-01')",
    )
    .execute(&pool)
    .await
    .expect_err("a zero-length window must be refused");
    assert!(
        err.to_string().contains("zaehler_saisons_window_nonempty"),
        "expected the non-empty CHECK to reject it, got: {err}"
    );

    // And a weekday outside ISO 1..=7 is not a weekday.
    let err = sqlx::query(
        "INSERT INTO zaehler_saisons
             (register_id, saison, wochentage, zeit_von, zeit_bis, saison_von, saison_bis)
         VALUES ('00000000-0000-0000-0000-000000000001', 'WINTER',
                 ARRAY[0,8]::smallint[], '07:00', '22:00', '10-01', '04-01')",
    )
    .execute(&pool)
    .await
    .expect_err("an out-of-range weekday must be refused");
    assert!(
        err.to_string().contains("zaehler_saisons"),
        "expected the weekday CHECK to reject it, got: {err}"
    );

    // An undated SOMMER window would hold in January, over the WINTER one; a
    // dated GESAMT window says two contradictory things.
    for (saison, von, bis) in [
        ("SOMMER", None, None),
        ("WINTER", Some("10-01"), None),
        ("GESAMT", Some("04-01"), Some("10-01")),
        ("SOMMER", Some("04-01"), Some("04-01")),
    ] {
        let err = sqlx::query(
            "INSERT INTO zaehler_saisons
                 (register_id, saison, wochentage, zeit_von, zeit_bis, saison_von, saison_bis)
             VALUES ('00000000-0000-0000-0000-000000000001', $1,
                     ARRAY[6,7]::smallint[], '07:00', '22:00', $2, $3)",
        )
        .bind(saison)
        .bind(von)
        .bind(bis)
        .execute(&pool)
        .await
        .expect_err("a season must be dated exactly when it is SOMMER or WINTER");
        assert!(
            err.to_string().contains("zaehler_saisons_season_dated"),
            "{saison} {von:?}–{bis:?}: expected the season CHECK, got: {err}"
        );
    }
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_strom_mehr_mindermengenpreise_are_keyed_by_month_alone() {
    let (pool, _pg) = crate::test_pool().await;
    sqlx::query(
        "INSERT INTO mmm_preise_strom (price_month, mehr_ct_kwh, minder_ct_kwh, source)
         VALUES ('2026-07-01', 7.1234, 6.9876, 'bdew-csv')",
    )
    .execute(&pool)
    .await
    .expect("the published month is accepted");

    // The prices are *einheitlich* — § 13 Abs. 3 StromNZV for a period to
    // 31.12.2025, § 20 Abs. 3 EnWG via BK6-24-174 from 01.01.2026 — so the month
    // has to be the entire key. A second row for the same month is a second
    // nationwide price, which cannot exist; carrying `vnb_mp_id` in the key
    // admits exactly that, with no rule for choosing between the rows.
    let err = sqlx::query(
        "INSERT INTO mmm_preise_strom (price_month, mehr_ct_kwh, minder_ct_kwh, source)
         VALUES ('2026-07-01', 9.0000, 9.0000, 'manual')",
    )
    .execute(&pool)
    .await
    .expect_err("a second price for the same month must be refused");
    assert!(
        err.to_string().contains("mmm_preise_strom_pkey"),
        "expected the primary key to reject it, got: {err}"
    );
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_gas_mabis_zaehlpunkt_cannot_be_recorded() {
    let (pool, _pg) = crate::test_pool().await;
    // MaBiS is the Marktregeln für die Bilanzkreisabrechnung *Strom*; Gas runs
    // under GaBi Gas and has no MaBiS-Zählpunkt. The table has no Sparte, so the
    // attempt fails at the schema.
    let err = sqlx::query(
        "INSERT INTO mabis_zaehlpunkte
             (tenant, bilanzierungsgebiet, bilanzkreis, zeitreihentyp, mabis_zp_id,
              aktiviert_ab, sparte)
         VALUES ('9900357000004', '11YAPG4CTRDNZ--P', '11XSUEDWESTSTRO8', 'LGS',
                 'DE0004030099000000000000000012345', '2026-06-01', 'GAS')",
    )
    .execute(&pool)
    .await
    .expect_err("there is no Sparte dimension on a MaBiS-Zählpunkt");
    assert!(
        err.to_string().contains("sparte"),
        "expected the missing column to be named, got: {err}"
    );
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_tariff_zone_resolves_from_typed_weekday_and_wall_clock_columns() {
    use marktd::pg::PgZaehlzeitRepository;
    use time::macros::datetime;

    let (pool, _pg) = crate::test_pool().await;
    let tenant = "9900357000004";

    // HT Mon–Fri 06:00–22:00, NT Mon–Fri 22:00–06:00 — one row that wraps.
    for (id, name, auspraegung, von, bis) in [
        (
            "00000000-0000-0000-0000-0000000000a1",
            "HT",
            "HT",
            "06:00",
            "22:00",
        ),
        (
            "00000000-0000-0000-0000-0000000000a2",
            "NT",
            "NT",
            "22:00",
            "06:00",
        ),
    ] {
        sqlx::query(
            "INSERT INTO zaehler_register
                 (id, zaehler_id, tenant, bezeichnung, zaehlerauspraegung, einheit, valid_from)
             VALUES ($1::uuid, 'Z1', $2, $3, $4, 'KWH', '2026-01-01')",
        )
        .bind(id)
        .bind(tenant)
        .bind(name)
        .bind(auspraegung)
        .execute(&pool)
        .await
        .expect("seed register");

        sqlx::query(
            "INSERT INTO zaehler_saisons (register_id, saison, wochentage, zeit_von, zeit_bis)
             VALUES ($1::uuid, 'GESAMT', ARRAY[1,2,3,4,5]::smallint[], $2::time, $3::time)",
        )
        .bind(id)
        .bind(von)
        .bind(bis)
        .execute(&pool)
        .await
        .expect("seed saison");
    }

    let repo = PgZaehlzeitRepository::new(pool.clone());

    // Thursday 2026-01-08, inside the HT window.
    assert_eq!(
        repo.resolve_tariff_zone("Z1", tenant, datetime!(2026-01-08 09:30))
            .await
            .unwrap()
            .as_deref(),
        Some("HT"),
    );

    // Same Thursday, after the HT window closes. The comparison is on `TIME`
    // values now; as text this only worked while every writer zero-padded.
    assert_eq!(
        repo.resolve_tariff_zone("Z1", tenant, datetime!(2026-01-08 22:30))
            .await
            .unwrap()
            .as_deref(),
        Some("NT"),
    );

    // After midnight the wrapping NT window still holds (Friday is listed).
    assert_eq!(
        repo.resolve_tariff_zone("Z1", tenant, datetime!(2026-01-09 03:00))
            .await
            .unwrap()
            .as_deref(),
        Some("NT"),
    );

    // The boundary is half-open: 06:00 has left NT and is HT.
    assert_eq!(
        repo.resolve_tariff_zone("Z1", tenant, datetime!(2026-01-08 06:00))
            .await
            .unwrap()
            .as_deref(),
        Some("HT"),
    );

    // Saturday 2026-01-10 matches no weekday in the array: the endpoint
    // refuses it rather than answering a defaulted `EINZEL`, which would price
    // a gap in the master data at a rate nobody configured.
    let tariff_zone = |datetime: &'static str| {
        let repo = std::sync::Arc::new(PgZaehlzeitRepository::new(pool.clone()));
        async move {
            let verifier = mako_service::oidc::OidcVerifier::disabled(tenant);
            let cedar = std::sync::Arc::new(
                mako_service::cedar::CedarEnforcer::from_policy_str(include_str!(
                    "../../policies/marktd.cedar"
                ))
                .expect("marktd.cedar parses"),
            );
            marktd::handlers::device::get_tariff_zone(
                axum::Extension(repo),
                mako_service::oidc::Claims(verifier.disabled_claims()),
                axum::Extension(marktd::handlers::Tenant(tenant.to_owned())),
                axum::Extension(cedar),
                axum::extract::Path("Z1".to_owned()),
                axum::extract::Query(marktd::handlers::device::TariffZoneQuery {
                    datetime: Some(datetime.to_owned()),
                }),
            )
            .await
        }
    };
    let saturday = tariff_zone("2026-01-10T09:30:00")
        .await
        .expect_err("no window covers a Saturday");
    assert_eq!(
        saturday.status(),
        axum::http::StatusCode::UNPROCESSABLE_ENTITY,
        "a weekday outside every window's `wochentage` is refused: {saturday}"
    );
    let thursday = tariff_zone("2026-01-08T09:30:00")
        .await
        .expect("the HT window covers a Thursday morning");
    assert_eq!(thursday.0["tariff_zone"], "HT");
}

/// A seeded window: `(saison, saison_von, saison_bis, zeit_von, zeit_bis)`.
type SeedWindow<'a> = (&'a str, Option<&'a str>, Option<&'a str>, &'a str, &'a str);

/// Seed a register of Zähler `Z1` and its windows, each applying every day.
async fn seed_register_with_windows(
    pool: &PgPool,
    tenant: &str,
    zone: &str,
    valid_from: &str,
    valid_to: Option<&str>,
    windows: &[SeedWindow<'_>],
) {
    let (id,): (uuid::Uuid,) = sqlx::query_as(
        "INSERT INTO zaehler_register
             (zaehler_id, tenant, bezeichnung, zaehlerauspraegung, einheit, valid_from, valid_to)
         VALUES ('Z1', $1, $2, $2, 'KWH', $3::date, $4::date)
         RETURNING id",
    )
    .bind(tenant)
    .bind(zone)
    .bind(valid_from)
    .bind(valid_to)
    .fetch_one(pool)
    .await
    .expect("seed register");
    for (saison, saison_von, saison_bis, von, bis) in windows {
        sqlx::query(
            "INSERT INTO zaehler_saisons
                 (register_id, saison, wochentage, zeit_von, zeit_bis, saison_von, saison_bis)
             VALUES ($1, $2, ARRAY[1,2,3,4,5,6,7]::smallint[], $3::time, $4::time, $5, $6)",
        )
        .bind(id)
        .bind(saison)
        .bind(von)
        .bind(bis)
        .bind(saison_von)
        .bind(saison_bis)
        .execute(pool)
        .await
        .expect("seed window");
    }
}

/// SOMMER (01.04.–30.09.) HT 08:00–20:00 / NT 20:00–08:00 and WINTER
/// (01.10.–31.03.) HT 06:00–22:00 / NT 22:00–06:00 on the same weekdays: at
/// 07:00 the SOMMER NT and the WINTER HT window overlap. The SOMMER rows are
/// written first, so a lookup without the season predicate meets them first.
/// The season dates are this fixture's Preisblatt, not a published rule.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn overlapping_season_windows_resolve_to_the_instants_season() {
    use marktd::pg::PgZaehlzeitRepository;
    use time::macros::datetime;

    let (pool, _pg) = crate::test_pool().await;
    let tenant = "9900357000004";
    let (apr, okt) = (Some("04-01"), Some("10-01"));
    seed_register_with_windows(
        &pool,
        tenant,
        "NT",
        "2026-01-01",
        None,
        &[
            ("SOMMER", apr, okt, "20:00", "08:00"),
            ("WINTER", okt, apr, "22:00", "06:00"),
        ],
    )
    .await;
    seed_register_with_windows(
        &pool,
        tenant,
        "HT",
        "2026-01-01",
        None,
        &[
            ("SOMMER", apr, okt, "08:00", "20:00"),
            ("WINTER", okt, apr, "06:00", "22:00"),
        ],
    )
    .await;
    let repo = PgZaehlzeitRepository::new(pool.clone());
    let zone = |at| {
        let repo = repo.clone();
        async move {
            repo.resolve_tariff_zone("Z1", tenant, at)
                .await
                .expect("no contradiction")
        }
    };

    assert_eq!(
        zone(datetime!(2026-01-15 07:00)).await.as_deref(),
        Some("HT"),
        "WINTER"
    );
    assert_eq!(
        zone(datetime!(2026-07-15 07:00)).await.as_deref(),
        Some("NT"),
        "SOMMER"
    );

    // A billing period 30.03.–03.04.2026 crosses SOMMER's first day: each
    // quarter hour is classified by the season of its own day.
    let mut at = datetime!(2026-03-30 00:00);
    while at < datetime!(2026-04-03 00:00) {
        let t = at.time();
        let ht = if at.date() >= time::macros::date!(2026 - 04 - 01) {
            (time::macros::time!(08:00)..time::macros::time!(20:00)).contains(&t)
        } else {
            (time::macros::time!(06:00)..time::macros::time!(22:00)).contains(&t)
        };
        assert_eq!(
            zone(at).await.as_deref(),
            Some(if ht { "HT" } else { "NT" }),
            "{at}"
        );
        at += time::Duration::minutes(15);
    }
}

/// A register replaced on 01.10.2026 still answers for the instants before
/// its replacement with its own windows; validity is half-open
/// `[valid_from, valid_to)`, so 01.10. itself is the successor's.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_replaced_register_answers_for_the_time_before_its_replacement() {
    use marktd::pg::PgZaehlzeitRepository;
    use time::macros::datetime;

    let (pool, _pg) = crate::test_pool().await;
    let tenant = "9900357000004";
    let old = Some("2026-10-01");
    seed_register_with_windows(
        &pool,
        tenant,
        "HT",
        "2026-01-01",
        old,
        &[("GESAMT", None, None, "06:00", "22:00")],
    )
    .await;
    seed_register_with_windows(
        &pool,
        tenant,
        "NT",
        "2026-01-01",
        old,
        &[("GESAMT", None, None, "22:00", "06:00")],
    )
    .await;
    seed_register_with_windows(
        &pool,
        tenant,
        "HT",
        "2026-10-01",
        None,
        &[("GESAMT", None, None, "08:00", "20:00")],
    )
    .await;
    seed_register_with_windows(
        &pool,
        tenant,
        "NT",
        "2026-10-01",
        None,
        &[("GESAMT", None, None, "20:00", "08:00")],
    )
    .await;
    let repo = PgZaehlzeitRepository::new(pool.clone());
    let zone = |at| {
        let repo = repo.clone();
        async move {
            repo.resolve_tariff_zone("Z1", tenant, at)
                .await
                .expect("no contradiction")
        }
    };

    // 07:00 is HT under the old register and NT under its successor.
    assert_eq!(
        zone(datetime!(2026-09-15 07:00)).await.as_deref(),
        Some("HT")
    );
    assert_eq!(
        zone(datetime!(2026-09-30 21:00)).await.as_deref(),
        Some("HT")
    );
    assert_eq!(
        zone(datetime!(2026-10-01 07:00)).await.as_deref(),
        Some("NT")
    );
    assert_eq!(
        zone(datetime!(2026-10-15 07:00)).await.as_deref(),
        Some("NT")
    );
    // Before any register was valid there is no window, not today's.
    assert_eq!(zone(datetime!(2025-12-31 12:00)).await, None);
}

/// Master data that cannot all be true is refused with the shared problem
/// body — `{"error", "detail"}` — so a client reads it like every other
/// refusal: a moderne Messeinrichtung cannot be balanced as RLM.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn contradictory_sharing_master_data_is_refused_with_the_problem_body() {
    use axum::response::IntoResponse as _;
    let (pool, _pg) = crate::test_pool().await;
    let tenant = "9900357000004";
    let malo = "51238696012";
    let melo = "DE0001112223334445556667778889990";
    sqlx::query(
        "INSERT INTO malo (malo_id, sparte, data, bilanzierungsmethode)
         VALUES ($1, 'STROM', '{}'::jsonb, 'RLM')",
    )
    .bind(malo)
    .execute(&pool)
    .await
    .expect("seed malo");
    sqlx::query("INSERT INTO melo (melo_id, malo_id, data) VALUES ($1, $2, '{}'::jsonb)")
        .bind(melo)
        .bind(malo)
        .execute(&pool)
        .await
        .expect("seed melo");
    sqlx::query(
        "INSERT INTO zaehler (zaehler_id, tenant, melo_id, zaehler_typ)
         VALUES ('Z-MME', $1, $2, 'MODERNE_MESSEINRICHTUNG')",
    )
    .bind(tenant)
    .bind(melo)
    .execute(&pool)
    .await
    .expect("seed zaehler");

    let verifier = mako_service::oidc::OidcVerifier::disabled(tenant);
    let cedar = std::sync::Arc::new(
        mako_service::cedar::CedarEnforcer::from_policy_str(include_str!(
            "../../policies/marktd.cedar"
        ))
        .expect("marktd.cedar parses"),
    );
    let refusal = marktd::handlers::device::get_sharing_eligibility(
        axum::Extension(pool.clone()),
        axum::Extension(cedar),
        axum::Extension(marktd::handlers::Tenant(tenant.to_owned())),
        mako_service::oidc::Claims(verifier.disabled_claims()),
        axum::extract::Path(melo.to_owned()),
    )
    .await
    .expect_err("contradictory master data is refused");
    let response = refusal.into_response();
    assert_eq!(
        response.status(),
        axum::http::StatusCode::UNPROCESSABLE_ENTITY
    );
    let body = axum::body::to_bytes(response.into_body(), 64 * 1024)
        .await
        .expect("body");
    let body: serde_json::Value = serde_json::from_slice(&body).expect("a JSON problem body");
    assert_eq!(body["error"], "Unprocessable Entity");
    assert!(
        body["detail"]
            .as_str()
            .is_some_and(|d| d.contains("contradictory master data")),
        "{body}"
    );
}

/// The Netznutzungsvertrag names its own Netznutzer, and says what kind of
/// party that is.
///
/// GPKE Teil 1, Vorbemerkung: „Ist der Letztverbraucher selbst Netznutzer, so
/// tritt er in die Rolle des Lieferanten i.S. dieser Prozessbeschreibung."
/// A Selbstzahler is an ordinary LF on the wire, so nothing routes differently —
/// but the NB has to be able to record it, because the Preisblatt and the
/// „sonstige Leistung" invoice go to him in that role (Teil 2 Kap. 3.4.4 / 3.4.5)
/// and the Lieferantenwechsel-Meldungen are the one carve-out.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_netznutzungsvertrag_records_who_the_netznutzer_is() {
    let (pool, _pg) = crate::test_pool().await;
    let malo = "51238696012";
    seed_malo(&pool, malo).await;

    let insert = |contract_id: &'static str, mp_id: &'static str, typ: &'static str| {
        let pool = pool.clone();
        async move {
            sqlx::query(
                "INSERT INTO nb_contracts
                     (contract_id, malo_id, nb_mp_id, sparte, netzebene,
                      bilanzierungsmethode, billing_schedule,
                      netznutzer_mp_id, netznutzer_typ, valid_from, tenant)
                 VALUES ($1, $2, '9900000000003', 'STROM', 'MS', 'RLM', 'MONTHLY',
                         $3, $4, '2026-01-01', 't')",
            )
            .bind(contract_id)
            .bind(malo)
            .bind(mp_id)
            .bind(typ)
            .execute(&pool)
            .await
        }
    };

    // A Selbstzahler: the Letztverbraucher holds the Netznutzungsvertrag itself.
    insert("C-SELBST", "9905555550003", "LETZTVERBRAUCHER")
        .await
        .expect("a Selbstzahler contract is storable");

    let (mp_id, typ): (String, String) = sqlx::query_as(
        "SELECT netznutzer_mp_id, netznutzer_typ FROM nb_contracts WHERE contract_id = 'C-SELBST'",
    )
    .fetch_one(&pool)
    .await
    .expect("read back");
    assert_eq!(mp_id, "9905555550003");
    assert_eq!(typ, "LETZTVERBRAUCHER");

    // The type is a closed set: a free-text party description is refused.
    let err = insert("C-BAD", "9905555550003", "GROSSKUNDE")
        .await
        .expect_err("an unknown Netznutzer type must be refused");
    assert!(
        err.to_string().contains("netznutzer_typ"),
        "the CHECK constraint must name itself: {err}"
    );
}

/// fristen-and-deadlines/SR-030 and fristen-and-deadlines/SR-037 — the first origin freezes every owed recipient.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn formula_revisions_and_assignments_freeze_the_dated_bundle() {
    use axum::{Extension, body::Bytes, http::HeaderMap};
    use marktd::handlers::{
        Tenant,
        formula::{EdmdSecret, receive_revision},
    };
    use marktd::pg::PgMeloMsbRepository;
    use time::macros::date;
    let (pool, _database) = crate::test_pool().await;
    let tenant = "formula-grid";
    let malo = "51238696012";
    let other = "51238696781";
    let melos = [
        "DE0001112223334445556667778889990",
        "DE0001112223334445556667778889991",
    ];
    let role_a = "9900357000004";
    let role_b = "9900012345678";
    let registry = PgMeloMsbRepository::new(pool.clone());
    for (melo, msb) in melos.into_iter().zip([role_a, role_b]) {
        sqlx::query("INSERT INTO melo(melo_id,data) VALUES($1,'{}')")
            .bind(melo)
            .execute(&pool)
            .await
            .unwrap();
        for location in [malo, other] {
            sqlx::query("INSERT INTO lokationszuordnungen(tenant,von_id,von_typ,nach_id,nach_typ,valid_from) VALUES($1,$2,'MELO',$3,'MALO',$4)")
                .bind(tenant).bind(melo).bind(location).bind(date!(2020-01-01)).execute(&pool).await.unwrap();
        }
        registry
            .assign_msb_with(
                tenant,
                melo,
                msb,
                date!(2020 - 01 - 01),
                marktd::pg::MsbDetails::default(),
            )
            .await
            .unwrap();
    }
    let formula = |location: &str| {
        mako_service::CloudEvent::new(
            mako_service::source("edmd", tenant),
            mako_events::messwert::FORMULA_CHANGED,
            location,
            serde_json::json!({"virtual_malo_id":location,"gueltig_ab":"2020-01-01","gueltig_bis":null,"status":"Z40","ergebnis_schritt":1,"bestandteile":[]}),
        )
    };
    async fn publish(
        tenant: &str,
        pool: &PgPool,
        ce: &mako_service::CloudEvent,
    ) -> mako_service::ApiResult<axum::http::StatusCode> {
        let wire = serde_json::to_vec(ce).unwrap();
        let signed = mako_service::webhook::headers(
            b"signing-key",
            &ce.id,
            time::OffsetDateTime::now_utc().unix_timestamp(),
            &wire,
        )
        .unwrap();
        let mut headers = HeaderMap::new();
        for (name, value) in signed {
            headers.insert(name, value.parse().unwrap());
        }
        receive_revision(
            Extension(EdmdSecret(Some("signing-key".into()))),
            Extension(Tenant(tenant.to_owned())),
            Extension(pool.clone()),
            headers,
            Bytes::from(wire),
        )
        .await
    }
    let first = formula(malo);
    let second = formula(other);
    for secret in [None, Some("signing-key".to_owned())] {
        let refusal = receive_revision(
            Extension(EdmdSecret(secret)),
            Extension(Tenant(tenant.to_owned())),
            Extension(pool.clone()),
            HeaderMap::new(),
            Bytes::from(serde_json::to_vec(&first).unwrap()),
        )
        .await
        .expect_err("a formula revision requires a configured signer and its signature");
        assert_eq!(refusal.status(), axum::http::StatusCode::UNAUTHORIZED);
    }
    let mut unclassified = first.clone();
    unclassified.dataclassification = None;
    let refusal = publish(tenant, &pool, &unclassified).await.unwrap_err();
    assert_eq!(refusal.code(), Some("event_handling_invalid"));
    let foreign = first.clone().extension("tenantid", "other");
    let refusal = publish(tenant, &pool, &foreign).await.unwrap_err();
    assert_eq!(refusal.code(), Some("event_tenant_mismatch"));
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM formula_revisions WHERE tenant=$1")
        .bind(tenant)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(rows, 0);
    publish(tenant, &pool, &second).await.unwrap();
    publish(tenant, &pool, &first).await.unwrap();
    publish(tenant, &pool, &second).await.unwrap();
    publish(tenant, &pool, &second).await.unwrap();
    let pairs: Vec<(String, String)> = sqlx::query_as("SELECT r.location_id,d.msb_mp_id FROM formula_obligations d
        JOIN formula_revisions r USING(tenant,revision_id) WHERE d.tenant=$1 AND d.origin_id=$2 ORDER BY 1,2")
        .bind(tenant).bind(uuid::Uuid::parse_str(&second.id).unwrap()).fetch_all(&pool).await.unwrap();
    assert_eq!(pairs.len(), 4);
    for location in [malo, other] {
        for msb in [role_a, role_b] {
            assert!(pairs.contains(&(location.into(), msb.into())));
        }
    }
    let replacement = "4012345000023";
    registry
        .assign_msb_with(
            tenant,
            melos[1],
            replacement,
            mako_fristen::heute(),
            marktd::pg::MsbDetails::default(),
        )
        .await
        .unwrap();
    registry
        .assign_msb_with(
            tenant,
            melos[1],
            replacement,
            mako_fristen::heute(),
            marktd::pg::MsbDetails::default(),
        )
        .await
        .unwrap();
    let new_assignments: Vec<String> = sqlx::query_scalar("SELECT d.msb_mp_id FROM formula_obligations d
        JOIN formula_origins o USING(tenant,origin_id) WHERE o.origin='msb_assignment' AND d.tenant=$1")
        .bind(tenant).fetch_all(&pool).await.unwrap();
    assert_eq!(new_assignments, vec![replacement, replacement]);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM formula_obligations WHERE tenant=$1")
            .bind(tenant)
            .fetch_one(&pool)
            .await
            .unwrap(),
        8
    );
    let topology = marktd::pg::PgLokationszuordnungRepository::new(pool.clone());
    let create_edge = || {
        topology.upsert_edge(
            tenant,
            malo,
            mako_markt::domain::Lokationstyp::Malo,
            "DE0001112223334445556667778889992",
            mako_markt::domain::Lokationstyp::Melo,
            Some(mako_fristen::heute()),
            None,
            serde_json::json!({}),
        )
    };
    create_edge().await.unwrap();
    create_edge().await.unwrap();
    let obligations: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM formula_obligations o JOIN formula_origins t USING(tenant,origin_id)
        WHERE o.tenant=$1 AND t.origin='bundle_change'",
    )
    .bind(tenant)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        obligations, 4,
        "a changed bundle sends both formulas to the two MSBs once"
    );
}
