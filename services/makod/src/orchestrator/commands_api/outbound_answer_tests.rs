//! The outbound legs that only a command can send.
//!
//! Each of these workflows routes its inbound side through the ingest
//! dispatcher and owes an outbound message no counterparty message triggers:
//! the NB's answer to a Stornierungsanfrage, the gMSB's Vorabinformation and
//! the wMSB's answer to it, the requester's REQOTE and the MSB's QUOTES. A
//! command that is not registered leaves the obligation unmeetable however
//! complete the workflow is, so each test posts the command and reads the
//! outbox for the message it must leave there.

use std::sync::Arc;

use mako_engine::ids::TenantId;
use mako_engine::outbox::OutboxStore as _;

use super::*;
use crate::ingest_dispatcher::{EdifactIngestDispatcher, IngestOutcome};

const OWN_MP_ID: &str = "9900357000004";
const PARTNER_MP_ID: &str = "9905550000005";
const MELO_ID: &str = "DE0001000001234567890000000000001";
const VORGANG_ID: &str = "STORNO-VG-1";
/// DVGW-Codenummern for the Gas Stornierung: a Gas UTILMD admits NAD DE 3055
/// `9` or `332` only (UTILMD AHB Gas 1.2 Kap. 5.2), never the BDEW `293`.
const GAS_OWN_MP_ID: &str = "9807317000007";
const GAS_PARTNER_MP_ID: &str = "9870012345678";

async fn state_for(roles: &[&str]) -> CommandsApiState {
    let store = mako_engine::store_slatedb::SlateDbStore::open_in_memory()
        .await
        .expect("open in-memory SlateDB");
    CommandsApiState {
        tenant_id: TenantId::from_tenant(OWN_MP_ID),
        tenant: "stadtwerke-test".to_owned(),
        parties: crate::party_registry::MpIdRegistry::single(OWN_MP_ID),
        configured_marktrollen: roles.iter().map(|r| (*r).to_owned()).collect(),
        max_body_bytes: 1_048_576,
        snapshot_interval: 100,
        cedar: Arc::new(CedarAuthorizer::unauthenticated().expect("infallible")),
        snapshot_store: store.as_snapshot_store(),
        malo_cache: Arc::new(SlateDbMaloCache::new(
            store.clone(),
            TenantId::from_tenant(OWN_MP_ID),
        )),
        maloid_result_cache: MaloIdentResultCache::new(store.clone()),
        store: Arc::new(store),
        marktd_client: None,
    }
}

fn ingest(state: &CommandsApiState) -> EdifactIngestDispatcher {
    EdifactIngestDispatcher::new(
        Arc::clone(&state.store),
        state.snapshot_store.clone(),
        100,
        state.tenant_id,
    )
}

/// The outbox entries of `message_type`, as `(recipient, payload)`.
async fn outbox(state: &CommandsApiState, message_type: &str) -> Vec<(String, serde_json::Value)> {
    state
        .store
        .pending_now(1_000)
        .await
        .expect("read outbox")
        .into_iter()
        .filter(|m| m.message_type.as_ref() == message_type)
        .map(|m| (m.recipient.to_string(), m.payload))
        .collect()
}

