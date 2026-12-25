//! MaBiS on both ends of the Lieferantenclearingliste, and on an LF-only
//! deployment.
//!
//! The Lieferant is party to five MaBiS families (Anwendungsübersicht der
//! Prüfidentifikatoren 4.0, sheet „Prüf-ID Prozessschritt"): the LF-SZR on
//! MSCONS 13003 (lfd. Nr. 7080/7160) checked from `E_0007` / `E_0041`, the
//! LF-AASZR on 13023 (9580) checked from `E_0093`, the normierten Profile
//! 13010–13012 (7000–7015) reclaimed from `E_0100`, the Lieferantenclearingliste
//! 55065 (7110/7190) and the LF-AACL 55201 (9610), answered by 55066 / 55202.
//! A `rollen = [lf-strom]` deployment routes all of them and none of the
//! Netzbetreiber's — 55235–55237 run NB → NB / NB → ÜNB (19120–19190).
//!
//! The Netzbetreiber distributes 55065 / 55201 itself (`mabis.liste.senden`),
//! and the Lieferant's Korrekturliste resumes that process by the Listennummer
//! it echoes in `SG6 RFF+TN` (UTILMD AHB Strom 2.2 Kap. 13.2, Bedingung `[631]`,
//! S. 843), its codes checked against the tree the list's Anforderungsart
//! selects (EBD 4.3 Kap. 7.14.2, S. 445: `E_0047` for an Einzelanforderung).

use std::collections::BTreeSet;
use std::sync::Arc;

use edi_energy::EdiEnergyMessage as _;
use mako_engine::event_store::EventStore as _;
use mako_engine::ids::{StreamId, TenantId};
use mako_engine::marktrolle::DeploymentRoles;
use mako_engine::outbox::OutboxStore as _;
use mako_engine::pid_router::PidRouter;
use mako_engine::process::Process;
use mako_engine::registry::ProcessRegistry as _;
use mako_engine::store_slatedb::SlateDbStore;
use mako_engine::workflow::Workflow as _;
use mako_mabis::listenabgleich::{
    Anforderungsart, ListenabgleichCommand, ListenabgleichState, MabisListenabgleichWorkflow,
};
use makod::deployment::Rolle;
use makod::ingest_dispatcher::{EdifactIngestDispatcher, IngestOutcome};

const LF_MP: &str = "9900357000004";
const NB_MP: &str = "9900000000003";
const MABIS_ZP: &str = "DE0004096999000000000000000000009";
const MALO: &str = "51238696012";

/// The router a deployment declaring `rollen` builds under `roles`.
fn router_for(rollen: &[Rolle], roles: &DeploymentRoles) -> PidRouter {
    let rollen: BTreeSet<Rolle> = rollen.iter().copied().collect();
    let mut router = PidRouter::new();
    for module in makod::startup::modules_for(&rollen) {
        module.register_pids_with_roles(&mut router, roles);
    }
    router
}

