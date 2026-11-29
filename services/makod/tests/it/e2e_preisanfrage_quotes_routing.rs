//! Ingest coverage for the WiM Preisanfrage QUOTES Angebot reply PIDs.
//!
//! REQOTE 35001/35002/35004/35005 (Preisanfrage) opens the `wim-preisanfrage` process, and
//! the MSB's answering QUOTES 15001/15002/15004/15005 (Angebot) must resume it: a PID with
//! no ingest arm falls through to `Skipped { pid_not_in_dispatch_table }` and the Angebot is
//! dropped.
//!
//! QUOTES carries the MaLo in LOC (like REQOTE), so the Angebot resumes the
//! process by MaLo. With no process registered the outcome is
//! `Skipped { process_not_found }` — proving the PID reaches the resume path
//! rather than being dropped at routing.

use std::sync::Arc;

use mako_engine::{ids::TenantId, store_slatedb::SlateDbStore};
use makod::ingest_dispatcher::{EdifactIngestDispatcher, IngestOutcome};

const OWN_MP: &str = "9900357000004";

/// A minimal QUOTES Angebot for `pid` carrying the MaLo in a LOC segment.
fn quotes(pid: u32) -> String {
    super::support::profile_wire(
        edi_energy::MessageType::Quotes,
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

#[tokio::test]
async fn wim_preisanfrage_dispatches_quotes_angebot() {
    // 15003 is shared with the ESA Wertebestellung path; the other four are
    // Preisanfrage-only. All must reach the resume path when routed to
    // `wim-preisanfrage`.
    for pid in [15001u32, 15002, 15004, 15005] {
        let dispatcher = make_dispatcher().await;
        let msg = edi_energy::parse(quotes(pid).as_bytes())
            .unwrap_or_else(|e| panic!("parse QUOTES {pid} failed: {e:?}"));
        let outcome = dispatcher
            .dispatch(
                &msg,
                "wim-preisanfrage",
                pid,
                time::OffsetDateTime::now_utc(),
            )
            .await
            .unwrap_or_else(|e| panic!("dispatch {pid} failed: {e:?}"));
        match outcome {
            IngestOutcome::Skipped { reason, .. } => assert_eq!(
                reason, "process_not_found",
                "QUOTES {pid} must reach the resume path, not be dropped at routing"
            ),
            other => panic!("unexpected outcome for QUOTES {pid}: {other:?}"),
        }
    }
}
