//! A deployment that is GNB and LF at once runs both sides of one Gas EoG.
//!
//! The GNB sends the Anmeldung EoG 44013 to the Grundversorger, and on a
//! combined NB+LF deployment the Grundversorger is the same makod: its AS4
//! loopback hands the 44013 straight back to its own ingest. Both sides run the
//! one workflow name `geli-gas-supplier-change` on the one Marktlokation — the
//! GNB waiting in `GnbPending` for the answer, the LF owing it (UTILMD AHB Gas,
//! 44013 NB → LF, 44014/44015 LF → NB). The LF's copy must open the LF's own
//! process rather than resume the GNB's, which refuses an Anfrage; and the
//! LF's 44014 must reach the GNB's process, which records the code and the
//! Entscheidungsbaum `E_3008` that defines it.
//!
//! The loopback is driven as production drives it: the outbox entry is
//! rendered to wire, parsed, validated against its AHB profile — the pre-send
//! gate's check — routed by the `PidRouter` a `nb-gas` + `lf-gas` deployment
//! builds, and dispatched into the one tenant both roles share. The 44013 is
//! the one `geli.eog.anmelden` renders from the Marktlokation's Stammdaten,
//! which makod reads from a stand-in marktd.

use std::collections::BTreeSet;
use std::sync::Arc;

use mako_engine::event_store::EventStore as _;
use mako_engine::marktrolle::{DeploymentRoles, Marktrolle};
use mako_engine::outbox::OutboxStore;
use mako_engine::pid_router::PidRouter;
use mako_engine::{
    ids::{ProcessId, StreamId, TenantId},
    store_slatedb::SlateDbStore,
};
use mako_geli_gas::{
    GasSupplierChangeEvent, GasSupplierChangeState, GeliGasSupplierChangeWorkflow,
};
use makod::commands_api::{CommandsApiState, DispatchOutcome, dispatch_command};
use makod::deployment::Rolle;
use makod::ingest_dispatcher::{EdifactIngestDispatcher, IngestOutcome};

use crate::support;

// DVGW-Codenummern: NAD DE 3055 `332`, the code a Gas MIG admits.
const GNB_MP: &str = "9807317000007";
const LF_MP: &str = "9870012345678";
const MALO: &str = "51238696012";

struct Combined {
    store: Arc<SlateDbStore>,
    state: CommandsApiState,
    dispatcher: EdifactIngestDispatcher,
    router: PidRouter,
    registry: makod::party_registry::MpIdRegistry,
}

async fn combined() -> Combined {
    combined_with(Some(support::gas_stammdaten(MALO, GNB_MP))).await
}

async fn combined_with(
    record: Option<mako_markt::utilmd_stammdaten::MaloUtilmdStammdaten>,
) -> Combined {
    use makod::config::PartyConfig;
    let store = Arc::new(
        SlateDbStore::open_in_memory()
            .await
            .expect("in-memory store"),
    );
    // One tenant for the deployment, both roles inside it.
    let tenant_id = TenantId::from_tenant(GNB_MP);
    let dispatcher = EdifactIngestDispatcher::new(
        Arc::clone(&store),
        store.as_snapshot_store(),
        100,
        tenant_id,
    );
    let state = CommandsApiState {
        tenant_id,
        tenant: "stadtwerke-test".to_owned(),
        parties: crate::support::single_party(GNB_MP),
        configured_marktrollen: vec!["GNB".to_owned(), "LFG".to_owned()],
        max_body_bytes: 1_048_576,
        snapshot_interval: 100,
        cedar: Arc::new(
            makod::cedar_authz::CedarAuthorizer::unauthenticated().expect("infallible"),
        ),
        snapshot_store: store.as_snapshot_store(),
        malo_cache: Arc::new(makod::malo_cache::SlateDbMaloCache::new(
            (*store).clone(),
            tenant_id,
        )),
        maloid_result_cache: makod::malo_cache::MaloIdentResultCache::new((*store).clone()),
        store: Arc::clone(&store),
        marktd_client: Some(Arc::new(support::stub_marktd(record).await)),
    };
    let rollen: BTreeSet<Rolle> = [Rolle::NbGas, Rolle::LfGas].into_iter().collect();
    let roles = DeploymentRoles::from_roles([Marktrolle::Nb, Marktrolle::Lf]);
    let mut router = PidRouter::new();
    for module in makod::startup::modules_for(&rollen) {
        module.register_pids_with_roles(&mut router, &roles);
    }
    let registry = makod::party_registry::MpIdRegistry::from_config(&[
        PartyConfig {
            mp_id: GNB_MP.to_owned(),
            roles: vec!["NB".to_owned()],
            primary: true,
            agency: None,
            as4: None,
        },
        PartyConfig {
            mp_id: LF_MP.to_owned(),
            roles: vec!["LF".to_owned()],
            primary: false,
            agency: None,
            as4: None,
        },
    ])
    .expect("valid combined registry");
    Combined {
        store,
        state,
        dispatcher,
        router,
        registry,
    }
}

impl Combined {
    /// Deliver every pending UTILMD to this deployment's own ingest, as the AS4
    /// loopback does for a message addressed to one of its own MP-IDs, and
    /// acknowledge everything else the outbox holds — ERP notifications are not
    /// market messages. Every UTILMD — the GNB's 44013 and the LF's 44014 —
    /// must pass its AHB profile first, as the pre-send gate
    /// (`transport::as4_sender`) requires on the loopback.
    async fn loopback(&self) -> Vec<(u32, IngestOutcome)> {
        use edi_energy::EdiEnergyMessage as _;
        let now = time::OffsetDateTime::now_utc() + time::Duration::days(1);
        let pending = OutboxStore::pending(&*self.store, 100, now)
            .await
            .expect("pending outbox");
        let mut outcomes = Vec::new();
        for om in &pending {
            if &*om.message_type == "UTILMD" {
                let msg = gated(om, &self.registry);
                let pid = msg
                    .detect_pruefidentifikator()
                    .expect("a Prüfidentifikator")
                    .as_u32();
                assert!(
                    self.registry.is_own_mp_id(&om.recipient),
                    "{pid} is addressed to this deployment, got {}",
                    om.recipient
                );
                let workflow = self
                    .router
                    .route(pid)
                    .unwrap_or_else(|| panic!("{pid} is routed on a combined deployment"));
                let outcome = self
                    .dispatcher
                    .dispatch(&msg, workflow, pid, time::OffsetDateTime::now_utc())
                    .await
                    .unwrap_or_else(|e| panic!("{pid} dispatches on its loopback: {e}"));
                outcomes.push((pid, outcome));
            }
            OutboxStore::acknowledge(&*self.store, om.message_id)
                .await
                .expect("acknowledge");
        }
        outcomes
    }