async fn seed<W>(state: &CommandsApiState, name: &'static str, command: W::Command, key: &str)
where
    W: mako_engine::workflow::Workflow,
    Arc<mako_engine::store_slatedb::SlateDbStore>: mako_engine::event_store::AtomicAppend,
{
    als(
        mako_engine::envelope::Akteur::System,
        spawn_process::<W>(
            &state.store,
            state.tenant_id,
            WorkflowId::new(name, latest_format_version()),
            command,
            &[],
            &[key],
        ),
    )
    .await
    .expect("seed the inbound leg");
}

fn roles(r: &[&str]) -> Vec<String> {
    r.iter().map(|s| (*s).to_owned()).collect()
}

// ── Stornierung (55022 → 55023/55024, 44022 → 44023/44024) ───────────────────

async fn seed_gpke_storno(state: &CommandsApiState) {
    seed::<mako_gpke::GpkeStornierungWorkflow>(
        state,
        mako_gpke::STORNIERUNG_GPKE_WORKFLOW_NAME,
        mako_gpke::GpkeStornierungCommand::ReceiveUtilmd {
            pid: Pruefidentifikator::const_new(55022),
            sender: MarktpartnerCode::new(PARTNER_MP_ID),
            receiver: MarktpartnerCode::new(OWN_MP_ID),
            vorgang_id: MaLo::new(VORGANG_ID),
            document_code: "E01".to_owned(),
            document_date: "20261104".to_owned(),
            message_ref: MessageRef::new("STORNO-1"),
            validation_passed: true,
            validation_errors: vec![],
        },
        VORGANG_ID,
    )
    .await;
}

async fn seed_geli_storno(state: &CommandsApiState) {
    seed::<mako_geli_gas::GeliGasStornierungWorkflow>(
        state,
        mako_geli_gas::STORNIERUNG_WORKFLOW_NAME,
        mako_geli_gas::GeliGasStornierungCommand::ReceiveUtilmd {
            pid: Pruefidentifikator::const_new(44022),
            sender: MarktpartnerCode::new(GAS_PARTNER_MP_ID),
            receiver: MarktpartnerCode::new(GAS_OWN_MP_ID),
            vorgang_id: MaLo::new(VORGANG_ID),
            document_code: "E01".to_owned(),
            document_date: "20261104".to_owned(),
            message_ref: MessageRef::new("STORNO-1"),
            validation_passed: true,
            validation_errors: vec![],
        },
        VORGANG_ID,
    )
    .await;
}

#[tokio::test]
async fn the_nb_confirms_a_strom_stornierung_with_utilmd_55023() {
    let state = state_for(&["NB"]).await;
    seed_gpke_storno(&state).await;
    let body = serde_json::json!({ "vorgang_id": VORGANG_ID });
    dispatch_command(
        &state,
        mako_engine::envelope::Akteur::System,
        "gpke.stornierung.bestaetigen",
        &body,
    )
    .await
    .expect("the NB answers the 55022");
    let utilmd = outbox(&state, "UTILMD").await;
    assert_eq!(utilmd.len(), 1, "one answer: {utilmd:?}");
    let (recipient, payload) = &utilmd[0];
    assert_eq!(
        recipient, PARTNER_MP_ID,
        "the answer goes back to the sender"
    );
    assert_eq!(payload["pid"], 55023);
    assert_eq!(payload["antwort_code"], "E15");

    // Answered once; a second answer finds no ValidationPassed state.
    assert!(
        dispatch_command(
            &state,
            mako_engine::envelope::Akteur::System,
            "gpke.stornierung.bestaetigen",
            &body
        )
        .await
        .is_err(),
        "an answered Stornierung is not answered again"
    );
}

#[tokio::test]
async fn the_nb_refuses_a_strom_stornierung_with_utilmd_55024() {
    let state = state_for(&["NB"]).await;
    seed_gpke_storno(&state).await;

    // E14 without its Erläuterung, a bemerkung on Z14, a code outside S_0087
    // and an unknown field are refused before anything is sent.
    for bad in [
        serde_json::json!({ "vorgang_id": VORGANG_ID, "antwortcode": "E14" }),
        serde_json::json!({ "vorgang_id": VORGANG_ID, "antwortcode": "Z14", "bemerkung": "x" }),
        serde_json::json!({ "vorgang_id": VORGANG_ID, "antwortcode": "A99" }),
        serde_json::json!({ "vorgang_id": VORGANG_ID, "antwortcode": "Z14", "grund": "x" }),
    ] {
        let out = dispatch_command(
            &state,
            mako_engine::envelope::Akteur::System,
            "gpke.stornierung.ablehnen",
            &bad,
        )
        .await;
        assert!(
            matches!(out, Err(DispatchError::InvalidPayload(_))),
            "{bad} must be refused, got {out:?}"
        );
    }
    assert!(outbox(&state, "UTILMD").await.is_empty());

    dispatch_command(
        &state,
        mako_engine::envelope::Akteur::System,
        "gpke.stornierung.ablehnen",
        &serde_json::json!({ "vorgang_id": VORGANG_ID, "antwortcode": "Z14" }),
    )
    .await
    .expect("the NB refuses the 55022");
    let utilmd = outbox(&state, "UTILMD").await;
    assert_eq!(utilmd.len(), 1);
    assert_eq!(utilmd[0].1["pid"], 55024);
    assert_eq!(utilmd[0].1["antwort_code"], "Z14");
    assert_eq!(utilmd[0].1["antwort_codeliste"], "S_0087");
}

#[tokio::test]
async fn the_gnb_answers_a_gas_stornierung_with_utilmd_44023_or_44024() {
    let state = state_for(&["GNB"]).await;
    seed_geli_storno(&state).await;
    dispatch_command(
        &state,
        mako_engine::envelope::Akteur::System,
        "geli.stornierung.ablehnen",
        &serde_json::json!({
            "vorgang_id": VORGANG_ID,
            "antwortcode": "E14",
            "bemerkung": "Vorgang bereits in Bearbeitung",
        }),
    )
    .await
    .expect("the GNB refuses the 44022");
    let utilmd = outbox(&state, "UTILMD").await;
    assert_eq!(utilmd.len(), 1);
    assert_eq!(utilmd[0].0, GAS_PARTNER_MP_ID);
    assert_eq!(utilmd[0].1["pid"], 44024);
    assert_eq!(utilmd[0].1["antwort_code"], "E14");
    assert_eq!(utilmd[0].1["antwort_codeliste"], "G_0003");
    assert_renders_to_its_profile(&state, &utilmd[0]);

    let other = state_for(&["GNB"]).await;
    seed_geli_storno(&other).await;
    dispatch_command(
        &other,
        mako_engine::envelope::Akteur::System,
        "geli.stornierung.bestaetigen",
        &serde_json::json!({ "vorgang_id": VORGANG_ID }),
    )
    .await
    .expect("the GNB confirms the 44022");
    let utilmd = outbox(&other, "UTILMD").await;
    assert_eq!(utilmd.len(), 1);
    assert_eq!(utilmd[0].1["pid"], 44023);
    assert_renders_to_its_profile(&other, &utilmd[0]);
}

/// The answer renders to a UTILMD its AHB column accepts — the check the
/// pre-send gate runs — so a 44023/44024 is never an APERAK in disguise nor a
/// message the gate dead-letters (UTILMD AHB Gas 1.2 Kap. 5.2).
fn assert_renders_to_its_profile(
    state: &CommandsApiState,
    (recipient, payload): &(String, serde_json::Value),
) {
    let pending =
        mako_engine::outbox::PendingOutbox::new("UTILMD", recipient.as_str(), payload.clone());
    let findings = crate::orchestrator::edifact_renderer::utilmd_ahb_findings(
        &pending,
        state.tenant_id,
        &latest_format_version(),
    )
    .expect("the answer renders");
    assert!(findings.is_empty(), "{}: {findings:#?}", payload["pid"]);
}

/// The answer is the Netzbetreiber's: the LF that sent the 55022 cannot post
/// it, and a Strom NB cannot answer as the GNB.
#[test]
fn only_the_netzbetreiber_answers_a_stornierung() {
    for (command, role) in [
        ("gpke.stornierung.bestaetigen", "LF"),
        ("gpke.stornierung.ablehnen", "LF"),
        ("geli.stornierung.bestaetigen", "LFG"),
        ("geli.stornierung.ablehnen", "NB"),
    ] {
        assert!(
            validate_command(command, None, &roles(&[role])).is_err(),
            "{command} must be refused for {role}"
        );
    }
    assert_eq!(
        validate_command("gpke.stornierung.ablehnen", None, &roles(&["NB"])).unwrap(),
        "NB"
    );
    assert_eq!(
        validate_command("geli.stornierung.bestaetigen", None, &roles(&["GNB"])).unwrap(),
        "GNB"
    );
}

// ── Ersteinbau eines iMS (21029 → 21030/21031) ───────────────────────────────

async fn ersteinbau_party(mp_id: &str, role: &str) -> CommandsApiState {
    let mut state = state_for(&[role]).await;
    state.parties = Arc::new(
        crate::party_registry::MpIdRegistry::from_config(&[crate::config::PartyConfig {
            mp_id: mp_id.to_owned(),
            roles: vec![role.to_owned()],
            primary: true,
            agency: None,
            as4: None,
        }])
        .expect("Strom party"),
    );
    state
}

struct NoticeProjection {
    expected_state: processd::obs::domain::ProcessState,
    context: processd::obs::domain::AnswerContext,
    event: serde_json::Value,
    deadline: Option<time::OffsetDateTime>,
}

async fn receive_committed_iftsta(
    sender: &CommandsApiState,
    receiver: &CommandsApiState,
    entry: &mako_engine::outbox::OutboxMessage,
    received_at: time::OffsetDateTime,
    sender_role: &str,
    receiver_role: &str,
) -> IngestOutcome {
    use edi_energy::EdiEnergyMessage as _;
    let wire = crate::edifact_renderer::render_to_wire_bytes(entry, &sender.parties).unwrap();
    let message = edi_energy::parse(&wire.bytes).unwrap();
    let roles = edi_energy::profile::Parteirollen {
        absender: Some(sender_role.into()),
        empfaenger: Some(receiver_role.into()),
    };
    let report = message
        .validate_on_date_with_rollen(mako_fristen::berlin_date(received_at), &roles)
        .unwrap();
    assert!(report.sending_refusals().next().is_none(), "{report:?}");
    let pid = message.detect_pruefidentifikator().unwrap().as_u32();
    ingest(receiver)
        .with_mp_id_registry(receiver.parties.clone())
        .dispatch(
            &message,
            mako_wim::ersteinbau::WORKFLOW_NAME,
            pid,
            received_at,
        )
        .await
        .unwrap()
}

async fn notice_projection(
    state: &CommandsApiState,
    kind: &str,
    context: processd::obs::domain::AnswerContext,
    due: Option<time::OffsetDateTime>,
) -> NoticeProjection {
    let entries = state.store.pending_now(100).await.unwrap();
    let mut matching = entries
        .iter()
        .filter(|entry| entry.message_type.as_ref() == kind);
    let entry = matching
        .next()
        .expect("the recipient publishes its notice context");
    assert!(
        matching.next().is_none(),
        "one lifecycle event across redelivery"
    );
    let event = crate::erp_adapter::erp_event(entry).unwrap().unwrap();
    let event: marktd::events::InboundMakoEvent =
        serde_json::from_value(crate::erp_adapter::cloud_event_json(event).unwrap()).unwrap();
    use processd::obs::domain::ProcessState;
    let expected_state = match kind {
        "ProcessInitiated" => ProcessState::Initiated,
        "ProcessAnswered" => ProcessState::Running,
        "ProcessCompleted" => ProcessState::Completed,
        _ => panic!("unexpected notice lifecycle {kind}"),
    };
    NoticeProjection {
        expected_state,
        context,
        event: serde_json::to_value(marktd::events::forward(event, &state.tenant)).unwrap(),
        deadline: due,
    }
}

fn ersteinbau_supply_record() -> serde_json::Value {
    let assignment = |mp, status, start, end: Option<&str>| {
        serde_json::json!({
            "lf_mp_id":mp, "status":status, "prozent":"100", "zuordnungsbeginn":start, "zuordnungsende":end
        })
    };
    serde_json::json!({
        "malo_id":"51238696012", "lieferstatus":"Beliefert", "nb_mp_id":"9900077000006",
        "updated_at":"2027-01-01T00:00:00Z", "version":1,
        "zuordnungen":[
            assignment("9900000000027","Abgeloest","2027-08-25",Some("2027-08-30")),
            assignment("9900555000005","Abgeloest","2027-08-31",Some("2027-09-30")),
            assignment("9900204000001","Aktiv","2027-10-01",None),
            assignment("9900000000002","Angekuendigt","2027-09-09",None),
            assignment("9900000000003","Abgeloest","2027-08-20",Some("2027-08-24"))
        ]
    })
}

async fn serve_ersteinbau_supply(
    supply: serde_json::Value,
) -> (
    Arc<mako_markt::marktd_client::MarktdClient>,
    Arc<std::sync::RwLock<serde_json::Value>>,
    tokio::task::JoinHandle<()>,
) {
    let supply_records = Arc::new(std::sync::RwLock::new(supply));
    let router = axum::Router::new()
        .route("/api/v1/melos/{id}/lokationen", axum::routing::get(|| async {
            axum::Json(serde_json::json!([{"id": uuid::Uuid::new_v4(), "tenant": "stadtwerke-test", "von_typ":"MALO", "von_id":"51238696012", "nach_typ":"MELO", "nach_id":MELO_ID, "data":{}}]))
        }))
        .route("/api/v1/versorgung/{malo}", axum::routing::get(
            |axum::extract::State(records): axum::extract::State<Arc<std::sync::RwLock<serde_json::Value>>>| async move {
                axum::Json(records.read().unwrap().clone())
            }))
        .with_state(supply_records.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let client = Arc::new(mako_markt::marktd_client::MarktdClient::new(
        format!("http://{addr}"),
        secrecy::SecretString::from("test"),
        reqwest::Client::new(),
    ));
    (client, supply_records, server)
}

/// The gMSB's Vorabinformation command spawns the Vorgang keyed on the
/// Messlokation, queues the IFTSTA 21029 to the wMSB, and the wMSB's inbound
/// 21030 resumes that very process.
#[tokio::test]
async fn the_gmsb_vorabinformation_opens_the_vorgang_the_inbound_21030_resumes() {
    check_approved_notice(false, None).await;
}

#[tokio::test]
async fn a_lapsed_notice_keeps_its_approved_cutoff() {
    check_approved_notice(true, None).await;
}

async fn check_approved_notice(
    fire_deadline: bool,
    obs: Option<&processd::obs::project::ObsState>,
) -> Vec<NoticeProjection> {
    use mako_engine::event_store::EventStore as _;
    let mut state = ersteinbau_party(OWN_MP_ID, "MSB").await;
    use processd::obs::domain::AnswerContext;
    let mut projections = Vec::new();
    let initial = time::macros::datetime!(2027-04-15 10:00 UTC);
    let body = serde_json::json!({
        "melo_id": MELO_ID,
        "wmsb_mp_id": PARTNER_MP_ID,
        "umstellungszeitpunkt": "2027-11-30",
    });
    let DispatchOutcome::Spawned { process_id } = als(
        Akteur::System,
        super::ersteinbau::dispatch_wim_ersteinbau_vorabinformation(&state, &body, initial),
    )
    .await
    .expect("the gMSB sends its Vorabinformation") else {
        panic!("the Vorabinformation opens a process");
    };
    let iftsta = outbox(&state, "IFTSTA").await;
    assert_eq!(iftsta.len(), 1);
    assert_eq!(iftsta[0].0, PARTNER_MP_ID);
    assert_eq!(iftsta[0].1["pid"], 21029);
    assert_eq!(iftsta[0].1["melo"], MELO_ID);

    // A second Vorabinformation on the same Messlokation is refused while the
    // first is unanswered.
    assert!(matches!(
        als(
            Akteur::System,
            super::ersteinbau::dispatch_wim_ersteinbau_vorabinformation(&state, &body, initial)
        )
        .await,
        Err(DispatchError::DuplicateProcess { .. })
    ));

    // The gMSB does not answer its own Vorabinformation.
    assert!(
        dispatch_command(
            &state,
            mako_engine::envelope::Akteur::System,
            "wim.ersteinbau.beantworten",
            &serde_json::json!({ "melo_id": MELO_ID, "antwortcode": "A03" }),
        )
        .await
        .is_err(),
        "the E_0233 answer is the wMSB's"
    );

    let doc = iftsta[0].1["document_id"]
        .as_str()
        .expect("registered document number");
    let wmsb = ersteinbau_party(PARTNER_MP_ID, "MSB").await;
    let received_at = time::macros::datetime!(2027-04-16 10:00 UTC);
    let entries = state.store.pending_now(100).await.unwrap();
    let announcement = entries
        .iter()
        .find(|m| m.message_type.as_ref() == "IFTSTA")
        .unwrap();
    let receive = async || {
        receive_committed_iftsta(&state, &wmsb, announcement, received_at, "MSB", "MSB").await
    };
    assert!(matches!(receive().await, IngestOutcome::Spawned { .. }));
    assert!(matches!(receive().await, IngestOutcome::Dispatched { .. }));
    let due = mako_wim::ersteinbau::antwort_deadline(received_at).unwrap();
    projections
        .push(notice_projection(&wmsb, "ProcessInitiated", AnswerContext::Owed, Some(due)).await);
    projections
        .push(notice_projection(&state, "ProcessInitiated", AnswerContext::Expected, None).await);
    let answer = serde_json::json!({
        "melo_id": MELO_ID, "market_reference":received_reference(OWN_MP_ID,PARTNER_MP_ID,doc), "antwortcode": if fire_deadline { "A04" } else { "A03" }
    });
    dispatch_command(&wmsb, Akteur::System, "wim.ersteinbau.beantworten", &answer)
        .await
        .expect("the addressed wMSB can answer exactly this announcement");
    let replies = wmsb.store.pending_now(100).await.unwrap();
    let reply = replies
        .iter()
        .find(|m| m.message_type.as_ref() == "IFTSTA")
        .unwrap();
    assert_eq!(
        reply.payload["pid"],
        if fire_deadline { 21031 } else { 21030 }
    );
    let wire = crate::edifact_renderer::render_to_wire_bytes(reply, &wmsb.parties).unwrap();
    let wire = std::str::from_utf8(&wire.bytes).unwrap();
    let dispatcher = ingest(&state).with_mp_id_registry(Arc::clone(&state.parties));
    for altered in [
        wire.replace(&format!("ACW:{doc}"), "ACW:unannounced"),
        wire.replace("ADY:1'", "ADY:2'"),
        wire.replace(PARTNER_MP_ID, "9900077000006"),
    ] {
        assert_ne!(wire, altered);
        let msg = edi_energy::parse(altered.as_bytes()).unwrap();
        let result = dispatcher
            .dispatch(
                &msg,
                mako_wim::ersteinbau::WORKFLOW_NAME,
                if fire_deadline { 21031 } else { 21030 },
                received_at,
            )
            .await;
        assert!(
            matches!(result, Err(_) | Ok(IngestOutcome::Skipped { .. })),
            "{result:?}"
        );
    }
    assert!(outbox(&state, "ProcessCompleted").await.is_empty());
    let outcome = receive_committed_iftsta(&wmsb, &state, reply, received_at, "MSB", "MSB").await;
    match outcome {
        IngestOutcome::Dispatched {
            process_id: resumed,
            ..
        } => assert_eq!(resumed, process_id, "the 21030 resumes the gMSB's Vorgang"),
        other => panic!("the 21030 must resume the Vorgang, got {other:?}"),
    }

    assert!(
        matches!(receive_committed_iftsta(&wmsb, &state, reply, received_at, "MSB", "MSB").await, IngestOutcome::Dispatched { process_id: resumed, .. } if resumed == process_id)
    );
    assert!(outbox(&state, "ProcessCompleted").await.is_empty());
    assert_eq!(outbox(&state, "ProcessAnswered").await.len(), 1);

    projections
        .push(notice_projection(&state, "ProcessAnswered", AnswerContext::Expected, None).await);
    assert!(
        outbox(&state, "ProcessCompleted").await.is_empty(),
        "the regular LF/NB notices are still owed"
    );
    let supply = ersteinbau_supply_record();
    let (client, supply_records, server) = serve_ersteinbau_supply(supply.clone()).await;
    state.marktd_client = Some(client);
    let mut sent_reference = received_reference(OWN_MP_ID, PARTNER_MP_ID, doc);
    sent_reference["direction"] = "outbound".into();
    let info = serde_json::json!({"melo_id": MELO_ID, "market_reference": sent_reference, "preisreferenz":{"preisschluesselstamm":"P1"}});
    let send = super::ersteinbau::dispatch_wim_ersteinbau_information;
    if fire_deadline {
        use mako_engine::deadline::DeadlineStore as _;
        use mako_engine::process::{Process, RunOptions};
        use mako_wim::ersteinbau::{
            INFORMATION_WINDOW_LABEL, WORKFLOW_NAME, WimErsteinbauWorkflow,
        };
        let identity = super::find_identity(&state, MELO_ID, WORKFLOW_NAME)
            .await
            .unwrap();
        let process =
            Process::<WimErsteinbauWorkflow, _>::from_identity(state.store.clone(), identity);
        let deadlines = state
            .store
            .as_deadline_store()
            .for_stream(process.stream_id())
            .await
            .unwrap();
        let deadline = deadlines
            .iter()
            .find(|d| d.label() == INFORMATION_WINDOW_LABEL)
            .unwrap();
        assert!(
            process
                .run_timeout(deadline, RunOptions::system())
                .await
                .unwrap()
                .is_some()
        );
    }
    if let Some(obs) = obs {
        assert_eq!(projections.len(), 3);
        assert_notice_projections(obs, std::mem::take(&mut projections)).await;
    }
    let pending_ids = async || {
        state
            .store
            .pending_now(100)
            .await
            .unwrap()
            .into_iter()
            .map(|m| m.message_id.as_uuid())
            .collect::<std::collections::BTreeSet<_>>()
    };
    let original_outbox = pending_ids().await;
    let version = state
        .store
        .stream_version(&announcement.stream_id)
        .await
        .unwrap();
    let late = als(
        Akteur::System,
        send(&state, &info, time::macros::datetime!(2027-08-31 08:00 UTC)),
    )
    .await;
    assert!(
        matches!(late, Err(DispatchError::NoticeWindowClosed { latest_send }) if latest_send == time::macros::date!(2027-08-30)),
        "{late:?}"
    );
    assert_eq!(
        outbox(&state, "IFTSTA").await.len(),
        1,
        "the wMSB announcement is the only queued leg"
    );

    if fire_deadline {
        server.abort();
        return projections;
    }
    for (field, missing) in [
        ("nb_mp_id", serde_json::json!("")),
        ("zuordnungen", serde_json::json!([])),
    ] {
        let mut incomplete = supply.clone();
        incomplete[field] = missing;
        *supply_records.write().unwrap() = incomplete;
        let result = als(
            Akteur::System,
            send(&state, &info, time::macros::datetime!(2027-08-30 08:00 UTC)),
        )
        .await;
        assert!(
            matches!(result, Err(DispatchError::InvalidPayload(_))),
            "{result:?}"
        );
        assert_eq!(
            outbox(&state, "IFTSTA").await.len(),
            1,
            "unresolved recipient blocks the complete batch"
        );
    }
    *supply_records.write().unwrap() = supply;
    let mut continuation = info.clone();
    continuation["fortsetzung"] = true.into();
    assert!(matches!(
        als(
            Akteur::System,
            send(
                &state,
                &continuation,
                time::macros::datetime!(2027-08-31 08:00 UTC)
            )
        )
        .await,
        Err(DispatchError::InvalidPayload(_))
    ));
    assert_eq!(
        outbox(&state, "IFTSTA").await.len(),
        1,
        "a retry flag cannot shorten the regular window"
    );
    for price in [
        serde_json::Value::Null,
        serde_json::json!({"artikel_id": "  "}),
        serde_json::json!({"artikel_id":"A", "preisschluesselstamm":"P"}),
    ] {
        let mut incomplete = info.clone();
        incomplete["preisreferenz"] = price;
        assert!(matches!(
            als(
                Akteur::System,
                send(
                    &state,
                    &incomplete,
                    time::macros::datetime!(2027-08-30 08:00 UTC)
                ),
            )
            .await,
            Err(DispatchError::InvalidPayload(_))
        ));
        assert_eq!(
            outbox(&state, "IFTSTA").await.len(),
            1,
            "no NB or LF can be queued on a partial batch"
        );
    }
    assert_eq!(
        pending_ids().await,
        original_outbox,
        "refusals must preserve every pending leg and notification"
    );
    assert_eq!(
        state
            .store
            .stream_version(&announcement.stream_id)
            .await
            .unwrap(),
        version,
        "a refused batch cannot change gMSB history"
    );
    if let Some(obs) = obs {
        let row = obs
            .repo
            .get(process_id.as_uuid(), &obs.tenant)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.state, processd::obs::domain::ProcessState::Running);
        assert_eq!(row.antwort_code.as_deref(), Some("A03"));
    }
    let queue = || {
        als(
            Akteur::System,
            send(&state, &info, time::macros::datetime!(2027-08-30 08:00 UTC)),
        )
    };
    let (first, retry) = tokio::join!(queue(), queue());
    assert_ne!(
        first.is_ok(),
        retry.is_ok(),
        "one dispatch commits: {first:?} {retry:?}"
    );
    projections
        .push(notice_projection(&state, "ProcessCompleted", AnswerContext::Expected, None).await);
    let entries = state.store.pending_now(100).await.unwrap();
    let mut recipients = Vec::new();
    for entry in entries.iter().filter(|entry| {
        entry.message_type.as_ref() == "IFTSTA" && entry.message_id != announcement.message_id
    }) {
        let recipient = entry.recipient.as_ref();
        let role = if recipient == "9900077000006" {
            "NB"
        } else {
            "LF"
        };
        let local = ersteinbau_party(recipient, role).await;
        let receive = async || {
            receive_committed_iftsta(
                &state,
                &local,
                entry,
                time::macros::datetime!(2027-08-30 08:00 UTC),
                "MSB",
                role,
            )
            .await
        };
        assert!(matches!(receive().await, IngestOutcome::Spawned { .. }));
        assert!(matches!(receive().await, IngestOutcome::Dispatched { .. }));
        projections.push(
            notice_projection(
                &local,
                "ProcessCompleted",
                AnswerContext::Informational,
                None,
            )
            .await,
        );
        assert!(outbox(&local, "IFTSTA").await.is_empty());
        recipients.push(recipient);
    }
    recipients.sort();
    assert_eq!(
        recipients,
        [
            "9900000000027",
            "9900077000006",
            "9900204000001",
            "9900555000005"
        ]
    );
    server.abort();
    projections
}

#[path = "../../../../../crates/mako-service/tests/it/support/mod.rs"]
mod postgres_fixture;

/// fristen-and-deadlines/SR-022: processd reads the lifecycle events published by real addressed recipients.
#[tokio::test]
#[ignore = "requires PostgreSQL via Docker"]
async fn ersteinbau_recipient_outbox_reaches_processd() {
    use processd::obs::{pg::PgProcessProjectionRepository, project::ObsState};

    let (pool, _container) = postgres_fixture::postgres(4).await;
    processd::pg::MIGRATOR.run(&pool).await.unwrap();
    let obs = ObsState {
        repo: PgProcessProjectionRepository::new(pool),
        tenant: "stadtwerke-test".into(),
        verbundene_lieferanten: Arc::default(),
    };
    let projections = check_approved_notice(false, Some(&obs)).await;
    assert_eq!(projections.len(), 5);
    assert_notice_projections(&obs, projections).await;
}

async fn assert_notice_projections(
    obs: &processd::obs::project::ObsState,
    projections: Vec<NoticeProjection>,
) {
    use processd::obs::project::project;
    for NoticeProjection {
        expected_state,
        context,
        event,
        deadline,
    } in projections
    {
        if expected_state == processd::obs::domain::ProcessState::Running {
            assert_eq!(
                event["dataschema"],
                mako_service::cloudevent::schema_url(mako_events::mako::PROCESS_ANSWERED)
            );
        }
        project(obs, &event).await.unwrap();
        let id = event["subject"].as_str().unwrap().parse().unwrap();
        let row = obs.repo.get(id, &obs.tenant).await.unwrap().unwrap();
        assert_eq!(row.pid, 21029);
        assert_eq!(row.state, expected_state);
        if context == processd::obs::domain::AnswerContext::Expected
            && expected_state != processd::obs::domain::ProcessState::Initiated
        {
            assert_eq!(row.antwort_code.as_deref(), Some("A03"));
            assert_eq!(
                row.answered_at,
                Some(time::macros::datetime!(2027-04-16 10:00 UTC))
            );
        }
        assert_eq!(row.answer_context, Some(context));
        let reference = row
            .market_reference
            .as_ref()
            .expect("the original tuple remains available after the answer");
        assert_eq!(reference.pruefidentifikator.as_deref(), Some("21029"));
        assert_eq!(reference.sender.role, "MSB");
        assert_eq!(reference.transaction, "1");
        assert!(reference.is_valid());
        assert_eq!(
            row.eingriff,
            Some(mako_engine::envelope::Eingriffsklasse::System)
        );
        // PostgreSQL timestamptz retains microseconds of the engine instant.
        let micros = |at: time::OffsetDateTime| at.unix_timestamp_nanos() / 1_000;
        assert_eq!(row.deadline_at.map(micros), deadline.map(micros));
    }
}

#[tokio::test]
async fn a_late_vorabinformation_can_be_resubmitted_for_the_recommended_date() {
    let state = ersteinbau_party(OWN_MP_ID, "MSB").await;
    // 26 February in Berlin. Three Werktage reach 3 March, then three months reach 3 June.
    let sent = time::macros::datetime!(2027-02-25 23:30 UTC);
    let mut body = serde_json::json!({
        "melo_id": MELO_ID,
        "wmsb_mp_id": PARTNER_MP_ID,
        "umstellungszeitpunkt": "2027-06-02",
    });
    let send = super::ersteinbau::dispatch_wim_ersteinbau_vorabinformation;
    let Err(DispatchError::InsufficientLeadTime {
        earliest_possible, ..
    }) = als(Akteur::System, send(&state, &body, sent)).await
    else {
        panic!("the day before the earliest reachable date must be refused");
    };
    assert_eq!(earliest_possible, time::macros::date!(2027 - 06 - 03));
    assert!(outbox(&state, "IFTSTA").await.is_empty());
    body["umstellungszeitpunkt"] = earliest_possible.to_string().into();
    als(Akteur::System, send(&state, &body, sent))
        .await
        .expect("the recommended date passes the same command");
    assert_eq!(outbox(&state, "IFTSTA").await.len(), 1);
}

#[tokio::test]
async fn the_21029_http_refusal_offers_an_achievable_changeover_only_for_valid_input() {
    let state = Arc::new(ersteinbau_party(OWN_MP_ID, "MSB").await);
    let router = super::handler::router(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/api/v1/commands", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let http = reqwest::Client::new();
    let submit = async |date: &str, recipient: &str| {
        let response = http.post(&url).header("idempotency-key", uuid::Uuid::new_v4().to_string())
            .json(&serde_json::json!({"command":"wim.ersteinbau.vorabinformation-senden","payload":{"melo_id":MELO_ID, "wmsb_mp_id":recipient, "umstellungszeitpunkt":date}}))
            .send().await.unwrap();
        (
            response.status().as_u16(),
            response.json::<serde_json::Value>().await.unwrap(),
        )
    };
    for (date, recipient) in [
        ("2099-01-01", OWN_MP_ID),
        ("2026-01-01", ""),
        ("2026-01-01", "unknown"),
        ("bad-date", PARTNER_MP_ID),
    ] {
        let (status, invalid) = submit(date, recipient).await;
        assert_eq!(status, 422, "{invalid}");
        assert!(invalid.get("earliest_possible").is_none());
    }
    let (status, late) = submit("2000-01-01", PARTNER_MP_ID).await;
    assert_eq!(status, 422, "{late}");
    assert_eq!(late["code"], "insufficient_lead_time");
    let offered = late["earliest_possible"].as_str().unwrap();
    let previous = time::Date::parse(
        offered,
        time::macros::format_description!("[year]-[month]-[day]"),
    )
    .unwrap()
    .previous_day()
    .unwrap();
    let (status, early) = submit(&previous.to_string(), PARTNER_MP_ID).await;
    assert_eq!(status, 422, "{early}");
    assert_eq!(early["earliest_possible"], offered);
    assert!(outbox(&state, "IFTSTA").await.is_empty());
    let (status, accepted) = submit(offered, PARTNER_MP_ID).await;
    assert_eq!(status, 202, "{accepted}");
    assert_eq!(outbox(&state, "IFTSTA").await.len(), 1);
    server.abort();
}

async fn receive_wmsb_vorgang(state: &CommandsApiState, doc: &str, cni: &str) -> IngestOutcome {
    let msg = edi_energy::builders::IftstaBuilder::new(edi_energy::Release::new("2.1"))
        .sender(PARTNER_MP_ID)
        .receiver(OWN_MP_ID)
        .document_code("Z09")
        .document_id(doc)
        .document_date("202607070959")
        .pruefidentifikator(21029)
        .vorgangsnummer(cni)
        .meldepunkt(MELO_ID)
        .status("Z19", "Z17")
        .leistungsbeginn("20270601")
        .build()
        .unwrap();
    ingest(state)
        .with_mp_id_registry(Arc::clone(&state.parties))
        .dispatch(
            &edi_energy::AnyMessage::Iftsta(msg),
            mako_wim::ersteinbau::WORKFLOW_NAME,
            21029,
            time::macros::datetime!(2026-07-07 10:00 UTC),
        )
        .await
        .expect("valid addressed 21029")
}

fn received_reference(sender: &str, receiver: &str, document: &str) -> serde_json::Value {
    serde_json::json!({"document": document, "transaction": "1", "direction":"inbound",
        "pruefidentifikator":"21029","sender":{"id":sender,"role":"MSB"},"receiver":{"id":receiver,"role":"MSB"}})
}

/// The wMSB's `E_0233` answer: `A03` rides 21030, `A04` rides 21031 — the
/// code's cluster chooses, and the answer goes to the gMSB.
#[tokio::test]
async fn the_wmsb_answers_the_vorabinformation_with_21030_or_21031() {
    for (code, pid) in [("A03", 21030), ("A04", 21031)] {
        let state = ersteinbau_party(OWN_MP_ID, "MSB").await;
        assert!(matches!(
            receive_wmsb_vorgang(&state, "VORAB-BGM-1", "1").await,
            IngestOutcome::Spawned { .. }
        ));
        let body = serde_json::json!({ "melo_id": MELO_ID, "market_reference":received_reference(PARTNER_MP_ID,OWN_MP_ID,"VORAB-BGM-1"), "antwortcode": code });
        assert!(matches!(
            receive_wmsb_vorgang(&state, "VORAB-BGM-2", "1").await,
            IngestOutcome::Spawned { .. }
        ));
        let location_only = serde_json::json!({"melo_id":MELO_ID,"antwortcode":code});
        let ambiguous = dispatch_command(
            &state,
            Akteur::System,
            "wim.ersteinbau.beantworten",
            &location_only,
        )
        .await
        .unwrap_err();
        let DispatchError::MarketReferenceMismatch {
            ambiguous: true,
            candidates,
        } = ambiguous
        else {
            panic!("{ambiguous:?}")
        };
        assert_eq!(candidates.len(), 2);
        for (field, value) in [
            ("/document", "OTHER"),
            ("/transaction", "3"),
            ("/sender/id", "9900077000006"),
            ("/sender/role", "LF"),
            ("/receiver/id", PARTNER_MP_ID),
            ("/receiver/role", "NB"),
            ("/pruefidentifikator", "21030"),
            ("/direction", "outbound"),
        ] {
            let mut wrong = body.clone();
            *wrong["market_reference"].pointer_mut(field).unwrap() = value.into();
            assert!(
                dispatch_command(&state, Akteur::System, "wim.ersteinbau.beantworten", &wrong)
                    .await
                    .is_err()
            );
        }
        assert!(outbox(&state, "IFTSTA").await.is_empty());
        dispatch_command(
            &state,
            mako_engine::envelope::Akteur::System,
            "wim.ersteinbau.beantworten",
            &body,
        )
        .await
        .unwrap_or_else(|e| panic!("the wMSB answers {code}: {e:?}"));
        let iftsta = outbox(&state, "IFTSTA").await;
        assert_eq!(iftsta.len(), 1);
        assert_eq!(iftsta[0].0, PARTNER_MP_ID, "the answer goes to the gMSB");
        assert_eq!(iftsta[0].1["pid"], pid);
        assert_eq!(iftsta[0].1["antwort_code"], code);
        assert_eq!(iftsta[0].1["referenz_nachricht"], "VORAB-BGM-1");
        assert_eq!(iftsta[0].1["referenz_vorgang"], "1");
        assert!(matches!(
            receive_wmsb_vorgang(&state, "VORAB-BGM-1", "1").await,
            IngestOutcome::Dispatched { .. }
        ));
        assert_eq!(outbox(&state, "ProcessInitiated").await.len(), 2);
        assert_eq!(outbox(&state, "ProcessCompleted").await.len(), 1);
        // Answered; the Vorgang owes nothing further.
        assert!(
            dispatch_command(
                &state,
                mako_engine::envelope::Akteur::System,
                "wim.ersteinbau.beantworten",
                &body
            )
            .await
            .is_err()
        );
        dispatch_command(
            &state,
            Akteur::System,
            "wim.ersteinbau.beantworten",
            &location_only,
        )
        .await
        .unwrap();
        let answers = outbox(&state, "IFTSTA").await;
        assert_eq!(answers.len(), 2);
        assert!(
            answers
                .iter()
                .any(|(_, e)| e["referenz_nachricht"] == "VORAB-BGM-2")
        );
    }
}

/// An MSB subrole in the command envelope addresses its own received copy.
#[tokio::test]
async fn the_answering_role_selects_the_received_copy_in_a_combined_deployment() {
    let mut state = state_for(&["MSB", "NMSB"]).await;
    let config = |id: &str, role: &str| crate::config::PartyConfig {
        mp_id: id.into(),
        roles: vec![role.into()],
        primary: role == "MSB",
        agency: None,
        as4: None,
    };
    state.parties = Arc::new(
        crate::party_registry::MpIdRegistry::from_config(&[
            config("9900077000006", "MSB"),
            config(OWN_MP_ID, "NMSB"),
        ])
        .unwrap(),
    );
    assert!(matches!(
        receive_wmsb_vorgang(&state, "DOC", "1").await,
        IngestOutcome::Spawned { .. }
    ));
    let body = serde_json::json!({ "melo_id": MELO_ID, "market_reference":received_reference(PARTNER_MP_ID,OWN_MP_ID,"DOC"), "antwortcode": "A03" });
    let answer = || dispatch_command(&state, Akteur::System, "wim.ersteinbau.beantworten", &body);
    assert!(in_rolle("MSB", answer()).await.is_err());
    in_rolle("NMSB", answer()).await.unwrap();
    assert_eq!(outbox(&state, "IFTSTA").await[0].1["sender"], OWN_MP_ID);
}

/// After its `A02` Eigenausbau the wMSB reports the Scheitern
/// (`wim.ersteinbau.scheitern-melden`) to every Marktrolle of the Use-Case:
/// the gMSB by 21027; the NB (21027) and the LF (21025) come from marktd, and
/// with no marktd both are escalated by name (IFTSTA AHB 2.1 Kap. 6.4, S. 24).
#[tokio::test]
async fn the_wmsb_reports_its_scheitern_to_every_role_or_escalates_it() {
    let state = ersteinbau_party(OWN_MP_ID, "MSB").await;
    assert!(matches!(
        receive_wmsb_vorgang(&state, "VORAB-BGM-1", "1").await,
        IngestOutcome::Spawned { .. }
    ));
    dispatch_command(
        &state,
        mako_engine::envelope::Akteur::System,
        "wim.ersteinbau.beantworten",
        &serde_json::json!({ "melo_id": MELO_ID, "market_reference":received_reference(PARTNER_MP_ID,OWN_MP_ID,"VORAB-BGM-1"), "antwortcode": "A02" }),
    )
    .await
    .expect("A02 announces the Eigenausbau");
    let refused = dispatch_command(
        &state,
        mako_engine::envelope::Akteur::System,
        "wim.ersteinbau.scheitern-melden",
        &serde_json::json!({ "melo_id": MELO_ID, "market_reference":received_reference(PARTNER_MP_ID,OWN_MP_ID,"VORAB-BGM-1"), "grund": "A99" }),
    )
    .await;
    assert!(
        matches!(refused, Err(DispatchError::InvalidPayload(_))),
        "{refused:?}"
    );
    dispatch_command(
        &state,
        mako_engine::envelope::Akteur::System,
        "wim.ersteinbau.scheitern-melden",
        &serde_json::json!({ "melo_id": MELO_ID, "market_reference":received_reference(PARTNER_MP_ID,OWN_MP_ID,"VORAB-BGM-1"), "grund": "Z74", "reason": "kein Zugang" }),
    )
    .await
    .expect("reported");
    let scheitern: Vec<_> = outbox(&state, "IFTSTA")
        .await
        .into_iter()
        .filter(|(_, p)| p["pid"] == 21027 || p["pid"] == 21025)
        .collect();
    assert_eq!(scheitern.len(), 1, "{scheitern:?}");
    assert_eq!(scheitern[0].0, PARTNER_MP_ID, "the gMSB");
    let mut eskaliert: Vec<String> = outbox(&state, mako_engine::outbox::PROCESS_FAILED)
        .await
        .into_iter()
        .filter_map(|(_, p)| p["recipient_role"].as_str().map(str::to_owned))
        .collect();
    eskaliert.sort();
    assert_eq!(eskaliert, ["LF", "NB"]);
}

#[test]
fn only_an_msb_runs_the_ersteinbau() {
    for role in ["NMSB", "AMSB"] {
        for command in [
            "wim.ersteinbau.beantworten",
            "wim.ersteinbau.scheitern-melden",
        ] {
            assert_eq!(
                validate_command(command, Some(role), &roles(&["MSB", role])).unwrap(),
                role
            );
        }
    }
    for command in [
        "wim.ersteinbau.vorabinformation-senden",
        "wim.ersteinbau.marktpartner-informieren",
        "wim.ersteinbau.beantworten",
        "wim.ersteinbau.scheitern-melden",
    ] {
        for role in ["NB", "LF"] {
            assert!(
                validate_command(command, None, &roles(&[role])).is_err(),
                "{command} must be refused for {role}"
            );
        }
        assert_eq!(
            validate_command(command, Some("MSB"), &roles(&["MSB"])).unwrap(),
            "MSB"
        );
    }
}

// ── Preisanfrage (REQOTE 3500n → QUOTES 1500n) ───────────────────────────────

/// A QUOTES Angebot from the MSB, `LOC+172` the location the REQOTE named.
fn quotes(pid: u32) -> String {
    profile_skeleton(pid, PARTNER_MP_ID, OWN_MP_ID)
        .replace("DE00056266802AO6G56M11SN51G21M24S", MELO_ID)
}

/// The requester's command queues the REQOTE and opens the process the
/// MSB's QUOTES 15001 resumes by the location.
#[tokio::test]
async fn the_requester_sends_a_reqote_the_answering_quotes_resumes() {
    let state = state_for(&["NMSB"]).await;
    let body = serde_json::json!({
        "pid": 35001,
        "empfaenger_mp_id": PARTNER_MP_ID,
        "melo_id": MELO_ID,
    });
    let DispatchOutcome::Spawned { process_id } = dispatch_command(
        &state,
        mako_engine::envelope::Akteur::System,
        "wim.preisanfrage.anfragen",
        &body,
    )
    .await
    .expect("the MSBN sends its REQOTE") else {
        panic!("the REQOTE opens a process");
    };
    let reqote = outbox(&state, "REQOTE").await;
    assert_eq!(reqote.len(), 1);
    assert_eq!(reqote[0].0, PARTNER_MP_ID);
    assert_eq!(reqote[0].1["pid"], 35001);
    assert_eq!(reqote[0].1["location"], MELO_ID);

    assert!(matches!(
        dispatch_command(
            &state,
            mako_engine::envelope::Akteur::System,
            "wim.preisanfrage.anfragen",
            &body
        )
        .await,
        Err(DispatchError::DuplicateProcess { .. })
    ));

    let msg = edi_energy::parse(quotes(15001).as_bytes()).expect("parse QUOTES 15001");
    let outcome = ingest(&state)
        .dispatch(
            &msg,
            mako_wim::PREISANFRAGE_WORKFLOW_NAME,
            15001,
            time::OffsetDateTime::now_utc(),
        )
        .await
        .expect("dispatch QUOTES 15001");
    match outcome {
        IngestOutcome::Dispatched {
            process_id: resumed,
            ..
        } => assert_eq!(resumed, process_id),
        other => panic!("the QUOTES must resume the Preisanfrage, got {other:?}"),
    }
}

/// 35003 is the ESA Werteanfrage, not a Preisanfrage; a body without a
/// location, or naming two, is refused.
#[tokio::test]
async fn a_reqote_outside_the_preisanfrage_or_without_one_location_is_refused() {
    let state = state_for(&["NMSB"]).await;
    for bad in [
        serde_json::json!({ "pid": 35003, "empfaenger_mp_id": PARTNER_MP_ID, "melo_id": MELO_ID }),
        serde_json::json!({ "pid": 35001, "empfaenger_mp_id": PARTNER_MP_ID }),
        serde_json::json!({
            "pid": 35002, "empfaenger_mp_id": PARTNER_MP_ID,
            "melo_id": MELO_ID, "malo_id": "51238696012",
        }),
    ] {
        let out = dispatch_command(
            &state,
            mako_engine::envelope::Akteur::System,
            "wim.preisanfrage.anfragen",
            &bad,
        )
        .await;
        assert!(
            matches!(out, Err(DispatchError::InvalidPayload(_))),
            "{bad} must be refused, got {out:?}"
        );
    }
    assert!(outbox(&state, "REQOTE").await.is_empty());
}

/// `angebot-senden` leaves a QUOTES in the outbox — under the PID that
/// answers the stored REQOTE PID, to the REQOTE's sender, echoing the location.
#[tokio::test]
async fn angebot_senden_leaves_a_quotes_in_the_outbox() {
    let state = state_for(&["MSB"]).await;
    seed::<WimPreisanfrageWorkflow>(
        &state,
        mako_wim::PREISANFRAGE_WORKFLOW_NAME,
        PreisanfrageCommand::ReceiveReqote {
            pid: Pruefidentifikator::const_new(35001),
            sender: MarktpartnerCode::new(PARTNER_MP_ID),
            receiver: MarktpartnerCode::new(OWN_MP_ID),
            message_ref: MessageRef::new("REQOTE-IN-1"),
            validation_passed: true,
            validation_errors: vec![],
        },
        MELO_ID,
    )
    .await;
    dispatch_command(
        &state,
        mako_engine::envelope::Akteur::System,
        "wim.preisanfrage.angebot-senden",
        &serde_json::json!({ "melo_id": MELO_ID }),
    )
    .await
    .expect("the MSB answers the REQOTE");
    let quotes = outbox(&state, "QUOTES").await;
    assert_eq!(quotes.len(), 1, "the Angebot is a QUOTES on the wire");
    assert_eq!(quotes[0].0, PARTNER_MP_ID);
    assert_eq!(quotes[0].1["pid"], 15001);
    assert_eq!(quotes[0].1["sender"], OWN_MP_ID);
    assert_eq!(quotes[0].1["location"], MELO_ID);
}

#[test]
fn the_reqote_is_the_requesters_to_send() {
    for role in ["NMSB", "MSB", "LF", "NB"] {
        assert_eq!(
            validate_command("wim.preisanfrage.anfragen", Some(role), &roles(&[role])).unwrap(),
            role
        );
    }
    assert!(validate_command("wim.preisanfrage.anfragen", Some("BKV"), &roles(&["BKV"])).is_err());
}

// ── Geschäftsdatenanfrage (17132 → 55035/55095/55060 · 19101) ────────────────

/// The pending outbox entries of `message_type`, whole.
async fn outbox_messages(
    state: &CommandsApiState,
    message_type: &str,
) -> Vec<mako_engine::outbox::OutboxMessage> {
    state
        .store
        .pending_now(1_000)
        .await
        .expect("read outbox")
        .into_iter()
        .filter(|m| m.message_type.as_ref() == message_type)
        .collect()
}

#[tokio::test]
async fn a_combined_deployment_sends_the_zuordnungsmeldung_as_its_nb() {
    use crate::core::{config::PartyConfig, party_registry::MpIdRegistry};
    let mut state = state_for(&["NB", "LF"]).await;
    let party = |mp: &str, role: &str, primary| PartyConfig {
        mp_id: mp.into(),
        roles: vec![role.into()],
        primary,
        agency: None,
        as4: None,
    };
    state.parties = Arc::new(
        MpIdRegistry::from_config(&[
            party(OWN_MP_ID, "LF", true),
            party("9900077000006", "NB", false),
        ])
        .unwrap(),
    );
    dispatch_command(
        &state,
        mako_engine::envelope::Akteur::System,
        "gpke.zuordnung.beenden",
        &serde_json::json!({"malo_id":"51238696012","empfaenger_mp_id":PARTNER_MP_ID,
            "transaktionsgrund":"ZD9","process_date":"20261201"}),
    )
    .await
    .unwrap();
    let messages = outbox(&state, "UTILMD").await;
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].1["sender"], "9900077000006");
}

