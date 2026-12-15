//! Integration tests for `processd` PostgreSQL queries using testcontainers.
//!
//! # Why testcontainers?
//!
//! All processd SQL queries use `sqlx::query(…)` — dynamic, untype-checked.
//! This test module spins up a real PostgreSQL container, applies all migrations,
//! and exercises every query in the `pg` module to catch:
//!
//! - Column name mismatches (e.g. after a rename migration)
//! - Missing NOT NULL constraints surfaced at insert time
//! - Type-binding errors (e.g. wrong type for a UUID column)
//! - Missing rows / incorrect WHERE clauses
//!
//! These are exactly the errors that `sqlx::query!()` compile-time macros would
//! catch statically. `processd`'s queries are the runtime `sqlx::query` form, so
//! this suite is what checks them.
//!
//! # Running
//!
//! ```bash
//! # Requires Docker running locally:
//! cargo test --test sql_integration -p processd
//! ```
//!
//! Moving to `sqlx::query_as!()` would replace it with a compile-time check,
//! and needs an offline `.sqlx/` cache the workspace does not carry.

use testcontainers::runners::AsyncRunner;
use testcontainers_modules::postgres::Postgres;
use uuid::Uuid;

// ── Container lifecycle helper ────────────────────────────────────────────────

/// Container guard the test holds until it ends — dropping it removes the
/// container (no leak, no external reaper).
///
/// Every test here is `#[ignore]`d, which is what keeps `just ci` runnable
/// without a Docker daemon: `just test-db` adds `--include-ignored`, and there
/// Docker is a precondition rather than an option, so this helper panics
/// instead of skipping.
type PgContainer = testcontainers::ContainerAsync<testcontainers_modules::postgres::Postgres>;

async fn pg_pool() -> (sqlx::PgPool, PgContainer) {
    use testcontainers::ImageExt;
    let container = Postgres::default()
        .with_tag("17-alpine")
        .start()
        .await
        .expect("start postgres");
    let port = container.get_host_port_ipv4(5432).await.expect("get port");
    let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");

    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .connect(&url)
        .await
        .expect("connect");

    processd::pg::MIGRATOR.run(&pool).await.expect("migrate");

    (pool, container)
}

// ── Approval queue ────────────────────────────────────────────────────────────

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn approval_queue_enqueue_list_approve() {
    let (pool, _pg) = pg_pool().await;
    let queue = processd::pg::PgApprovalQueue::new(pool.clone());

    let process_id = Uuid::new_v4();
    let now = time::OffsetDateTime::now_utc();

    use processd::pg::approval::{ApprovalQueueEntry, QueueStatus};

    let entry = ApprovalQueueEntry::pending(
        process_id,
        55001,
        Some("12345678989".to_owned()),
        "test E_0624 event".to_owned(),
        now + time::Duration::minutes(45),
        mako_service::oidc::demo::TENANT.to_owned(),
        "test-regel",
    );
    let id = entry.id;
    queue
        .enqueue(
            &entry
                .with_commands(
                    "gpke.nb-lieferende.bestaetigen",
                    "gpke.nb-lieferende.ablehnen",
                    None,
                )
                .with_followup(
                    "gpke.zuordnung.beenden",
                    serde_json::json!({
                        "malo_id": "12345678989",
                        "empfaenger_mp_id": "9900111000002",
                        "transaktionsgrund": "ZC8",
                        "process_date": "2026-10-01",
                    }),
                    time::macros::datetime!(2026-10-01 10:00 UTC),
                ),
        )
        .await
        .expect("enqueue approval entry");

    // List pending
    let pending = queue
        .list(
            mako_service::oidc::demo::TENANT,
            Some(QueueStatus::Pending),
            None,
            50,
        )
        .await
        .expect("list pending");
    assert_eq!(pending.len(), 1, "expected 1 pending entry");
    assert_eq!(pending[0].id, id);
    assert_eq!(pending[0].pid, 55001);
    assert!(matches!(pending[0].status, QueueStatus::Pending));

    // Find by ID
    let entry = queue
        .find_by_id(id, mako_service::oidc::demo::TENANT)
        .await
        .expect("find_by_id")
        .expect("entry exists");
    assert_eq!(entry.process_id, process_id);
    assert_eq!(
        entry.approve_command.as_deref(),
        Some("gpke.nb-lieferende.bestaetigen")
    );

    // Claim: the decision is taken before any market command is dispatched.
    let claimed = queue
        .claim(
            id,
            mako_service::oidc::demo::TENANT,
            QueueStatus::Approved,
            "operator@example.com",
            Some("sha-of-the-sent-body"),
        )
        .await
        .expect("claim")
        .expect("a Pending entry is claimable");
    assert!(matches!(claimed.status, QueueStatus::Approved));
    assert!(claimed.decided_at.is_some(), "the claim stamps decided_at");
    assert_eq!(
        claimed.gesendet_sha256.as_deref(),
        Some("sha-of-the-sent-body"),
        "the claim stores the fingerprint of what goes out"
    );
    // The Meldepflicht rides the claim. It is dispatched after the answer and
    // states what was true when the decision was taken, so it has to come back
    // off the row rather than be rebuilt at approval time.
    assert_eq!(
        claimed.followup_command.as_deref(),
        Some("gpke.zuordnung.beenden")
    );
    assert_eq!(
        claimed
            .followup_payload
            .as_ref()
            .and_then(|p| p.get("process_date"))
            .and_then(serde_json::Value::as_str),
        Some("2026-10-01")
    );

    // A second operator cannot claim the same entry — one decision, one command.
    assert!(
        queue
            .claim(
                id,
                mako_service::oidc::demo::TENANT,
                QueueStatus::Rejected,
                "operator@example.com",
                None,
            )
            .await
            .expect("second claim")
            .is_none(),
        "an already-decided entry must not be claimable again"
    );

    // Releasing the claim (dispatch failed) makes it retryable.
    queue
        .unclaim(id, mako_service::oidc::demo::TENANT)
        .await
        .expect("unclaim");
    let released = queue
        .find_by_id(id, mako_service::oidc::demo::TENANT)
        .await
        .expect("find released")
        .expect("entry still exists");
    assert!(matches!(released.status, QueueStatus::Pending));
    assert_eq!(released.gesendet_sha256, None, "nothing went out");
    assert!(released.decided_at.is_none());

    queue
        .claim(
            id,
            mako_service::oidc::demo::TENANT,
            QueueStatus::Approved,
            "operator@example.com",
            Some("sha-of-the-sent-body"),
        )
        .await
        .expect("re-claim")
        .expect("a released entry is claimable again");

    // Expire stale (no stale entries — all decided)
    let expired_count = queue.expire_stale().await.expect("expire stale");
    assert_eq!(expired_count, 0, "decided entries must not be expired");
}

// ── Anmeldung decisions ───────────────────────────────────────────────────────