    async fn state_of(&self, process: ProcessId) -> GasSupplierChangeState {
        use mako_engine::workflow::Workflow as _;
        self.events_of(process)
            .await
            .iter()
            .map(|e| serde_json::from_value(e.payload.clone()).expect("a GeLi Gas event"))
            .fold(GasSupplierChangeState::default(), |s, e| {
                GeliGasSupplierChangeWorkflow::apply(s, &e)
            })
    }

    async fn events_of(&self, process: ProcessId) -> Vec<mako_engine::envelope::EventEnvelope> {
        self.store
            .load(&StreamId::for_process(self.state.tenant_id, &process))
            .await
            .expect("stream loads")
    }
}

/// Render `om` to wire, parse it and run the pre-send gate's AHB check on it,
/// as `transport::as4_sender` does before any delivery.
fn gated(
    om: &mako_engine::outbox::OutboxMessage,
    registry: &makod::party_registry::MpIdRegistry,
) -> edi_energy::AnyMessage {
    use edi_energy::EdiEnergyMessage as _;
    let wire = makod::edifact_renderer::render_to_wire_bytes(om, registry)
        .unwrap_or_else(|e| panic!("render {}: {e:?}", om.message_type));
    let msg = edi_energy::parse(&wire.bytes).unwrap_or_else(|e| panic!("parse: {e:?}"));
    let report = msg
        .validate_on_date(mako_fristen::heute())
        .expect("the AHB validation runs");
    assert!(
        report.is_sendable(),
        "the rendered {} violates its AHB profile: {:#?}\n{}",
        om.message_type,
        report
            .sending_refusals()
            .map(|e| &e.message)
            .collect::<Vec<_>>(),
        String::from_utf8_lossy(&wire.bytes).replace('\'', "'\n"),
    );
    msg
}

/// **The GNB's 44013 is a complete Anmeldung EoG**: what `geli.eog.anmelden`
/// writes to the outbox renders to a UTILMD its AHB profile accepts — the
/// check the pre-send gate runs on the network and on the loopback alike.
#[tokio::test]
async fn geli_eog_anmelden_renders_a_44013_its_profile_accepts() {
    use edi_energy::EdiEnergyMessage as _;
    let c = combined().await;
    dispatch_command(
        &c.state,
        mako_engine::envelope::Akteur::System,
        "geli.eog.anmelden",
        &support::geli_eog_anmeldung(MALO, LF_MP),
    )
    .await
    .expect("geli.eog.anmelden spawns");
    let now = time::OffsetDateTime::now_utc() + time::Duration::days(1);
    let pending = OutboxStore::pending(&*c.store, 100, now)
        .await
        .expect("pending outbox");
    let utilmd: Vec<_> = pending
        .iter()
        .filter(|om| &*om.message_type == "UTILMD")
        .collect();
    let [om] = utilmd.as_slice() else {
        panic!("one UTILMD is written, got {}", utilmd.len());
    };
    let msg = gated(om, &c.registry);
    assert_eq!(
        msg.detect_pruefidentifikator().map(|p| p.as_u32()).ok(),
        Some(44013)
    );
}

/// **A command lacking a fact the 44013 must carry is refused**, naming it —
/// never sent as a message the gate dead-letters. The command's own facts are
/// the caller's; the Marktlokation's Stammdaten are marktd's, and a caller
/// sending them is refused like any undeclared key.
#[tokio::test]
async fn geli_eog_anmelden_without_a_muss_fact_is_refused() {
    let c = combined().await;
    for missing in ["transaktionsgrund", "bilanzierungsbeginn"] {
        let mut body = support::geli_eog_anmeldung(MALO, LF_MP);
        body.as_object_mut().expect("an object").remove(missing);
        let err = dispatch_command(
            &c.state,
            mako_engine::envelope::Akteur::System,
            "geli.eog.anmelden",
            &body,
        )
        .await
        .expect_err("a 44013 without it is refused");
        assert!(
            format!("{err:?}").contains(missing),
            "the refusal names {missing:?}: {err:?}"
        );
    }
    let mut body = support::geli_eog_anmeldung(MALO, LF_MP);
    body["stammdaten"] = serde_json::json!({ "lokationen": [], "bloecke": [] });
    let err = dispatch_command(
        &c.state,
        mako_engine::envelope::Akteur::System,
        "geli.eog.anmelden",
        &body,
    )
    .await
    .expect_err("Stammdaten from the caller are refused");
    assert!(
        format!("{err:?}").contains("stammdaten"),
        "the refusal names the undeclared key: {err:?}"
    );
    assert_nothing_written(&c).await;
}

/// **A Marktlokation without an address is refused**, naming the
/// Marktlokationsanschrift — the `SG12 NAD+DP` is Muss on every 44013 and
/// marktd holds no value for it.
#[tokio::test]
async fn geli_eog_anmelden_for_a_marktlokation_without_an_address_is_refused() {
    let mut record = support::gas_stammdaten(MALO, GNB_MP);
    record.anschrift = None;
    let c = combined_with(Some(record)).await;
    let err = dispatch_command(
        &c.state,
        mako_engine::envelope::Akteur::System,
        "geli.eog.anmelden",
        &support::geli_eog_anmeldung(MALO, LF_MP),
    )
    .await
    .expect_err("a 44013 without its Marktlokationsanschrift is refused");
    match &err {
        makod::commands_api::DispatchError::StammdatenUnvollstaendig { malo_id, fehlend } => {
            assert_eq!(malo_id, MALO);
            assert!(
                fehlend
                    .iter()
                    .any(|f| f.contains("Marktlokationsanschrift")),
                "the refusal names the Marktlokationsanschrift: {fehlend:?}"
            );
        }
        other => panic!("refused as incomplete Stammdaten, got {other:?}"),
    }
    assert_nothing_written(&c).await;
}