/// Render an outbox entry as `own` would send it and require the result to
/// pass its AHB column.
fn render_ahb_valid(msg: &mako_engine::outbox::OutboxMessage, own: &str, role: &str) -> String {
    let registry = crate::core::party_registry::MpIdRegistry::from_config(&[
        crate::core::config::PartyConfig {
            mp_id: own.to_owned(),
            roles: vec![role.to_owned()],
            primary: true,
            agency: None,
            as4: None,
        },
    ])
    .expect("registry");
    let rendered = crate::orchestrator::edifact_renderer::render_to_wire_bytes(msg, &registry)
        .unwrap_or_else(|e| panic!("{} renders: {e}", msg.message_type));
    let wire = String::from_utf8_lossy(&rendered.bytes).into_owned();
    edi_energy::EdiEnergyMessage::validate(&edi_energy::parse(wire.as_bytes()).expect("parse"))
        .expect("validate")
        .into_error_result()
        .unwrap_or_else(|e| panic!("must be AHB-conformant: {e:#?}\n{wire}"));
    wire
}

/// The profile's own skeleton of an Anwendungsfall, from the NB to the partner.
fn profile_skeleton(pid: u32, sender: &str, receiver: &str) -> String {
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
                sender: sender.to_owned(),
                receiver: receiver.to_owned(),
            },
        )
        .expect("skeleton");
    String::from_utf8_lossy(&bytes).into_owned()
}

