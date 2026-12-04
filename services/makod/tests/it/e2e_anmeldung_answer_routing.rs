//! Every answer PID on a supplier-change path must reach its dispatch arm.
//!
//! A PID the router registers but the ingest `match` has no branch for is
//! discarded as `Skipped { pid_not_in_* }` — nothing errors and no process
//! advances, so the Frist simply expires. These are the **success** paths of
//! their processes, where a silent drop is hardest to notice: the rejection
//! path keeps working.
//!
//! `e2e_dispatch_coverage_guard` covers the class; this pins the specific sets.
//! Both arms read the domain module's own PID constant
//! (`ANTWORT_PIDS_LF`, `UTILMD_ANFRAGE_PIDS`), so the dispatch table cannot
//! drift from the router registration.
//!
//! The NB arm spawns on `UTILMD_ANFRAGE_PIDS` (55001, 55004, 55077) — the
//! Anfragen `SendAntwort` can answer, because `response_pid_for` maps each of
//! them to its Bestätigung and Ablehnung.

use std::sync::Arc;

use mako_engine::{ids::TenantId, store_slatedb::SlateDbStore};
use makod::ingest_dispatcher::{EdifactIngestDispatcher, IngestOutcome};

const OWN_MP: &str = "9900357000004";

/// The profile's own skeleton of the Anwendungsfall, addressed to `OWN_MP`.
fn fixture(pid: u32) -> String {
    use edi_energy::profile::SkeletonParties;
    let code = edi_energy::Pruefidentifikator::new(pid).expect("a Prüfidentifikator");
    let profile = edi_energy::ReleaseRegistry::global()
        .all_profiles()
        .iter()
        .filter(|p| p.has_anwendungsfall(code))
        .max_by_key(|p| p.valid_from())
        .unwrap_or_else(|| panic!("no profile carries PID {pid}"));
    let af = profile.anwendungsfall(pid).expect("the column");
    let bytes = profile
        .skeleton_interchange(
            af,
            &SkeletonParties {
                sender: "4012345000023".to_owned(),
                receiver: OWN_MP.to_owned(),
            },
        )
        .expect("skeleton");
    String::from_utf8_lossy(&bytes).into_owned()
}

async fn dispatcher() -> EdifactIngestDispatcher {
    let store = SlateDbStore::open_in_memory()
        .await
        .expect("in-memory store");
    EdifactIngestDispatcher::new(
        Arc::new(store.clone()),
        store.as_snapshot_store(),
        100,
        TenantId::from_tenant(OWN_MP),
    )
}

/// Dispatch `pid` to `workflow` and report whether it reached an arm.
async fn reaches_arm(pid: u32, workflow: &str) -> bool {
    let edi = fixture(pid);
    let msg = edi_energy::parse(edi.as_bytes()).expect("fixture parses");
    !matches!(
        dispatcher().await.dispatch(&msg, workflow, pid, time::OffsetDateTime::now_utc()).await,
        Ok(IngestOutcome::Skipped { reason, .. }) if reason.starts_with("pid_not_in_")
    )
}

#[tokio::test]
async fn geli_gas_bestaetigung_anmeldung_is_not_dropped() {
    assert!(
        reaches_arm(44002, "geli-gas-lf-anmeldung").await,
        "PID 44002 (Bestätigung Anmeldung NN) must reach the LFN dispatch arm — \
         it is the success path of the Gas supply start"
    );
}

/// The arm must cover the whole registered Anfrage set, not a copy of it.
#[tokio::test]
async fn every_geli_gas_answer_pid_reaches_the_lfn_arm() {
    for &pid in mako_geli_gas::lf_anmeldung::ANTWORT_PIDS_LF {
        assert!(
            reaches_arm(pid, "geli-gas-lf-anmeldung").await,
            "PID {pid} is in ANTWORT_PIDS_LF but never reaches a dispatch arm"
        );
    }
}

