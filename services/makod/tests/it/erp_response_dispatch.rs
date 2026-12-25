//! ERP decisions dispatch to the workflow for the configured Marktrolle and original application.
//! The authenticated replay test reopens the persisted SlateDB store after the HTTP cache expires.

use mako_engine::deadline::DeadlineStore as _;
use mako_engine::event_store::EventStore as _;
use mako_engine::process::RunOptions;
use std::sync::Arc;

use mako_engine::registry::ProcessRegistry as _;
use mako_engine::{
    ids::TenantId,
    process::Process,
    types::{MaLo, MarktpartnerCode, Pruefidentifikator},
    version::WorkflowId,
};
use mako_gpke::{
    GpkeLfAnmeldungWorkflow, GpkeSupplierChangeWorkflow, LfAnmeldungState, SupplierChangeCommand,
    SupplierChangeState,
};

// ── Test helpers ──────────────────────────────────────────────────────────────

/// Build a minimal `CommandsApiState` backed by an in-memory SlateDB store.
///
/// Cedar keys are omitted — dispatch tests call `dispatch_command` directly,
/// bypassing the HTTP auth layer.
async fn make_state(marktrollen: &[&str]) -> makod::commands_api::CommandsApiState {
    let store = mako_engine::store_slatedb::SlateDbStore::open_in_memory()
        .await
        .expect("open in-memory SlateDB");
    let mut state = state_over(store, marktrollen);
    state.marktd_client = Some(Arc::new(crate::support::stub_marktd(None).await));
    state
}

pub(super) fn state_over(
    store: mako_engine::store_slatedb::SlateDbStore,
    marktrollen: &[&str],
) -> makod::commands_api::CommandsApiState {
    use makod::{
        cedar_authz::{CedarAuthorizer, DefaultPolicy},
        commands_api::CommandsApiState,
        malo_cache::{MaloIdentResultCache, SlateDbMaloCache},
    };
    let cedar = Arc::new(
        CedarAuthorizer::new(vec![], None, None, None, DefaultPolicy::PermitAll)
            .expect("cedar build"),
    );
    CommandsApiState {
        tenant_id: TenantId::from_tenant("9900357000004"),
        tenant: "stadtwerke-test".to_owned(),
        parties: crate::support::single_party("9900357000004"),
        configured_marktrollen: marktrollen.iter().map(|s| s.to_uppercase()).collect(),
        max_body_bytes: 1_048_576,
        snapshot_interval: 100,
        cedar,
        snapshot_store: store.as_snapshot_store(),
        malo_cache: Arc::new(SlateDbMaloCache::new(
            store.clone(),
            TenantId::from_tenant("9900357000004"),
        )),
        maloid_result_cache: MaloIdentResultCache::new(store.clone()),
        store: Arc::new(store),
        marktd_client: None, // Konfigurationsprodukt guard disabled in unit tests
    }
}

/// Spawn a `GpkeSupplierChangeWorkflow` process (NB side), execute
/// `ReceiveUtilmd`, and register it under `malo_id` in the process registry.
///
/// This mirrors what the ingest dispatcher does when a UTILMD 55001 arrives.
/// Returns the spawned `ProcessId`.
pub(super) async fn spawn_supplier_change(
    store: &mako_engine::store_slatedb::SlateDbStore,
    tenant_id: TenantId,
    malo_id: &str,
    pid: u32,
) -> mako_engine::ids::ProcessId {
    spawn_supplier_change_on(store, tenant_id, malo_id, pid, "4012345000023", "20261001").await
}

async fn spawn_supplier_change_on(
    store: &mako_engine::store_slatedb::SlateDbStore,
    tenant_id: TenantId,
    malo_id: &str,
    pid: u32,
    supplier: &str,
    start: &str,
) -> mako_engine::ids::ProcessId {
    let workflow_id = WorkflowId::new("gpke-supplier-change", "FV2025-10-01");
    let process = Process::<
        GpkeSupplierChangeWorkflow,
        Arc<mako_engine::store_slatedb::SlateDbStore>,
    >::new(Arc::new(store.clone()), tenant_id, workflow_id.clone());
    let process_id = process.process_id();

    process
        .run(
            SupplierChangeCommand::ReceiveUtilmd {
                pid: Pruefidentifikator::new(pid).unwrap(),
                sender: MarktpartnerCode::new(supplier),
                receiver: MarktpartnerCode::new("9900357000004"),
                location_id: MaLo::new(malo_id),
                document_date: "20260701".into(),
                fixed_term: None,
                process_date: start.into(),
                transaktionsgrund: None,
                transaktionsgrund_ergaenzung: (pid == 55_077).then(|| "ZW0".into()),
                veraeusserungsform: None,
                tranchengroesse_prozent: None,
                vorgangsnummer: Some("VG-ANMELDUNG".into()),
                produktpaket_id: Some("1".to_owned()),
                kunde_name: None,
                kunde_namensformat: None,
                message_ref: mako_engine::types::MessageRef::new("MSG-001"),
                bilanzierungsgebiet: None,
                bilanzkreis: None,
                bilanzierungsmethode: None,
                fallgruppe: None,
                validation_passed: true,
                validation_errors: vec![],
            },
            RunOptions::system().received_at(time::macros::datetime!(2026-09-22 07:00 UTC)),
        )
        .await
        .expect("spawn_supplier_change: ReceiveUtilmd");

    let identity = mako_engine::ids::ProcessIdentity::new(process_id, tenant_id, workflow_id);
    store
        .as_process_registry()
        .register_correlated(tenant_id, malo_id, process_id, identity)
        .await
        .expect("spawn_supplier_change: register_correlated");

    process_id
}

/// Spawn a `GpkeLfAnmeldungWorkflow` process using the in-memory stores and
/// return `(state_after_initiate, identity)` so we can verify registry lookups.
pub(super) async fn initiate_lf_anmeldung(
    store: &mako_engine::store_slatedb::SlateDbStore,
    tenant_id: TenantId,
    malo_id: &str,
    pid: u32,
) -> mako_engine::ids::ProcessId {
    use mako_engine::process::Process;

    let workflow_id = WorkflowId::new("gpke-lf-anmeldung", "FV2025-10-01");
    let process =
        Process::<GpkeLfAnmeldungWorkflow, Arc<mako_engine::store_slatedb::SlateDbStore>>::new(
            Arc::new(store.clone()),
            tenant_id,
            workflow_id,
        );
    let process_id = process.process_id();
    let cmd = mako_gpke::LfAnmeldungCommand::InitiateAnmeldung {
        vorgangsnummer: "SUPPLIER-TX".to_owned(),
        transaktionsgrund_ergaenzung: Some("ZW4".to_owned()),
        tranchengroesse: None,
        pid: Pruefidentifikator::new(pid).unwrap(),
        sender: MarktpartnerCode::new("4012345000023"),
        receiver: MarktpartnerCode::new("9900357000004"),
        location_id: MaLo::new(malo_id),
        process_date: "2026-10-01".into(),
        transaktionsgrund: Some("E03".to_owned()),
        bilanzkreis: Some("11XBK-LF-------9".to_owned()),
        kundendaten: Some(Box::new(mako_gpke::lf_anmeldung::Kundendaten {
            haushaltskunde: true,
            enfg_grundlage: "ZG1".to_owned(),
            enfg_grund: None,
            stammdaten: mako_engine::payload::Stammdaten::default(),
        })),
        produktpaket: None,
    };
    process
        .run(cmd, RunOptions::system())
        .await
        .expect("initiate_lf_anmeldung: execute");
    process_id
}

