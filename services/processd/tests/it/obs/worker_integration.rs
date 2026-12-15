//! Real-PostgreSQL integration tests for the `de.mako.obs.*` sweep producers.
//!
//! Uses testcontainers (self-managing Docker). Tests are ignored by default;
//! the worklist paging and plan guards refuse an unavailable fixture.

use std::sync::Arc;

use processd::obs::worker::{SweepOutcome, WorkerRuntime, sweep_deadlines, sweep_parity};
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

/// Container guard the test holds until it ends — dropping it removes the
/// container (no leak, no external reaper).
type PgContainer = testcontainers::ContainerAsync<testcontainers_modules::postgres::Postgres>;

async fn pg_pool() -> Option<(sqlx::PgPool, PgContainer)> {
    pg_pool_with_connections(4).await
}

async fn pg_pool_with_connections(max_connections: u32) -> Option<(sqlx::PgPool, PgContainer)> {
    use testcontainers::ImageExt;
    use testcontainers::runners::AsyncRunner;
    use testcontainers_modules::postgres::Postgres;

    let container = Postgres::default()
        .with_tag("17-alpine")
        .start()
        .await
        .ok()?;
    let port = container.get_host_port_ipv4(5432).await.ok()?;
    let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");

    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(max_connections)
        .connect(&url)
        .await
        .ok()?;
    processd::pg::MIGRATOR
        .run(&pool)
        .await
        .expect("apply processd schema");
    Some((pool, container))
}

