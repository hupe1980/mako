//! The three Modell-2 legs must actually run, not merely reach an arm.
//!
//! `e2e_dispatch_coverage_guard` proves each of the six Prüfidentifikatoren
//! resolves to a dispatch arm. That is a weaker statement than it sounds: an
//! adapter that errors and a process that spawns both count as „reached". This
//! file asserts the outcome — which PID **spawns** a process, which one only
//! **resumes** one, that a repeat is never dropped, and that the three legs
//! hold three processes on one Marktlokation.
//!
//! # Why the answer PIDs must not spawn
//!
//! Each leg registers both its PIDs to one workflow so the router can resolve
//! the answer. An answer arrives on a process *this side started*; spawning on
//! it would open a second process with nothing to answer while the real one's
//! Antwortfrist expires as a false timeout — and the counterparty would see
//! silence where mako's own event log records an answered process.
//!
//! Sources: AWH „Zum Modell 2" V1.3 Kap. 2.1.2 / 2.2.2; UTILMD AHB Strom 2.2
//! Kap. 11.

use std::sync::Arc;

use mako_engine::{ids::TenantId, store_slatedb::SlateDbStore};
use makod::ingest_dispatcher::{EdifactIngestDispatcher, IngestOutcome};

const OWN_MP: &str = "9900357000004";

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

/// A conformant `pid` message addressed to this tenant: the profile's own
/// skeleton of the Anwendungsfall, so the fixture is the Prüfschablone.
fn fixture(pid: u32) -> Vec<u8> {
    use edi_energy::profile::SkeletonParties;
    let code = edi_energy::Pruefidentifikator::new(pid).expect("five digits");
    let profile = edi_energy::ReleaseRegistry::global()
        .profiles_for(edi_energy::MessageType::Utilmd)
        .filter(|p| p.has_anwendungsfall(code))
        .max_by_key(|p| p.valid_from())
        .unwrap_or_else(|| panic!("no UTILMD profile carries {pid}"));
    let af = profile.anwendungsfall(pid).expect("carried");
    let wire = profile
        .skeleton_interchange(
            af,
            &SkeletonParties {
                sender: "4012345000023".to_owned(),
                receiver: OWN_MP.to_owned(),
            },
        )
        .unwrap_or_else(|e| panic!("skeleton for {pid}: {e}"));
    if !matches!(pid, 55239 | 55241 | 55243) {
        return wire;
    }
    // A skeleton's X is a placeholder for the decision. An A99 includes the explanatory FTX.
    let wire = String::from_utf8(wire).unwrap();
    let mut segments: Vec<String> = wire
        .trim_end_matches('\'')
        .split('\'')
        .map(str::to_owned)
        .collect();
    let at = segments
        .iter()
        .position(|seg| seg.starts_with("STS+E01"))
        .expect("status");
    segments[at] = segments[at].replace("X:E_", "A99:E_");
    segments.insert(at + 1, "FTX+ACB+++Invalid request".into());
    let start = segments.iter().position(|s| s.starts_with("UNH+")).unwrap();
    let end = segments.iter().position(|s| s.starts_with("UNT+")).unwrap();
    let last = segments[end].rsplit('+').next().unwrap();
    segments[end] = format!("UNT+{}+{last}", end - start + 1);
    format!("{}'", segments.join("'")).into_bytes()
}

async fn dispatch_on(d: &EdifactIngestDispatcher, pid: u32, workflow: &str) -> IngestOutcome {
    let msg = edi_energy::parse(&fixture(pid))
        .unwrap_or_else(|e| panic!("fixture {pid} does not parse: {e}"));
    d.dispatch(&msg, workflow, pid, time::OffsetDateTime::now_utc())
        .await
        .unwrap_or_else(|e| panic!("dispatch of {pid} errored: {e}"))
}

/// Every leg's request PID opens a process.
#[tokio::test]
async fn each_request_pid_spawns_its_leg() {
    for (pid, workflow) in [
        (55_238, mako_emob::EmobAnmeldungWorkflow::WORKFLOW_NAME),
        (55_240, mako_emob::EmobZuordnungsendeWorkflow::WORKFLOW_NAME),
        (55_242, mako_emob::EmobAbmeldungWorkflow::WORKFLOW_NAME),
    ] {
        let d = dispatcher().await;
        let outcome = dispatch_on(&d, pid, workflow).await;
        assert!(
            matches!(outcome, IngestOutcome::Spawned { .. }),
            "{pid} must open a {workflow} process, got {outcome:?}"
        );
    }
}

/// **An answer never opens a process.** It resumes the one this side started,
/// and finds nothing when there is none.
#[tokio::test]
async fn an_answer_pid_resumes_and_never_spawns() {
    for (pid, workflow) in [
        (55_239, mako_emob::EmobAnmeldungWorkflow::WORKFLOW_NAME),
        (55_241, mako_emob::EmobZuordnungsendeWorkflow::WORKFLOW_NAME),
        (55_243, mako_emob::EmobAbmeldungWorkflow::WORKFLOW_NAME),
    ] {
        let d = dispatcher().await;
        let outcome = dispatch_on(&d, pid, workflow).await;
        assert!(
            !matches!(outcome, IngestOutcome::Spawned { .. }),
            "{pid} is an answer and must not spawn a {workflow} process, got {outcome:?}"
        );
    }
}

/// A retransmission of an addressed original keeps the same case after closure.
#[tokio::test]
async fn a_repeated_anmeldung_is_never_dropped() {
    let d = dispatcher().await;
    let workflow = mako_emob::EmobAnmeldungWorkflow::WORKFLOW_NAME;

    let first = dispatch_on(&d, 55_238, workflow).await;
    let IngestOutcome::Spawned { process_id, .. } = first else {
        panic!("the first 55238 must spawn, got {first:?}");
    };

    match dispatch_on(&d, 55_238, workflow).await {
        // The Frist is still running: same process, no second stream.
        IngestOutcome::Dispatched {
            workflow_name,
            process_id: same,
        } => {
            assert_eq!(workflow_name, workflow);
            assert_eq!(same, process_id, "a live leg is resumed, not duplicated");
        }
        other => panic!("a repeated 55238 must reach a process, got {other:?}"),
    }
}

/// **The three legs run side by side on one Marktlokation.**
///
/// The 55240 leg to the LF runs *inside* the Anmeldung's own 7-Werktage window
/// — that is the whole reason the Anmeldung's window is 7 and not 3. Folding
/// the legs into one workflow name would make the second message resume the
/// first's process, and the Anmeldung would be answered by the LF's `E_0511`.
#[tokio::test]
async fn the_legs_do_not_collide_on_one_marktlokation() {
    let d = dispatcher().await;

    let mut ids = Vec::new();
    for (pid, workflow) in [
        (55_238, mako_emob::EmobAnmeldungWorkflow::WORKFLOW_NAME),
        (55_240, mako_emob::EmobZuordnungsendeWorkflow::WORKFLOW_NAME),
        (55_242, mako_emob::EmobAbmeldungWorkflow::WORKFLOW_NAME),
    ] {
        match dispatch_on(&d, pid, workflow).await {
            IngestOutcome::Spawned { process_id, .. } => ids.push(process_id),
            other => panic!("{pid} must spawn its own process, got {other:?}"),
        }
    }
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), 3, "each leg holds a process of its own");
}