/// The queue is listed the earliest `expires_at` first — the order an
/// operator works it in — narrowed to one Marktrolle on request, and the
/// Entscheidungsbaum recorded at enqueue reads back unchanged.
#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn held_esa_documents_have_independent_decisions_on_one_subscription() {
    use processd::pg::approval::{ApprovalQueueEntry, PgApprovalQueue, QueueStatus};
    let (pool, _pg) = pg_pool().await;
    let queue = PgApprovalQueue::new(pool.clone());
    let tenant = mako_service::oidc::demo::TENANT;
    let process = Uuid::new_v4();
    let now = time::OffsetDateTime::now_utc();
    let entry = |pid, document: &str| {
        let mut e = ApprovalQueueEntry::pending(
            process,
            pid,
            None,
            "review".into(),
            now + time::Duration::days(1),
            tenant.into(),
            "esa-module",
        );
        e.request_document = Some(document.into());
        e
    };
    let first = entry(17007, "ORDER1");
    let second = entry(17007, "ORDER2");
    let cancellation = entry(39002, "ORDER1");
    let replay = entry(17007, "ORDER1");
    queue.enqueue(&first).await.unwrap();
    let (a, b) = tokio::join!(queue.enqueue(&second), queue.enqueue(&cancellation));
    a.unwrap();
    b.unwrap();
    queue.enqueue(&replay).await.unwrap();
    assert!(queue.find_by_id(replay.id, tenant).await.unwrap().is_none());
    let mut cases = std::collections::BTreeSet::new();
    for doc in [&first, &second, &cancellation] {
        let case = processd::klaerfall::freigabe_case(&pool, tenant, doc.id)
            .await
            .unwrap()
            .unwrap();
        assert!(cases.insert(case));
        let linked = processd::klaerfall::freigabe(&pool, tenant, case)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            (linked.id, linked.request_document.as_ref()),
            (doc.id, doc.request_document.as_ref())
        );
    }
    queue
        .claim(first.id, tenant, QueueStatus::Approved, "operator", None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        queue
            .find_by_id(second.id, tenant)
            .await
            .unwrap()
            .unwrap()
            .status,
        QueueStatus::Pending
    );
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn approval_queue_lists_by_expires_at_and_keeps_its_ebd() {
    use processd::freigabe::{Freigabe, FreigabeArt};
    use processd::pg::approval::{ApprovalQueueEntry, QueueStatus};
    let (pool, _pg) = pg_pool().await;
    let queue = processd::pg::PgApprovalQueue::new(pool.clone());
    let tenant = mako_service::oidc::demo::TENANT;
    let now = time::OffsetDateTime::now_utc();

    let entry = |hours: i64, rolle: &str| {
        ApprovalQueueEntry::pending(
            Uuid::new_v4(),
            55_001,
            Some("51238696012".to_owned()),
            format!("expires in {hours} h"),
            now + time::Duration::hours(hours),
            tenant.to_owned(),
            "test-regel",
        )
        .with_commands(
            "gpke.lieferbeginn.bestaetigen",
            "gpke.lieferbeginn.ablehnen",
            Some(rolle),
        )
        .with_ebd(mako_pruefung::codes::EBD_ANMELDUNG_DIREKT_ABLEHNBAR)
    };
    // Enqueued latest-first, so insertion order cannot pass for the answer.
    let late = entry(30, "NB");
    let lf = entry(20, "LF");
    let early = entry(10, "NB");
    for e in [&late, &lf, &early] {
        queue.enqueue(e).await.expect("enqueue");
    }

    let all = queue
        .list(tenant, Some(QueueStatus::Pending), None, 50)
        .await
        .expect("list");
    let ids: Vec<Uuid> = all.iter().map(|e| e.id).collect();
    assert_eq!(
        ids,
        vec![early.id, lf.id, late.id],
        "earliest expires_at first"
    );

    let nb = queue
        .list(tenant, Some(QueueStatus::Pending), Some("NB"), 50)
        .await
        .expect("list NB");
    let ids: Vec<Uuid> = nb.iter().map(|e| e.id).collect();
    assert_eq!(
        ids,
        vec![early.id, late.id],
        "only the NB's, still by expires_at"
    );

    // One process's entries, whatever else is pending — the Prozess page's
    // decision bar is not limited to the first page of the whole queue.
    let one = queue
        .list_page(
            tenant,
            &processd::pg::approval::QueueFilter {
                status: Some(QueueStatus::Pending),
                process_id: Some(lf.process_id),
                ..Default::default()
            },
            50,
            0,
        )
        .await
        .expect("list by process");
    assert_eq!(one.iter().map(|e| e.id).collect::<Vec<_>>(), vec![lf.id]);
    // Paging continues where the page ended, in the same order.
    let second = queue
        .list_page(
            tenant,
            &processd::pg::approval::QueueFilter {
                status: Some(QueueStatus::Pending),
                ..Default::default()
            },
            2,
            2,
        )
        .await
        .expect("second page");
    assert_eq!(
        second.iter().map(|e| e.id).collect::<Vec<_>>(),
        vec![late.id]
    );

    let stored = queue
        .find_by_id(early.id, tenant)
        .await
        .expect("find")
        .expect("exists");
    assert_eq!(stored.ablehnung_ebd.as_deref(), Some("E_0622"));
    let f = Freigabe::from_entry(&stored);
    assert_eq!(f.art, FreigabeArt::Eskaliert);
    assert_eq!(f.marktrolle.as_deref(), Some("NB"));
    assert_eq!(
        f.codes_ablehnen.as_ref().map(|a| a.ebd.as_str()),
        Some("E_0622")
    );
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn anmeldung_decisions_insert_and_list() {
    let (pool, _pg) = pg_pool().await;
    let repo = processd::pg::PgAnmeldungRepository::new(pool.clone());

    use processd::pg::anmeldung::{AnmeldungDecision, AnmeldungDecisionRecord};

    let process_id = Uuid::new_v4();
    let now = time::OffsetDateTime::now_utc();

    repo.insert(&AnmeldungDecisionRecord {
        id: Uuid::new_v4(),
        process_id,
        pid: 55001,
        malo_id: "12345678989".to_owned(),
        lf_mp_id: "9900100000001".to_owned(),
        decision: AnmeldungDecision::Accept,
        antwortcode: Some("A51".to_owned()),
        antwortcode_ebd: Some("E_0623".to_owned()),
        pruefschritt: None,
        detail: None,
        initiator_is_affiliate: false,
        decided_at: now,
        tenant: mako_service::oidc::demo::TENANT.to_owned(),
    })
    .await
    .expect("insert Accept decision");

    let records = repo
        .list(mako_service::oidc::demo::TENANT, 50)
        .await
        .expect("list decisions");
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].process_id, process_id);
    assert!(matches!(records[0].decision, AnmeldungDecision::Accept));
    // The tree round-trips. `antwortcode_ebd` was a column nothing wrote, so
    // every stored decision named a code without saying which EBD published it.
    assert_eq!(records[0].antwortcode.as_deref(), Some("A51"));
    assert_eq!(records[0].antwortcode_ebd.as_deref(), Some("E_0623"));
    let one = repo
        .find_by_process_id(process_id, mako_service::oidc::demo::TENANT)
        .await
        .expect("find_by_process_id")
        .expect("the decision");
    assert_eq!(one.antwortcode_ebd.as_deref(), Some("E_0623"));

    // STP rate: 1 accept out of 1 → 100%
    let rate = repo
        .stp_rate(mako_service::oidc::demo::TENANT, 7)
        .await
        .expect("stp_rate")
        .unwrap_or(0.0);
    assert!(
        (rate - 1.0).abs() < f64::EPSILON,
        "100% STP rate for single Accept, got {rate}"
    );
}

// ── Neuanlage — the E_0608 60-Werktage Prüflauf ──────────────────────────────

/// GPKE Teil 2 Kap. 2.2.2 and `E_0608` Prüfschritte 110 / 590: an Anmeldung whose
/// Marktlokation cannot be identified is re-checked daily and only refused once
/// the 60-Werktage window has run out.
///
/// The case log is what makes that possible — a decision engine with no memory
/// between runs cannot count Werktage or evidence the daily attempts.
///
/// `E_0608` is an NB tree, so `pg::neuanlage` compiles only for an NB build —
/// an `msb-only` or `lf-only` binary has no Prüflauf to remember.
#[cfg(any(feature = "role-nb-strom", feature = "role-nb-gas"))]
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn neuanlage_pruflauf_defers_records_and_resolves() {
    use mako_pruefung::nb::types::Marktlokationsart;
    use processd::pg::neuanlage::{
        NewNeuanlageFall, due_for_pruefung, fetch_case, list_cases, open_case, record_pruefung,
        set_identifikation,
    };

    let (pool, _pg) = pg_pool().await;
    const TENANT: &str = mako_service::oidc::demo::TENANT;
    let process_id = Uuid::new_v4();

    let ut = time::Date::from_calendar_date(2026, time::Month::March, 4).expect("valid");
    let letzter = mako_fristen::add_werktage(ut, 60, mako_fristen::HolidayCalendar::BdewMaKo);
    let new = NewNeuanlageFall {
        process_id,
        pid: 55_600,
        lf_mp_id: "9900100000001".to_owned(),
        marktlokationsart: Marktlokationsart::Verbrauchend,
        veraeusserungsform: None,
        uebertragungstag: ut,
        zuordnungsbeginn: time::Date::from_calendar_date(2026, time::Month::April, 1)
            .expect("valid"),
        letzter_pruefungstag: letzter,
    };

    let id = open_case(&pool, TENANT, &new)
        .await
        .expect("open case")
        .expect("a new case");

    // A redelivered ORDERS must not restart the Prüflauf clock.
    assert!(
        open_case(&pool, TENANT, &new)
            .await
            .expect("second open")
            .is_none(),
        "a redelivery reuses the open case"
    );

    // Day one: due, because no Prüfung has run.
    let today = time::Date::from_calendar_date(2026, time::Month::March, 5).expect("valid");
    let due = due_for_pruefung(&pool, TENANT, today, 100)
        .await
        .expect("due");
    assert_eq!(due.len(), 1);
    assert_eq!(due[0].id, id);
    assert_eq!(due[0].letzter_pruefungstag, letzter);

    // Recording today's Prüfung takes it out of today's batch and counts it —
    // the evidence that the daily obligation was met.
    record_pruefung(&pool, id, TENANT, today)
        .await
        .expect("record");
    assert!(
        due_for_pruefung(&pool, TENANT, today, 100)
            .await
            .expect("due")
            .is_empty(),
        "a case checked today is not due again today"
    );
    let after = fetch_case(&pool, id, TENANT)
        .await
        .expect("fetch")
        .expect("present");
    assert_eq!(after.pruefungen, 1);
    assert_eq!(after.letzte_pruefung_am, Some(today));

    // Tomorrow it is due again.
    let tomorrow = today.next_day().expect("next");
    assert_eq!(
        due_for_pruefung(&pool, TENANT, tomorrow, 100)
            .await
            .expect("due")
            .len(),
        1
    );

    // The operator identifies the Marktlokation: the case becomes due at once,
    // because the next pass now has something to walk the tree with.
    assert!(
        set_identifikation(&pool, id, TENANT, "51238696012", None)
            .await
            .expect("identify")
    );
    let due = due_for_pruefung(&pool, TENANT, today, 100)
        .await
        .expect("due");
    assert_eq!(due.len(), 1, "identification re-arms today's pass");
    assert_eq!(due[0].malo_id.as_deref(), Some("51238696012"));

    assert!(due[0].inspection.is_none());
    let (sent, mut received) = tokio::sync::mpsc::unbounded_channel();
    let endpoint = stand_in(axum::Router::new().route(
        "/api/v1/commands",
        axum::routing::post(move |axum::Json(command): axum::Json<serde_json::Value>| {
            let sent = sent.clone();
            async move {
                sent.send(command.clone()).unwrap();
                axum::Json(
                    serde_json::json!({"process_id": process_id, "command": command["command"]}),
                )
            }
        }),
    ))
    .await;
    let makod = mako_markt::makod_client::MakodClient::new(endpoint, "key".into());
    let cfg = processd::neuanlage_module::NeuanlageModuleConfig {
        identitaet: Default::default(),
        tenant: TENANT.into(),
        auto_accept: true,
    };
    let run = || processd::neuanlage_module::run_pruflauf(&cfg, &pool, &makod);
    assert_eq!(run().await.unwrap(), 1);
    assert_eq!(
        fetch_case(&pool, id, TENANT).await.unwrap().unwrap().status,
        "eskaliert"
    );
    assert!(matches!(
        received.try_recv(),
        Err(tokio::sync::mpsc::error::TryRecvError::Empty)
    ));
    let findings = processd::pg::NeuanlageInspection {
        participates_in_market_communication: true,
        first_commissioning: false,
        supplier_already_assigned: false,
        in_grid_area: true,
        assignment_requirements_met: true,
        quarter_hour_metering: None,
    };
    assert!(
        !set_identifikation(&pool, id, "another-tenant", "51238696012", Some(&findings))
            .await
            .unwrap()
    );
    assert!(
        set_identifikation(&pool, id, TENANT, "51238696012", Some(&findings))
            .await
            .unwrap()
    );
    let reopened = fetch_case(&pool, id, TENANT).await.unwrap().unwrap();
    assert_eq!(reopened.inspection.as_ref(), Some(&findings));
    assert!(
        set_identifikation(&pool, id, TENANT, "51238696012", None)
            .await
            .unwrap()
    );
    assert_eq!(
        fetch_case(&pool, id, TENANT)
            .await
            .unwrap()
            .unwrap()
            .inspection,
        Some(findings)
    );
    assert_eq!(reopened.status, "offen");
    assert!(reopened.detail.is_none());

    // Answering closes it and states what went out.
    assert_eq!(run().await.unwrap(), 1);
    let command = received.try_recv().expect("rejection dispatched");
    assert_eq!(
        command["command"],
        mako_markt::commands::GPKE_NEUANLAGE_ABLEHNEN
    );
    assert_eq!(command["payload"]["antwort_code"], "A03");
    assert_eq!(run().await.unwrap(), 0);
    assert!(matches!(
        received.try_recv(),
        Err(tokio::sync::mpsc::error::TryRecvError::Empty)
    ));
    let closed = fetch_case(&pool, id, TENANT)
        .await
        .expect("fetch")
        .expect("present");
    assert_eq!(closed.status, "beantwortet");
    assert_eq!(closed.antwortcode.as_deref(), Some("A03"));
    assert!(closed.beantwortet_at.is_some());
    assert!(
        due_for_pruefung(&pool, TENANT, tomorrow, 100)
            .await
            .expect("due")
            .is_empty(),
        "a closed case leaves the Prüflauf"
    );

    // The operator view filters by status.
    let offen = list_cases(&pool, TENANT, Some("offen"), 50)
        .await
        .expect("list");
    assert!(offen.is_empty());
    let all = list_cases(&pool, TENANT, None, 50).await.expect("list");
    assert_eq!(all.len(), 1);
}

