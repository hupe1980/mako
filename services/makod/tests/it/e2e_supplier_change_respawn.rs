//! Each supplier transaction has its own process and remains discoverable by MaLo.

use std::sync::Arc;

use mako_engine::ids::{ProcessId, TenantId};
use mako_engine::process::{Process, RunOptions};
use mako_engine::registry::ProcessRegistry as _;
use mako_engine::store_slatedb::SlateDbStore;
use mako_gpke::{
    GpkeLfAbmeldungWorkflow, GpkeSupplierChangeWorkflow, LfAbmeldungCommand, LfAbmeldungState,
    SupplierChangeCommand, SupplierChangeState,
};
use makod::ingest_dispatcher::{EdifactIngestDispatcher, IngestOutcome};

const NB_MP: &str = "9900357000004";
const LF_MP: &str = "9900000000003";
const MALO: &str = "51238696012";

/// The newest profile's skeleton of `pid` from `sender` to `receiver`, naming
/// [`MALO`].
fn message(pid: u32, sender: &str, receiver: &str) -> edi_energy::AnyMessage {
    message_with_reference(pid, sender, receiver, "ORIGINAL")
}

fn message_with_reference(
    pid: u32,
    sender: &str,
    receiver: &str,
    reference: &str,
) -> edi_energy::AnyMessage {
    use edi_energy::profile::SkeletonParties;
    let code = edi_energy::Pruefidentifikator::new(pid).expect("five digits");
    let profile = edi_energy::ReleaseRegistry::global()
        .all_profiles()
        .iter()
        .filter(|p| p.has_anwendungsfall(code))
        .max_by_key(|p| p.valid_from())
        .unwrap_or_else(|| panic!("no profile carries {pid}"));
    let af = profile.anwendungsfall(pid).expect("the column");
    let bytes = profile
        .skeleton_interchange(
            af,
            &SkeletonParties {
                sender: sender.to_owned(),
                receiver: receiver.to_owned(),
            },
        )
        .expect("skeleton");
    let wire = String::from_utf8_lossy(&bytes).into_owned();
    let prefix = "LOC+Z16+";
    let at = wire
        .find(prefix)
        .expect("the message names a Marktlokation")
        + prefix.len();
    let end = at
        + wire[at..]
            .find(['\'', ':', '+'])
            .expect("LOC is terminated");
    let wire = format!("{}{MALO}{}", &wire[..at], &wire[end..]);
    let prefix = "IDE+24+";
    let at = wire.find(prefix).expect("UTILMD transaction") + prefix.len();
    let end = at
        + wire[at..]
            .find(['\'', ':', '+'])
            .expect("end of transaction reference");
    let wire = format!("{}{reference}{}", &wire[..at], &wire[end..])
        .replace(&format!("DOK{pid}"), &format!("DOC{reference}"));
    edi_energy::parse(wire.as_bytes()).unwrap_or_else(|e| panic!("{pid} parses: {e}"))
}

async fn dispatcher(own: &str) -> (Arc<SlateDbStore>, EdifactIngestDispatcher, TenantId) {
    let store = Arc::new(
        SlateDbStore::open_in_memory()
            .await
            .expect("in-memory store"),
    );
    let tenant = TenantId::from_tenant(own);
    let dispatcher =
        EdifactIngestDispatcher::new(Arc::clone(&store), store.as_snapshot_store(), 100, tenant);
    (store, dispatcher, tenant)
}

async fn ingest(
    dispatcher: &EdifactIngestDispatcher,
    workflow: &str,
    pid: u32,
    sender: &str,
    receiver: &str,
) -> IngestOutcome {
    dispatcher
        .dispatch(
            &message(pid, sender, receiver),
            workflow,
            pid,
            time::OffsetDateTime::now_utc(),
        )
        .await
        .expect("ingest must not fail")
}

fn spawned(outcome: IngestOutcome) -> ProcessId {
    match outcome {
        IngestOutcome::Spawned { process_id, .. } => process_id,
        other => panic!("expected a new process, got {other:?}"),
    }
}

async fn process<W: mako_engine::workflow::Workflow>(
    store: &Arc<SlateDbStore>,
    tenant: TenantId,
    id: ProcessId,
) -> Process<W, Arc<SlateDbStore>> {
    let identity = store
        .as_process_registry()
        .lookup_correlated(tenant, MALO)
        .await
        .expect("lookup")
        .into_iter()
        .find(|i| i.process_id == id)
        .expect("the live process is indexed under the MaLo");
    Process::from_identity(Arc::clone(store), identity)
}

/// The NB's answer to the Anmeldung, an Ablehnung out of `E_0622`.
fn ablehnung() -> SupplierChangeCommand {
    SupplierChangeCommand::SendAntwort {
        antwort: mako_gpke::LfAntwort::ablehnung("A07", "E_0622"),
        obligations: vec![],
        displacements: None,
        lfa_lieferende: None,
    }
}