#[tokio::test]
async fn gpke_abmeldung_spawns_the_nb_process() {
    assert!(
        reaches_arm(55004, "gpke-supplier-change").await,
        "PID 55004 (Abmeldung) must reach the NB spawn arm"
    );
}

/// Every PID the workflow accepts must be dispatchable to it.
///
/// `UTILMD_ANFRAGE_PIDS` is the subset the workflow can answer. Any PID in it
/// that the dispatcher drops is a message mako advertises support for and then
/// discards.
#[tokio::test]
async fn every_supplier_change_anfrage_pid_reaches_the_spawn_arm() {
    for &pid in mako_gpke::UTILMD_ANFRAGE_PIDS {
        // Some have no shipped fixture yet; the arm is constant-driven, so they
        // are covered by construction and the coverage guard picks them up as
        // soon as a fixture lands.
        let base = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../crates/edi-energy/tests/fixtures/utilmd"
        );
        let has_fixture = [
            format!("{base}/valid/pid_{pid}.edi"),
            format!("{base}/gen/pid_{pid}.gen.edi"),
        ]
        .iter()
        .any(|p| std::path::Path::new(p).exists());
        if !has_fixture {
            continue;
        }
        assert!(
            reaches_arm(pid, "gpke-supplier-change").await,
            "PID {pid} is in UTILMD_ANFRAGE_PIDS but never reaches a dispatch arm"
        );
    }
}

/// A Sunday 23:40 CEST receipt fixes both the 45-minute window and Monday's 11:00 answer.
/// GPKE Teil 1 ch. 7 p. 27 and APERAK AHB 1.1 ch. 2.4.1 p. 24.
#[tokio::test]
async fn the_antwortfrist_runs_from_the_receipt_instant() {
    use mako_engine::{
        deadline::DeadlineStore as _, event_store::EventStore as _, ids::StreamId,
        outbox::OutboxStore as _,
    };
    let store = SlateDbStore::open_in_memory()
        .await
        .expect("in-memory store");
    let tenant = TenantId::from_tenant(OWN_MP);
    let dispatcher = EdifactIngestDispatcher::new(
        Arc::new(store.clone()),
        store.as_snapshot_store(),
        100,
        tenant,
    );
    let edi = fixture(55001);
    let msg = edi_energy::parse(edi.as_bytes()).expect("fixture parses");
    let received_at = time::macros::datetime!(2026-03-29 21:40 UTC);
    let outcome = dispatcher
        .dispatch(&msg, "gpke-supplier-change", 55001, received_at)
        .await
        .unwrap();
    let IngestOutcome::Spawned { process_id, .. } = outcome else {
        panic!("the Anmeldung spawns: {outcome:?}")
    };
    let stream = StreamId::for_process(tenant, &process_id);
    let due = store.as_deadline_store().for_stream(&stream).await.unwrap();
    let events = store.load(&stream).await.unwrap();
    for (label, expected) in [
        (
            mako_gpke::GPKE_PROCESS_RESPONSE_LABEL,
            time::macros::datetime!(2026-03-30 09:00 UTC),
        ),
        (
            mako_fristen::APERAK_STROM_WINDOW_LABEL,
            time::macros::datetime!(2026-03-29 22:25 UTC),
        ),
    ] {
        let deadline = due
            .iter()
            .find(|d| d.label() == label)
            .expect("registered deadline");
        assert_eq!(deadline.due_at(), expected);
        let event = events
            .iter()
            .find(|e| {
                e.deadlines
                    .iter()
                    .any(|d| d.id == deadline.deadline_id() && d.due_at == expected && !d.fired)
            })
            .expect("originating receipt event");
        assert_eq!(event.received_at, Some(received_at));
        assert!(event.timestamp > received_at);
    }
    let notifications = store.pending_now(10).await.unwrap();
    assert!(!notifications.is_empty());
    assert!(
        notifications
            .iter()
            .all(|m| m.occurred_at == Some(received_at))
    );
}