/// The `beantwortet` status may not exist without the code that was sent —
/// `SG4 STS+E01` is Muss, so „answered, code unknown" is not a state.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_closed_neuanlage_case_must_state_its_antwortcode() {
    let (pool, _pg) = pg_pool().await;
    let err = sqlx::query(
        r"INSERT INTO neuanlage_faelle
              (tenant, process_id, pid, lf_mp_id, marktlokationsart, uebertragungstag,
               zuordnungsbeginn, letzter_pruefungstag, status)
          VALUES ('t', gen_random_uuid(), 55600, 'lf', 'VERBRAUCHEND',
                  DATE '2026-03-04', DATE '2026-04-01', DATE '2026-05-28', 'beantwortet')",
    )
    .execute(&pool)
    .await
    .expect_err("the CHECK must refuse a coded-less answer");
    assert!(
        err.to_string().contains("neuanlage_faelle"),
        "expected the table CHECK, got: {err}"
    );
}

// ── The two-phase Anmeldung ───────────────────────────────────────────────────

/// The Meldepflicht facts survive the wait for the LFA.
///
/// A Geschäftsvorfall 3 asks **every** Tranchen-LFA, and `E_0623` Prüfschritte
/// 510/520 count over all their answers — so the waiting row must not resolve on
/// the first one to arrive. It resolves when the last outstanding LFA answers,
/// or when the 09:00 Frist lapses and the rest are silence.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_tranchierte_anmeldung_waits_for_every_lfa() {
    let (pool, _pg) = pg_pool().await;
    let repo = processd::pg::abmeldeanfrage::PgAbmeldeanfrageRepository::new(pool);
    let tenant = mako_service::oidc::demo::TENANT;
    let process_id = Uuid::new_v4();
    let lfa = ["9900111000002", "9900111000003", "9900111000004"];

    let rec = processd::pg::abmeldeanfrage::AbmeldeanfrageRecord {
        antworten: serde_json::json!({}),
        anmeldung_process_id: process_id,
        malo_id: "51238696781".to_owned(),
        lfn_mp_id: "9900555000005".to_owned(),
        lfa_mp_ids: lfa.iter().map(|s| (*s).to_owned()).collect(),
        pid: 55077,
        anfrage: serde_json::json!({ "pid": 55077 }),
        meldung: serde_json::json!({}),
        received_at: time::OffsetDateTime::now_utc(),
        tenant: tenant.to_owned(),
    };
    repo.record(&rec).await.expect("record");

    let antwort = |code: &str| serde_json::json!({ "antwortcode": code, "zustimmung": true });

    // The first two leave the row waiting: two thirds of the Marktlokation is
    // not the Marktlokation.
    for lf in &lfa[..2] {
        assert!(
            repo.record_antwort(process_id, tenant, lf, &antwort("A40"), false)
                .await
                .expect("record answer")
                .is_none(),
            "{lf} answered, but others are still outstanding"
        );
    }

    // The last one resolves it, and every answer is there to count.
    let resolved = repo
        .record_antwort(process_id, tenant, lfa[2], &antwort("A40"), false)
        .await
        .expect("record last answer")
        .expect("the last answer resolves the row");
    for lf in &lfa {
        assert_eq!(
            resolved.antworten[*lf]["antwortcode"], "A40",
            "every LFA's answer is carried into the decision"
        );
    }

    assert!(
        repo.record_antwort(process_id, tenant, lfa[2], &antwort("A40"), false)
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        repo.record_antwort(process_id, tenant, lfa[2], &antwort("A41"), false)
            .await
            .unwrap()
            .is_none()
    );
    repo.acknowledge_resolution(process_id, tenant)
        .await
        .unwrap();
    assert!(
        repo.record_antwort(process_id, tenant, lfa[2], &antwort("A40"), false)
            .await
            .unwrap()
            .is_none()
    );

    // And it stays resolved: a redelivered answer must not decide twice.
    assert!(
        repo.record_antwort(process_id, tenant, lfa[0], &antwort("A40"), false)
            .await
            .expect("redelivery")
            .is_none()
    );
}

/// An interrupted Gas dispatch must resume from the same 44011, with the same
/// market role, boundary and command key, even when delivery occurs much later.
#[cfg(feature = "role-nb-gas")]
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn gas_resolution_retries_the_same_command_after_a_failed_handoff() {
    use axum::{
        Json, Router,
        http::{HeaderMap, StatusCode},
        routing::post,
    };
    use processd::nb_module::{AnmeldungPayload, NbModuleConfig, resume_after_lfa_antwort};
    use processd::pg::{
        PgAnmeldungRepository, PgApprovalQueue,
        abmeldeanfrage::{AbmeldeanfrageRecord, PgAbmeldeanfrageRepository},
    };
    use serde_json::{Value, json};
    use std::sync::{Arc, Mutex};
    use time::macros::datetime;

    let (pool, _pg) = pg_pool().await;
    let pending = PgAbmeldeanfrageRepository::new(pool.clone());
    let decisions = PgAnmeldungRepository::new(pool.clone());
    let queue = PgApprovalQueue::new(pool);
    let tenant = mako_service::oidc::demo::TENANT;
    let parent = Uuid::new_v4();
    let malo = "51238696012";
    let incumbent = "9800357000004";
    let applicant = "9800555000005";
    let application = AnmeldungPayload::parse(&json!({
        "subject": parent, "makopid": 44001,
        "data": {"malo_id": malo, "new_supplier": applicant, "grid_operator": "9800148000004",
                 "process_date": "20261030", "transaktionsgrund": "E03", "bilanzierungsmethode": "RLM"}
    })).unwrap().into_anfrage();
    pending
        .record(&AbmeldeanfrageRecord {
            anmeldung_process_id: parent,
            malo_id: malo.into(),
            lfn_mp_id: applicant.into(),
            lfa_mp_ids: vec![incumbent.into()],
            pid: 44001,
            meldung: json!({"sparte":application.sparte,"lfn_mp_id":applicant,
                        "zuordnungsbeginn":application.process_date,"vorgangsnummer":"LF-44001",
                        "tranche":false,"altlieferant":incumbent}),
            anfrage: serde_json::to_value(&application).unwrap(),
            antworten: json!({}),
            received_at: datetime!(2026-09-29 12:00 UTC),
            tenant: tenant.into(),
        })
        .await
        .unwrap();

    let attempts = Arc::new(Mutex::new(Vec::new()));
    let observed = attempts.clone();
    let endpoint = stand_in(Router::new().route(
        "/api/v1/commands",
        post(move |headers: HeaderMap, Json(body): Json<Value>| {
            let observed = observed.clone();
            async move {
                let mut calls = observed.lock().unwrap();
                calls.push((
                    headers["idempotency-key"].to_str().unwrap().to_owned(),
                    body,
                ));
                if calls.len() == 1 {
                    (StatusCode::SERVICE_UNAVAILABLE, Json(json!({})))
                } else {
                    (
                        StatusCode::ACCEPTED,
                        Json(
                            json!({"process_id":parent,"command":"geli.lieferbeginn.bestaetigen"}),
                        ),
                    )
                }
            }
        }),
    ))
    .await;
    let config = NbModuleConfig {
        marktd_url: endpoint.clone(),
        marktd_api_key: "key".into(),
        identitaet: Default::default(),
        verbundene_lieferanten: Default::default(),
        tenant: tenant.into(),
        auto_accept: true,
        gas_bearbeitungsfrist_wt: 3,
    };
    let reader = mako_markt::marktd_client::MarktdClient::new(
        &endpoint,
        "key".into(),
        reqwest::Client::new(),
    );
    let makod = mako_markt::makod_client::MakodClient::new(endpoint, "key".into());
    let release = json!({
        "id": Uuid::new_v4(), "source":"urn:mako:makod:test", "time":"2026-10-20T09:00:00Z",
        "data":{"anmeldung_process_id":parent,"lfa_mp_id":incumbent,"zustimmung":true,
                "antwortcode":"E15","antwort_eingang_tag":"2026-09-30","zuordnungsende":"20261016"}
    });
    let resume = |event| {
        resume_after_lfa_antwort(
            event, &config, &reader, &makod, &decisions, &queue, &pending,
        )
    };
    assert!(resume(&release).await.is_err());
    let mut changed = release.clone();
    changed["data"]["antwort_eingang_tag"] = json!("2026-10-19");
    assert!(resume(&changed).await.unwrap());
    assert_eq!(attempts.lock().unwrap().len(), 1);
    assert!(resume(&release).await.unwrap());
    assert!(resume(&release).await.unwrap());

    let calls = attempts.lock().unwrap();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0], calls[1]);
    let (key, cmd) = &calls[0];
    assert_eq!(key, &format!("processd-nb-accept-{parent}"));
    assert_eq!(cmd["marktrolle"], "GNB");
    assert_eq!(cmd["command"], "geli.lieferbeginn.bestaetigen");
    assert_eq!(cmd["payload"]["process_id"], json!(parent));
    assert_eq!(cmd["payload"]["lfa_lieferende"], "20261016");
}

