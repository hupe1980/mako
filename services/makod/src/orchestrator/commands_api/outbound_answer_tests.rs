//! The outbound legs that only a command can send.
//!
//! Each of these workflows routes its inbound side through the ingest
//! dispatcher and owes an outbound message no counterparty message triggers:
//! the NB's answer to a Stornierungsanfrage, the gMSB's Vorabinformation and
//! the wMSB's answer to it, the requester's REQOTE and the MSB's QUOTES. A
//! command that is not registered leaves the obligation unmeetable however
//! complete the workflow is, so each test posts the command and reads the
//! outbox for the message it must leave there.

use mako_test_support::postgres::postgres;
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
        parties: crate::party_registry::MpIdRegistry::single_as(
            if roles.contains(&"GNB") {
                GAS_OWN_MP_ID
            } else {
                OWN_MP_ID
            },
            // One `[[party]]` holds one role, so a single-role state sends as it.
            match roles {
                [role] => role,
                _ => "NB",
            },
        ),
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

async fn receive_gpke_storno(state: &CommandsApiState, sender: &str) -> serde_json::Value {
    let order = edi_energy::parse(profile_skeleton(55022, sender, OWN_MP_ID).as_bytes()).unwrap();
    let edi_energy::AnyMessage::Utilmd(u) = &order else {
        unreachable!()
    };
    let transaction = u.transactions()[0].vorgangsnummer().unwrap();
    let document = crate::orchestrator::adapters::document_number(&order).unwrap();
    assert!(matches!(
        ingest(state)
            .dispatch(
                &order,
                mako_gpke::STORNIERUNG_GPKE_WORKFLOW_NAME,
                55022,
                time::macros::datetime!(2026-11-04 10:00 UTC)
            )
            .await
            .unwrap(),
        IngestOutcome::Spawned { .. }
    ));
    serde_json::json!({"vorgang_id":transaction,"requester_mp_id":sender,"document":document})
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
            original_transaction: "ORIGINAL".into(),
            document_code: "E01".to_owned(),
            document_date: "20261104".to_owned(),
            message_ref: MessageRef::new("STORNO-1"),
            validation_passed: true,
            validation_errors: vec![],
        },
        &crate::orchestrator::market_reference::incoming_gas_withdrawal(
            GAS_PARTNER_MP_ID,
            GAS_OWN_MP_ID,
            VORGANG_ID,
        ),
    )
    .await;
}