// ── Tests ─────────────────────────────────────────────────────────────────────

/// After `anmelden`, the process must be registered under `malo_id` in the
/// process registry correlated index.
#[tokio::test]
async fn anmelden_registers_under_malo_id() {
    let store = mako_engine::store_slatedb::SlateDbStore::open_in_memory()
        .await
        .expect("open in-memory SlateDB");
    let tenant_id = TenantId::from_tenant("9900357000004");
    let malo_id = "51238696781";

    let process_id = initiate_lf_anmeldung(&store, tenant_id, malo_id, 55001).await;

    // Register manually (simulating what dispatch_lf_anmeldung does):
    let identity = mako_engine::ids::ProcessIdentity::new(
        process_id,
        tenant_id,
        WorkflowId::new("gpke-lf-anmeldung", "FV2025-10-01"),
    );
    store
        .as_process_registry()
        .register_correlated(tenant_id, malo_id, process_id, identity)
        .await
        .expect("register_correlated");

    // Verify lookup returns the registered identity.
    let found = store
        .as_process_registry()
        .lookup_correlated(tenant_id, malo_id)
        .await
        .expect("lookup_correlated");

    assert_eq!(found.len(), 1, "exactly one process must be registered");
    assert_eq!(found[0].process_id, process_id);
    assert_eq!(found[0].workflow_id.name.as_ref(), "gpke-lf-anmeldung");
}

/// Looking up a `malo_id` that was never registered returns an empty list.
#[tokio::test]
async fn lookup_unknown_malo_returns_empty() {
    let store = mako_engine::store_slatedb::SlateDbStore::open_in_memory()
        .await
        .expect("open in-memory SlateDB");
    let tenant_id = TenantId::from_tenant("9900357000004");

    let found = store
        .as_process_registry()
        .lookup_correlated(tenant_id, "99999999044")
        .await
        .expect("lookup_correlated");

    assert!(found.is_empty(), "unknown malo_id must return empty list");
}

/// After `HandleAntwort { accepted: true }`, the process transitions to `Active`.
#[tokio::test]
async fn handle_antwort_accepted_transitions_to_active() {
    use mako_engine::process::Process;

    let store_inner = mako_engine::event_store::InMemoryEventStore::new();
    let tenant_id = TenantId::from_tenant("9900357000004");
    let malo_id = "51238696781";

    let process = Process::<GpkeLfAnmeldungWorkflow, _>::new(
        store_inner.clone(),
        tenant_id,
        WorkflowId::new("gpke-lf-anmeldung", "FV2025-10-01"),
    );

    // Initiate.
    process
        .run(
            mako_gpke::LfAnmeldungCommand::InitiateAnmeldung {
                vorgangsnummer: "SUPPLIER-TX".to_owned(),
                transaktionsgrund_ergaenzung: Some("ZW4".to_owned()),
                tranchengroesse: None,
                pid: Pruefidentifikator::new(55001).unwrap(),
                sender: MarktpartnerCode::new("4012345000023"),
                receiver: MarktpartnerCode::new("9900357000004"),
                location_id: MaLo::new(malo_id),
                process_date: "2026-10-01".into(),
                transaktionsgrund: Some("E03".to_owned()),
                bilanzkreis: Some("11XBK-LF-------9".to_owned()),
                kundendaten: Some(Box::new(mako_gpke::lf_anmeldung::Kundendaten {
                    haushaltskunde: true,
                    enfg_grundlage: "ZG1".to_owned(),
                    enfg_grund: None,
                    stammdaten: mako_engine::payload::Stammdaten::default(),
                })),
                produktpaket: None,
            },
            RunOptions::system(),
        )
        .await
        .expect("InitiateAnmeldung");

    assert!(matches!(
        process.state().await.unwrap(),
        LfAnmeldungState::Pending(_)
    ));

    // Dispatch NB acceptance.
    process
        .run(
            mako_gpke::LfAnmeldungCommand::HandleAntwort {
                response_pid: Pruefidentifikator::new(55002).unwrap(), // Bestätigung Anmeldung
                accepted: true,
                reason: None,
                response_ref: mako_engine::types::MessageRef::new("REF-001"),
                antwort: None,
            },
            RunOptions::system(),
        )
        .await
        .expect("HandleAntwort accepted");

    assert!(matches!(
        process.state().await.unwrap(),
        LfAnmeldungState::Active(_)
    ));
}

/// After `HandleAntwort { accepted: false }`, the process transitions to `Rejected`.
#[tokio::test]
async fn handle_antwort_rejected_transitions_to_rejected() {
    use mako_engine::process::Process;

    let store_inner = mako_engine::event_store::InMemoryEventStore::new();
    let tenant_id = TenantId::from_tenant("9900357000004");
    let malo_id = "51238696781";

    let process = Process::<GpkeLfAnmeldungWorkflow, _>::new(
        store_inner.clone(),
        tenant_id,
        WorkflowId::new("gpke-lf-anmeldung", "FV2025-10-01"),
    );

    process
        .run(
            mako_gpke::LfAnmeldungCommand::InitiateAnmeldung {
                vorgangsnummer: "SUPPLIER-TX".to_owned(),
                transaktionsgrund_ergaenzung: Some("ZW4".to_owned()),
                tranchengroesse: None,
                pid: Pruefidentifikator::new(55001).unwrap(),
                sender: MarktpartnerCode::new("4012345000023"),
                receiver: MarktpartnerCode::new("9900357000004"),
                location_id: MaLo::new(malo_id),
                process_date: "2026-10-01".into(),
                transaktionsgrund: Some("E03".to_owned()),
                bilanzkreis: Some("11XBK-LF-------9".to_owned()),
                kundendaten: Some(Box::new(mako_gpke::lf_anmeldung::Kundendaten {
                    haushaltskunde: true,
                    enfg_grundlage: "ZG1".to_owned(),
                    enfg_grund: None,
                    stammdaten: mako_engine::payload::Stammdaten::default(),
                })),
                produktpaket: None,
            },
            RunOptions::system(),
        )
        .await
        .unwrap();

    process
        .run(
            mako_gpke::LfAnmeldungCommand::HandleAntwort {
                response_pid: Pruefidentifikator::new(55003).unwrap(), // Ablehnung Anmeldung
                accepted: false,
                reason: Some("Ablehnungsgrund: ungültige Marktlokation".into()),
                response_ref: mako_engine::types::MessageRef::new("REF-002"),
                antwort: None,
            },
            RunOptions::system(),
        )
        .await
        .unwrap();

    assert!(matches!(
        process.state().await.unwrap(),
        LfAnmeldungState::Rejected { .. }
    ));
}