/// The source webhook may finish before either automatic handoff. PostgreSQL owns both retries.
#[cfg(feature = "role-nb-strom")]
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn automatic_strom_notice_resumes_without_source_redelivery() {
    use axum::{
        Json, Router,
        http::{HeaderMap, StatusCode},
        routing::{get, post},
    };
    use processd::nb_module::{
        AnmeldungPayload, NbModuleConfig, recover_automatic_notices, resume_after_lfa_antwort,
    };
    use processd::pg::{
        PgAnmeldungRepository, PgApprovalQueue,
        abmeldeanfrage::{AbmeldeanfrageRecord, PgAbmeldeanfrageRepository},
    };
    use serde_json::{Value, json};
    use std::sync::{Arc, Mutex};
    use time::macros::datetime;

    let (pool, _pg) = pg_pool().await;
    let pending = PgAbmeldeanfrageRepository::new(pool.clone());
    let tenant = mako_service::oidc::demo::TENANT;
    let parent = Uuid::new_v4();
    let malo = "51238696012";
    let incumbent = "9900111000002";
    let applicant = "9900555000005";
    let application = AnmeldungPayload::parse(&json!({
        "subject": parent, "makopid": 55001,
        "data": {"malo_id": malo, "new_supplier": applicant, "grid_operator": "9900357000004",
                 "process_date": "20261030", "transaktionsgrund": "E03"}
    }))
    .unwrap()
    .into_anfrage();
    pending
        .record(&AbmeldeanfrageRecord {
            anmeldung_process_id: parent,
            malo_id: malo.into(),
            lfn_mp_id: applicant.into(),
            lfa_mp_ids: vec![incumbent.into()],
            pid: 55001,
            antworten: json!({}),
            meldung: json!({"sparte":application.sparte,"lfn_mp_id":applicant,
            "zuordnungsbeginn":application.process_date,"vorgangsnummer":"LF-55001",
            "tranche":false,"altlieferant":incumbent}),
            anfrage: serde_json::to_value(application).unwrap(),
            received_at: datetime!(2026-09-29 12:00 UTC),
            tenant: tenant.into(),
        })
        .await
        .unwrap();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let observed = calls.clone();
    let endpoint = stand_in(
        Router::new()
            .route(
                "/api/v1/malos/{malo}/utilmd-stammdaten",
                get(|| async { Json(json!({"malo_id":"51238696012","sparte":mako_markt::domain::Sparte::Strom,"stichtag":time::macros::date!(2026-10-30),"zaehlwerke":[],"messlokationen":[]})) }),
            )
            .route(
                "/api/v1/commands",
                post(move |headers: HeaderMap, Json(cmd): Json<Value>| {
                    let observed = observed.clone();
                    async move {
                        let key = headers["idempotency-key"].to_str().unwrap();
                        assert!(!headers.contains_key("mako-akteur"));
                        let mut calls = observed.lock().unwrap();
                        calls.push((key.to_owned(), cmd.clone()));
                        match calls.len() {
                            1 => (
                                StatusCode::ACCEPTED,
                                Json(json!({"process_id":Uuid::new_v4(),
                        "command":cmd["command"], "idempotency_key":key})),
                            ),
                            3 => (
                                StatusCode::PRECONDITION_FAILED,
                                Json(json!({"code":"confirmation_receipt_pending"})),
                            ),
                            _ => (
                                StatusCode::ACCEPTED,
                                Json(json!({"process_id":parent,
                        "command":cmd["command"], "idempotency_key":key})),
                            ),
                        }
                    }
                }),
            ),
    )
    .await;
    let makod = mako_markt::makod_client::MakodClient::new(&endpoint, "key".into());
    let config = NbModuleConfig {
        marktd_url: endpoint.clone(),
        marktd_api_key: "key".into(),
        identitaet: Default::default(),
        verbundene_lieferanten: Default::default(),
        tenant: tenant.into(),
        auto_accept: true,
        gas_bearbeitungsfrist_wt: 3,
    };
    let reader = mako_markt::marktd_client::MarktdClient::new(
        &endpoint,
        "key".into(),
        reqwest::Client::new(),
    );
    let answer = json!({"id":Uuid::new_v4(),"source":"urn:mako:makod:test","time":"2026-09-30T07:00:00Z",
        "data":{"anmeldung_process_id":parent,"lfa_mp_id":incumbent,"zustimmung":true,"antwortcode":"A33"}});
    assert!(
        resume_after_lfa_antwort(
            &answer,
            &config,
            &reader,
            &makod,
            &PgAnmeldungRepository::new(pool.clone()),
            &PgApprovalQueue::new(pool.clone()),
            &pending
        )
        .await
        .unwrap()
    );
    assert!(calls.lock().unwrap().is_empty());
    assert!(
        pending
            .claim_notice("another-tenant")
            .await
            .unwrap()
            .is_none()
    );
    for _ in 0..4 {
        sqlx::query("UPDATE abmeldeanfragen SET notice_retry_at = now() WHERE tenant = $1 AND anmeldung_process_id = $2 AND notice_payload IS NOT NULL")
            .bind(tenant).bind(parent).execute(&pool).await.unwrap();
        let restarted = PgAbmeldeanfrageRepository::new(pool.clone());
        recover_automatic_notices(&restarted, tenant, &makod)
            .await
            .unwrap();
    }
    let calls = calls.lock().unwrap();
    assert_eq!(calls.len(), 4, "{calls:?}");
    assert_eq!(calls[0], calls[1]);
    assert_eq!(calls[2], calls[3]);
    assert_eq!(calls[0].0, format!("processd-nb-accept-{parent}"));
    assert_eq!(calls[3].0, format!("processd-nb-beenden-{parent}"));
    assert_eq!(calls[3].1["marktrolle"], "NB");
    let body = &calls[3].1["payload"];
    assert_eq!(body["anmeldung_process_id"], json!(parent));
    assert_eq!(body["empfaenger_mp_id"], incumbent);
    assert_eq!(body["process_date"], "2026-10-30");
}

/// A lapsed 09:00 Frist resolves the row whatever is still outstanding: the LFA
/// that did not answer answered with silence, which GPKE Teil 2 Kap. 2.1.2 makes a
/// Zustimmung — „Verstreicht die Frist, ohne dass eine Antwort beim NB eingeht,
/// gilt dies als Bestätigung nach Fall a)".
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_lapsed_frist_resolves_a_tranchierte_anmeldung_at_once() {
    let (pool, _pg) = pg_pool().await;
    let repo = processd::pg::abmeldeanfrage::PgAbmeldeanfrageRepository::new(pool);
    let tenant = mako_service::oidc::demo::TENANT;
    let process_id = Uuid::new_v4();

    repo.record(&processd::pg::abmeldeanfrage::AbmeldeanfrageRecord {
        antworten: serde_json::json!({}),
        anmeldung_process_id: process_id,
        malo_id: "51238696781".to_owned(),
        lfn_mp_id: "9900555000005".to_owned(),
        lfa_mp_ids: vec!["9900111000002".to_owned(), "9900111000003".to_owned()],
        pid: 55077,
        anfrage: serde_json::json!({ "pid": 55077 }),
        meldung: serde_json::json!({}),
        received_at: time::OffsetDateTime::now_utc(),
        tenant: tenant.to_owned(),
    })
    .await
    .expect("record");

    // One of the two answered; the Frist lapses on the other.
    let resolved = repo
        .record_antwort(
            process_id,
            tenant,
            "9900111000002",
            &serde_json::json!({ "antwortcode": null }),
            true,
        )
        .await
        .expect("lapse")
        .expect("a lapsed Frist resolves the row even with an LFA outstanding");
    assert!(
        resolved.antworten.get("9900111000003").is_none(),
        "the silent LFA carries no entry — the tree reads that as a Zustimmung"
    );
}

/// Phase one writes the Anmeldung's facts and phase two runs hours later, when
/// the LFA has answered or its 09:00 window has lapsed. The Beendigung der
/// Zuordnung (55037 / 44037) states the **Altlieferant** and the
/// **Zuordnungsende** — neither of which is in the serialised `AnmeldungAnfrage`
/// and both of which the projection has moved on from by then — so they travel
/// with the waiting row or the Meldung cannot be sent at all.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_waiting_anmeldung_carries_its_meldepflicht_facts() {
    let (pool, _pg) = pg_pool().await;
    let repo = processd::pg::abmeldeanfrage::PgAbmeldeanfrageRepository::new(pool);
    let tenant = mako_service::oidc::demo::TENANT;
    let process_id = Uuid::new_v4();

    let meldung = serde_json::json!({
        "sparte": "strom",
        "lfn_mp_id": "9900555000005",
        "zuordnungsbeginn": "2026-10-01",
        "vorgangsnummer": "VG-4711",
        "tranche": false,
        "altlieferant": "9900111000002",
    });
    let rec = processd::pg::abmeldeanfrage::AbmeldeanfrageRecord {
        antworten: serde_json::json!({}),
        anmeldung_process_id: process_id,
        malo_id: "51238696781".to_owned(),
        lfn_mp_id: "9900555000005".to_owned(),
        lfa_mp_ids: vec!["9900111000002".to_owned()],
        pid: 55001,
        anfrage: serde_json::json!({ "pid": 55001 }),
        meldung: meldung.clone(),
        received_at: time::OffsetDateTime::now_utc(),
        tenant: tenant.to_owned(),
    };

    use processd::pg::abmeldeanfrage::Waiting;
    assert_eq!(
        repo.record(&rec).await.expect("record"),
        Waiting::Recorded,
        "first write lands"
    );
    // The row is written before the Anfrage goes out, so a redelivery that
    // arrives before the dispatch succeeded must send it rather than return —
    // nothing else ever will: no 55010 means no 09:00 window and no lapse.
    assert_eq!(
        repo.record(&rec).await.expect("re-record"),
        Waiting::Unsent,
        "a row whose Anfrage never went out is not a duplicate"
    );
    repo.mark_anfrage_sent(process_id, tenant)
        .await
        .expect("stamp the dispatch");
    assert_eq!(
        repo.record(&rec).await.expect("re-record after dispatch"),
        Waiting::AlreadySent,
        "a redelivered Anmeldung must not ask the LFA twice"
    );

    let pending = repo.list_pending(tenant, 10).await.expect("list pending");
    assert_eq!(pending.len(), 1);
    assert_eq!(
        pending[0].meldung, meldung,
        "the operator view carries it too"
    );

    let taken = repo
        .take(process_id, tenant)
        .await
        .expect("take")
        .expect("the row is waiting");
    assert_eq!(
        taken.meldung, meldung,
        "phase two reads back exactly what phase one froze"
    );

    assert!(
        repo.take(process_id, tenant)
            .await
            .expect("re-take")
            .is_none(),
        "the LFA's answer and the 09:00 lapse race; only one may resume"
    );
    // …and once the decision is made, a late redelivery is a duplicate, not an
    // unsent Anfrage: the row is resolved and there is nothing left to send.
    assert_eq!(
        repo.record(&rec).await.expect("record after resolve"),
        Waiting::AlreadySent
    );
}