/// **Master data that cannot be read refuses the command** — marktd holding
/// no such Marktlokation, or not answering at all. No 44013 goes out empty.
#[tokio::test]
async fn geli_eog_anmelden_without_readable_master_data_is_refused() {
    let c = combined_with(None).await;
    let err = dispatch_command(
        &c.state,
        mako_engine::envelope::Akteur::System,
        "geli.eog.anmelden",
        &support::geli_eog_anmeldung(MALO, LF_MP),
    )
    .await
    .expect_err("an unknown Marktlokation is refused");
    assert!(
        matches!(
            err,
            makod::commands_api::DispatchError::StammdatenUnvollstaendig { ref malo_id, .. }
                if malo_id == MALO
        ),
        "{err:?}"
    );
    assert_nothing_written(&c).await;

    let mut c = combined().await;
    c.state.marktd_client = Some(Arc::new(support::unreachable_marktd()));
    let err = dispatch_command(
        &c.state,
        mako_engine::envelope::Akteur::System,
        "geli.eog.anmelden",
        &support::geli_eog_anmeldung(MALO, LF_MP),
    )
    .await
    .expect_err("an unreachable marktd refuses the command");
    assert!(
        matches!(
            err,
            makod::commands_api::DispatchError::MarktdUnavailable(_)
        ),
        "{err:?}"
    );
    c.state.marktd_client = None;
    let err = dispatch_command(
        &c.state,
        mako_engine::envelope::Akteur::System,
        "geli.eog.anmelden",
        &support::geli_eog_anmeldung(MALO, LF_MP),
    )
    .await
    .expect_err("a deployment without marktd refuses the command");
    assert!(
        matches!(
            err,
            makod::commands_api::DispatchError::MarktdUnavailable(_)
        ),
        "{err:?}"
    );
    assert_nothing_written(&c).await;
}

async fn assert_nothing_written(c: &Combined) {
    let pending = OutboxStore::pending(
        &*c.store,
        100,
        time::OffsetDateTime::now_utc() + time::Duration::days(1),
    )
    .await
    .expect("pending outbox");
    assert!(
        pending.is_empty(),
        "nothing is written for a refused command"
    );
}

/// The LF's 44014 as `geli.eog.bestaetigen` writes it on a combined
/// deployment — the GNB's 44013 delivered to the LF side, then answered.
pub(crate) async fn rendered_44014() -> mako_engine::outbox::OutboxMessage {
    let c = combined().await;
    dispatch_command(
        &c.state,
        mako_engine::envelope::Akteur::System,
        "geli.eog.anmelden",
        &support::geli_eog_anmeldung(MALO, LF_MP),
    )
    .await
    .expect("geli.eog.anmelden spawns");
    c.loopback().await;
    dispatch_command(
        &c.state,
        mako_engine::envelope::Akteur::System,
        "geli.eog.bestaetigen",
        &bestaetigung(),
    )
    .await
    .expect("the LF answers");
    let now = time::OffsetDateTime::now_utc() + time::Duration::days(1);
    OutboxStore::pending(&*c.store, 100, now)
        .await
        .expect("pending outbox")
        .into_iter()
        .find(|om| &*om.message_type == "UTILMD" && om.payload["pid"] == 44014)
        .expect("the 44014 is written")
}

/// The LF's Bestätigung EoG: the Antwortcode, its Bilanzkreis and its
/// Abrechnungsintervall.
fn bestaetigung() -> serde_json::Value {
    serde_json::json!({
        "malo_id": MALO,
        "antwort_code": "E15",
        "bilanzkreis": BILANZKREIS,
        "abrechnungsintervall_monate": 12,
    })
}

/// A Gas Bilanzkreis code as the LF's own fact — synthetic, no assignment.
const BILANZKREIS: &str = "BKGAS0001";

/// **A 44014 without the LF's own Muss facts is refused**, naming each — never
/// written as a message the pre-send gate dead-letters. The process still owes
/// its answer afterwards.
#[tokio::test]
async fn geli_eog_bestaetigen_without_an_lf_fact_is_refused() {
    let c = combined().await;
    dispatch_command(
        &c.state,
        mako_engine::envelope::Akteur::System,
        "geli.eog.anmelden",
        &support::geli_eog_anmeldung(MALO, LF_MP),
    )
    .await
    .expect("geli.eog.anmelden spawns");
    let lf = match c.loopback().await.as_slice() {
        [(44013, IngestOutcome::Spawned { process_id, .. })] => *process_id,
        other => panic!("the LF's copy of the 44013 opens its process, got {other:?}"),
    };
    for missing in ["bilanzkreis", "abrechnungsintervall_monate"] {
        let mut body = bestaetigung();
        body.as_object_mut().expect("an object").remove(missing);
        let err = dispatch_command(
            &c.state,
            mako_engine::envelope::Akteur::System,
            "geli.eog.bestaetigen",
            &body,
        )
        .await
        .expect_err("a 44014 without it is refused");
        assert!(
            format!("{err:?}").contains(missing),
            "the refusal names {missing:?}: {err:?}"
        );
    }
    assert!(
        matches!(
            c.state_of(lf).await,
            GasSupplierChangeState::ValidationPassed(_)
        ),
        "a refused answer leaves the LF's process owing it"
    );
}