/// `register_correlated` is idempotent: registering the same process twice
/// does not create duplicate entries (last write wins per key).
#[tokio::test]
async fn register_correlated_is_idempotent() {
    let store = mako_engine::store_slatedb::SlateDbStore::open_in_memory()
        .await
        .expect("open in-memory SlateDB");
    let tenant_id = TenantId::from_tenant("9900357000004");
    let malo_id = "51238696781";

    let process_id = mako_engine::ids::ProcessId::new();
    let identity = mako_engine::ids::ProcessIdentity::new(
        process_id,
        tenant_id,
        WorkflowId::new("gpke-lf-anmeldung", "FV2025-10-01"),
    );

    // Register twice.
    store
        .as_process_registry()
        .register_correlated(tenant_id, malo_id, process_id, identity.clone())
        .await
        .unwrap();
    store
        .as_process_registry()
        .register_correlated(tenant_id, malo_id, process_id, identity)
        .await
        .unwrap();

    let found = store
        .as_process_registry()
        .lookup_correlated(tenant_id, malo_id)
        .await
        .unwrap();

    // Idempotent: exactly one entry after two registrations of the same process.
    assert_eq!(
        found.len(),
        1,
        "duplicate registration must not create two entries"
    );
}

// ── NB-side dispatch tests ──
//
// `gpke.lieferbeginn.bestaetigen` and the other three NB commands must route to
// `dispatch_supplier_change_antwort` → `GpkeSupplierChangeWorkflow`. Routing
// them to `dispatch_lf_antwort` → `GpkeLfAnmeldungWorkflow` returns
// `ProcessNotFound` in a pure NB deployment, where that workflow does not exist
// for the MaLo.

/// `gpke.lieferbeginn.bestaetigen` must dispatch `SendAntwort { accepted: true }`
/// into `GpkeSupplierChangeWorkflow` and return `Dispatched`.
#[tokio::test]
async fn nb_lieferbeginn_bestaetigen_dispatches_to_supplier_change_workflow() {
    let state = make_state(&["NB"]).await;
    let tenant_id = state.tenant_id;
    let malo_id = "51238696012";

    // Simulate ingest dispatcher: spawn GpkeSupplierChangeWorkflow for this MaLo.
    let process_id = spawn_supplier_change(&state.store, tenant_id, malo_id, 55001).await;

    let mut payload = serde_json::json!({
        "malo_id": malo_id,
        "antwort_code": "A51",
        "antwort_codeliste": "E_0623",
        "process_id": mako_engine::ids::ProcessId::new(),
    });
    assert!(matches!(
        makod::commands_api::dispatch_command(
            &state,
            mako_engine::envelope::Akteur::System,
            "gpke.lieferbeginn.bestaetigen",
            &payload,
        )
        .await,
        Err(makod::commands_api::DispatchError::ProcessNotFound { .. })
    ));
    spawn_supplier_change(&state.store, tenant_id, malo_id, 55001).await;
    payload["process_id"] = serde_json::json!(process_id);
    let approved = mako_engine::envelope::Akteur::Freigabe {
        principal: "operator".into(),
        dienst: "processd".into(),
        unveraendert: true,
        vorschlag: mako_engine::envelope::Vorschlag::Regel {
            name: "test-rule".into(),
        },
    };
    let outcome = makod::commands_api::dispatch_command(
        &state,
        approved.clone(),
        "gpke.lieferbeginn.bestaetigen",
        &payload,
    )
    .await
    .expect("bestaetigen must succeed");

    assert!(
        matches!(outcome, makod::commands_api::DispatchOutcome::Dispatched { process_id: pid } if pid == process_id),
        "bestaetigen must return Dispatched with the spawned process_id; got: {outcome:?}"
    );

    use mako_engine::event_store::EventStore as _;
    let stream = mako_engine::ids::StreamId::for_process(tenant_id, &process_id);
    let before = state.store.load(&stream).await.unwrap().len();
    let command = "gpke.lieferbeginn.bestaetigen";
    // Direct dispatch bypasses the expiring HTTP idempotency cache.
    assert!(
        makod::commands_api::dispatch_command(&state, approved.clone(), command, &payload)
            .await
            .is_ok()
    );
    let mut changed = payload.clone();
    changed["lfa_lieferende"] = serde_json::json!("20261016");
    assert!(
        makod::commands_api::dispatch_command(&state, approved.clone(), command, &changed)
            .await
            .is_err()
    );
    let mut other = approved;
    if let mako_engine::envelope::Akteur::Freigabe { principal, .. } = &mut other {
        *principal = "other-operator".into();
    }
    assert!(
        makod::commands_api::dispatch_command(&state, other, command, &payload)
            .await
            .is_err()
    );
    assert_eq!(state.store.load(&stream).await.unwrap().len(), before);

    // The NB workflow must now be in AntwortGesendet state.
    let process = Process::<
        GpkeSupplierChangeWorkflow,
        Arc<mako_engine::store_slatedb::SlateDbStore>,
    >::from_identity(
        Arc::clone(&state.store),
        mako_engine::ids::ProcessIdentity::new(
            process_id,
            tenant_id,
            WorkflowId::new("gpke-supplier-change", "FV2025-10-01"),
        ),
    );
    let final_state = process.state().await.unwrap();
    assert!(
        matches!(final_state, SupplierChangeState::AntwortGesendet { .. }),
        "GpkeSupplierChangeWorkflow must be AntwortGesendet after bestaetigen; got: {final_state:?}"
    );
}