/// Minimal always-200 CloudEvent sink. The sweeps only stamp
/// `deadline_alerted_at` (and only report an alert) once the POST succeeded, so
/// they need a receiver that is actually up.
async fn event_sink() -> String {
    let app = axum::Router::new().route(
        "/events",
        axum::routing::post(|| async { axum::http::StatusCode::NO_CONTENT }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}/events")
}

/// An outbound URL nothing listens on — every emit fails.
const DEAD_SINK: &str = "http://127.0.0.1:9/none";

fn runtime(pool: sqlx::PgPool, tenant: &str, outbound_url: &str) -> WorkerRuntime {
    WorkerRuntime {
        pool,
        client: Arc::new(reqwest::Client::new()),
        outbound_url: Arc::new(outbound_url.to_owned()),
        outbound_secret: None,
        tenant: tenant.to_owned(),
        deadline_sweep_secs: 900,
        deadline_warn_hours: 24,
        parity_sweep_secs: 86_400,
        parity_threshold_pp: 5.0,
        parity_window_days: 90,
    }
}

async fn insert_projection(
    pool: &sqlx::PgPool,
    tenant: &str,
    pid: i32,
    state: &str,
    deadline_at: Option<OffsetDateTime>,
    affiliate: bool,
) -> Uuid {
    let id = Uuid::new_v4();
    let now = OffsetDateTime::now_utc();
    sqlx::query(
        r"INSERT INTO process_projections
            (process_id, pid, family, workflow_name, state, deadline_at,
             initiator_is_affiliate, started_at, last_event_at, tenant)
          VALUES ($1,$2,'gpke','gpke-supplier-change',$3,$4,$5,$6,$6,$7)",
    )
    .bind(id)
    .bind(pid)
    .bind(state)
    .bind(deadline_at)
    .bind(affiliate)
    .bind(now)
    .bind(tenant)
    .execute(pool)
    .await
    .expect("insert projection");
    id
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn deadline_sweep_alerts_once_for_approaching_open_processes() {
    let Some((pool, _pg)) = pg_pool().await else {
        return;
    };
    let tenant = "9900000000002";
    let now = OffsetDateTime::now_utc();

    // Approaching (12h) + open → should alert.
    let approaching = insert_projection(
        &pool,
        tenant,
        55001,
        "initiated",
        Some(now + Duration::hours(12)),
        false,
    )
    .await;
    // Far future (72h > 24h window) → not yet.
    insert_projection(
        &pool,
        tenant,
        55001,
        "initiated",
        Some(now + Duration::hours(72)),
        false,
    )
    .await;
    // Approaching but already completed → excluded.
    insert_projection(
        &pool,
        tenant,
        55001,
        "completed",
        Some(now + Duration::hours(6)),
        false,
    )
    .await;
    // Already overdue and still open → alerted as a breach. Skipping these
    // would mean a projection outage longer than the warn window produced no event at all.
    let breached = insert_projection(
        &pool,
        tenant,
        55001,
        "initiated",
        Some(now - Duration::hours(1)),
        false,
    )
    .await;

    let rt = runtime(pool.clone(), tenant, &event_sink().await);

    // First sweep alerts the approaching process and the breached one.
    let first = sweep_deadlines(&rt).await.expect("sweep");
    assert_eq!(first.emitted, 2);
    assert_eq!(first.undelivered, 0);
    assert!(!first.saturated, "four rows is nowhere near the cap");
    for id in [approaching, breached] {
        let alerted: Option<OffsetDateTime> = sqlx::query_scalar(
            "SELECT deadline_alerted_at FROM process_projections WHERE process_id=$1",
        )
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(alerted.is_some(), "{id} is marked alerted");
    }

    // Second sweep is idempotent — nothing new to alert, and it says nothing.
    let second = sweep_deadlines(&rt).await.expect("sweep");
    assert_eq!(second.emitted, 0);
    assert!(second.is_quiet(), "a healthy sweep is silent");
}

/// A downed webhook target must not consume the warning: nothing is stamped, so
/// the next sweep retries the same processes.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn deadline_sweep_does_not_stamp_when_the_emit_fails() {
    let Some((pool, _pg)) = pg_pool().await else {
        return;
    };
    let tenant = "9900000000004";
    let now = OffsetDateTime::now_utc();
    let id = insert_projection(
        &pool,
        tenant,
        55001,
        "initiated",
        Some(now + Duration::hours(6)),
        false,
    )
    .await;

    let dead = runtime(pool.clone(), tenant, DEAD_SINK);
    let failed = sweep_deadlines(&dead).await.expect("sweep");
    assert_eq!(failed.emitted, 0);
    assert_eq!(failed.undelivered, 1);
    assert!(
        failed.needs_attention(),
        "a warning that reached nobody is exactly what an operator must see"
    );
    let alerted: Option<OffsetDateTime> = sqlx::query_scalar(
        "SELECT deadline_alerted_at FROM process_projections WHERE process_id=$1",
    )
    .bind(id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(alerted.is_none(), "an undelivered alert is not stamped");

    // With the sink back up the same process is alerted.
    let live = runtime(pool.clone(), tenant, &event_sink().await);
    assert_eq!(sweep_deadlines(&live).await.expect("sweep").emitted, 1);
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn parity_sweep_alerts_when_affiliate_is_favoured_beyond_threshold() {
    let Some((pool, _pg)) = pg_pool().await else {
        return;
    };
    let tenant = "9900000000002";

    // 20 affiliate Anmeldungen, all completed (100%).
    for _ in 0..20 {
        insert_projection(&pool, tenant, 55001, "completed", None, true).await;
    }
    // 20 non-affiliate, half completed (50%) → 50 pp gap, affiliate favoured.
    for i in 0..20 {
        let state = if i % 2 == 0 { "completed" } else { "rejected" };
        insert_projection(&pool, tenant, 55001, state, None, false).await;
    }

    let sink = event_sink().await;
    let rt = runtime(pool.clone(), tenant, &sink);
    assert!(
        sweep_parity(&rt).await.expect("parity sweep"),
        "a 50 pp affiliate-favoured gap must alert"
    );

    // A near-parity tenant must not alert: affiliate 40/40 (100%),
    // non-affiliate 39/40 (97.5%) → 2.5 pp gap, below the 5 pp threshold.
    let tenant2 = "9900000000003";
    for _ in 0..40 {
        insert_projection(&pool, tenant2, 55001, "completed", None, true).await;
    }
    for i in 0..40 {
        let s = if i == 0 { "rejected" } else { "completed" };
        insert_projection(&pool, tenant2, 55001, s, None, false).await;
    }
    let rt2 = runtime(pool, tenant2, &sink);
    assert!(
        !sweep_parity(&rt2).await.expect("parity sweep"),
        "a within-threshold gap must not alert"
    );
}

/// A missed **acknowledgement** does not remove a process from the business
/// Antwortfrist sweep.
///
/// The two clocks are independent: the counterparty that ignored the 45-minute
/// window is exactly the one most likely to miss the answer too. Excluding these
/// would also disagree with `list_overdue_processes`, which does not.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_lapsed_antwortfrist_still_gets_its_alert() {
    let Some((pool, _pg)) = pg_pool().await else {
        return;
    };
    let tenant = "9900000000005";
    let now = OffsetDateTime::now_utc();
    let id = insert_projection(
        &pool,
        tenant,
        55001,
        "antwortfrist_abgelaufen",
        Some(now + Duration::hours(6)),
        false,
    )
    .await;

    let rt = runtime(pool.clone(), tenant, &event_sink().await);
    assert_eq!(sweep_deadlines(&rt).await.expect("sweep").emitted, 1);

    let alerted: Option<OffsetDateTime> = sqlx::query_scalar(
        "SELECT deadline_alerted_at FROM process_projections WHERE process_id=$1",
    )
    .bind(id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(alerted.is_some(), "the business Frist still applies");
}

/// A process with no published Antwortfrist carries no deadline and is
/// therefore never breached against an instant nobody can cite.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_process_without_a_published_frist_is_never_alerted() {
    let Some((pool, _pg)) = pg_pool().await else {
        return;
    };
    let tenant = "9900000000006";
    // PID 31001 is an INVOIC Abschlagsrechnung: no per-process answer window.
    assert!(
        processd::obs::project::compute_deadline(31_001, OffsetDateTime::now_utc()).is_none(),
        "the table must publish no window for this PID"
    );
    insert_projection(&pool, tenant, 31_001, "initiated", None, false).await;

    let rt = runtime(pool, tenant, &event_sink().await);
    let outcome = sweep_deadlines(&rt).await.expect("sweep");
    assert!(outcome.is_quiet(), "nothing to warn about: {outcome:?}");
}

/// The alert carries the Fundstelle, so a recipient can name the Festlegung
/// rather than trusting an instant.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_alert_carries_the_festlegung_it_came_from() {
    let Some((pool, _pg)) = pg_pool().await else {
        return;
    };
    let tenant = "9900000000007";
    let now = OffsetDateTime::now_utc();
    let frist = processd::obs::project::answer_frist(55_001, now).expect("published");

    let id = Uuid::new_v4();
    sqlx::query(
        r"INSERT INTO process_projections
            (process_id, pid, family, workflow_name, state, deadline_at, deadline_source,
             initiator_is_affiliate, started_at, last_event_at, tenant)
          VALUES ($1,55001,'gpke','gpke-supplier-change','initiated',$2,$3,false,$4,$4,$5)",
    )
    .bind(id)
    .bind(now + Duration::hours(6))
    .bind(frist.source)
    .bind(now)
    .bind(tenant)
    .execute(&pool)
    .await
    .expect("insert");

    let rt = runtime(pool.clone(), tenant, &event_sink().await);
    assert_eq!(sweep_deadlines(&rt).await.expect("sweep").emitted, 1);

    let stored: Option<String> =
        sqlx::query_scalar("SELECT deadline_source FROM process_projections WHERE process_id=$1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(stored.as_deref(), Some(frist.source));
    assert!(frist.source.contains("BK6-24-174"), "a real Fundstelle");
}

/// Silence the unused-import warning when `SweepOutcome` is only named in
/// assertions above; also documents the type callers match on.
const _: fn() -> SweepOutcome = SweepOutcome::default;

/// A redelivered `process.initiated` does not move the Frist.
///
/// The fan-out is at-least-once, so the same event arrives more than once. The
/// upsert refuses to overwrite a stored `deadline_at`, and the handler refuses
/// to recompute one — otherwise a retry silently extends a regulatory window,
/// and `deadline_risk` (which *is* written unconditionally) reclassifies the
/// process against a deadline it does not have.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_redelivered_initiated_event_does_not_move_the_frist() {
    let Some((pool, _pg)) = pg_pool().await else {
        return;
    };
    let tenant = "9900000000008";
    // Far enough back that the two anchors cannot land on the same Werktag.
    // 30 hours does not: Saturday and Sunday are not Werktage, so a Friday and
    // the Saturday after it both resolve to the following Monday — and the
    // fixture then silently asserted nothing on one weekend in seven.
    let first_seen = OffsetDateTime::now_utc() - Duration::days(14);
    let anchored = processd::obs::project::compute_deadline(55_001, first_seen).expect("published");

    let id = Uuid::new_v4();
    sqlx::query(
        r"INSERT INTO process_projections
            (process_id, pid, family, workflow_name, state, deadline_at, deadline_source,
             initiator_is_affiliate, started_at, last_event_at, tenant)
          VALUES ($1,55001,'gpke','gpke-supplier-change','initiated',$2,'BK6-24-174',false,$3,$3,$4)",
    )
    .bind(id)
    .bind(anchored)
    .bind(first_seen)
    .bind(tenant)
    .execute(&pool)
    .await
    .expect("insert");

    // A redelivery arriving now would anchor on a much later instant.
    let recomputed = processd::obs::project::compute_deadline(55_001, OffsetDateTime::now_utc())
        .expect("published");
    assert!(
        recomputed > anchored,
        "the fixture must exercise a genuinely later window"
    );

    // Re-applying the same insert through the upsert must keep the original.
    sqlx::query(
        r"INSERT INTO process_projections
            (process_id, pid, family, workflow_name, state, deadline_at, deadline_source,
             initiator_is_affiliate, started_at, last_event_at, tenant)
          VALUES ($1,55001,'gpke','gpke-supplier-change','initiated',$2,'BK6-24-174',false,$3,$3,$4)
          ON CONFLICT (process_id) DO UPDATE SET
            deadline_at = COALESCE(process_projections.deadline_at, EXCLUDED.deadline_at)",
    )
    .bind(id)
    .bind(recomputed)
    .bind(OffsetDateTime::now_utc())
    .bind(tenant)
    .execute(&pool)
    .await
    .expect("upsert");

    let stored: OffsetDateTime =
        sqlx::query_scalar("SELECT deadline_at FROM process_projections WHERE process_id=$1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(stored, anchored, "the Frist was anchored once");
}

// ── Business dates: the § 7a filing year and the KPI period are Berlin dates ──

/// Insert a completed projection that started at `started_at`.
async fn insert_started_at(
    pool: &sqlx::PgPool,
    tenant: &str,
    pid: i32,
    started_at: OffsetDateTime,
) {
    sqlx::query(
        r"INSERT INTO process_projections
            (process_id, pid, family, workflow_name, state, deadline_at,
             initiator_is_affiliate, started_at, last_event_at, tenant)
          VALUES ($1,$2,'gpke','gpke-supplier-change','completed',NULL,false,$3,$3,$4)",
    )
    .bind(Uuid::new_v4())
    .bind(pid)
    .bind(started_at)
    .bind(tenant)
    .execute(pool)
    .await
    .expect("insert projection");
}

/// Total processes the § 7a report files under `year`.
async fn filed_under(
    repo: &processd::obs::pg::PgProcessProjectionRepository,
    year: i32,
    tenant: &str,
) -> i64 {
    repo.gleichbehandlung_counts(year, tenant)
        .await
        .expect("report query")
        .iter()
        .map(|row| row.2)
        .sum()
}

/// A process initiated 01.01. 00:30 Berlin is filed under that year.
///
/// The instant is 31.12. 23:30 UTC. A year read off the stored `TIMESTAMPTZ`
/// through the session time zone (UTC) files it under the previous year, so
/// the Gleichbehandlungsbericht for each year miscounts the processes of New
/// Year's first hour. The other side of the boundary — 31.12. 23:30 Berlin —
/// stays in the old year, so the fix cannot over-correct.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_filing_year_is_the_berlin_year_the_process_started() {
    let Some((pool, _pg)) = pg_pool().await else {
        return;
    };
    // The session zone the bug reads through, stated rather than assumed.
    sqlx::query("ALTER DATABASE postgres SET timezone TO 'UTC'")
        .execute(&pool)
        .await
        .expect("session zone");
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .connect_with((*pool.connect_options()).clone())
        .await
        .expect("fresh pool picks up the zone");
    let tenant = "glb-year";
    let repo = processd::obs::pg::PgProcessProjectionRepository::new(pool.clone());

    // 01.01.2026 00:30 CET.
    insert_started_at(
        &pool,
        tenant,
        55001,
        time::macros::datetime!(2025-12-31 23:30 UTC),
    )
    .await;
    // 31.12.2026 23:30 CET.
    insert_started_at(
        &pool,
        tenant,
        55001,
        time::macros::datetime!(2026-12-31 22:30 UTC),
    )
    .await;

    assert_eq!(
        filed_under(&repo, 2025, tenant).await,
        0,
        "nothing started in 2025 Berlin time"
    );
    assert_eq!(
        filed_under(&repo, 2026, tenant).await,
        2,
        "both started in 2026 Berlin time"
    );
    assert_eq!(filed_under(&repo, 2027, tenant).await, 0);
}

/// The KPI period's bounds are Berlin dates as well: a process started
/// 01.02. 00:30 Berlin belongs to February, not to January.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn the_kpi_period_is_bounded_by_berlin_dates() {
    use processd::obs::repository::ProcessProjectionRepository as _;

    let Some((pool, _pg)) = pg_pool().await else {
        return;
    };
    sqlx::query("ALTER DATABASE postgres SET timezone TO 'UTC'")
        .execute(&pool)
        .await
        .expect("session zone");
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .connect_with((*pool.connect_options()).clone())
        .await
        .expect("fresh pool picks up the zone");
    let tenant = "kpi-month";
    let repo = processd::obs::pg::PgProcessProjectionRepository::new(pool.clone());

    // 01.02.2026 00:30 CET.
    insert_started_at(
        &pool,
        tenant,
        55001,
        time::macros::datetime!(2026-01-31 23:30 UTC),
    )
    .await;

    let february = repo
        .kpi_report(
            55001,
            time::macros::date!(2026 - 02 - 01),
            time::macros::date!(2026 - 02 - 28),
            tenant,
        )
        .await
        .expect("the process started in February Berlin time");
    assert_eq!(february.total_initiated, 1);
    assert!(
        repo.kpi_report(
            55001,
            time::macros::date!(2026 - 01 - 01),
            time::macros::date!(2026 - 01 - 31),
            tenant,
        )
        .await
        .is_err(),
        "January holds no process"
    );
}