// ── A decision passes makod's pre-send check before it is marked ─────────────

/// A stand-in that answers whatever it is asked with `200`.
async fn stand_in(app: axum::Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}")
}

async fn deliver(service: &str, event: &serde_json::Value, secret: &[u8]) -> reqwest::StatusCode {
    let id = event["id"].as_str().unwrap();
    let now = time::OffsetDateTime::now_utc().unix_timestamp();
    let body = event.to_string();
    let signature = mako_service::webhook::sign(secret, id, now, body.as_bytes()).unwrap();
    reqwest::Client::new()
        .post(format!("{service}/webhook"))
        .header("content-type", "application/json")
        .header("webhook-id", id)
        .header("webhook-timestamp", now)
        .header("webhook-signature", signature)
        .body(body)
        .send()
        .await
        .unwrap()
        .status()
}

/// fristen-and-deadlines/SR-025. A confirmed LFZ handoff retains its source case and recipient across a retry.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn only_the_addressed_signed_confirmation_resumes_its_lfz_handoff() {
    use axum::{
        Json, Router,
        http::{HeaderMap, StatusCode},
        routing::post,
    };
    use serde_json::{Value, json};
    use std::sync::{Arc, Mutex};

    let (pool, _pg) = pg_pool().await;
    let calls = Arc::new(Mutex::new(Vec::new()));
    let captured = calls.clone();
    let endpoint = stand_in(Router::new().route(
        "/api/v1/commands",
        post(move |headers: HeaderMap, Json(body): Json<Value>| {
            let captured = captured.clone();
            async move {
                let key = headers["idempotency-key"].to_str().unwrap().to_owned();
                let mut seen = captured.lock().unwrap();
                seen.push((key.clone(), body.clone()));
                if seen.len() == 1 {
                    return (
                        StatusCode::PRECONDITION_FAILED,
                        Json(json!({"code": "confirmation_receipt_pending"})),
                    );
                }
                (
                    StatusCode::ACCEPTED,
                    Json(json!({
                        "process_id": body["payload"]["anmeldung_process_id"],
                        "command": body["command"], "idempotency_key": key,
                    })),
                )
            }
        }),
    ))
    .await;
    let tenant = "lfz-test";
    let config = serde_json::from_value(json!({
        "allow_insecure_no_auth": true,
        "http": {}, "database": {"url":"postgres://unused/processd"},
        "identity": {"tenant":tenant, "nb_mp_ids":["9900357000004","9800148000004"], "verbundene_lieferanten": []},
        "webhook": {"inbound_secret": "signed-lfz"},
        "makod": {"url": endpoint, "api_key": "test"},
        "marktd": {"url": endpoint, "api_key": "test"},
    })).unwrap();
    let service = stand_in(
        mako_service::build_for_test_on::<processd::Processd>(config, pool)
            .await
            .unwrap(),
    )
    .await;
    for (pid, workflow, role, nb, command, enabled) in [
        (
            55_002,
            "gpke-supplier-change",
            "NB",
            "9900357000004",
            "gpke.zuordnung.aufheben",
            cfg!(feature = "role-nb-strom"),
        ),
        (
            55_078,
            "gpke-supplier-change",
            "NB",
            "9900357000004",
            "gpke.zuordnung.aufheben",
            cfg!(feature = "role-nb-strom"),
        ),
        (
            44_002,
            "geli-gas-supplier-change",
            "GNB",
            "9800148000004",
            "geli.zuordnung.aufheben",
            cfg!(feature = "role-nb-gas"),
        ),
    ] {
        if !enabled {
            continue;
        }
        let id = Uuid::new_v4();
        let event = json!({
            "specversion": "1.0", "source": mako_service::source("marktd", tenant),
            "id": Uuid::new_v4(), "time": "2026-11-03T08:00:00Z", "subject": id,
            "dataclassification": "confidential", "dataregulation": "GDPR", "datacategory": "standard",
            "type": mako_events::mako::PROCESS_COMPLETED,
            "makopid": pid, "makoworkflow": workflow,
            "data": {
                "pid": pid, "accepted": true, "grid_operator": nb, "malo_id": "51238696012",
                "displaced_assignments": [{
                    "supplier": "9900001000002", "location": "51238696012",
                    "tranche": false, "start": "2026-12-01",
                }],
            },
        });
        let previous = calls.lock().unwrap().len();
        assert_eq!(
            deliver(&service, &event, b"wrong-secret").await,
            StatusCode::UNAUTHORIZED
        );
        let mut other_tenant = event.clone();
        other_tenant["source"] = mako_service::source("marktd", "another-tenant").into();
        assert_eq!(
            deliver(&service, &other_tenant, b"signed-lfz").await,
            StatusCode::FORBIDDEN
        );
        let mut foreign = event.clone();
        foreign["data"]["grid_operator"] = "9900001000002".into();
        assert_eq!(
            deliver(&service, &foreign, b"signed-lfz").await,
            StatusCode::NO_CONTENT
        );
        let mut mismatched = event.clone();
        mismatched["makoworkflow"] = "another-workflow".into();
        assert_eq!(
            deliver(&service, &mismatched, b"signed-lfz").await,
            StatusCode::UNPROCESSABLE_ENTITY
        );
        assert_eq!(calls.lock().unwrap().len(), previous);
        if previous == 0 {
            assert_eq!(
                deliver(&service, &event, b"signed-lfz").await,
                StatusCode::INTERNAL_SERVER_ERROR
            );
        }
        assert_eq!(
            deliver(&service, &event, b"signed-lfz").await,
            StatusCode::OK
        );
        let seen = calls.lock().unwrap();
        for (key, body) in &seen[previous..] {
            assert_eq!(key, &format!("processd-lfz-{id}"));
            assert_eq!(body["command"], command);
            assert_eq!(body["marktrolle"], role);
            assert_eq!(
                body["payload"],
                json!({"anmeldung_process_id":id, "malo_id":"51238696012"})
            );
        }
    }
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn joint_tranche_approval_is_refused_in_preview_and_execution_without_claiming() {
    use mako_service::mcp::conformance::Endpoint;
    use mako_service::oidc::demo;
    use processd::pg::approval::{ApprovalQueueEntry, QueueStatus};

    use mako_pruefung::codes::{Cluster, EBD_ANMELDUNG_DIREKT_ABLEHNBAR, codes_im_cluster};

    let (pool, _pg) = pg_pool().await;
    let queue = processd::pg::PgApprovalQueue::new(pool.clone());
    let mut entry = ApprovalQueueEntry::pending(
        Uuid::new_v4(),
        55_077,
        Some("51238696012".into()),
        "tranche_notice_roster".into(),
        time::OffsetDateTime::now_utc() + time::Duration::hours(2),
        demo::TENANT.into(),
        "nb-module",
    )
    .with_reject_command(mako_markt::commands::GPKE_LIEFERBEGINN_ABLEHNEN, Some("NB"))
    .with_ebd(EBD_ANMELDUNG_DIREKT_ABLEHNBAR);
    entry.tranche_review = Some(processd::freigabe::TrancheReview {
        application_reference: Some("APP-1".into()),
        effective_date: "2026-12-01".into(),
        assignments: vec![processd::freigabe::TrancheShare {
            supplier_id: "9900000000001".into(),
            tranche_id: Some("10001234558".into()),
            percentage: "37.25".into(),
        }],
    });
    queue.enqueue(&entry).await.unwrap();
    let mut cfg: processd::config::Config =
        toml::from_str(include_str!("../../../../deploy/demo/processd.toml")).unwrap();
    let (sent, mut received) = tokio::sync::mpsc::unbounded_channel();
    cfg.makod.as_mut().unwrap().url = stand_in(axum::Router::new()
        .route("/api/v1/probe/{command}", axum::routing::post(|| async {
            axum::Json(serde_json::json!({"urteil":"besteht","nachrichten":[]}))
        }))
        .route("/api/v1/commands", axum::routing::post(move |axum::Json(body): axum::Json<serde_json::Value>| async move {
            sent.send(body).unwrap();
            (axum::http::StatusCode::ACCEPTED, axum::Json(serde_json::json!({"process_id":entry.process_id, "command":mako_markt::commands::GPKE_LIEFERBEGINN_ABLEHNEN})))
        }))).await;
    let app = mako_service::build_for_test_on::<processd::Processd>(cfg, pool)
        .await
        .unwrap();
    let operator = demo::mint(demo::persona("nb").unwrap());
    let reader = demo::mint(&demo::Persona {
        id: "reader",
        name: "Reader",
        sub: "reader",
        roles: &[],
    });
    let mcp = Endpoint::serve(app.clone(), "/mcp").await;
    let read = async |tool: &str, args: serde_json::Value| {
        let reply = mcp.post(&[("MCP-Protocol-Version", "2025-11-25"), ("Authorization", &format!("Bearer {reader}"))],
            &serde_json::json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":tool,"arguments":args}})).await;
        assert!(
            reply.message["result"]["structuredContent"].is_object(),
            "{}",
            reply.body
        );
        reply.message["result"]["structuredContent"].clone()
    };
    let view = read("get_queue_entry", serde_json::json!({"id":entry.id})).await;
    assert_eq!(
        view["tranche_review"]["assignments"][0]["percentage"],
        "37.25"
    );
    assert_eq!(view["kann_freigeben"], false);
    assert_eq!(view["kann_ablehnen"], true);
    let preview = read(
        "rehearse_decision",
        serde_json::json!({"id":entry.id,"freigeben":true}),
    )
    .await;
    assert_eq!(preview["urteil"], "abgelehnt");
    assert_eq!(preview["grund"]["code"], "tranche_information_unresolved");
    assert!(preview["command"].is_null() && preview["body_sha256"].is_null());
    let base = stand_in(app).await;
    let client = reqwest::Client::new();
    let decide = |action: &str, token: &str| {
        client
            .post(format!("{base}/api/v1/queue/{}/{action}", entry.id))
            .bearer_auth(token)
    };
    assert_eq!(
        decide("approve", &reader)
            .json(&serde_json::json!({}))
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::FORBIDDEN
    );
    let refused = decide("approve", &operator)
        .json(&serde_json::json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), reqwest::StatusCode::PRECONDITION_FAILED);
    let problem: serde_json::Value = refused.json().await.unwrap();
    assert_eq!(problem["code"], preview["grund"]["code"]);
    let after = queue
        .find_by_id(entry.id, demo::TENANT)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(after.status, QueueStatus::Pending);
    assert!(after.decided_at.is_none() && after.gesendet_sha256.is_none());
    assert_eq!(
        after.tranche_review.unwrap().assignments[0].percentage,
        "37.25"
    );
    assert!(received.try_recv().is_err());

    let code = codes_im_cluster(EBD_ANMELDUNG_DIREKT_ABLEHNBAR, Cluster::Ablehnung)
        .next()
        .unwrap()
        .code;
    let rejection = read("rehearse_decision", serde_json::json!({"id":entry.id,"freigeben":false,"antwort_code":code,"antwort_tree":EBD_ANMELDUNG_DIREKT_ABLEHNBAR})).await;
    assert_eq!(rejection["urteil"], "besteht", "{rejection}");
    assert_eq!(
        rejection["command"],
        mako_markt::commands::GPKE_LIEFERBEGINN_ABLEHNEN
    );
    let answer = serde_json::json!({"antwort_code":code,"antwort_tree":EBD_ANMELDUNG_DIREKT_ABLEHNBAR,"body_sha256":rejection["body_sha256"]});
    assert_eq!(
        decide("reject", &reader)
            .json(&answer)
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::FORBIDDEN
    );
    let response = decide("reject", &operator)
        .json(&answer)
        .send()
        .await
        .unwrap();
    assert!(
        response.status().is_success(),
        "{}",
        response.text().await.unwrap()
    );
    let command = received
        .try_recv()
        .expect("the lawful rejection was dispatched");
    assert_eq!(command["command"], rejection["command"]);
    assert_eq!(command["payload"], rejection["payload"]);
    let decided = queue
        .find_by_id(entry.id, demo::TENANT)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(decided.status, QueueStatus::Rejected);
    assert_eq!(
        decided.gesendet_sha256.as_deref(),
        rejection["body_sha256"].as_str()
    );
}

