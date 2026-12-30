//! Distinct addressed orders at one MaLo have independent lifecycles.

use mako_engine::process::RunOptions;
use std::sync::Arc;

use mako_engine::{
    ids::{ProcessId, TenantId},
    process::Process,
    registry::ProcessRegistry as _,
    store_slatedb::SlateDbStore,
    types::MessageRef,
};
use mako_gpke::{GpkeSperrungWorkflow, SperrungNbCommand};
use makod::ingest_dispatcher::{EdifactIngestDispatcher, IngestOutcome};

const NB_MP_ID: &str = "9900357000004";
const LF_MP_ID: &str = "4012345000023";
const MALO: &str = "51238696012";

/// ORDERS 17115 Sperrauftrag (LF → NB) carrying the MaLo in LOC.
///
/// `control_ref` varies the interchange/message reference so the second
/// Sperrauftrag is a distinct document, as it would be on the wire.
fn orders_17115(control_ref: &str) -> String {
    super::support::profile_wire(edi_energy::MessageType::Orders, 17115, LF_MP_ID, NB_MP_ID)
        .replace("DOK17115", control_ref)
        .replace("41373559241", MALO)
}

async fn ingest(dispatcher: &EdifactIngestDispatcher, control_ref: &str) -> IngestOutcome {
    let wire = orders_17115(control_ref);
    let msg = edi_energy::parse(wire.as_bytes()).expect("ORDERS 17115 fixture parses");
    dispatcher
        .dispatch(
            &msg,
            "gpke-sperrung",
            17115,
            time::OffsetDateTime::now_utc(),
        )
        .await
        .expect("ingest must not fail")
}

/// Processes indexed under the MaLo for `gpke-sperrung`, in index order.
async fn indexed(store: &Arc<SlateDbStore>, tenant: TenantId) -> Vec<ProcessId> {
    store
        .as_process_registry()
        .lookup_correlated(tenant, MALO)
        .await
        .expect("correlation lookup")
        .into_iter()
        .filter(|id| id.workflow_id.name.as_ref() == "gpke-sperrung")
        .map(|id| id.process_id)
        .collect()
}

/// Replayed state of the single process indexed under the MaLo.
async fn state_of(
    store: &Arc<SlateDbStore>,
    tenant: TenantId,
    process_id: ProcessId,
) -> mako_gpke::SperrungNbState {
    let identity = store
        .as_process_registry()
        .lookup_correlated(tenant, MALO)
        .await
        .expect("correlation lookup")
        .into_iter()
        .find(|id| id.process_id == process_id)
        .expect("process is in the correlation index");
    Process::<GpkeSperrungWorkflow, Arc<SlateDbStore>>::from_identity(Arc::clone(store), identity)
        .state()
        .await
        .expect("state replay")
}

#[tokio::test]
async fn a_settled_process_does_not_block_the_malo_on_the_ingest_path() {
    let store = Arc::new(
        SlateDbStore::open_in_memory()
            .await
            .expect("in-memory store"),
    );
    let tenant = TenantId::from_tenant(NB_MP_ID);
    let dispatcher =
        EdifactIngestDispatcher::new(Arc::clone(&store), store.as_snapshot_store(), 100, tenant);

    // ── First Sperrauftrag ────────────────────────────────────────────────────
    let IngestOutcome::Spawned {
        process_id: first, ..
    } = ingest(&dispatcher, "SPERR-001").await
    else {
        panic!("the first Sperrauftrag must spawn a process");
    };

    // Drive it to a terminal state: the NB confirms the order and reports the
    // act as done.
    let identity = store
        .as_process_registry()
        .lookup_correlated(tenant, MALO)
        .await
        .expect("correlation lookup")
        .into_iter()
        .find(|id| id.process_id == first)
        .expect("the first Sperrauftrag is in the correlation index");
    let process = Process::<GpkeSperrungWorkflow, Arc<SlateDbStore>>::from_identity(
        Arc::clone(&store),
        identity,
    );
    for command in [
        SperrungNbCommand::SendAntwort {
            code: "A08".into(),
            freitext: None,
            kosten: None,
            message_ref: MessageRef::new("NB-ORDRSP"),
        },
        SperrungNbCommand::ReportAusfuehrung {
            outcome: mako_gpke::sperrung::Ausfuehrung::Executed {
                completed_at: time::macros::datetime!(2026-10-02 12:00 UTC),
                code: "A07".into(),
                note: None,
            },
            message_ref: MessageRef::new("NB-IFTSTA"),
            msb: None,
        },
    ] {
        process
            .run(command, RunOptions::system())
            .await
            .expect("a legal transition");
    }
    assert!(
        state_of(&store, tenant, first).await.is_terminal(),
        "the first process must be settled before the second Sperrauftrag arrives"
    );

    // ── Second Sperrauftrag for the same MaLo ─────────────────────────────────
    // It has to spawn a fresh process. Routed onto the settled one it would hit
    // `ReceiveSperrung`, which the aggregate rejects outside `New` — and the
    // MaLo could never be locked or unlocked again for the lifetime of the
    // store.
    let outcome = ingest(&dispatcher, "SPERR-002").await;
    let IngestOutcome::Spawned {
        process_id: second, ..
    } = outcome
    else {
        panic!("the second Sperrauftrag must spawn a fresh process, got {outcome:?}");
    };
    assert_ne!(
        first, second,
        "the second Sperrauftrag must not reuse the settled process"
    );

    let ids = indexed(&store, tenant).await;
    assert_eq!(ids.len(), 2);
    assert!(ids.contains(&first) && ids.contains(&second));
}

#[tokio::test]
async fn the_same_original_is_acknowledged_on_its_own_stream() {
    let store = Arc::new(SlateDbStore::open_in_memory().await.unwrap());
    let tenant = TenantId::from_tenant(NB_MP_ID);
    let dispatcher =
        EdifactIngestDispatcher::new(Arc::clone(&store), store.as_snapshot_store(), 100, tenant);
    let IngestOutcome::Spawned { process_id, .. } = ingest(&dispatcher, "SPERR-001").await else {
        panic!("original order")
    };
    assert!(
        matches!(ingest(&dispatcher,"SPERR-001").await, IngestOutcome::Dispatched {process_id: id,..} if id == process_id)
    );
    let wire = orders_17115("SPERR-001").replace("DTM+137:2026", "DTM+137:2025");
    let changed = edi_energy::parse(wire.as_bytes()).unwrap();
    assert!(
        dispatcher
            .dispatch(
                &changed,
                "gpke-sperrung",
                17115,
                time::OffsetDateTime::now_utc()
            )
            .await
            .is_err()
    );
    assert_eq!(indexed(&store, tenant).await, vec![process_id]);
}