const GDA_NUMMER: &str = "GDA-4711";

/// The NB's side: an inbound 17132 from the partner, open and owed an answer.
async fn seed_gda_eingang(state: &CommandsApiState) {
    use mako_gpke::geschaeftsdatenanfrage::{GdaAnfrage, GdaCommand, netzbetreiber_key};
    seed::<mako_gpke::GpkeGeschaeftsdatenanfrageWorkflow>(
        state,
        mako_gpke::GDA_WORKFLOW_NAME,
        GdaCommand::ReceiveAnfrage {
            pid: Pruefidentifikator::const_new(17132),
            anfrage: GdaAnfrage {
                anfragender: MarktpartnerCode::new(PARTNER_MP_ID),
                netzbetreiber: MarktpartnerCode::new(OWN_MP_ID),
                lokation_id: "51238696012".to_owned(),
                anfrage_nummer: MessageRef::new(GDA_NUMMER),
            },
            message_ref: MessageRef::new("UNH17132"),
            validation_passed: true,
            validation_errors: vec![],
        },
        &netzbetreiber_key(PARTNER_MP_ID, GDA_NUMMER),
    )
    .await;
}

/// The LF's Anfrage leaves an AHB-valid ORDERS 17132 carrying its
/// Anfrage-Nummer in `BGM` DE 1004, and the NB's UTILMD 55035 that echoes the
/// number in `SG6 RFF+AAV` resumes that very process.
#[tokio::test]
async fn the_anfrage_sends_17132_and_the_inbound_55035_resumes_it() {
    let state = state_for(&["LF"]).await;
    let body = serde_json::json!({
        "lokation_id": "51238696012",
        "nb_mp_id": PARTNER_MP_ID,
        "anfrage_nummer": GDA_NUMMER,
    });
    let DispatchOutcome::Spawned { process_id } = dispatch_command(
        &state,
        mako_engine::envelope::Akteur::System,
        "gpke.geschaeftsdatenanfrage.anfragen",
        &body,
    )
    .await
    .expect("the LF sends its Anfrage") else {
        panic!("the Anfrage opens a process");
    };
    let orders = outbox_messages(&state, "ORDERS").await;
    assert_eq!(orders.len(), 1);
    assert_eq!(orders[0].recipient.as_ref(), PARTNER_MP_ID);
    let wire = render_ahb_valid(&orders[0], OWN_MP_ID, "LF");
    assert!(wire.contains(&format!("BGM+Z14+{GDA_NUMMER}'")), "{wire}");
    assert!(wire.contains("RFF+Z13:17132'"), "{wire}");
    assert!(wire.contains("LOC+172+51238696012'"), "{wire}");

    // A second Anfrage under the same number is refused while the first waits.
    assert!(matches!(
        dispatch_command(
            &state,
            mako_engine::envelope::Akteur::System,
            "gpke.geschaeftsdatenanfrage.anfragen",
            &body
        )
        .await,
        Err(DispatchError::DuplicateProcess { .. })
    ));

    let edi = profile_skeleton(55_035, OWN_MP_ID, PARTNER_MP_ID)
        .replace("RFF+AAV:REF55035", &format!("RFF+AAV:{GDA_NUMMER}"))
        // The NB answers: every party — UNB and NAD+MS/MR — the other way round.
        .replace(OWN_MP_ID, "\u{0}")
        .replace(PARTNER_MP_ID, OWN_MP_ID)
        .replace('\u{0}', PARTNER_MP_ID);
    assert!(edi.contains(&format!("RFF+AAV:{GDA_NUMMER}")), "{edi}");
    let msg = edi_energy::parse(edi.as_bytes()).expect("parse UTILMD 55035");
    let outcome = ingest(&state)
        .dispatch(
            &msg,
            mako_gpke::GDA_WORKFLOW_NAME,
            55_035,
            time::OffsetDateTime::now_utc(),
        )
        .await
        .expect("dispatch 55035");
    match outcome {
        IngestOutcome::Dispatched {
            process_id: resumed,
            ..
        } => assert_eq!(resumed, process_id, "the 55035 resumes the LF's Anfrage"),
        other => panic!("the 55035 must resume the Anfrage, got {other:?}"),
    }
}