/// An approval of a held answer whose message makod's pre-send check refuses
/// is answered 422 with the rule — the entry stays pending and nothing is
/// sent. The proposal's origin does not matter: the server checks, and it
/// holds with agentd off.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_refused_agent_proposal_is_not_approvable_unchanged_over_rest() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (pool, pg) = pg_pool().await;
    let port = pg.get_host_port_ipv4(5432).await.expect("port");
    let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");

    let sent = Arc::new(AtomicUsize::new(0));
    let counter = sent.clone();
    let makod = stand_in(
        axum::Router::new()
            .route(
                "/api/v1/probe/{command}",
                axum::routing::post(|| async {
                    axum::Json(serde_json::json!({
                        "urteil": "abgelehnt", "stufe": "pruefung",
                        "grund": "the UTILMD violates its AHB profile",
                        "nachrichten": [{ "segmente": [],
                            "befunde": [{ "text": "Muss", "regel": "AHB-55002-1" }] }]
                    }))
                }),
            )
            .route(
                "/api/v1/commands",
                axum::routing::post(move || {
                    counter.fetch_add(1, Ordering::SeqCst);
                    async { axum::http::StatusCode::ACCEPTED }
                }),
            ),
    )
    .await;
    let marktd =
        stand_in(axum::Router::new().fallback(|| async { axum::http::StatusCode::OK })).await;

    let mut cfg: toml::Value =
        toml::from_str(include_str!("../../../../deploy/demo/processd.toml")).expect("parses");
    cfg["database"]["url"] = toml::Value::String(url);
    if let Some(db) = cfg["database"].as_table_mut() {
        db.remove("migration_url");
    }
    cfg["makod"]["url"] = toml::Value::String(makod);
    cfg["marktd"]["url"] = toml::Value::String(marktd);
    let app = mako_service::build_for_test_on::<processd::Processd>(
        cfg.try_into().expect("a processd configuration"),
        pool.clone(),
    )
    .await
    .expect("the router builds");
    let base = stand_in(app).await;

    use processd::pg::approval::{ApprovalQueueEntry, QueueStatus};
    let tenant = mako_service::oidc::demo::TENANT;
    let entry = ApprovalQueueEntry::pending(
        Uuid::new_v4(),
        55_001,
        Some("51238696012".to_owned()),
        "held by an agent's proposal".to_owned(),
        time::OffsetDateTime::now_utc() + time::Duration::hours(2),
        tenant.to_owned(),
        "test-regel",
    )
    .with_commands(
        "gpke.lieferbeginn.bestaetigen",
        "gpke.lieferbeginn.ablehnen",
        Some("NB"),
    )
    .with_ebd("E_0623")
    .with_answer_payload(serde_json::json!({ "antwort_code": "A51", "antwort_tree": "E_0623" }));
    let queue = processd::pg::PgApprovalQueue::new(pool.clone());
    queue.enqueue(&entry).await.expect("enqueue");

    let resp = reqwest::Client::new()
        .post(format!("{base}/api/v1/queue/{}/approve", entry.id))
        .header("content-type", "application/json")
        .body("{}")
        .send()
        .await
        .expect("answered");
    let status = resp.status().as_u16();
    let body: serde_json::Value = resp.json().await.expect("a problem body");
    assert_eq!(status, 422, "{body}");
    assert_eq!(body["code"], "pruefung_abgelehnt", "{body}");
    assert_eq!(body["regeln"][0], "AHB-55002-1", "{body}");

    let after = queue
        .find_by_id(entry.id, tenant)
        .await
        .expect("read")
        .expect("present");
    assert_eq!(after.status, QueueStatus::Pending, "nothing was marked");
    assert!(after.decided_by.is_none());
    assert_eq!(sent.load(Ordering::SeqCst), 0, "nothing was sent");
}

/// An approval stores the fingerprint of what it dispatched, the hash
/// `rehearse_decision` states as `body_sha256` — so a held answer approved as
/// proposed reads back `gesendet_sha256 == vorschlag_sha256`, and agentd reads
/// a proposal's fate off processd rather than off a client's report.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn an_approval_stores_the_fingerprint_of_what_it_sent() {
    let (pool, pg) = pg_pool().await;
    let port = pg.get_host_port_ipv4(5432).await.expect("port");
    let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
    let makod = stand_in(
        axum::Router::new()
            .route(
                "/api/v1/probe/{command}",
                axum::routing::post(|| async {
                    axum::Json(serde_json::json!({ "urteil": "besteht", "nachrichten": [] }))
                }),
            )
            .route(
                "/api/v1/commands",
                axum::routing::post(|| async {
                    (
                        axum::http::StatusCode::ACCEPTED,
                        axum::Json(serde_json::json!({
                            "process_id": Uuid::new_v4(),
                            "command": "gpke.lieferbeginn.bestaetigen",
                        })),
                    )
                }),
            ),
    )
    .await;
    let marktd =
        stand_in(axum::Router::new().fallback(|| async { axum::http::StatusCode::OK })).await;
    let mut cfg: toml::Value =
        toml::from_str(include_str!("../../../../deploy/demo/processd.toml")).expect("parses");
    cfg["database"]["url"] = toml::Value::String(url);
    if let Some(db) = cfg["database"].as_table_mut() {
        db.remove("migration_url");
    }
    cfg["makod"]["url"] = toml::Value::String(makod);
    cfg["marktd"]["url"] = toml::Value::String(marktd);
    let app = mako_service::build_for_test_on::<processd::Processd>(
        cfg.try_into().expect("a processd configuration"),
        pool.clone(),
    )
    .await
    .expect("the router builds");
    let base = stand_in(app).await;

    use processd::pg::approval::{ApprovalQueueEntry, QueueStatus};
    let tenant = mako_service::oidc::demo::TENANT;
    let entry = ApprovalQueueEntry::pending(
        Uuid::new_v4(),
        55_001,
        Some("51238696012".to_owned()),
        "held for a person".to_owned(),
        time::OffsetDateTime::now_utc() + time::Duration::hours(2),
        tenant.to_owned(),
        "test-regel",
    )
    .with_commands(
        "gpke.lieferbeginn.bestaetigen",
        "gpke.lieferbeginn.ablehnen",
        Some("NB"),
    )
    .with_ebd("E_0623")
    .with_answer_payload(serde_json::json!({ "antwort_code": "A51", "antwort_tree": "E_0623" }));
    let proposed = entry.proposal_sha256().expect("a complete proposal");
    let queue = processd::pg::PgApprovalQueue::new(pool.clone());
    queue.enqueue(&entry).await.expect("enqueue");

    let resp = reqwest::Client::new()
        .post(format!("{base}/api/v1/queue/{}/approve", entry.id))
        .header("content-type", "application/json")
        .body("{}")
        .send()
        .await
        .expect("answered");
    assert_eq!(
        resp.status().as_u16(),
        204,
        "{}",
        resp.text().await.unwrap_or_default()
    );

    let after = queue
        .find_by_id(entry.id, tenant)
        .await
        .expect("read")
        .expect("present");
    assert_eq!(after.status, QueueStatus::Approved);
    assert_eq!(
        after.gesendet_sha256.as_deref(),
        Some(proposed.as_str()),
        "approved as proposed: the sent body is the proposal's"
    );
}