#[tokio::test]
async fn a_second_anmeldung_after_an_answered_one_spawns_and_is_answered() {
    let (store, dispatcher, tenant) = dispatcher(NB_MP).await;
    let wf = "gpke-supplier-change";

    let first = spawned(ingest(&dispatcher, wf, 55_001, LF_MP, NB_MP).await);
    process::<GpkeSupplierChangeWorkflow>(&store, tenant, first)
        .await
        .run(ablehnung(), RunOptions::system())
        .await
        .expect("the NB answers the first Anmeldung");

    let second = spawned(
        dispatcher
            .dispatch(
                &message_with_reference(55_001, LF_MP, NB_MP, "SECOND"),
                wf,
                55_001,
                time::OffsetDateTime::now_utc(),
            )
            .await
            .unwrap(),
    );
    assert_ne!(first, second);
    let p = process::<GpkeSupplierChangeWorkflow>(&store, tenant, second).await;
    p.run(ablehnung(), RunOptions::system())
        .await
        .expect("the second Anmeldung is answered");
    assert!(matches!(
        p.state().await.expect("state"),
        SupplierChangeState::Rejected { .. }
    ));
}

/// An exact duplicate shares a transaction reference; a second application by the same LF has its own.
#[tokio::test]
async fn competing_supplier_applications_have_distinct_market_references() {
    let (store, dispatcher, tenant) = dispatcher(NB_MP).await;
    let wf = "gpke-supplier-change";
    let first = spawned(ingest(&dispatcher, wf, 55_001, LF_MP, NB_MP).await);
    let again = dispatcher
        .dispatch(
            &message(55_001, LF_MP, NB_MP),
            wf,
            55_001,
            time::OffsetDateTime::now_utc(),
        )
        .await;
    assert!(
        !matches!(again, Ok(IngestOutcome::Spawned { .. })),
        "the same LF transaction must not open another process: {again:?}"
    );
    let live: Vec<ProcessId> = store
        .as_process_registry()
        .lookup_correlated(tenant, MALO)
        .await
        .expect("lookup")
        .into_iter()
        .filter(|i| i.workflow_id.name.as_ref() == wf)
        .map(|i| i.process_id)
        .collect();
    assert_eq!(live, vec![first]);
    let second = spawned(
        dispatcher
            .dispatch(
                &message_with_reference(55_001, LF_MP, NB_MP, "COMPETING"),
                wf,
                55_001,
                time::OffsetDateTime::now_utc(),
            )
            .await
            .unwrap(),
    );
    assert_ne!(first, second);
    assert_eq!(
        store
            .as_process_registry()
            .lookup_correlated(tenant, MALO)
            .await
            .unwrap()
            .len(),
        2
    );
}

/// The Lieferende 55004 that follows an answered Anmeldung on the same MaLo
/// runs in its own process rather than in the Anmeldung's.
#[tokio::test]
async fn a_later_abmeldung_is_told_apart_from_the_answered_anmeldung() {
    let (store, dispatcher, tenant) = dispatcher(NB_MP).await;
    let wf = "gpke-supplier-change";
    let anmeldung = spawned(ingest(&dispatcher, wf, 55_001, LF_MP, NB_MP).await);
    process::<GpkeSupplierChangeWorkflow>(&store, tenant, anmeldung)
        .await
        .run(ablehnung(), RunOptions::system())
        .await
        .expect("answered");
    let abmeldung = spawned(ingest(&dispatcher, wf, 55_004, LF_MP, NB_MP).await);
    assert_ne!(anmeldung, abmeldung);
}

/// The LF's side of the NB-initiated Lieferende: a second Ankündigung 55007 on
/// a MaLo whose first was answered opens its own process and is answered.
#[tokio::test]
async fn a_second_ankuendigung_after_an_answered_one_spawns_and_is_answered() {
    let (store, dispatcher, tenant) = dispatcher(LF_MP).await;
    let wf = "gpke-lf-abmeldung";
    let antwort = || LfAbmeldungCommand::SendAntwort {
        antwort: mako_gpke::LfAntwort::zustimmung("A10", "E_0609"),
    };

    let first = spawned(ingest(&dispatcher, wf, 55_007, NB_MP, LF_MP).await);
    process::<GpkeLfAbmeldungWorkflow>(&store, tenant, first)
        .await
        .run(antwort(), RunOptions::system())
        .await
        .expect("the LF answers the first Ankündigung");

    assert!(matches!(
        ingest(&dispatcher, wf, 55_007, NB_MP, LF_MP).await,
        IngestOutcome::Skipped {
            reason: "receipt_already_dispatched",
            ..
        }
    ));
    let second = spawned(
        dispatcher
            .dispatch(
                &message_with_reference(55_007, NB_MP, LF_MP, "SECOND"),
                wf,
                55_007,
                time::OffsetDateTime::now_utc(),
            )
            .await
            .unwrap(),
    );
    assert_ne!(first, second);
    let p = process::<GpkeLfAbmeldungWorkflow>(&store, tenant, second).await;
    p.run(antwort(), RunOptions::system())
        .await
        .expect("the second Ankündigung is answered");
    assert!(matches!(
        p.state().await.expect("state"),
        LfAbmeldungState::AntwortGesendet { .. }
    ));
}