/// Without a number the command issues one that fits `BGM` DE 1004.
#[tokio::test]
async fn the_anfrage_issues_its_own_number() {
    let state = state_for(&["MSB"]).await;
    let body = serde_json::json!({
        "lokation_id": MELO_ID,
        "nb_mp_id": PARTNER_MP_ID,
    });
    dispatch_command(
        &state,
        mako_engine::envelope::Akteur::System,
        "gpke.geschaeftsdatenanfrage.anfragen",
        &body,
    )
    .await
    .expect("the MSB sends its Anfrage");
    let orders = outbox(&state, "ORDERS").await;
    let nummer = orders[0].1["document_id"].as_str().expect("a number");
    assert!(nummer.starts_with("GDA") && nummer.len() == 35, "{nummer}");
    assert_eq!(orders[0].1["location"], MELO_ID);
}

/// The NB's answer is built from marktd's record, never from the caller: a
/// body carrying Stammdaten is refused as an unknown key, and without a
/// readable marktd the answer is refused `503`, nothing is sent and the
/// Anfrage stays open — its 1-WT window keeps running. The answer from a
/// marktd that holds the bündel is `tests/it/e2e_gpke_gda_marktd.rs`.
#[tokio::test]
async fn the_nb_answer_reads_marktd_and_refuses_without_it() {
    for pid in [55_035, 55_095, 55_060] {
        let state = state_for(&["NB"]).await;
        seed_gda_eingang(&state).await;
        let mut body = serde_json::json!({
            "anfragender_mp_id": PARTNER_MP_ID,
            "anfrage_nummer": GDA_NUMMER,
            "antwort_pid": pid,
        });
        assert!(
            matches!(
                dispatch_command(
                    &state,
                    mako_engine::envelope::Akteur::System,
                    "gpke.geschaeftsdatenanfrage.beantworten",
                    &body
                )
                .await,
                Err(DispatchError::MarktdUnavailable(_))
            ),
            "{pid}: without marktd there is no answer"
        );
        body["stammdaten"] = serde_json::json!({ "lokationen": [], "bloecke": [] });
        assert!(
            matches!(
                dispatch_command(
                    &state,
                    mako_engine::envelope::Akteur::System,
                    "gpke.geschaeftsdatenanfrage.beantworten",
                    &body
                )
                .await,
                Err(DispatchError::InvalidPayload(_))
            ),
            "{pid}: the caller's Stammdaten are not a field"
        );
        assert!(outbox(&state, "UTILMD").await.is_empty(), "{pid}");
        let current = super::current_state::<mako_gpke::GpkeGeschaeftsdatenanfrageWorkflow>(
            &state,
            &mako_gpke::geschaeftsdatenanfrage::netzbetreiber_key(PARTNER_MP_ID, GDA_NUMMER),
            mako_gpke::GDA_WORKFLOW_NAME,
        )
        .await
        .expect("state");
        assert!(
            matches!(current, mako_gpke::GdaState::Offen(_)),
            "{pid}: the Anfrage stays open, got {current:?}"
        );
    }
}