/// An approved supplier notice survives a stop on either side of the confirmation acknowledgement.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_held_strom_notice_resumes_with_its_original_operator_and_boundary() {
    use axum::{
        Json, Router,
        http::{HeaderMap, StatusCode},
        routing::post,
    };
    use mako_service::Daemon as _;
    use processd::pg::{
        PgApprovalQueue,
        approval::{ApprovalQueueEntry, DeliveryFailure},
    };
    use serde_json::{Value, json};
    use std::sync::{Arc, Mutex};

    let (pool, pg) = pg_pool().await;
    let tenant = mako_service::oidc::demo::TENANT;
    let parent = Uuid::new_v4();
    let inquiry = Uuid::new_v4();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let first_started = Arc::new(tokio::sync::Notify::new());
    let finish_first = Arc::new(tokio::sync::Notify::new());
    let commands = {
        let calls = calls.clone();
        let started = first_started.clone();
        let finish = finish_first.clone();
        post(move |headers: HeaderMap, Json(cmd): Json<Value>| {
            let calls = calls.clone();
            let started = started.clone();
            let finish = finish.clone();
            async move {
                let key = headers["idempotency-key"].to_str().unwrap().to_owned();
                let actor: Value =
                    serde_json::from_slice(headers["mako-akteur"].as_bytes()).unwrap();
                let confirmation = cmd["command"] == "gpke.lieferbeginn.bestaetigen";
                let reply = json!({
                    "command": cmd["command"], "idempotency_key":key,
                    "process_id": if confirmation { parent } else { inquiry },
                });
                let attempt = {
                    let mut calls = calls.lock().unwrap();
                    calls.push((key, actor, cmd));
                    calls.len()
                };
                match attempt {
                    1 => {
                        started.notify_one();
                        finish.notified().await;
                        (StatusCode::ACCEPTED, Json(reply))
                    }
                    2 => (
                        StatusCode::CONFLICT,
                        Json(
                            json!({"code":"duplicate_process","message":"private upstream details","process_id":Uuid::new_v4()}),
                        ),
                    ),
                    4 => (
                        StatusCode::PRECONDITION_FAILED,
                        Json(json!({"code":"confirmation_receipt_pending"})),
                    ),
                    5 => (StatusCode::SERVICE_UNAVAILABLE, Json(json!({}))),
                    _ => (StatusCode::ACCEPTED, Json(reply)),
                }
            }
        })
    };
    let upstream = stand_in(
        Router::new()
            .route(
                "/api/v1/probe/{command}",
                post(|| async { Json(json!({"urteil":"besteht","nachrichten":[]})) }),
            )
            .route("/api/v1/commands", commands),
    )
    .await;
    let port = pg.get_host_port_ipv4(5432).await.unwrap();
    let mut settings: toml::Value =
        toml::from_str(include_str!("../../../../deploy/demo/processd.toml")).unwrap();
    settings["database"]["url"] =
        format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres").into();
    settings["database"]
        .as_table_mut()
        .unwrap()
        .remove("migration_url");
    settings["makod"]["url"] = upstream.clone().into();
    settings["marktd"]["url"] = upstream.into();
    let config = || {
        settings
            .clone()
            .try_into::<processd::config::Config>()
            .unwrap()
    };
    // The test runner cancels this instance's workers, letting each restart below own recovery.
    let app = mako_service::build_for_test_on::<processd::Processd>(config(), pool.clone())
        .await
        .unwrap();
    let base = stand_in(app).await;
    let notice = json!({"malo_id":"51238696012","empfaenger_mp_id":"9900555000005","transaktionsgrund":"ZC8",
                        "anmeldung_process_id":parent,"process_date":"2026-10-16"});
    let entry = ApprovalQueueEntry::pending(
        parent,
        55001,
        Some("51238696012".into()),
        "held Wechsel".into(),
        time::OffsetDateTime::now_utc() + time::Duration::hours(1),
        tenant.into(),
        "test-rule",
    )
    .with_commands(
        "gpke.lieferbeginn.bestaetigen",
        "gpke.lieferbeginn.ablehnen",
        Some("NB"),
    )
    .with_ebd("E_0623")
    .with_answer_payload(
        json!({"antwort_code":"A51","antwort_tree":"E_0623","lfa_lieferende":"20261016"}),
    )
    .with_followup(
        "gpke.zuordnung.beenden",
        notice.clone(),
        time::macros::datetime!(2026-10-01 10:00 UTC),
    );
    let queue = PgApprovalQueue::new(pool.clone());
    queue.enqueue(&entry).await.unwrap();
    let path = format!("{base}/api/v1/queue/{}", entry.id);
    let request = reqwest::Client::new();
    let first = tokio::spawn(
        request
            .post(format!("{path}/approve"))
            .json(&json!({}))
            .send(),
    );
    tokio::time::timeout(std::time::Duration::from_secs(10), first_started.notified())
        .await
        .unwrap();
    assert_eq!(
        request
            .post(format!("{path}/reject"))
            .json(&json!({}))
            .send()
            .await
            .unwrap()
            .status(),
        409
    );
    let stage = async || {
        let row = queue.find_by_id(entry.id, tenant).await.unwrap().unwrap();
        serde_json::to_value(processd::freigabe::Freigabe::from_entry(&row)).unwrap()["pending_delivery"].clone()
    };
    assert_eq!(stage().await, "confirmation");
    let case = processd::klaerfall::freigabe_case(&pool, tenant, entry.id)
        .await
        .unwrap()
        .unwrap();
    let case_view = processd::klaerfall::get(
        &pool,
        tenant,
        case,
        &["ADMIN".into()],
        time::OffsetDateTime::now_utc(),
        None,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(case_view.klaerfall.delivery_approval_id, Some(entry.id));
    assert!(case_view.klaerfall.korrektur.is_none());
    assert!(
        !processd::klaerfall::resolve(&pool, tenant, case, "manually close", "other-operator")
            .await
            .unwrap()
    );
    let restart = async || {
        sqlx::query("UPDATE approval_queue SET dispatch_due_at=now() WHERE id=$1 AND tenant=$2")
            .bind(entry.id)
            .bind(tenant)
            .execute(&pool)
            .await
            .unwrap();
        let cfg = config();
        let shutdown = tokio_util::sync::CancellationToken::new();
        let ctx = mako_service::ServiceContext {
            pool: Some(pool.clone()),
            http: reqwest::Client::new(),
            shutdown: shutdown.clone(),
            einrichtung: Arc::new(mako_service::setup_report::<processd::Processd>(&cfg)),
        };
        let _restarted = processd::Processd::build(Arc::new(cfg), ctx).await.unwrap();
        shutdown
    };
    // A second instance acquires the lease while the first HTTP response is still in flight.
    let reclaimed = restart().await;
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            let row = queue.find_by_id(entry.id, tenant).await.unwrap().unwrap();
            if processd::freigabe::Freigabe::from_entry(&row)
                .last_delivery_failure
                .is_some()
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    finish_first.notify_one();
    assert_eq!(first.await.unwrap().unwrap().status(), 202);
    assert_eq!(stage().await, "confirmation");
    assert_eq!(calls.lock().unwrap().len(), 2);
    reclaimed.cancel();
    let view = processd::freigabe::Freigabe::from_entry(
        &queue.find_by_id(entry.id, tenant).await.unwrap().unwrap(),
    );
    assert!(view.last_delivery_failure.is_some());
    assert_eq!(
        view.last_delivery_failure_reason,
        Some(DeliveryFailure::CommandRefused)
    );
    assert!(
        !serde_json::to_string(&view)
            .unwrap()
            .contains("private upstream details")
    );
    assert_eq!(
        view.notice_deadline.as_deref(),
        Some("2026-10-01T10:00:00Z")
    );

    assert!(
        queue
            .find_by_id(entry.id, "another-tenant")
            .await
            .unwrap()
            .is_none()
    );
    for (expected, attempts, failure) in [
        (json!("supplier_notice"), 4, None),
        (
            json!("supplier_notice"),
            5,
            Some(DeliveryFailure::ServiceUnavailable),
        ),
        (Value::Null, 6, None),
    ] {
        let shutdown = restart().await;
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                let view = processd::freigabe::Freigabe::from_entry(
                    &queue.find_by_id(entry.id, tenant).await.unwrap().unwrap(),
                );
                if stage().await == expected
                    && calls.lock().unwrap().len() >= attempts
                    && view.last_delivery_failure_reason == failure
                    && view.last_delivery_failure.is_some() == failure.is_some()
                {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("startup retries the due leg");
        shutdown.cancel();
    }
    let approved: Value = sqlx::query_scalar("SELECT approved_dispatch FROM approval_queue WHERE id=$1 AND tenant=$2 AND confirmation_accepted_at IS NOT NULL AND dispatch_due_at IS NULL")
        .bind(entry.id).bind(tenant).fetch_one(&pool).await.unwrap();
    let calls = calls.lock().unwrap();
    assert_eq!(approved["answer"], calls[0].2["payload"]);
    assert_eq!(approved["actor"], calls[0].1);
    assert_eq!(calls.len(), 6);
    assert_eq!(calls[0], calls[1]);
    assert_eq!(calls[1], calls[2]);
    assert_eq!(calls[3], calls[4]);
    assert_eq!(calls[4], calls[5]);
    assert_eq!(calls[0].0, format!("processd-queue-approve-{}", entry.id));
    assert_eq!(calls[3].0, format!("processd-queue-followup-{}", entry.id));
    assert_eq!(calls[0].1, calls[3].1);
    assert_eq!(calls[0].1["unveraendert"], true);
    assert_eq!(calls[3].2["marktrolle"], "NB");
    assert_eq!(calls[3].2["payload"], notice);
}

/// A decision resent under the same `Idempotency-Key` — the Desk retrying
/// after a lost answer — is answered with the first answer and dispatches
/// once; the same key on another body is `422 idempotency_key_reuse`, never a
/// second decision. Without the key, the resend meets the Pending claim and
/// is `409 already_decided`, which tells the Desk its own decision failed.
#[tokio::test]
#[ignore = "requires Docker (testcontainers PostgreSQL)"]
async fn a_resent_decision_dispatches_once() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (pool, pg) = pg_pool().await;
    let port = pg.get_host_port_ipv4(5432).await.expect("port");
    let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
    let sent = Arc::new(AtomicUsize::new(0));
    let counter = sent.clone();
    let makod = stand_in(
        axum::Router::new()
            .route(
                "/api/v1/probe/{command}",
                axum::routing::post(|| async {
                    axum::Json(serde_json::json!({ "urteil": "besteht", "nachrichten": [] }))
                }),
            )
            .route(
                "/api/v1/commands",
                axum::routing::post(move || {
                    counter.fetch_add(1, Ordering::SeqCst);
                    async {
                        (
                            axum::http::StatusCode::ACCEPTED,
                            axum::Json(serde_json::json!({
                                "process_id": Uuid::new_v4(),
                                "command": "gpke.lieferbeginn.bestaetigen",
                            })),
                        )
                    }
                }),
            ),
    )
    .await;
    let marktd =
        stand_in(axum::Router::new().fallback(|| async { axum::http::StatusCode::OK })).await;
    let mut cfg: toml::Value =
        toml::from_str(include_str!("../../../../deploy/demo/processd.toml")).expect("parses");
    cfg["database"]["url"] = toml::Value::String(url);
    if let Some(db) = cfg["database"].as_table_mut() {
        db.remove("migration_url");
    }
    cfg["makod"]["url"] = toml::Value::String(makod);
    cfg["marktd"]["url"] = toml::Value::String(marktd);
    let app = mako_service::build_for_test_on::<processd::Processd>(
        cfg.try_into().expect("a processd configuration"),
        pool.clone(),
    )
    .await
    .expect("the router builds");
    let base = stand_in(app).await;

    use processd::pg::approval::ApprovalQueueEntry;
    let entry = ApprovalQueueEntry::pending(
        Uuid::new_v4(),
        55_001,
        Some("51238696012".to_owned()),
        "held for a person".to_owned(),
        time::OffsetDateTime::now_utc() + time::Duration::hours(2),
        mako_service::oidc::demo::TENANT.to_owned(),
        "test-regel",
    )
    .with_commands(
        "gpke.lieferbeginn.bestaetigen",
        "gpke.lieferbeginn.ablehnen",
        Some("NB"),
    )
    .with_ebd("E_0623")
    .with_answer_payload(serde_json::json!({ "antwort_code": "A51", "antwort_tree": "E_0623" }));
    processd::pg::PgApprovalQueue::new(pool.clone())
        .enqueue(&entry)
        .await
        .expect("enqueue");

    let approve = |body: &'static str| {
        reqwest::Client::new()
            .post(format!("{base}/api/v1/queue/{}/approve", entry.id))
            .header("content-type", "application/json")
            .header("Idempotency-Key", "desk-decision-1")
            .body(body)
            .send()
    };
    for attempt in 0..2 {
        let resp = approve("{}").await.expect("answered");
        assert_eq!(
            resp.status().as_u16(),
            204,
            "attempt {attempt}: {}",
            resp.text().await.unwrap_or_default()
        );
    }
    assert_eq!(sent.load(Ordering::SeqCst), 1, "the decision went out once");

    let resp = approve(r#"{"bemerkung":"anders"}"#)
        .await
        .expect("answered");
    assert_eq!(resp.status().as_u16(), 422);
    let body: serde_json::Value = resp.json().await.expect("a problem body");
    assert_eq!(body["code"], "idempotency_key_reuse", "{body}");
    assert_eq!(sent.load(Ordering::SeqCst), 1, "nothing more was sent");
}