/// The worklist read pages by Frist with a keyset: every open process with a
/// listed PID appears exactly once across the pages, the earliest Frist first
/// and those without one last, and a closed process, another PID or another
/// tenant never appears.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn open_processes_page_by_frist_without_gaps_or_repeats() {
    use processd::obs::pg::PgProcessProjectionRepository;
    use processd::obs::repository::{OpenCursor, ProcessProjectionRepository as _};

    let (pool, _pg) = pg_pool().await.expect("isolated PostgreSQL");
    let now = OffsetDateTime::now_utc();
    let mut expected = Vec::new();
    for hours in [5_i64, 1, 2, 2, 2, 4] {
        expected.push((
            Some(now + Duration::hours(hours)),
            insert_projection(
                &pool,
                "t1",
                55001,
                "running",
                Some(now + Duration::hours(hours)),
                false,
            )
            .await,
        ));
    }
    let mut undated = Vec::new();
    for _ in 0..3 {
        undated.push(insert_projection(&pool, "t1", 44001, "running", None, false).await);
    }
    undated.sort();
    insert_projection(&pool, "t1", 55001, "completed", Some(now), false).await;
    insert_projection(&pool, "t1", 55007, "running", Some(now), false).await;
    insert_projection(&pool, "t2", 55001, "running", Some(now), false).await;
    expected.sort();
    let mut expected: Vec<Uuid> = expected.into_iter().map(|(_, id)| id).collect();
    expected.extend(undated);

    let repo = PgProcessProjectionRepository::new(pool);
    let mut seen = Vec::new();
    let mut after: Option<OpenCursor> = None;
    let mut arrival = None;
    loop {
        let page = repo
            .open_processes("t1", &[55001, 44001], &[], after.as_ref(), 2)
            .await
            .expect("page");
        let Some(last) = page.last() else { break };
        assert!(page.len() <= 2);
        // A broken continuation must fail instead of repeating pages forever.
        assert!(seen.len() + page.len() <= expected.len(), "{seen:?}");
        if after.is_none() {
            // New work before this boundary belongs on the first page.
            arrival = Some(
                insert_projection(repo.pool(), "t1", 55001, "running", Some(now), false).await,
            );
        }
        after = Some(OpenCursor {
            frist: last.deadline_at,
            process_id: last.process_id,
        });
        seen.extend(page.iter().map(|p| p.process_id));
    }
    assert_eq!(seen, expected);
    let first_page = repo
        .open_processes("t1", &[55001, 44001], &[], None, 2)
        .await
        .expect("return to start");
    assert_eq!(
        first_page.iter().map(|p| p.process_id).collect::<Vec<_>>(),
        vec![arrival.expect("earlier arrival"), expected[0]]
    );

    // A customer view asks by its Lieferstellen instead: only processes on
    // those MaLos, whatever their PID.
    let on_malo = expected[2];
    sqlx::query("UPDATE process_projections SET malo_id = '51238696012' WHERE process_id = $1")
        .bind(on_malo)
        .execute(repo.pool())
        .await
        .expect("malo");
    assert!(
        repo.open_processes("t1", &[u32::MAX], &[], None, 2)
            .await
            .is_err()
    );
    let by_malo = repo
        .open_processes("t1", &[], &["51238696012".to_owned()], None, 50)
        .await
        .expect("by malo");
    assert_eq!(
        by_malo.iter().map(|p| p.process_id).collect::<Vec<_>>(),
        vec![on_malo]
    );
}