/// **A 44013 runs to its 44014 on one combined deployment**: the LF's copy
/// opens the LF's own process, the LF answers it, and the answer reaches the
/// GNB's process, so both sides end where their half of the Vorgang ends.
#[tokio::test]
async fn a_combined_deployment_runs_the_gas_eog_to_its_answer() {
    let c = combined().await;

    // 1. The GNB assigns the Marktlokation to its own Grundversorger.
    let gnb = match dispatch_command(
        &c.state,
        mako_engine::envelope::Akteur::System,
        "geli.eog.anmelden",
        &support::geli_eog_anmeldung(MALO, LF_MP),
    )
    .await
    .expect("geli.eog.anmelden spawns")
    {
        DispatchOutcome::Spawned { process_id } => process_id,
        other => panic!("geli.eog.anmelden must spawn, got {other:?}"),
    };

    // 2. The loopback delivers the 44013 to the LF side.
    let delivered = c.loopback().await;
    let lf = match delivered.as_slice() {
        [(44013, IngestOutcome::Spawned { process_id, .. })] => *process_id,
        other => panic!("the LF's copy of the 44013 must open the LF's own process, got {other:?}"),
    };
    assert_ne!(lf, gnb, "the two sides run two processes");
    assert!(
        matches!(c.state_of(gnb).await, GasSupplierChangeState::GnbPending(_)),
        "the GNB still waits for the answer"
    );

    // 3. The LF confirms the Ersatz-/Grundversorgung out of `E_3008`, stating
    //    the two facts of its own a 44014 carries beside the Marktlokation's
    //    record; the loopback below holds the rendering to its profile.
    let answered = dispatch_command(
        &c.state,
        mako_engine::envelope::Akteur::System,
        "geli.eog.bestaetigen",
        &bestaetigung(),
    )
    .await
    .expect("the LF answers its own process");
    assert!(
        matches!(answered, DispatchOutcome::Dispatched { process_id } if process_id == lf),
        "geli.eog.bestaetigen answers the LF's process, got {answered:?}"
    );
    match c.state_of(lf).await {
        GasSupplierChangeState::AntwortGesendet { response_pid, .. } => {
            assert_eq!(response_pid.map(|p| p.as_u32()), Some(44014));
        }
        other => panic!("the LF's process records its sent 44014, got {other:?}"),
    }

    // 4. The loopback delivers the 44014 to the GNB side.
    let delivered = c.loopback().await;
    match delivered.as_slice() {
        [(44014, IngestOutcome::Dispatched { process_id, .. })] => assert_eq!(
            *process_id, gnb,
            "the 44014 resumes the GNB's process, not the LF's"
        ),
        other => panic!("the 44014 must resume the GNB's process, got {other:?}"),
    }
    assert!(
        matches!(c.state_of(gnb).await, GasSupplierChangeState::Completed(_)),
        "the GNB's EoG is concluded by the Bestätigung"
    );
    let events = c.events_of(gnb).await;
    let last = events.last().expect("the answer is recorded");
    let event: GasSupplierChangeEvent =
        serde_json::from_value(last.payload.clone()).expect("a GeLi Gas event");
    let GasSupplierChangeEvent::GnbAntwortErhalten {
        response_pid,
        accepted,
        ..
    } = event
    else {
        panic!("the GNB records GnbAntwortErhalten, got {event:?}");
    };
    assert_eq!(response_pid.as_u32(), 44014);
    assert!(accepted);
    let antwort = last.antwort.as_ref().expect("the answer code is kept");
    assert_eq!(antwort.code, "E15");
    assert_eq!(antwort.codeliste.as_deref(), Some("E_3008"));

    // The LF's process is untouched by the answer it sent.
    assert!(
        matches!(
            c.state_of(lf).await,
            GasSupplierChangeState::AntwortGesendet { .. }
        ),
        "the 44014 must not reach the LF's own process"
    );
}

// ── Abmeldungsanfrage 44010 (SD Lieferbeginn Nr. 3) ──────────────────────────

/// The Neulieferant of the Anmeldung the 44010 serves.
const LFN_MP: &str = "9870111000002";
async fn received_application(c: &Combined) -> ProcessId {
    let wire = include_str!("../../../../crates/edi-energy/tests/fixtures/utilmd/valid/beispiel_44001_lieferbeginn_gas.edi")
        .replace("4012345000023:14", &format!("{LFN_MP}:502"))
        .replace("4012345000023::9", &format!("{LFN_MP}::332")).replace("51238696781", MALO)
        .replace("VORGANG0001", "VG-LFN").replace("202610010400","202604010400").replace("202610010000","202603020800");
    let msg = edi_energy::parse(wire.as_bytes()).unwrap();
    let IngestOutcome::Spawned { process_id, .. } = c
        .dispatcher
        .dispatch(
            &msg,
            mako_geli_gas::WORKFLOW_NAME,
            44_001,
            time::macros::datetime!(2026-03-02 08:00 UTC),
        )
        .await
        .unwrap()
    else {
        panic!("received application")
    };
    process_id
}

fn abmeldungsanfrage(parent: ProcessId) -> serde_json::Value {
    serde_json::json!({
        "malo_id": MALO,
        "lfa_mp_id": LF_MP,
        "lfn_mp_id": LFN_MP,
        "process_date": "2026-04-01",
        "transaktionsgrund": "E03",
        "anmeldung_process_id": parent,
        "anmeldung_vorgangsnummer": "VG-LFN",
        "anmeldung_eingang": "2026-03-02T08:00:00Z",
        "kunde_name": "Mustermann",
        "kunde_namensformat": "Z01",
    })
}

/// **The GNB sends its Abmeldungsanfrage 44010** (GeLi Gas 3.0 Kap. 3.2.3,
/// S. 9) as a UTILMD its AHB profile accepts, and the process carries the
/// LFA's answer window and the Information 44036's window.
#[tokio::test]
async fn geli_beendigung_zuordnung_anfragen_renders_a_44010_its_profile_accepts() {
    use edi_energy::EdiEnergyMessage as _;
    use mako_engine::deadline::DeadlineStore as _;
    let c = combined().await;
    let parent = received_application(&c).await;
    let gnb = match dispatch_command(
        &c.state,
        mako_engine::envelope::Akteur::System,
        "geli.beendigung-zuordnung.anfragen",
        &abmeldungsanfrage(parent),
    )
    .await
    .expect("the 44010 is sent")
    {
        DispatchOutcome::Spawned { process_id } => process_id,
        other => panic!("the Anfrage must spawn, got {other:?}"),
    };
    let now = time::OffsetDateTime::now_utc() + time::Duration::days(1);
    let pending = OutboxStore::pending(&*c.store, 100, now)
        .await
        .expect("pending outbox");
    let utilmd: Vec<_> = pending
        .iter()
        .filter(|om| &*om.message_type == "UTILMD")
        .collect();
    let [om] = utilmd.as_slice() else {
        panic!("one UTILMD is written, got {}", utilmd.len());
    };
    assert_eq!(&*om.recipient, LF_MP, "the 44010 goes to the LFA");
    let msg = gated(om, &c.registry);
    assert_eq!(
        msg.detect_pruefidentifikator().map(|p| p.as_u32()).ok(),
        Some(44010)
    );

    let labels: Vec<String> = c
        .store
        .as_deadline_store()
        .for_stream(&StreamId::for_process(c.state.tenant_id, &gnb))
        .await
        .expect("deadlines load")
        .iter()
        .map(|d| d.label().to_owned())
        .collect();
    for label in [
        mako_geli_gas::LIEFERBEGINN_RESPONSE_WINDOW_LABEL,
        mako_geli_gas::lieferbeginn::MELDEPFLICHT_INFORMATION_LABEL,
    ] {
        assert!(labels.iter().any(|l| l == label), "{label}: {labels:?}");
    }
    assert!(
        !labels
            .iter()
            .any(|l| l == mako_geli_gas::lieferbeginn::MELDEPFLICHT_BEENDIGUNG_LABEL),
        "the 44037 runs from the Bestätigung, not from the Anfrage: {labels:?}"
    );
}