#[cfg(feature = "role-msb")]
#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn commercial_quotes_keep_the_request_receipt_and_prepare_only_the_addressed_offer() {
    use processd::{
        freigabe::Freigabe,
        pg::approval::{OperatorAnswer, PgApprovalQueue, decision_body},
    };
    let (pool, _container) = pg_pool().await;
    use mako_service::{mcp::conformance::Endpoint, oidc::demo};
    let queue = PgApprovalQueue::new(pool.clone());
    let mut cfg: processd::config::Config =
        toml::from_str(include_str!("../../../../deploy/demo/processd.toml")).unwrap();
    cfg.webhook.inbound_secret = Some("signed-offer".into());
    let app = mako_service::build_for_test_on::<processd::Processd>(cfg, pool)
        .await
        .unwrap();
    let service = stand_in(app.clone()).await;
    let endpoint = Endpoint::serve(app, "/mcp").await;
    let bearer = format!(
        "Bearer {}",
        demo::mint(&demo::Persona {
            id: "metering",
            name: "Metering",
            sub: "metering",
            roles: &["MSB"]
        })
    );
    let receiver = "9900357000035";
    let first = Uuid::new_v4();
    let second = Uuid::new_v4();
    let tenant = demo::TENANT;
    let receipt = "2026-11-02T08:30:00Z";
    let received_at =
        time::OffsetDateTime::parse(receipt, &time::format_description::well_known::Rfc3339)
            .unwrap();
    let notice = |process_id: Uuid, document: &str| {
        use mako_engine::{
            types::{MarktpartnerCode, MessageRef, Pruefidentifikator},
            workflow::Workflow,
        };
        use mako_wim::preisanfrage::{
            PreisanfrageCommand, PreisanfrageState, PriceRequestReference, WimPreisanfrageWorkflow,
        };
        let output = WimPreisanfrageWorkflow::handle(
            &PreisanfrageState::New,
            PreisanfrageCommand::ReceiveReqote {
                requester_role: Some(mako_engine::marktrolle::Marktrolle::Lf),
                original: PriceRequestReference {
                    document: MessageRef::new(document),
                    location: "51238696012".into(),
                },
                digest: document.into(),
                received_at,
                pid: Pruefidentifikator::const_new(35002),
                sender: MarktpartnerCode::new("9900000000003"),
                receiver: MarktpartnerCode::new(receiver),
                message_ref: MessageRef::new("REQ"),
                validation_passed: true,
                validation_errors: vec![],
            },
        )
        .unwrap();
        let [message] = output.outbox.as_slice() else {
            panic!("one initiation per request")
        };
        assert_eq!(&*message.message_type, "ProcessInitiated");
        let mut event = mako_service::CloudEvent::new(
            mako_service::source("marktd", tenant),
            mako_events::mako::PROCESS_INITIATED,
            process_id.to_string(),
            message.payload.clone(),
        )
        .with_time(message.occurred_at.unwrap());
        event.extensions.insert(
            "makoworkflow".into(),
            mako_wim::PREISANFRAGE_WORKFLOW_NAME.into(),
        );
        event
            .extensions
            .insert("makopid".into(), message.payload["pid"].clone());
        serde_json::to_value(event).unwrap()
    };
    let mut event = notice(first, "RFQ-A");
    use reqwest::StatusCode;
    let handle =
        async |message: &serde_json::Value| deliver(&service, message, b"signed-offer").await;
    assert!(
        !deliver(&service, &event, b"different-secret")
            .await
            .is_success()
    );
    let mut foreign = event.clone();
    foreign["source"] = mako_service::source("marktd", "another-operator").into();
    assert_eq!(handle(&foreign).await, StatusCode::FORBIDDEN);
    assert_eq!(handle(&event).await, StatusCode::OK);
    assert_eq!(handle(&event).await, StatusCode::OK);
    event = notice(second, "RFQ-B");
    assert_eq!(handle(&event).await, StatusCode::OK);
    event["makopid"] = serde_json::json!(35004);
    assert_eq!(handle(&event).await, StatusCode::UNPROCESSABLE_ENTITY);
    event["makopid"] = serde_json::json!(35002);
    event["time"] = serde_json::json!("missing");
    assert_eq!(handle(&event).await, StatusCode::BAD_REQUEST);
    event["time"] = receipt.into();
    event["data"]["own_mp_id"] = serde_json::json!("9900000000003");
    assert_eq!(handle(&event).await, StatusCode::NO_CONTENT);
    let rows = queue.list(tenant, None, Some("MSB"), 10).await.unwrap();
    assert_eq!(rows.len(), 2);
    let window = mako_fristen::antwort::operator_window(35002, received_at);
    for row in rows {
        assert_eq!(
            row.expires_at.unix_timestamp_nanos() / 1_000,
            window.expires_at.unix_timestamp_nanos() / 1_000
        );
        let doc = if row.process_id == first {
            "RFQ-A"
        } else {
            "RFQ-B"
        };
        assert!(row.reason.contains(doc));
        let reject = row.reject_command.as_deref().expect("35002 can be refused");
        let refusal = format!("UNH+1+IFTSTA:D:18A:UN:2.1'RFF+AAV:{doc}'UNT+3+1'");
        let answer = OperatorAnswer {
            nachricht: Some(refusal.clone()),
            ..Default::default()
        };
        let rejected = decision_body(&row, reject, row.reject_payload.as_ref(), &answer).unwrap();
        let reply = endpoint.post(&[("MCP-Protocol-Version", "2025-11-25"), ("Authorization", &bearer)],
            &serde_json::json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{
                "name":"rehearse_decision", "arguments":{"id":row.id,"freigeben":false,"nachricht":refusal}
            }})).await;
        let preview = &reply.message["result"]["structuredContent"];
        assert_eq!(preview["urteil"], "besteht", "{}", reply.body);
        assert_eq!(preview["payload"], rejected);
        assert_eq!(rejected["nachricht"], refusal);
        assert!(rejected.get("requester_role").is_none());
        assert_eq!(rejected["process_id"], row.process_id.to_string());
        let view = Freigabe::from_entry(&row);
        assert!(view.fakten_freigeben.iter().any(|f| f.feld == "nachricht"));
        let command = row.approve_command.as_deref().unwrap();
        assert!(
            decision_body(
                &row,
                command,
                row.answer_payload.as_ref(),
                &OperatorAnswer::default()
            )
            .is_err()
        );
        let message = format!("UNH+1+QUOTES:D:10A:UN:1.3c'RFF+AAV:{doc}'UNT+3+1'");
        let answer = OperatorAnswer {
            nachricht: Some(message.clone()),
            ..Default::default()
        };
        let body = decision_body(&row, command, row.answer_payload.as_ref(), &answer).unwrap();
        assert_eq!(
            body,
            serde_json::json!({"process_id":row.process_id,"location_id":"51238696012","nachricht":message})
        );
    }
}
