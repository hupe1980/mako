//! Incoming PIDs reach a workflow on the deployment that receives them.
//!
//! | PID | Kommunikation (Anwendungsübersicht 4.0, lfd. Nr.) | Workflow |
//! |---|---|---|
//! | 55126 · 55218 · 55672 | NB an LF (21120, 21060, 21130) | `gpke-stammdatenaenderung` — the LF's Rückmeldung, GPKE Teil 2 Kap. 3.1.1.2 / 3.1.2.2 Nr. 2 |
//! | 55173 · 55175 | NB an MSB / LF (23990, 23830) | `gpke-stammdatenaenderung` |
//! | 55225 | NB an LF (23840) | `gpke-stammdatenaenderung` |
//! | 55553 | MSB an NB / LF / weiterer MSB (24300, 24450, 24580) | `gpke-stammdatenaenderung` — answered by 55555, GPKE Teil 4 Kap. 1.4.4 Nr. 2 |
//! | 55194 | NB (Strom) an MSB (Gas) (25620) | `geli-gas-datenabruf`, resuming the 17104 it answers |
//! | 13013 | NB an LF, Gas (12060) | `gabi-gas-mmma` on a `lf-gas` deployment |
//! | 17110 | LF an NB, Gas (12040) | `gabi-gas-mmma` on a `nb-gas` deployment, refused on 19110 out of `G_0001` |
//! | 44143 · 44147 · 44148 | LF an NB [Verteiler] · NB an MSB (Gas) | `geli-gas-stammdatenaenderung`, the receiver's Anfrage |
//! | 55614 · 55675 | ÜNB an NB | `gpke-abrechnungsdaten`, answered on IFTSTA 21047 out of `E_0618` / `E_0613` |

use std::collections::BTreeSet;
use std::sync::Arc;

use mako_engine::event_store::CorrelationEntry;
use mako_engine::marktrolle::DeploymentRoles;
use mako_engine::pid_router::PidRouter;
use mako_engine::process::{Process, RunOptions};
use mako_engine::types::{MarktpartnerCode, MessageRef, Pruefidentifikator};
use mako_engine::version::WorkflowId;
use mako_engine::{ids::TenantId, store_slatedb::SlateDbStore};
use makod::deployment::Rolle;
use makod::ingest_dispatcher::{EdifactIngestDispatcher, IngestOutcome};

const OWN_MP: &str = "4078901000029";
const NB_MP: &str = "9900000000003";
const GNB_MP: &str = "9807317000007";
const LF_GAS_MP: &str = "9870012345678";

/// The router a deployment declaring `rollen` builds under `roles`.
fn router_for(rollen: &[Rolle], roles: &DeploymentRoles) -> PidRouter {
    let rollen: BTreeSet<Rolle> = rollen.iter().copied().collect();
    let mut router = PidRouter::new();
    for module in makod::startup::modules_for(&rollen) {
        module.register_pids_with_roles(&mut router, roles);
    }
    router
}

#[test]
fn a_transfer_series_and_a_pog_basis_cannot_enter_the_meter_readings_workflow() {
    use mako_engine::marktrolle::Marktrolle;
    for (pid, role, deployment) in [
        (13_026, Rolle::NbStrom, DeploymentRoles::nb()),
        (
            13_026,
            Rolle::BkvStrom,
            DeploymentRoles::from_roles([Marktrolle::Bkv]),
        ),
        (13_028, Rolle::MsbStrom, DeploymentRoles::msb()),
    ] {
        assert_eq!(router_for(&[role], &deployment).route(pid), None);
    }
}

#[test]
fn the_reading_order_refusal_is_routed_on_each_supplier_deployment() {
    use mako_engine::types::Sparte;
    for (role, sector, workflow) in [
        (
            Rolle::LfStrom,
            Sparte::Strom,
            mako_gpke::datenabruf::WORKFLOW_NAME,
        ),
        (
            Rolle::LfGas,
            Sparte::Gas,
            mako_geli_gas::mscons::WORKFLOW_NAME,
        ),
    ] {
        let single = router_for(&[role], &DeploymentRoles::lf());
        assert_eq!(single.route_with_sparte(19102, sector), Some(workflow));
        let combined = router_for(&[Rolle::LfStrom, Rolle::LfGas], &DeploymentRoles::lf());
        assert_eq!(combined.route_with_sparte(19102, sector), Some(workflow));
    }
}

/// The newest profile's skeleton of `pid`, from `NB_MP` to this deployment.
fn skeleton(pid: u32) -> String {
    skeleton_between(pid, NB_MP, OWN_MP)
}