/// The newest profile's skeleton of `pid`, from `sender` to `receiver`.
fn skeleton(pid: u32, sender: &str, receiver: &str) -> String {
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

fn parse(wire: &str) -> edi_energy::AnyMessage {
    edi_energy::parse(wire.as_bytes()).unwrap_or_else(|e| panic!("parses: {e}\n{wire}"))
}

pub(super) async fn state_for(
    own: &str,
    rolle: &str,
) -> (
    makod::commands_api::CommandsApiState,
    EdifactIngestDispatcher,
) {
    use makod::{
        cedar_authz::{CedarAuthorizer, DefaultPolicy},
        commands_api::CommandsApiState,
        malo_cache::{MaloIdentResultCache, SlateDbMaloCache},
    };
    let store = SlateDbStore::open_in_memory()
        .await
        .expect("in-memory store");
    let tenant_id = TenantId::from_tenant(own);
    let dispatcher = EdifactIngestDispatcher::new(
        Arc::new(store.clone()),
        store.as_snapshot_store(),
        100,
        tenant_id,
    );
    let cedar = Arc::new(
        CedarAuthorizer::new(vec![], None, None, None, DefaultPolicy::PermitAll)
            .expect("cedar build"),
    );
    let state = CommandsApiState {
        tenant_id,
        tenant: "stadtwerke-test".to_owned(),
        parties: Arc::new(
            makod::party_registry::MpIdRegistry::from_config(&[makod::config::PartyConfig {
                mp_id: own.to_owned(),
                roles: vec![if rolle == "ÜNB" { "UNB" } else { rolle }.to_owned()],
                primary: true,
                agency: None,
                as4: None,
            }])
            .unwrap(),
        ),
        configured_marktrollen: vec![rolle.to_owned()],
        max_body_bytes: 1_048_576,
        snapshot_interval: 100,
        cedar,
        snapshot_store: store.as_snapshot_store(),
        malo_cache: Arc::new(SlateDbMaloCache::new(store.clone(), tenant_id)),
        maloid_result_cache: MaloIdentResultCache::new(store.clone()),
        store: Arc::new(store),
        marktd_client: None,
    };
    let dispatcher = dispatcher.with_mp_id_registry(state.parties.clone());
    (state, dispatcher)
}

/// Every process of `workflow` correlated under `key`.
async fn processes_on(
    state: &makod::commands_api::CommandsApiState,
    key: &str,
    workflow: &str,
) -> Vec<mako_engine::ids::ProcessIdentity> {
    state
        .store
        .as_process_registry()
        .lookup_correlated(state.tenant_id, key)
        .await
        .expect("lookup")
        .into_iter()
        .filter(|id| id.workflow_id.name.as_ref() == workflow)
        .collect()
}

// ── An LF-only deployment ────────────────────────────────────────────────────

/// A `rollen = [lf-strom]` deployment routes every MaBiS PID the Lieferant is
/// party to, under the workflow the Netzbetreiber's registration names, and
/// none that runs between network operators, the BKV or the BIKO.
#[test]
fn an_lf_strom_deployment_routes_the_mabis_pids_it_is_party_to() {
    let router = router_for(&[Rolle::LfStrom], &DeploymentRoles::lf());
    for (pid, workflow) in [
        (13_003, "mabis-billing"),
        (13_023, "mabis-billing"),
        (13_010, "mabis-profile"),
        (13_011, "mabis-profile"),
        (13_012, "mabis-profile"),
        (55_065, "mabis-listenabgleich"),
        (55_201, "mabis-listenabgleich"),
        (55_073, "mabis-clearingliste"),
        (55_062, "mabis-zp-lifecycle"),
        (55_199, "mabis-zp-lifecycle"),
    ] {
        assert_eq!(router.route(pid), Some(workflow), "{pid}");
    }
    for pid in [
        55_235, 55_236, 55_237, 55_195, 55_223, 55_071, 55_203, 55_064, 21_003, 13_020, 17_207,
    ] {
        assert_eq!(
            router.route(pid),
            None,
            "{pid} is not addressed to a Lieferant"
        );
    }
}

async fn lf_assessment(
    state: &makod::commands_api::CommandsApiState,
    data: &mako_mabis::bilanzkreisabrechnung::BillingData,
    tree: &str,
) {
    let point = data.mabis_zp.as_str();
    let month = data.bilanzierungsmonat.as_str();
    let version = data.hoechste_version().unwrap().as_str().replace('+', "?+");
    let message = format!(
        "UNH+PM1+IFTSTA:D:18A:UN:2.1'BGM+Z03+PM1'DTM+137:202612051200?+00:303'NAD+MR+{NB_MP}::293'NAD+MS+{LF_MP}::293'EQD+Z01+1'RFF+Z13:21000'RFF+AUU:{version}'LOC+172+{point}'DTM+492:{month}:610'DTM+334:20261204120000?+00:304'STS+Z01+Z07+A06:{tree}'UNT+13+PM1'"
    );
    makod::commands_api::dispatch_command(
        state,
        mako_engine::envelope::Akteur::System,
        "mabis.abrechnung.daten-einreichen",
        &serde_json::json!({"message":message}),
    )
    .await
    .unwrap();
}

/// An LF-SZR reaches its settlement on an LF deployment and the Lieferant
/// answers it from `E_0007` (EBD 4.3 Kap. 7.12.1), on its own IFTSTA 21000
/// (Anwendungsübersicht 4.0 lfd. Nr. 7090, LF an NB). The normierten Profile
/// reach `mabis-profile` there too.
#[tokio::test]
async fn an_lf_szr_reaches_the_lf_and_is_answered_from_e_0007() {
    use mako_mabis::{BillingState, MabisBillingWorkflow};
    let (state, dispatcher) = state_for(LF_MP, "LF").await;
    let router = router_for(&[Rolle::LfStrom], &DeploymentRoles::lf());
    const ZP: &str = "DE00056266802AO6G56M11SN51G21M24S";

    // The 13003 column carries no `CCI` (MSCONS AHB 3.2 Kap. 8.3.3): the
    // series is the one the NB activated the MaBiS-ZP for, the LF-SZR
    // (Kategorie A).
    aktiviere(
        &state,
        ZP,
        mako_mabis::ZpSerie::LieferantensummenzeitreiheNb,
        NB_MP,
        LF_MP,
    )
    .await;
    let wire = skeleton(13_003, NB_MP, LF_MP);
    assert!(
        !wire.contains("CCI+"),
        "the 13003 column has no CCI: {wire}"
    );
    let workflow = router.route(13_003).expect("routed on the LF deployment");
    let outcome = dispatcher
        .dispatch(
            &parse(&wire),
            workflow,
            13_003,
            time::OffsetDateTime::now_utc(),
        )
        .await;
    assert!(
        matches!(outcome, Ok(IngestOutcome::Spawned { .. })),
        "13003: {outcome:?}"
    );

    let ids = processes_on(&state, ZP, "mabis-billing").await;
    assert_eq!(ids.len(), 1, "one settlement on the MaBiS-Zählpunkt");
    let process =
        Process::<MabisBillingWorkflow, _>::from_identity(state.store.clone(), ids[0].clone());
    let BillingState::Offen(data) = process.state().await.expect("state") else {
        panic!("the LF-SZR opened its settlement");
    };
    lf_assessment(&state, &data, "E_0007").await;

    let profil = parse(&skeleton(13_010, NB_MP, LF_MP));
    let outcome = dispatcher
        .dispatch(
            &profil,
            router.route(13_010).expect("routed"),
            13_010,
            time::OffsetDateTime::now_utc(),
        )
        .await;
    assert!(
        matches!(outcome, Ok(IngestOutcome::Spawned { .. })),
        "13010: {outcome:?}"
    );
}

/// A valid LF-AASZR reaches the LF's settlement and is answered from `E_0093`
/// (EBD 4.3, „LF-AASZR prüfen") on 21000 (Anwendungsübersicht 4.0 lfd. Nr.
/// 9590). The 13023 column carries no `CCI` (MSCONS AHB 3.2 Kap. 8.3.3, S.
/// 94–97): its PID alone names the series — one row, NB an LF, LF-AASZR (Kap.
/// 8.3.2, S. 93), so the skeleton goes in unchanged.
#[tokio::test]
async fn an_lf_aaszr_reaches_the_lf_and_is_answered_from_e_0093() {
    use mako_mabis::{BillingState, MabisBillingWorkflow};
    let (state, dispatcher) = state_for(LF_MP, "LF").await;
    let router = router_for(&[Rolle::LfStrom], &DeploymentRoles::lf());
    const ZP: &str = "DE00056266802AO6G56M11SN51G21M24S";

    let wire = skeleton(13_023, NB_MP, LF_MP);
    assert!(wire.contains(&format!("LOC+172+{ZP}'")), "{wire}");
    assert!(
        !wire.contains("CCI+"),
        "the 13023 column has no CCI: {wire}"
    );
    let workflow = router.route(13_023).expect("routed on the LF deployment");
    let outcome = dispatcher
        .dispatch(
            &parse(&wire),
            workflow,
            13_023,
            time::OffsetDateTime::now_utc(),
        )
        .await;
    assert!(
        matches!(outcome, Ok(IngestOutcome::Spawned { .. })),
        "13023: {outcome:?}"
    );

    let ids = processes_on(&state, ZP, "mabis-billing").await;
    assert_eq!(ids.len(), 1, "one settlement on the MaBiS-Zählpunkt");
    let process =
        Process::<MabisBillingWorkflow, _>::from_identity(state.store.clone(), ids[0].clone());
    let BillingState::Offen(data) = process.state().await.expect("state") else {
        panic!("the LF-AASZR opened its settlement");
    };
    assert_eq!(
        data.zeitreihe.familie(),
        mako_mabis::Familie::LfAaszr,
        "13023 is the LF-AASZR"
    );
    lf_assessment(&state, &data, "E_0093").await;
}

/// A Lieferantenclearingliste reaches the LF's `mabis-listenabgleich` and is
/// answered with a 55066 out of `E_0049` when the list serves an Abonnement.
#[tokio::test]
async fn a_lieferantenclearingliste_reaches_the_lf_and_is_answered_by_55066() {
    let (state, dispatcher) = state_for(LF_MP, "LF").await;
    let router = router_for(&[Rolle::LfStrom], &DeploymentRoles::lf());
    for (pid, antwort) in [(55_065_u32, 55_066_u64), (55_201, 55_202)] {
        let doc = format!("ORDER-{pid}");
        issue_list_order(
            &state,
            order_pid(pid),
            NB_MP,
            &doc,
            "start",
            serde_json::json!({"meldepunkt":MABIS_ZP,"ausfuehrungsdatum":"2026-01-01"}),
        )
        .await;
        let wire = set_element(&skeleton(pid, NB_MP, LF_MP), "LOC+Z15+", MABIS_ZP);
        let wire = set_element(&wire, "RFF+AAV:", &doc);
        let msg = parse(&wire);
        let workflow = router.route(pid).expect("the LF receives the list");
        let outcome = dispatcher
            .dispatch(&msg, workflow, pid, time::OffsetDateTime::now_utc())
            .await
            .expect("dispatch");
        assert!(
            matches!(outcome, IngestOutcome::Spawned { .. }),
            "{pid}: {outcome:?}"
        );

        let mut command = serde_json::json!({
            "pid": pid, "sender_mp_id": NB_MP, "listennummer": "VORGANG0001",
            "sender_rolle": "NB",
            "anforderungsart": "abonnement",
            "positionen": {"malo": MALO, "grund":"daten_fehlerhaft"},
        });
        makod::commands_api::dispatch_command(
            &state,
            mako_engine::envelope::Akteur::System,
            "mabis.liste.korrigieren",
            &command,
        )
        .await
        .expect_err("a malformed position list must leave the assessment open");
        command["positionen"] = serde_json::json!([{"malo": MALO, "grund": "daten_fehlerhaft", "referenz_vorgangsnummer": "ORIGINAL-1"}]);
        let answered = makod::commands_api::dispatch_command(
            &state,
            mako_engine::envelope::Akteur::System,
            "mabis.liste.korrigieren",
            &command,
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
        let pending = state.store.pending_now(10).await.expect("outbox");
        let reply = pending
            .iter()
            .find(|p| p.payload["pid"] == antwort)
            .unwrap_or_else(|| panic!("{antwort} is written"));
        let tree = if pid == 55_065 { "E_0049" } else { "E_0096" };
        assert_eq!(reply.payload["antwort_codeliste"], tree);
        assert_eq!(reply.payload["zeitreihen_version"], "20260930220000+00");
    }
}

// ── The Netzbetreiber's list ─────────────────────────────────────────────────

fn liste(pid: u32, listennummer: &str) -> serde_json::Value {
    let member = if pid == 55_201 {
        serde_json::json!({
            "malo": MALO,
            "stammdaten": { "bloecke": [{
                "seq": "Z01", "segmente": [
                    { "tag": "RFF", "elemente": [["Z18", MALO]] },
                    { "tag": "QTY", "elemente": [["Z32", "3500", "KWH"]] },
                    { "tag": "CCI", "elemente": [["Z19"], [], ["11XBK-LF-------9"]] },
                    { "tag": "CCI", "elemente": [["Z20"], [], ["11YR00000000000U"]] },
                    { "tag": "CCI", "elemente": [["15"], [], ["Z21"]] },
                    { "tag": "CAV", "elemente": [["LGS"]] }
                ]
            }] }
        })
    } else {
        serde_json::json!({
            "malo": MALO,
            "bilanzierungsbeginn": "202608312200",
            "stammdaten": { "bloecke": [
                { "seq": "Z01", "segmente": [
                    { "tag": "RFF", "elemente": [["Z18", MALO]] },
                    { "tag": "QTY", "elemente": [["Z07", "3500", "KWH"]] },
                    { "tag": "CCI", "elemente": [["Z18"], [], ["10YDE-RWENET---I"]] },
                    { "tag": "CCI", "elemente": [["Z19"], [], ["11XBK-LF-------9"]] },
                    { "tag": "CCI", "elemente": [["Z20"], [], ["11YR00000000000U"]] },
                    { "tag": "CCI", "elemente": [["15"], [], ["Z21"]] },
                    { "tag": "CAV", "elemente": [["LGS"]] },
                ]},
            ]},
        })
    };
    serde_json::json!({
        "pid": pid,
        "anforderungsart": "einzelanforderung",
        "anfrage_referenz": format!("ORDER-{pid}"),
        "receiver_mp_id": LF_MP,
        "bilanzierungsmonat": "2026-09",
        "listennummer": listennummer,
        "mabis_zp_id": MABIS_ZP,
        "zeitreihen_version": "20261005090000+00",
        "mitglieder": [member],
    })
}

fn order_pid(list_pid: u32) -> u32 {
    match list_pid {
        55065 => 17202,
        55067 => 17203,
        55070 => 17204,
        55069 => 17205,
        55195 => 17206,
        55201 => 17210,
        _ => panic!("independent list"),
    }
}

async fn issue_list_order(
    state: &makod::commands_api::CommandsApiState,
    pid: u32,
    receiver: &str,
    doc: &str,
    op: &str,
    details: serde_json::Value,
) -> edi_energy::AnyMessage {
    let mut details = details;
    if matches!(pid, 17202 | 17203) && details.get("list_issuer_role").is_none() {
        details["list_issuer_role"] = "NB".into();
    }
    let reply=makod::commands_api::dispatch_command(state,mako_engine::envelope::Akteur::System,"mabis.list.order",&serde_json::json!({"pid":pid,"document":doc,"receiver_mp_id":receiver,"operation":op,"details":details})).await.unwrap_or_else(|e|panic!("{pid} {op}: {e:?}"));
    let makod::commands_api::DispatchOutcome::Spawned { process_id } = reply else {
        panic!("expected a new list order")
    };
    let order = state
        .store
        .pending_now(100)
        .await
        .unwrap()
        .into_iter()
        .find(|m| m.process_id == process_id && m.payload["pid"] == pid)
        .unwrap();
    let wire = makod::edifact_renderer::render_to_wire_bytes(&order, &state.parties).unwrap();
    edi_energy::parse(&wire.bytes).unwrap()
}

async fn deliver_list_order(
    requester: &makod::commands_api::CommandsApiState,
    ingest: &EdifactIngestDispatcher,
    list_pid: u32,
    issuer: &str,
    doc: &str,
) {
    let pid = order_pid(list_pid);
    let order=issue_list_order(requester,pid,issuer,doc,"once",serde_json::json!({"meldepunkt":MABIS_ZP,"version":"20261005090000+00","zeitintervall":"202609"})).await;
    let outcome = ingest
        .dispatch(
            &order,
            "mabis-anforderung",
            pid,
            time::OffsetDateTime::now_utc(),
        )
        .await
        .unwrap();
    assert!(
        matches!(outcome, IngestOutcome::Spawned { .. }),
        "{outcome:?}"
    );
}

/// The NB sends a 55065 and the process waits for the Korrekturliste; the
/// list it writes is a Listennachricht naming the Anfrage and the member.
#[tokio::test]
async fn an_nb_sends_a_55065_and_waits_for_the_korrekturliste() {
    let (state, ingest) = state_for(NB_MP, "NB").await;
    let (lf, _) = state_for(LF_MP, "LF").await;
    deliver_list_order(&lf, &ingest, 55065, NB_MP, "ORDER-55065").await;
    let outcome = makod::commands_api::dispatch_command(
        &state,
        mako_engine::envelope::Akteur::System,
        "mabis.liste.senden",
        &liste(55_065, "LCL-2026-09-1"),
    )
    .await
    .unwrap_or_else(|e| panic!("mabis.liste.senden: {e:?}"));
    assert!(
        matches!(
            outcome,
            makod::commands_api::DispatchOutcome::Spawned { .. }
        ),
        "{outcome:?}"
    );
    let ids = processes_on(
        &state,
        &mako_mabis::listenabgleich::liste_key(55_065, NB_MP, LF_MP, "LCL-2026-09-1"),
        "mabis-listenabgleich",
    )
    .await;
    assert_eq!(ids.len(), 1);
    let process = Process::<MabisListenabgleichWorkflow, _>::from_identity(
        state.store.clone(),
        ids[0].clone(),
    );
    assert_eq!(
        process.state().await.expect("state").label(),
        "ListeGesendet"
    );
    let lists: Vec<_> = state
        .store
        .pending_now(20)
        .await
        .unwrap()
        .into_iter()
        .filter(|m| m.payload["pid"] == 55065)
        .collect();
    assert_eq!(lists.len(), 1);
    assert_eq!(lists[0].payload["anfrage_referenz"], "ORDER-55065");
}

const TSO_MP: &str = "9900000000002";

/// UTILMD AHB Strom 2.2 ch. 13.7 pp. 875–882: the ÜNB's view of a consuming MaLo.
fn balancing_area_member() -> serde_json::Value {
    serde_json::json!({
        "malo": MALO, "bilanzierungsbeginn": "202608312200",
        "vorgangsnummer": "ENTRY-1",
        "stammdaten": {"bloecke": [{"seq":"Z01","segmente":[
            {"tag":"RFF","elemente":[["Z18",MALO]]},
            {"tag":"QTY","elemente":[["Z07","3500","KWH"]]},
            {"tag":"CCI","elemente":[["Z30"],[],["Z07"]]},
            {"tag":"CCI","elemente":[[],[],["ZB3"]]},
            {"tag":"CAV","elemente":[["Z89",LF_MP]]},
            {"tag":"CAV","elemente":[["Z90",TSO_MP]]},
            {"tag":"CCI","elemente":[["Z18"],[],["10YDE-RWENET---I"]]},
            {"tag":"CCI","elemente":[["Z19"],[],["11XBK-LF-------9"]]},
            {"tag":"CCI","elemente":[["Z20"],[],["11YR00000000000U"]]},
            {"tag":"CCI","elemente":[["15"],[],["Z21"]]},
            {"tag":"CAV","elemente":[["LGS"]]},
            {"tag":"CCI","elemente":[["6"],[],["ZA9"]]},
            {"tag":"CCI","elemente":[[],[],["ZC0"]]}
        ]},{"seq":"Z02","segmente":[
            {"tag":"RFF","elemente":[["Z18",MALO]]},
            {"tag":"PIA","elemente":[["5"],["1-1:1.29.0","SRW"]]}
        ]}]}
    })
}

#[tokio::test]
async fn the_tso_receives_only_the_correction_to_its_issued_list() {
    let (tso, tso_ingest) = state_for(TSO_MP, "UNB").await;
    let (mut nb, _) = state_for(NB_MP, "NB").await;
    nb.tenant_id = tso.tenant_id;
    nb.store = tso.store.clone();
    nb.snapshot_store = tso.snapshot_store.clone();
    let nb_ingest = EdifactIngestDispatcher::new(
        nb.store.clone(),
        nb.snapshot_store.clone(),
        100,
        nb.tenant_id,
    )
    .with_mp_id_registry(nb.parties.clone());
    deliver_list_order(&nb, &tso_ingest, 55195, TSO_MP, "ORDER-55195").await;
    for pid in [55_195, 55_223] {
        let mut list = liste(pid, "SEPTEMBER");
        list["receiver_mp_id"] = serde_json::json!(NB_MP);
        if pid == 55_195 {
            list["mitglieder"] = serde_json::json!([balancing_area_member()]);
        } else {
            list.as_object_mut().unwrap().remove("anfrage_referenz");
            list.as_object_mut().unwrap().remove("anforderungsart");
            list["mitglieder"] = serde_json::json!([
                {"tranche": MALO, "vorgangsnummer": "ENTRY-1", "dzue_reason": "master_data"},
                {"malo": "51238696781", "vorgangsnummer":"ENTRY-2", "dzue_reason": "values"}
            ]);
        }
        for (issuer, is_tso) in [(&nb, false), (&tso, true)] {
            let result = makod::commands_api::dispatch_command(
                issuer,
                mako_engine::envelope::Akteur::System,
                "mabis.liste.senden",
                &list,
            )
            .await;
            if is_tso {
                result.unwrap_or_else(|e| panic!("issue {pid}: {e:?}"));
            } else {
                result.expect_err("the NB cannot issue the ÜNB's list");
            }
        }
        let issued = tso
            .store
            .pending_now(100)
            .await
            .unwrap()
            .into_iter()
            .find(|msg| msg.payload["pid"] == pid)
            .unwrap();
        let wire = makod::edifact_renderer::render_to_wire_bytes(&issued, &tso.parties).unwrap();
        let text = String::from_utf8_lossy(&wire.bytes);
        if pid == 55_223 {
            for segment in ["BGM+Z37+", "STS+7++ZP3'", "STS+7++ZP4'", "LOC+Z21+"] {
                assert!(text.contains(segment), "{segment}: {text}");
            }
            // Keep the segment count constant: now the first member has both locations and the second has neither.
            let tranche = format!("LOC+Z21+{MALO}'");
            let malo = "LOC+Z16+51238696781'";
            let invalid =
                text.replacen(malo, "", 1)
                    .replacen(&tranche, &format!("{malo}{tranche}"), 1);
            let report = parse(&invalid)
                .validate_on_date(time::macros::date!(2026 - 10 - 01))
                .unwrap();
            let errors: Vec<_> = report.errors().iter().map(ToString::to_string).collect();
            for issue in [
                "is present but its Voraussetzung",
                "is Muss for 55223 in SG4 but missing",
            ] {
                assert!(
                    errors
                        .iter()
                        .any(|e| e.contains("SG5") && e.contains(issue)),
                    "{errors:?}"
                );
            }
            assert!(!text.contains("RFF+AAV"));
        }
        let received = nb_ingest
            .dispatch(
                &parse(&text),
                "mabis-listenabgleich",
                pid,
                time::OffsetDateTime::now_utc(),
            )
            .await
            .unwrap();
        assert!(
            matches!(received, IngestOutcome::Spawned { .. }),
            "{received:?}"
        );
    }
    // Both families share parties and a list number, so only the original PID distinguishes them.
    for (pid, reply, tree) in [(55_195, 55_196, "E_0017"), (55_223, 55_224, "E_0070")] {
        let other_pid = if pid == 55_195 { 55_223 } else { 55_195 };
        let other = processes_on(
            &tso,
            &mako_mabis::listenabgleich::liste_key(other_pid, TSO_MP, NB_MP, "SEPTEMBER"),
            "mabis-listenabgleich",
        )
        .await;
        assert_eq!(other.len(), 1);
        let other_stream = StreamId::for_process(tso.tenant_id, &other[0].process_id);
        let other_before = tso.store.load(&other_stream).await.unwrap();
        let mut position = if pid == 55_195 {
            balancing_area_member()
        } else {
            serde_json::json!({"tranche": MALO})
        };
        if pid == 55_195 {
            position["stammdaten"]["sg6"] = serde_json::json!([
                {"tag":"RFF","elemente":[["Z22"]]},
                {"tag":"DTM","elemente":[["Z15","202608312200+00","303"]]}
            ]);
            position["stammdaten"]["bloecke"]
                .as_array_mut()
                .unwrap()
                .insert(
                    1,
                    serde_json::json!({
                        "seq":"Z29", "segmente":[
                            {"tag":"RFF","elemente":[["Z18",MALO]]},
                            {"tag":"QTY","elemente":[["Z07","3450","KWH"]]}
                        ]
                    }),
                );
        }
        position["grund"] = serde_json::json!(if pid == 55_195 {
            "daten_fehlerhaft"
        } else {
            "malo_unbekannt"
        });
        position["referenz_vorgangsnummer"] = serde_json::json!("ENTRY-1");
        position.as_object_mut().unwrap().remove("vorgangsnummer");
        let command = serde_json::json!({"pid": pid, "listennummer":"SEPTEMBER", "sender_mp_id":TSO_MP, "anforderungsart":"einzelanforderung", "positionen":[position]});
        let mut misspelt = command.clone();
        misspelt["positionen"][0]["bilanzierungsbegin"] = serde_json::json!("202609010000");
        let err = makod::commands_api::dispatch_command(
            &nb,
            mako_engine::envelope::Akteur::System,
            "mabis.liste.korrigieren",
            &misspelt,
        )
        .await
        .expect_err("unknown correction member field");
        assert!(format!("{err:?}").contains("bilanzierungsbegin"));
        makod::commands_api::dispatch_command(
            &nb,
            mako_engine::envelope::Akteur::System,
            "mabis.liste.korrigieren",
            &command,
        )
        .await
        .unwrap_or_else(|e| panic!("respond with {reply}: {e:?}"));
        let response = nb
            .store
            .pending_now(100)
            .await
            .unwrap()
            .into_iter()
            .find(|msg| msg.payload["pid"] == reply)
            .unwrap();
        let wire = makod::edifact_renderer::render_to_wire_bytes(&response, &nb.parties).unwrap();
        let text = String::from_utf8_lossy(&wire.bytes);
        assert!(
            text.contains(tree)
                && text.contains("RFF+TN:SEPTEMBER'")
                && text.contains("RFF+TN:ENTRY-1'"),
            "{text}"
        );
        if pid == 55_195 {
            assert!(
                text.contains("SEQ+Z29'") && text.contains("QTY+Z07:3450:KWH'"),
                "{text}"
            );
        }
        let ids = processes_on(
            &tso,
            &mako_mabis::listenabgleich::liste_key(pid, TSO_MP, NB_MP, "SEPTEMBER"),
            "mabis-listenabgleich",
        )
        .await;
        assert_eq!(ids.len(), 1);
        let stream = StreamId::for_process(tso.tenant_id, &ids[0].process_id);
        let before = tso.store.load(&stream).await.unwrap().len();
        // Both original parties belong to the list identity; a shared number is insufficient.
        for (qualifier, original) in [("MS", NB_MP), ("MR", TSO_MP)] {
            let mismatched = text
                .replacen(&format!("+{original}:500"), &format!("+{LF_MP}:500"), 1)
                .replacen(
                    &format!("NAD+{qualifier}+{original}::"),
                    &format!("NAD+{qualifier}+{LF_MP}::"),
                    1,
                );
            assert_ne!(mismatched, text);
            let outcome = tso_ingest
                .dispatch(
                    &parse(&mismatched),
                    "mabis-listenabgleich",
                    reply,
                    time::OffsetDateTime::now_utc(),
                )
                .await
                .unwrap();
            assert!(
                matches!(outcome, IngestOutcome::Skipped { .. }),
                "{outcome:?}"
            );
            assert_eq!(tso.store.load(&stream).await.unwrap().len(), before);
        }
        for (original, conflicting) in [
            ("DTM+157:202609", "DTM+157:202608"),
            (
                "LOC+Z15+DE0004096999000000000000000000009",
                "LOC+Z15+DE0000000000000000000000000000042",
            ),
            ("RFF+AUU:20261005090000", "RFF+AUU:20261005090100"),
        ] {
            let mismatch = text.replacen(original, conflicting, 1);
            assert_ne!(mismatch, text);
            let result = tso_ingest
                .dispatch(
                    &parse(&mismatch),
                    "mabis-listenabgleich",
                    reply,
                    time::OffsetDateTime::now_utc(),
                )
                .await;
            assert!(
                result.is_err() || matches!(result, Ok(IngestOutcome::Skipped { .. })),
                "{result:?}"
            );
            assert_eq!(tso.store.load(&stream).await.unwrap().len(), before);
        }
        let resumed = tso_ingest
            .dispatch(
                &parse(&text),
                "mabis-listenabgleich",
                reply,
                time::OffsetDateTime::now_utc(),
            )
            .await
            .unwrap();
        assert!(
            matches!(resumed, IngestOutcome::Dispatched { .. }),
            "{resumed:?}"
        );
        let events = tso
            .store
            .load(&StreamId::for_process(tso.tenant_id, &ids[0].process_id))
            .await
            .unwrap();
        assert_eq!(events.len(), before + 1);
        let other_after = tso.store.load(&other_stream).await.unwrap();
        assert_eq!(other_after.len(), other_before.len());
        assert!(
            other_after
                .iter()
                .zip(&other_before)
                .all(|(after, before)| after.event_id == before.event_id)
        );
        let event = events
            .iter()
            .find(|e| e.event_type.as_ref() == "MabisKorrekturErhalten")
            .unwrap();
        let mut extended = event.payload.clone();
        extended["data"]["member_segments"][0]["extra"] = serde_json::json!(true);
        let recovered: mako_mabis::listenabgleich::ListenabgleichEvent =
            serde_json::from_value(extended).unwrap();
        assert_eq!(serde_json::to_value(recovered).unwrap(), event.payload);
        let evidence = &event.payload["data"]["member_segments"];
        let expected = if pid == 55_195 {
            serde_json::json!({"tag":"QTY","elements":[["Z07","3450","KWH"]]})
        } else {
            serde_json::json!({"tag":"LOC","elements":[["Z21"],[MALO]]})
        };
        assert!(
            evidence
                .as_array()
                .is_some_and(|segments| segments.contains(&expected)),
            "{evidence}"
        );
        let process = Process::<MabisListenabgleichWorkflow, _>::from_identity(
            tso.store.clone(),
            ids[0].clone(),
        );
        assert!(matches!(
            process.state().await.unwrap(),
            ListenabgleichState::Korrigiert { korrekturen: 1, .. }
        ));
    }
}

/// UTILMD AHB Strom 2.2 ch. 13.8 pp. 893–895: a whole-list refusal puts the decision on the head.
#[tokio::test]
async fn a_dzue_whole_list_refusal_retains_the_original_address() {
    let (nb, ingest) = state_for(NB_MP, "NB").await;
    assert!(
        makod::commands_api::validate_command(
            "mabis.liste.senden",
            Some("ÜNB"),
            &["UNB".to_owned()]
        )
        .is_ok()
    );
    let msg = parse(&skeleton(55_223, TSO_MP, NB_MP));
    let received = ingest
        .dispatch(
            &msg,
            "mabis-listenabgleich",
            55_223,
            time::OffsetDateTime::now_utc(),
        )
        .await
        .unwrap();
    assert!(matches!(received, IngestOutcome::Spawned { .. }));
    let mut command = serde_json::json!({"pid": 55_223, "listennummer":"VORGANG0001",
        "sender_mp_id":LF_MP, "innerhalb_clearingphase":false});
    for issuer in [LF_MP, TSO_MP] {
        command["sender_mp_id"] = serde_json::json!(issuer);
        let result = makod::commands_api::dispatch_command(
            &nb,
            mako_engine::envelope::Akteur::System,
            "mabis.liste.ablehnen",
            &command,
        )
        .await;
        if issuer == TSO_MP {
            result.expect("the NB can refuse this TSO's list");
        } else {
            result.expect_err("the other address did not issue this list");
            assert!(
                nb.store
                    .pending_now(10)
                    .await
                    .unwrap()
                    .iter()
                    .all(|m| m.payload["pid"] != 55_224)
            );
        }
    }
    let pending = nb.store.pending_now(10).await.unwrap();
    let answer = pending
        .iter()
        .find(|msg| msg.payload["pid"] == 55_224)
        .unwrap();
    let wire = makod::edifact_renderer::render_to_wire_bytes(answer, &nb.parties).unwrap();
    let text = String::from_utf8_lossy(&wire.bytes);
    assert!(
        text.contains("BGM+Z37+")
            && text.contains("IDE+Z01+VORGANG0001-A'STS+E01++A01:E_0070'")
            && text.contains("RFF+TN:VORGANG0001'"),
        "{text}"
    );
    assert!(!text.contains("IDE+24+"));
}

/// The Lieferant's own rendering of its Korrekturliste, from the receiver's
/// workflow, as it travels back to the NB.
fn korrekturliste_der_lf(list_pid: u32, listennummer: &str, code: &str) -> edi_energy::AnyMessage {
    let empfangen = MabisListenabgleichWorkflow::handle(
        &ListenabgleichState::New,
        ListenabgleichCommand::ReceiveListe {
            original_order: None,
            pid: mako_engine::types::Pruefidentifikator::new(list_pid).expect("known list PID"),
            sender: mako_engine::types::MarktpartnerCode::new(NB_MP),
            receiver: mako_engine::types::MarktpartnerCode::new(LF_MP),
            billing_period: mako_engine::types::BillingPeriod::new("2026-09"),
            message_ref: mako_engine::types::MessageRef::new("LIST-1"),
            mabis_zaehlpunkt: MABIS_ZP.to_owned(),
            zeitreihen_version: "20261005090000+00".to_owned(),
            listennummer: listennummer.to_owned(),
            validation_passed: true,
            validation_errors: vec![],
        },
    )
    .expect("the LF records the list");
    let state = empfangen
        .events
        .iter()
        .fold(ListenabgleichState::New, MabisListenabgleichWorkflow::apply);
    let positionen = vec![mako_mabis::listenabgleich::Korrekturposition {
        referenz_vorgangsnummer: Some("ORIGINAL-1".to_owned()),
        member: mako_engine::payload::ListenMitglied {
            malo: MALO.to_owned(),
            ..Default::default()
        },
        grund: mako_pruefung::mabis::Korrekturgrund::DatenFehlerhaft,
    }];
    let out = MabisListenabgleichWorkflow::handle(
        &state,
        ListenabgleichCommand::SendKorrektur {
            sender_rolle: "NB".to_owned(),
            anforderungsart: Some(Anforderungsart::Einzelanforderung),
            positionen,
        },
    )
    .expect("the LF answers");
    let pending = &out.outbox[0];
    let msg = mako_engine::outbox::OutboxMessage::new(
        StreamId::new("process/lf"),
        mako_engine::ids::ProcessId::new(),
        TenantId::from_tenant(LF_MP),
        mako_engine::ids::CorrelationId::new(),
        mako_engine::ids::ConversationId::new(),
        mako_engine::ids::EventId::new(),
        "UTILMD",
        NB_MP,
        pending.payload.clone(),
    );
    let registry =
        makod::party_registry::MpIdRegistry::from_config(&[makod::config::PartyConfig {
            mp_id: LF_MP.to_owned(),
            roles: vec!["LF".to_owned()],
            primary: true,
            agency: None,
            as4: None,
        }])
        .expect("one party");
    let wire = makod::edifact_renderer::render_to_wire_bytes(&msg, &registry)
        .expect("the Korrekturliste renders");
    let text = String::from_utf8_lossy(&wire.bytes).into_owned();
    let text = text.replace("STS+E01++A07:E_0047", &format!("STS+E01++{code}:E_0047"));
    parse(&text)
}

/// A 55066 closes the Vorgang, checked against `E_0047`.
#[tokio::test]
async fn a_55066_resumes_the_nbs_list_and_closes_it() {
    let (state, dispatcher) = state_for(NB_MP, "NB").await;
    let (lf, _) = state_for(LF_MP, "LF").await;
    deliver_list_order(&lf, &dispatcher, 55065, NB_MP, "ORDER-55065").await;
    makod::commands_api::dispatch_command(
        &state,
        mako_engine::envelope::Akteur::System,
        "mabis.liste.senden",
        &liste(55_065, "LCL-A"),
    )
    .await
    .expect("the NB sends the list");

    let other_lf = "9900000000002";
    let (other, _) = state_for(other_lf, "LF").await;
    deliver_list_order(&other, &dispatcher, 55065, NB_MP, "ORDER-55065").await;
    let mut second = liste(55_065, "LCL-A");
    second["receiver_mp_id"] = serde_json::json!(other_lf);
    makod::commands_api::dispatch_command(
        &state,
        mako_engine::envelope::Akteur::System,
        "mabis.liste.senden",
        &second,
    )
    .await
    .expect("another supplier can receive the same list number");

    let antwort = korrekturliste_der_lf(55_065, "LCL-A", "A07");
    let outcome = dispatcher
        .dispatch(
            &antwort,
            "mabis-listenabgleich",
            55_066,
            time::OffsetDateTime::now_utc(),
        )
        .await
        .expect("dispatch");
    assert!(
        matches!(outcome, IngestOutcome::Dispatched { .. }),
        "{outcome:?}"
    );

    let ids = processes_on(
        &state,
        &mako_mabis::listenabgleich::liste_key(55_065, NB_MP, LF_MP, "LCL-A"),
        "mabis-listenabgleich",
    )
    .await;
    let process = Process::<MabisListenabgleichWorkflow, _>::from_identity(
        state.store.clone(),
        ids[0].clone(),
    );
    match process.state().await.expect("state") {
        ListenabgleichState::Korrigiert { korrekturen, .. } => assert_eq!(korrekturen, 1),
        other => panic!("expected Korrigiert, got {}", other.label()),
    }
    let others = processes_on(
        &state,
        &mako_mabis::listenabgleich::liste_key(55_065, NB_MP, other_lf, "LCL-A"),
        "mabis-listenabgleich",
    )
    .await;
    let other = Process::<MabisListenabgleichWorkflow, _>::from_identity(
        state.store.clone(),
        others[0].clone(),
    );
    assert!(matches!(
        other.state().await.unwrap(),
        ListenabgleichState::ListeGesendet(_)
    ));
    let events = state
        .store
        .load(&StreamId::for_process(state.tenant_id, &ids[0].process_id))
        .await
        .expect("stream");
    assert!(
        events
            .iter()
            .any(|e| e.event_type.as_ref() == "MabisKorrekturErhalten")
    );
}

/// UTILMD AHB Strom 2.2, consolidated 29 June 2026, ch. 13.2 p. 844 and ch. 13.11 p. 914.
#[tokio::test]
async fn each_list_checks_its_own_member_dates_before_dispatch() {
    let (state, _) = state_for(NB_MP, "NB").await;
    for pid in [55_065, 55_201] {
        let mut order = liste(pid, "LIST-DATE");
        let fields = order["mitglieder"][0].as_object_mut().unwrap();
        if pid == 55_065 {
            fields.remove("bilanzierungsbeginn");
        } else {
            fields.insert("bilanzierungsbeginn".into(), "202608312200".into());
        }
        let result = makod::commands_api::dispatch_command(
            &state,
            mako_engine::envelope::Akteur::System,
            "mabis.liste.senden",
            &order,
        )
        .await;
        assert!(
            matches!(result, Err(makod::commands_api::DispatchError::InvalidPayload(ref reason)) if reason.contains("Bilanzierungsbeginn")),
            "{pid}: {result:?}"
        );
    }
    assert!(state.store.pending_now(10).await.unwrap().is_empty());
}

/// A 55202 answers the LF-AACL even when the same supplier has a 55065 with the same number.
#[tokio::test]
async fn the_answer_pid_selects_the_issued_list_family() {
    let (state, dispatcher) = state_for(NB_MP, "NB").await;
    for pid in [55_065, 55_201] {
        let (lf, _) = state_for(LF_MP, "LF").await;
        deliver_list_order(&lf, &dispatcher, pid, NB_MP, &format!("ORDER-{pid}")).await;
        makod::commands_api::dispatch_command(
            &state,
            mako_engine::envelope::Akteur::System,
            "mabis.liste.senden",
            &liste(pid, "LIST-1"),
        )
        .await
        .expect("each list has its own identity");
    }
    let reply = korrekturliste_der_lf(55_201, "LIST-1", "A07");
    let outcome = dispatcher
        .dispatch(
            &reply,
            "mabis-listenabgleich",
            55_202,
            time::OffsetDateTime::now_utc(),
        )
        .await
        .expect("dispatch");
    assert!(
        matches!(outcome, IngestOutcome::Dispatched { .. }),
        "{outcome:?}"
    );
    for (pid, expected) in [(55_065, "ListeGesendet"), (55_201, "Korrigiert")] {
        let ids = processes_on(
            &state,
            &mako_mabis::listenabgleich::liste_key(pid, NB_MP, LF_MP, "LIST-1"),
            "mabis-listenabgleich",
        )
        .await;
        let [id] = ids.try_into().expect("one issued list per PID");
        let process =
            Process::<MabisListenabgleichWorkflow, _>::from_identity(state.store.clone(), id);
        assert_eq!(process.state().await.unwrap().label(), expected);
    }
}

/// A code outside `E_0047` is refused, and the list stays open for the answer
/// it is owed.
#[tokio::test]
async fn a_code_outside_e_0047_is_refused() {
    let (state, dispatcher) = state_for(NB_MP, "NB").await;
    let (lf, _) = state_for(LF_MP, "LF").await;
    deliver_list_order(&lf, &dispatcher, 55065, NB_MP, "ORDER-55065").await;
    makod::commands_api::dispatch_command(
        &state,
        mako_engine::envelope::Akteur::System,
        "mabis.liste.senden",
        &liste(55_065, "LCL-B"),
    )
    .await
    .expect("the NB sends the list");

    // `A08` exists in no Clearinglisten tree.
    let antwort = korrekturliste_der_lf(55_065, "LCL-B", "A08");
    let outcome = dispatcher
        .dispatch(
            &antwort,
            "mabis-listenabgleich",
            55_066,
            time::OffsetDateTime::now_utc(),
        )
        .await;
    assert!(
        !matches!(outcome, Ok(IngestOutcome::Dispatched { .. })),
        "a code E_0047 does not publish must not close the list: {outcome:?}"
    );
    let ids = processes_on(
        &state,
        &mako_mabis::listenabgleich::liste_key(55_065, NB_MP, LF_MP, "LCL-B"),
        "mabis-listenabgleich",
    )
    .await;
    let process = Process::<MabisListenabgleichWorkflow, _>::from_identity(
        state.store.clone(),
        ids[0].clone(),
    );
    assert_eq!(
        process.state().await.expect("state").label(),
        "ListeGesendet"
    );
}

/// Record the activation of `zp` for `serie` as this deployment received it —
/// the 55062 a receiver of a Summenzeitreihe holds before any version arrives
/// (BK6-24-174 Anlage 3 Kap. 7.4.1, S. 83).
async fn aktiviere(
    state: &makod::commands_api::CommandsApiState,
    zp: &str,
    serie: mako_mabis::ZpSerie,
    sender: &str,
    receiver: &str,
) {
    use mako_engine::event_store::CorrelationEntry;
    use mako_engine::process::RunOptions;
    use mako_engine::types::{BillingPeriod, MarktpartnerCode, MessageRef, Pruefidentifikator};
    let process = Process::<mako_mabis::MabisZpLifecycleWorkflow, _>::new(
        state.store.clone(),
        state.tenant_id,
        mako_engine::version::WorkflowId::new("mabis-zp-lifecycle", "FV2026-10-01"),
    );
    let korrelation = CorrelationEntry {
        tenant_id: state.tenant_id,
        tag: zp.to_owned(),
        process_id: process.process_id(),
        identity: process.identity(),
    };
    process
        .run(
            mako_mabis::ZpLifecycleCommand::ReceiveAnfrage {
                original: mako_mabis::zp_lifecycle::ZpRequestReference {
                    document: "DOC-1".into(),
                    transaction: "TX-1".into(),
                    related_point: None,
                },
                pid: Pruefidentifikator::const_new(55_062),
                serie,
                vorgang: mako_mabis::ZpVorgang::Aktivierung,
                mabis_zp_id: zp.to_owned(),
                sender: MarktpartnerCode::new(sender),
                receiver: MarktpartnerCode::new(receiver),
                billing_period: BillingPeriod::new("2026-09"),
                document_date: "20260801".to_owned(),
                message_ref: MessageRef::new("AKT-1"),
                validation_passed: true,
                validation_errors: vec![],
            },
            RunOptions::system().correlations(&[korrelation]),
        )
        .await
        .expect("the activation is recorded");
}

/// An unmodified 13003 skeleton is accepted on every deployment the PID table
/// names as a receiver (NB → LF, BIKO → NB, BIKO → BKV, BIKO → ÜNB, NB → BIKO),
/// its series read off the MaBiS-ZP's activation; without one it is refused
/// by name, never guessed.
#[tokio::test]
async fn a_conformant_13003_is_accepted_by_every_receiver() {
    use mako_engine::builder::EngineModule as _;
    use mako_engine::marktrolle::Marktrolle;
    use mako_mabis::{BillingState, MabisBillingWorkflow, ZpSerie};
    const BIKO_MP: &str = "9900000000027";
    for (empfaenger, rolle, serie, sender) in [
        (
            Marktrolle::Lf,
            "LF",
            ZpSerie::LieferantensummenzeitreiheNb,
            NB_MP,
        ),
        (
            Marktrolle::Nb,
            "NB",
            ZpSerie::Abrechnungssummenzeitreihe,
            BIKO_MP,
        ),
        (
            Marktrolle::Bkv,
            "BKV",
            ZpSerie::BilanzkreissummenzeitreiheNb,
            BIKO_MP,
        ),
        (
            Marktrolle::Uenb,
            "ÜNB",
            ZpSerie::Abrechnungssummenzeitreihe,
            BIKO_MP,
        ),
        (
            Marktrolle::Biko,
            "BIKO",
            ZpSerie::BilanzkreissummenzeitreiheNb,
            NB_MP,
        ),
    ] {
        let mut router = PidRouter::new();
        mako_mabis::MabisModule
            .register_pids_with_roles(&mut router, &DeploymentRoles::from_roles([empfaenger]));
        let workflow = router
            .route(13_003)
            .unwrap_or_else(|| panic!("{rolle} receives 13003"));
        let (state, dispatcher) = state_for(LF_MP, rolle).await;
        let wire = skeleton(13_003, sender, LF_MP);
        let zp = makod::ingest_dispatcher::extract_malo_from_msg(&parse(&wire));

        let ohne = dispatcher
            .dispatch(
                &parse(&wire),
                workflow,
                13_003,
                time::OffsetDateTime::now_utc(),
            )
            .await;
        assert!(
            ohne.as_ref()
                .is_err_and(|e| e.to_string().contains("Aktivierung")),
            "{rolle}: without an activation the series is unknown: {ohne:?}"
        );

        aktiviere(&state, zp.as_str(), serie, sender, LF_MP).await;
        let outcome = dispatcher
            .dispatch(
                &parse(&wire),
                workflow,
                13_003,
                time::OffsetDateTime::now_utc(),
            )
            .await;
        assert!(
            matches!(outcome, Ok(IngestOutcome::Spawned { .. })),
            "{rolle}: {outcome:?}"
        );
        let ids = processes_on(&state, zp.as_str(), "mabis-billing").await;
        let process =
            Process::<MabisBillingWorkflow, _>::from_identity(state.store.clone(), ids[0].clone());
        let BillingState::Offen(data) = process.state().await.expect("state") else {
            panic!("{rolle}: the version opened its settlement");
        };
        assert_eq!(Some(data.zeitreihe), serie.zeitreihe(), "{rolle}");
    }
}

/// A complaint addresses the NB's issued MSCONS (ORDERS AHB 1.1b ch. 5.5 pp. 126–127).
#[tokio::test]
async fn the_nb_receives_only_a_complaint_about_its_addressed_profile() {
    use mako_engine::envelope::Akteur;
    use mako_mabis::{MabisProfilWorkflow, ProfilState};
    use makod::commands_api::{DispatchOutcome, dispatch_command};
    let (state, dispatcher) = state_for(NB_MP, "NB").await;
    for (pid, code, wrong_code) in [
        (13010, "A02", "A03"),
        (13011, "A06", "A02"),
        (13012, "A02", "A03"),
    ] {
        let original = skeleton(pid, NB_MP, LF_MP);
        let reviewed = &original[original.find("UNH+").unwrap()..original.find("UNZ+").unwrap()];
        let body = serde_json::json!({"message":reviewed});
        let DispatchOutcome::Spawned { process_id } =
            dispatch_command(&state, Akteur::System, "mabis.profile.issue", &body)
                .await
                .unwrap_or_else(|e| panic!("{pid}: {e:?}"))
        else {
            panic!("expected a profile");
        };
        let complaint = skeleton(17211, LF_MP, NB_MP);
        let complaint = set_element(&complaint, "RFF+ACW:", &format!("DOK{pid}"));
        let complaint = set_element(&complaint, "FTX+AFH++", code);
        let accept = async |raw: String| {
            dispatcher
                .dispatch(
                    &parse(&raw),
                    "mabis-profile",
                    17211,
                    time::OffsetDateTime::now_utc(),
                )
                .await
        };
        for wrong in [
            complaint.replace(LF_MP, TSO_MP),
            complaint.replace(NB_MP, TSO_MP),
            complaint.replace(&format!("DOK{pid}"), "OTHER"),
            complaint.replace(&format!("AFH++{code}"), &format!("AFH++{wrong_code}")),
            complaint.replace("RFF+ACW:", "RFF+ACW:DUP'RFF+ACW:"),
        ] {
            assert_ne!(complaint, wrong);
            assert!(!matches!(
                accept(wrong).await,
                Ok(IngestOutcome::Dispatched { .. })
            ));
        }
        let outcome = accept(complaint.clone()).await;
        assert!(
            matches!(outcome,Ok(IngestOutcome::Dispatched{process_id:id,..}) if id==process_id),
            "{pid}: {outcome:?}"
        );
        let repeat = accept(complaint).await;
        assert!(matches!(repeat, Ok(IngestOutcome::Dispatched { .. })));
        let identities = processes_on(
            &state,
            &mako_mabis::issued_profile_key(NB_MP, LF_MP, &format!("DOK{pid}")),
            "mabis-profile",
        )
        .await;
        let process = Process::<MabisProfilWorkflow, _>::from_identity(
            state.store.clone(),
            identities[0].clone(),
        );
        let ProfilState::Issued { complaints, .. } = process.state().await.unwrap() else {
            panic!("original disappeared");
        };
        assert_eq!(complaints.len(), 1);
        assert_eq!(complaints[0].antwortcode, code);
    }
}

#[tokio::test]
async fn each_zp_answer_selects_its_issued_transaction_and_parties() {
    use mako_engine::{
        event_store::CorrelationEntry,
        process::RunOptions,
        types::{BillingPeriod, MarktpartnerCode, MessageRef},
        version::WorkflowId,
    };
    use mako_mabis::{
        MabisZpLifecycleWorkflow, ZpLifecycleCommand, ZpSerie, ZpVorgang,
        zp_lifecycle::ZpRequestReference,
    };

    const SECOND: &str = "DE0001112223334445556667778889990";
    for (pid, series, operation, tree) in [
        (
            55_064,
            ZpSerie::NetzzeitreiheNachbarNb,
            ZpVorgang::Aktivierung,
            "E_0020",
        ),
        (
            55_064,
            ZpSerie::NetzzeitreiheNachbarNb,
            ZpVorgang::Deaktivierung,
            "E_0010",
        ),
        (
            55_064,
            ZpSerie::NetzzeitreiheBiko,
            ZpVorgang::Aktivierung,
            "E_0024",
        ),
        (
            55_064,
            ZpSerie::NetzzeitreiheBiko,
            ZpVorgang::Deaktivierung,
            "E_0009",
        ),
        (
            55_064,
            ZpSerie::Bilanzierungsgebietssummenzeitreihe,
            ZpVorgang::Aktivierung,
            "E_0015",
        ),
        (
            55_064,
            ZpSerie::Bilanzierungsgebietssummenzeitreihe,
            ZpVorgang::Deaktivierung,
            "E_0035",
        ),
        (
            55_064,
            ZpSerie::BilanzkreissummenzeitreiheNb,
            ZpVorgang::Aktivierung,
            "E_0034",
        ),
        (
            55_064,
            ZpSerie::BilanzkreissummenzeitreiheNb,
            ZpVorgang::Deaktivierung,
            "E_0018",
        ),
        (
            55_064,
            ZpSerie::BilanzkreissummenzeitreiheUenb,
            ZpVorgang::Aktivierung,
            "E_0011",
        ),
        (
            55_064,
            ZpSerie::BilanzkreissummenzeitreiheUenb,
            ZpVorgang::Deaktivierung,
            "E_0012",
        ),
        (
            55_064,
            ZpSerie::Deltazeitreihenuebertrag,
            ZpVorgang::Aktivierung,
            "E_0027",
        ),
        (
            55_064,
            ZpSerie::Deltazeitreihenuebertrag,
            ZpVorgang::Deaktivierung,
            "E_0028",
        ),
        (
            55_204,
            ZpSerie::MonatlicheAauezBkvLf,
            ZpVorgang::Aktivierung,
            "E_0071",
        ),
        (
            55_207,
            ZpSerie::MonatlicheAauezBkvLf,
            ZpVorgang::Deaktivierung,
            "E_0072",
        ),
        (
            55_210,
            ZpSerie::MonatlicheAauezBkvAnfNb,
            ZpVorgang::Aktivierung,
            "E_0078",
        ),
        (
            55_213,
            ZpSerie::MonatlicheAauezBkvAnfNb,
            ZpVorgang::Deaktivierung,
            "E_0079",
        ),
        (
            55_237,
            ZpSerie::NetzgangzeitreiheNzr,
            ZpVorgang::Aktivierung,
            "E_0102",
        ),
        (
            55_237,
            ZpSerie::NetzgangzeitreiheNzr,
            ZpVorgang::Deaktivierung,
            "E_0103",
        ),
    ] {
        let (state, dispatcher) = state_for(NB_MP, "NB").await;
        let mut ids = Vec::new();
        for transaction in ["TX1", "TX2"] {
            let process = Process::<MabisZpLifecycleWorkflow, _>::new(
                state.store.clone(),
                state.tenant_id,
                WorkflowId::new("mabis-zp-lifecycle", "FV2026-10-01"),
            );
            let index = CorrelationEntry {
                tenant_id: state.tenant_id,
                tag: MABIS_ZP.into(),
                process_id: process.process_id(),
                identity: process.identity(),
            };
            let command = ZpLifecycleCommand::SendAnfrage {
                reviewed_message: None,
                original: ZpRequestReference {
                    document: format!("DOC{transaction}"),
                    transaction: transaction.into(),
                    related_point: (pid == 55_237).then(|| SECOND.into()),
                },
                serie: series,
                vorgang: operation,
                mabis_zp_id: mako_mabis::MabisZaehlpunktId::new(MABIS_ZP).unwrap(),
                sender: MarktpartnerCode::new(NB_MP),
                empfaenger: MarktpartnerCode::new(TSO_MP),
                billing_period: BillingPeriod::new("2026-12"),
                document_date: "20261201".into(),
                message_ref: MessageRef::new("UNH-OTHER"),
            };
            process
                .run(command, RunOptions::system().correlations(&[index]))
                .await
                .unwrap();
            ids.push(process);
        }
        let source = skeleton(pid, TSO_MP, NB_MP);
        let mut seen = 0;
        let segments: Vec<_> = source
            .split('\'')
            .map(|segment| {
                if segment.starts_with("LOC+Z15+") {
                    seen += 1;
                    return format!("LOC+Z15+{}", if seen == 1 { MABIS_ZP } else { SECOND });
                }
                if segment.starts_with("STS+E01++") {
                    return format!(
                        "STS+E01++{}:{tree}",
                        mako_pruefung::mabis::codes::zustimmung(tree).unwrap().code
                    );
                }
                segment.to_owned()
            })
            .collect();
        let reply = set_element(&segments.join("'"), "RFF+TN:", "TX2");
        let ingest = async |wire: String| {
            dispatcher
                .dispatch(
                    &parse(&wire),
                    "mabis-zp-lifecycle",
                    pid,
                    time::OffsetDateTime::now_utc(),
                )
                .await
        };
        for wrong in [
            reply.replace("RFF+TN:TX2", "RFF+TN:OTHER"),
            reply.replace(TSO_MP, LF_MP),
            reply.replace(NB_MP, LF_MP),
        ] {
            let outcome = ingest(wrong).await.unwrap();
            assert!(
                matches!(outcome, IngestOutcome::Skipped { .. }),
                "{pid}: {outcome:?}"
            );
        }
        if pid == 55_237 {
            let wrong = reply.replace(SECOND, "DE0001111222233334444555566667777");
            assert!(matches!(
                ingest(wrong).await.unwrap(),
                IngestOutcome::Skipped { .. }
            ));
        }
        let result = ingest(reply.clone()).await.unwrap();
        assert!(
            matches!(result, IngestOutcome::Dispatched{process_id,..} if process_id==ids[1].process_id()),
            "{pid}: {result:?}\n{reply}"
        );
        let after = state
            .store
            .load(&StreamId::for_process(
                state.tenant_id,
                &ids[1].process_id(),
            ))
            .await
            .unwrap()
            .len();
        let unhref = parse(&reply).message_ref().to_owned();
        ingest(
            reply
                .replace(&format!("UNH+{unhref}+"), "UNH+RESHIP+")
                .replace(&format!("+{unhref}'UNZ"), "+RESHIP'UNZ"),
        )
        .await
        .unwrap();
        assert_eq!(
            state
                .store
                .load(&StreamId::for_process(
                    state.tenant_id,
                    &ids[1].process_id()
                ))
                .await
                .unwrap()
                .len(),
            after
        );
        assert_eq!(ids[0].state().await.unwrap().label(), "AnfrageGesendet");
    }
}

#[tokio::test]
async fn an_aggregation_refusal_matches_the_addressed_bkv_order() {
    use mako_engine::envelope::Akteur;
    use mako_mabis::MabisAnforderungWorkflow;
    use makod::commands_api::{DispatchOutcome, dispatch_command};
    let (bkv, dispatcher) = state_for(NB_MP, "BKV").await;
    let mut ids = Vec::new();
    for doc in ["BK1", "BK2"] {
        let request = serde_json::json!({"document":doc,"receiver_mp_id":TSO_MP,"operation":"start","effective_date":"2026-12-01","bilanzkreis":"11XBK-STD------Y"});
        let DispatchOutcome::Spawned { process_id } =
            dispatch_command(&bkv, Akteur::System, "mabis.aggregation.order", &request)
                .await
                .unwrap()
        else {
            panic!("expected a new 17207")
        };
        ids.push(process_id);
    }
    let raw = skeleton(19204, TSO_MP, NB_MP);
    let response = set_element(&raw, "RFF+ON:", "BK2");
    let ajt = response
        .split('\'')
        .find(|s| s.starts_with("AJT+"))
        .unwrap();
    let response = response.replace(ajt, "AJT+A01+E_0003");
    let ingest = async |wire: String| {
        dispatcher
            .dispatch(
                &parse(&wire),
                "mabis-anforderung",
                19204,
                time::OffsetDateTime::now_utc(),
            )
            .await
    };
    for bad in [
        response.replace("ON:BK2", "ON:OTHER"),
        response.replace(TSO_MP, LF_MP),
        response.replace(NB_MP, LF_MP),
    ] {
        assert!(matches!(
            ingest(bad).await.unwrap(),
            IngestOutcome::Skipped { .. }
        ));
    }
    for bad in [
        response.replace("E_0003", "E_0022"),
        response.replace("AJT+A01", "AJT+A99"),
    ] {
        assert!(!matches!(
            ingest(bad).await,
            Ok(IngestOutcome::Dispatched { .. })
        ));
    }
    let result = ingest(response.clone()).await.unwrap();
    assert!(
        matches!(result,IngestOutcome::Dispatched{process_id,..} if process_id==ids[1]),
        "{result:?}"
    );
    let duplicate = ingest(response).await.unwrap();
    assert!(matches!(duplicate,IngestOutcome::Dispatched{process_id,..} if process_id==ids[1]));
    for (id, expected) in ids.into_iter().zip(["Gesendet", "Abgelehnt"]) {
        let events = bkv
            .store
            .load(&StreamId::for_process(bkv.tenant_id, &id))
            .await
            .unwrap();
        let data = events.iter().fold(Default::default(), |state, e| {
            MabisAnforderungWorkflow::apply(
                state,
                &serde_json::from_value(e.payload.clone()).unwrap(),
            )
        });
        assert_eq!(data.label(), expected);
        assert_eq!(events.len(), if expected == "Gesendet" { 1 } else { 2 });
    }
}

#[tokio::test]
async fn the_zp_sender_indexes_the_transaction_that_reaches_the_wire() {
    use mako_engine::envelope::Akteur;
    use mako_mabis::ZpSerie;
    use makod::commands_api::{DispatchOutcome, dispatch_command};
    for (request, answer, series, tree) in [
        (55063, 55064, ZpSerie::NetzzeitreiheBiko, "E_0009"),
        (55203, 55204, ZpSerie::MonatlicheAauezBkvLf, "E_0071"),
        (55206, 55207, ZpSerie::MonatlicheAauezBkvLf, "E_0072"),
        (55209, 55210, ZpSerie::MonatlicheAauezBkvAnfNb, "E_0078"),
        (55212, 55213, ZpSerie::MonatlicheAauezBkvAnfNb, "E_0079"),
        (55235, 55237, ZpSerie::NetzgangzeitreiheNzr, "E_0102"),
    ] {
        let (state, dispatcher) = state_for(NB_MP, "NB").await;
        let points = |wire: &str| {
            let msg = parse(wire);
            let mut out = wire.to_owned();
            for (p, replacement) in msg
                .segments()
                .iter()
                .filter(|s| s.tag == "LOC" && s.component_str(0, 0) == Some("Z15"))
                .zip([MABIS_ZP, "DE0001111222233334444555566667777"])
            {
                out = out.replace(p.component_str(1, 0).unwrap(), replacement);
            }
            out
        };
        let original = points(&skeleton(request, NB_MP, TSO_MP));
        let body = format!(
            "UNH+{}",
            original
                .split_once("UNH+")
                .unwrap()
                .1
                .split_once("UNZ+")
                .unwrap()
                .0
        );
        let body = set_element(&body, "IDE+24+", "ORIGINAL");
        if request == 55235 {
            let unrelated = body.replace(
                &format!("RFF+AVE:{MABIS_ZP}"),
                "RFF+AVE:DE0001111222233334444555566667777",
            );
            assert_ne!(body, unrelated);
            let wrong = dispatch_command(
                &state,
                Akteur::System,
                "mabis.zp.request",
                &serde_json::json!({"series":series,"message":unrelated}),
            )
            .await;
            assert!(wrong.is_err());
        }
        let payload = serde_json::json!({"series":series,"message":body});
        let DispatchOutcome::Spawned { process_id } =
            dispatch_command(&state, Akteur::System, "mabis.zp.request", &payload)
                .await
                .unwrap_or_else(|e| panic!("{request}: {e:?} {original}"))
        else {
            panic!("expected {request}")
        };
        let entry = state
            .store
            .pending_now(10)
            .await
            .unwrap()
            .into_iter()
            .find(|e| e.payload["pid"] == request)
            .unwrap();
        let rendered =
            makod::edifact_renderer::render_to_wire_bytes(&entry, &state.parties).unwrap();
        super::support::assert_sendable(&rendered.bytes);
        let wire = String::from_utf8(rendered.bytes.to_vec()).unwrap();
        assert!(wire.contains("IDE+24+ORIGINAL'"));
        let reply = points(&skeleton(answer, TSO_MP, NB_MP));
        let code = mako_pruefung::mabis::codes::zustimmung(tree).unwrap().code;
        let status = reply
            .split('\'')
            .find(|s| s.starts_with("STS+E01++"))
            .unwrap();
        let reply = set_element(
            &reply.replace(status, &format!("STS+E01++{code}:{tree}")),
            "RFF+TN:",
            "ORIGINAL",
        );
        let outcome = dispatcher
            .dispatch(
                &parse(&reply),
                "mabis-zp-lifecycle",
                answer,
                time::OffsetDateTime::now_utc(),
            )
            .await
            .unwrap();
        assert!(
            matches!(outcome,IngestOutcome::Dispatched{process_id:id,..} if id==process_id),
            "{request}→{answer}: {outcome:?}"
        );
    }
}

/// Only the BIKO of the addressed version can reject a filing or assign its Datenstatus.
/// IFTSTA AHB 2.1 ch. 5.2–5.3 pp. 9–13.
#[tokio::test]
async fn the_biko_reply_names_the_filed_series_version() {
    use mako_engine::{envelope::Akteur, outbox::OutboxStore as _};
    use makod::commands_api::{DispatchOutcome, dispatch_command};
    const ZP: &str = "DE0001112223334445556667778889990";
    for (pid, role, series, decision) in [
        (21002, "NB", "ZA5", "STS+Z02++A02:E_0008"),
        (21003, "ÜNB", "Z95", "STS+Z04+A02:E_0054"),
        (21004, "NB", "ZA5", "STS+Z04+A01:E_0067"),
    ] {
        let (state, dispatcher) = state_for(NB_MP, role).await;
        let payload = serde_json::json!({"mabis_zp_id":ZP,"bilanzierungsgebiet_id":"11YR00000000000U","balancing_period":"202609","series":series,"version":"20261001100000+00","receiver_mp_id":TSO_MP,"obis_code":"1-1:1.29.0","intervals":[{"from":"202608312200+00","to":"202608312215+00","quantity_kwh":"1.5"}]});
        let DispatchOutcome::Spawned { process_id } = dispatch_command(
            &state,
            Akteur::System,
            "mabis.summenzeitreihe.uebermitteln",
            &payload,
        )
        .await
        .expect("file series") else {
            panic!("expected a filing");
        };
        let filed = state.store.pending_now(10).await.unwrap();
        assert_eq!(filed[0].payload["version"], "20261001100000+00");
        let wire = format!(
            "UNA:+.? 'UNB+UNOC:3+{TSO_MP}:500+{NB_MP}:500+261010:1200+INT'UNH+ACK+IFTSTA:D:18A:UN:2.1'BGM+Z03+DOC'DTM+137:202610101200?+00:303'NAD+MR+{NB_MP}::293'NAD+MS+{TSO_MP}::293'EQD+Z01+1'RFF+Z13:{pid}'RFF+AUU:20261001100000?+00'LOC+172+{ZP}'DTM+492:202609:610'DTM+334:20261009120000?+00:304'{decision}'UNT+13+ACK'UNZ+1+INT'"
        );
        let wire = if pid == 21003 {
            wire.replace("STS+Z04", "STS+Z03+Z07+A03:E_0062'STS+Z04")
                .replace("UNT+13+ACK", "UNT+14+ACK")
        } else {
            wire
        };
        let ingest = async |raw: String| {
            dispatcher
                .dispatch(
                    &parse(&raw),
                    "mabis-billing",
                    pid,
                    time::OffsetDateTime::now_utc(),
                )
                .await
        };
        for bad in [
            wire.replace(TSO_MP, LF_MP),
            wire.replace(NB_MP, LF_MP),
            wire.replace("20261001100000?", "20261001100001?"),
            wire.replace("202609:610", "202608:610"),
            wire.replace(ZP, "DE0001112223334445556667778889991"),
            wire.replace(decision, "STS+Z04+A01:E_0000"),
            wire.replace("RFF+AUU:", "RFF+AUU:OTHER'RFF+AUU:"),
            wire.replace("DTM+334:", "DTM+334:20261009120000?+00:304'DTM+334:"),
        ] {
            assert_ne!(bad, wire);
            assert!(
                !matches!(ingest(bad).await, Ok(IngestOutcome::Dispatched { .. })),
                "a different reference cannot change {pid}"
            );
        }
        for ack in ["ACK", "DUP"] {
            let actual = ingest(wire.replace("ACK", ack)).await;
            assert!(
                matches!(actual,Ok(IngestOutcome::Dispatched{process_id:id,..}) if id==process_id),
                "{pid} must address the exact filed version: {actual:?}"
            );
        }
        assert!(!matches!(
            ingest(wire.replace("1009120000", "1008120000")).await,
            Ok(IngestOutcome::Dispatched { .. })
        ));
    }
}

/// IFTSTA AHB 2.1 ch. 5.1 and 5.3 pp. 5–7, 10–13. Each Prüfmitteilung
/// selects one addressed MSCONS and is rendered from the reviewed decision.
#[tokio::test]
async fn only_the_received_series_can_be_assessed() {
    use mako_engine::envelope::Akteur;
    use mako_mabis::{BillingState, MabisBillingWorkflow, ZpSerie};
    use makod::commands_api::{DispatchOutcome, dispatch_command};
    const ZP: &str = "DE00056266802AO6G56M11SN51G21M24S";
    for (pid, role, axis, decision) in [
        (
            21000,
            "LF",
            ZpSerie::LieferantensummenzeitreiheNb,
            "STS+Z01+Z07+A06:E_0007",
        ),
        (
            21001,
            "NB",
            ZpSerie::NetzzeitreiheNachbarNb,
            "STS+Z01+Z07+A06:E_0040",
        ),
        (
            21005,
            "BKV",
            ZpSerie::BilanzkreissummenzeitreiheNb,
            "STS+Z03+Z07+A03:E_0063",
        ),
    ] {
        let (state, dispatcher) = state_for(LF_MP, role).await;
        aktiviere(&state, ZP, axis, NB_MP, LF_MP).await;
        let original = skeleton(13_003, NB_MP, LF_MP);
        let outcome = dispatcher
            .dispatch(
                &parse(&original),
                "mabis-billing",
                13_003,
                time::OffsetDateTime::now_utc(),
            )
            .await
            .unwrap();
        let IngestOutcome::Spawned { process_id, .. } = outcome else {
            panic!("the original must open its settlement: {outcome:?}");
        };
        let identities = processes_on(&state, ZP, "mabis-billing").await;
        let process = Process::<MabisBillingWorkflow, _>::from_identity(
            state.store.clone(),
            identities[0].clone(),
        );
        let BillingState::Offen(data) = process.state().await.unwrap() else {
            panic!("the version is recorded");
        };
        let month = data.bilanzierungsmonat.as_str();
        let version = data.hoechste_version().unwrap().as_str().replace('+', "?+");
        let body = format!(
            "UNH+PM1+IFTSTA:D:18A:UN:2.1'BGM+Z03+PM1'DTM+137:202610101200?+00:303'NAD+MR+{NB_MP}::293'NAD+MS+{LF_MP}::293'EQD+Z01+1'RFF+Z13:{pid}'RFF+AUU:{version}'LOC+172+{ZP}'DTM+492:{month}:610'DTM+334:20261009120000?+00:304'{decision}'UNT+13+PM1'"
        );
        let send = async |raw: String| {
            dispatch_command(
                &state,
                Akteur::System,
                "mabis.abrechnung.daten-einreichen",
                &serde_json::json!({"message":raw}),
            )
            .await
        };
        for bad in [
            body.replace(NB_MP, TSO_MP),
            body.replace(LF_MP, TSO_MP),
            body.replace(ZP, MABIS_ZP),
            body.replace(decision, "STS+Z01+Z07+A06:E_0041"),
        ] {
            assert!(
                send(bad).await.is_err(),
                "{pid} cannot apply to a different party, point or tree"
            );
        }
        let result = send(body.clone()).await;
        assert!(
            matches!(result,Ok(DispatchOutcome::Dispatched{process_id:id}) if id==process_id),
            "{pid}: {result:?}"
        );
        let pending = state.store.pending_now(50).await.unwrap();
        assert_eq!(
            pending
                .iter()
                .filter(|o| o.payload["nachricht"] == body)
                .count(),
            1
        );
        assert!(send(body).await.is_ok(), "same assessment is idempotent");
        if pid == 21005 {
            let biko = format!(
                "UNA:+.? 'UNB+UNOC:3+{NB_MP}:500+{LF_MP}:500+261010:1200+INT'UNH+B1+IFTSTA:D:18A:UN:2.1'BGM+Z03+B1'DTM+137:202610101200?+00:303'NAD+MR+{LF_MP}::293'NAD+MS+{NB_MP}::293'EQD+Z01+1'RFF+Z13:21004'RFF+AUU:{version}'LOC+172+{ZP}'DTM+492:{month}:610'DTM+334:20261010110000?+00:304'STS+Z04+A01:E_0057'STS+Z13++A01:E_0021'UNT+14+B1'UNZ+1+INT'"
            );
            let actual = dispatcher
                .dispatch(
                    &parse(&biko),
                    "mabis-billing",
                    21_004,
                    time::OffsetDateTime::now_utc(),
                )
                .await;
            assert!(
                matches!(actual,Ok(IngestOutcome::Dispatched{process_id:id,..}) if id==process_id),
                "BIKO's refusal must identify the 21005 on this series: {actual:?}"
            );
        }
    }
}

/// The LF and neighbouring NB assess the same ZG-T11 triplet at its issuer
/// (IFTSTA AHB 2.1 ch. 5.1 pp. 5–7).
#[tokio::test]
async fn the_issuer_receives_only_its_addressed_peer_assessment() {
    use mako_engine::envelope::Akteur;
    use makod::commands_api::{DispatchOutcome, dispatch_command};
    for (pid, series, decision) in [
        (21000, "ZA1", "STS+Z01+Z07+A06:E_0007"),
        (21001, "ZA5", "STS+Z01+Z07+A06:E_0040"),
    ] {
        let (state, dispatcher) = state_for(NB_MP, "NB").await;
        let payload = serde_json::json!({"mabis_zp_id":MABIS_ZP,"bilanzierungsgebiet_id":"11YR00000000000U","balancing_period":"202609","series":series,"version":"20261001100000+00","receiver_mp_id":LF_MP,"obis_code":"1-1:1.29.0","intervals":[{"from":"202608312200+00","to":"202608312215+00","quantity_kwh":"1.5"}]});
        let DispatchOutcome::Spawned { process_id } = dispatch_command(
            &state,
            Akteur::System,
            "mabis.summenzeitreihe.uebermitteln",
            &payload,
        )
        .await
        .expect("issue original") else {
            panic!("one filing");
        };
        let wire = format!(
            "UNA:+.? 'UNB+UNOC:3+{LF_MP}:500+{NB_MP}:500+261010:1200+INT'UNH+PM1+IFTSTA:D:18A:UN:2.1'BGM+Z03+PM1'DTM+137:202610101200?+00:303'NAD+MR+{NB_MP}::293'NAD+MS+{LF_MP}::293'EQD+Z01+1'RFF+Z13:{pid}'RFF+AUU:20261001100000?+00'LOC+172+{MABIS_ZP}'DTM+492:202609:610'DTM+334:20261009120000?+00:304'{decision}'UNT+13+PM1'UNZ+1+INT'"
        );
        let ingest = async |raw: String| {
            dispatcher
                .dispatch(
                    &parse(&raw),
                    "mabis-billing",
                    pid,
                    time::OffsetDateTime::now_utc(),
                )
                .await
        };
        for bad in [
            wire.replace(LF_MP, TSO_MP),
            wire.replace(NB_MP, TSO_MP),
            wire.replace("202609:610", "202608:610"),
            wire.replace(decision, "STS+Z01+Z07+A06:E_0041"),
        ] {
            assert!(!matches!(
                ingest(bad).await,
                Ok(IngestOutcome::Dispatched { .. })
            ));
        }
        let result = ingest(wire).await;
        assert!(
            matches!(result,Ok(IngestOutcome::Dispatched{process_id:id,..}) if id==process_id),
            "{pid}: {result:?}"
        );
    }
}

/// ORDERS AHB 1.1b ch. 5 and UTILMD Strom AHB 2.2 pp. 841, 851, 855, 874, 912 `[503]`.
#[tokio::test]
async fn each_ordered_list_names_the_order_its_recipient_issued() {
    use edi_energy::EdiEnergyMessage as _;
    for (order, list, role, issuer) in [
        (17202, 55065, "LF", "NB"),
        (17203, 55067, "BKV", "NB"),
        (17203, 55067, "BKV", "ÜNB"),
        (17204, 55070, "BKV", "BIKO"),
        (17205, 55069, "NB", "BIKO"),
        (17206, 55195, "NB", "ÜNB"),
        (17208, 55069, "UNB", "BIKO"),
        (17210, 55201, "LF", "NB"),
    ] {
        let (state, dispatcher) = state_for(LF_MP, role).await;
        let mut wire = skeleton(list, NB_MP, LF_MP);
        wire = set_element(&wire, "RFF+AAV:", "ORDREF1");
        wire = set_element(&wire, "DTM+157:", "202610");
        let mut details = serde_json::json!({"zeitintervall":"202610"});
        if list == 55067 {
            let msg = parse(&wire);
            let area = msg
                .segments()
                .iter()
                .find(|s| s.tag == "CCI" && s.component_str(0, 0) == Some("Z20"))
                .and_then(|s| s.component_str(2, 0))
                .unwrap_or("11YR00000000000U")
                .to_owned();
            let circle = msg
                .segments()
                .iter()
                .find(|s| s.tag == "CCI" && s.component_str(0, 0) == Some("Z19"))
                .and_then(|s| s.component_str(2, 0))
                .unwrap_or_else(|| panic!("no head circle: {wire}"))
                .to_owned();
            wire = wire
                .replace(&format!("CCI+Z19++{circle}"), "CCI+Z19++11XBK-STD------Y")
                .replace("STS+E01++X:E_0039", "STS+E01++A01:E_0068")
                .replace(&area, "11YR00000000000U");
            details["bilanzkreis"] = "11XBK-STD------Y".into();
            details["list_issuer_role"] = issuer.into();
            if issuer == "ÜNB" {
                wire = wire.replace("A01:E_0068", "A01:E_0039");
                details["regelzone"] = "10YDE-RWENET---I".into();
            } else {
                details["bilanzierungsgebiet"] = "11YR00000000000U".into();
            }
        } else {
            wire = set_element(&wire, "LOC+Z15+", MABIS_ZP);
            let segment = wire
                .split('\'')
                .find(|s| s.starts_with("RFF+AUU:"))
                .unwrap()
                .to_owned();
            wire = wire.replacen(&segment, "RFF+AUU:20261105120000?+00", 1);
            details["meldepunkt"] = MABIS_ZP.into();
            details["version"] = "20261105120000+00".into();
        }
        let library = if [55067, 55069, 55070].contains(&list) {
            "mabis-clearingliste"
        } else {
            "mabis-listenabgleich"
        };
        let ingest = async |raw: String| {
            dispatcher
                .dispatch(&parse(&raw), library, list, time::OffsetDateTime::now_utc())
                .await
        };
        let held = |outcome: &Result<IngestOutcome, mako_engine::error::EngineError>| {
            matches!(
                outcome,
                Ok(IngestOutcome::Skipped {
                    reason: "unmatched_mabis_order" | "refused_at_door",
                    ..
                })
            )
        };
        assert!(
            held(&ingest(wire.clone()).await),
            "{order}: unknown original"
        );
        issue_list_order(&state, order, NB_MP, "ORDREF1", "once", details).await;
        if list == 55067 {
            let code = if issuer == "NB" { "E_0068" } else { "E_0039" };
            assert!(held(&ingest(wire.replace(code, "E_0104")).await));
        }
        for broken in [
            wire.replace("RFF+AAV:ORDREF1", "RFF+AGI:ORDREF1"),
            wire.replace("ORDREF1", "ORDREF2"),
            wire.replace("RFF+AAV:ORDREF1'", "RFF+AAV:ORDREF1'RFF+AAV:ORDREF1'"),
            wire.replace("DTM+157:202610", "DTM+157:202611"),
            wire.replace(NB_MP, TSO_MP),
            if list == 55067 {
                wire.replace("11XBK-STD------Y", "11XBK-LF-------9")
            } else {
                wire.replacen(MABIS_ZP, "DE00056266802AO6G56M11SN51G21M24S", 1)
            },
        ] {
            let actual = ingest(broken.clone()).await;
            assert!(
                held(&actual),
                "{order}→{list}: wrong scope {actual:?} {broken}"
            );
        }
        let outcome = ingest(wire).await;
        let Ok(IngestOutcome::Spawned { process_id, .. }) = outcome else {
            panic!("{order}→{list}: {outcome:?}");
        };
        let events = state
            .store
            .load(&StreamId::for_process(state.tenant_id, &process_id))
            .await
            .unwrap();
        let expected = if library == "mabis-clearingliste" {
            "MabisClearinglisteValidationPassed"
        } else {
            "MabisListeErhalten"
        };
        assert!(
            events.iter().any(|e| e.event_type.as_ref() == expected),
            "{order}→{list}: {events:?}"
        );
    }
}

#[tokio::test]
async fn a_list_cannot_use_an_ended_subscription_or_an_order_on_an_independent_report() {
    let (state, ingest) = state_for(LF_MP, "LF").await;
    let invalid = makod::commands_api::dispatch_command(
        &state,
        mako_engine::envelope::Akteur::System,
        "mabis.list.order",
        &serde_json::json!({"pid":17202,"document":"SUB1","receiver_mp_id":NB_MP,"operation":"start","details":{"meldepunkt":MABIS_ZP,"ausfuehrungsdatum":"2026-01-01","list_issuer_role":"NB","version":"20260930220000+00"}}),
    ).await;
    assert!(
        matches!(invalid,Err(makod::commands_api::DispatchError::InvalidPayload(ref reason)) if reason.contains("details.version"))
    );
    for (mode, day, document) in [
        ("start", "2026-01-01", "SUB1"),
        ("end", "2026-10-01", "END1"),
    ] {
        issue_list_order(
            &state,
            17202,
            NB_MP,
            document,
            mode,
            serde_json::json!({"meldepunkt":MABIS_ZP,"ausfuehrungsdatum":day}),
        )
        .await;
    }
    let wire = skeleton(55065, NB_MP, LF_MP);
    let list = set_element(
        &set_element(&wire, "LOC+Z15+", MABIS_ZP),
        "RFF+AAV:",
        "SUB1",
    );
    let send = async |raw: String, pid, workflow| {
        ingest
            .dispatch(&parse(&raw), workflow, pid, time::OffsetDateTime::now_utc())
            .await
            .unwrap()
    };
    for doc in ["SUB1", "END1"] {
        let wire = set_element(&set_element(&list, "RFF+AAV:", doc), "DTM+157:", "202611");
        assert!(matches!(
            send(wire, 55065, "mabis-listenabgleich").await,
            IngestOutcome::Skipped {
                reason: "unmatched_mabis_order",
                ..
            }
        ));
    }
    assert!(matches!(
        send(
            set_element(&list, "DTM+157:", "202610"),
            55065,
            "mabis-listenabgleich"
        )
        .await,
        IngestOutcome::Spawned { .. }
    ));
    for document in ["SUB2", "SUB3"] {
        issue_list_order(
            &state,
            17202,
            NB_MP,
            document,
            "start",
            serde_json::json!({"meldepunkt":MABIS_ZP,"ausfuehrungsdatum":"2026-11-01"}),
        )
        .await;
    }
    let document_time = (time::OffsetDateTime::now_utc() + time::Duration::minutes(1))
        .format(time::macros::format_description!(
            "[year][month][day][hour][minute]"
        ))
        .unwrap();
    let renewed = set_element(&list, "DTM+157:", "202611")
        .replace(
            "DTM+137:202609302200?+00:303",
            &format!("DTM+137:{document_time}?+00:303"),
        )
        .replace("DOK55065", "RENEWED")
        .replace("VORGANG0001", "RENEWED1");
    let replaced = send(
        set_element(&renewed, "RFF+AAV:", "SUB2"),
        55065,
        "mabis-listenabgleich",
    )
    .await;
    assert!(
        matches!(
            replaced,
            IngestOutcome::Skipped {
                reason: "unmatched_mabis_order",
                ..
            }
        ),
        "{replaced:?}"
    );
    let current = send(
        set_element(&renewed, "RFF+AAV:", "SUB3"),
        55065,
        "mabis-listenabgleich",
    )
    .await;
    assert!(
        matches!(current, IngestOutcome::Spawned { .. }),
        "{current:?}"
    );
    for (pid, workflow) in [
        (55073, "mabis-clearingliste"),
        (55223, "mabis-listenabgleich"),
        (13010, "mabis-profile"),
        (13011, "mabis-profile"),
        (13012, "mabis-profile"),
    ] {
        let bare = skeleton(pid, NB_MP, LF_MP);
        for q in ["AAV", "AGI"] {
            let wire = bare.replacen("NAD+", &format!("RFF+{q}:SUB1'NAD+"), 1);
            let held = send(wire, pid, workflow).await;
            assert!(
                matches!(
                    held,
                    IngestOutcome::Skipped {
                        reason: "refused_at_door" | "unmatched_mabis_order",
                        ..
                    }
                ),
                "{pid}: {held:?}"
            );
        }
        let outcome = send(bare, pid, workflow).await;
        assert!(
            matches!(outcome, IngestOutcome::Spawned { .. }),
            "{pid}: {outcome:?}"
        );
    }
}

/// The party a Summenzeitreihe is forwarded to records the forwarded 55062 and
/// reads the 13003 that follows off it; it never answers the forward.
///
/// Prozessschritt 4 re-uses the request code: the BIKO forwards the MaBiS-ZP
/// of a BK-SZR to the BKV (Anwendungsübersicht 4.0 lfd. Nr. 7520, S. 16) and
/// that of a BG-SZR to the NB (lfd. Nr. 7250, S. 15). Read as an Anfrage, the
/// forward would owe the BIKO a 55064 for a Vorgang it already accepted, and a
/// BKV holding no record of it would refuse its 13003 for want of a series.
#[tokio::test]
async fn a_forwarded_55062_is_recorded_and_names_the_series_of_its_13003() {
    use mako_engine::builder::EngineModule as _;
    use mako_engine::marktrolle::Marktrolle;
    use mako_mabis::{BillingState, MabisBillingWorkflow, ZpLifecycleState, ZpSerie};
    const BIKO_MP: &str = "9900000000027";
    for (empfaenger, rolle, serie, cav, verantwortlich, bilanzkreis) in [
        (
            Marktrolle::Bkv,
            "BKV",
            ZpSerie::BilanzkreissummenzeitreiheNb,
            "Z97",
            "ZA8",
            true,
        ),
        (
            Marktrolle::Nb,
            "NB",
            ZpSerie::Bilanzierungsgebietssummenzeitreihe,
            "Z95",
            "ZA9",
            false,
        ),
    ] {
        let mut router = PidRouter::new();
        mako_mabis::MabisModule
            .register_pids_with_roles(&mut router, &DeploymentRoles::from_roles([empfaenger]));
        let (state, dispatcher) = state_for(LF_MP, rolle).await;

        let abrechnung = skeleton(13_003, BIKO_MP, LF_MP);
        let zp = makod::ingest_dispatcher::extract_malo_from_msg(&parse(&abrechnung));
        let wire = skeleton(55_062, BIKO_MP, LF_MP);
        let wire = set_element(&wire, "LOC+Z15+", zp.as_str());
        let wire = set_element(&wire, "CCI+++ZB4'CAV+", cav);
        let wire = set_element(&wire, "CCI+6++", verantwortlich);
        // A Bilanzkreissummenzeitreihe names its Bilanzkreis and no
        // Spannungsebene (UTILMD AHB Strom 2.2 Kap. 13.1, Nr. 00367 / 00372).
        let wire = if bilanzkreis {
            wire.replacen("CCI+Z18++X'", "CCI+Z18++X'CCI+Z19++11XBK-STD------Y'", 1)
                .replacen("CCI+++ZB5'CAV+E03'", "", 1)
                .replacen("UNT+23+", "UNT+22+", 1)
        } else {
            wire
        };
        let outcome = dispatcher
            .dispatch(
                &parse(&wire),
                router
                    .route(55_062)
                    .unwrap_or_else(|| panic!("{rolle} receives 55062")),
                55_062,
                time::OffsetDateTime::now_utc(),
            )
            .await;
        assert!(
            matches!(outcome, Ok(IngestOutcome::Spawned { .. })),
            "{rolle}: {outcome:?}"
        );
        let ids = processes_on(&state, zp.as_str(), "mabis-zp-lifecycle").await;
        let process = Process::<mako_mabis::MabisZpLifecycleWorkflow, _>::from_identity(
            state.store.clone(),
            ids[0].clone(),
        );
        let recorded = process.state().await.expect("state");
        let ZpLifecycleState::Erfasst(data) = &recorded else {
            panic!("{rolle}: the forward is recorded, not held for an answer: {recorded:?}");
        };
        assert_eq!(data.serie, serie, "{rolle}");

        if empfaenger == Marktrolle::Bkv {
            let outcome = dispatcher
                .dispatch(
                    &parse(&abrechnung),
                    router.route(13_003).expect("the BKV receives 13003"),
                    13_003,
                    time::OffsetDateTime::now_utc(),
                )
                .await;
            assert!(
                matches!(outcome, Ok(IngestOutcome::Spawned { .. })),
                "13003: {outcome:?}"
            );
            let ids = processes_on(&state, zp.as_str(), "mabis-billing").await;
            let process = Process::<MabisBillingWorkflow, _>::from_identity(
                state.store.clone(),
                ids[0].clone(),
            );
            let BillingState::Offen(data) = process.state().await.expect("state") else {
                panic!("the BK-SZR opened its settlement");
            };
            assert_eq!(Some(data.zeitreihe), serie.zeitreihe());
        }
    }
}

/// The four AAÜZ forwards reach a BKV and are recorded under their own series
/// (Anwendungsübersicht 4.0 lfd. Nr. 9670, 9720 S. 24; 9870, 9920 S. 25).
#[tokio::test]
async fn a_bkv_records_the_aauez_forwards() {
    use mako_engine::builder::EngineModule as _;
    use mako_engine::marktrolle::Marktrolle;
    use mako_mabis::{ZpLifecycleState, ZpSerie};
    const BIKO_MP: &str = "9900000000027";
    let mut router = PidRouter::new();
    mako_mabis::MabisModule
        .register_pids_with_roles(&mut router, &DeploymentRoles::from_roles([Marktrolle::Bkv]));
    for (pid, serie) in [
        (55_205_u32, ZpSerie::MonatlicheAauezBkvLf),
        (55_211, ZpSerie::MonatlicheAauezBkvAnfNb),
    ] {
        let (state, dispatcher) = state_for(LF_MP, "BKV").await;
        let wire = skeleton(pid, BIKO_MP, LF_MP);
        let zp = makod::ingest_dispatcher::extract_malo_from_msg(&parse(&wire));
        let outcome = dispatcher
            .dispatch(
                &parse(&wire),
                router
                    .route(pid)
                    .unwrap_or_else(|| panic!("the BKV receives {pid}")),
                pid,
                time::OffsetDateTime::now_utc(),
            )
            .await;
        assert!(
            matches!(outcome, Ok(IngestOutcome::Spawned { .. })),
            "{pid}: {outcome:?}"
        );
        let ids = processes_on(&state, zp.as_str(), "mabis-zp-lifecycle").await;
        let process = Process::<mako_mabis::MabisZpLifecycleWorkflow, _>::from_identity(
            state.store.clone(),
            ids[0].clone(),
        );
        let recorded = process.state().await.expect("state");
        let ZpLifecycleState::Erfasst(data) = &recorded else {
            panic!("{pid}: the forward is recorded: {recorded:?}");
        };
        assert_eq!(data.serie, serie, "{pid}");
    }
}