/// An answer that is no UTILMD answer to a 17132 is refused and nothing is
/// sent.
#[tokio::test]
async fn an_answer_outside_the_column_is_refused() {
    let state = state_for(&["NB"]).await;
    seed_gda_eingang(&state).await;
    let body = serde_json::json!({
        "anfragender_mp_id": PARTNER_MP_ID,
        "anfrage_nummer": GDA_NUMMER,
        "antwort_pid": 55_036,
    });
    assert!(matches!(
        dispatch_command(
            &state,
            mako_engine::envelope::Akteur::System,
            "gpke.geschaeftsdatenanfrage.beantworten",
            &body
        )
        .await,
        Err(DispatchError::InvalidPayload(_))
    ));
    assert!(outbox(&state, "UTILMD").await.is_empty());
}

/// The NB's Ablehnung leaves an AHB-valid ORDRSP 19101 naming the ORDERS by
/// `SG1 RFF+ON` and the code with its EBD in `SG2 AJT`.
#[tokio::test]
async fn the_nb_refuses_with_an_ahb_valid_ordrsp_19101() {
    for (anfragender, code, ebd) in [("LF", "A01", "E_0441"), ("MSB", "A02", "E_0443")] {
        let state = state_for(&["NB"]).await;
        seed_gda_eingang(&state).await;
        let body = serde_json::json!({
            "anfragender_mp_id": PARTNER_MP_ID,
            "anfrage_nummer": GDA_NUMMER,
            "anfragender": anfragender,
            "antwortcode": code,
        });
        dispatch_command(
            &state,
            mako_engine::envelope::Akteur::System,
            "gpke.geschaeftsdatenanfrage.ablehnen",
            &body,
        )
        .await
        .unwrap_or_else(|e| panic!("the NB refuses ({anfragender}): {e:?}"));
        let ordrsp = outbox_messages(&state, "ORDRSP").await;
        assert_eq!(ordrsp.len(), 1);
        let wire = render_ahb_valid(&ordrsp[0], OWN_MP_ID, "NB");
        assert!(wire.contains("BGM+Z14+"), "{wire}");
        assert!(wire.contains(&format!("RFF+ON:{GDA_NUMMER}'")), "{wire}");
        assert!(wire.contains("RFF+Z13:19101'"), "{wire}");
        assert!(wire.contains(&format!("AJT+{code}+{ebd}'")), "{wire}");
    }
    // `A02` „Kein iMS verbaut" is not a ground of `E_0441`.
    let state = state_for(&["NB"]).await;
    seed_gda_eingang(&state).await;
    let body = serde_json::json!({
        "anfragender_mp_id": PARTNER_MP_ID,
        "anfrage_nummer": GDA_NUMMER,
        "anfragender": "LF",
        "antwortcode": "A02",
    });
    assert!(
        dispatch_command(
            &state,
            mako_engine::envelope::Akteur::System,
            "gpke.geschaeftsdatenanfrage.ablehnen",
            &body
        )
        .await
        .is_err()
    );
}