/// The newest profile's skeleton of `pid`, from `sender` to `receiver`.
fn skeleton_between(pid: u32, sender: &str, receiver: &str) -> String {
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
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Replace the first data element after `prefix` with `value`.
fn set_element(wire: &str, prefix: &str, value: &str) -> String {
    let start = wire
        .find(prefix)
        .unwrap_or_else(|| panic!("the message carries {prefix}: {wire}"));
    let at = start + prefix.len();
    let end = at
        + wire[at..]
            .find(['\'', ':', '+'])
            .unwrap_or_else(|| panic!("{prefix} is terminated"));
    format!("{}{value}{}", &wire[..at], &wire[end..])
}

/// A 55173 with the skeleton's header and Vorgang and one Zeitraum from
/// 01.01.2026 (`DTM+Z25`, 00:00 MEZ in UTC) — no later than the day after the
/// message date (condition `[131]`): its Marktlokation in the
/// structure „Verbrauch mit einer Messlokation (Standard)" at its Objektcode
/// (Codeliste der Lokationsbündelstrukturen 1.0, Kap. 4.2), in the `SEQ+Z58`
/// the `RFF+Z31` makes Muss (UTILMD AHB Strom 2.2 Kap. 9.1.10, conditions
/// `[335]`, `[2359]`).
fn mit_objektcode(wire: &str) -> String {
    let (head, rest) = wire.split_once("LOC+").expect("SG5");
    let malo = wire
        .split_once("LOC+Z16+")
        .and_then(|(_, rest)| rest.split_once(':'))
        .expect("the skeleton names its Marktlokation")
        .0;
    let tail = rest
        .split_once("UNT+")
        .and_then(|(_, t)| t.split_once('\''))
        .expect("UNT ends")
        .1;
    let body = format!(
        "{head}LOC+Z16+{malo}:::1'RFF+Z13:55173'RFF+Z49::1'DTM+Z25:202512312300?+00:303'\
         SEQ+Z78+1'RFF+Z31:9992000000026'SEQ+Z58+1'RFF+Z18:{malo}'RFF+Z33:9992000001016'"
    );
    let count = body
        .split_once("UNH+")
        .expect("UNH")
        .1
        .matches('\'')
        .count()
        + 1;
    format!("{body}UNT+{count}+1'{tail}")
}

async fn store_and_dispatcher() -> (SlateDbStore, EdifactIngestDispatcher) {
    let store = SlateDbStore::open_in_memory()
        .await
        .expect("in-memory store");
    let dispatcher = EdifactIngestDispatcher::new(
        Arc::new(store.clone()),
        store.as_snapshot_store(),
        100,
        TenantId::from_tenant(OWN_MP),
    );
    (store, dispatcher)
}

/// An LF Strom deployment routes the Abrechnungsdaten the NB sends it, and the
/// NB's Lokationsbündel- and NeLo-Änderungen, to the workflow that answers
/// them with a Rückmeldung.
#[test]
fn an_lf_strom_deployment_routes_the_abrechnungsdaten_it_receives() {
    let router = router_for(&[Rolle::LfStrom], &DeploymentRoles::lf());
    for pid in [55_126, 55_218, 55_672, 55_175, 55_225, 55_553] {
        assert_eq!(
            router.route(pid),
            Some(mako_gpke::STAMMDATEN_WORKFLOW_NAME),
            "{pid}"
        );
    }
    // The LF's own Rückmeldung on them reaches the NB, not the LF.
    let nb = router_for(&[Rolle::NbStrom], &DeploymentRoles::nb());
    for pid in [55_156, 55_220, 55_673] {
        assert_eq!(nb.route(pid), Some("gpke-abrechnungsdaten"), "{pid}");
    }
    // 55555 stays the MSB's: the Bearbeitungsstand answers it, in
    // `gpke-anfrage-bestellung`.
    assert_eq!(nb.route(55_555), Some("gpke-anfrage-bestellung"));
    // 55174, 55176, 55178 and 55179 exist in no AHB.
    for pid in [55_174, 55_176, 55_178, 55_179] {
        assert_eq!(router.route(pid), None, "{pid}");
        assert_eq!(nb.route(pid), None, "{pid}");
    }
}

/// An inbound 55126 opens the LF's Rückmeldung process instead of
/// dead-lettering.
#[tokio::test]
async fn an_inbound_55126_opens_the_lfs_rueckmeldung() {
    for pid in [55_126, 55_218, 55_672, 55_173, 55_225] {
        let (store, dispatcher) = store_and_dispatcher().await;
        let wire = if pid == 55_173 {
            mit_objektcode(&skeleton(pid))
        } else {
            skeleton(pid)
        };
        let msg = edi_energy::parse(wire.as_bytes()).expect("parses");
        let outcome = dispatcher
            .dispatch(
                &msg,
                mako_gpke::STAMMDATEN_WORKFLOW_NAME,
                pid,
                time::OffsetDateTime::now_utc(),
            )
            .await;
        assert!(
            matches!(outcome, Ok(IngestOutcome::Spawned { .. })),
            "{pid}: {outcome:?}"
        );
        if pid == 55_173 {
            // The structure reaches marktd as the apply intent's one patch.
            use mako_engine::outbox::OutboxStore as _;
            let apply = store
                .pending_now(100)
                .await
                .expect("outbox")
                .into_iter()
                .find(|m| m.message_type.as_ref() == "ProcessCompleted")
                .expect("the apply intent");
            assert_eq!(apply.payload["objekt"], "LOKATIONSBUENDEL");
            let zeitraum = &apply.payload["stammdaten_patch"]["lokationsbuendel"]["zeitraeume"][0];
            assert_eq!(zeitraum["ab"], "2026-01-01");
            assert_eq!(zeitraum["struktur"], "9992000000026");
            assert_eq!(zeitraum["objekte"][0]["objektcode"], "9992000001016");
        }
    }
}

/// A bündel change the AHB refuses is answered with the APERAK it names and
/// applies nothing; a conformant one marktd has no record for — „Keine
/// Daten" (`RFF+Z53`) — is held for the operator, never refused to the NB.
#[tokio::test]
async fn a_refused_bundle_change_is_answered_and_an_unrecorded_one_held() {
    use mako_engine::outbox::OutboxStore as _;
    let wire = mit_objektcode(&skeleton(55_173));

    let (store, dispatcher) = store_and_dispatcher().await;
    let ohne_code = wire.replace("RFF+Z33:9992000001016'", "");
    let msg = edi_energy::parse(ohne_code.as_bytes()).expect("parses");
    let outcome = dispatcher
        .dispatch(
            &msg,
            mako_gpke::STAMMDATEN_WORKFLOW_NAME,
            55_173,
            time::OffsetDateTime::now_utc(),
        )
        .await;
    assert!(
        matches!(outcome, Ok(IngestOutcome::Spawned { .. })),
        "{outcome:?}"
    );
    let outbox = store.pending_now(100).await.expect("outbox");
    let types: Vec<_> = outbox.iter().map(|m| m.message_type.as_ref()).collect();
    assert_eq!(types, ["APERAK"]);
    assert_eq!(outbox[0].payload["error_code"], "Z29");

    let (_, dispatcher) = store_and_dispatcher().await;
    let keine_daten = wire.replace(
        "SEQ+Z78+1'",
        "DTM+Z26:202606302200?+00:303'RFF+Z53::2'DTM+Z25:202606302200?+00:303'SEQ+Z78+1'",
    );
    let keine_daten = {
        let (body, tail) = keine_daten.split_once("UNT+").expect("UNT");
        let count = body
            .split_once("UNH+")
            .expect("UNH")
            .1
            .matches('\'')
            .count()
            + 1;
        let tail = tail.split_once('\'').expect("UNT ends").1;
        format!("{body}UNT+{count}+1'{tail}")
    };
    let msg = edi_energy::parse(keine_daten.as_bytes()).expect("parses");
    let outcome = dispatcher
        .dispatch(
            &msg,
            mako_gpke::STAMMDATEN_WORKFLOW_NAME,
            55_173,
            time::OffsetDateTime::now_utc(),
        )
        .await;
    assert!(
        matches!(&outcome, Err(e) if e.to_string().contains("RFF+Z53")),
        "{outcome:?}"
    );
}

/// A `lf-gas` deployment routes the marktlokationsscharfe Allokationsliste
/// Gas, and nothing else of GaBi Gas.
#[test]
fn an_lf_gas_deployment_routes_the_allokationsliste_gas() {
    let router = router_for(&[Rolle::LfGas], &DeploymentRoles::lf());
    assert_eq!(router.route(13_013), Some("gabi-gas-mmma"));
    for pid in [31_007, 31_008, 31_010] {
        assert_eq!(router.route(pid), None, "{pid} is not the LF's");
    }
}

#[tokio::test]
async fn a_gas_allocation_list_names_its_17110_by_agi_and_parties() {
    use mako_engine::outbox::OutboxStore as _;
    use makod::commands_api::{DispatchOutcome, dispatch_command};
    let store = SlateDbStore::open_in_memory().await.unwrap();
    let dispatcher = EdifactIngestDispatcher::new(
        Arc::new(store.clone()),
        store.as_snapshot_store(),
        100,
        TenantId::from_tenant(LF_GAS_MP),
    );
    let api = commands_state(&store, LF_GAS_MP, "LFG");
    let start = async |document: &str, month: &str| {
        dispatch_command(
            &api,
            mako_engine::envelope::Akteur::System,
            "gabi.allokationsliste.abonnieren",
            &serde_json::json!({"nb_mp_id": GNB_MP, "document": document, "month": month}),
        )
        .await
    };
    assert!(start("ABO1", "2000-01").await.is_err());
    let future = format!("{}-01", mako_fristen::heute().year() + 1);
    let DispatchOutcome::Spawned {
        process_id: request_id,
    } = start("ABO1", &future).await.unwrap()
    else {
        panic!("no request")
    };
    assert!(
        matches!(start("ABO1", &future).await.unwrap(), DispatchOutcome::Dispatched { process_id } if process_id == request_id)
    );
    let other_month = format!("{}-02", mako_fristen::heute().year() + 1);
    assert!(
        start("ABO1", &other_month).await.is_err(),
        "a different month requires a new ORDERS number"
    );
    let pending = store.pending_now(10).await.unwrap();
    let order = pending.iter().find(|m| m.payload["pid"] == 17110).unwrap();
    let wire = makod::edifact_renderer::render_to_wire_bytes(order, &api.parties).unwrap();
    use edi_energy::EdiEnergyMessage as _;
    use mako_engine::event_store::EventStore as _;
    let recorded_unh = async |store: &SlateDbStore, tenant, id, pid| {
        let events = store
            .load(&mako_engine::ids::StreamId::for_process(tenant, &id))
            .await
            .unwrap();
        events
            .iter()
            .filter_map(|e| e.verlauf.as_ref())
            .find(|v| v.pid == Some(pid) && v.richtung == mako_engine::envelope::Richtung::Ausgang)
            .unwrap()
            .message_ref
            .clone()
            .unwrap()
    };
    assert_eq!(
        recorded_unh(&store, api.tenant_id, request_id, 17110).await,
        edi_energy::parse(&wire.bytes).unwrap().message_ref()
    );
    let bytes = std::str::from_utf8(&wire.bytes).unwrap();
    assert!(
        bytes.contains("BGM+Z24+ABO1'") && bytes.contains("IMD++Z01'"),
        "{bytes}"
    );
    assert!(
        bytes.contains(&format!("DTM+273:{}:610'", future.replace('-', ""))),
        "{bytes}"
    );
    let lf_router = router_for(&[Rolle::LfGas], &DeploymentRoles::lf());
    assert_eq!(lf_router.route(19110), Some("gpke-allokationsliste"));
    let report = async |lf, reference, number| {
        let base = set_element(&skeleton_between(13013, GNB_MP, lf), "BGM+Z24+", number);
        let wire = set_element(&base, "RFF+AGI:", reference);
        let msg = edi_energy::parse(wire.as_bytes()).unwrap();
        dispatcher
            .dispatch(
                &msg,
                mako_gabi_gas::MMMA_WORKFLOW_NAME,
                13013,
                time::OffsetDateTime::now_utc(),
            )
            .await
            .unwrap()
    };
    for (lf, reference) in [(LF_GAS_MP, "UNH1"), (OWN_MP, "ABO1")] {
        let outcome = report(lf, reference, "LIST1").await;
        assert!(
            matches!(
                outcome,
                IngestOutcome::Skipped {
                    reason: "process_not_found",
                    ..
                }
            ),
            "{outcome:?}"
        );
    }
    let outcome = report(LF_GAS_MP, "ABO1", "LIST1").await;
    assert!(
        matches!(outcome, IngestOutcome::Dispatched { process_id, .. } if process_id == request_id),
        "{outcome:?}"
    );
    for number in ["LIST1", "LIST2"] {
        let outcome = report(LF_GAS_MP, "ABO1", number).await;
        assert!(
            matches!(outcome, IngestOutcome::Dispatched { process_id, .. } if process_id == request_id)
        );
    }
    use mako_engine::registry::ProcessRegistry as _;
    let original = store
        .as_process_registry()
        .lookup_correlated(
            api.tenant_id,
            &mako_gabi_gas::mmma::anforderung_key(LF_GAS_MP, GNB_MP, "ABO1"),
        )
        .await
        .unwrap()
        .pop()
        .unwrap();
    let process = Process::<mako_gpke::GpkeAllokationslisteWorkflow, _>::from_identity(
        api.store.clone(),
        original,
    );
    let held = process.state().await.unwrap();
    assert!(!held.is_terminal());
    let mako_gpke::allokationsliste::AllokationslisteState::DatenErhalten { documents, .. } = held
    else {
        panic!("monthly subscription is active")
    };
    assert_eq!(documents.len(), 2);
    let DispatchOutcome::Spawned {
        process_id: rejected_id,
    } = start("ABO2", &future).await.unwrap()
    else {
        panic!("no second request")
    };
    let gnb_store = SlateDbStore::open_in_memory().await.unwrap();
    let gnb = EdifactIngestDispatcher::new(
        Arc::new(gnb_store.clone()),
        gnb_store.as_snapshot_store(),
        100,
        TenantId::from_tenant(GNB_MP),
    );
    let gnb_api = commands_state(&gnb_store, GNB_MP, "GNB");
    let pending = store.pending_now(10).await.unwrap();
    let order = pending
        .iter()
        .find(|m| m.payload["document_id"] == "ABO2")
        .unwrap();
    let wire = makod::edifact_renderer::render_to_wire_bytes(order, &api.parties).unwrap();
    let msg = edi_energy::parse(&wire.bytes).unwrap();
    let receive = async || {
        gnb.dispatch(
            &msg,
            mako_gabi_gas::MMMA_WORKFLOW_NAME,
            17110,
            time::OffsetDateTime::now_utc(),
        )
        .await
        .unwrap()
    };
    let IngestOutcome::Spawned {
        process_id: gnb_id, ..
    } = receive().await
    else {
        panic!("GNB needs the order")
    };
    dispatch_command(&gnb_api, mako_engine::envelope::Akteur::System, mako_markt::commands::GABI_ALLOKATIONSLISTE_ABLEHNEN,
        &serde_json::json!({"lf_mp_id": LF_GAS_MP, "dokumentennummer": "ABO2", "antwortcode": "Z34"})).await.unwrap();
    assert!(
        matches!(receive().await, IngestOutcome::Dispatched { process_id,.. } if process_id == gnb_id)
    );
    let pending = gnb_store.pending_now(10).await.unwrap();
    let answer = pending.iter().find(|m| m.payload["pid"] == 19110).unwrap();
    let rejection =
        makod::edifact_renderer::render_to_wire_bytes(answer, &gnb_api.parties).unwrap();
    assert_eq!(
        recorded_unh(&gnb_store, gnb_api.tenant_id, gnb_id, 19110).await,
        edi_energy::parse(&rejection.bytes).unwrap().message_ref()
    );
    let outcome = dispatcher
        .dispatch(
            &edi_energy::parse(&rejection.bytes).unwrap(),
            lf_router.route(19110).unwrap(),
            19110,
            time::OffsetDateTime::now_utc(),
        )
        .await
        .unwrap();
    assert!(
        matches!(outcome, IngestOutcome::Dispatched { process_id, .. } if process_id == rejected_id),
        "{outcome:?}"
    );
}

/// ORDRSP AHB 1.1a ch. 4.2.2, p. 18 binds a 19115 refusal to the original 17114.
#[tokio::test]
async fn the_historical_quantity_refusal_resumes_its_addressed_order() {
    use mako_gpke::allokationsliste::{
        AllokationslisteCommand, GpkeAllokationslisteWorkflow, WORKFLOW_NAME,
    };
    let (store, dispatcher) = store_and_dispatcher().await;
    let tenant = TenantId::from_tenant(OWN_MP);
    let process = Process::<GpkeAllokationslisteWorkflow, _>::new(
        Arc::new(store.clone()),
        tenant,
        WorkflowId::new(WORKFLOW_NAME, "FV2026-04-01"),
    );
    let correlation = CorrelationEntry {
        tenant_id: tenant,
        tag: mako_service::market_reference::document_key(17114, OWN_MP, NB_MP, "REQ17114"),
        process_id: process.process_id(),
        identity: process.identity(),
    };
    process
        .run(
            AllokationslisteCommand::SendAnforderung {
                orders_pid: Pruefidentifikator::const_new(17114),
                nb_mp_id: MarktpartnerCode::new(NB_MP),
                malo: None,
                message_ref: MessageRef::new("order-unh"),
                payload: serde_json::json!({"document_id":"REQ17114","sender":OWN_MP}),
            },
            RunOptions::system().correlations(&[correlation]),
        )
        .await
        .unwrap();
    let wire = skeleton_between(19115, NB_MP, OWN_MP);
    let at = wire.find("AJT+").unwrap();
    let end = at + wire[at..].find('\'').unwrap();
    let wire = set_element(
        &format!("{}AJT+A02+E_0800{}", &wire[..at], &wire[end..]),
        "RFF+ON:",
        "REQ17114",
    );
    let deliver = async |wire: &str| {
        let msg = edi_energy::parse(wire.as_bytes()).unwrap();
        dispatcher
            .dispatch(
                &msg,
                WORKFLOW_NAME,
                19115,
                time::macros::datetime!(2026-04-15 12:00 UTC),
            )
            .await
    };
    for bad in [
        wire.replace("REQ17114", "OTHER"),
        wire.replace(NB_MP, "9900000000010"),
        wire.replace("E_0800", "G_0001"),
        wire.replace("AJT+A02", "AJT+A99"),
        wire.replace("BGM+Z23", "BGM+Z34"),
    ] {
        assert_ne!(bad, wire);
        assert!(matches!(
            deliver(&bad).await,
            Err(_) | Ok(IngestOutcome::Skipped { .. })
        ));
    }
    let outcome = deliver(&wire).await;
    assert!(
        matches!(outcome,Ok(IngestOutcome::Dispatched {process_id,..}) if process_id == process.process_id()),
        "{outcome:?}"
    );
}

/// MSCONS AHB 3.1g and 3.2 ch. 10.3, p. 127 assign the AGI to different PID columns.
#[tokio::test]
async fn strom_13014_distinguishes_an_order_answer_from_an_independent_report() {
    use mako_gpke::allokationsliste::{
        AllokationslisteCommand, GpkeAllokationslisteWorkflow, WORKFLOW_NAME,
    };
    let (store, dispatcher) = store_and_dispatcher().await;
    let tenant = TenantId::from_tenant(OWN_MP);
    let process = Process::<GpkeAllokationslisteWorkflow, _>::new(
        Arc::new(store.clone()),
        tenant,
        WorkflowId::new(WORKFLOW_NAME, "FV2026-04-01"),
    );
    let correlation = CorrelationEntry {
        tenant_id: tenant,
        tag: mako_service::market_reference::document_key(17114, OWN_MP, NB_MP, "REQ17114"),
        process_id: process.process_id(),
        identity: process.identity(),
    };
    process
        .run(
            AllokationslisteCommand::SendAnforderung {
                orders_pid: Pruefidentifikator::const_new(17114),
                nb_mp_id: MarktpartnerCode::new(NB_MP),
                malo: None,
                message_ref: MessageRef::new("order-unh"),
                payload: serde_json::json!({"document_id":"REQ17114","sender":OWN_MP}),
            },
            RunOptions::system().correlations(&[correlation]),
        )
        .await
        .unwrap();
    let deliver = async |wire: String| {
        let msg = edi_energy::parse(wire.as_bytes()).unwrap();
        dispatcher
            .dispatch(&msg, WORKFLOW_NAME, 13014, time::OffsetDateTime::now_utc())
            .await
    };
    let registry = edi_energy::ReleaseRegistry::global();
    for profile in registry.profiles_for(edi_energy::MessageType::Mscons) {
        let af = profile.anwendungsfall(13014).unwrap();
        let skeleton = String::from_utf8(
            profile
                .skeleton_interchange(
                    af,
                    &edi_energy::profile::SkeletonParties {
                        sender: NB_MP.into(),
                        receiver: OWN_MP.into(),
                    },
                )
                .unwrap(),
        )
        .unwrap();
        let standalone = skeleton
            .split_inclusive('\'')
            .filter(|s| !s.starts_with("RFF+AGI:"))
            .collect::<String>();
        let at = standalone.find("NAD+").unwrap();
        let addressed = format!(
            "{}RFF+AGI:REQ17114'{}",
            &standalone[..at],
            &standalone[at..]
        );
        let old = profile.valid_from() == Some(time::macros::date!(2026 - 04 - 01));
        if old {
            assert!(matches!(
                deliver(standalone).await.unwrap(),
                IngestOutcome::Skipped { .. }
            ));
            assert!(matches!(
                deliver(addressed.replace("REQ17114", "FOREIGN"))
                    .await
                    .unwrap(),
                IngestOutcome::Skipped { .. }
            ));
            let result = deliver(addressed).await.unwrap();
            assert!(
                matches!(result, IngestOutcome::Dispatched { process_id,.. } if process_id == process.process_id()),
                "{result:?}"
            );
        } else {
            assert!(matches!(
                deliver(addressed).await.unwrap(),
                IngestOutcome::Skipped { .. }
            ));
            let result = deliver(standalone.clone()).await.unwrap();
            let IngestOutcome::Spawned {
                process_id: standalone_id,
                ..
            } = result
            else {
                panic!("{result:?}")
            };
            assert_ne!(standalone_id, process.process_id());
            assert!(
                matches!(deliver(set_element(&standalone, "UNH+", "retry")).await.unwrap(), IngestOutcome::Dispatched { process_id, .. } if process_id == standalone_id)
            );
        }
    }
}

/// A 55194 resumes the 17104 it answers by the Anfrage-Nummer it names.
#[tokio::test]
async fn a_55194_resumes_the_msb_gas_anfrage_it_answers() {
    use edi_energy::EdiEnergyMessage as _;
    let (store, dispatcher) = store_and_dispatcher().await;
    use mako_engine::outbox::OutboxStore as _;
    let mut state = commands_state(&store, OWN_MP, "MSB");
    state.parties = Arc::new(
        makod::party_registry::MpIdRegistry::from_config(&[makod::config::PartyConfig {
            mp_id: OWN_MP.into(),
            roles: vec!["GMSB".into()],
            primary: true,
            agency: None,
            as4: None,
        }])
        .unwrap(),
    );
    let request = set_element(
        &skeleton_between(17104, OWN_MP, NB_MP),
        "BGM+Z14+",
        "GDA-17104-1",
    );
    let request = redispatch_segment_count(&format!(
        "{}'",
        request
            .split_terminator('\'')
            .filter(|s| !s.starts_with("NAD+Z03")
                && !s.starts_with("NAD+DP")
                && !s.starts_with("LOC+172"))
            .collect::<Vec<_>>()
            .join("'")
    ));
    let raw = |s: &str| {
        s.split_once("UNH+")
            .unwrap()
            .1
            .split_once("UNZ+")
            .map(|(body, _)| format!("UNH+{body}"))
            .unwrap()
    };
    let issue = async |wire: &str| {
        makod::commands_api::dispatch_command(
            &state,
            mako_engine::envelope::Akteur::System,
            "geli.metering-point.request",
            &serde_json::json!({"message":raw(wire)}),
        )
        .await
    };
    assert!(issue(&request).await.is_err(), "{request}");
    let by_address = redispatch_segment_count(
        &request.replace("UNS+S'", "NAD+Z03++++Musterstr. 1+Berlin++10115+DE'UNS+S'"),
    );
    let point = "DE0000000000000000000000000000042";
    let by_point = redispatch_segment_count(
        &request
            .replace("GDA-17104-1", "GDA-17104-2")
            .replace("UNS+S'", &format!("NAD+DP'LOC+172+{point}'UNS+S'")),
    );
    let makod::commands_api::DispatchOutcome::Spawned { process_id: second } =
        issue(&by_point).await.unwrap()
    else {
        panic!("point order")
    };
    let result = issue(&by_address).await.unwrap();
    let makod::commands_api::DispatchOutcome::Spawned { process_id } = result else {
        panic!("{result:?}")
    };
    let pending = store.pending_now(10).await.unwrap();
    let out = pending
        .iter()
        .find(|m| m.process_id == process_id && m.message_type.as_ref() == "ORDERS")
        .unwrap();
    let packet = makod::edifact_renderer::render_to_wire_bytes(out, &state.parties).unwrap();
    assert!(
        String::from_utf8(packet.bytes)
            .unwrap()
            .contains("BGM+Z14+GDA-17104-1")
    );
    let wire = set_element(&skeleton(55_194), "RFF+AAV:", "GDA-17104-1");
    let reference = format!("RFF+Z19:{point}'");
    let duplicate = wire.replacen(&reference, &reference.repeat(2), 1);
    let incomplete = wire.replacen("SEQ+ZF3", "SEQ+ZF3'SEQ+ZF3", 1);
    let empty = wire.replacen(&reference, &format!("RFF+Z19'{reference}"), 1);
    for changed in [
        redispatch_segment_count(&duplicate),
        redispatch_segment_count(&incomplete),
        redispatch_segment_count(&empty),
        wire.replace("STS+7++ZY5", "STS+7++ZY4"),
        wire.replace("SEQ+ZF3", "SEQ+Z78"),
        wire.replace(NB_MP, LF_GAS_MP),
        wire.replace("GDA-17104-1", "UNKNOWN"),
        wire.replace(
            "RFF+AAV:GDA-17104-1'",
            "RFF+AAV:GDA-17104-1'RFF+AAV:GDA-17104-1'",
        ),
    ] {
        assert_ne!(wire, changed);
        let invalid = edi_energy::parse(changed.as_bytes()).unwrap();
        assert!(matches!(
            dispatcher
                .dispatch(
                    &invalid,
                    mako_geli_gas::GELI_GAS_DATENABRUF_WORKFLOW_NAME,
                    55_194,
                    time::OffsetDateTime::now_utc()
                )
                .await
                .unwrap(),
            IngestOutcome::Skipped { .. }
        ));
    }
    let second_wire = wire
        .replace("GDA-17104-1", "GDA-17104-2")
        .replace("DOK55194", "SECOND");
    let deliver = async |wire: &str| {
        let msg = edi_energy::parse(wire.as_bytes()).unwrap();
        dispatcher
            .dispatch(
                &msg,
                mako_geli_gas::GELI_GAS_DATENABRUF_WORKFLOW_NAME,
                msg.detect_pruefidentifikator().unwrap().as_u32(),
                time::OffsetDateTime::now_utc(),
            )
            .await
    };
    let wrong = second_wire.replace(point, "DE00056266802AO6G56M11SN51G21M24S");
    assert_ne!(wrong, second_wire);
    assert!(!matches!(
        deliver(&wrong).await,
        Ok(IngestOutcome::Dispatched { .. })
    ));
    assert!(
        matches!(deliver(&second_wire).await.unwrap(), IngestOutcome::Dispatched{process_id,..} if process_id==second)
    );
    let third_order = by_address.replace("GDA-17104-1", "GDA-17104-3");
    let makod::commands_api::DispatchOutcome::Spawned { process_id: third } =
        issue(&third_order).await.unwrap()
    else {
        panic!("third order")
    };
    let rejection = set_element(
        &set_element(&skeleton(19104), "RFF+ON:", "GDA-17104-3"),
        "AJT+",
        "A01",
    );
    for invalid in [
        rejection.replace("GDA-17104-3", "UNKNOWN"),
        rejection.replace("E_0443", "E_0441"),
        rejection.replace("AJT+A01", "AJT+A99"),
    ] {
        assert_ne!(invalid, rejection);
        assert!(!matches!(
            deliver(&invalid).await,
            Ok(IngestOutcome::Dispatched { .. })
        ));
    }
    assert!(
        matches!(deliver(&rejection).await.unwrap(), IngestOutcome::Dispatched{process_id,..} if process_id == third)
    );
    let msg = edi_energy::parse(wire.as_bytes()).expect("parses");
    let outcome = dispatcher
        .dispatch(
            &msg,
            mako_geli_gas::GELI_GAS_DATENABRUF_WORKFLOW_NAME,
            55_194,
            time::OffsetDateTime::now_utc(),
        )
        .await
        .expect("dispatch");
    assert!(
        matches!(outcome, IngestOutcome::Dispatched { .. }),
        "{outcome:?}"
    );
    assert!(
        matches!(outcome, IngestOutcome::Dispatched{process_id:matched,..} if matched==process_id)
    );
}

/// The commands door over the dispatcher's store, for `own` in `rolle`.
fn commands_state(
    store: &SlateDbStore,
    own: &str,
    rolle: &str,
) -> makod::commands_api::CommandsApiState {
    use makod::{
        cedar_authz::{CedarAuthorizer, DefaultPolicy},
        commands_api::CommandsApiState,
        malo_cache::{MaloIdentResultCache, SlateDbMaloCache},
    };
    CommandsApiState {
        tenant_id: TenantId::from_tenant(own),
        tenant: "stadtwerke-test".to_owned(),
        parties: crate::support::single_party_as(own, rolle),
        configured_marktrollen: vec![rolle.to_owned()],
        max_body_bytes: 1_048_576,
        snapshot_interval: 100,
        cedar: Arc::new(
            CedarAuthorizer::new(vec![], None, None, None, DefaultPolicy::PermitAll)
                .expect("cedar build"),
        ),
        snapshot_store: store.as_snapshot_store(),
        malo_cache: Arc::new(SlateDbMaloCache::new(
            store.clone(),
            TenantId::from_tenant(own),
        )),
        maloid_result_cache: MaloIdentResultCache::new(store.clone()),
        store: Arc::new(store.clone()),
        marktd_client: None,
    }
}

/// A `nb-gas` deployment routes the LF's Anforderung der Allokationsliste
/// (ORDERS 17110, ORDERS AHB 1.1b Kap. 4.2, „LF an NB") to `gabi-gas-mmma`,
/// and a `nb-strom` one does not; the GNB refuses a Start Abo on ORDRSP 19110
/// out of `E_0803` / `G_0001` (EBD 4.3 Kap. 11.1.1, S. 696), echoing the
/// 17110's `BGM` DE 1004 in `SG1 RFF+ON`.
#[tokio::test]
async fn an_nb_gas_deployment_receives_the_anforderung_allokationsliste() {
    let gnb = router_for(&[Rolle::NbGas], &DeploymentRoles::nb());
    assert_eq!(gnb.route(17_110), Some(mako_gabi_gas::MMMA_WORKFLOW_NAME));
    let lf = router_for(&[Rolle::LfGas], &DeploymentRoles::lf());
    assert_eq!(lf.route(17_110), None, "the LF sends the 17110");

    let store = SlateDbStore::open_in_memory()
        .await
        .expect("in-memory store");
    let dispatcher = EdifactIngestDispatcher::new(
        Arc::new(store.clone()),
        store.as_snapshot_store(),
        100,
        TenantId::from_tenant(GNB_MP),
    );
    let wire = set_element(
        &skeleton_between(17_110, LF_GAS_MP, GNB_MP),
        "BGM+Z24+",
        "ABO-17110-1",
    );
    let wire = set_element(&wire, "IMD++", "Z01");
    let msg = edi_energy::parse(wire.as_bytes()).expect("parses");
    let outcome = dispatcher
        .dispatch(
            &msg,
            mako_gabi_gas::MMMA_WORKFLOW_NAME,
            17_110,
            time::OffsetDateTime::now_utc(),
        )
        .await;
    assert!(
        matches!(outcome, Ok(IngestOutcome::Spawned { .. })),
        "17110: {outcome:?}"
    );

    // Two GNBs can receive the same supplier's order number in one tenant.
    let other_nb = "9800357000005";
    let other_wire = wire.replace(GNB_MP, other_nb);
    let other = edi_energy::parse(other_wire.as_bytes()).expect("second recipient");
    assert!(matches!(
        dispatcher
            .dispatch(
                &other,
                mako_gabi_gas::MMMA_WORKFLOW_NAME,
                17_110,
                time::OffsetDateTime::now_utc()
            )
            .await
            .unwrap(),
        IngestOutcome::Spawned { .. }
    ));
    let key = mako_gabi_gas::mmma::anforderung_key(LF_GAS_MP, GNB_MP, "ABO-17110-1");
    let ids: Vec<_> = {
        use mako_engine::registry::ProcessRegistry as _;
        store
            .as_process_registry()
            .lookup_correlated(TenantId::from_tenant(GNB_MP), &key)
            .await
            .expect("lookup")
    };
    assert_eq!(ids.len(), 1, "one process per Anforderung");
    let process = Process::<mako_gabi_gas::GaBiGasMmmaWorkflow, _>::from_identity(
        Arc::new(store.clone()),
        ids[0].clone(),
    );
    let mako_gabi_gas::MmmaState::Eingegangen { anforderung } =
        process.state().await.expect("state")
    else {
        panic!("the Anforderung is held");
    };
    assert_eq!(anforderung.abo, "Z01");
    let out = process
        .run(
            mako_gabi_gas::MmmaCommand::SendAblehnung {
                antwortcode: "Z34".to_owned(),
                message_ref: MessageRef::new("ABL-1"),
            },
            RunOptions::system(),
        )
        .await;
    assert!(out.is_ok(), "{out:?}");
    use mako_engine::outbox::OutboxStore as _;
    let pending = store.pending_now(10).await.expect("outbox");
    let ordrsp = pending
        .iter()
        .find(|p| p.payload["pid"] == 19_110)
        .expect("the 19110 is written");
    assert_eq!(ordrsp.payload["antwort_codeliste"], "G_0001");
    assert_eq!(ordrsp.payload["order_reference"], "ABO-17110-1");
    assert_eq!(&*ordrsp.recipient, LF_GAS_MP);
}

async fn issue_quality_change(
    state: &makod::commands_api::CommandsApiState,
    pid: u32,
    recipient: &str,
) -> (mako_engine::ids::ProcessId, String) {
    let source = skeleton_between(pid, OWN_MP, recipient);
    let wire = &source[source.find("UNH+").unwrap()..source.find("UNZ+").unwrap()];
    let edi_energy::AnyMessage::Utilmd(msg) = edi_energy::parse(wire.as_bytes()).unwrap() else {
        unreachable!()
    };
    let original = msg.transactions()[0].vorgangsnummer().unwrap().to_owned();
    let result = makod::commands_api::dispatch_command(
        state,
        mako_engine::envelope::Akteur::System,
        "gpke.quality.issue",
        &serde_json::json!({"message":wire}),
    )
    .await
    .unwrap_or_else(|e| panic!("{pid}: {e:?}"));
    let makod::commands_api::DispatchOutcome::Spawned { process_id } = result else {
        panic!("{result:?}")
    };
    (process_id, original)
}

fn quality_wire(pid: u32, sender: &str, number: &str, reference: Option<&str>) -> String {
    let source = skeleton_between(pid, sender, OWN_MP);
    let mut segments: Vec<String> = Vec::new();
    for segment in source.split_terminator('\'').map(str::trim) {
        if reference.is_none() && segment.starts_with("UNT+") {
            for group in ["Z48", "Z54"] {
                segments.push(format!("RFF+{group}::1"));
                segments.push("DTM+Z25:202609302200?+00:303".into());
            }
        }
        if segment.starts_with("RFF+TN:") {
            continue;
        }
        if segment.starts_with("BGM+") {
            let code = if reference.is_some() { "E03" } else { "Z88" };
            segments.push(format!("BGM+{code}+{number}"));
        } else {
            segments.push(segment.to_owned());
            if segment.starts_with("RFF+Z13:")
                && let Some(original) = reference
            {
                segments.push(format!("RFF+TN:{original}"));
            }
        }
    }
    redispatch_segment_count(&format!("{}'", segments.join("'")))
}

#[tokio::test]
async fn each_quality_reply_requires_its_issued_change_and_a_clearing_order_stands_alone() {
    for (original_pid, reply_pid, peer, peer_role) in [
        (55126, 55156, NB_MP, "LF"),
        (55218, 55220, NB_MP, "LF"),
        (55672, 55673, NB_MP, "LF"),
        (55613, 55614, NB_MP, "UNB"),
        (55674, 55675, NB_MP, "UNB"),
        (55553, 55555, NB_MP, "NB"),
        (55553, 55555, "9900077000006", "LF"),
        (55553, 55555, "9900555000005", "NMSB"),
    ] {
        let (store, dispatcher) = store_and_dispatcher().await;
        let role = if original_pid == 55553 { "MSB" } else { "NB" };
        let workflow = if role == "MSB" {
            "gpke-anfrage-bestellung"
        } else {
            "gpke-abrechnungsdaten"
        };
        let mut state = commands_state(&store, OWN_MP, role);
        let party = |id: &str, role: &str, primary| makod::config::PartyConfig {
            mp_id: id.into(),
            roles: vec![role.into()],
            primary,
            agency: None,
            as4: None,
        };
        state.parties = Arc::new(
            makod::party_registry::MpIdRegistry::from_config(&[
                party(OWN_MP, role, true),
                party(peer, peer_role, false),
            ])
            .unwrap(),
        );
        let receive = async |wire: String| {
            let msg = edi_energy::parse(wire.as_bytes()).unwrap();
            dispatcher
                .dispatch(&msg, workflow, reply_pid, time::OffsetDateTime::now_utc())
                .await
                .unwrap()
        };
        let (owner, original) = issue_quality_change(&state, original_pid, peer).await;
        for (sender, reference) in [(peer, "unissued"), ("9900000000010", original.as_str())] {
            assert!(matches!(
                receive(quality_wire(reply_pid, sender, "REPLY", Some(reference))).await,
                IngestOutcome::Skipped { .. }
            ));
        }
        let mut good = quality_wire(reply_pid, peer, "REPLY", Some(&original));
        if reply_pid == 55555 {
            good = good.replace("REF55555", "REF55553");
            for qualifier in ["Z42", "Z43"] {
                let crossed = good.replace(
                    &format!("RFF+{qualifier}:REF55553"),
                    &format!("RFF+{qualifier}:FOREIGN"),
                );
                assert!(matches!(
                    receive(crossed).await,
                    IngestOutcome::Skipped { .. }
                ));
            }
        }
        let result = receive(good.clone()).await;
        assert!(
            matches!(result, IngestOutcome::Dispatched{process_id,..} if process_id==owner),
            "{reply_pid}: {result:?}"
        );
        assert!(matches!(receive(good).await, IngestOutcome::Skipped { .. }));
        let independent = quality_wire(reply_pid, peer, "CLEARING", None);
        let result = receive(independent.clone()).await;
        assert!(
            matches!(result, IngestOutcome::Spawned{process_id,..} if process_id!=owner),
            "{reply_pid}: {result:?}"
        );
        assert!(matches!(
            receive(independent).await,
            IngestOutcome::Skipped { .. }
        ));
    }
}

/// A `nb-strom` deployment routes the ÜNB's Rückmeldung / Bestellung on the
/// Abrechnungsdaten Bilanzkreisabrechnung (55614, 55675; GPKE Teil 2 Kap.
/// 3.1.2.2 Nr. 5, S. 76 and 3.1.3.3 Nr. 1, S. 81) to `gpke-abrechnungsdaten`,
/// and the NB answers the ÜNB on IFTSTA 21047 out of `E_0618` (IFTSTA AHB 2.1
/// Kap. 7.7, S. 62).
#[tokio::test]
async fn a_uenb_rueckmeldung_reaches_the_nb_and_is_answered_out_of_e_0618() {
    const UENB_MP: &str = "9900000000010";
    let nb = router_for(&[Rolle::NbStrom], &DeploymentRoles::nb());
    for pid in [55_614, 55_675] {
        assert_eq!(nb.route(pid), Some("gpke-abrechnungsdaten"), "{pid}");
    }
    for pid in [55_614_u32, 55_675] {
        let (store, dispatcher) = store_and_dispatcher().await;
        let state = commands_state(&store, OWN_MP, "NB");
        let (owner, original) =
            issue_quality_change(&state, if pid == 55614 { 55613 } else { 55674 }, UENB_MP).await;
        let wire = quality_wire(pid, UENB_MP, "STATUS", Some(&original));
        let msg = edi_energy::parse(wire.as_bytes()).expect("parses");
        let outcome = dispatcher
            .dispatch(
                &msg,
                "gpke-abrechnungsdaten",
                pid,
                time::OffsetDateTime::now_utc(),
            )
            .await;
        assert!(
            matches!(outcome, Ok(IngestOutcome::Dispatched { process_id,.. }) if process_id==owner),
            "{pid}: {outcome:?}"
        );
        let malo = makod::ingest_dispatcher::extract_malo_from_msg(&msg);
        let answered = makod::commands_api::dispatch_command(
            &state,
            mako_engine::envelope::Akteur::System,
            "gpke.abrechnungsdaten.bearbeitungsstand",
            &serde_json::json!({
                "malo_id": malo.as_str(),
                "codeliste": "E_0618",
                "antwort_code": "A01",
            }),
        )
        .await
        .unwrap_or_else(|e| panic!("{pid} is answerable: {e:?}"));
        assert!(
            matches!(
                answered,
                makod::commands_api::DispatchOutcome::Dispatched { .. }
            ),
            "{answered:?}"
        );
        use mako_engine::outbox::OutboxStore as _;
        let pending = store.pending_now(10).await.expect("outbox");
        let iftsta = pending
            .iter()
            .find(|p| p.payload["pid"] == 21_047)
            .expect("the 21047 is written");
        assert_eq!(iftsta.payload["antwort_codeliste"], "E_0618");
        assert_eq!(iftsta.payload["sts_code"], "Z47");
        assert_eq!(&*iftsta.recipient, UENB_MP);
    }
}

/// The Anfragen an MSB mit Abhängigkeiten (UTILMD AHB Gas 1.2 Kap. 5.12.6):
/// the GNB as Verteiler receives the LF's 44143 (S. 179), the gMSB the GNB's
/// 44147 / 44148 (S. 192). An answer requires its addressed original inquiry.
#[tokio::test]
async fn the_gas_anfragen_an_msb_reach_their_receivers() {
    const MSB_GAS_MP: &str = "9800357000011";
    let gnb = router_for(&[Rolle::NbGas], &DeploymentRoles::nb());
    assert_eq!(gnb.route(44_143), Some("geli-gas-stammdatenaenderung"));
    let gmsb = router_for(&[Rolle::MsbGas], &DeploymentRoles::msb());
    for pid in [44_147, 44_148] {
        assert_eq!(
            gmsb.route(pid),
            Some("geli-gas-stammdatenaenderung"),
            "{pid}"
        );
    }
    for (pid, sender, receiver) in [
        (44_143_u32, LF_GAS_MP, GNB_MP),
        (44_147, GNB_MP, MSB_GAS_MP),
        (44_148, GNB_MP, MSB_GAS_MP),
    ] {
        let store = SlateDbStore::open_in_memory()
            .await
            .expect("in-memory store");
        let dispatcher = EdifactIngestDispatcher::new(
            Arc::new(store.clone()),
            store.as_snapshot_store(),
            100,
            TenantId::from_tenant(receiver),
        );
        let msg =
            edi_energy::parse(skeleton_between(pid, sender, receiver).as_bytes()).expect("parses");
        let outcome = dispatcher
            .dispatch(
                &msg,
                "geli-gas-stammdatenaenderung",
                pid,
                time::OffsetDateTime::now_utc(),
            )
            .await;
        assert!(
            matches!(outcome, Ok(IngestOutcome::Spawned { .. })),
            "{pid}: {outcome:?}"
        );
    }
    for (pid, sender, receiver) in [
        (44_145_u32, GNB_MP, LF_GAS_MP),
        (44_146, GNB_MP, LF_GAS_MP),
        (44_149, MSB_GAS_MP, GNB_MP),
        (44_164, GNB_MP, LF_GAS_MP),
    ] {
        use mako_engine::event_store::EventStore as _;
        use mako_engine::outbox::OutboxStore as _;
        let (store, dispatcher) = store_and_dispatcher().await;
        let msg =
            edi_energy::parse(skeleton_between(pid, sender, receiver).as_bytes()).expect("parses");
        let outcome = dispatcher
            .dispatch(
                &msg,
                "geli-gas-stammdatenaenderung",
                pid,
                time::OffsetDateTime::now_utc(),
            )
            .await
            .unwrap();
        assert!(
            matches!(
                outcome,
                IngestOutcome::Skipped {
                    reason: "process_not_found",
                    ..
                }
            ),
            "{pid}: {outcome:?}"
        );
        assert!(store.list_streams(None).await.unwrap().is_empty());
        let pending = store.pending_now(10).await.unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(&*pending[0].message_type, "APERAK");
        assert_eq!(pending[0].payload["error_code"], "Z33");
        assert_eq!(&*pending[0].recipient, sender);
    }
}

/// Keep the interchange valid when a test adds or removes an assessment segment.
fn redispatch_segment_count(wire: &str) -> String {
    let (before_unt, trailer) = wire.split_once("UNT+").unwrap();
    let (_, reference_and_unz) = trailer.split_once('+').unwrap();
    let (_, message) = before_unt.split_once("UNH+").unwrap();
    let count = message.split_terminator('\'').count() + 1;
    format!("{before_unt}UNT+{count}+{reference_and_unz}")
}

/// Address the profile's real skeleton and update its UNT segment count.
pub(super) fn redispatch_wire(
    pid: u32,
    sender: &str,
    receiver: &str,
    number: &str,
    references: &[&str],
) -> String {
    let source = skeleton_between(pid, sender, receiver);
    let mut segments: Vec<String> = Vec::new();
    for segment in source.split_terminator('\'') {
        let segment = segment.trim();
        let next = if segment.starts_with("BGM+") {
            let mut fields: Vec<_> = segment.split('+').collect();
            fields[2] = number;
            fields.join("+")
        } else if pid == 13022 && segment.starts_with("RFF+AGI:") {
            continue;
        } else if pid == 13022 && segment.starts_with("RFF+Z13:") {
            if let Some(reference) = references.first() {
                segments.push(format!("RFF+AGI:{reference}"));
            }
            segment.to_owned()
        } else if matches!(pid, 21037 | 21038) && segment.starts_with("CNI+") {
            let tree = if pid == 21037 { "E_0902" } else { "E_0900" };
            for index in 0..references.len().max(1) {
                segments.push(format!("CNI+{}", index + 1));
                segments.push(format!("STS+Z27+Z30+A01:{tree}"));
                segments.push(format!("RFF+Z13:{pid}"));
                if let Some(number) = references.get(index) {
                    segments.push(format!("RFF+ACW:{number}"));
                }
            }
            continue;
        } else {
            segment.to_owned()
        };
        segments.push(next);
    }
    redispatch_segment_count(&format!("{}'", segments.join("'")))
}

#[tokio::test]
async fn redispatch_routes_each_original_by_business_document_and_parties() {
    use mako_engine::{event_store::EventStore as _, ids::StreamId};
    use mako_redispatch::aktivierung::WORKFLOW_NAME;
    let (store, dispatcher) = store_and_dispatcher().await;
    let receive =
        async |pid, sender: &str, receiver: &str, number: &str, reference: Option<&str>| {
            let wire = redispatch_wire(pid, sender, receiver, number, reference.as_slice());
            let msg = edi_energy::parse(wire.as_bytes()).expect("parse");
            dispatcher
                .dispatch(&msg, WORKFLOW_NAME, pid, time::OffsetDateTime::now_utc())
                .await
                .unwrap()
        };
    let one = receive(17209, NB_MP, OWN_MP, "ORDER1", None).await;
    let IngestOutcome::Spawned { process_id, .. } = one else {
        panic!("{one:?}");
    };
    let two = receive(17209, NB_MP, OWN_MP, "ORDER2", None).await;
    assert!(
        matches!(two, IngestOutcome::Spawned { process_id: other, .. } if other != process_id),
        "{two:?}"
    );
    let other = "9900000000010";
    let weather = receive(13021, NB_MP, OWN_MP, "ORDER1", None).await;
    assert!(
        matches!(weather, IngestOutcome::Spawned { process_id: id, .. } if id != process_id),
        "{weather:?}"
    );
    let series = receive(13022, OWN_MP, NB_MP, "SERIES1", Some("ORDER1")).await;
    assert!(
        matches!(series, IngestOutcome::Dispatched { process_id: id, .. } if id == process_id),
        "{series:?}"
    );
    let counter = receive(13022, NB_MP, OWN_MP, "COUNTER1", Some("SERIES1")).await;
    assert!(
        matches!(counter, IngestOutcome::Dispatched { process_id: id, .. } if id == process_id),
        "{counter:?}"
    );
    let unknown = receive(13022, OWN_MP, other, "WRONGPARTY", Some("ORDER1")).await;
    assert!(
        matches!(
            unknown,
            IngestOutcome::Skipped {
                reason: "process_not_found",
                ..
            }
        ),
        "{unknown:?}"
    );
    for (pid, from, to) in [(21037, OWN_MP, NB_MP), (21038, NB_MP, OWN_MP)] {
        let status = receive(pid, from, to, &format!("REPORT{pid}"), Some("SERIES1")).await;
        assert!(
            matches!(status, IngestOutcome::Dispatched { process_id: id, .. } if id == process_id),
            "{status:?}"
        );
    }
    let other_series = receive(13022, OWN_MP, NB_MP, "SECOND", Some("ORDER2")).await;
    assert!(
        matches!(other_series, IngestOutcome::Dispatched { process_id: id, .. } if id != process_id)
    );
    let IngestOutcome::Dispatched {
        process_id: other_id,
        ..
    } = other_series
    else {
        unreachable!()
    };
    let tenant = TenantId::from_tenant(OWN_MP);
    let streams = [
        StreamId::for_process(tenant, &process_id),
        StreamId::for_process(tenant, &other_id),
    ];
    let mut before = Vec::new();
    for stream in &streams {
        before.push(store.load(stream).await.unwrap());
    }
    let mixed = redispatch_wire(21038, NB_MP, OWN_MP, "MIXED", &["SERIES1", "SECOND"]);
    let mixed = dispatcher
        .dispatch(
            &edi_energy::parse(mixed.as_bytes()).unwrap(),
            WORKFLOW_NAME,
            21038,
            time::OffsetDateTime::now_utc(),
        )
        .await
        .unwrap();
    assert!(
        matches!(
            mixed,
            IngestOutcome::Skipped {
                reason: "ambiguous_market_reference",
                ..
            }
        ),
        "{mixed:?}"
    );
    assert_eq!(
        mixed.coverage_gap(),
        Some((WORKFLOW_NAME, "ambiguous_market_reference"))
    );
    // A crossed report changes neither original and leaves its BGM available for correction.
    for (stream, history) in streams.iter().zip(&before) {
        let after = store.load(stream).await.unwrap();
        assert_eq!(after.len(), history.len());
        assert!(
            after
                .iter()
                .zip(history)
                .all(|(after, before)| after.event_id == before.event_id)
        );
    }
    let corrected = receive(21038, NB_MP, OWN_MP, "MIXED", Some("SERIES1")).await;
    assert!(
        matches!(corrected, IngestOutcome::Dispatched { process_id: id, .. } if id == process_id),
        "{corrected:?}"
    );
    let reassigned = receive(13022, OWN_MP, NB_MP, "SERIES1", Some("ORDER2")).await;
    assert!(
        matches!(
            reassigned,
            IngestOutcome::Skipped {
                reason: "ambiguous_market_reference",
                ..
            }
        ),
        "{reassigned:?}"
    );
    let reference_free = receive(13022, NB_MP, OWN_MP, "ORDER1", None).await;
    assert!(
        matches!(reference_free, IngestOutcome::Spawned { .. }),
        "{reference_free:?}"
    );
    let ambiguous = receive(13022, OWN_MP, NB_MP, "SERIES2", Some("ORDER1")).await;
    assert!(
        matches!(
            ambiguous,
            IngestOutcome::Skipped {
                reason: "ambiguous_market_reference",
                ..
            }
        ),
        "{ambiguous:?}"
    );
    let incomplete = receive(21037, OWN_MP, NB_MP, "INCOMPLETE", None).await;
    assert!(
        matches!(
            incomplete,
            IngestOutcome::Skipped {
                reason: "refused_at_door",
                ..
            }
        ),
        "{incomplete:?}"
    );
}

#[tokio::test]
async fn redispatch_checks_each_status_before_recording_the_assessment() {
    use mako_engine::{event_store::EventStore, ids::StreamId};
    use mako_redispatch::aktivierung::WORKFLOW_NAME;
    let (store, dispatcher) = store_and_dispatcher().await;
    let dispatch = async |wire: String, pid| {
        let msg = edi_energy::parse(wire.as_bytes()).unwrap();
        dispatcher
            .dispatch(&msg, WORKFLOW_NAME, pid, time::OffsetDateTime::now_utc())
            .await
            .unwrap()
    };
    let original = dispatch(redispatch_wire(13022, OWN_MP, NB_MP, "SERIES", &[]), 13022).await;
    let IngestOutcome::Spawned { process_id, .. } = original else {
        panic!("{original:?}")
    };
    let stream = StreamId::for_process(TenantId::from_tenant(OWN_MP), &process_id);
    for (pid, from, to, original_sts, valid_sts) in [
        (
            21037,
            NB_MP,
            OWN_MP,
            "Z27+Z30+A01:E_0902",
            "Z29+Z30+A05:E_0901",
        ),
        (
            21038,
            OWN_MP,
            NB_MP,
            "Z27+Z30+A01:E_0900",
            "Z29+Z30+A05:E_0903",
        ),
    ] {
        let wire = redispatch_wire(
            pid,
            from,
            to,
            &format!("REPORT{pid}"),
            &["SERIES", "SERIES"],
        );
        let valid = wire.replacen(original_sts, valid_sts, 1);
        let before = store.load(&stream).await.unwrap().len();
        let before_review = store.list_dead_letters(20).await.unwrap().len();
        let unknown = wire.replacen("ACW:SERIES", "ACW:UNKNOWN", 1);
        let wrong_party = redispatch_wire(
            pid,
            from,
            "9900000000010",
            &format!("REPORT{pid}"),
            &["SERIES"],
        );
        for unmatched in [unknown, wrong_party] {
            let outcome = dispatch(unmatched, pid).await;
            assert!(
                matches!(
                    outcome,
                    IngestOutcome::Skipped {
                        reason: "process_not_found",
                        ..
                    }
                ),
                "{pid}: {outcome:?}"
            );
        }
        let reviews = store.list_dead_letters(20).await.unwrap();
        assert_eq!(reviews.len(), before_review + 2);
        assert!(
            reviews
                .iter()
                .take(2)
                .all(|r| r.reason_code.as_deref() == Some("process_not_found"))
        );
        let counter_only = wire.replacen("ACW:SERIES", "ACE:SERIES", 1);
        let duplicate = wire.replacen("RFF+ACW:SERIES'", "RFF+ACW:SERIES'RFF+ACW:SERIES'", 1);
        let conflicting = valid
            .replace("CNI+2'", "")
            .replacen("ACW:SERIES", "ACW:DIFFERENT", 1);
        for malformed in [counter_only, duplicate, conflicting] {
            let outcome = dispatch(redispatch_segment_count(&malformed), pid).await;
            assert!(
                matches!(
                    outcome,
                    IngestOutcome::Skipped {
                        reason: "refused_at_door" | "no_correlation_key",
                        ..
                    }
                ),
                "{pid}: {outcome:?}"
            );
        }
        for invalid in [valid.replace("A05:", "A01:"), wire.replace("A01:", "A99:")] {
            let refused = dispatch(invalid, pid).await;
            assert_eq!(
                refused.coverage_gap(),
                Some((WORKFLOW_NAME, "invalid_redispatch_assessment"))
            );
        }
        assert_eq!(store.load(&stream).await.unwrap().len(), before);
        let accepted = dispatch(valid.clone(), pid).await;
        assert!(
            matches!(accepted, IngestOutcome::Dispatched { process_id: id, .. } if id == process_id),
            "{pid}: {accepted:?}"
        );
        let after = store.load(&stream).await.unwrap().len();
        assert_eq!(after, before + 1);
        let original_unh = valid
            .split("UNH+")
            .nth(1)
            .unwrap()
            .split('+')
            .next()
            .unwrap();
        let replay_wire = valid
            .replace(&format!("UNH+{original_unh}+"), "UNH+REDLV+")
            .replace(&format!("+{original_unh}'UNZ+"), "+REDLV'UNZ+");
        let replay = dispatch(replay_wire, pid).await;
        assert!(
            matches!(replay, IngestOutcome::Dispatched { process_id: id, .. } if id == process_id),
            "{pid}: {replay:?}"
        );
        assert_eq!(store.load(&stream).await.unwrap().len(), after);
        let component_status = if pid == 21037 {
            "Z28+Z30+A01:E_0902"
        } else {
            "Z30+Z30+A05:E_0903"
        };
        let component = redispatch_wire(pid, from, to, "COMPONENT", &["SERIES"])
            .replace(original_sts, component_status);
        let outcome = dispatch(component, pid).await;
        assert!(
            matches!(outcome, IngestOutcome::Dispatched { process_id: id, .. } if id == process_id),
            "{pid}: {outcome:?}"
        );
    }
}

/// MSCONS AHB 3.2 ch. 6 `[530]` and GPKE Teil 2 ch. 3.2.1, pp. 82–84.
#[tokio::test]
async fn the_annual_readings_report_names_the_network_billing_data_for_its_malo() {
    let (_, dispatcher) = store_and_dispatcher().await;
    let original = skeleton_between(55218, NB_MP, OWN_MP);
    let edi_energy::AnyMessage::Utilmd(change) = edi_energy::parse(original.as_bytes()).unwrap()
    else {
        unreachable!()
    };
    let point = change.transactions()[0]
        .locations
        .iter()
        .find(|l| l.qualifier == "Z16")
        .unwrap()
        .location_id
        .as_deref()
        .unwrap();
    let ide = change.transactions()[0].vorgangsnummer().unwrap();
    let wire = set_element(
        &set_element(&skeleton_between(13015, NB_MP, OWN_MP), "LOC+172+", point),
        "RFF+AGI:",
        ide,
    );
    let deliver = async |raw: &str, pid: u32, workflow: &str| {
        let msg = edi_energy::parse(raw.as_bytes()).unwrap();
        dispatcher
            .dispatch(&msg, workflow, pid, time::OffsetDateTime::now_utc())
            .await
            .unwrap()
    };
    assert!(matches!(
        deliver(&wire, 13015, "gpke-messwerte").await,
        IngestOutcome::Skipped { .. }
    ));
    assert!(matches!(
        deliver(&original, 55218, "gpke-stammdatenaenderung").await,
        IngestOutcome::Spawned { .. }
    ));
    for wrong in [
        wire.replace(ide, "UNISSUED"),
        wire.replace(point, "51238696012"),
        wire.replace(NB_MP, "9900000000010"),
    ] {
        assert!(matches!(
            deliver(&wrong, 13015, "gpke-messwerte").await,
            IngestOutcome::Skipped { .. }
        ));
    }
    let outcome = deliver(&wire, 13015, "gpke-messwerte").await;
    assert!(
        matches!(outcome, IngestOutcome::Spawned { .. }),
        "{outcome:?}"
    );
    assert!(matches!(
        deliver(&wire, 13015, "gpke-messwerte").await,
        IngestOutcome::Skipped { .. }
    ));
}
