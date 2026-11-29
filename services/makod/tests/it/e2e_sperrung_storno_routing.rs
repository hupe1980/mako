//! A Sperrung ORDRSP names the order by RFF+ON or its cancellation by RFF+ACW.
//! A published reply with no matching process reaches the orphan handler.

use std::sync::Arc;

use mako_engine::{ids::TenantId, store_slatedb::SlateDbStore};
use makod::ingest_dispatcher::{EdifactIngestDispatcher, IngestOutcome};

const OWN_MP: &str = "9900357000004";

fn ordrsp(pid: u32) -> String {
    super::support::profile_wire(
        edi_energy::MessageType::Ordrsp,
        pid,
        "4012345000023",
        OWN_MP,
    )
}

async fn make_dispatcher() -> EdifactIngestDispatcher {
    let store = SlateDbStore::open_in_memory()
        .await
        .expect("in-memory store");
    let tenant = TenantId::from_tenant(OWN_MP);
    EdifactIngestDispatcher::new(
        Arc::new(store.clone()),
        store.as_snapshot_store(),
        100,
        tenant,
    )
}

/// Dispatch `pid` (as an ORDRSP) to `workflow` and assert it reaches the resume
/// path — i.e. it is NOT dropped with `pid_not_in_dispatch_table` /
/// `pid_not_in_resume_table`. With no registered process the expected outcome is
/// `Skipped { process_not_found }`.
async fn assert_reaches_resume(workflow: &str, pid: u32) {
    let dispatcher = make_dispatcher().await;
    let msg = edi_energy::parse(ordrsp(pid).as_bytes())
        .unwrap_or_else(|e| panic!("parse ORDRSP {pid} failed: {e:?}"));
    let outcome = dispatcher
        .dispatch(&msg, workflow, pid, time::OffsetDateTime::now_utc())
        .await
        .unwrap_or_else(|e| panic!("dispatch {pid} failed: {e:?}"));
    match outcome {
        IngestOutcome::Skipped { reason, .. } => assert_eq!(
            reason, "process_not_found",
            "{workflow} PID {pid} must reach the resume path (no open process), \
             not be dropped at routing"
        ),
        // Dispatched/Spawned would also mean "reached the arm"; only the
        // pid_not_in_* skips are the bug.
        other => panic!("unexpected outcome for {workflow} {pid}: {other:?}"),
    }
}

#[tokio::test]
async fn gpke_sperrung_lf_dispatches_storno_ordrsp_19128_19129() {
    assert_reaches_resume("gpke-sperrung-lf", 19128).await;
    assert_reaches_resume("gpke-sperrung-lf", 19129).await;
}

#[tokio::test]
async fn geli_gas_sperrung_lf_dispatches_storno_ordrsp_19128_19129() {
    assert_reaches_resume("geli-gas-sperrung-lf", 19128).await;
    assert_reaches_resume("geli-gas-sperrung-lf", 19129).await;
}

#[tokio::test]
async fn geli_gas_sperrung_nb_dispatches_msb_ordrsp_19118_19119() {
    assert_reaches_resume("geli-gas-sperrung-nb", 19118).await;
    assert_reaches_resume("geli-gas-sperrung-nb", 19119).await;
}