/// The LF or MSB asks and only the NB answers; the Anfrage, open to both,
/// states its `marktrolle`.
#[test]
fn the_geschaeftsdatenanfrage_runs_on_its_roles() {
    for role in ["NB", "ESA"] {
        assert!(
            validate_command(
                "gpke.geschaeftsdatenanfrage.anfragen",
                None,
                &roles(&[role])
            )
            .is_err(),
            "the Anfrage must be refused for {role}"
        );
    }
    // Open to two roles, so the Anfrage always states which one asks.
    for role in ["LF", "MSB"] {
        assert_eq!(
            validate_command(
                "gpke.geschaeftsdatenanfrage.anfragen",
                Some(role),
                &roles(&[role])
            )
            .unwrap(),
            role
        );
        assert!(
            validate_command(
                "gpke.geschaeftsdatenanfrage.anfragen",
                None,
                &roles(&[role])
            )
            .is_err(),
            "{role} must state the marktrolle"
        );
    }
    for command in [
        "gpke.geschaeftsdatenanfrage.beantworten",
        "gpke.geschaeftsdatenanfrage.ablehnen",
    ] {
        for role in ["LF", "MSB"] {
            assert!(
                validate_command(command, None, &roles(&[role])).is_err(),
                "{command} must be refused for {role}"
            );
        }
        assert_eq!(
            validate_command(command, None, &roles(&["NB"])).unwrap(),
            "NB"
        );
    }
}