/// fristen-and-deadlines/SR-025: a 44036 must name the LFN's original application on the wire.
#[tokio::test]
async fn gas_information_queues_once_for_its_original_application_reference() {
    use edi_energy::EdiEnergyMessage as _;
    let c = combined().await;
    let parent = received_application(&c).await;
    let actor = mako_engine::envelope::Akteur::System;
    let DispatchOutcome::Spawned { process_id } = dispatch_command(
        &c.state,
        actor.clone(),
        "geli.beendigung-zuordnung.anfragen",
        &abmeldungsanfrage(parent),
    )
    .await
    .unwrap() else {
        panic!("expected a GNB inquiry");
    };
    let mut notice = serde_json::json!({
        "malo_id": MALO, "anmeldung_process_id": parent, "empfaenger_mp_id": LFN_MP,
        "transaktionsgrund": "Z26", "beteiligte_marktpartner": [LF_MP],
    });
    let stream = StreamId::for_process(c.state.tenant_id, &process_id);
    let before = c.store.load(&stream).await.unwrap().len();
    for reference in [serde_json::Value::Null, serde_json::json!("VG-OTHER")] {
        notice["referenz_vorgangsnummer"] = reference;
        let error = dispatch_command(
            &c.state,
            actor.clone(),
            "geli.zuordnung.informieren",
            &notice,
        )
        .await
        .expect_err("unmatched application");
        assert!(
            matches!(&error, makod::commands_api::DispatchError::InvalidPayload(reason) if reason.contains("originating Anmeldung")),
            "{error:?}"
        );
        assert_eq!(c.store.load(&stream).await.unwrap().len(), before);
    }
    notice["referenz_vorgangsnummer"] = serde_json::json!("VG-LFN");
    let mut unrenderable = notice.clone();
    unrenderable["bilanzierungsende"] = serde_json::json!("invalid-date");
    let render_failure = dispatch_command(
        &c.state,
        actor.clone(),
        "geli.zuordnung.informieren",
        &unrenderable,
    )
    .await
    .expect_err("the date cannot render");
    assert!(
        matches!(&render_failure, makod::commands_api::DispatchError::InvalidPayload(reason) if reason.contains("does not render")),
        "{render_failure:?}"
    );
    assert_eq!(c.store.load(&stream).await.unwrap().len(), before);
    assert!(
        !c.store
            .pending_now(100)
            .await
            .unwrap()
            .iter()
            .any(|m| m.payload["pid"] == 44_036)
    );
    crate::support::assert_notice_append_rollback(
        &c.state,
        process_id,
        "geli.zuordnung.informieren",
        &notice,
    )
    .await;
    for _ in 0..2 {
        assert!(
            matches!(dispatch_command(&c.state, actor.clone(), "geli.zuordnung.informieren", &notice)
            .await.unwrap(), DispatchOutcome::Dispatched { process_id: id } if id == process_id)
        );
    }
    let mut changed = notice.clone();
    changed["bilanzierungsende"] = serde_json::json!("20261201");
    let error = dispatch_command(&c.state, actor, "geli.zuordnung.informieren", &changed)
        .await
        .expect_err("conflicting replay");
    assert!(
        matches!(&error, makod::commands_api::DispatchError::InvalidPayload(reason) if reason.contains("different notice")),
        "{error:?}"
    );
    let pending = OutboxStore::pending(
        &*c.store,
        100,
        time::OffsetDateTime::now_utc() + time::Duration::days(1),
    )
    .await
    .unwrap();
    let information: Vec<_> = pending
        .iter()
        .filter(|om| om.payload["pid"] == 44_036)
        .collect();
    let [om] = information.as_slice() else {
        panic!("expected exactly one Information");
    };
    assert_eq!(om.process_id, process_id);
    assert_eq!(om.recipient.as_ref(), LFN_MP);
    assert_eq!(om.payload["referenz_vorgangsnummer"], "VG-LFN");
    let events = c.store.load(&stream).await.unwrap();
    assert_eq!(events.len(), before + 1);
    assert_eq!(om.causation_event_id, events.last().unwrap().event_id);
    assert_eq!(
        gated(om, &c.registry)
            .detect_pruefidentifikator()
            .unwrap()
            .as_u32(),
        44_036
    );
}

/// **The LFA's Widerspruch resumes the Anmeldung.** On a combined deployment
/// the 44010 reaches the LF side, the LF refuses it out of `E_3020`, and the
/// 44012 resumes the GNB's process, which hands `processd` the
/// `LfaAntwortAufAbmeldeanfrage` naming the Anmeldung it serves.
#[tokio::test]
async fn the_lfa_widerspruch_resumes_the_gas_anmeldung() {
    let c = combined().await;
    let parent = received_application(&c).await;
    let gnb = match dispatch_command(
        &c.state,
        mako_engine::envelope::Akteur::System,
        "geli.beendigung-zuordnung.anfragen",
        &abmeldungsanfrage(parent),
    )
    .await
    .expect("the 44010 is sent")
    {
        DispatchOutcome::Spawned { process_id } => process_id,
        other => panic!("the Anfrage must spawn, got {other:?}"),
    };
    let delivered = c.loopback().await;
    let lf = match delivered.as_slice() {
        [(44010, IngestOutcome::Spawned { process_id, .. })] => *process_id,
        other => panic!("the LF's copy of the 44010 opens the LF's process, got {other:?}"),
    };
    assert_ne!(lf, gnb);

    dispatch_command(
        &c.state,
        mako_engine::envelope::Akteur::System,
        "geli.beendigung-zuordnung.ablehnen",
        &serde_json::json!({ "malo_id": MALO, "antwort_code": "Z12" }),
    )
    .await
    .expect("the LF refuses the Abmeldungsanfrage");
    let delivered = c.loopback().await;
    match delivered.as_slice() {
        [(44012, IngestOutcome::Dispatched { process_id, .. })] => assert_eq!(*process_id, gnb),
        other => panic!("the 44012 must resume the GNB's process, got {other:?}"),
    }

    let now = time::OffsetDateTime::now_utc() + time::Duration::days(1);
    let pending = OutboxStore::pending(&*c.store, 100, now)
        .await
        .expect("pending outbox");
    let resumed: Vec<_> = pending
        .iter()
        .filter(|om| &*om.message_type == "LfaAntwortAufAbmeldeanfrage")
        .collect();
    let [n] = resumed.as_slice() else {
        panic!("one LfaAntwortAufAbmeldeanfrage, got {}", resumed.len());
    };
    assert_eq!(n.payload["anmeldung_process_id"], serde_json::json!(parent));
    assert_eq!(n.payload["lfa_mp_id"], LF_MP);
    assert_eq!(n.payload["zustimmung"], false);
    assert_eq!(n.payload["antwortcode"], "Z12");
    assert!(
        matches!(c.state_of(gnb).await, GasSupplierChangeState::Completed(_)),
        "an answered Abmeldungsanfrage is complete"
    );
}