/// An expired response cache leaves the committed operator decision on its original parent.
#[tokio::test]
async fn a_held_confirmation_survives_http_cache_expiry_and_store_reopen() {
    use axum::{Router, body::Body, http::Request};
    use http_body_util::BodyExt as _;
    use mako_engine::{
        event_store::EventStore as _, ids::StreamId, outbox::OutboxStore as _,
        store_slatedb::SlateDbStore,
    };
    use makod::cedar_authz::{CedarAuthorizer, DefaultPolicy, NamedKey};
    use serde_json::{Value, json};
    use tower::ServiceExt as _;

    let dir = tempfile::tempdir().unwrap();
    let open = async || {
        let store = SlateDbStore::open_local(dir.path()).await.unwrap();
        let mut state = state_over(store, &["NB"]);
        state.marktd_client = Some(Arc::new(crate::support::stub_marktd(None).await));
        let processd = NamedKey {
            name: "processd".into(),
            token: secrecy::SecretString::new("test-processd".into()),
        };
        let delegation = r#"permit(principal == MaKo::Principal::"processd", action == MaKo::Action::"ActOnBehalf", resource);"#;
        state.cedar = Arc::new(
            CedarAuthorizer::new(
                vec![processd],
                Some(delegation.into()),
                None,
                None,
                DefaultPolicy::PermitAll,
            )
            .unwrap(),
        );
        Arc::new(state)
    };
    let state = open().await;
    let malo = "51238696012";
    let parent = spawn_supplier_change(&state.store, state.tenant_id, malo, 55001).await;
    let stream = StreamId::for_process(state.tenant_id, &parent);
    let request = |principal: &str| {
        let key = format!("processd-queue-approve-{parent}");
        let actor = json!({
            "principal": principal,
            "vorschlag": { "art": "regel", "name": "Lieferbeginn" },
            "unveraendert": true
        });
        let command = json!({
            "command": "gpke.lieferbeginn.bestaetigen",
            "marktrolle": "NB",
            "payload": {
                "malo_id": malo, "process_id": parent,
                "antwort_code": "A51", "antwort_codeliste": "E_0623"
            }
        });
        Request::post("/api/v1/commands")
            .header("content-type", "application/json")
            .header("authorization", "Bearer test-processd")
            .header("idempotency-key", key)
            .header("Mako-Akteur", actor.to_string())
            .body(Body::from(command.to_string()))
            .unwrap()
    };
    let accepted = async |state: &Arc<makod::commands_api::CommandsApiState>| {
        let app: Router = makod::commands_api::routes(state.clone()).into();
        let response = app.oneshot(request("operator")).await.unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(status, 202, "{body}");
        assert_eq!(body["process_id"], json!(parent));
        body
    };
    let original = accepted(&state).await;
    let count = state.store.load(&stream).await.unwrap().len();
    let queued = state.store.len().await.unwrap();
    let purge_after_expiry = async |state: &makod::commands_api::CommandsApiState| {
        assert_eq!(
            makod::commands_api::idempotency::purge_expired(
                &state.store,
                time::OffsetDateTime::now_utc() + time::Duration::days(2)
            )
            .await
            .unwrap(),
            1
        );
    };
    purge_after_expiry(&state).await;
    state.store.close().await.unwrap();
    drop(state);
    let state = open().await;
    // A changed actor cannot adopt the answer even when there is no HTTP cache entry.
    let app: Router = makod::commands_api::routes(state.clone()).into();
    let refused = app.oneshot(request("another-operator")).await.unwrap();
    assert_eq!(refused.status(), 409);
    let fault: Value =
        serde_json::from_slice(&refused.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(fault["code"], "invalid_state");
    assert_eq!(accepted(&state).await, original);
    assert_eq!(state.store.load(&stream).await.unwrap().len(), count);
    assert_eq!(state.store.len().await.unwrap(), queued);

    let identity = state
        .store
        .as_process_registry()
        .lookup_correlated(state.tenant_id, malo)
        .await
        .unwrap()
        .into_iter()
        .find(|p| p.process_id == parent)
        .unwrap();
    Process::<GpkeSupplierChangeWorkflow, _>::from_identity(state.store.clone(), identity)
        .run(SupplierChangeCommand::Activate, RunOptions::system())
        .await
        .unwrap();
    purge_after_expiry(&state).await;
    assert_eq!(accepted(&state).await, original);
    assert_eq!(state.store.load(&stream).await.unwrap().len(), count + 1);
    assert_eq!(state.store.len().await.unwrap(), queued);
    state.store.close().await.unwrap();
}

/// fristen-and-deadlines/SR-025 · SR-030 — GPKE Teil 2 chapter 2.1.2 step 10, pp. 23–24.
#[tokio::test]
async fn the_linked_beendigung_requires_its_confirmed_application_and_end_date() {
    use mako_engine::{envelope::Akteur, ids::ProcessIdentity};
    use makod::commands_api::{DispatchOutcome, dispatch_command};
    let mut state = make_state(&["NB"]).await;
    let malo = "51238696012";
    let established = spawn_supplier_change_on(
        &state.store,
        state.tenant_id,
        malo,
        55_001,
        "9900001000002",
        "20261107",
    )
    .await;
    dispatch_command(&state, Akteur::System, "gpke.lieferbeginn.bestaetigen", &serde_json::json!({
        "malo_id": malo, "process_id":established, "antwort_code":"A51","antwort_codeliste":"E_0623"
    })).await.unwrap();
    let dated_supply = async |writer| {
        Arc::new(crate::support::stub_marktd_with_supply(None, "9900357000004", vec![
        serde_json::json!({"lf_mp_id":"9900001000002","tranche_id":null,"prozent":"100","status":"Aktiv","zuordnungsbeginn":"2026-11-07","process_id":writer})
    ]).await)
    };
    state.marktd_client = Some(dated_supply(established).await);
    let parent = spawn_supplier_change(&state.store, state.tenant_id, malo, 55001).await;
    let confirm = serde_json::json!({
        "malo_id":malo, "process_id":parent, "antwort_code":"A51", "antwort_codeliste":"E_0623",
    });
    let mut conflicting = confirm.clone();
    conflicting["lfa_lieferende"] = serde_json::json!("2026-09-30");
    let confirm_command = "gpke.lieferbeginn.bestaetigen";
    assert!(matches!(
        dispatch_command(&state, Akteur::System, confirm_command, &conflicting).await,
        Err(makod::commands_api::DispatchError::InvalidPayload(s)) if s.contains("requires the incumbent")
    ));
    let inquiry = serde_json::json!({
        "malo_id": malo, "anmeldung_process_id": parent, "anmeldung_vorgangsnummer": "VG-ANMELDUNG",
        "lfn_mp_id": "4012345000023", "lfa_mp_id": "9900001000002",
        "process_date":"2026-10-01", "transaktionsgrund":"E03", "transaktionsgrund_ergaenzung":"ZW4",
        "kunde_name":"Muster", "kunde_namensformat":"Z01", "anmeldung_eingang":"2026-09-22T07:00:00Z",
    });
    for missing in ["kunde_name", "kunde_namensformat"] {
        let mut incomplete = inquiry.clone();
        incomplete.as_object_mut().unwrap().remove(missing);
        assert!(
            dispatch_command(
                &state,
                Akteur::System,
                "gpke.beendigung-zuordnung.anfragen",
                &incomplete
            )
            .await
            .is_err()
        );
    }
    let DispatchOutcome::Spawned { process_id } = dispatch_command(
        &state,
        Akteur::System,
        "gpke.beendigung-zuordnung.anfragen",
        &inquiry,
    )
    .await
    .unwrap() else {
        panic!("expected an inquiry")
    };
    let identity = state
        .store
        .as_process_registry()
        .lookup_correlated(state.tenant_id, &format!("meldepflicht:{parent}"))
        .await
        .unwrap()
        .into_iter()
        .find(|i: &ProcessIdentity| i.process_id == process_id)
        .unwrap();
    assert!(matches!(
        dispatch_command(&state, Akteur::System, confirm_command, &confirm).await,
        Err(makod::commands_api::DispatchError::InvalidPayload(s)) if s.contains("has not released")
    ));
    Process::<mako_gpke::GpkeBeendigungZuordnungWorkflow, _>::from_identity(
        Arc::clone(&state.store),
        identity,
    )
    .run(
        mako_gpke::BeendigungZuordnungCommand::ReceiveAntwort {
            received_at: time::macros::datetime!(2026-09-22 07:00 UTC),
            response_pid: Pruefidentifikator::new(55_011).unwrap(),
            antwortcode: "A34".into(),
            zustimmung: true,
            grund: None,
            zuordnungsende: Some("20260923".into()),
        },
        RunOptions::system(),
    )
    .await
    .unwrap();
    let mut end = serde_json::json!({
        "malo_id":malo, "anmeldung_process_id":parent, "empfaenger_mp_id":"9900001000002",
        "process_date":"2026-10-01", "transaktionsgrund":"ZC8",
    });
    let command = "gpke.zuordnung.beenden";
    let err = dispatch_command(&state, Akteur::System, command, &end)
        .await
        .unwrap_err();
    assert!(
        matches!(&err, makod::commands_api::DispatchError::InvalidPayload(s) if s.contains("must be confirmed")),
        "{err:?}"
    );
    assert!(matches!(
        dispatch_command(&state, Akteur::System, confirm_command, &conflicting).await,
        Err(makod::commands_api::DispatchError::InvalidPayload(s)) if s.contains("effective end")
    ));
    dispatch_command(&state, Akteur::System, confirm_command, &confirm)
        .await
        .unwrap();
    let mut matching = confirm;
    matching["lfa_lieferende"] = serde_json::json!("2026-09-23");
    dispatch_command(&state, Akteur::System, confirm_command, &matching)
        .await
        .unwrap();
    end["process_date"] = serde_json::json!("2026-09-30");
    let err = dispatch_command(&state, Akteur::System, command, &end)
        .await
        .unwrap_err();
    assert!(
        matches!(&err, makod::commands_api::DispatchError::InvalidPayload(s) if s.contains("end date differs")),
        "{err:?}"
    );
    end["process_date"] = serde_json::json!("2026-09-23");
    use mako_engine::outbox::OutboxStore as _;
    let evidence =
        makod::as4_evidence::As4Evidence::new(state.store.as_ref().clone(), state.tenant_id);
    let queued = || async { state.store.pending_now(100).await.unwrap() };
    let before = queued().await;
    assert!(matches!(
        dispatch_command(&state, Akteur::System, command, &end).await,
        Err(makod::commands_api::DispatchError::ConfirmationReceiptPending)
    ));
    assert_eq!(queued().await.len(), before.len());
    let mut unlinked = end.clone();
    unlinked
        .as_object_mut()
        .unwrap()
        .remove("anmeldung_process_id");
    assert!(matches!(
        dispatch_command(&state, Akteur::System, command, &unlinked).await,
        Err(makod::commands_api::DispatchError::InvalidPayload(_))
    ));
    let confirmation = before
        .iter()
        .find(|m| {
            m.process_id == parent
                && m.message_type.as_ref() == "UTILMD"
                && m.payload["pid"] == 55_002
        })
        .unwrap();
    let read = async |state: &makod::commands_api::CommandsApiState,
                      id: mako_engine::ids::ProcessId,
                      token: &str| {
        use axum::{Router, body::Body, http::Request};
        use http_body_util::BodyExt as _;
        use tower::ServiceExt as _;
        let router: Router = makod::commands_api::routes(Arc::new(state.clone())).into();
        let response = router
            .oneshot(
                Request::get(format!("/api/v1/processes/{id}/lieferbeginn-receipts"))
                    .header("authorization", format!("Bearer {token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice::<serde_json::Value>(&bytes).unwrap(),
        )
    };
    use makod::cedar_authz::{CedarAuthorizer, DefaultPolicy, NamedKey};
    state.cedar = Arc::new(CedarAuthorizer::new(
        ["recipient-reader", "unrelated-reader", "processd"].into_iter().map(|name| NamedKey {
            name: name.into(), token: secrecy::SecretString::new(name.into())
        }).collect(),
        Some(r#"permit(principal == MaKo::Principal::"recipient-reader", action == MaKo::Action::"ReadProcess", resource)
                   when { context.workflow == "gpke-supplier-change" && context.rolle == "NB" };
            permit(principal == MaKo::Principal::"processd", action, resource);"#.into()),
        None, None, DefaultPolicy::Deny).unwrap());
    assert_eq!(read(&state, parent, "wrong-token").await.0, 401);
    assert_eq!(read(&state, parent, "unrelated-reader").await.0, 403);
    let mut other_tenant = state.clone();
    other_tenant.tenant = "other-tenant".into();
    other_tenant.tenant_id = TenantId::from_tenant(&other_tenant.tenant);
    assert_eq!(read(&other_tenant, parent, "recipient-reader").await.0, 404);
    let post_notice = async || {
        use axum::{Router, body::Body, http::Request};
        use http_body_util::BodyExt as _;
        use tower::ServiceExt as _;
        let router: Router = makod::commands_api::routes(Arc::new(state.clone())).into();
        let resp = router
            .oneshot(
                Request::post("/api/v1/commands")
                    .header("content-type", "application/json")
                    .header("authorization", "Bearer processd")
                    .header("idempotency-key", "linked-55037")
                    .body(Body::from(
                        serde_json::json!({"command":command,"marktrolle":"NB","payload":end})
                            .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = resp.status();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice::<serde_json::Value>(&bytes).unwrap(),
        )
    };
    let cancel = serde_json::json!({"malo_id":malo,"anmeldung_process_id":parent});
    assert!(matches!(
        dispatch_command(&state, Akteur::System, "gpke.zuordnung.aufheben", &cancel).await,
        Err(makod::commands_api::DispatchError::ConfirmationReceiptPending)
    ));
    let (status, hold) = post_notice().await;
    assert_eq!(status, 412, "{hold}");
    assert_eq!(hold["code"], "confirmation_receipt_pending");
    let (status, waiting) = read(&state, parent, "recipient-reader").await;
    assert_eq!(status, 200, "{waiting}");
    assert_eq!(
        waiting,
        serde_json::json!({"confirmation":null, "supplier_notice":null})
    );
    // A second confirmed application on the same MaLo has its own recipient receipt.
    let mut other_state = state.clone();
    other_state.marktd_client = Some(dated_supply(parent).await);
    let other_parent = spawn_supplier_change(&state.store, state.tenant_id, malo, 55_077).await;
    dispatch_command(&other_state, Akteur::System, "gpke.lieferbeginn.bestaetigen", &serde_json::json!({
        "malo_id":malo, "process_id":other_parent, "antwort_code":"A58", "antwort_codeliste":"E_0623",
    })).await.unwrap();
    let other = state
        .store
        .pending_now(100)
        .await
        .unwrap()
        .into_iter()
        .find(|m| {
            m.process_id == other_parent
                && m.message_type.as_ref() == "UTILMD"
                && m.payload["pid"] == 55_078
        })
        .unwrap();
    crate::as4_security::deliver_with_receipt(&state.store, &other, &state.parties).await;
    let (status, other_legs) = read(&state, other_parent, "recipient-reader").await;
    assert_eq!(status, 200);
    assert_eq!(other_legs["confirmation"]["pid"], 55_078);
    assert_eq!(other_legs["confirmation"]["kind"], "signed_as4");
    let other_stream = mako_engine::ids::StreamId::for_process(state.tenant_id, &other_parent);
    let deadline = state
        .store
        .as_deadline_store()
        .for_stream(&other_stream)
        .await
        .unwrap()
        .into_iter()
        .find(|d| d.label() == mako_gpke::wechselprozesse::AUFHEBUNG_LABEL)
        .expect("55077 opens its LFZ deadline");
    let process = Process::<GpkeSupplierChangeWorkflow, _>::from_identity(
        Arc::clone(&state.store),
        ProcessIdentity::new(
            other_parent,
            state.tenant_id,
            deadline.workflow_id().clone(),
        ),
    );
    use mako_engine::workflow::Workflow as _;
    assert!(
        GpkeSupplierChangeWorkflow::on_deadline(&deadline, &process.state().await.unwrap())
            .is_some()
    );
    let cancel_other = serde_json::json!({"malo_id":malo,"anmeldung_process_id":other_parent});
    dispatch_command(
        &state,
        Akteur::System,
        "gpke.zuordnung.aufheben",
        &cancel_other,
    )
    .await
    .unwrap();
    assert!(
        GpkeSupplierChangeWorkflow::on_deadline(&deadline, &process.state().await.unwrap())
            .is_none()
    );
    assert_eq!(
        state
            .store
            .pending_now(100)
            .await
            .unwrap()
            .iter()
            .filter(|m| m.process_id == other_parent
                && m.payload["pid"] == 55_038
                && m.recipient.as_ref() == "9900001000002")
            .count(),
        1
    );
    assert!(matches!(
        dispatch_command(&state, Akteur::System, command, &end).await,
        Err(makod::commands_api::DispatchError::ConfirmationReceiptPending)
    ));
    crate::as4_security::deliver_with_receipt(&state.store, confirmation, &state.parties).await;
    let (_, released) = read(&state, parent, "recipient-reader").await;
    for _ in 0..2 {
        dispatch_command(&state, Akteur::System, "gpke.zuordnung.aufheben", &cancel)
            .await
            .unwrap();
    }
    let issued = state.store.pending_now(100).await.unwrap();
    let cancellations: Vec<_> = issued
        .iter()
        .filter(|m| {
            m.process_id == parent
                && m.message_type.as_ref() == "UTILMD"
                && m.payload["pid"] == 55_038
        })
        .collect();
    let [notice] = cancellations.as_slice() else {
        panic!("one 55038 to the frozen LFZ")
    };
    assert_eq!(notice.recipient.as_ref(), "9900001000002");
    assert_eq!(notice.payload["process_date"], "2026-11-07");
    crate::as4_security::deliver_with_receipt(&state.store, notice, &state.parties).await;
    let proof = evidence
        .displacement_delivery(
            parent,
            55_038,
            notice.causation_event_id,
            notice.recipient.as_ref(),
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(proof.outbox_id, notice.message_id);
    assert_eq!(proof.kind, makod::as4_evidence::DeliveryKind::SignedAs4);
    let origin_on_notice = async |process_id| {
        let stream = mako_engine::ids::StreamId::for_process(state.tenant_id, &process_id);
        state
            .store
            .load(&stream)
            .await
            .unwrap()
            .into_iter()
            .find(|e| e.event_type.as_ref() == "SupplierChangeAufhebungGesendet")
            .unwrap()
            .payload["data"]["original_application"]
            .clone()
    };
    assert_eq!(
        origin_on_notice(parent).await,
        serde_json::json!(established)
    );
    assert!(origin_on_notice(other_parent).await.is_null());
    assert!(notice.payload.get("original_application").is_none());
    let completed = issued
        .iter()
        .find(|m| m.process_id == parent && m.message_type.as_ref() == "ProcessCompleted")
        .unwrap();
    assert_eq!(
        completed.payload["displaced_assignments"][0]["original_application"],
        serde_json::json!(established)
    );
    assert_eq!(released["confirmation"]["kind"], "signed_as4");
    assert_eq!(
        released["confirmation"]["outbox_id"],
        serde_json::json!(confirmation.message_id)
    );
    assert!(released["supplier_notice"].is_null());
    let (status, sent) = post_notice().await;
    assert_eq!(status, 202, "{sent}");
    assert_eq!(sent["process_id"], serde_json::json!(process_id));
    assert_eq!(post_notice().await.1, sent);
    let after = queued().await;
    let notices: Vec<_> = after
        .iter()
        .filter(|m| {
            m.payload["anmeldung_process_id"] == serde_json::json!(parent)
                && m.message_type.as_ref() == "UTILMD"
        })
        .collect();
    assert_eq!(notices.len(), 1);
    assert!(
        evidence
            .delivery_leg(parent, 55_037)
            .await
            .unwrap()
            .is_none()
    );
    crate::as4_security::deliver_with_receipt(&state.store, notices[0], &state.parties).await;
    let leg = evidence
        .delivery_leg(parent, 55_037)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(leg.outbox_id, notices[0].message_id);
    let (_, delivered) = read(&state, parent, "recipient-reader").await;
    assert_eq!(delivered["confirmation"], released["confirmation"]);
    assert_eq!(
        delivered["supplier_notice"]["receipt_id"],
        serde_json::json!(leg.receipt_id)
    );
    assert_eq!(
        delivered["supplier_notice"]["recipient"],
        end["empfaenger_mp_id"]
    );
}

/// `gpke.lieferbeginn.ablehnen` must dispatch `SendAntwort { accepted: false }`
/// into `GpkeSupplierChangeWorkflow` and leave it in `Rejected`.
#[tokio::test]
async fn nb_lieferbeginn_ablehnen_dispatches_to_supplier_change_workflow() {
    let state = make_state(&["NB"]).await;
    let tenant_id = state.tenant_id;
    let malo_id = "51238696806";

    let process_id = spawn_supplier_change(&state.store, tenant_id, malo_id, 55001).await;

    let payload = serde_json::json!({
        "malo_id": malo_id,
        "antwort_code": "A05",
        "antwort_codeliste": "E_0622",
        "bemerkung": "Stammdaten unbekannt",
    });
    let outcome = makod::commands_api::dispatch_command(
        &state,
        mako_engine::envelope::Akteur::System,
        "gpke.lieferbeginn.ablehnen",
        &payload,
    )
    .await
    .expect("ablehnen must succeed");

    assert!(
        matches!(outcome, makod::commands_api::DispatchOutcome::Dispatched { process_id: pid } if pid == process_id),
        "ablehnen must return Dispatched; got: {outcome:?}"
    );

    let process = Process::<
        GpkeSupplierChangeWorkflow,
        Arc<mako_engine::store_slatedb::SlateDbStore>,
    >::from_identity(
        Arc::clone(&state.store),
        mako_engine::ids::ProcessIdentity::new(
            process_id,
            tenant_id,
            WorkflowId::new("gpke-supplier-change", "FV2025-10-01"),
        ),
    );
    let final_state = process.state().await.unwrap();
    assert!(
        matches!(final_state, SupplierChangeState::Rejected { .. }),
        "GpkeSupplierChangeWorkflow must be Rejected after ablehnen; got: {final_state:?}"
    );
}

/// `gpke.lieferende.bestaetigen` must reach `GpkeSupplierChangeWorkflow` (PID 55004).
#[tokio::test]
async fn nb_lieferende_bestaetigen_dispatches_to_supplier_change_workflow() {
    let state = make_state(&["NB"]).await;
    let tenant_id = state.tenant_id;
    let malo_id = "51238696913";

    let process_id = spawn_supplier_change(&state.store, tenant_id, malo_id, 55004).await;

    let payload = serde_json::json!({
        "malo_id": malo_id,
        "antwort_code": "A11",
        "antwort_codeliste": "E_0607",
    });
    let outcome = makod::commands_api::dispatch_command(
        &state,
        mako_engine::envelope::Akteur::System,
        "gpke.lieferende.bestaetigen",
        &payload,
    )
    .await
    .expect("lieferende.bestaetigen must succeed");

    assert!(
        matches!(
            outcome,
            makod::commands_api::DispatchOutcome::Dispatched { .. }
        ),
        "lieferende.bestaetigen must return Dispatched; got: {outcome:?}"
    );

    let _ = process_id; // consumed in the assert pattern above
}

/// `gpke.lieferende.ablehnen` must reach `GpkeSupplierChangeWorkflow` (PID 55004).
#[tokio::test]
async fn nb_lieferende_ablehnen_dispatches_to_supplier_change_workflow() {
    let state = make_state(&["NB"]).await;
    let tenant_id = state.tenant_id;
    let malo_id = "51238697896";

    spawn_supplier_change(&state.store, tenant_id, malo_id, 55004).await;

    let payload = serde_json::json!({
        "malo_id": malo_id,
        "antwort_code": "A02",
        "antwort_codeliste": "E_0607",
        "bemerkung": "Keine Umzugsmeldung",
    });
    let outcome = makod::commands_api::dispatch_command(
        &state,
        mako_engine::envelope::Akteur::System,
        "gpke.lieferende.ablehnen",
        &payload,
    )
    .await
    .expect("lieferende.ablehnen must succeed");

    assert!(
        matches!(
            outcome,
            makod::commands_api::DispatchOutcome::Dispatched { .. }
        ),
        "lieferende.ablehnen must return Dispatched; got: {outcome:?}"
    );
}

/// `gpke.lieferbeginn.bestaetigen` for an unknown MaLo must return
/// `DispatchError::ProcessNotFound` — not silently dispatch to a wrong workflow.
#[tokio::test]
async fn nb_bestaetigen_unknown_malo_returns_process_not_found() {
    let state = make_state(&["NB"]).await;

    let payload = serde_json::json!({
        "malo_id": "99999999945",
        "antwort_code": "A51",
        "antwort_codeliste": "E_0623",
    });
    let err = makod::commands_api::dispatch_command(
        &state,
        mako_engine::envelope::Akteur::System,
        "gpke.lieferbeginn.bestaetigen",
        &payload,
    )
    .await
    .expect_err("bestaetigen for unknown MaLo must fail");

    assert!(
        matches!(
            err,
            makod::commands_api::DispatchError::ProcessNotFound { .. }
        ),
        "unknown MaLo must yield ProcessNotFound; got: {err:?}"
    );
}

/// NB commands are rejected on an LF-only instance.
///
/// `validate_command` must catch this before dispatch is even attempted,
/// ensuring an LF-configured makod cannot accidentally accept NB commands.
#[test]
fn nb_commands_rejected_on_lf_instance() {
    use makod::commands_api::{CommandError, validate_command};
    let lf = vec!["LF".to_owned()];

    for cmd in &[
        "gpke.lieferbeginn.bestaetigen",
        "gpke.lieferbeginn.ablehnen",
        "gpke.lieferende.bestaetigen",
        "gpke.lieferende.ablehnen",
    ] {
        let err = validate_command(cmd, None, &lf)
            .expect_err(&format!("{cmd} must be rejected on LF instance"));
        assert!(
            matches!(err, CommandError::RoleNotConfigured),
            "{cmd} must fail with RoleNotConfigured on LF instance; got: {err:?}"
        );
    }
}

/// LF commands are rejected on an NB-only instance.
#[test]
fn lf_commands_rejected_on_nb_instance() {
    use makod::commands_api::{CommandError, validate_command};
    let nb = vec!["NB".to_owned()];

    for cmd in &["gpke.lieferbeginn.anmelden", "gpke.lieferende.anmelden"] {
        let err = validate_command(cmd, None, &nb)
            .expect_err(&format!("{cmd} must be rejected on NB instance"));
        assert!(
            matches!(err, CommandError::RoleNotConfigured),
            "{cmd} must fail with RoleNotConfigured on NB instance; got: {err:?}"
        );
    }
}

/// The NB's answer is a **code**, not a boolean. `SG4 STS+E01` is Muss on every
/// Antwortnachricht, so a command without one is refused rather than rendering
/// a well-formed UTILMD that states no Grund at all.
#[tokio::test]
async fn an_nb_answer_without_an_antwortcode_is_refused() {
    let state = make_state(&["NB"]).await;
    let malo_id = "51238696012";
    spawn_supplier_change(&state.store, state.tenant_id, malo_id, 55001).await;

    let err = makod::commands_api::dispatch_command(
        &state,
        mako_engine::envelope::Akteur::System,
        "gpke.lieferbeginn.bestaetigen",
        &serde_json::json!({ "malo_id": malo_id }),
    )
    .await
    .expect_err("an answer without SG4 STS+E01 must be refused");
    assert!(
        matches!(err, makod::commands_api::DispatchError::InvalidPayload(_)),
        "got: {err:?}"
    );
}

/// The **published Cluster decides the response PID**, so a Bestätigung command
/// carrying an Ablehnungscode is refused rather than sending a 55002 that
/// states a refusal.
#[tokio::test]
async fn a_bestaetigen_command_may_not_carry_an_ablehnungscode() {
    let state = make_state(&["NB"]).await;
    let malo_id = "51238696806";
    spawn_supplier_change(&state.store, state.tenant_id, malo_id, 55001).await;

    let err = makod::commands_api::dispatch_command(
        &state,
        mako_engine::envelope::Akteur::System,
        "gpke.lieferbeginn.bestaetigen",
        &serde_json::json!({
            "malo_id": malo_id,
            "antwort_code": "A07",
            "antwort_codeliste": "E_0622",
        }),
    )
    .await
    .expect_err("A07 is an Ablehnung and cannot ride a Bestätigung");
    assert!(
        matches!(err, makod::commands_api::DispatchError::InvalidPayload(_)),
        "got: {err:?}"
    );
}

/// A code the named tree does not publish is refused: `A07` is an `E_0622`
/// code and `E_0607` does not define it.
#[tokio::test]
async fn an_answer_code_must_belong_to_the_named_tree() {
    let state = make_state(&["NB"]).await;
    let malo_id = "51238696913";
    spawn_supplier_change(&state.store, state.tenant_id, malo_id, 55004).await;

    let err = makod::commands_api::dispatch_command(
        &state,
        mako_engine::envelope::Akteur::System,
        "gpke.lieferende.ablehnen",
        &serde_json::json!({
            "malo_id": malo_id,
            "antwort_code": "A07",
            "antwort_codeliste": "E_0607",
        }),
    )
    .await
    .expect_err("A07 is not published by E_0607");
    assert!(
        matches!(err, makod::commands_api::DispatchError::InvalidPayload(_)),
        "got: {err:?}"
    );
}

/// A Gas answer carries no `STS` DE 1131 — the Gas Codelisten are not named in
/// the segment — but it still belongs to exactly one tree. `antwort_tree` is
/// that key, and a code the tree does not publish is refused even though the
/// wire value is absent.
#[tokio::test]
async fn a_gas_answer_is_validated_against_its_tree_without_a_de1131() {
    let state = make_state(&["NB"]).await;
    let malo_id = "51238697896";
    spawn_supplier_change(&state.store, state.tenant_id, malo_id, 55004).await;

    // `A02` is the *Strom* Vorlauffrist code; `G_0007` publishes `E17` instead.
    let err = makod::commands_api::dispatch_command(
        &state,
        mako_engine::envelope::Akteur::System,
        "gpke.lieferende.ablehnen",
        &serde_json::json!({
            "malo_id": malo_id,
            "antwort_code": "A02",
            "antwort_tree": "E_3019",
            "zustimmung": false,
        }),
    )
    .await
    .expect_err("A02 is not a G_0007 code");
    assert!(
        matches!(err, makod::commands_api::DispatchError::InvalidPayload(_)),
        "got: {err:?}"
    );

    // `E17` is, and it dispatches.
    makod::commands_api::dispatch_command(
        &state,
        mako_engine::envelope::Akteur::System,
        "gpke.lieferende.ablehnen",
        &serde_json::json!({
            "malo_id": malo_id,
            "antwort_code": "E17",
            "antwort_tree": "E_3019",
            "bemerkung": "Vorlauffrist nicht eingehalten",
        }),
    )
    .await
    .expect("E17 is published by E_3019");
}

/// The Gas EoG answer (44014 / 44015) is validated against `E_3008` like every
/// other Gas answer: a code that tree does not publish is refused, and the
/// Zustimmung is the code's own Cluster rather than a flag the caller sets.
#[tokio::test]
async fn a_gas_eog_answer_is_validated_against_e_3008() {
    let state = make_state(&["LF"]).await;
    for code in ["A07", "ZZ9"] {
        let err = makod::commands_api::dispatch_command(
            &state,
            mako_engine::envelope::Akteur::System,
            "geli.eog.bestaetigen",
            &serde_json::json!({
                "malo_id": "51238696012",
                "antwort_code": code,
                "zustimmung": true,
            }),
        )
        .await
        .expect_err("a code E_3008 does not publish is refused");
        assert!(
            matches!(&err, makod::commands_api::DispatchError::InvalidPayload(m) if m.contains("E_3008")),
            "{code}: {err:?}"
        );
    }
    for code in mako_pruefung::codes::E_3008_CODES {
        assert!(
            code.ist_zustimmung().is_some(),
            "{} has no Zustimmung/Ablehnung Cluster, so it could not pick 44014 or 44015",
            code.code
        );
    }
}

/// An `A50` Ablehnung restates the LFA's own code in `SG4 STS+Z35` (UTILMD AHB
/// Strom Bedingung `[356]`): the door carries `dritter_antwortcode` onto the
/// 55003, refuses the Ablehnung without it, refuses it beside any other code,
/// and refuses a body whose `zustimmung` contradicts the code's Cluster.
#[tokio::test]
async fn an_a50_refusal_restates_the_lfa_answer_and_the_door_refuses_every_other_shape() {
    use mako_engine::envelope::Akteur;
    use mako_engine::outbox::OutboxStore as _;
    use makod::commands_api::{DispatchError, dispatch_command};
    let state = make_state(&["NB"]).await;
    let malo_id = "51238696806";
    let process_id = spawn_supplier_change(&state.store, state.tenant_id, malo_id, 55001).await;
    let command = "gpke.lieferbeginn.ablehnen";
    let refused = async |payload: serde_json::Value| match dispatch_command(
        &state,
        Akteur::System,
        command,
        &payload,
    )
    .await
    {
        Err(DispatchError::InvalidPayload(message)) => message,
        other => panic!("{payload}: {other:?}"),
    };
    let a50 = serde_json::json!({
        "malo_id": malo_id, "antwort_code": "A50", "antwort_tree": "E_0623",
    });

    assert!(refused(a50.clone()).await.contains("dritter_antwortcode"));
    let beside_a05 = serde_json::json!({
        "malo_id": malo_id, "antwort_code": "A05", "antwort_codeliste": "E_0622",
        "dritter_antwortcode": "A35",
    });
    assert!(refused(beside_a05.clone()).await.contains("A50 or A57"));
    let mut contradicting = a50.clone();
    contradicting["dritter_antwortcode"] = "A35".into();
    contradicting["zustimmung"] = true.into();
    assert!(refused(contradicting).await.contains("zustimmung"));

    let mut restated = a50;
    restated["dritter_antwortcode"] = "A35".into();
    restated["zustimmung"] = false.into();
    dispatch_command(&state, Akteur::System, command, &restated)
        .await
        .expect("an A50 with the LFA's code is sent");
    let sent = state
        .store
        .pending_now(100)
        .await
        .unwrap()
        .into_iter()
        .find(|m| {
            m.process_id == process_id && &*m.message_type == "UTILMD" && m.payload["pid"] == 55_003
        })
        .expect("the 55003 is queued");
    assert_eq!(sent.payload["antwort_code"], "A50");
    assert_eq!(sent.payload["dritter_antwortcode"], "A35");
}