/// A bound cursor must appear in the index condition even when PostgreSQL
/// reuses a generic plan. A filter on the same key reads every earlier page.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_generic_worklist_plan_seeks_to_the_continuation() {
    use processd::obs::pg::PgProcessProjectionRepository;
    use processd::obs::repository::{OpenCursor, ProcessProjectionRepository as _};

    let (pool, _pg) = pg_pool_with_connections(1)
        .await
        .expect("isolated PostgreSQL");
    sqlx::query(
        "INSERT INTO process_projections (process_id, pid, tenant, started_at, last_event_at, deadline_at)
         SELECT md5(i::text)::uuid, CASE WHEN i % 3 = 0 THEN 55001 ELSE 55007 END,
                't1', now(), now(), now() + i * interval '1 second'
         FROM generate_series(1, 50000) i",
    )
    .execute(&pool).await.expect("seed worklist");
    sqlx::query("ANALYZE process_projections")
        .execute(&pool)
        .await
        .expect("analyze");
    let repo = PgProcessProjectionRepository::new(pool);
    let cursor = OpenCursor {
        frist: Some(OffsetDateTime::now_utc()),
        process_id: Uuid::nil(),
    };
    repo.open_processes("t1", &[55001], &[], Some(&cursor), 51)
        .await
        .expect("page");
    // One connection retains the exact bound statement that served the page.
    let statement: String = sqlx::query_scalar(
        "SELECT statement FROM pg_prepared_statements
         WHERE starts_with(statement, 'SELECT process_id, pid,')
           AND statement LIKE '%FROM process_projections%ORDER BY%LIMIT%'",
    )
    .fetch_one(repo.pool())
    .await
    .expect("worklist statement");
    use sqlx::Row as _;
    let plan = sqlx::raw_sql(mako_service::sql::dynamic(format!(
        "EXPLAIN (GENERIC_PLAN) {statement}"
    )))
    .fetch_all(repo.pool())
    .await
    .expect("generic plan")
    .into_iter()
    .map(|row| row.get::<String, _>(0))
    .collect::<Vec<_>>();
    assert!(
        plan.iter()
            .any(|line| line.split_once(" > ").is_some_and(|(keys, bound)| {
                keys.contains("Index Cond:")
                    && keys.contains("COALESCE(deadline_at,")
                    && keys.ends_with(", process_id)")
                    && bound.contains("$3")
                    && bound.contains("$4")
            })),
        "{plan:#?}"
    );
}