/// fristen-and-deadlines/SR-025. The confirmation and the notice have one commit
/// and distinct causal events even when the incumbent is also the applicant.
#[tokio::test]
async fn confirmed_gas_application_commits_both_wire_messages_or_neither() {
    use time::macros::{date, datetime};
    for (version, received, requested) in [
        (
            "G1.1",
            datetime!(2026-09-01 09:00 UTC),
            date!(2026 - 10 - 01),
        ),
        (
            "G1.2",
            datetime!(2026-11-02 09:00 UTC),
            date!(2026 - 12 - 01),
        ),
    ] {
        for bounded in [false, true] {
            assert_confirmed_pair(version, received, requested, bounded).await;
        }
    }
}

async fn assert_confirmed_pair(
    version: &str,
    receipt: time::OffsetDateTime,
    requested: time::Date,
    bounded: bool,
) {
    use edi_energy::EdiEnergyMessage as _;
    use mako_engine::envelope::Akteur;
    use time::macros::format_description;
    let mut c = combined().await;
    let future = requested.next_day().unwrap();
    let exclusive_end = future.next_day().unwrap();
    let end = requested - time::Duration::days(10);
    let boundary = |d| {
        mako_fristen::tagesbeginn_utc(d, mako_fristen::Sparte::Gas)
            .format(format_description!("[year][month][day][hour][minute]"))
            .unwrap()
    };
    let document = receipt
        .format(format_description!("[year][month][day][hour][minute]"))
        .unwrap();
    let wire = include_str!("../../../../crates/edi-energy/tests/fixtures/utilmd/valid/beispiel_44001_lieferbeginn_gas.edi")
        .replace("4012345000023:14", &format!("{LF_MP}:502"))
        .replace("4012345000023::9", &format!("{LF_MP}::332"))
        .replace("51238696781", MALO)
        .replace("202610010000", &document)
        .replace("202610010400", &boundary(requested))
        .replace("G1.1", version)
        .replace("Z20:2026:802", "Z20:12:802");
    let original_wire = wire
        .replace(LF_MP, LFN_MP)
        .replace("VORGANG0001", "ORIGINAL001")
        .replace(
            &boundary(requested),
            &boundary(if bounded { exclusive_end } else { future }),
        );
    let original_message = edi_energy::parse(original_wire.as_bytes()).unwrap();
    let IngestOutcome::Spawned {
        process_id: original,
        ..
    } = c
        .dispatcher
        .dispatch(
            &original_message,
            mako_geli_gas::WORKFLOW_NAME,
            44_001,
            receipt,
        )
        .await
        .unwrap()
    else {
        panic!("earlier Gas application must start")
    };
    dispatch_command(&c.state, Akteur::System, "geli.lieferbeginn.bestaetigen",
        &serde_json::json!({"malo_id":MALO,"process_id":original,"antwort_code":"E15","antwort_tree":"E_3007"}))
        .await.unwrap();
    let earlier_answer = c
        .store
        .pending_now(100)
        .await
        .unwrap()
        .into_iter()
        .find(|m| {
            m.process_id == original
                && m.message_type.as_ref() == "UTILMD"
                && m.payload["pid"] == 44_002
        })
        .unwrap();
    assert_eq!(earlier_answer.recipient.as_ref(), LFN_MP);
    crate::as4_security::deliver_with_receipt(&c.store, &earlier_answer, &c.registry).await;
    c.store
        .acknowledge(earlier_answer.message_id)
        .await
        .unwrap();
    let assignment = |supplier, day: time::Date| serde_json::json!({"lf_mp_id":supplier,"prozent":"100","tranche_id":null,"status":"Aktiv","zuordnungsbeginn":day.to_string(),"process_id":original});
    let mut assignments = vec![assignment(LFN_MP, future)];
    if bounded {
        assignments.push(assignment(LF_MP, exclusive_end));
    } else {
        assignments.push(assignment(LFN_MP, exclusive_end));
    }
    c.state.marktd_client = Some(Arc::new(
        support::stub_marktd_with_supply(
            Some(support::gas_stammdaten(MALO, GNB_MP)),
            GNB_MP,
            assignments,
        )
        .await,
    ));
    let wire = if bounded {
        wire.replace(
            "STS+7++E01'",
            &format!(
                "DTM+93:{}?+00:303'\nSTS+7++E01'\nSTS+Z17++E03'",
                boundary(exclusive_end)
            ),
        )
        .replace("UNT+25+", "UNT+27+")
    } else {
        wire
    };
    let msg = edi_energy::parse(wire.as_bytes()).unwrap();
    let IngestOutcome::Spawned {
        process_id: parent, ..
    } = c
        .dispatcher
        .dispatch(&msg, mako_geli_gas::WORKFLOW_NAME, 44_001, receipt)
        .await
        .unwrap()
    else {
        panic!("44001 opens the application");
    };
    let announced = c
        .store
        .pending_now(100)
        .await
        .unwrap()
        .into_iter()
        .find(|m| m.process_id == parent && m.message_type.as_ref() == "ProcessInitiated")
        .expect("Gas application projection");
    assert_eq!(announced.payload["grid_operator"], GNB_MP);
    assert_eq!(announced.payload.get("fixed_term").is_some(), bounded);
    let mut inquiry = abmeldungsanfrage(parent);
    inquiry["lfn_mp_id"] = LF_MP.into();
    inquiry["process_date"] = requested.to_string().into();
    inquiry["anmeldung_eingang"] = receipt
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap()
        .into();
    inquiry["transaktionsgrund"] = "E01".into();
    inquiry["anmeldung_process_id"] = serde_json::json!(parent);
    inquiry["anmeldung_vorgangsnummer"] = "VORGANG0001".into();
    let DispatchOutcome::Spawned {
        process_id: inquiry_id,
    } = dispatch_command(
        &c.state,
        Akteur::System,
        "geli.beendigung-zuordnung.anfragen",
        &inquiry,
    )
    .await
    .unwrap()
    else {
        panic!("44010 opens the inquiry");
    };
    let pending = c.store.pending_now(100).await.unwrap();
    let request = pending.iter().find(|m| m.payload["pid"] == 44_010).unwrap();
    let reference = request.payload["vorgangsnummer"].as_str().unwrap();
    assert!(
        matches!(c.loopback().await.as_slice(), [(44_010, IngestOutcome::Spawned {process_id, ..})] if *process_id != parent && *process_id != inquiry_id)
    );
    let confirm = "geli.lieferbeginn.bestaetigen";
    let decision = serde_json::json!({"malo_id":MALO,"process_id":parent,"antwort_code":"E15","antwort_tree":"E_3007"});
    assert!(
        dispatch_command(&c.state, Akteur::System, confirm, &decision)
            .await
            .is_err()
    );
    let reply = |reference: &str| {
        let end = boundary(end);
        let wire = format!(
            "UNB+UNOC:3+{LF_MP}:502+{GNB_MP}:502+260901:0900+3'\
            UNH+3+UTILMD:D:11A:UN:G1.2'BGM+E02+3'DTM+137:{document}?+00:303'\
            NAD+MS+{LF_MP}::332'NAD+MR+{GNB_MP}::332'IDE+24+FREIGABE'\
            DTM+93:{end}?+00:303'STS+7++E01'STS+E01++Z01:G_0010'LOC+172+{MALO}'\
            RFF+Z13:44011'RFF+TN:{reference}'UNT+13+3'UNZ+1+3'"
        );
        edi_energy::parse(wire.as_bytes()).unwrap()
    };
    let count = c.events_of(inquiry_id).await.len();
    let _ = c
        .dispatcher
        .dispatch(
            &reply("FREMD"),
            mako_geli_gas::WORKFLOW_NAME,
            44_011,
            receipt,
        )
        .await;
    assert_eq!(c.events_of(inquiry_id).await.len(), count);
    assert!(
        matches!(c.dispatcher.dispatch(&reply(reference), mako_geli_gas::WORKFLOW_NAME, 44_011, receipt).await.unwrap(),
        IngestOutcome::Dispatched {process_id, ..} if process_id == inquiry_id)
    );
    use mako_engine::deadline::DeadlineStore as _;
    let stream = StreamId::for_process(c.state.tenant_id, &parent);
    let before = c
        .store
        .as_deadline_store()
        .for_stream(&stream)
        .await
        .unwrap()
        .len();
    let mut changed = decision.clone();
    changed["lfa_lieferende"] = "20260922".into();
    assert!(
        dispatch_command(&c.state, Akteur::System, confirm, &changed)
            .await
            .is_err()
    );
    support::assert_notice_append_rollback(&c.state, parent, confirm, &decision).await;
    assert_eq!(
        c.store
            .as_deadline_store()
            .for_stream(&stream)
            .await
            .unwrap()
            .len(),
        before
    );
    dispatch_command(&c.state, Akteur::System, confirm, &decision)
        .await
        .unwrap();
    dispatch_command(&c.state, Akteur::System, confirm, &decision)
        .await
        .expect("confirmation replay");
    assert!(
        dispatch_command(&c.state, Akteur::System, confirm, &changed)
            .await
            .is_err()
    );
    let events = c.events_of(parent).await;
    let pending = c.store.pending_now(100).await.unwrap();
    let deadlines = c
        .store
        .as_deadline_store()
        .for_stream(&stream)
        .await
        .unwrap();
    assert_eq!(deadlines.len(), before + 2);
    let due = deadlines
        .iter()
        .find(|d| d.label() == mako_geli_gas::lieferbeginn::MELDEPFLICHT_BEENDIGUNG_LABEL)
        .unwrap()
        .due_at();
    assert_eq!(
        mako_fristen::berlin_date(due),
        mako_fristen::berlin_date(events[events.len() - 2].timestamp)
    );
    let release = pending
        .iter()
        .find(|m| m.message_type.as_ref() == "LfaAntwortAufAbmeldeanfrage")
        .unwrap();
    assert_eq!(
        release.payload["antwort_eingang_tag"],
        mako_fristen::berlin_date(receipt).to_string()
    );
    for (i, pid) in [44_002, 44_037].into_iter().enumerate() {
        let messages: Vec<_> = pending
            .iter()
            .filter(|m| {
                m.process_id == parent
                    && m.payload["pid"] == pid
                    && m.message_type.as_ref() == "UTILMD"
            })
            .collect();
        let [message] = messages.as_slice() else {
            panic!("one {pid}");
        };
        let wire = makod::edifact_renderer::render_to_wire_bytes(message, &c.registry).unwrap();
        let wire = String::from_utf8(wire.bytes.to_vec()).unwrap();
        if pid == 44_002 {
            assert_eq!(wire.contains("STS+Z17++E03'"), bounded);
            for qualifier in [93, 159] {
                assert_eq!(
                    wire.contains(&format!(
                        "DTM+{qualifier}:{}?+00:303'",
                        boundary(exclusive_end)
                    )),
                    bounded
                );
            }
            assert_eq!(wire.contains("DTM+155:"), version == "G1.1");
            assert!(wire.contains("DTM+Z20:12:802"));
            assert!(wire.contains("CAV+Z74:::Z08"));
        } else {
            assert!(wire.contains(&format!("DTM+93:{}?+00:303", boundary(end))));
            assert!(!wire.contains("Mustermann"));
            assert!(!wire.contains("DTM+Z20"));
        }
        assert_eq!(message.process_id, parent);
        assert_eq!(
            message.causation_event_id,
            events[events.len() - 2 + i].event_id
        );
        assert_eq!(message.recipient.as_ref(), LF_MP);
        assert_eq!(
            gated(message, &c.registry)
                .detect_pruefidentifikator()
                .unwrap()
                .as_u32(),
            pid
        );
    }
    let mut replay = serde_json::json!({"malo_id":MALO,"empfaenger_mp_id":LF_MP,"transaktionsgrund":"ZC8",
        "process_date":end.to_string().replace('-', ""),"anmeldung_process_id":parent});
    dispatch_command(&c.state, Akteur::System, "geli.zuordnung.beenden", &replay)
        .await
        .unwrap();
    let mut malformed = replay.clone();
    malformed["beteiligte_marktpartner"] = serde_json::json!(false);
    assert!(
        dispatch_command(
            &c.state,
            Akteur::System,
            "geli.zuordnung.beenden",
            &malformed
        )
        .await
        .is_err()
    );
    replay["process_date"] = "2026-09-22".into();
    assert!(
        dispatch_command(&c.state, Akteur::System, "geli.zuordnung.beenden", &replay)
            .await
            .is_err()
    );
    assert_eq!(c.events_of(parent).await.len(), events.len());
    assert_eq!(c.store.pending_now(100).await.unwrap().len(), pending.len());
    let pid = 44_037;
    let message = pending
        .iter()
        .find(|m| m.message_type.as_ref() == "UTILMD" && m.payload["pid"] == pid)
        .unwrap();
    let evidence =
        makod::as4_evidence::As4Evidence::new(c.store.as_ref().clone(), c.state.tenant_id);
    assert!(evidence.delivery_leg(parent, pid).await.unwrap().is_none());
    if !bounded {
        use mako_engine::builder::As4Sender as _;
        let sender = crate::e2e_loopback::local_sender(&c.store, &Arc::new(c.registry.clone()));
        sender.send(message).await.unwrap();
        sender.send(message).await.unwrap();
        let local = evidence.delivery_leg(parent, pid).await.unwrap().unwrap();
        assert_eq!(local.kind, makod::as4_evidence::DeliveryKind::Local);
        assert_eq!(local.cause_event_id, message.causation_event_id);
    }
    crate::as4_security::deliver_with_receipt(&c.store, message, &c.registry).await;
    let leg = evidence
        .delivery_leg(parent, pid)
        .await
        .unwrap()
        .expect("signed 44037");
    assert_eq!(leg.kind, makod::as4_evidence::DeliveryKind::SignedAs4);
    assert_eq!(leg.recipient, LF_MP);
    assert_eq!(leg.cause_event_id, message.causation_event_id);
    assert_eq!(leg.outbox_id, message.message_id);
    let d = c
        .store
        .as_deadline_store()
        .for_stream(&stream)
        .await
        .unwrap()
        .into_iter()
        .find(|d| d.label() == mako_geli_gas::lieferbeginn::AUFHEBUNG_LABEL)
        .unwrap();
    assert_eq!(
        mako_fristen::berlin_date(d.due_at()),
        mako_fristen::berlin_date(due)
    );
    let identity = mako_engine::ids::ProcessIdentity::new(
        parent,
        c.state.tenant_id,
        events[0].workflow_id.clone(),
    );
    let process = mako_engine::process::Process::<mako_geli_gas::GeliGasSupplierChangeWorkflow,_>::from_identity(Arc::clone(&c.store),identity);
    use mako_engine::workflow::Workflow as _;
    assert!(
        mako_geli_gas::GeliGasSupplierChangeWorkflow::on_deadline(
            &d,
            &process.state().await.unwrap()
        )
        .is_some()
    );
    let command = serde_json::json!({"malo_id":MALO,"anmeldung_process_id":parent});
    let mut changed = command.clone();
    changed["empfaenger_mp_id"] = serde_json::json!(LF_MP);
    assert!(
        dispatch_command(
            &c.state,
            Akteur::System,
            "geli.zuordnung.aufheben",
            &changed
        )
        .await
        .is_err()
    );
    for _ in 0..2 {
        dispatch_command(
            &c.state,
            Akteur::System,
            "geli.zuordnung.aufheben",
            &command,
        )
        .await
        .unwrap();
    }
    let pending = c.store.pending_now(100).await.unwrap();
    let notices: Vec<_> = pending
        .iter()
        .filter(|m| m.message_type.as_ref() == "UTILMD" && m.payload["pid"] == 44_038)
        .collect();
    assert_eq!(notices.len(), if bounded { 1 } else { 2 });
    let notice = notices
        .iter()
        .copied()
        .find(|m| m.payload["process_date"] == future.to_string())
        .unwrap();
    if !bounded {
        use mako_engine::builder::As4Sender as _;
        use makod::as4_evidence::DeliveryKind;
        let second = notices
            .iter()
            .copied()
            .find(|m| m.payload["process_date"] == exclusive_end.to_string())
            .unwrap();
        assert_eq!(second.recipient, notice.recipient);
        assert_ne!(second.causation_event_id, notice.causation_event_id);
        let receipt = |cause| evidence.displacement_delivery(parent, 44_038, cause, LFN_MP);
        assert!(receipt(notice.causation_event_id).await.unwrap().is_none());
        let registry = Arc::new(crate::e2e_loopback::hosted_registry(GNB_MP, LFN_MP));
        let sender = crate::e2e_loopback::local_sender(&c.store, &registry);
        sender.send(notice).await.unwrap();
        sender.send(notice).await.unwrap();
        let local = receipt(notice.causation_event_id).await.unwrap().unwrap();
        assert_eq!(local.kind, DeliveryKind::Local);
        assert_eq!(local.outbox_id, notice.message_id);
        assert!(receipt(second.causation_event_id).await.unwrap().is_none());
        crate::as4_security::deliver_with_receipt(&c.store, second, &registry).await;
        let signed = receipt(second.causation_event_id).await.unwrap().unwrap();
        assert_eq!(signed.kind, DeliveryKind::SignedAs4);
        assert_eq!(signed.outbox_id, second.message_id);
        let other_tenant = makod::as4_evidence::As4Evidence::new(
            c.store.as_ref().clone(),
            TenantId::from_tenant("separate-operator"),
        );
        assert!(
            other_tenant
                .displacement_delivery(parent, 44_038, second.causation_event_id, LFN_MP)
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            receipt(notice.causation_event_id).await.unwrap(),
            Some(local)
        );
        assert!(
            evidence
                .displacement_delivery(parent, 44_038, second.causation_event_id, LF_MP)
                .await
                .is_err()
        );
        crate::as4_security::deliver_with_receipt(&c.store, notice, &registry).await;
        assert_eq!(
            receipt(notice.causation_event_id)
                .await
                .unwrap()
                .unwrap()
                .kind,
            DeliveryKind::SignedAs4
        );
    }
    let event = c
        .events_of(parent)
        .await
        .into_iter()
        .find(|e| e.event_id == notice.causation_event_id)
        .unwrap();
    let GasSupplierChangeEvent::MeldungGesendet {
        pid: 44_038,
        original_application,
        ..
    } = event.decode().unwrap()
    else {
        panic!("expected 44038 event")
    };
    assert_eq!(original_application, (!bounded).then_some(original));
    assert!(notice.payload.get("original_application").is_none());
    assert_eq!(notice.recipient.as_ref(), LFN_MP);
    assert_eq!(notice.payload["process_date"], future.to_string());
    assert_eq!(
        gated(notice, &c.registry)
            .detect_pruefidentifikator()
            .unwrap()
            .as_u32(),
        44_038
    );
    assert!(
        mako_geli_gas::GeliGasSupplierChangeWorkflow::on_deadline(
            &d,
            &process.state().await.unwrap()
        )
        .is_none()
    );
}