#[tokio::test]
async fn the_nb_confirms_a_strom_stornierung_with_utilmd_55023() {
    let state = state_for(&["NB"]).await;
    let body = receive_gpke_storno(&state, PARTNER_MP_ID).await;
    let other = receive_gpke_storno(&state, "9907317000007").await;
    assert_eq!(body["vorgang_id"], other["vorgang_id"]);
    assert_eq!(body["document"], other["document"]);
    for field in ["document", "requester_mp_id", "vorgang_id"] {
        let mut wrong = body.clone();
        wrong[field] = "unissued".into();
        assert!(
            dispatch_command(
                &state,
                Akteur::System,
                "gpke.stornierung.bestaetigen",
                &wrong
            )
            .await
            .is_err()
        );
    }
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

/// The Altlieferant answers the Stornierung of a Kündigung it received: an
/// LF deployment that could not would leave the new supplier's 55022 open.
#[tokio::test]
async fn the_altlieferant_confirms_a_strom_stornierung_with_utilmd_55023() {
    let state = state_for(&["LF"]).await;
    let body = receive_gpke_storno(&state, PARTNER_MP_ID).await;
    dispatch_command(
        &state,
        Akteur::System,
        "gpke.stornierung.bestaetigen",
        &body,
    )
    .await
    .expect("the LF answers the 55022");
    let utilmd = outbox(&state, "UTILMD").await;
    assert_eq!(utilmd.len(), 1, "one answer: {utilmd:?}");
    assert_eq!(utilmd[0].0, PARTNER_MP_ID);
    assert_eq!(utilmd[0].1["pid"], 55023);
    assert_renders_to_its_profile(&state, &utilmd[0]);
}

#[tokio::test]
async fn the_nb_refuses_a_strom_stornierung_with_utilmd_55024() {
    let state = state_for(&["NB"]).await;
    let mut body = receive_gpke_storno(&state, PARTNER_MP_ID).await;

    // E14 without its Erläuterung, a bemerkung on Z14, a code outside S_0087
    // and an unknown field are refused before anything is sent.
    for mut bad in [
        serde_json::json!({ "vorgang_id": VORGANG_ID, "antwortcode": "E14" }),
        serde_json::json!({ "vorgang_id": VORGANG_ID, "antwortcode": "Z14", "bemerkung": "x" }),
        serde_json::json!({ "vorgang_id": VORGANG_ID, "antwortcode": "A99" }),
        serde_json::json!({ "vorgang_id": VORGANG_ID, "antwortcode": "Z14", "grund": "x" }),
    ] {
        bad.as_object_mut()
            .unwrap()
            .extend(body.as_object().unwrap().clone());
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

    body["antwortcode"] = "Z14".into();
    dispatch_command(
        &state,
        mako_engine::envelope::Akteur::System,
        "gpke.stornierung.ablehnen",
        &body,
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
async fn the_gnb_refuses_an_unmatched_gas_stornierung_with_utilmd_44024() {
    let state = state_for(&["GNB"]).await;
    seed_geli_storno(&state).await;
    dispatch_command(
        &state,
        mako_engine::envelope::Akteur::System,
        "geli.stornierung.ablehnen",
        &serde_json::json!({
            "requester_mp_id":GAS_PARTNER_MP_ID, "vorgang_id": VORGANG_ID,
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
    assert!(
        dispatch_command(
            &other,
            mako_engine::envelope::Akteur::System,
            "geli.stornierung.bestaetigen",
            &serde_json::json!({"requester_mp_id":GAS_PARTNER_MP_ID,"vorgang_id":VORGANG_ID})
        )
        .await
        .is_err()
    );
    assert!(outbox(&other, "UTILMD").await.is_empty());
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

/// The answer is the receiver's — the NB, or the Altlieferant on a Kündigung
/// („zurück an den Absender", UTILMD AHB Strom 2.2 Kap. 9.6): a MSB cannot
/// post it, and a Strom role cannot answer as the Gas one.
#[test]
fn the_stornierung_decision_requires_a_receiving_role() {
    for (command, role) in [
        ("gpke.stornierung.bestaetigen", "MSB"),
        ("gpke.stornierung.ablehnen", "MSB"),
        ("geli.stornierung.bestaetigen", "LF"),
        ("geli.stornierung.ablehnen", "NB"),
    ] {
        assert!(
            validate_command(command, None, &roles(&[role])).is_err(),
            "{command} must be refused for {role}"
        );
    }
    for role in ["NB", "LF"] {
        assert_eq!(
            validate_command("gpke.stornierung.ablehnen", Some(role), &roles(&[role])).unwrap(),
            role
        );
    }
    assert_eq!(
        validate_command(
            "geli.stornierung.bestaetigen",
            Some("GNB"),
            &roles(&["GNB"])
        )
        .unwrap(),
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
    let roles = edi_energy::profile::PartnerContext::from_roles(
        Some(sender_role.into()),
        Some(receiver_role.into()),
    );
    let report = message
        .validate_on_date_with_partners(mako_fristen::berlin_date(received_at), &roles)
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
    incumbent: &'static str,
) -> (
    Arc<mako_markt::marktd_client::MarktdClient>,
    Arc<std::sync::RwLock<serde_json::Value>>,
    tokio::task::JoinHandle<()>,
) {
    let supply_records = Arc::new(std::sync::RwLock::new(supply));
    let router = axum::Router::new()
        .route("/api/v1/melos/{melo_id}/msb", axum::routing::get(move || async move {
            axum::Json(serde_json::json!({"msb_mp_id":incumbent}))
        }))
        .route("/api/v1/melos/{id}/lokationen", axum::routing::get(|| async {
            axum::Json(serde_json::json!([{"id": uuid::Uuid::new_v4(), "tenant": "stadtwerke-test", "von_typ":"MALO", "von_id":"51238696012", "nach_typ":"MELO", "nach_id":MELO_ID, "data":{}}]))
        }))
        .route("/api/v1/versorgung/{malo_id}", axum::routing::get(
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
    Box::pin(check_approved_notice("A03", None)).await;
}

#[tokio::test]
async fn a_lapsed_notice_keeps_its_approved_cutoff() {
    Box::pin(check_approved_notice("A04", None)).await;
}

/// fristen-and-deadlines/SR-034: a wMSB step-6 receipt and its request keep the original deadline.
#[tokio::test]
async fn a_wmsb_continuation_requires_its_addressed_failure_and_its_request() {
    Box::pin(check_approved_notice("A02", None)).await;
}

/// The expected wMSB answer starts at the hosted recipient’s commit and retains its date across delivery retries.
#[tokio::test]
async fn the_gmsb_expected_answer_uses_the_first_addressed_delivery() {
    use crate::as4_evidence::As4Evidence;
    use crate::ingest_dispatcher::IngestReceipt;
    use edi_energy::EdiEnergyMessage as _;
    use mako_engine::deadline::DeadlineStore as _;
    let sender = ersteinbau_party(OWN_MP_ID, "MSB").await;
    let mut receiver = ersteinbau_party(PARTNER_MP_ID, "MSB").await;
    receiver.store = sender.store.clone();
    receiver.tenant_id = sender.tenant_id;
    let initial = time::macros::datetime!(2027-04-15 10:00 UTC);
    let received_at = time::macros::datetime!(2027-04-16 22:30 UTC);
    let body = serde_json::json!({"melo_id": MELO_ID, "wmsb_mp_id": PARTNER_MP_ID, "umstellungszeitpunkt": "2027-11-30"});
    als(
        Akteur::System,
        super::ersteinbau::dispatch_wim_ersteinbau_vorabinformation(&sender, &body, initial),
    )
    .await
    .unwrap();
    let msg = sender
        .store
        .pending_now(100)
        .await
        .unwrap()
        .into_iter()
        .find(|m| m.message_type.as_ref() == "IFTSTA")
        .unwrap();
    let ledger = As4Evidence::new((*sender.store).clone(), sender.tenant_id);
    let (parent, pid) = ledger.delivery_owner(&msg).unwrap().unwrap();
    let deadlines = sender.store.as_deadline_store();
    assert!(
        deadlines
            .for_stream(&msg.stream_id)
            .await
            .unwrap()
            .is_empty()
    );
    let wire = crate::edifact_renderer::render_to_wire_bytes(&msg, &sender.parties).unwrap();
    let edi = edi_energy::parse(&wire.bytes).unwrap();
    let key = As4Evidence::local_receipt_key(msg.message_id);
    assert!(
        ledger
            .record_local_delivery(&msg, parent, pid, edi.message_ref(), OWN_MP_ID)
            .await
            .is_err()
    );
    let dispatcher = ingest(&receiver).with_mp_id_registry(receiver.parties.clone());
    dispatcher
        .dispatch_with_receipt(
            &edi,
            mako_wim::ersteinbau::WORKFLOW_NAME,
            pid,
            received_at,
            Some(IngestReceipt::Local(&key)),
        )
        .await
        .unwrap();
    for _ in 0..2 {
        ledger
            .record_local_delivery(&msg, parent, pid, edi.message_ref(), OWN_MP_ID)
            .await
            .unwrap();
    }
    let history = mako_engine::event_store::EventStore::load(sender.store.as_ref(), &msg.stream_id)
        .await
        .unwrap();
    let evidence: Vec<_> = history
        .iter()
        .filter(|e| e.receipt_key.as_deref() == Some(key.as_str()))
        .collect();
    assert_eq!(evidence.len(), 1);
    assert_eq!(evidence[0].received_at, Some(received_at));
    let entries = deadlines.for_stream(&msg.stream_id).await.unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(
        entries[0].label(),
        mako_wim::ersteinbau::ANTWORT_WINDOW_LABEL
    );
    assert_eq!(
        entries[0].due_at(),
        mako_wim::ersteinbau::antwort_deadline(received_at).unwrap()
    );
    let sent = sender
        .store
        .pending_now(100)
        .await
        .unwrap()
        .into_iter()
        .filter(|m| m.message_type.as_ref() == "ProcessDelivered")
        .collect::<Vec<_>>();
    assert_eq!(sent.len(), 1);
    let notice = crate::erp_adapter::erp_event(&sent[0]).unwrap().unwrap();
    assert_eq!(notice.occurred_at, received_at);
}

async fn check_approved_notice(
    code: &str,
    obs: Option<&processd::obs::project::ObsState>,
) -> Vec<NoticeProjection> {
    use mako_engine::event_store::EventStore as _;
    let mut state = ersteinbau_party(OWN_MP_ID, "MSB").await;
    use processd::obs::domain::AnswerContext;
    let mut projections = Vec::new();
    let fire_deadline = code == "A04";
    let answer_pid = if code == "A03" { 21030 } else { 21031 };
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
        Box::pin(dispatch_command(
            &state,
            mako_engine::envelope::Akteur::System,
            "wim.ersteinbau.beantworten",
            &serde_json::json!({ "melo_id": MELO_ID, "antwortcode": "A03" }),
        ))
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
        Box::pin(receive_committed_iftsta(
            &state,
            &wmsb,
            announcement,
            received_at,
            "MSB",
            "MSB",
        ))
        .await
    };
    assert!(matches!(receive().await, IngestOutcome::Spawned { .. }));
    assert!(matches!(receive().await, IngestOutcome::Dispatched { .. }));
    let due = mako_wim::ersteinbau::antwort_deadline(received_at).unwrap();
    projections
        .push(notice_projection(&wmsb, "ProcessInitiated", AnswerContext::Owed, Some(due)).await);
    projections
        .push(notice_projection(&state, "ProcessInitiated", AnswerContext::Expected, None).await);
    let answer = serde_json::json!({
        "melo_id": MELO_ID, "market_reference":received_reference(OWN_MP_ID,PARTNER_MP_ID,doc), "antwortcode": code
    });
    Box::pin(dispatch_command(
        &wmsb,
        Akteur::System,
        "wim.ersteinbau.beantworten",
        &answer,
    ))
    .await
    .expect("the addressed wMSB can answer exactly this announcement");
    let replies = wmsb.store.pending_now(100).await.unwrap();
    let reply = replies
        .iter()
        .find(|m| m.message_type.as_ref() == "IFTSTA")
        .unwrap();
    assert_eq!(reply.payload["pid"], answer_pid);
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
        let result = Box::pin(dispatcher.dispatch(
            &msg,
            mako_wim::ersteinbau::WORKFLOW_NAME,
            answer_pid,
            received_at,
        ))
        .await;
        assert!(
            matches!(result, Err(_) | Ok(IngestOutcome::Skipped { .. })),
            "{result:?}"
        );
    }
    assert!(outbox(&state, "ProcessCompleted").await.is_empty());
    let outcome = Box::pin(receive_committed_iftsta(
        &wmsb,
        &state,
        reply,
        received_at,
        "MSB",
        "MSB",
    ))
    .await;
    match outcome {
        IngestOutcome::Dispatched {
            process_id: resumed,
            ..
        } => assert_eq!(resumed, process_id, "the 21030 resumes the gMSB's Vorgang"),
        other => panic!("the 21030 must resume the Vorgang, got {other:?}"),
    }

    assert!(
        matches!(Box::pin(receive_committed_iftsta(&wmsb, &state, reply, received_at, "MSB", "MSB")).await, IngestOutcome::Dispatched { process_id: resumed, .. } if resumed == process_id)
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
    let (client, supply_records, server) =
        serve_ersteinbau_supply(supply.clone(), PARTNER_MP_ID).await;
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
            Box::pin(receive_committed_iftsta(
                &state,
                &local,
                entry,
                time::macros::datetime!(2027-08-30 08:00 UTC),
                "MSB",
                role,
            ))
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
    let mut continued = info.clone();
    continued["continuation"] = serde_json::json!({
        "attempted_on": "2027-12-01", "field_report": "visit-17",
        "next_installation": "2028-02-01"
    });
    if code == "A02" {
        use edi_energy::EdiEnergyMessage as _;
        let visit = time::macros::datetime!(2027-12-01 10:00 UTC);
        assert!(
            als(Akteur::System, send(&state, &continued, visit))
                .await
                .is_err()
        );
        let lost = serde_json::json!({"melo_id": MELO_ID, "market_reference": received_reference(OWN_MP_ID, PARTNER_MP_ID, doc), "grund": "Z74"});
        Box::pin(dispatch_command(
            &wmsb,
            Akteur::System,
            "wim.ersteinbau.scheitern-melden",
            &lost,
        ))
        .await
        .unwrap();
        let failures = wmsb.store.pending_now(100).await.unwrap();
        let failure = failures
            .iter()
            .find(|m| {
                m.message_type.as_ref() == "IFTSTA"
                    && m.payload["pid"] == 21027
                    && m.recipient.as_ref() == OWN_MP_ID
            })
            .unwrap();
        let wire = crate::edifact_renderer::render_to_wire_bytes(failure, &wmsb.parties).unwrap();
        let message = edi_energy::parse(&wire.bytes).unwrap();
        let edi_energy::AnyMessage::Iftsta(report) = &message else {
            panic!("expected 21027");
        };
        let report = crate::adapters::wmsb_failure(report, visit.date()).unwrap();
        assert_eq!(message.detect_pruefidentifikator().unwrap().as_u32(), 21027);
        use mako_engine::{
            builder::EngineModule,
            marktrolle::{DeploymentRoles, Marktrolle},
            pid_router::PidRouter,
        };
        let mut router = PidRouter::new();
        mako_wim::WimModule
            .register_pids_with_roles(&mut router, &DeploymentRoles::from_roles([Marktrolle::Msb]));
        let workflow = router.route(21027).expect("gMSB receives the wMSB failure");
        let text = std::str::from_utf8(&wire.bytes).unwrap();
        for changed in [
            text.replace(PARTNER_MP_ID, "9900077000006"),
            text.replace("CNI+1'", "CNI+2'"),
            text.replace("RFF+Z13:21027'", "RFF+Z13:21027'RFF+ACW:OTHER'"),
        ] {
            let msg = edi_energy::parse(changed.as_bytes()).unwrap();
            let result = Box::pin(
                ingest(&state)
                    .with_mp_id_registry(state.parties.clone())
                    .dispatch(&msg, workflow, 21027, visit),
            )
            .await;
            assert!(
                matches!(result, Err(_) | Ok(IngestOutcome::Skipped { .. })),
                "{result:?}: {changed}"
            );
        }
        for at in [visit, visit + time::Duration::days(1)] {
            let outcome = Box::pin(
                ingest(&state)
                    .with_mp_id_registry(state.parties.clone())
                    .dispatch(&message, workflow, 21027, at),
            )
            .await
            .unwrap();
            assert!(
                matches!(outcome, IngestOutcome::Dispatched { process_id: id,.. } if id == process_id)
            );
        }
        assert!(
            als(Akteur::System, send(&state, &continued, visit))
                .await
                .is_err()
        );
        continued["continuation"]["wmsb_request"] = serde_json::json!({
            "request_ref": "request-14", "failure_reference": {"dokumentennummer": "another-report", "vorgangsnummer":"1"}
        });
        assert!(
            als(Akteur::System, send(&state, &continued, visit))
                .await
                .is_err()
        );
        continued["continuation"]["wmsb_request"]["failure_reference"] =
            serde_json::to_value(report.reference).unwrap();
    }
    let too_late = time::macros::datetime!(2028-01-26 10:00 UTC);
    let cutoff = time::macros::datetime!(2028-01-25 10:00 UTC);
    assert!(
        matches!(als(Akteur::System, send(&state, &continued, too_late)).await,
        Err(DispatchError::NoticeWindowClosed { latest_send }) if latest_send == cutoff.date())
    );
    let mut unidentified = continued.clone();
    unidentified
        .as_object_mut()
        .unwrap()
        .remove("market_reference");
    assert!(
        als(Akteur::System, send(&state, &unidentified, cutoff))
            .await
            .is_err()
    );
    als(Akteur::System, send(&state, &continued, cutoff))
        .await
        .unwrap();
    let entries = outbox(&state, "IFTSTA").await;
    assert!(
        entries
            .iter()
            .any(|(recipient, payload)| recipient == "9900077000006"
                && payload["umstellungszeitpunkt"] == "20280201")
    );
    assert_eq!(
        entries
            .iter()
            .filter(|(recipient, _)| recipient == PARTNER_MP_ID)
            .count(),
        1
    );
    assert!(
        als(Akteur::System, send(&state, &continued, cutoff))
            .await
            .is_err()
    );
    server.abort();
    projections
}

/// fristen-and-deadlines/SR-022: processd reads the lifecycle events published by real addressed recipients.
#[tokio::test]
#[ignore = "requires PostgreSQL via Docker"]
async fn ersteinbau_recipient_outbox_reaches_processd() {
    use processd::obs::{pg::PgProcessProjectionRepository, project::ObsState};

    let (pool, _container) = postgres(4).await;
    processd::pg::MIGRATOR.run(&pool).await.unwrap();
    let obs = ObsState {
        repo: PgProcessProjectionRepository::new(pool),
        tenant: "stadtwerke-test".into(),
        verbundene_lieferanten: Arc::default(),
    };
    let projections = Box::pin(check_approved_notice("A03", Some(&obs))).await;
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
        assert_eq!(row.answer_context, context);
        let reference = row
            .market_reference
            .as_ref()
            .expect("the original tuple remains available after the answer");
        assert_eq!(reference.pruefidentifikator.as_deref(), Some("21029"));
        assert_eq!(reference.sender.role, "MSB");
        assert_eq!(reference.transaction.as_deref(), Some("1"));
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
async fn shortened_21029_requires_an_existing_case_record_and_a_future_installation() {
    let state = ersteinbau_party(OWN_MP_ID, "MSB").await;
    let now = time::macros::datetime!(2027-02-25 23:30 UTC);
    let send = super::ersteinbau::dispatch_wim_ersteinbau_vorabinformation;
    let evidence = serde_json::json!({
        "reason": "device_defect", "evidence_ref": "report-1",
        "recorded_on": "2027-02-26", "inform_by": "2027-03-03",
    });
    let mut body = serde_json::json!({
        "melo_id": MELO_ID, "wmsb_mp_id": PARTNER_MP_ID,
        "umstellungszeitpunkt": "2027-03-05", "short_notice": evidence,
    });
    for (field, invalid) in [
        ("evidence_ref", ""),
        ("recorded_on", "2027-02-27"),
        ("inform_by", "2027-02-25"),
        ("inform_by", "2027-03-05"),
        ("reason", "operator_override"),
    ] {
        body["short_notice"][field] = invalid.into();
        assert!(
            matches!(
                als(Akteur::System, send(&state, &body, now)).await,
                Err(DispatchError::InvalidPayload(_))
            ),
            "{field}={invalid}"
        );
        body["short_notice"] = evidence.clone();
    }
    assert!(outbox(&state, "IFTSTA").await.is_empty());
    als(Akteur::System, send(&state, &body, now)).await.unwrap();
    let packets = outbox(&state, "IFTSTA").await;
    assert_eq!(packets.len(), 1);
    assert_eq!(packets[0].0, PARTNER_MP_ID);
    assert!(!packets[0].1.to_string().contains("report-1"));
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
        field: "umstellungszeitpunkt",
        earliest_possible,
        ..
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

/// umbrella-handoff/SR-213. The wMSB's `E_0233` answer: `A03` rides 21030, `A04` rides 21031 — the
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
        let deadlines = async || {
            use mako_engine::deadline::DeadlineStore as _;
            state
                .store
                .as_deadline_store()
                .due_at(100, time::macros::datetime!(2027-07-01 00:00 UTC))
                .await
                .unwrap()
                .deadlines
                .into_iter()
                .filter(|d| d.label() == mako_wim::ersteinbau::ANTWORT_WINDOW_LABEL)
                .map(|d| (d.deadline_id(), d.process_id(), d.due_at()))
                .collect::<Vec<_>>()
        };
        let before = deadlines().await;
        assert_eq!(before.len(), 2);
        // A stale correlation must neither expose another MeLo's references nor authorize an answer.
        let other = "DE0001000001234567890000000000002";
        let key = crate::adapters::announcement_location(OWN_MP_ID, MELO_ID);
        let wrong_key = crate::adapters::announcement_location(OWN_MP_ID, other);
        super::seed_stale_alias(&state, &key, &wrong_key, 2).await;
        for mut wrong in [location_only.clone(), body.clone()] {
            wrong["melo_id"] = other.into();
            assert!(matches!(
                dispatch_command(&state, Akteur::System, "wim.ersteinbau.beantworten", &wrong).await,
                Err(DispatchError::MarketReferenceMismatch { ambiguous:false, candidates }) if candidates.is_empty()
            ));
        }
        // A second tenant may operate the same MSB and MeLo in this store.
        let mut foreign = state.clone();
        foreign.tenant = "other-tenant".into();
        foreign.tenant_id = TenantId::from_tenant(&foreign.tenant);
        let refused = dispatch_command(
            &foreign,
            Akteur::System,
            "wim.ersteinbau.beantworten",
            &body,
        )
        .await;
        assert!(
            matches!(refused, Err(DispatchError::MarketReferenceMismatch { ambiguous:false, candidates }) if candidates.is_empty())
        );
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
        assert_eq!(deadlines().await, before);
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

/// A 15001 must answer the original 35001 and reverse its market parties.
#[tokio::test]
async fn the_requester_sends_a_reqote_the_answering_quotes_resumes() {
    let state = state_for(&["NMSB"]).await;
    let body = serde_json::json!({
        "pid": 35001,
        "takeover": {"transfer_date":"2027-04-15", "contact":"Service", "contact_address":"msb@example.org", "sector":"strom"},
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

    let DispatchOutcome::Spawned { process_id: second } = dispatch_command(
        &state,
        mako_engine::envelope::Akteur::System,
        "wim.preisanfrage.anfragen",
        &body,
    )
    .await
    .unwrap() else {
        panic!("independent request")
    };
    assert_ne!(process_id, second);
    let original = reqote[0].1["document_id"].as_str().unwrap();
    let answer = quotes(15001).replace("REF15001", original);
    for invalid in [
        answer.replace(original, "UNRELATED"),
        answer.replace(PARTNER_MP_ID, "4012345000023"),
    ] {
        let msg = edi_energy::parse(invalid.as_bytes()).unwrap();
        assert!(matches!(
            ingest(&state)
                .dispatch(
                    &msg,
                    mako_wim::PREISANFRAGE_WORKFLOW_NAME,
                    15001,
                    time::OffsetDateTime::now_utc()
                )
                .await
                .unwrap(),
            IngestOutcome::Skipped { .. }
        ));
    }
    let msg = edi_energy::parse(answer.as_bytes()).unwrap();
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

async fn rehearse_price_answer(
    state: &CommandsApiState,
    command: &str,
    process: mako_engine::ids::ProcessId,
    location: &str,
    wire: &str,
    pid: u32,
) {
    use mako_engine::event_store::EventStore as _;
    let stream = mako_engine::ids::StreamId::for_process(state.tenant_id, &process);
    let version = state.store.stream_version(&stream).await.unwrap();
    let pending = state.store.len().await.unwrap();
    let market_role = probe::zulassen(state, command, Some("MSB")).unwrap();
    let payload = serde_json::json!({"process_id":process,"location_id":location,"nachricht":wire});
    let result = probe::rehearse(state, command, market_role, &payload)
        .await
        .unwrap();
    assert_eq!(result.urteil, probe::Urteil::Besteht, "{result:#?}");
    let [message] = result.nachrichten.as_slice() else {
        panic!("{result:#?}");
    };
    assert_eq!(message.pruefidentifikator, Some(pid));
    assert_eq!(message.empfaenger, OWN_MP_ID);
    assert_eq!(standalone_quotation(&message.wire), wire);
    if pid == 15002 {
        assert!(
            message
                .segmente
                .iter()
                .any(|s| s.tag == "CTA" && s.text.contains("Müller"))
        );
    }
    assert!(message.ahb_version.is_some() && message.formatversion.is_some());
    assert!(
        message
            .segmente
            .iter()
            .any(|s| s.text.starts_with("RFF+AAV:") && s.gruppe.is_some() && s.name.is_some())
    );
    assert_eq!(state.store.stream_version(&stream).await.unwrap(), version);
    assert_eq!(state.store.len().await.unwrap(), pending);
}

/// The original request identifies the price exchange across parties, deliveries and roles.
#[tokio::test]
async fn each_commercial_quotation_answers_its_addressed_reqote() {
    use mako_engine::event_store::EventStore as _;
    for (request_pid, offer_pid, role) in [
        (35002, 15002, "LF"),
        (35004, 15004, "NB"),
        (35004, 15004, "LF"),
        (35005, 15005, "NB"),
        (35005, 15005, "LF"),
    ] {
        let configured_party = |id: &str, role: &str| {
            Arc::new(
                crate::party_registry::MpIdRegistry::from_config(&[crate::config::PartyConfig {
                    mp_id: id.into(),
                    roles: vec![role.into()],
                    primary: true,
                    agency: None,
                    as4: None,
                }])
                .unwrap(),
            )
        };
        let mut buyer = state_for(&[role]).await;
        buyer.parties = configured_party(OWN_MP_ID, role);
        let mut seller = state_for(&["MSB"]).await;
        seller.parties = configured_party(PARTNER_MP_ID, "MSB");
        let document = format!("DOK{request_pid}");
        let request_wire = commercial_request(request_pid, role);
        let mut parsed = edi_energy::parse(request_wire.as_bytes()).unwrap();
        parsed.set_partner_context(edi_energy::profile::PartnerContext::from_roles(
            Some(role.into()),
            Some("MSB".into()),
        ));
        let (_, _, location) =
            crate::orchestrator::market_reference::quotation_parties_location(&parsed).unwrap();
        let command = serde_json::json!({"pid":request_pid,"empfaenger_mp_id":PARTNER_MP_ID,"location_id":location,"nachricht":request_wire});
        if (request_pid, role) == (35005, "LF") {
            let mut missing_contact = command.clone();
            missing_contact["nachricht"] = commercial_request(35005, "NB").into();
            let combined = state_for(&["LF", "NB"]).await;
            let result = in_rolle(
                "LF",
                dispatch_command(
                    &combined,
                    Akteur::System,
                    "wim.preisanfrage.anfragen",
                    &missing_contact,
                ),
            )
            .await;
            assert!(
                matches!(result, Err(DispatchError::InvalidPayload(_))),
                "{result:?}"
            );
            assert!(outbox(&combined, "REQOTE").await.is_empty());
        }
        if request_pid == 35004 {
            let other = if role == "LF" { "NB" } else { "LF" };
            let err = in_rolle(
                other,
                dispatch_command(
                    &buyer,
                    mako_engine::envelope::Akteur::System,
                    "wim.preisanfrage.anfragen",
                    &command,
                ),
            )
            .await;
            assert!(err.is_err());
        }
        let DispatchOutcome::Spawned {
            process_id: buyer_id,
        } = in_rolle(
            role,
            dispatch_command(
                &buyer,
                mako_engine::envelope::Akteur::System,
                "wim.preisanfrage.anfragen",
                &command,
            ),
        )
        .await
        .unwrap_or_else(|e| panic!("send {request_pid} as {role}: {e:?}"))
        else {
            panic!("requester")
        };
        assert_eq!(
            outbox(&buyer, "REQOTE").await[0].1["nachricht"],
            request_wire
        );
        let at = time::macros::datetime!(2026-10-05 10:00 UTC);
        let IngestOutcome::Spawned {
            process_id: seller_id,
            ..
        } = ingest(&seller)
            .dispatch(
                &parsed,
                mako_wim::PREISANFRAGE_WORKFLOW_NAME,
                request_pid,
                at,
            )
            .await
            .unwrap()
        else {
            panic!("received {request_pid}")
        };
        let replay = edi_energy::parse(fresh_quotation_ref(&request_wire).as_bytes()).unwrap();
        let later = at + time::Duration::days(1);
        assert!(
            matches!(ingest(&seller).dispatch(&replay,mako_wim::PREISANFRAGE_WORKFLOW_NAME,request_pid,later).await.unwrap(), IngestOutcome::Dispatched{process_id,..} if process_id==seller_id)
        );
        let notices: Vec<_> = seller
            .store
            .pending_now(100)
            .await
            .unwrap()
            .into_iter()
            .filter(|m| m.message_type.as_ref() == "ProcessInitiated")
            .collect();
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].occurred_at, Some(at));
        let mut expected = serde_json::json!({"pid":request_pid,"location_id":location,"request_document":document,"own_mp_id":PARTNER_MP_ID,"partner_mp_id":OWN_MP_ID});
        expected["requester_role"] = role.into();
        assert_eq!(notices[0].payload, expected);
        let offer = profile_skeleton(offer_pid, PARTNER_MP_ID, OWN_MP_ID);
        let mut offer = standalone_quotation(&offer)
            .replace(&format!("REF{offer_pid}"), &document)
            .replace("Mustermann", "Müller");
        if offer_pid == 15002 {
            let unsolicited = edi_energy::parse(offer.as_bytes()).unwrap();
            assert!(matches!(
                ingest(&buyer)
                    .dispatch(
                        &unsolicited,
                        mako_wim::PREISANFRAGE_WORKFLOW_NAME,
                        offer_pid,
                        at
                    )
                    .await
                    .unwrap(),
                IngestOutcome::Skipped { .. }
            ));
            offer = offer
                .replace("RFF+Z13", &format!("RFF+AAV:{document}'RFF+Z13"))
                .replace("UNT+16+", "UNT+17+");
        }
        rehearse_price_answer(
            &seller,
            mako_markt::commands::WIM_PREISANFRAGE_ANGEBOT_SENDEN,
            seller_id,
            location,
            &offer,
            offer_pid,
        )
        .await;
        dispatch_command(
            &seller,
            mako_engine::envelope::Akteur::System,
            "wim.preisanfrage.angebot-senden",
            &serde_json::json!({"location_id":location,"process_id":seller_id,"nachricht":offer}),
        )
        .await
        .unwrap_or_else(|e| panic!("send {offer_pid}: {e:?}"));
        let quotes = outbox(&seller, "QUOTES").await;
        assert_eq!(quotes[0].1["nachricht"], offer);
        if offer_pid == 15002 {
            use edi_energy::EdiEnergyMessage as _;
            let msg = edi_energy::parse(offer.as_bytes()).unwrap();
            let document = msg
                .segments()
                .iter()
                .find(|s| s.tag == "BGM")
                .unwrap()
                .component_str(1, 0)
                .unwrap();
            verify_billing_offer_decision(
                &seller,
                PARTNER_MP_ID,
                OWN_MP_ID,
                location,
                document,
                "E_0208",
                false,
            )
            .await;
        }
        let stream = mako_engine::ids::StreamId::for_process(buyer.tenant_id, &buyer_id);
        let before = buyer.store.stream_version(&stream).await.unwrap();
        for body in [offer.clone(), fresh_quotation_ref(&offer)] {
            let msg = edi_energy::parse(body.as_bytes()).unwrap();
            assert!(
                matches!(ingest(&buyer).dispatch(&msg,mako_wim::PREISANFRAGE_WORKFLOW_NAME,offer_pid,at).await.unwrap(),IngestOutcome::Dispatched{process_id,..} if process_id==buyer_id)
            );
        }
        if offer_pid == 15004 {
            verify_quoted_configuration(&buyer, &seller, &offer, at).await;
        }
        assert_eq!(
            buyer.store.stream_version(&stream).await.unwrap(),
            before + 1
        );
    }
}

async fn verify_quoted_configuration(
    buyer: &CommandsApiState,
    seller: &CommandsApiState,
    offer: &str,
    at: time::OffsetDateTime,
) {
    use mako_gpke::konfiguration_aenderung::WORKFLOW_NAME;
    let quote = edi_energy::parse(offer.as_bytes()).unwrap();
    let reference = crate::adapters::document_number(&quote).unwrap();
    let order = standalone_quotation(&profile_skeleton(17131, OWN_MP_ID, PARTNER_MP_ID))
        .replace("REF17131", reference);
    let issue = async |body: &str| {
        dispatch_command(
            buyer,
            Akteur::System,
            mako_markt::commands::GPKE_CONFIGURATION_ORDER,
            &serde_json::json!({"message":body}),
        )
        .await
    };
    let receive = async |body: &str| {
        ingest(seller)
            .dispatch(
                &edi_energy::parse(body.as_bytes()).unwrap(),
                WORKFLOW_NAME,
                17131,
                at,
            )
            .await
    };
    let aag = format!("RFF+AAG:{reference}'");
    assert!(order.contains(&aag));
    assert!(!order.contains("LOC+"));
    for wrong in [
        order.replace(&aag, "RFF+AAG:UNRELATED'"),
        order.replace(&aag, &format!("{aag}{aag}")),
        order
            .replace(&aag, "")
            .replace("UNS+", &format!("{aag}UNS+")),
        order.replace(PARTNER_MP_ID, "9907317000007"),
    ] {
        assert!(issue(&wrong).await.is_err());
        assert!(matches!(
            receive(&wrong).await,
            Ok(IngestOutcome::Skipped { .. }) | Err(_)
        ));
    }
    let DispatchOutcome::Spawned { process_id } = issue(&order).await.unwrap() else {
        panic!("an issued 17131 owns the ORDRSP")
    };
    assert!(matches!(
        receive(&order).await.unwrap(),
        IngestOutcome::Spawned { .. }
    ));
    let answer = profile_skeleton(19132, PARTNER_MP_ID, OWN_MP_ID)
        .replace("Z73+", "Z74+")
        .replace("REF19132", "DOK17131");
    let (tree, code) = match buyer.parties.ahb_rolle(OWN_MP_ID).unwrap() {
        "NB" => ("E_0526", "A07"),
        "LF" => ("E_0533", "A07"),
        _ => unreachable!(),
    };
    let answer = answer.replace("AJT+X+E_0526", &format!("AJT+{code}+{tree}"));
    let dispatch = async |body: &str| {
        ingest(buyer)
            .dispatch(
                &edi_energy::parse(body.as_bytes()).unwrap(),
                WORKFLOW_NAME,
                19132,
                at,
            )
            .await
    };
    for bad in [
        answer.replace("Z74+", "Z73+"),
        answer.replace("DOK17131", "UNKNOWN"),
        answer.replace(PARTNER_MP_ID, "9907317000007"),
    ] {
        assert!(matches!(
            dispatch(&bad).await,
            Ok(IngestOutcome::Skipped { .. }) | Err(_)
        ));
    }
    let outcome = dispatch(&answer).await;
    assert!(
        matches!(outcome,Ok(IngestOutcome::Dispatched{process_id:id,..}) if id==process_id),
        "{outcome:?}"
    );
}

#[tokio::test]
async fn commercial_refusal_matches_the_issued_request_role_and_original() {
    use mako_engine::event_store::EventStore as _;
    use mako_pruefung::codes::*;
    for (pid, role, tree) in [
        (35002, "LF", EBD_RECHNUNGSABWICKLUNG_ANFRAGE),
        (35004, "LF", EBD_KONFIGURATION_ANFRAGE_LF),
        (35004, "NB", EBD_KONFIGURATION_ANFRAGE_NB),
        (35005, "LF", EBD_TECHNIK_ANFRAGE_LF),
        (35005, "NB", EBD_TECHNIK_ANFRAGE_NB),
    ] {
        let mut buyer = state_for(&[role, "ESA"]).await;
        buyer.parties = Arc::new(
            crate::party_registry::MpIdRegistry::from_config(&[
                crate::config::PartyConfig {
                    mp_id: OWN_MP_ID.into(),
                    roles: vec![role.into()],
                    primary: true,
                    agency: None,
                    as4: None,
                },
                crate::config::PartyConfig {
                    mp_id: "9907317000007".into(),
                    roles: vec!["ESA".into()],
                    primary: false,
                    agency: None,
                    as4: None,
                },
            ])
            .unwrap(),
        );
        let dispatcher = ingest(&buyer).with_mp_id_registry(buyer.parties.clone());
        let request = commercial_request(pid, role);
        let mut parsed = edi_energy::parse(request.as_bytes()).unwrap();
        parsed.set_partner_context(edi_energy::profile::PartnerContext::from_roles(
            Some(role.into()),
            Some("MSB".into()),
        ));
        let (_, _, location) =
            crate::orchestrator::market_reference::quotation_parties_location(&parsed).unwrap();
        let DispatchOutcome::Spawned{process_id}=in_rolle(role,dispatch_command(&buyer,mako_engine::envelope::Akteur::System,"wim.preisanfrage.anfragen",&serde_json::json!({"pid":pid,"location_id":location,"empfaenger_mp_id":PARTNER_MP_ID,"nachricht":request}))).await.unwrap() else {panic!("issuing requester")};
        let stream = mako_engine::ids::StreamId::for_process(buyer.tenant_id, &process_id);
        let at = time::macros::datetime!(2026-10-05 10:00 UTC);
        let code = if pid == 35002 {
            "A07"
        } else if role == "NB" {
            "A99"
        } else {
            "A01"
        };
        let mut wire = standalone_quotation(&profile_skeleton(21033, PARTNER_MP_ID, OWN_MP_ID))
            .replace("X:E_0207", &format!("{code}:{tree}"))
            .replace("REF21033", &format!("DOK{pid}"));
        let start = wire.find("LOC+172+").unwrap();
        let end = start + wire[start..].find("'").unwrap() + 1;
        if pid == 35005 {
            wire.replace_range(start..end, "");
            wire = wire.replace("UNT+11+", "UNT+10+");
        } else {
            wire.replace_range(start..end, &format!("LOC+172+{location}'"));
        }
        if pid == 35002 {
            wire = wire.replace("UNT+11+", "DTM+469:202610052200?+00:303'UNT+12+");
        }
        let mut seller = state_for(&["MSB", "AMSB"]).await;
        seller.parties = Arc::new(
            crate::party_registry::MpIdRegistry::from_config(&[
                crate::config::PartyConfig {
                    mp_id: PARTNER_MP_ID.into(),
                    roles: vec!["MSB".into()],
                    primary: true,
                    agency: None,
                    as4: None,
                },
                crate::config::PartyConfig {
                    mp_id: "4012345000023".into(),
                    roles: vec!["AMSB".into()],
                    primary: false,
                    agency: None,
                    as4: None,
                },
            ])
            .unwrap(),
        );
        let seller_in = ingest(&seller).with_mp_id_registry(seller.parties.clone());
        if pid == 35005 {
            let mut ineligible = edi_energy::parse(request.as_bytes()).unwrap();
            ineligible.set_partner_context(edi_energy::profile::PartnerContext::from_roles(
                Some("ESA".into()),
                Some("MSB".into()),
            ));
            assert!(
                seller_in
                    .dispatch(&ineligible, mako_wim::PREISANFRAGE_WORKFLOW_NAME, pid, at)
                    .await
                    .is_err()
            );
        }
        let IngestOutcome::Spawned {
            process_id: seller_id,
            ..
        } = seller_in
            .dispatch(&parsed, mako_wim::PREISANFRAGE_WORKFLOW_NAME, pid, at)
            .await
            .unwrap()
        else {
            panic!("received request")
        };
        let issue = async |role_on_envelope: &str, wire: &str, role_for_request: Option<&str>| {
            let mut input =
                serde_json::json!({"process_id":seller_id,"location_id":location,"nachricht":wire});
            if let Some(role) = role_for_request {
                input["requester_role"] = role.into();
            }
            in_rolle(
                role_on_envelope,
                dispatch_command(
                    &seller,
                    Akteur::System,
                    mako_markt::commands::WIM_PREISANFRAGE_ANFRAGE_ABLEHNEN,
                    &input,
                ),
            )
            .await
        };
        let wrong_role = if role == "LF" {
            EBD_KONFIGURATION_ANFRAGE_NB
        } else {
            EBD_KONFIGURATION_ANFRAGE_LF
        };
        let mut invalid = Vec::new();
        if code == "A99" {
            invalid.push(wire.clone());
            wire = wire
                .replace("UNT+11+", "GID+1'FTX+ACB+++Grund'UNT+13+")
                .replace("UNT+10+", "GID+1'FTX+ACB+++Grund'UNT+12+")
                .replace("202609302200", "202703312159");
            invalid.push(wire.replace("202703312159", "202703312200"));
        }
        if pid == 35002 {
            invalid.push(wire.replace("DTM+469:202610052200?+00:303'UNT+12+", "UNT+11+"));
        }
        invalid.extend([
            wire.replace(&format!("DOK{pid}"), "DIFFERENT"),
            wire.replace(PARTNER_MP_ID, "4012345000023"),
            wire.replace(OWN_MP_ID, "9907317000007"),
            wire.replace(tree, wrong_role),
            wire.replace(&format!("{code}:{tree}"), &format!("XX:{tree}")),
        ]);
        if pid == 35005 {
            let no_role_request = request.replace("DOK35005", "UNKNOWN-ROLE");
            let msg = edi_energy::parse(no_role_request.as_bytes()).unwrap();
            let IngestOutcome::Spawned {
                process_id: unknown,
                ..
            } = seller_in
                .dispatch(&msg, mako_wim::PREISANFRAGE_WORKFLOW_NAME, pid, at)
                .await
                .unwrap()
            else {
                panic!("received unqualified request")
            };
            let mut input = serde_json::json!({"process_id":unknown,"location_id":location,"nachricht":wire.replace("DOK35005","UNKNOWN-ROLE")});
            for claimed in [None, Some(role)] {
                if let Some(role) = claimed {
                    input["requester_role"] = role.into();
                }
                assert!(
                    in_rolle(
                        "MSB",
                        dispatch_command(
                            &seller,
                            Akteur::System,
                            mako_markt::commands::WIM_PREISANFRAGE_ANFRAGE_ABLEHNEN,
                            &input
                        )
                    )
                    .await
                    .is_err()
                );
            }
        }
        assert!(issue("AMSB", &wire, None).await.is_err());
        assert!(issue("MSB", &wire, Some(role)).await.is_err());
        for bad in invalid {
            assert!(
                issue("MSB", &bad, None).await.is_err(),
                "issued invalid: {bad}"
            );
            let msg = edi_energy::parse(bad.as_bytes()).unwrap();
            let result = dispatcher
                .dispatch(
                    &msg,
                    mako_wim::esa_wertebestellung::WORKFLOW_NAME,
                    21033,
                    at,
                )
                .await;
            assert!(
                !matches!(result, Ok(IngestOutcome::Dispatched { .. })),
                "{result:?}"
            );
        }
        assert!(outbox(&seller, "IFTSTA").await.is_empty());
        let issue_wire = if code == "A99" {
            wire.replace("A99:", "A01:")
                .replace("GID+1'FTX+ACB+++Grund'", "")
                .replace("UNT+13+", "UNT+11+")
                .replace("UNT+12+", "UNT+10+")
        } else {
            wire.clone()
        };
        rehearse_price_answer(
            &seller,
            mako_markt::commands::WIM_PREISANFRAGE_ANFRAGE_ABLEHNEN,
            seller_id,
            location,
            &issue_wire,
            21033,
        )
        .await;
        issue("MSB", &issue_wire, None)
            .await
            .unwrap_or_else(|e| panic!("issue {code}:{tree}: {e:?}"));
        let sent = seller
            .store
            .pending_now(100)
            .await
            .unwrap()
            .into_iter()
            .find(|m| m.message_type.as_ref() == "IFTSTA")
            .unwrap();
        assert_eq!(sent.payload["nachricht"], issue_wire);
        let interchange =
            crate::edifact_renderer::render_to_wire_bytes(&sent, &seller.parties).unwrap();
        let issued = String::from_utf8(interchange.bytes).unwrap();
        assert_eq!(standalone_quotation(&issued), issue_wire);
        assert!(issue("MSB", &wire, None).await.is_err());
        let before = buyer.store.stream_version(&stream).await.unwrap();
        for message in [wire.clone(), fresh_quotation_ref(&wire)] {
            let msg = edi_energy::parse(message.as_bytes()).unwrap();
            let result = dispatcher
                .dispatch(
                    &msg,
                    mako_wim::esa_wertebestellung::WORKFLOW_NAME,
                    21033,
                    at,
                )
                .await;
            assert!(
                matches!(result,Ok(IngestOutcome::Dispatched{process_id:id,..}) if id==process_id),
                "{result:?}, {message}"
            );
        }
        let events = buyer.store.load(&stream).await.unwrap();
        assert_eq!(events.len() as u64, before + 1);
        let last = events.last().unwrap();
        assert_eq!(
            last.antwort,
            Some(mako_engine::envelope::Antwortcode::new(code, Some(tree)))
        );
        assert_eq!(last.payload["type"], "RequestRefused");
        assert_eq!(last.payload["data"]["tree"], tree);
        assert_eq!(last.payload["data"]["code"], code);
        assert_eq!(
            last.payload["data"]["text"].as_str(),
            (code == "A99").then_some("Grund")
        );
        assert_eq!(last.payload["data"]["earliest"].is_null(), pid != 35002);
    }
}

fn commercial_request(pid: u32, role: &str) -> String {
    let wire = standalone_quotation(&profile_skeleton(pid, OWN_MP_ID, PARTNER_MP_ID));
    match (pid, role) {
        (35004, "LF") => wire.replace("BGM+Z74", "BGM+Z82"),
        // REQOTE AHB 1.2 ch. 4.5, p. 26: the LF supplies its customer's contact.
        (35005, "LF") => wire
            .replace(
                "LIN+1+",
                "NAD+Z09'CTA+IC+:Service'COM+service@example.org:EM'LIN+1+",
            )
            .replace("UNT+14+", "UNT+17+"),
        _ => wire,
    }
}

fn fresh_quotation_ref(wire: &str) -> String {
    let message = wire.replacen("UNH+1+", "UNH+2+", 1);
    format!("{}+2'", message.strip_suffix("+1'").unwrap())
}

fn standalone_quotation(wire: &str) -> String {
    format!(
        "UNH+{}",
        wire.split_once("UNH+")
            .unwrap()
            .1
            .split("UNZ+")
            .next()
            .unwrap()
    )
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

/// A QUOTES may answer only the selected original, even at a shared MeLo.
#[tokio::test]
async fn price_replies_require_one_addressed_open_request() {
    let state = state_for(&["MSB"]).await;
    let open = |document: &'static str, pid| {
        seed::<WimPreisanfrageWorkflow>(
            &state,
            mako_wim::PREISANFRAGE_WORKFLOW_NAME,
            PreisanfrageCommand::ReceiveReqote {
                requester_role: None,
                received_at: time::OffsetDateTime::UNIX_EPOCH,
                original: mako_wim::preisanfrage::PriceRequestReference {
                    document: MessageRef::new(document),
                    location: MELO_ID.into(),
                },
                digest: "request-content".into(),
                pid: Pruefidentifikator::const_new(pid),
                sender: MarktpartnerCode::new(PARTNER_MP_ID),
                receiver: MarktpartnerCode::new(OWN_MP_ID),
                message_ref: MessageRef::new(document),
                validation_passed: true,
                validation_errors: vec![],
            },
            MELO_ID,
        )
    };
    open("REQUEST", 35001).await;
    open("SECOND", 35001).await;
    let wire = standalone_quotation(&profile_skeleton(15001, OWN_MP_ID, PARTNER_MP_ID))
        .replace("REF15001", "REQUEST")
        .replace("DE00056266802AO6G56M11SN51G21M24S", MELO_ID);
    let send = |payload: serde_json::Value| {
        let state = &state;
        async move {
            dispatch_command(
                state,
                mako_engine::envelope::Akteur::System,
                "wim.preisanfrage.angebot-senden",
                &payload,
            )
            .await
        }
    };
    let mut body = serde_json::json!({"melo_id": MELO_ID, "nachricht": wire});
    let Err(DispatchError::MarketReferenceMismatch {
        ambiguous: true,
        candidates,
    }) = send(body.clone()).await
    else {
        panic!("both requests need a choice");
    };
    assert_eq!(candidates.len(), 2);
    assert!(
        candidates
            .iter()
            .all(|r| r.is_valid() && r.sender.id == PARTNER_MP_ID && r.receiver.id == OWN_MP_ID)
    );
    open("UNQUALIFIED", 35005).await;
    assert!(matches!(
        send(body.clone()).await,
        Err(DispatchError::InvalidPayload(_))
    ));
    let selected = candidates.iter().find(|r| r.document == "REQUEST").unwrap();
    body["market_reference"] = serde_json::json!(selected);
    body["market_reference"]["sender"]["role"] = serde_json::json!("LF");
    assert!(matches!(
        send(body.clone()).await,
        Err(DispatchError::MarketReferenceMismatch {
            ambiguous: false,
            ..
        })
    ));
    assert!(outbox(&state, "QUOTES").await.is_empty());
    body["market_reference"] = serde_json::json!(selected);
    send(body.clone()).await.expect("answer the chosen request");
    assert!(
        matches!(send(body).await, Err(DispatchError::MarketReferenceMismatch { ambiguous:false, candidates }) if candidates.len() == 1 && candidates[0].document == "SECOND")
    );
    assert_eq!(outbox(&state, "QUOTES").await.len(), 1);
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
            requester_role: None,
            received_at: time::OffsetDateTime::UNIX_EPOCH,
            original: mako_wim::preisanfrage::PriceRequestReference {
                document: MessageRef::new("REQUEST"),
                location: MELO_ID.into(),
            },
            digest: "request-content".into(),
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
    let refusal = standalone_quotation(&profile_skeleton(21033, OWN_MP_ID, PARTNER_MP_ID))
        .replace("X:E_0207", "A01:E_0207")
        .replace("REF21033", "REQUEST");
    assert!(
        dispatch_command(
            &state,
            Akteur::System,
            mako_markt::commands::WIM_PREISANFRAGE_ANFRAGE_ABLEHNEN,
            &serde_json::json!({"melo_id":MELO_ID,"nachricht":refusal})
        )
        .await
        .is_err()
    );
    assert!(outbox(&state, "IFTSTA").await.is_empty());
    let doc = profile_skeleton(15001, OWN_MP_ID, PARTNER_MP_ID)
        .replace("REF15001", "REQUEST")
        .replace("DE00056266802AO6G56M11SN51G21M24S", MELO_ID);
    let wire = format!(
        "UNH+{}",
        doc.split_once("UNH+")
            .unwrap()
            .1
            .split("UNZ+")
            .next()
            .unwrap()
    );
    for invalid in [
        wire.replace("REQUEST", "OTHER"),
        wire.replace("NAD+MS+", "NAD+MR+"),
        wire.replace("PRI+CAL", "FTX+CAL"),
    ] {
        assert!(
            dispatch_command(
                &state,
                mako_engine::envelope::Akteur::System,
                "wim.preisanfrage.angebot-senden",
                &serde_json::json!({"melo_id":MELO_ID,"nachricht":invalid})
            )
            .await
            .is_err()
        );
    }
    dispatch_command(
        &state,
        mako_engine::envelope::Akteur::System,
        "wim.preisanfrage.angebot-senden",
        &serde_json::json!({ "melo_id": MELO_ID,"nachricht":wire }),
    )
    .await
    .expect("the MSB answers the REQOTE");
    let quotes = outbox(&state, "QUOTES").await;
    assert_eq!(quotes.len(), 1, "the Angebot is a QUOTES on the wire");
    assert_eq!(quotes[0].0, PARTNER_MP_ID);
    assert_eq!(quotes[0].1["nachricht"], wire);
    assert_eq!(quotes[0].1["sender"], OWN_MP_ID);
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

/// The response is recorded after the command commits, so a crash in between
/// leaves a retry with no record. It must meet the first attempt's process: a
/// second one would send the market message twice.
#[tokio::test]
async fn a_retry_whose_record_was_lost_meets_its_own_process() {
    let state = state_for(&["NB"]).await;
    let payload = serde_json::json!({"malo_id":"51238696012","empfaenger_mp_id":PARTNER_MP_ID,
        "transaktionsgrund":"ZD9","process_date":"20261201"});
    let run = |key: &'static str| {
        super::idempotency::in_request(
            "tenant",
            key,
            "fingerprint",
            dispatch_command(
                &state,
                mako_engine::envelope::Akteur::System,
                "gpke.zuordnung.beenden",
                &payload,
            ),
        )
    };
    run("k1").await.unwrap();
    run("k1").await.unwrap();
    assert_eq!(outbox(&state, "UTILMD").await.len(), 1);
    run("k2").await.unwrap();
    assert_eq!(outbox(&state, "UTILMD").await.len(), 2, "another request");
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
    crate::orchestrator::edifact_renderer::assert_sendable(&wire);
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
                received_order_digest: None,
            },
            message_ref: MessageRef::new("UNH17132"),
            validation_passed: true,
            validation_errors: vec![],
        },
        &netzbetreiber_key(PARTNER_MP_ID, OWN_MP_ID, GDA_NUMMER),
    )
    .await;
}

fn gda_requester(role: &str) -> Arc<crate::party_registry::MpIdRegistry> {
    Arc::new(
        crate::party_registry::MpIdRegistry::from_config(&[crate::config::PartyConfig {
            mp_id: OWN_MP_ID.into(),
            roles: vec![role.into()],
            primary: true,
            agency: None,
            as4: None,
        }])
        .unwrap(),
    )
}

/// The LF's Anfrage leaves an AHB-valid ORDERS 17132 carrying its
/// Anfrage-Nummer in `BGM` DE 1004, and the NB's UTILMD 55035 that echoes the
/// number in `SG6 RFF+AAV` resumes that very process.
#[tokio::test]
async fn the_anfrage_sends_17132_and_the_inbound_55035_resumes_it() {
    let mut state = state_for(&["LF"]).await;
    state.parties = gda_requester("LF");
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
    use mako_engine::event_store::EventStore as _;
    let stream = mako_engine::ids::StreamId::for_process(state.tenant_id, &process_id);
    let history = state.store.load(&stream).await.unwrap();
    let reference = crate::orchestrator::market_reference::received_order_event(&history[0])
        .expect("ORDERS tuple");
    assert_eq!(reference.document, GDA_NUMMER);
    assert_eq!(reference.sender.id, OWN_MP_ID);
    assert_eq!(reference.sender.role, "LF");
    assert_eq!(reference.receiver.id, PARTNER_MP_ID);
    assert_eq!(reference.receiver.role, "NB");
    assert_eq!(reference.pruefidentifikator.as_deref(), Some("17132"));
    assert!(reference.transaction.is_none());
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
    let again = dispatch_command(
        &state,
        mako_engine::envelope::Akteur::System,
        "gpke.geschaeftsdatenanfrage.anfragen",
        &body,
    )
    .await;
    assert!(
        matches!(again, Err(DispatchError::DuplicateProcess {process_id: id, ..}) if id == process_id)
    );
}

/// Without a number the command issues one that fits `BGM` DE 1004.
#[tokio::test]
async fn the_anfrage_issues_its_own_number() {
    let mut state = state_for(&["MSB"]).await;
    state.parties = gda_requester("MSB");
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
            &mako_gpke::geschaeftsdatenanfrage::netzbetreiber_key(
                PARTNER_MP_ID,
                OWN_MP_ID,
                GDA_NUMMER,
            ),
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

async fn assert_modell_2_redelivery(
    state: &CommandsApiState,
    original: &[u8],
    pid: u32,
    process: ProcessId,
    at: time::OffsetDateTime,
) {
    use crate::ingest_dispatcher::IngestReceipt;
    use edi_energy::EdiEnergyMessage as _;
    use mako_engine::event_store::EventStore as _;
    let original = std::str::from_utf8(original).unwrap();
    let reference = format!("R{}", &process.to_string()[..10]);
    let message: String = original
        .split_inclusive('\'')
        .map(|segment| {
            if let Some(unh) = segment.strip_prefix("UNH+") {
                format!("UNH+{reference}+{}", unh.split_once('+').unwrap().1)
            } else if let Some(unt) = segment.strip_prefix("UNT+") {
                format!("UNT+{}+{reference}'", unt.split_once('+').unwrap().0)
            } else {
                segment.to_owned()
            }
        })
        .collect();
    let msg = edi_energy::parse(message.as_bytes()).unwrap();
    assert_eq!(msg.message_ref(), reference);
    let key = format!("as4:{process}:{pid}:second-delivery");
    let deliver = ingest(state);
    for retry in [false, true] {
        let outcome = deliver
            .dispatch_with_receipt(
                &msg,
                mako_emob::EmobAnmeldungWorkflow::WORKFLOW_NAME,
                pid,
                at,
                Some(IngestReceipt::As4(&key)),
            )
            .await
            .unwrap();
        if retry {
            assert!(matches!(
                outcome,
                IngestOutcome::Skipped {
                    reason: "receipt_already_dispatched",
                    ..
                }
            ));
        } else {
            assert!(
                matches!(outcome, IngestOutcome::Dispatched {process_id, ..} if process_id == process)
            );
        }
    }
    let history = state
        .store
        .load(&mako_engine::ids::StreamId::for_process(
            state.tenant_id,
            &process,
        ))
        .await
        .unwrap();
    let evidence: Vec<_> = history
        .iter()
        .filter(|event| event.event_type.as_ref() == "EmobRedelivered")
        .collect();
    assert_eq!(evidence.len(), 1);
    assert_eq!(
        evidence[0].verlauf.as_ref().unwrap().message_ref.as_deref(),
        Some(reference.as_str())
    );
    assert_eq!(evidence[0].verlauf.as_ref().unwrap().pid, Some(pid));
    let acknowledgments = outbox_messages(state, "APERAK").await;
    assert_eq!(
        acknowledgments
            .iter()
            .filter(|ack| ack.process_id == process
                && ack.payload.get("error_code").is_none()
                && ack.payload["orig_message_ref"] == reference)
            .count(),
        1
    );
}

/// Both operator endpoints and both ingest endpoints use the addressed original on the wire.
#[tokio::test]
async fn modell_2_commands_exchange_independent_transactions_and_keep_the_first_deadline() {
    use mako_emob::EmobAnmeldungWorkflow;
    use mako_engine::deadline::DeadlineStore as _;
    const WORKFLOW: &str = EmobAnmeldungWorkflow::WORKFLOW_NAME;
    const MALO: &str = "51238696012";
    let lpb = state_for(&["NB"]).await;
    let mut vnb = state_for(&["NB"]).await;
    vnb.parties = crate::party_registry::MpIdRegistry::single(PARTNER_MP_ID);
    let date = mako_emob::fristen::fruehester_modellwechsel(mako_fristen::heute());
    let request = serde_json::json!({"malo_id":MALO, "effective_date":date.to_string(),
        "balancing_area":"11YAPG4CTRDNZ--P", "recipient_mp_id":PARTNER_MP_ID});
    let received_at = time::macros::datetime!(2026-10-02 09:00 UTC);
    let mut originals = Vec::new();
    for _ in 0..2 {
        let DispatchOutcome::Spawned { process_id } =
            dispatch_command(&lpb, Akteur::System, "emob.registration.request", &request)
                .await
                .unwrap()
        else {
            panic!("sender must open a leg")
        };
        originals.push(process_id);
    }
    let entries = outbox_messages(&lpb, "UTILMD").await;
    assert_eq!(entries.len(), 2);
    let mut refs = vec![];
    for entry in &entries {
        let rendered = crate::edifact_renderer::render_to_wire_bytes(entry, &lpb.parties).unwrap();
        crate::orchestrator::edifact_renderer::assert_sendable(&String::from_utf8_lossy(
            &rendered.bytes,
        ));
        let edi = edi_energy::parse(&rendered.bytes).unwrap();
        let IngestOutcome::Spawned { process_id, .. } = ingest(&vnb)
            .dispatch(&edi, WORKFLOW, 55238, received_at)
            .await
            .unwrap()
        else {
            panic!("independent originals must open independent legs")
        };
        assert_modell_2_redelivery(
            &vnb,
            &rendered.bytes,
            55238,
            process_id,
            received_at + time::Duration::days(1),
        )
        .await;
        let edi_energy::AnyMessage::Utilmd(msg) = edi else {
            unreachable!()
        };
        refs.push(serde_json::json!({
            "document":msg.bgm().unwrap().document_id,"transaction":msg.transactions()[0].vorgangsnummer(),
            "sender":{"id":OWN_MP_ID,"role":"NB"},"receiver":{"id":PARTNER_MP_ID,"role":"NB"},
            "direction":"inbound","pruefidentifikator":"55238"
        }));
    }
    let deadlines = vnb.store.as_deadline_store().due_now(100).await.unwrap();
    let expected = mako_fristen::antwort::antwort_deadline(55238, received_at).unwrap();
    let deadlines: Vec<_> = deadlines
        .deadlines
        .iter()
        .filter(|d| d.label() == mako_emob::modellwechsel::ANMELDUNG_WINDOW_LABEL)
        .map(mako_engine::deadline::Deadline::due_at)
        .collect();
    assert_eq!(deadlines, [expected, expected]);
    let mut answer = serde_json::json!({"malo_id":MALO,"code":"A99","codelist":"E_0513","explanation":"Invalid registration"});
    assert!(matches!(
        dispatch_command(&vnb, Akteur::System, "emob.registration.answer", &answer).await,
        Err(DispatchError::MarketReferenceMismatch {
            ambiguous: true,
            ..
        })
    ));
    answer["market_reference"] = refs[0].clone();
    let decide = |day| {
        als(
            Akteur::System,
            super::emob::answer::<EmobAnmeldungWorkflow>(
                &vnb,
                &answer,
                mako_emob::modellwechsel::ANMELDUNG,
                WORKFLOW,
                day,
            ),
        )
    };
    let cutoff = mako_pruefung::emob::codes::A99_NUTZUNGSMOEGLICHKEIT_ENDE;
    assert!(matches!(
        decide(cutoff).await,
        Err(DispatchError::InvalidPayload(_))
    ));
    decide(cutoff.previous_day().unwrap()).await.unwrap();
    let replies = outbox_messages(&vnb, "UTILMD").await;
    assert_eq!(replies.len(), 1);
    let rendered =
        crate::edifact_renderer::render_to_wire_bytes(&replies[0], &vnb.parties).unwrap();
    let wire = String::from_utf8(rendered.bytes.to_vec()).unwrap();
    crate::orchestrator::edifact_renderer::assert_sendable(&wire);
    assert!(
        !wire.contains("LOC+Z16"),
        "a refusal matches on the original IDE even without a location: {wire}"
    );
    let tn = refs[0]["transaction"].as_str().unwrap();
    assert!(
        wire.contains(&format!("RFF+TN:{tn}'")) && wire.contains("A99:E_0513"),
        "{wire}"
    );
    for wrong in [
        wire.replace(tn, "UNKNOWN"),
        wire.replace(PARTNER_MP_ID, "4012345000023"),
    ] {
        let msg = edi_energy::parse(wrong.as_bytes()).unwrap();
        assert!(matches!(
            ingest(&lpb)
                .dispatch(&msg, WORKFLOW, 55239, received_at)
                .await
                .unwrap(),
            IngestOutcome::Skipped { .. }
        ));
    }
    let msg = edi_energy::parse(wire.as_bytes()).unwrap();
    let result = ingest(&lpb)
        .dispatch(&msg, WORKFLOW, 55239, received_at)
        .await
        .unwrap();
    let IngestOutcome::Dispatched { process_id, .. } = result else {
        panic!("reply must match its original: {result:?}")
    };
    assert!(originals.contains(&process_id));
    assert_modell_2_redelivery(
        &lpb,
        wire.as_bytes(),
        55239,
        process_id,
        received_at + time::Duration::days(2),
    )
    .await;
    let changed = wire.replace("Invalid registration", "A different explanation");
    assert_ne!(changed, wire);
    assert!(
        ingest(&lpb)
            .dispatch(
                &edi_energy::parse(changed.as_bytes()).unwrap(),
                WORKFLOW,
                55239,
                received_at + time::Duration::days(2)
            )
            .await
            .is_err()
    );
    let completions = outbox_messages(&lpb, "ProcessCompleted").await;
    assert_eq!(completions.len(), 1);
    let notice = crate::erp_adapter::erp_event(&completions[0])
        .unwrap()
        .unwrap();
    assert_eq!(
        notice.occurred_at, received_at,
        "the first answer settles the case"
    );
    assert_eq!(notice.payload["outcome"], "rejected");
    assert_eq!(notice.payload["answer_context"], "expected");
    let mut outbound = refs[0].clone();
    outbound["direction"] = "outbound".into();
    assert_eq!(notice.payload["market_reference"], outbound);
    let opened = outbox_messages(&vnb, "ProcessInitiated").await;
    assert_eq!(opened.len(), 2);
    for entry in opened {
        let erp = crate::erp_adapter::erp_event(&entry).unwrap().unwrap();
        assert_eq!(erp.occurred_at, received_at);
        let wire = crate::erp_adapter::cloud_event_json(erp).unwrap();
        let event = marktd::events::forward(serde_json::from_value(wire).unwrap(), &vnb.tenant);
        assert!(refs.contains(&event.data["market_reference"]));
        assert_eq!(event.data["answer_context"], "owed");
        assert_eq!(event.extensions.marktrole.as_deref(), Some("NB"));
    }
    let supplied = serde_json::json!({"malo_id":MALO,"nb_mp_id":PARTNER_MP_ID,"lieferstatus":"Beliefert","updated_at":"2026-10-01T00:00:00Z","version":1,"zuordnungen":[{"lf_mp_id":OWN_MP_ID,"status":"Aktiv","prozent":"100","zuordnungsbeginn":"2025-01-01"}]});
    let router = axum::Router::new()
        .route("/api/v1/versorgung/{malo_id}", axum::routing::get(move || async { axum::Json(supplied) }))
        .route("/api/v1/nb-contracts/by-malo/{id}", axum::routing::get(|| async { axum::Json(serde_json::json!({
            "malo_id":MALO,"nb_mp_id":PARTNER_MP_ID,"netznutzer_mp_id":"9900000000002","contract_id":"network-contract","netznutzer_typ":"LETZTVERBRAUCHER","netzebene":"NS","bilanzierungsmethode":"RLM"
        })) }));
    let listen = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listen.local_addr().unwrap();
    let task = tokio::spawn(async move { axum::serve(listen, router).await.unwrap() });
    vnb.marktd_client = Some(Arc::new(mako_markt::marktd_client::MarktdClient::new(
        format!("http://{addr}"),
        secrecy::SecretString::from("test"),
        reqwest::Client::new(),
    )));
    let registration = &refs[1];
    let request = serde_json::json!({"malo_id":MALO,"effective_date":date.to_string(),"recipient_mp_id":OWN_MP_ID,"registration":registration});
    dispatch_command(
        &vnb,
        Akteur::System,
        "emob.assignment-end.request",
        &request,
    )
    .await
    .unwrap();
    assert!(matches!(
        dispatch_command(
            &vnb,
            Akteur::System,
            "emob.assignment-end.request",
            &request
        )
        .await,
        Err(DispatchError::DuplicateProcess { .. })
    ));
    let request = serde_json::json!({"malo_id":MALO,"effective_date":date.to_string(),"recipient_mp_id":PARTNER_MP_ID,"ngz":MELO_ID});
    dispatch_command(
        &lpb,
        Akteur::System,
        "emob.deregistration.request",
        &request,
    )
    .await
    .unwrap();
    let mut lf = state_for(&["LF"]).await;
    lf.parties = Arc::new(
        crate::party_registry::MpIdRegistry::from_config(&[crate::config::PartyConfig {
            roles: vec!["LF".into()],
            mp_id: OWN_MP_ID.into(),
            primary: true,
            agency: None,
            as4: None,
        }])
        .unwrap(),
    );
    async fn relay(
        sender: &CommandsApiState,
        receiver: &CommandsApiState,
        pid: u32,
        workflow: &str,
    ) -> IngestOutcome {
        let messages = outbox_messages(sender, "UTILMD").await;
        let entry = messages.iter().find(|e| e.payload["pid"] == pid).unwrap();
        let wire = crate::edifact_renderer::render_to_wire_bytes(entry, &sender.parties).unwrap();
        crate::orchestrator::edifact_renderer::assert_sendable(&String::from_utf8_lossy(
            &wire.bytes,
        ));
        let msg = edi_energy::parse(&wire.bytes).unwrap();
        ingest(receiver)
            .dispatch(&msg, workflow, pid, time::OffsetDateTime::now_utc())
            .await
            .unwrap()
    }
    const END: &str = mako_emob::EmobZuordnungsendeWorkflow::WORKFLOW_NAME;
    const DEREG: &str = mako_emob::EmobAbmeldungWorkflow::WORKFLOW_NAME;
    assert!(matches!(
        relay(&vnb, &lf, 55240, END).await,
        IngestOutcome::Spawned { .. }
    ));
    let confirmation = serde_json::json!({"malo_id":MALO,"code":"A01","codelist":"E_0511"});
    dispatch_command(
        &lf,
        Akteur::System,
        "emob.assignment-end.answer",
        &confirmation,
    )
    .await
    .unwrap();
    let mut decision = serde_json::json!({"malo_id":MALO,"market_reference":refs[1],"codelist":"E_0510","code":"A02","ngz":MELO_ID,
        "metering":{"msb_mp_id":"9900000000002","msb_role":"Z39","obis":"1-0:1.9.0","nb_purpose":"V01","lf_purpose":"V02","tso_purpose":"V11"}});
    assert!(
        dispatch_command(&vnb, Akteur::System, "emob.registration.answer", &decision)
            .await
            .is_err()
    );
    assert!(matches!(
        relay(&lf, &vnb, 55241, END).await,
        IngestOutcome::Dispatched { .. }
    ));
    decision["code"] = "A01".into();
    assert!(
        dispatch_command(&vnb, Akteur::System, "emob.registration.answer", &decision)
            .await
            .is_err()
    );
    decision["code"] = "A02".into();
    dispatch_command(&vnb, Akteur::System, "emob.registration.answer", &decision)
        .await
        .unwrap();
    // Both 55239 the VNB queued — the Ablehnung and this Bestätigung.
    let answers = outbox_messages(&vnb, "UTILMD").await;
    let answers: Vec<_> = answers
        .iter()
        .filter(|e| e.payload["pid"] == 55239)
        .collect();
    assert_eq!(answers.len(), 2);
    for entry in answers {
        let wire = crate::edifact_renderer::render_to_wire_bytes(entry, &vnb.parties).unwrap();
        crate::orchestrator::edifact_renderer::assert_sendable(&String::from_utf8_lossy(
            &wire.bytes,
        ));
    }
    assert!(matches!(
        relay(&lpb, &vnb, 55242, DEREG).await,
        IngestOutcome::Spawned { .. }
    ));
    dispatch_command(
        &vnb,
        Akteur::System,
        "emob.deregistration.answer",
        &serde_json::json!({"malo_id":MALO,"code":"A01","codelist":"E_0512"}),
    )
    .await
    .unwrap();
    assert!(matches!(
        relay(&vnb, &lpb, 55243, DEREG).await,
        IngestOutcome::Dispatched { .. }
    ));
    task.abort();
}

#[tokio::test]
async fn each_meter_operator_answer_matches_its_issued_order() {
    use crate::ingest_dispatcher::IngestOutcome;
    use edi_energy::EdiEnergyMessage as _;
    macro_rules! fixture {
        ($name:literal) => {
            include_str!(concat!(
                "../../../../../crates/edi-energy/tests/fixtures/utilmd/valid/",
                $name
            ))
        };
    }
    for wire in [
        fixture!("beispiel_44040_bestaetigung_kuendigung_msb_gas.edi"),
        fixture!("beispiel_44041_ablehnung_kuendigung_msb_gas.edi"),
        fixture!("beispiel_44043_bestaetigung_anmeldung_msb_gas.edi"),
        fixture!("beispiel_44044_ablehnung_anmeldung_msb_gas.edi"),
        fixture!("beispiel_44052_bestaetigung_ende_msb_gas.edi"),
        fixture!("beispiel_44053_ablehnung_ende_msb_gas.edi"),
        fixture!("beispiel_44169_bestaetigung_verpflichtungsanfrage.edi"),
        fixture!("beispiel_44170_ablehnung_verpflichtungsanfrage.edi"),
        fixture!("beispiel_55040_bestaetigung_kuendigung_msb.edi"),
        fixture!("beispiel_55041_ablehnung_kuendigung_msb.edi"),
        fixture!("beispiel_55043_bestaetigung_anmeldung_msb.edi"),
        fixture!("beispiel_55044_ablehnung_anmeldung_msb.edi"),
        fixture!("beispiel_55052_bestaetigung_abmeldung_msb.edi"),
        fixture!("beispiel_55053_ablehnung_abmeldung_msb.edi"),
        fixture!("beispiel_55169_bestaetigung_verpflichtungsanfrage.edi"),
        fixture!("beispiel_55170_ablehnung_verpflichtungsanfrage.edi"),
    ] {
        let msg = edi_energy::parse(wire.as_bytes()).unwrap();
        let reply = msg.detect_pruefidentifikator().unwrap().as_u32();
        let (request, _) = mako_wim::antwort_pid_meaning(reply).unwrap();
        let (peer, issuer) = crate::adapters::message_parties(&msg).unwrap();
        let edi_energy::AnyMessage::Utilmd(utilmd) = &msg else {
            panic!("expected UTILMD")
        };
        let tx = &utilmd.transactions()[0];
        let point = tx
            .locations
            .iter()
            .find(|l| matches!(l.qualifier.as_str(), "Z17" | "172"))
            .unwrap()
            .location_id
            .as_deref()
            .unwrap();
        let role = match (request / 1000, request % 1000) {
            (55, 168) => "NB",
            (44, 168) => "GNB",
            (55, _) => "MSB",
            _ => "GMSB",
        };
        let state = ersteinbau_party(issuer, role).await;
        let command = msb_auftrag(request, point, peer);
        let DispatchOutcome::Spawned { process_id } = dispatch_command(
            &state,
            Akteur::System,
            "wim.geraetewechsel.beauftragen",
            &command,
        )
        .await
        .unwrap() else {
            panic!("issued order")
        };
        let [order] = outbox_messages(&state, "UTILMD")
            .await
            .try_into()
            .expect("one issued order");
        let transaction = order.payload["vorgangsnummer"].as_str().unwrap();
        let rendered =
            crate::orchestrator::edifact_renderer::render_to_wire_bytes(&order, &state.parties)
                .unwrap();
        assert!(
            String::from_utf8_lossy(&rendered.bytes).contains(&format!("IDE+24+{transaction}'"))
        );
        let correct = wire.replace(
            &format!("RFF+TN:REF{reply}'"),
            &format!("RFF+TN:{transaction}'"),
        );
        assert_ne!(correct, wire);
        let dispatcher = ingest(&state).with_mp_id_registry(state.parties.clone());
        let receive = async |wire: &str| {
            let msg = edi_energy::parse(wire.as_bytes()).unwrap();
            dispatcher
                .dispatch(
                    &msg,
                    mako_wim::WORKFLOW_NAME,
                    reply,
                    time::macros::datetime!(2026-10-01 12:00 UTC),
                )
                .await
        };
        for wrong in [
            wire.to_owned(),
            correct.replace(peer, "9908888000001"),
            correct.replace(issuer, "9908888000001"),
            correct.replace(point, "DE0000000000000000000000000000000"),
            correct.replace("STS+E01++", "STS+E01++INVALID"),
        ] {
            assert_ne!(wrong, correct);
            assert!(
                matches!(
                    receive(&wrong).await,
                    Err(_) | Ok(IngestOutcome::Skipped { .. })
                ),
                "crossed {reply}"
            );
        }
        let result = receive(&correct).await;
        assert!(
            matches!(result, Ok(IngestOutcome::Dispatched {process_id:id,..}) if id==process_id),
            "{request} -> {reply}: {result:?}"
        );
    }
}

#[tokio::test]
async fn assignment_confirmation_requires_the_addressed_order_and_its_own_scheduled_date() {
    use crate::ingest_dispatcher::IngestOutcome;
    for (request, answer, role, nb, location, original, fixture) in [
        (
            55_042,
            55_043,
            "MSB",
            "9900357000004",
            "DE00056266802AO6G56M11SN51G21M24S",
            "REF55043",
            include_str!(
                "../../../../../crates/edi-energy/tests/fixtures/utilmd/valid/beispiel_55043_bestaetigung_anmeldung_msb.edi"
            ),
        ),
        (
            44_042,
            44_043,
            "GMSB",
            "9807317000007",
            "DE0000011000000000000000012345678",
            "REF44043",
            include_str!(
                "../../../../../crates/edi-energy/tests/fixtures/utilmd/valid/beispiel_44043_bestaetigung_anmeldung_msb_gas.edi"
            ),
        ),
    ] {
        let state = ersteinbau_party("4012345000023", role).await;
        let command = msb_auftrag(request, location, nb);
        let DispatchOutcome::Spawned { process_id } = dispatch_command(
            &state,
            mako_engine::envelope::Akteur::System,
            "wim.geraetewechsel.beauftragen",
            &command,
        )
        .await
        .unwrap() else {
            panic!("assignment order")
        };
        let orders = outbox(&state, "UTILMD").await;
        let transaction = orders[0].1["vorgangsnummer"].as_str().unwrap();
        let correct = fixture.replace(
            &format!("RFF+TN:{original}'"),
            &format!("RFF+TN:{transaction}'"),
        );
        let dispatcher = ingest(&state).with_mp_id_registry(state.parties.clone());
        let received_at = time::macros::datetime!(2026-10-01 12:00 UTC);
        let date = correct
            .lines()
            .find(|line| line.starts_with("DTM+76:"))
            .unwrap();
        let loc = correct
            .lines()
            .find(|line| line.starts_with("LOC+") && line.contains(location))
            .unwrap();
        let stale = |reference| {
            crate::orchestrator::market_reference::msb_order_request(
                request,
                "4012345000023",
                nb,
                reference,
            )
        };
        super::seed_stale_alias(&state, &stale(transaction), &stale(original), 1).await;
        for wrong in [
            fixture.to_owned(),
            correct.replace(loc, &format!("{loc}\n{loc}")),
            correct.replace(loc, &format!("{loc}\n{}", loc.replace(location, MELO_ID))),
            correct.replace(date, ""),
            correct.replace(date, "DTM+76:20261001:102'"),
            correct.replace(date, &format!("{date}\n{date}")),
        ] {
            let msg = edi_energy::parse(wrong.as_bytes()).unwrap();
            let result = dispatcher
                .dispatch(&msg, mako_wim::WORKFLOW_NAME, answer, received_at)
                .await;
            assert!(
                matches!(result, Err(_) | Ok(IngestOutcome::Skipped { .. })),
                "{result:?}"
            );
        }
        let msg = edi_energy::parse(correct.as_bytes()).unwrap();
        assert!(
            matches!(dispatcher.dispatch(&msg, mako_wim::WORKFLOW_NAME, answer, received_at).await.unwrap(),
            IngestOutcome::Dispatched {process_id: id, ..} if id == process_id)
        );
        let report = async |body: &serde_json::Value| {
            dispatch_command(&state, Akteur::System, "wim.gesamtvorgang.melden", body).await
        };
        let mut body = serde_json::json!({"melo_id":location,"erfolgreich":true,
            "zuordnungsbeginn":"20261001","market_reference":
                crate::orchestrator::market_reference::device_change(request,"4012345000023",nb,transaction,transaction).unwrap()});
        assert!(
            report(&body).await.is_err(),
            "an inbound order is not our order"
        );
        body["market_reference"]["direction"] = "outbound".into();
        let mut wrong = body.clone();
        wrong["process_id"] = serde_json::json!(mako_engine::ids::ProcessId::new());
        assert!(report(&wrong).await.is_err());
        assert!(outbox(&state, "IFTSTA").await.is_empty());
        report(&body).await.unwrap();
        assert!(report(&body).await.is_err());
        if request == 55042 {
            let mut operator = state_for(&["NB", "MSB"]).await;
            let parties = [(nb, "NB"), ("4012345000023", "MSB")].map(|(mp_id, role)| {
                crate::config::PartyConfig {
                    mp_id: mp_id.into(),
                    roles: vec![role.into()],
                    primary: mp_id == nb,
                    agency: None,
                    as4: None,
                }
            });
            operator.parties =
                Arc::new(crate::party_registry::MpIdRegistry::from_config(&parties).unwrap());
            let receiving = ingest(&operator).with_mp_id_registry(operator.parties.clone());
            let order = include_str!(
                "../../../../../crates/edi-energy/tests/fixtures/utilmd/valid/beispiel_55042_anmeldung_msb.edi"
            ).replace("VORGANG0001",transaction).replace("00055042",transaction);
            let reg = edi_energy::parse(order.as_bytes()).unwrap();
            let at = time::macros::datetime!(2026-09-10 10:00 UTC);
            assert!(matches!(
                receiving
                    .dispatch(&reg, mako_wim::WORKFLOW_NAME, request, at)
                    .await
                    .unwrap(),
                IngestOutcome::Spawned { .. }
            ));
            dispatch_command(
                &operator,
                Akteur::System,
                "wim.geraetewechsel.bestaetigen",
                &serde_json::json!({"melo_id":location, "stammdaten":
                    super::stammdaten_fixture::stammdaten_aus(fixture)}),
            )
            .await
            .unwrap();
            // Owning both MP-IDs cannot turn the NB's inbound order into an MSB order.
            assert!(dispatch_command(
                &operator,
                Akteur::System,
                "wim.gesamtvorgang.melden",
                &serde_json::json!({"melo_id":location,"erfolgreich":true,"zuordnungsbeginn":"20261001"}),
            ).await.is_err());
            let entry = state
                .store
                .pending_now(100)
                .await
                .unwrap()
                .into_iter()
                .find(|m| m.payload["pid"] == 21010)
                .unwrap();
            let wire =
                crate::edifact_renderer::render_to_wire_bytes(&entry, &state.parties).unwrap();
            let report_msg = edi_energy::parse(&wire.bytes).unwrap();
            let receipt = receiving
                .dispatch(&report_msg, mako_wim::WORKFLOW_NAME, 21010, received_at)
                .await
                .unwrap();
            assert!(
                matches!(receipt, IngestOutcome::Dispatched { .. }),
                "{receipt:?}"
            );
            let decide = async |answer: &serde_json::Value| {
                dispatch_command(
                    &operator,
                    Akteur::System,
                    "wim.zuordnung.bestaetigen",
                    answer,
                )
                .await
            };
            let mut answer_body = serde_json::json!({"melo_id":location, "market_reference":body["market_reference"]});
            let Err(DispatchError::MarketReferenceMismatch { candidates, .. }) =
                decide(&answer_body).await
            else {
                panic!("the assignment answers the report")
            };
            let [candidate] = candidates.as_slice() else {
                panic!("{candidates:?}")
            };
            assert_eq!(candidate.pruefidentifikator.as_deref(), Some("21010"));
            assert_eq!(candidate.transaction.as_deref(), Some("1"));
            answer_body["market_reference"] = serde_json::json!(candidate);
            decide(&answer_body).await.unwrap();
            assert!(decide(&answer_body).await.is_err());
        }
    }
}

/// fristen-and-deadlines/SR-035. An addressed gMSB instruction starts the obligation and only the incumbent’s receipt settles it.
#[tokio::test]
async fn the_gmsb_instruction_is_settled_by_the_incumbents_receipt() {
    use crate::{as4_evidence::As4Evidence, ingest_dispatcher::IngestReceipt};
    use edi_energy::EdiEnergyMessage as _;
    use mako_engine::{deadline::DeadlineStore as _, process::Process};
    use mako_wim::commissioning::{CommissioningState, WORKFLOW_NAME, WimCommissioningWorkflow};

    let strom = include_str!(
        "../../../../../crates/edi-energy/tests/fixtures/utilmd/valid/gmsb_verpflichtungsanfrage_s22.edi"
    );
    let gas = include_str!(
        "../../../../../crates/edi-energy/tests/fixtures/utilmd/valid/gmsb_verpflichtungsanfrage_g12.edi"
    );
    for (incoming, sector, role, own, msba, source) in [
        (55168, "strom", "MSB", OWN_MP_ID, PARTNER_MP_ID, strom),
        (44168, "gas", "GMSB", GAS_OWN_MP_ID, GAS_PARTNER_MP_ID, gas),
    ] {
        for pid in [35001, 17009] {
            let mut gmsb = ersteinbau_party(own, role).await;
            let mut incumbent = ersteinbau_party(msba, role).await;
            incumbent.store = gmsb.store.clone();
            incumbent.tenant_id = gmsb.tenant_id;
            let (client, _, server) =
                serve_ersteinbau_supply(ersteinbau_supply_record(), msba).await;
            gmsb.marktd_client = Some(client);
            let source = source.replace("BGM+E01+", "BGM+Z40+");
            let instruction = edi_energy::parse(source.as_bytes()).unwrap();
            let dispatcher = ingest(&gmsb).with_mp_id_registry(gmsb.parties.clone());
            let at = time::macros::datetime!(2027-03-19 10:00 UTC);
            let result = dispatcher
                .dispatch(&instruction, mako_wim::WORKFLOW_NAME, incoming, at)
                .await
                .unwrap();
            let IngestOutcome::Spawned {
                process_id: parent,
                workflow_name: WORKFLOW_NAME,
            } = result
            else {
                panic!(
                    "expected a validated gMSB instruction: {result:?} {:?}",
                    crate::adapters::ahb_verdict(&instruction)
                );
            };
            let identity = find_correlated_identity(&gmsb, MELO_ID, WORKFLOW_NAME, Some(parent))
                .await
                .unwrap();
            let process =
                Process::<WimCommissioningWorkflow, _>::from_identity(gmsb.store.clone(), identity);
            let d = gmsb
                .store
                .as_deadline_store()
                .for_stream(&mako_engine::ids::StreamId::for_process(
                    gmsb.tenant_id,
                    &parent,
                ))
                .await
                .unwrap();
            let d: Vec<_> = d
                .iter()
                .filter(|d| d.label() == mako_wim::commissioning::WINDOW_LABEL)
                .collect();
            assert_eq!(d.len(), 1);
            assert_eq!(
                d[0].due_at(),
                mako_fristen::end_of_day_berlin(time::macros::date!(2027 - 03 - 25))
            );
            let (name, body) = if pid == 35001 {
                (
                    "wim.preisanfrage.anfragen",
                    serde_json::json!({
                        "pid":pid,"melo_id":MELO_ID,"empfaenger_mp_id":msba,
                        "takeover":{"commissioning_process_id":parent,"transfer_date":"2027-04-02","contact":"Service","contact_address":"msb@example.org","sector":sector}
                    }),
                )
            } else {
                (
                    "wim.geraetewechselabsicht.anzeigen",
                    serde_json::json!({
                        "commissioning_process_id":parent,"melo_id":MELO_ID,"msba_mp_id":msba,
                        "geraetewechseltermin":"2027-04-02","umfang":"Z58","sparte":sector,
                        "geraete":[{"geraeteart":"ZD4","geraetenummern":["1ESY1161234567"]}]
                    }),
                )
            };
            let result = dispatch_command(&gmsb, Akteur::System, name, &body)
                .await
                .unwrap();
            let DispatchOutcome::Spawned { process_id: child } = result else {
                panic!("expected equipment process")
            };
            assert!(matches!(
                process.state().await.unwrap(),
                CommissioningState::Open(_)
            ));
            let m = gmsb
                .store
                .pending_now(100)
                .await
                .unwrap()
                .into_iter()
                .find(|m| m.process_id == child && m.payload["pid"] == pid)
                .unwrap();
            let ledger = As4Evidence::new((*gmsb.store).clone(), gmsb.tenant_id);
            let (owner, bound_pid) = ledger.delivery_owner(&m).unwrap().unwrap();
            assert_eq!((owner, bound_pid), (child, pid));
            let rendered =
                crate::edifact_renderer::render_to_wire_bytes(&m, &gmsb.parties).unwrap();
            let msg = edi_energy::parse(&rendered.bytes).unwrap();
            let key = As4Evidence::local_receipt_key(m.message_id);
            let target = if pid == 35001 {
                mako_wim::preisanfrage::WORKFLOW_NAME
            } else {
                mako_wim::geraeteubernahme::WORKFLOW_NAME
            };
            let result = ingest(&incumbent)
                .with_mp_id_registry(incumbent.parties.clone())
                .dispatch_with_receipt(&msg, target, pid, at, Some(IngestReceipt::Local(&key)))
                .await
                .unwrap();
            assert!(
                matches!(result, IngestOutcome::Spawned { .. }),
                "{result:?}"
            );
            for _ in 0..2 {
                ledger
                    .record_local_delivery(&m, owner, pid, msg.message_ref(), own)
                    .await
                    .unwrap();
            }
            assert!(
                matches!(process.state().await.unwrap(),CommissioningState::Started {child:id,request,received_at,..} if id == child && request.pid == pid && received_at == at)
            );
            server.abort();
        }
    }
}

#[tokio::test]
async fn elected_billing_offer_uses_the_accepted_assignment_receipt() {
    use crate::ingest_dispatcher::{IngestOutcome, IngestReceipt};
    use mako_engine::deadline::DeadlineStore as _;
    use mako_engine::event_store::EventStore as _;
    let msb = "4012345000023";
    let nb = "9907317000007";
    let lf = "9900357000004";
    let malo = "51238696012";
    let state = ersteinbau_party(msb, "MSB").await;
    let receiver = ingest(&state).with_mp_id_registry(state.parties.clone());
    let received_at = time::macros::datetime!(2026-10-25 23:10 UTC);
    let order = format!(
        "UNH+1+ORDERS:D:09B:UN:1.4c'BGM+Z92+ASSIGN1'DTM+137:202610250900?+00:303'DTM+203:202610312300?+00:303'IMD++Z14+Z07'RFF+Z13:17134'NAD+MS+{nb}::293'NAD+MR+{msb}::9'NAD+DP'LOC+172+{malo}'NAD+SU+{lf}::293'RFF+Z18:{malo}'LIN+1+Z54'PIA+5+9991000000078:Z11+:V01:Z16+:V14:Z16+:V14:Z16'LIN+2+Z19'PIA+5+9991000000078:Z11'RFF+Z19:DE00056266802AO6G56M11SN51G21M24S'UNS+S'UNT+19+1'"
    );
    let msg = edi_energy::parse(order.as_bytes()).unwrap();
    let outcome = receiver
        .dispatch_with_receipt(
            &msg,
            mako_gpke::konfiguration_aenderung::WORKFLOW_NAME,
            17134,
            received_at,
            Some(IngestReceipt::Rest("rest:billing-test:0")),
        )
        .await
        .unwrap();
    let IngestOutcome::Spawned {
        process_id: assignment,
        ..
    } = outcome
    else {
        panic!("17134 assignment: {outcome:?}");
    };
    let parent = state
        .store
        .load(&mako_engine::ids::StreamId::for_process(
            state.tenant_id,
            &assignment,
        ))
        .await
        .unwrap();
    let election_id = ProcessId::from_uuid(parent[0].event_id.as_uuid());
    let stream = mako_engine::ids::StreamId::for_process(state.tenant_id, &election_id);
    assert!(
        state
            .store
            .as_deadline_store()
            .for_stream(&stream)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        dispatch_command(
            &state,
            mako_engine::envelope::Akteur::System,
            "wim.billing-offer.elect",
            &serde_json::json!({"assignment_id":assignment,"eligibility_reference":" "})
        )
        .await
        .is_err()
    );
    assert!(state.store.load(&stream).await.unwrap().is_empty());
    let request = serde_json::json!({"assignment_id":assignment,"eligibility_reference":"meter-contract-review/57"});
    let elect = || {
        dispatch_command(
            &state,
            mako_engine::envelope::Akteur::System,
            "wim.billing-offer.elect",
            &request,
        )
    };
    let result = elect().await.unwrap_or_else(|e| {
        panic!(
            "election: {e:?}, parent: {:?}",
            parent.iter().map(|e| &e.payload).collect::<Vec<_>>()
        )
    });
    let DispatchOutcome::Spawned { process_id } = result else {
        panic!("first election")
    };
    assert!(
        matches!(elect().await.unwrap(), DispatchOutcome::Dispatched { process_id: id } if id == process_id)
    );
    let stream = mako_engine::ids::StreamId::for_process(state.tenant_id, &process_id);
    let deadlines = state
        .store
        .as_deadline_store()
        .for_stream(&stream)
        .await
        .unwrap();
    assert_eq!(deadlines.len(), 1);
    assert_eq!(
        deadlines[0].due_at(),
        mako_fristen::end_of_day_berlin(time::macros::date!(2026 - 10 - 29))
    );
    let identity = mako_engine::ids::ProcessIdentity::new(
        process_id,
        state.tenant_id,
        deadlines[0].workflow_id().clone(),
    );
    let offer = mako_engine::process::Process::<WimPreisanfrageWorkflow, _>::from_identity(
        state.store.clone(),
        identity,
    );
    offer
        .run_timeout(&deadlines[0], mako_engine::process::RunOptions::system())
        .await
        .unwrap();
    assert!(matches!(
        offer.state().await.unwrap(),
        mako_wim::preisanfrage::PreisanfrageState::FristAbgelaufen { .. }
    ));
    let wire = format!(
        "UNH+Q1+QUOTES:D:10A:UN:1.3c'BGM+Z29+OFFER1'DTM+137:202610271200?+00:303'DTM+203:202610312300?+00:303'IMD++Z33'RFF+Z13:15002'NAD+MS+{msb}::9'CTA+IC+:Service'COM+service@example.org:EM'NAD+MR+{lf}::293'NAD+DP'LOC+172+{malo}'LIN+1++4-02-0-001:Z09'PRI+CAL::::1:H87'UNS+S'UNT+16+Q1'"
    );
    for (body, valid) in [
        (wire.replace(lf, nb), false),
        (wire.clone(), true),
        (wire.clone(), false),
    ] {
        let issued = dispatch_command(
            &state,
            mako_engine::envelope::Akteur::System,
            "wim.billing-offer.issue",
            &serde_json::json!({"assignment_id":assignment,"message":body}),
        )
        .await;
        assert_eq!(issued.is_ok(), valid, "{issued:?}");
    }
    use mako_engine::workflow::Workflow as _;
    assert!(
        WimPreisanfrageWorkflow::on_deadline(&deadlines[0], &offer.state().await.unwrap())
            .is_none()
    );
    let pending = state.store.pending_now(30).await.unwrap();
    let sent: Vec<_> = pending
        .iter()
        .filter(|m| m.message_type.as_ref() == "QUOTES")
        .collect();
    assert_eq!(sent.len(), 1);
    let rendered = crate::edifact_renderer::render_to_wire_bytes(sent[0], &state.parties).unwrap();
    assert!(
        String::from_utf8(rendered.bytes.to_vec())
            .unwrap()
            .contains(&wire)
    );
    verify_billing_offer_decision(&state, msb, lf, malo, "OFFER1", "E_0205", true).await;
}

async fn verify_billing_offer_decision(
    state: &CommandsApiState,
    msb: &str,
    lf: &str,
    location: &str,
    offer: &str,
    tree: &str,
    accept: bool,
) {
    use mako_engine::event_store::EventStore as _;
    let order = standalone_quotation(&profile_skeleton(17005, lf, msb));
    let msg = edi_energy::parse(order.as_bytes()).unwrap();
    let (_, _, loc) =
        crate::orchestrator::market_reference::quotation_parties_location(&msg).unwrap();
    let reference =
        crate::orchestrator::market_reference::header_order_reference(&msg, "AAG").unwrap();
    let order = order
        .replace(
            &format!("RFF+AAG:{reference}'"),
            &format!("RFF+AAG:{offer}'"),
        )
        .replace(&format!("LOC+172+{loc}'"), &format!("LOC+172+{location}'"));
    let refusal = standalone_quotation(&profile_skeleton(21032, lf, msb));
    let msg = edi_energy::parse(refusal.as_bytes()).unwrap();
    let edi_energy::AnyMessage::Iftsta(report) = &msg else {
        panic!("IFTSTA")
    };
    let report = report.billing_offer_refusal().expect("complete status");
    let refusal = refusal
        .replace(
            &format!("RFF+AAG:{}'", report.request),
            &format!("RFF+AAG:{offer}'"),
        )
        .replace(
            &format!("{}:{}", report.code, report.tree),
            &format!("A01:{tree}"),
        )
        .replace(
            &format!("LOC+172+{}'", report.location.unwrap()),
            &format!("LOC+172+{location}'"),
        );
    let workflow = mako_wim::RECHNUNGSABWICKLUNG_WORKFLOW_NAME;
    let dispatcher = ingest(state);
    let at = time::macros::datetime!(2026-10-28 09:00 UTC);
    let receive = |wire: String, pid| {
        let d = &dispatcher;
        async move {
            d.dispatch(
                &edi_energy::parse(wire.as_bytes()).unwrap(),
                workflow,
                pid,
                at,
            )
            .await
        }
    };
    let other_tree = if tree == "E_0205" { "E_0208" } else { "E_0205" };
    assert!(matches!(
        receive(refusal.replace(tree, other_tree), 21032)
            .await
            .unwrap(),
        IngestOutcome::Skipped { .. }
    ));
    for (wire, pid) in [(&order, 17005), (&refusal, 21032)] {
        let rff = format!("RFF+AAG:{offer}'");
        for bad in [
            wire.replace(&rff, "RFF+AAG:unissued'"),
            wire.replace(&rff, ""),
            wire.replace(&rff, &format!("{rff}{rff}")),
            wire.replace(msb, "9907317000007"),
            wire.replace(lf, "9907317000007"),
            wire.replace(&format!("LOC+172+{location}'"), "LOC+172+unrelated'"),
        ] {
            assert_ne!(bad, *wire);
            assert!(matches!(
                receive(bad, pid).await.unwrap(),
                IngestOutcome::Skipped { .. }
            ));
        }
    }
    let ((valid, pid), (contradiction, other)) = if accept {
        ((order, 17005), (refusal, 21032))
    } else {
        ((refusal, 21032), (order, 17005))
    };
    let outcome = receive(valid.clone(), pid).await.unwrap();
    let IngestOutcome::Spawned { process_id, .. } = outcome else {
        panic!("expected {pid} to record decision: {outcome:?}, {valid}")
    };
    let stream = mako_engine::ids::StreamId::for_process(state.tenant_id, &process_id);
    let version = state.store.stream_version(&stream).await.unwrap();
    assert!(matches!(
        receive(fresh_quotation_ref(&valid), pid).await.unwrap(),
        IngestOutcome::Skipped {
            reason: "receipt_already_dispatched",
            ..
        }
    ));
    assert!(receive(contradiction, other).await.is_err());
    assert_eq!(version, state.store.stream_version(&stream).await.unwrap());
}

#[tokio::test]
async fn termination_replies_match_the_issued_order_without_a_location() {
    use mako_engine::event_store::EventStore as _;
    for (sender, receiver, date, wire_date, tree, cmd, code, pid) in [
        (
            "MSB",
            "LF",
            "2027-01-01",
            "202612312300",
            "E_0206",
            "wim.rechnungsabwicklung.zustimmen",
            "A02",
            19009,
        ),
        (
            "MSB",
            "LF",
            "2027-01-01",
            "202612312300",
            "E_0206",
            "wim.rechnungsabwicklung.ablehnen",
            "A01",
            19010,
        ),
        (
            "LF",
            "MSB",
            "2026-09-09",
            "202609082200",
            "E_0209",
            "wim.rechnungsabwicklung.ablehnen",
            "A04",
            19010,
        ),
    ] {
        let issuer = ersteinbau_party(OWN_MP_ID, sender).await;
        let respondent = ersteinbau_party(PARTNER_MP_ID, receiver).await;
        let location = "51238696012";
        let workflow = mako_wim::RECHNUNGSABWICKLUNG_WORKFLOW_NAME;
        let at = time::macros::datetime!(2026-10-28 09:00 UTC);
        let mut request = serde_json::json!({"malo_id":location,"rolle":sender,"counterparty_mp_id":PARTNER_MP_ID,"ausfuehrungsdatum":date});
        if sender == "MSB" {
            request["grund"] = "Z61".into();
        }
        let mut malformed = request.clone();
        malformed["ausfuehrungsdatum"] = format!("invalid{date}").into();
        assert!(
            dispatch_command(
                &issuer,
                Akteur::System,
                "wim.rechnungsabwicklung.beenden",
                &malformed
            )
            .await
            .is_err()
        );
        let DispatchOutcome::Spawned { process_id } = dispatch_command(
            &issuer,
            Akteur::System,
            "wim.rechnungsabwicklung.beenden",
            &request,
        )
        .await
        .unwrap() else {
            panic!("issued order")
        };
        let order = issuer
            .store
            .pending_now(20)
            .await
            .unwrap()
            .into_iter()
            .find(|m| m.message_type.as_ref() == "ORDERS")
            .unwrap();
        let order = crate::edifact_renderer::render_to_wire_bytes(&order, &issuer.parties).unwrap();
        let order_wire = String::from_utf8(order.bytes.to_vec()).unwrap();
        let order = edi_energy::parse(&order.bytes).unwrap();
        assert!(matches!(
            ingest(&respondent)
                .dispatch(&order, workflow, 17006, at)
                .await
                .unwrap(),
            IngestOutcome::Spawned { .. }
        ));
        let original = crate::orchestrator::adapters::document_number(&order).unwrap();
        let second = order_wire.replace(&format!("BGM+Z29+{original}"), "BGM+Z29+SECOND");
        let second = edi_energy::parse(second.as_bytes()).unwrap();
        assert!(matches!(
            ingest(&respondent)
                .dispatch(&second, workflow, 17006, at)
                .await
                .unwrap(),
            IngestOutcome::Spawned { .. }
        ));
        assert!(
            dispatch_command(
                &respondent,
                Akteur::System,
                cmd,
                &serde_json::json!({"malo_id":location,"antwort_code":code})
            )
            .await
            .is_err()
        );

        let decision = serde_json::json!({"malo_id":location,"antwort_code":code,
            "order":{"sender_mp_id":OWN_MP_ID,"receiver_mp_id":PARTNER_MP_ID,"document":original,"orders_pid":17006}});
        for (path, value) in [
            ("/order/document", serde_json::json!("unissued")),
            ("/order/orders_pid", serde_json::json!(17005)),
            ("/order/sender_mp_id", serde_json::json!("9907317000007")),
            ("/order/receiver_mp_id", serde_json::json!(OWN_MP_ID)),
            ("/malo_id", serde_json::json!("51238696781")),
        ] {
            let mut wrong = decision.clone();
            *wrong.pointer_mut(path).unwrap() = value;
            assert!(
                dispatch_command(&respondent, Akteur::System, cmd, &wrong)
                    .await
                    .is_err(),
                "{path}"
            );
        }
        let mut wrong_role = decision.clone();
        wrong_role["rolle"] = sender.into();
        assert!(
            super::in_rolle(
                receiver,
                dispatch_command(&respondent, Akteur::System, cmd, &wrong_role)
            )
            .await
            .is_err()
        );
        let mut extra = decision.clone();
        extra["process_id"] = serde_json::json!(uuid::Uuid::new_v4());
        assert!(
            dispatch_command(&respondent, Akteur::System, cmd, &extra)
                .await
                .is_err()
        );
        dispatch_command(&respondent, Akteur::System, cmd, &decision)
            .await
            .unwrap();
        assert!(!matches!(
            ingest(&respondent)
                .dispatch(&order, workflow, 17006, at)
                .await,
            Ok(IngestOutcome::Spawned { .. })
        ));
        let answer = respondent
            .store
            .pending_now(20)
            .await
            .unwrap()
            .into_iter()
            .find(|m| m.message_type.as_ref() == "ORDRSP")
            .unwrap();
        let wire = String::from_utf8(
            crate::edifact_renderer::render_to_wire_bytes(&answer, &respondent.parties)
                .unwrap()
                .bytes
                .to_vec(),
        )
        .unwrap();
        assert!(!wire.contains("LOC+"));
        let reference = format!("RFF+ON:{original}'");
        assert!(wire.contains(&reference));
        let dispatcher = ingest(&issuer);
        let stream = mako_engine::ids::StreamId::for_process(issuer.tenant_id, &process_id);
        let version = issuer.store.stream_version(&stream).await.unwrap();
        for wrong in [
            wire.replace(&reference, "RFF+ON:UNISSUED'"),
            wire.replace(&reference, &format!("{reference}{reference}")),
            wire.replace(OWN_MP_ID, "9907317000007"),
            wire.replace(PARTNER_MP_ID, "9907317000007"),
            wire.replace(tree, if tree == "E_0206" { "E_0209" } else { "E_0206" }),
            wire.replace(wire_date, "202612302300"),
        ] {
            assert_ne!(wire, wrong);
            assert!(matches!(
                dispatcher
                    .dispatch(
                        &edi_energy::parse(wrong.as_bytes()).unwrap(),
                        workflow,
                        pid,
                        at
                    )
                    .await
                    .unwrap(),
                IngestOutcome::Skipped { .. }
            ));
        }
        assert_eq!(version, issuer.store.stream_version(&stream).await.unwrap());
        let reply = edi_energy::parse(wire.as_bytes()).unwrap();
        assert!(
            matches!(dispatcher.dispatch(&reply,workflow,pid,at).await.unwrap(),IngestOutcome::Dispatched{process_id: id,..} if id==process_id)
        );
        use edi_energy::EdiEnergyMessage as _;
        let unh = reply.message_ref();
        let (before_unt, unt) = wire.split_once("UNT+").unwrap();
        let repeated = format!(
            "{}UNT+{}",
            before_unt.replace(&format!("UNH+{unh}+"), "UNH+NEWDELIVERY+"),
            unt.replacen(&format!("+{unh}'"), "+NEWDELIVERY'", 1)
        );
        let repeat = edi_energy::parse(repeated.as_bytes()).unwrap();
        assert!(matches!(
            dispatcher
                .dispatch(&repeat, workflow, pid, at)
                .await
                .unwrap(),
            IngestOutcome::Skipped {
                reason: "receipt_already_dispatched",
                ..
            }
        ));
    }
}

fn inspection_wire(
    pid: u32,
    sender: &str,
    receiver: &str,
    document: &str,
    original: Option<&str>,
    location: &str,
) -> String {
    let wire = standalone_quotation(&profile_skeleton(pid, sender, receiver));
    let msg = edi_energy::parse(wire.as_bytes()).unwrap();
    let edi_energy::AnyMessage::Insrpt(report) = &msg else {
        panic!("expected INSRPT")
    };
    let tx = report
        .transaction(pid)
        .unwrap_or_else(|| panic!("no SG3 transaction for {pid}: {wire}"));
    let doc_code = report
        .segments()
        .iter()
        .find(|s| s.tag.as_ref() == "DOC")
        .unwrap()
        .component_str(0, 0)
        .unwrap();
    let wire = wire
        .replace(
            &format!("DOC+{doc_code}+{}'", tx.transaction),
            &format!("DOC+{doc_code}+{document}'"),
        )
        .replace(
            &format!("LOC+172+{}'", tx.location),
            &format!("LOC+172+{location}'"),
        )
        .replace(
            &format!(
                "BGM+4+{}'",
                report.bgm().unwrap().document_id.as_deref().unwrap()
            ),
            &format!("BGM+4+BILL{document}'"),
        );
    let wire = if matches!(pid, 23011 | 23012) {
        let (body, trailer) = wire.split_once("UNT+").unwrap();
        let (count, reference) = trailer.split_once('+').unwrap();
        format!(
            "{body}RFF+Z21:{MELO_ID}'UNT+{}+{reference}",
            count.parse::<usize>().unwrap() + 1
        )
    } else {
        wire
    };
    match (tx.original, original) {
        (Some(before), Some(after)) => wire.replace(&format!(":{before}'"), &format!(":{after}'")),
        (None, None) => wire,
        _ => panic!("invalid fixture for {pid}"),
    }
}

#[tokio::test]
async fn inspection_replies_address_the_request_or_confirmation_doc_at_its_own_point() {
    use mako_engine::event_store::EventStore as _;
    let melder = ersteinbau_party(OWN_MP_ID, "LF").await;
    let msb = ersteinbau_party(PARTNER_MP_ID, "MSB").await;
    let at = time::macros::datetime!(2026-11-02 12:00 UTC);
    let workflow = mako_wim::INSRPT_WORKFLOW_NAME;
    let mut processes = Vec::new();
    for (request, decision, cmd) in [
        ("FAULT1", 23004, "wim.stoerung.bestaetigen"),
        ("FAULT2", 23003, "wim.stoerung.ablehnen"),
    ] {
        let wire = inspection_wire(23001, OWN_MP_ID, PARTNER_MP_ID, request, None, MELO_ID);
        let sent = dispatch_command(
            &melder,
            Akteur::System,
            "wim.stoerung.melden",
            &serde_json::json!({"nachricht":wire,"sparte":"strom"}),
        )
        .await
        .unwrap_or_else(|e| panic!("23001 {wire}: {e:?}"));
        let DispatchOutcome::Spawned { process_id } = sent else {
            panic!("opening")
        };
        let msg = edi_energy::parse(wire.as_bytes()).unwrap();
        let IngestOutcome::Spawned {
            process_id: msb_process,
            ..
        } = ingest(&msb)
            .dispatch(&msg, workflow, 23001, at)
            .await
            .unwrap()
        else {
            panic!("received 23001")
        };
        processes.push((request, decision, cmd, process_id, msb_process));
    }
    for (request, decision, cmd, process_id, msb_process) in processes.into_iter().rev() {
        let stream = mako_engine::ids::StreamId::for_process(melder.tenant_id, &process_id);
        let mut steps = vec![(decision, cmd, "DECISION", request)];
        if decision == 23004 {
            steps.push((23008, "wim.stoerung.ergebnis-melden", "RESULT", "DECISION"));
        }
        for (pid, command, doc, source) in steps {
            let txdoc = format!("{doc}{request}");
            let source = if source == "DECISION" {
                format!("DECISION{request}")
            } else {
                source.to_owned()
            };
            let reply = inspection_wire(
                pid,
                PARTNER_MP_ID,
                OWN_MP_ID,
                &txdoc,
                Some(&source),
                MELO_ID,
            );
            let mut payload = serde_json::json!({"nachricht":reply});
            if pid == 23004 {
                let pending = msb.store.len().await.unwrap();
                for missing in [serde_json::Value::Null, serde_json::json!("unknown")] {
                    payload["messtechnik"] = missing;
                    assert!(
                        dispatch_command(&msb, Akteur::System, command, &payload)
                            .await
                            .is_err()
                    );
                    assert_eq!(msb.store.len().await.unwrap(), pending);
                }
                payload["messtechnik"] = serde_json::json!("rlm-oder-ims-ns");
            }
            let result = dispatch_command(&msb, Akteur::System, command, &payload).await;
            assert!(result.is_ok(), "issue {pid}: {result:?}: {reply}");
            let outbox = outbox(&msb, "INSRPT").await;
            assert!(outbox.iter().any(|(_, p)| p["nachricht"] == reply));
            if matches!(pid, 23004 | 23008) {
                verify_outgoing_inspection_notice(&msb, msb_process, pid).await;
            }
            let original = if pid == 23008 { "TN" } else { "AAV" };
            let reference = format!("RFF+{original}:{source}'");
            let before = melder.store.stream_version(&stream).await.unwrap();
            for wrong in [
                reply.replace(&reference, ""),
                reply.replace(&reference, &format!("{reference}{reference}")),
                reply.replace(&reference, &format!("RFF+{original}:NOTISSUED'")),
                reply.replace(PARTNER_MP_ID, "9907317000007"),
                reply.replace(OWN_MP_ID, "9907317000007"),
                reply.replace(MELO_ID, "DE00056266802AO6G56M11SN51G21M24S"),
                reply
                    .replace(&reference, "")
                    .replace("LIN+1'", &format!("LIN+1'{reference}")),
            ] {
                assert_ne!(wrong, reply);
                assert!(matches!(
                    ingest(&melder)
                        .dispatch(
                            &edi_energy::parse(wrong.as_bytes()).unwrap(),
                            workflow,
                            pid,
                            at
                        )
                        .await,
                    Ok(IngestOutcome::Skipped { .. }) | Err(_)
                ));
            }
            assert_eq!(before, melder.store.stream_version(&stream).await.unwrap());
            assert!(
                matches!(ingest(&melder).dispatch(&edi_energy::parse(reply.as_bytes()).unwrap(),workflow,pid,at).await.unwrap(),IngestOutcome::Dispatched{process_id:id,..} if id==process_id)
            );
            assert!(matches!(
                ingest(&melder)
                    .dispatch(
                        &edi_energy::parse(fresh_quotation_ref(&reply).as_bytes()).unwrap(),
                        workflow,
                        pid,
                        at
                    )
                    .await
                    .unwrap(),
                IngestOutcome::Skipped {
                    reason: "receipt_already_dispatched",
                    ..
                }
            ));
        }
    }
}

async fn verify_outgoing_inspection_notice(
    msb: &CommandsApiState,
    process_id: mako_engine::ids::ProcessId,
    step: u32,
) {
    for (open, close, location) in [(23005, 23009, MELO_ID), (23011, 23012, "51238696012")] {
        let (pid, doc, original) = if step == 23004 {
            (open, "NOTICE", None)
        } else {
            (close, "CLOSED", Some("NOTICE"))
        };
        let wire = inspection_wire(pid, PARTNER_MP_ID, OWN_MP_ID, doc, original, location);
        let send = |id, wire: String| async move {
            dispatch_command(
                msb,
                Akteur::System,
                "wim.stoerung.informieren",
                &serde_json::json!({"process_id":id,"source_melo":MELO_ID,"nachricht":wire}),
            )
            .await
        };
        assert!(
            send(mako_engine::ids::ProcessId::new(), wire.clone())
                .await
                .is_err()
        );
        if original.is_some() {
            for wrong in [
                wire.replace("TN:NOTICE", "TN:OTHER"),
                wire.replace(OWN_MP_ID, "9907317000007"),
                wire.replace(MELO_ID, "DE00056266802AO6G56M11SN51G21M24S"),
            ] {
                assert!(send(process_id, wrong).await.is_err());
            }
        }
        let outcome = send(process_id, wire.clone()).await;
        assert!(outcome.is_ok(), "issue notice {pid}: {outcome:?}");
        assert!(
            outbox(msb, "INSRPT")
                .await
                .iter()
                .any(|(_, p)| p["nachricht"] == wire)
        );
        assert!(send(process_id, wire).await.is_err());
    }
}

#[tokio::test]
async fn inspection_information_is_owned_by_its_original_notification() {
    let owner = ersteinbau_party(OWN_MP_ID, "NB").await;
    let d = ingest(&owner);
    let at = time::macros::datetime!(2026-11-02 12:00 UTC);
    for (opening, result, location) in [(23005, 23009, MELO_ID), (23011, 23012, "51238696012")] {
        let open = inspection_wire(opening, PARTNER_MP_ID, OWN_MP_ID, "INFO", None, location);
        let wire = inspection_wire(
            result,
            PARTNER_MP_ID,
            OWN_MP_ID,
            "REPAIR",
            Some("INFO"),
            location,
        );
        let receive = |wire: String, pid| {
            let d = &d;
            async move {
                d.dispatch(
                    &edi_energy::parse(wire.as_bytes()).unwrap(),
                    mako_wim::INSRPT_WORKFLOW_NAME,
                    pid,
                    at,
                )
                .await
            }
        };
        assert!(matches!(
            receive(wire.clone(), result).await.unwrap(),
            IngestOutcome::Skipped { .. }
        ));
        let IngestOutcome::Spawned { process_id, .. } = receive(open, opening).await.unwrap()
        else {
            panic!("notification")
        };
        for wrong in [
            wire.replace("TN:INFO", "TN:OTHER"),
            wire.replace(PARTNER_MP_ID, "9907317000007"),
            wire.replace(OWN_MP_ID, "9907317000007"),
            wire.replace(MELO_ID, "DE00056266802AO6G56M11SN51G21M24S"),
        ] {
            assert!(matches!(
                receive(wrong, result).await.unwrap(),
                IngestOutcome::Skipped { .. }
            ));
        }
        assert!(
            matches!(receive(wire.clone(),result).await.unwrap(),IngestOutcome::Dispatched{process_id:id,..} if id==process_id)
        );
        assert!(matches!(
            receive(fresh_quotation_ref(&wire), result).await.unwrap(),
            IngestOutcome::Skipped {
                reason: "receipt_already_dispatched",
                ..
            }
        ));
    }
}

/// A `wim.geraetewechsel.beauftragen` body with everything the order `pid`
/// makes Muss.
fn msb_auftrag(pid: u32, melo_id: &str, receiver_mp_id: &str) -> serde_json::Value {
    let mut body = serde_json::json!({"pid": pid, "melo_id": melo_id,
        "process_date": "20260930", "receiver_mp_id": receiver_mp_id});
    let kunde = serde_json::json!({"nachname": "Mustermann", "vorname": "Erika",
        "anschrift": {"strasse": "Musterstr.", "hausnummer": "1", "postleitzahl": "10115",
            "ort": "Berlin", "landescode": "DE"}});
    match pid {
        55_039 | 44_039 => body["kunde"] = kunde,
        55_042 | 44_042 => {
            body["ablesekarte"] = kunde.clone();
            body["beauftragung"] = true.into();
            body["kunde"] = kunde;
        }
        55_168 | 44_168 => {
            // The gMSB asked is the MSB the record assigns.
            let (wire, gmsb) = if pid == 55_168 {
                (
                    include_str!(
                        "../../../../../crates/edi-energy/tests/fixtures/utilmd/valid/gmsb_verpflichtungsanfrage_s22.edi"
                    ),
                    "9900357000004",
                )
            } else {
                (
                    include_str!(
                        "../../../../../crates/edi-energy/tests/fixtures/utilmd/valid/gmsb_verpflichtungsanfrage_g12.edi"
                    ),
                    "9807317000007",
                )
            };
            body["stammdaten"] = serde_json::json!(super::stammdaten_fixture::stammdaten_fuer(
                &wire.replace(gmsb, receiver_mp_id),
                melo_id
            ));
        }
        _ => {}
    }
    body
}

/// An MSB-Wechsel order the door accepts is one that can be sent: a missing
/// Muss fact, a fact the column does not list and a Transaktionsgrund it does
/// not publish are refused, and nothing is written.
#[tokio::test]
async fn an_msb_wechsel_order_short_of_its_column_is_refused_at_the_door() {
    let (melo, nb) = (MELO_ID, "9900357000004");
    let state = ersteinbau_party("4012345000023", "MSB").await;
    let send = async |body: &serde_json::Value| {
        dispatch_command(
            &state,
            Akteur::System,
            "wim.geraetewechsel.beauftragen",
            body,
        )
        .await
    };
    let without = |pid, key: &str| {
        let mut body = msb_auftrag(pid, melo, nb);
        body.as_object_mut().unwrap().remove(key).unwrap();
        body
    };
    let with = |pid, key: &str, value: serde_json::Value| {
        let mut body = msb_auftrag(pid, melo, nb);
        body[key] = value;
        body
    };
    let kunde = msb_auftrag(55_042, melo, nb)["kunde"].clone();
    let mut ohne_ort = kunde.clone();
    ohne_ort["anschrift"]["ort"] = " ".into();
    for (body, names) in [
        (without(55_039, "kunde"), "NAD+Z07"),
        (without(55_042, "kunde"), "NAD+Z07"),
        // The Kunde is never assumed to be the one who receives the Ablesekarte.
        (without(55_042, "ablesekarte"), "NAD+Z05"),
        (without(55_042, "beauftragung"), "AGR+9:Z04"),
        (with(55_039, "beauftragung", true.into()), "beauftragung"),
        (with(55_042, "kunde", ohne_ort), "NAD+Z08"),
        (without(55_042, "pid"), "pid"),
        (with(55_051, "kunde", kunde), "kunde"),
        (
            with(55_042, "naechstmoeglich", true.into()),
            "naechstmoeglich",
        ),
        (with(55_039, "transaktionsgrund", "ZZB".into()), "ZZB"),
        (with(55_039, "kundde", 1.into()), "kundde"),
        // A Neuanlage names no Messlokation, so its address must be stated.
        (
            with(44_042, "transaktionsgrund", "E02".into()),
            "messlokationsadresse",
        ),
    ] {
        let refusal = format!("{:?}", send(&body).await.expect_err(names));
        assert!(refusal.contains(names), "{names}: {refusal}");
    }
    assert!(outbox(&state, "UTILMD").await.is_empty());

    let grid = ersteinbau_party(OWN_MP_ID, "NB").await;
    let mut inquiry = msb_auftrag(55_168, melo, "9900012345685");
    inquiry["melo_id"] = "DE00056266802AO6G56M11SN51G21M24S".into();
    let refusal = dispatch_command(
        &grid,
        Akteur::System,
        "wim.geraetewechsel.beauftragen",
        &inquiry,
    )
    .await
    .expect_err("a record of another Messlokation");
    assert!(
        format!("{refusal:?}").contains("the Vorgang is about"),
        "{refusal:?}"
    );

    let mut body = with(55_039, "naechstmoeglich", true.into());
    body["transaktionsgrund"] = "ZR9".into();
    body["messlokationsadresse"] = body["kunde"]["anschrift"].clone();
    send(&body).await.unwrap();
    let [order] = outbox_messages(&state, "UTILMD").await.try_into().unwrap();
    let wire = crate::orchestrator::edifact_renderer::render_to_wire_bytes(&order, &state.parties)
        .unwrap();
    let wire = String::from_utf8(wire.bytes).unwrap();
    for place in [
        "DTM+471:202609292200?+00:303'",
        "STS+7++ZR9'",
        "NAD+Z07+++Erika Mustermann:::::Z01'",
        "NAD+Z03++++Musterstr. 1+Berlin++10115+DE'",
    ] {
        assert!(wire.contains(place), "{place} in {wire}");
    }
    assert!(!wire.contains("DTM+93:"), "{wire}");
}

/// A Kündigung refused for Vertragsbindung states the Kündigungsfrist, and a
/// refusal that lacks it is refused at the door instead of dead-lettering.
#[tokio::test]
async fn a_vertragsbindung_refusal_states_the_notice_period() {
    let state = ersteinbau_party(OWN_MP_ID, "MSB").await;
    let order = edi_energy::parse(
        include_bytes!(
            "../../../../../crates/edi-energy/tests/fixtures/utilmd/valid/beispiel_55039_kuendigung_msb.edi"
        ),
    )
    .unwrap();
    let at = time::macros::datetime!(2026-10-01 10:00 UTC);
    let receiver = ingest(&state).with_mp_id_registry(state.parties.clone());
    let received = receiver
        .dispatch(&order, mako_wim::WORKFLOW_NAME, 55_039, at)
        .await
        .unwrap();
    assert!(
        matches!(received, IngestOutcome::Spawned { .. }),
        "{received:?}"
    );
    let refuse = async |body: serde_json::Value| {
        dispatch_command(&state, Akteur::System, "wim.geraetewechsel.ablehnen", &body).await
    };
    let mut body = serde_json::json!({"melo_id": "DE00056266802AO6G56M11SN51G21M24S", "antwortcode": "Z12",
        "abweichender_termin": "2027-04-30", "bemerkung": "Vertragsbindung"});
    assert!(refuse(body.clone()).await.is_err(), "no Kündigungsfrist");
    body["kuendigungsfrist"] = "3 Monate".into();
    assert!(refuse(body.clone()).await.is_err(), "not ZZRB");
    body["kuendigungsfrist"] = "03MT".into();
    assert!(refuse(body.clone()).await.is_err(), "no Kündigungstermin");
    assert!(outbox(&state, "UTILMD").await.is_empty());
    body["kuendigungstermin"] = "0501".into();
    refuse(body).await.unwrap();
    let [answer] = outbox_messages(&state, "UTILMD").await.try_into().unwrap();
    let wire = crate::orchestrator::edifact_renderer::render_to_wire_bytes(&answer, &state.parties)
        .unwrap();
    let wire = String::from_utf8(wire.bytes).unwrap();
    assert!(wire.contains("DTM+157:202704292200?+00:303'"), "{wire}");
    assert!(
        wire.contains("DTM+Z01:03MT:Z01'DTM+Z10:0501:106'"),
        "{wire}"
    );
    assert!(!wire.contains("FTX+") && !wire.contains("DTM+93"), "{wire}");
}

/// 55169 identifies the assignment in SEQ+Z18, WiM Teil 1 2.4.2 step 4, pp. 34–35.
#[tokio::test]
async fn the_55169_assignment_decides_whether_the_gmsb_owes_an_equipment_start() {
    use mako_engine::deadline::DeadlineStore as _;
    for (pid, own, role, source, answer, own_qualifiers, continued) in [
        (
            55168,
            OWN_MP_ID,
            "MSB",
            include_str!(
                "../../../../../crates/edi-energy/tests/fixtures/utilmd/valid/gmsb_verpflichtungsanfrage_s22.edi"
            ),
            include_str!(
                "../../../../../crates/edi-energy/tests/fixtures/utilmd/valid/gmsb_selbstuebernahme_s22.edi"
            ),
            "9900357000004::Z39:Z19",
            "9905550000005::Z40:Z20",
        ),
        (
            44168,
            GAS_OWN_MP_ID,
            "GMSB",
            include_str!(
                "../../../../../crates/edi-energy/tests/fixtures/utilmd/valid/gmsb_verpflichtungsanfrage_g12.edi"
            ),
            include_str!(
                "../../../../../crates/edi-energy/tests/fixtures/utilmd/valid/gmsb_selbstuebernahme_g12.edi"
            ),
            "9807317000007::Z19",
            "9870112700007::Z20",
        ),
    ] {
        for own_assignment in [true, false] {
            let gmsb = ersteinbau_party(own, role).await;
            let source = edi_energy::parse(source.as_bytes()).unwrap();
            let receiver = ingest(&gmsb).with_mp_id_registry(gmsb.parties.clone());
            let at = time::macros::datetime!(2027-03-19 10:00 UTC);
            let result = receiver
                .dispatch(&source, mako_wim::WORKFLOW_NAME, pid, at)
                .await
                .unwrap();
            let IngestOutcome::Spawned { process_id, .. } = result else {
                panic!("expected E01 receipt: {result:?}")
            };
            // A Marktlokation in the same document can have a different MSB.
            let (before_melo, melo_block) = answer.split_once("SEQ+Z18'").unwrap();
            let assignment = if own_assignment {
                own_qualifiers
            } else {
                continued
            };
            let melo_block = melo_block.replacen(own_qualifiers, assignment, 1);
            let answer = format!("{before_melo}SEQ+Z18'{melo_block}");
            let master = super::stammdaten_fixture::stammdaten_aus(&answer);
            let result = dispatch_command(
                &gmsb,
                Akteur::System,
                "wim.geraetewechsel.bestaetigen",
                &serde_json::json!({"melo_id":MELO_ID,"stammdaten":master}),
            )
            .await;
            assert!(result.is_ok(), "{result:?}");
            let stream = mako_engine::ids::StreamId::for_process(gmsb.tenant_id, &process_id);
            let deadlines = gmsb
                .store
                .as_deadline_store()
                .for_stream(&stream)
                .await
                .unwrap();
            assert_eq!(
                deadlines
                    .iter()
                    .any(|d| d.label() == mako_wim::commissioning::WINDOW_LABEL
                        && d.due_at()
                            == mako_fristen::end_of_day_berlin(time::macros::date!(
                                2027 - 03 - 25
                            ))),
                own_assignment
            );
        }
    }
}

/// Every received MSB-Wechsel order reaches the party that owes its answer:
/// the announcement names the role, both MP-IDs and the receipt, and processd
/// reads it as a decision. An order announced without them is answered by
/// nobody and lapses at its Werktage-Frist.
#[tokio::test]
async fn every_received_msb_wechsel_order_reaches_processd() {
    macro_rules! wire {
        ($name:literal) => {
            include_str!(concat!(
                "../../../../../crates/edi-energy/tests/fixtures/utilmd/valid/",
                $name
            ))
        };
    }
    let orders = [
        (55_039, "MSB", wire!("beispiel_55039_kuendigung_msb.edi")),
        (55_042, "NB", wire!("beispiel_55042_anmeldung_msb.edi")),
        (55_051, "NB", wire!("beispiel_55051_abmeldung_msb.edi")),
        (55_168, "MSB", wire!("gmsb_verpflichtungsanfrage_s22.edi")),
        (
            44_039,
            "GMSB",
            wire!("beispiel_44039_kuendigung_msb_gas.edi"),
        ),
        (44_042, "GNB", wire!("beispiel_44042_anmeldung_msb_gas.edi")),
        (44_051, "GNB", wire!("beispiel_44051_ende_msb_gas.edi")),
        (44_168, "GMSB", wire!("gmsb_verpflichtungsanfrage_g12.edi")),
    ];
    let mut pids = orders.map(|(pid, ..)| pid);
    let mut all = <[u32; 8]>::try_from(mako_wim::geraetewechsel::DEVICE_CHANGE_PIDS).unwrap();
    pids.sort_unstable();
    all.sort_unstable();
    assert_eq!(pids, all, "every order is covered");

    let at = time::macros::datetime!(2026-10-01 10:00 UTC);
    let announce = async |pid: u32, role: &str, wire: &str| {
        let own = wire
            .split_once("NAD+MR+")
            .and_then(|(_, rest)| rest.split(':').next())
            .unwrap();
        let state = ersteinbau_party(own, role).await;
        let receiver = ingest(&state).with_mp_id_registry(state.parties.clone());
        let received = receiver
            .dispatch(
                &edi_energy::parse(wire.as_bytes()).unwrap(),
                mako_wim::WORKFLOW_NAME,
                pid,
                at,
            )
            .await
            .unwrap();
        assert!(
            matches!(received, IngestOutcome::Spawned { .. }),
            "{pid}: {received:?}"
        );
        let announced = outbox_messages(&state, "ProcessInitiated").await;
        let [order] = announced.as_slice() else {
            panic!("{pid}: {} announcements", announced.len())
        };
        let event = crate::erp_adapter::erp_event(order).unwrap().unwrap();
        let event = crate::erp_adapter::cloud_event_json(event).unwrap();
        let event = marktd::events::forward(serde_json::from_value(event).unwrap(), &state.tenant);
        let event = serde_json::to_value(event).unwrap();
        processd::msb_module::MsbWechselPayload::parse(&event)
            .unwrap_or_else(|| panic!("{pid}: processd does not read {event}"))
    };
    for (pid, role, wire) in orders {
        // The Gas examples name the Gerät; the column takes the Messlokation
        // in its place (UTILMD AHB Gas 1.2 Kap. 6.1–6.2, `[77]`/`[138]`).
        let wire = wire.replace(
            "RFF+Z13:44039'\nSEQ+Z03'\nCCI+++E13'\nCAV+Z30:::1'",
            "LOC+172+DE0000011000000000000000012345678'\nRFF+Z13:44039'",
        );
        let wire = wire.replace(
            "RFF+Z13:44042'\nSEQ+Z03'\nCCI+++E13'\nCAV+Z30:::1'",
            "LOC+172+DE0000011000000000000000012345678'\nRFF+Z13:44042'",
        );
        let wire = match pid {
            44_039 => wire.replace("UNT+14+", "UNT+12+"),
            44_042 => wire.replace("UNT+16+", "UNT+14+"),
            _ => wire,
        };
        let order = announce(pid, role, &wire).await;
        assert_eq!(order.received_at, at, "{pid}");
        assert!(order.prozessdatum.is_some(), "{pid}");
        assert!(!order.melo_id.is_empty(), "{pid}");
        let grund = wire.split_once("STS+7++").map(|(_, rest)| &rest[..3]);
        assert_eq!(order.transaktionsgrund.as_deref(), grund, "{pid}");
        assert_eq!(
            order.versicherung,
            wire.contains("AGR+9:Z04").then_some(true),
            "{pid}"
        );
        assert!(!order.naechstmoeglicher_termin, "{pid}");
    }

    // The two facts an answer turns on: the Beauftragung and the nächstmögliche
    // Termin.
    let anmeldung = orders[1].2.replace("LOC+Z16+", "AGR+9:Z04'\nLOC+Z16+");
    let anmeldung = anmeldung.replace("UNT+15+", "UNT+16+");
    assert!(anmeldung.contains("UNT+16+"));
    assert_eq!(
        announce(55_042, "NB", &anmeldung).await.versicherung,
        Some(true)
    );
    let kuendigung = orders[0].2.replace("DTM+93:", "DTM+471:");
    assert!(kuendigung.contains("DTM+471:"));
    assert!(
        announce(55_039, "MSB", &kuendigung)
            .await
            .naechstmoeglicher_termin
    );
}

/// A Gas order may name the Gerät in place of the Messlokation (UTILMD AHB Gas
/// 1.2 Kap. 6.1–6.2, `[77]`/`[138]`): it is announced with the Gerätenummer,
/// answered about the Messlokation the operator found, and refused while none
/// is named.
#[tokio::test]
async fn a_gas_order_naming_only_the_meter_is_answered_about_the_messlokation_found() {
    const MELO: &str = "DE0000011000000000000000012345678";
    for (pid, role, wire) in [
        (
            44_039,
            "GMSB",
            include_str!(
                "../../../../../crates/edi-energy/tests/fixtures/utilmd/valid/beispiel_44039_kuendigung_msb_gas.edi"
            ),
        ),
        (
            44_042,
            "GNB",
            include_str!(
                "../../../../../crates/edi-energy/tests/fixtures/utilmd/valid/beispiel_44042_anmeldung_msb_gas.edi"
            ),
        ),
    ] {
        let state = ersteinbau_party("9807317000007", role).await;
        let receiver = ingest(&state).with_mp_id_registry(state.parties.clone());
        let at = time::macros::datetime!(2026-10-01 10:00 UTC);
        let order = edi_energy::parse(wire.as_bytes()).unwrap();
        let deliver = async || {
            receiver
                .dispatch(&order, mako_wim::WORKFLOW_NAME, pid, at)
                .await
        };
        deliver().await.unwrap();
        // The same order again finds the process its reference opened.
        assert!(deliver().await.is_err(), "{pid}");
        let announced = outbox_messages(&state, "ProcessInitiated").await;
        let [announced] = announced.as_slice() else {
            panic!("{pid}: {} announcements", announced.len())
        };
        let event = crate::erp_adapter::erp_event(announced).unwrap().unwrap();
        let event = crate::erp_adapter::cloud_event_json(event).unwrap();
        let order = processd::msb_module::MsbWechselPayload::parse(&event).unwrap();
        assert_eq!(order.melo_id, "", "{pid}");
        assert_eq!(order.geraetenummer.as_deref(), Some("1"), "{pid}");

        let refuse = async |body: serde_json::Value| {
            dispatch_command(&state, Akteur::System, "wim.geraetewechsel.ablehnen", &body).await
        };
        // Any refusal that states nothing beside its code.
        let tree = mako_wim::geraetewechsel::wim_ebd(pid).unwrap();
        let code =
            mako_pruefung::codes::codes_im_cluster(tree, mako_pruefung::codes::Cluster::Ablehnung)
                .find(|c| !mako_wim::geraetewechsel::antwort_nennt_termin(c.code))
                .unwrap();
        let mut body = serde_json::json!({
            "antwortcode": code.code,
            "melo_id": MELO,
            "process_id": order.process_id,
        });
        assert!(refuse(body.clone()).await.is_err(), "{pid}: no reference");
        body["market_reference"] = serde_json::json!(order.market_reference);
        refuse(body).await.unwrap();
        let [answer] = outbox_messages(&state, "UTILMD").await.try_into().unwrap();
        let answer =
            crate::orchestrator::edifact_renderer::render_to_wire_bytes(&answer, &state.parties)
                .unwrap();
        let answer = String::from_utf8(answer.bytes).unwrap();
        assert!(answer.contains(&format!("LOC+172+{MELO}'")), "{answer}");
        let found = state
            .store
            .as_process_registry()
            .lookup_correlated(state.tenant_id, MELO)
            .await
            .unwrap();
        assert_eq!(
            found.len(),
            1,
            "{pid}: found by the Messlokation from here on"
        );
    }
}

/// fristen-and-deadlines/SR-028: the NB's IDE identifies the original DTM+76 on each MeLo inquiry.
#[tokio::test]
async fn each_verpflichtungsanfrage_keeps_its_own_receipt_and_assignment_end() {
    let state = ersteinbau_party(OWN_MP_ID, "MSB").await;
    let receiver = ingest(&state).with_mp_id_registry(state.parties.clone());
    let source = include_str!(
        "../../../../../crates/edi-energy/tests/fixtures/utilmd/valid/gmsb_verpflichtungsanfrage_s22.edi"
    );
    let receipt = time::macros::datetime!(2027-03-30 10:00 UTC);
    let read = |reference: &str, date: &str| {
        let wire = source
            .replace("VORGANG0001", reference)
            .replace("202704012200", date);
        edi_energy::parse(wire.as_bytes()).unwrap()
    };
    let mut cases = Vec::new();
    for (id, instant, date) in [
        (
            "INQUIRY-1",
            "202704012200",
            time::macros::date!(2027 - 04 - 02),
        ),
        (
            "INQUIRY-2",
            "202704082200",
            time::macros::date!(2027 - 04 - 09),
        ),
    ] {
        let result = receiver
            .dispatch(&read(id, instant), mako_wim::WORKFLOW_NAME, 55168, receipt)
            .await
            .unwrap();
        let IngestOutcome::Spawned { process_id, .. } = result else {
            panic!("{result:?}")
        };
        cases.push((id, instant, date, process_id));
    }
    assert!(
        receiver
            .dispatch(
                &read("INQUIRY-1", "202704082200"),
                mako_wim::WORKFLOW_NAME,
                55168,
                receipt
            )
            .await
            .is_err()
    );
    let altered = source
        .replace("VORGANG0001", "INQUIRY-1")
        .replace("00055168", "OTHER-DOCUMENT");
    let changed = edi_energy::parse(altered.as_bytes()).unwrap();
    assert!(
        receiver
            .dispatch(&changed, mako_wim::WORKFLOW_NAME, 55168, receipt)
            .await
            .is_err()
    );
    let notifications = state.store.pending_now(100).await.unwrap();
    let notifications = notifications
        .iter()
        .filter(|o| o.message_type.as_ref() == "ProcessInitiated")
        .collect::<Vec<_>>();
    assert_eq!(notifications.len(), 2);
    for &(id, _, date, process) in &cases {
        let message = notifications
            .iter()
            .find(|m| m.process_id == process)
            .unwrap();
        let event = crate::erp_adapter::erp_event(message).unwrap().unwrap();
        let wire = crate::erp_adapter::cloud_event_json(event).unwrap();
        let event = marktd::events::forward(serde_json::from_value(wire).unwrap(), &state.tenant);
        let wire = serde_json::to_value(event).unwrap();
        let request = processd::msb_module::MsbWechselPayload::parse(&wire).unwrap();
        assert_eq!(request.received_at, receipt);
        assert_eq!(request.prozessdatum, Some(date));
        assert_eq!(wire["data"]["vorgangsnummer"], id);
        let reference = &request.market_reference;
        assert_eq!(reference.document, "00055168");
        assert_eq!(reference.transaction.as_deref(), Some(id));
        use mako_engine::event_store::EventStore as _;
        let stream = mako_engine::ids::StreamId::for_process(state.tenant_id, &process);
        let history = state.store.load(&stream).await.unwrap();
        assert_eq!(
            crate::orchestrator::market_reference::received_order_event(&history[0]).as_ref(),
            Some(reference)
        );
        for key in [
            "transaction",
            "pruefidentifikator",
            "direction",
            "receiver",
            "sender",
        ] {
            let mut invalid = wire.clone();
            invalid["data"]["market_reference"][key] = serde_json::Value::Null;
            assert!(processd::msb_module::MsbWechselPayload::parse(&invalid).is_none());
        }
        assert_eq!(request.process_id.to_string(), process.to_string());
        assert_eq!(request.melo_id, MELO_ID);
    }
    // umbrella-handoff/SR-213. Both requests share the same MeLo, BGM and parties.
    let send = async |body: serde_json::Value| {
        dispatch_command(&state, Akteur::System, "wim.geraetewechsel.ablehnen", &body).await
    };
    let deadlines = async || {
        use mako_engine::deadline::DeadlineStore as _;
        let mut rows = Vec::new();
        for case in &cases {
            let stream = mako_engine::ids::StreamId::for_process(state.tenant_id, &case.3);
            let records = state
                .store
                .as_deadline_store()
                .for_stream(&stream)
                .await
                .unwrap();
            rows.push(
                records
                    .iter()
                    .map(|d| (d.label().to_owned(), d.due_at()))
                    .collect::<Vec<_>>(),
            );
        }
        rows
    };
    let before = deadlines().await;
    assert!(before.iter().all(|v| !v.is_empty()));
    let answer = serde_json::json!({"melo_id":MELO_ID,"antwortcode":"E17"});
    let Err(DispatchError::MarketReferenceMismatch {
        ambiguous: true,
        candidates,
    }) = send(answer.clone()).await
    else {
        panic!("location alone must return the open references");
    };
    assert_eq!(candidates.len(), 2);
    let app = super::handler::router(Arc::new(state.clone()));
    let post = async |url: &str, body: serde_json::Value| {
        use tower::ServiceExt as _;
        let request = axum::http::Request::post(url)
            .header("content-type", "application/json")
            .header("idempotency-key", "inquiry-selection")
            .body(axum::body::Body::from(body.to_string()))
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        let status = response.status().as_u16();
        let bytes = axum::body::to_bytes(response.into_body(), 65536)
            .await
            .unwrap();
        (
            status,
            serde_json::from_slice::<serde_json::Value>(&bytes).unwrap(),
        )
    };
    let command = |payload: &serde_json::Value| {
        serde_json::json!({
            "command":"wim.geraetewechsel.ablehnen","marktrolle":"MSB","payload":payload
        })
    };
    let (status, denied) = post("/api/v1/commands", command(&answer)).await;
    assert_eq!(status, 409, "{denied}");
    assert_eq!(denied["code"], "market_reference_ambiguous");
    let references = &denied["open_references"];
    assert_eq!(references[0]["transaction"], "INQUIRY-1");
    assert_eq!(references[1]["transaction"], "INQUIRY-2");
    let (status, probe) = post(
        "/api/v1/probe/wim.geraetewechsel.ablehnen",
        serde_json::json!({"marktrolle":"MSB","payload":answer}),
    )
    .await;
    assert_eq!(status, 200, "{probe}");
    assert_eq!(probe["urteil"], "abgelehnt");
    assert_eq!(probe["selection"]["code"], denied["code"]);
    assert_eq!(probe["selection"]["open_references"], *references);
    assert_eq!(probe["nachrichten"], serde_json::json!([]));
    let tool = crate::api::mcp_server::command_refusal(
        send(answer.clone()).await.expect_err("ambiguous request"),
    );
    assert_eq!(tool.is_error, Some(true));
    assert_eq!(tool.structured_content.unwrap(), probe["selection"]);
    assert_eq!(deadlines().await, before);
    let outbox_after = state.store.pending_now(100).await.unwrap();
    assert_eq!(
        outbox_after
            .iter()
            .filter(|o| o.message_type.as_ref() == "ProcessInitiated")
            .count(),
        2
    );
    assert!(
        !outbox_after
            .iter()
            .any(|o| o.message_type.as_ref() == "UTILMD")
    );
    let reference = candidates
        .iter()
        .find(|r| r.transaction.as_deref() == Some("INQUIRY-1"))
        .unwrap();
    assert_eq!(reference.document, "00055168");
    assert_eq!(reference.receiver.id, OWN_MP_ID);
    let mut addressed = answer.clone();
    addressed["market_reference"] = serde_json::json!(reference);
    for (field, value) in [
        ("process_id", serde_json::json!(cases[1].3)),
        (
            "process_id",
            serde_json::json!(mako_engine::ids::ProcessId::new()),
        ),
        ("market_referenc", serde_json::json!(reference)),
        ("market_reference", serde_json::Value::Null),
        ("antwort_code", serde_json::json!("E17")),
        ("stammdaten", serde_json::json!({})),
    ] {
        let mut invalid = addressed.clone();
        invalid[field] = value;
        assert!(send(invalid).await.is_err(), "{field}");
    }
    let mut wrong_document = addressed.clone();
    wrong_document["market_reference"]["document"] = "00001".into();
    assert!(matches!(
        send(wrong_document).await,
        Err(DispatchError::MarketReferenceMismatch {
            ambiguous: false,
            ..
        })
    ));
    assert_eq!(deadlines().await, before);
    let acknowledge = async |body: serde_json::Value| {
        dispatch_command(&state, Akteur::System, "wim.geraetewechsel.aperak", &body).await
    };
    let mut ack = serde_json::json!({"melo_id":MELO_ID,"positiv":true});
    assert!(matches!(
        acknowledge(ack.clone()).await,
        Err(DispatchError::MarketReferenceMismatch {
            ambiguous: true,
            ..
        })
    ));
    ack["market_reference"] = serde_json::json!(reference);
    acknowledge(ack.clone()).await.unwrap();
    assert!(acknowledge(ack).await.is_err());
    let (status, accepted) = post("/api/v1/commands", command(&addressed)).await;
    assert_eq!(status, 202, "{accepted}");
    assert_eq!(accepted["process_id"], cases[0].3.to_string());
    let (status, replay) = post("/api/v1/commands", command(&addressed)).await;
    assert_eq!(status, 202, "{replay}");
    assert_eq!(replay["process_id"], accepted["process_id"]);
    assert!(send(addressed).await.is_err());
    assert_eq!(deadlines().await[1], before[1]);
    let responses = state.store.pending_now(100).await.unwrap();
    let answers = responses
        .iter()
        .filter(|m| m.message_type.as_ref() == "UTILMD")
        .collect::<Vec<_>>();
    assert_eq!(answers.len(), 1);
    let output = crate::edifact_renderer::render_to_wire_bytes(answers[0], &state.parties).unwrap();
    let wire = String::from_utf8(output.bytes.to_vec()).unwrap();
    assert!(
        wire.contains("RFF+TN:INQUIRY-1'") && wire.contains("RFF+Z13:55170'"),
        "{wire}"
    );
}

/// GPKE Teil 2 chapters 2.4.2.3–5 step 8 uses the NB's first ÜZ and each actual Tranche.
#[tokio::test]
async fn generation_assignment_queues_each_frozen_incumbent_after_the_addressed_answer() {
    use crate::{as4_evidence::As4Evidence, ingest_dispatcher::IngestReceipt};
    use edi_energy::EdiEnergyMessage as _;
    use mako_gpke::generation_assignment::WORKFLOW_NAME;
    let mut nb = ersteinbau_party(OWN_MP_ID, "NB").await;
    let mut lfn = ersteinbau_party(PARTNER_MP_ID, "LF").await;
    lfn.store = nb.store.clone();
    lfn.tenant_id = nb.tenant_id;
    let prior = "9900204000001";
    let supply = serde_json::json!({"malo_id":"51238696781","nb_mp_id":OWN_MP_ID,"lieferstatus":"Beliefert","updated_at":"2026-10-01T00:00:00Z","version":1,"zuordnungen":[{"lf_mp_id":prior,"tranche_id":"51238696012","status":"Aktiv","prozent":"50","zuordnungsbeginn":"2025-01-01"},{"lf_mp_id":prior,"tranche_id":"51111111111","status":"Aktiv","prozent":"50","zuordnungsbeginn":"2025-01-01"}]});
    let (client, records, server) = serve_ersteinbau_supply(supply, PARTNER_MP_ID).await;
    nb.marktd_client = Some(client);
    let source = profile_skeleton(55_607, OWN_MP_ID, PARTNER_MP_ID);
    let (_, source) = source.split_once("UNH").unwrap();
    let (source, _) = source.split_once("UNZ").unwrap();
    let wire = format!("UNH{source}").replace("+ZW8'", "+ZW9'");
    let body = serde_json::json!({"nachricht":wire,"notice_reason":"ZG6"});
    let announce = "gpke.generation-assignment.announce";
    let result = dispatch_command(&nb, Akteur::System, announce, &body)
        .await
        .unwrap();
    let DispatchOutcome::Spawned { process_id } = result else {
        panic!("55607 opens the NB case")
    };
    assert!(
        matches!(dispatch_command(&nb,Akteur::System,announce,&body).await.unwrap(),DispatchOutcome::Dispatched{process_id:id} if id==process_id)
    );
    records.write().unwrap()["zuordnungen"] = serde_json::json!([]);
    let first = nb
        .store
        .pending_now(100)
        .await
        .unwrap()
        .into_iter()
        .find(|m| m.process_id == process_id && m.payload["pid"] == 55_607)
        .unwrap();
    let sent = crate::edifact_renderer::render_to_wire_bytes(&first, &nb.parties).unwrap();
    let sent = edi_energy::parse(&sent.bytes).unwrap();
    let ledger = As4Evidence::new((*nb.store).clone(), nb.tenant_id);
    let at = time::macros::datetime!(2026-10-01 09:00 UTC);
    let local = As4Evidence::local_receipt_key(first.message_id);
    let dispatcher = ingest(&lfn).with_mp_id_registry(lfn.parties.clone());
    let result = dispatcher
        .dispatch_with_receipt(
            &sent,
            mako_gpke::ankuendigung_zuordnung_lf::WORKFLOW_NAME,
            55_607,
            at,
            Some(IngestReceipt::Local(&local)),
        )
        .await
        .unwrap();
    assert!(matches!(result, IngestOutcome::Spawned { .. }));
    for _ in 0..2 {
        ledger
            .record_local_delivery(&first, process_id, 55_607, sent.message_ref(), OWN_MP_ID)
            .await
            .unwrap();
    }
    let reply = profile_skeleton(55_608, PARTNER_MP_ID, OWN_MP_ID)
        .replace("+ZW8'", "+ZW9'")
        .replace("X:E_0603", "A01:E_0604")
        .replace("RFF+TN:REF55608", "RFF+TN:VORGANG0001")
        .replace("CAV+ZV4:::1'", "CAV+ZV4:::11XBK-EEG------Q'");
    let inbound = ingest(&nb).with_mp_id_registry(nb.parties.clone());
    let wrong = edi_energy::parse(reply.replace("TN:VORGANG0001", "TN:OTHER").as_bytes()).unwrap();
    assert!(matches!(
        inbound.dispatch(&wrong, WORKFLOW_NAME, 55_608, at).await,
        Ok(IngestOutcome::Skipped { .. }) | Err(_)
    ));
    let msg = edi_energy::parse(reply.as_bytes()).unwrap();
    let result = inbound
        .dispatch(&msg, WORKFLOW_NAME, 55_608, at + time::Duration::minutes(1))
        .await
        .unwrap();
    assert!(
        matches!(result,IngestOutcome::Dispatched{process_id:id,..} if id==process_id),
        "{result:?}"
    );
    let out = nb.store.pending_now(100).await.unwrap();
    let mut ids = Vec::new();
    for notice in out
        .into_iter()
        .filter(|m| m.process_id == process_id && m.payload["pid"] == 55_037)
    {
        assert_eq!(notice.recipient.as_ref(), prior);
        let wire = crate::edifact_renderer::render_to_wire_bytes(&notice, &nb.parties).unwrap();
        let notice = edi_energy::parse(&wire.bytes).unwrap();
        assert!(
            notice
                .validate_on_date(time::macros::date!(2026 - 10 - 01))
                .unwrap()
                .sending_refusals()
                .next()
                .is_none()
        );
        let edi_energy::AnyMessage::Utilmd(u) = notice else {
            panic!("expected UTILMD");
        };
        let tx = &u.transactions()[0];
        assert_eq!(tx.date("93"), Some("202609302200+00"));
        ids.push(tx.tranche().unwrap().to_string());
    }
    ids.sort();
    assert_eq!(ids, ["51111111111", "51238696012"]);
    server.abort();
}

#[tokio::test]
async fn generation_assignment_silence_reaches_the_original_supplier_case_without_a_second_answer()
{
    use mako_engine::{deadline::DeadlineStore as _, event_store::EventStore as _};
    let lf = ersteinbau_party(PARTNER_MP_ID, "LF").await;
    let receiver = ingest(&lf).with_mp_id_registry(lf.parties.clone());
    let wf = mako_gpke::ankuendigung_zuordnung_lf::WORKFLOW_NAME;
    let opening = profile_skeleton(55_607, OWN_MP_ID, PARTNER_MP_ID).replace("+ZW8'", "+ZW9'");
    let at = time::macros::datetime!(2026-10-01 09:00 UTC);
    let IngestOutcome::Spawned { process_id, .. } = receiver
        .dispatch(
            &edi_energy::parse(opening.as_bytes()).unwrap(),
            wf,
            55_607,
            at,
        )
        .await
        .unwrap()
    else {
        panic!("opening starts a new LFN Vorgang");
    };
    let stream = mako_engine::ids::StreamId::for_process(lf.tenant_id, &process_id);
    let deadlines = lf
        .store
        .as_deadline_store()
        .for_stream(&stream)
        .await
        .unwrap();
    let business = deadlines
        .iter()
        .find(|d| d.label() == mako_gpke::ANKUENDIGUNG_ZUORDNUNG_ANTWORT_WINDOW_LABEL)
        .unwrap();
    assert_eq!(
        business.due_at(),
        time::macros::datetime!(2026-10-02 13:00 UTC),
        "DTM+92 is the day of the opening receipt"
    );
    let step = opening
        .replace("UNH+1+", "UNH+2+")
        .replace("BGM+E01+DOK55607", "BGM+Z89+END55607")
        .replace("IDE+24+VORGANG0001", "IDE+24+ASSIGNED")
        .replace("RFF+Z13:55607'", "RFF+Z13:55607'RFF+TN:VORGANG0001'")
        .replace("UNT+23+1", "UNT+24+2");
    assert!(
        receiver
            .dispatch(
                &edi_energy::parse(step.as_bytes()).unwrap(),
                wf,
                55_607,
                business.due_at() - time::Duration::seconds(1)
            )
            .await
            .is_err()
    );
    let at = business.due_at() + time::Duration::minutes(1);
    let other = step.replace("TN:VORGANG0001", "TN:FOREIGN");
    assert!(matches!(
        receiver
            .dispatch(
                &edi_energy::parse(other.as_bytes()).unwrap(),
                wf,
                55_607,
                at
            )
            .await,
        Ok(IngestOutcome::Skipped { .. }) | Err(_)
    ));
    let result = receiver
        .dispatch(&edi_energy::parse(step.as_bytes()).unwrap(), wf, 55_607, at)
        .await
        .unwrap();
    assert!(
        matches!(result,IngestOutcome::Dispatched{process_id:id,..} if id==process_id),
        "{result:?}"
    );
    let history = lf.store.load(&stream).await.unwrap();
    assert!(
        history
            .iter()
            .any(|e| e.event_type.as_ref() == "GenerationSupplierAssignmentReceived")
    );
    assert_eq!(
        lf.store
            .as_deadline_store()
            .for_stream(&stream)
            .await
            .unwrap()
            .iter()
            .filter(|d| d.label() == mako_gpke::ANKUENDIGUNG_ZUORDNUNG_ANTWORT_WINDOW_LABEL)
            .count(),
        1
    );
    assert!(outbox(&lf, "UTILMD").await.is_empty());
}

#[tokio::test]
async fn generation_assignment_answers_the_selected_tranche_with_its_own_tree() {
    use edi_energy::EdiEnergyMessage as _;
    let lf = ersteinbau_party(PARTNER_MP_ID, "LF").await;
    let receiver = ingest(&lf).with_mp_id_registry(lf.parties.clone());
    let wf = mako_gpke::ankuendigung_zuordnung_lf::WORKFLOW_NAME;
    let mut ids = Vec::new();
    for (tranche, reference) in [("51238696012", "TRANCHE1"), ("51111111111", "TRANCHE2")] {
        let wire = profile_skeleton(55_607, OWN_MP_ID, PARTNER_MP_ID)
            .replace("VORGANG0001", reference)
            .replace("+ZW8'", "+ZX1+E03'")
            .replace("STS+7", "DTM+93:202611302300?+00:303'STS+7")
            .replace("LOC+Z17", &format!("LOC+Z21+{tranche}'LOC+Z17"))
            .replace("SEQ+ZF3", "SEQ+Z15'QTY+11:50:P1'CCI+Z37++ZD1'SEQ+ZF3")
            .replace("UNT+23", "UNT+28");
        let msg = edi_energy::parse(wire.as_bytes()).unwrap();
        let IngestOutcome::Spawned { process_id, .. } = receiver
            .dispatch(
                &msg,
                wf,
                55_607,
                time::macros::datetime!(2026-10-01 09:00 UTC),
            )
            .await
            .unwrap()
        else {
            panic!("each tranche has a separate process");
        };
        ids.push(process_id);
    }
    assert_ne!(ids[0], ids[1]);
    let command = "gpke.zuordnung-lf.ablehnen";
    let mut body = serde_json::json!({"malo_id":"51238696781", "antwort_code":"A99", "bemerkung":"Messkonzept unzutreffend"});
    let refusal = dispatch_command(&lf, Akteur::System, command, &body)
        .await
        .expect_err("a MaLo with two open tranches is ambiguous");
    let DispatchError::AmbiguousProcess { candidates, .. } = &refusal else {
        panic!("expected ambiguous_process, got {refusal:?}");
    };
    let mut named = candidates.clone();
    named.sort_unstable();
    let mut expected = ids.clone();
    expected.sort_unstable();
    assert_eq!(named, expected, "the refusal names every open tranche");
    let tool = crate::api::mcp_server::command_refusal(refusal);
    let content = tool.structured_content.expect("structured refusal");
    assert_eq!(content["code"], "ambiguous_process");
    assert_eq!(content["candidates"].as_array().map(Vec::len), Some(2));
    body["process_id"] = serde_json::json!(ids[1]);
    body["antwort_codeliste"] = serde_json::json!("E_0604");
    assert!(
        dispatch_command(&lf, Akteur::System, command, &body)
            .await
            .is_err()
    );
    body.as_object_mut().unwrap().remove("antwort_codeliste");
    assert!(
        dispatch_command(&lf, Akteur::System, "gpke.zuordnung-lf.bestaetigen", &body)
            .await
            .is_err()
    );
    dispatch_command(&lf, Akteur::System, command, &body)
        .await
        .unwrap();
    let pending = lf.store.pending_now(100).await.unwrap();
    let answer = pending.iter().find(|m| m.payload["pid"] == 55_609).unwrap();
    assert_eq!(answer.process_id, ids[1]);
    let wire = crate::edifact_renderer::render_to_wire_bytes(answer, &lf.parties).unwrap();
    let msg = edi_energy::parse(&wire.bytes).unwrap();
    let issues = msg
        .validate_on_date(time::macros::date!(2026 - 10 - 01))
        .unwrap();
    assert!(issues.sending_refusals().next().is_none(), "{issues:?}");
    let edi_energy::AnyMessage::Utilmd(u) = msg else {
        unreachable!()
    };
    let tx = &u.transactions()[0];
    assert_eq!(tx.antwort().unwrap().codeliste.as_deref(), Some("E_0606"));
    assert!(
        std::str::from_utf8(&wire.bytes)
            .unwrap()
            .contains("RFF+TN:TRANCHE2'")
    );
    let approval = serde_json::json!({"malo_id":"51238696781", "process_id":ids[0], "antwort_code":"A01", "bilanzkreis":"11XBK-EEG------Q"});
    dispatch_command(
        &lf,
        Akteur::System,
        "gpke.zuordnung-lf.bestaetigen",
        &approval,
    )
    .await
    .unwrap();
    let pending = lf.store.pending_now(100).await.unwrap();
    let answer = pending.iter().find(|m| m.payload["pid"] == 55_608).unwrap();
    let wire = crate::edifact_renderer::render_to_wire_bytes(answer, &lf.parties).unwrap();
    let msg = edi_energy::parse(&wire.bytes).unwrap();
    let issues = msg
        .validate_on_date(time::macros::date!(2026 - 10 - 01))
        .unwrap();
    assert!(issues.sending_refusals().next().is_none(), "{issues:?}");
    let edi_energy::AnyMessage::Utilmd(u) = msg else {
        unreachable!()
    };
    let tx = &u.transactions()[0];
    assert_eq!(tx.date("93"), Some("202611302300+00"));
    assert_eq!(
        tx.transaktionsgrund().unwrap().befristet.as_deref(),
        Some("E03")
    );
}

/// fristen-and-deadlines/SR-030. The 55007's real market receipt selects the next WT.
#[tokio::test]
async fn supplier_termination_waits_for_the_original_handoff_and_the_five_oclock_bound() {
    use crate::orchestrator::deadline_dispatch::{Fired, dispatch_deadline, production_drivers};
    use crate::{as4_evidence::As4Evidence, ingest_dispatcher::IngestReceipt};
    use edi_energy::EdiEnergyMessage as _;
    use mako_engine::deadline::{Deadline, DeadlineStore as _};
    use mako_fristen::{HolidayCalendar::BdewMaKo, add_werktage, berlin_at, berlin_date};
    use mako_gpke::nb_lieferende::{BEENDIGUNG_SPAETESTENS_LABEL, LF_ANTWORT_WINDOW_LABEL};
    let nb = ersteinbau_party(OWN_MP_ID, "NB").await;
    let mut lf = ersteinbau_party(PARTNER_MP_ID, "LF").await;
    lf.store = nb.store.clone();
    lf.tenant_id = nb.tenant_id;
    let body = serde_json::json!({"malo_id":"51238696012","lf_mp_id":PARTNER_MP_ID,"zuordnungsende":"2027-01-31","transaktionsgrund":"ZQ7","transaktionsgrund_ergaenzung":"ZW4"});
    let DispatchOutcome::Spawned { process_id } =
        dispatch_command(&nb, Akteur::System, "gpke.nb-lieferende.ankuendigen", &body)
            .await
            .unwrap()
    else {
        unreachable!()
    };
    let e02 = nb
        .store
        .pending_now(100)
        .await
        .unwrap()
        .into_iter()
        .find(|msg| msg.process_id == process_id && msg.payload["document_code"] == "E02")
        .unwrap();
    let timers = nb.store.as_deadline_store();
    assert!(timers.for_stream(&e02.stream_id).await.unwrap().is_empty());
    let msg = crate::edifact_renderer::render_to_wire_bytes(&e02, &nb.parties).unwrap();
    let msg = edi_energy::parse(&msg.bytes).unwrap();
    let arrival = add_werktage(berlin_date(e02.created_at), 2, BdewMaKo);
    let at = berlin_at(arrival, time::macros::time!(00:01));
    let local = As4Evidence::local_receipt_key(e02.message_id);
    let receiver = ingest(&lf).with_mp_id_registry(lf.parties.clone());
    receiver
        .dispatch_with_receipt(
            &msg,
            "gpke-lf-abmeldung",
            55_007,
            at,
            Some(IngestReceipt::Local(&local)),
        )
        .await
        .unwrap();
    let ledger = As4Evidence::new((*nb.store).clone(), nb.tenant_id);
    assert!(
        ledger
            .record_local_delivery(&e02, process_id, 55_007, "UNRELATED", OWN_MP_ID)
            .await
            .is_err()
    );
    for _ in 0..2 {
        ledger
            .record_local_delivery(&e02, process_id, 55_007, msg.message_ref(), OWN_MP_ID)
            .await
            .unwrap();
    }
    let mut saved = timers.for_stream(&e02.stream_id).await.unwrap();
    saved.sort_by_key(Deadline::due_at);
    let [early, late] = &saved[..] else {
        panic!("both and only the original bounds are registered")
    };
    let next = add_werktage(arrival, 1, BdewMaKo);
    assert_eq!(
        (early.label(), early.due_at()),
        (
            LF_ANTWORT_WINDOW_LABEL,
            berlin_at(next, time::macros::time!(05:00))
        )
    );
    assert_eq!(
        (late.label(), late.due_at()),
        (
            BEENDIGUNG_SPAETESTENS_LABEL,
            berlin_at(next, time::macros::time!(06:00))
        )
    );
    let fire = |when| {
        dispatch_deadline(
            production_drivers(),
            Deadline::new(
                early.stream_id().clone(),
                early.process_id(),
                early.tenant_id(),
                early.workflow_id().clone(),
                early.label(),
                when,
            ),
            nb.store.clone(),
            nb.store.as_snapshot_store(),
            0,
        )
    };
    assert_eq!(
        fire(early.due_at() - time::Duration::seconds(1))
            .await
            .unwrap(),
        Fired::Closed
    );
    assert_eq!(
        fire(early.due_at() + time::Duration::minutes(20))
            .await
            .unwrap(),
        Fired::Acted
    );
    assert_eq!(
        fire(late.due_at() + time::Duration::minutes(1))
            .await
            .unwrap(),
        Fired::Closed
    );
    let pending = nb.store.pending_now(100).await.unwrap();
    assert_eq!(
        pending
            .iter()
            .filter(|m| m.process_id == process_id && m.payload["document_code"] == "Z90")
            .count(),
        1
    );
}

#[tokio::test]
async fn two_msb_registrations_at_one_melo_have_independent_business_answers() {
    let state = ersteinbau_party(OWN_MP_ID, "NB").await;
    let receiver = ingest(&state).with_mp_id_registry(state.parties.clone());
    let source = include_str!(
        "../../../../../crates/edi-energy/tests/fixtures/utilmd/valid/beispiel_55042_anmeldung_msb.edi"
    );
    let at = time::macros::datetime!(2026-09-10 10:00 UTC);
    for transaction in ["ANMELDUNG-A", "ANMELDUNG-B"] {
        let wire = source.replace("VORGANG0001", transaction);
        let msg = edi_energy::parse(wire.as_bytes()).unwrap();
        let outcome = receiver
            .dispatch(&msg, mako_wim::WORKFLOW_NAME, 55042, at)
            .await
            .unwrap();
        assert!(
            matches!(outcome, IngestOutcome::Spawned { .. }),
            "{outcome:?}"
        );
    }
    let mut body = serde_json::json!({"melo_id":"DE00056266802AO6G56M11SN51G21M24S"});
    let Err(error) = find_occupying_process::<WimDeviceChangeWorkflow>(
        &state,
        body["melo_id"].as_str().unwrap(),
        mako_wim::WORKFLOW_NAME,
    )
    .await
    else {
        panic!("two live registrations cannot identify one duplicate")
    };
    let DispatchError::AmbiguousProcess { candidates, .. } = &error else {
        panic!("expected ambiguous_process, got {error:?}");
    };
    assert_eq!(candidates.len(), 2, "both live registrations are named");
    let refusal_candidates = serde_json::json!(candidates);
    let refusal = crate::api::mcp_server::command_refusal(error);
    assert_eq!(
        refusal.structured_content.unwrap(),
        serde_json::json!({
            "code": "ambiguous_process",
            "candidates": refusal_candidates,
            "business_key": body["melo_id"],
        })
    );
    let confirm = async |body: &serde_json::Value| {
        dispatch_command(
            &state,
            Akteur::System,
            "wim.geraetewechsel.bestaetigen",
            body,
        )
        .await
    };
    let Err(DispatchError::MarketReferenceMismatch {
        ambiguous: true,
        candidates,
    }) = confirm(&body).await
    else {
        panic!("both registrations need an answer")
    };
    assert_eq!(candidates.len(), 2);
    body["stammdaten"] = serde_json::json!(super::stammdaten_fixture::stammdaten_aus(
        include_str!(
            "../../../../../crates/edi-energy/tests/fixtures/utilmd/valid/beispiel_55043_bestaetigung_anmeldung_msb.edi"
        )
    ));
    for candidate in candidates {
        body["market_reference"] = serde_json::json!(candidate);
        confirm(&body).await.unwrap();
        assert!(confirm(&body).await.is_err());
    }
}