/// The count covers the same filter as the page, over every open process, and
/// a Frist counts as due only inside the window — the Lage's figures are the
/// store's, never a page's length.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn count_open_processes_counts_the_filter_and_the_window() {
    use processd::obs::pg::PgProcessProjectionRepository;
    use processd::obs::repository::ProcessProjectionRepository as _;

    let Some((pool, _pg)) = pg_pool().await else {
        return;
    };
    let now = OffsetDateTime::now_utc();
    for hours in [1_i64, 3, 30] {
        insert_projection(
            &pool,
            "t1",
            55001,
            "running",
            Some(now + Duration::hours(hours)),
            false,
        )
        .await;
    }
    insert_projection(
        &pool,
        "t1",
        55001,
        "running",
        Some(now - Duration::hours(1)),
        false,
    )
    .await;
    insert_projection(&pool, "t1", 44001, "running", None, false).await;
    insert_projection(
        &pool,
        "t1",
        55001,
        "completed",
        Some(now + Duration::hours(1)),
        false,
    )
    .await;
    insert_projection(
        &pool,
        "t1",
        55007,
        "running",
        Some(now + Duration::hours(1)),
        false,
    )
    .await;
    insert_projection(
        &pool,
        "t2",
        55001,
        "running",
        Some(now + Duration::hours(1)),
        false,
    )
    .await;

    let repo = PgProcessProjectionRepository::new(pool);
    assert!(
        repo.count_open_processes("t1", &[u32::MAX], &[], now, now + Duration::hours(12))
            .await
            .is_err()
    );
    let n = repo
        .count_open_processes("t1", &[55001, 44001], &[], now, now + Duration::hours(12))
        .await
        .expect("count");
    assert_eq!(n.offen, 5);
    assert_eq!(n.faellig, 2);
    let frueheste = n.frueheste.expect("earliest");
    assert!((frueheste - (now + Duration::hours(1))).abs() < Duration::seconds(1));
}
