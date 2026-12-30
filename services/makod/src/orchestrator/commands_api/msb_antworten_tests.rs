//! The MSB's answers to the ORDERS it receives, posted as commands.
//!
//! Each test seeds the received ORDERS as the ingest arm records it, posts the
//! answer command and reads the outbox: the door renders the answer and holds
//! it to its AHB profile before it writes, so an answer that reaches the outbox
//! is one the pre-send gate passes.

use std::sync::Arc;

use mako_engine::ids::TenantId;
use mako_engine::outbox::OutboxStore as _;

use super::*;

const MSB_MP_ID: &str = "9900555000005";
const NB_MP_ID: &str = "9900357000004";
const LF_MP_ID: &str = "9900077000006";
const MALO_ID: &str = "51238696012";

async fn state_for(own: &str, roles: &[&str]) -> CommandsApiState {
    let store = mako_engine::store_slatedb::SlateDbStore::open_in_memory()
        .await
        .expect("open in-memory SlateDB");
    CommandsApiState {
        tenant_id: TenantId::from_tenant(own),
        tenant: "stadtwerke-test".to_owned(),
        parties: Arc::new(
            crate::party_registry::MpIdRegistry::from_config(&[crate::config::PartyConfig {
                mp_id: own.to_owned(),
                roles: vec![roles[0].to_owned()],
                primary: true,
                agency: None,
                as4: None,
            }])
            .unwrap(),
        ),
        configured_marktrollen: roles.iter().map(|r| (*r).to_owned()).collect(),
        max_body_bytes: 1_048_576,
        snapshot_interval: 100,
        cedar: Arc::new(CedarAuthorizer::unauthenticated().expect("infallible")),
        snapshot_store: store.as_snapshot_store(),
        malo_cache: Arc::new(SlateDbMaloCache::new(
            store.clone(),
            TenantId::from_tenant(own),
        )),
        maloid_result_cache: MaloIdentResultCache::new(store.clone()),
        store: Arc::new(store),
        marktd_client: None,
    }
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

/// Render every queued `message_type` entry as `state`'s deployment sends it
/// and hold it to the pre-send gate.
async fn assert_queued_sendable(state: &CommandsApiState, message_type: &str) {
    let queued = state.store.pending_now(1_000).await.expect("read outbox");
    for entry in queued
        .iter()
        .filter(|m| m.message_type.as_ref() == message_type)
    {
        let rendered =
            crate::orchestrator::edifact_renderer::render_to_wire_bytes(entry, &state.parties)
                .unwrap_or_else(|e| panic!("{message_type} renders: {e}"));
        crate::orchestrator::edifact_renderer::assert_sendable(&String::from_utf8_lossy(
            &rendered.bytes,
        ));
    }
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

// ── Anfrage Sperrung Strom (17116 → 19118 / 19119) ────────────────────────────

async fn seed_anfrage_sperrung_strom(state: &CommandsApiState) {
    seed_blocking_order(state, "SPERR-4711").await;
}

async fn seed_blocking_order(state: &CommandsApiState, document: &str) {
    use mako_gpke::sperrung_msb::{
        AnfrageSperrung, GpkeSperrungMsbWorkflow, SperrungMsbCommand, WORKFLOW_NAME,
    };
    seed::<GpkeSperrungMsbWorkflow>(
        state,
        WORKFLOW_NAME,
        SperrungMsbCommand::ReceiveAnfrage {
            pid: Pruefidentifikator::const_new(17116),
            anfrage: AnfrageSperrung {
                content_digest: "test-order".into(),
                netzbetreiber: MarktpartnerCode::new(NB_MP_ID),
                msb: MarktpartnerCode::new(MSB_MP_ID),
                malo: MaLo::new(MALO_ID),
                dokumentennummer: document.to_owned(),
                message_ref: MessageRef::new("UNH-17116"),
            },
            validation_passed: true,
            validation_errors: vec![],
        },
        MALO_ID,
    )
    .await;
}

/// A Zustimmung of `E_0488` leaves an ORDRSP 19118 that passes its profile and
/// ends the MSB's process before its 3-WT window.
#[tokio::test]
async fn the_msb_answers_an_anfrage_sperrung_with_19118() {
    let state = state_for(MSB_MP_ID, &["MSB"]).await;
    seed_anfrage_sperrung_strom(&state).await;
    dispatch_command(
        &state,
        mako_engine::envelope::Akteur::System,
        mako_markt::commands::GPKE_ANFRAGE_SPERRUNG_BEANTWORTEN,
        &serde_json::json!({ "malo_id": MALO_ID, "antwortcode": "A05" }),
    )
    .await
    .expect("the MSB answers the 17116");
    let ordrsp = outbox(&state, "ORDRSP").await;
    assert_eq!(ordrsp.len(), 1, "{ordrsp:?}");
    let (recipient, p) = &ordrsp[0];
    assert_eq!(recipient, NB_MP_ID);
    assert_eq!(p["pid"], 19_118);
    assert_eq!(p["order_reference"], "SPERR-4711");
    assert_eq!(p["antwort_codeliste"], "E_0488");
    let current = current_state::<mako_gpke::GpkeSperrungMsbWorkflow>(
        &state,
        MALO_ID,
        mako_gpke::sperrung_msb::WORKFLOW_NAME,
    )
    .await
    .expect("the process");
    assert!(current.is_terminal(), "{current:?}");
}

#[tokio::test]
async fn a_blocking_answer_selects_one_open_addressed_order() {
    let state = state_for(MSB_MP_ID, &["MSB"]).await;
    let key = mako_markt::commands::GPKE_ANFRAGE_SPERRUNG_BEANTWORTEN;
    let answer = |reference: Option<serde_json::Value>| {
        let mut body = serde_json::json!({"malo_id":MALO_ID, "antwortcode":"A05"});
        if let Some(reference) = reference {
            body["market_reference"] = reference;
        }
        body
    };
    let send = async |body: serde_json::Value| {
        dispatch_command(&state, mako_engine::envelope::Akteur::System, key, &body).await
    };
    assert!(
        matches!(send(answer(None)).await, Err(DispatchError::MarketReferenceMismatch { ambiguous:false, candidates }) if candidates.is_empty())
    );
    seed_blocking_order(&state, "DOC-A").await;
    let other = "51238696020";
    super::seed_stale_alias(&state, MALO_ID, other, 1).await;
    let mut wrong = answer(None);
    wrong["malo_id"] = other.into();
    assert!(
        matches!(send(wrong).await, Err(DispatchError::MarketReferenceMismatch { ambiguous:false, candidates }) if candidates.is_empty())
    );
    seed_blocking_order(&state, "DOC-B").await;
    let Err(DispatchError::MarketReferenceMismatch {
        ambiguous: true,
        candidates,
    }) = send(answer(None)).await
    else {
        panic!("two open orders must be disambiguated")
    };
    assert_eq!(candidates.len(), 2);
    let selected = candidates
        .into_iter()
        .find(|r| r.document == "DOC-B")
        .unwrap();
    let wire = serde_json::to_value(&selected).unwrap();
    assert!(wire.get("transaction").is_none());
    for (field, wrong) in [
        ("/receiver/id", NB_MP_ID),
        ("/sender/id", MSB_MP_ID),
        ("/direction", "outbound"),
        ("/document", "UNKNOWN"),
    ] {
        let mut wrong_ref = wire.clone();
        *wrong_ref.pointer_mut(field).unwrap() = wrong.into();
        assert!(matches!(
            send(answer(Some(wrong_ref))).await,
            Err(DispatchError::MarketReferenceMismatch {
                ambiguous: false,
                ..
            })
        ));
    }
    assert!(outbox(&state, "ORDRSP").await.is_empty());
    send(answer(Some(wire.clone()))).await.unwrap();
    assert_eq!(
        outbox(&state, "ORDRSP").await[0].1["order_reference"],
        "DOC-B"
    );
    assert!(matches!(
        send(answer(Some(wire))).await,
        Err(DispatchError::MarketReferenceMismatch {
            ambiguous: false,
            ..
        })
    ));
    assert!(matches!(
        send(answer(Some(serde_json::Value::Null))).await,
        Err(DispatchError::InvalidPayload(_))
    ));
    assert_eq!(outbox(&state, "ORDRSP").await.len(), 1);
    send(answer(None)).await.unwrap();
    assert_eq!(outbox(&state, "ORDRSP").await.len(), 2);
}

/// An Ablehnung rides 19119 with the problem named; without it the door
/// refuses and writes nothing.
#[tokio::test]
async fn an_ablehnung_names_the_problem_or_is_refused() {
    let state = state_for(MSB_MP_ID, &["MSB"]).await;
    seed_anfrage_sperrung_strom(&state).await;
    let ohne = dispatch_command(
        &state,
        mako_engine::envelope::Akteur::System,
        mako_markt::commands::GPKE_ANFRAGE_SPERRUNG_BEANTWORTEN,
        &serde_json::json!({ "malo_id": MALO_ID, "antwortcode": "A03" }),
    )
    .await;
    assert!(ohne.is_err(), "{ohne:?}");
    assert!(outbox(&state, "ORDRSP").await.is_empty());
    dispatch_command(
        &state,
        mako_engine::envelope::Akteur::System,
        mako_markt::commands::GPKE_ANFRAGE_SPERRUNG_BEANTWORTEN,
        &serde_json::json!({
            "malo_id": MALO_ID,
            "antwortcode": "A03",
            "freitext": "Zähler nicht zugänglich",
        }),
    )
    .await
    .expect("the MSB refuses the 17116");
    let ordrsp = outbox(&state, "ORDRSP").await;
    assert_eq!(ordrsp[0].1["pid"], 19_119);
}

/// A body field the door does not declare is refused.
#[tokio::test]
async fn an_unknown_field_is_refused() {
    let state = state_for(MSB_MP_ID, &["MSB"]).await;
    seed_anfrage_sperrung_strom(&state).await;
    let err = dispatch_command(
        &state,
        mako_engine::envelope::Akteur::System,
        mako_markt::commands::GPKE_ANFRAGE_SPERRUNG_BEANTWORTEN,
        &serde_json::json!({ "malo_id": MALO_ID, "antwortcode": "A05", "pid": 19118 }),
    )
    .await;
    assert!(err.is_err());
}

// ── Anfrage Sperrung Gas (17116 → 19118 / 19119, `E_1001`) ────────────────────

const GMSB_MP_ID: &str = "9807317000007";
const GNB_MP_ID: &str = "9870012345678";

/// The gMSB's answer names `E_1001` and passes the Gas column of ORDRSP AHB
/// 1.1b Kap. 4.3.1 (`[493]`).
#[tokio::test]
async fn the_gmsb_answers_an_anfrage_sperrung_out_of_e_1001() {
    use mako_geli_gas::sperrung_msb::{
        AnfrageSperrungGas, GeliGasSperrungMsbWorkflow, SperrungMsbGasCommand, WORKFLOW_NAME,
    };
    let state = state_for(GMSB_MP_ID, &["GMSB"]).await;
    seed::<GeliGasSperrungMsbWorkflow>(
        &state,
        WORKFLOW_NAME,
        SperrungMsbGasCommand::ReceiveAnfrage {
            pid: Pruefidentifikator::const_new(17116),
            anfrage: AnfrageSperrungGas {
                content_digest: "test-order".into(),
                netzbetreiber: MarktpartnerCode::new(GNB_MP_ID),
                msb: MarktpartnerCode::new(GMSB_MP_ID),
                malo: MaLo::new(MALO_ID),
                dokumentennummer: "SPERR-GAS-1".to_owned(),
                message_ref: MessageRef::new("UNH-17116"),
            },
            validation_passed: true,
            validation_errors: vec![],
        },
        MALO_ID,
    )
    .await;
    dispatch_command(
        &state,
        mako_engine::envelope::Akteur::System,
        mako_markt::commands::GELI_ANFRAGE_SPERRUNG_BEANTWORTEN,
        &serde_json::json!({
            "malo_id": MALO_ID,
            "antwortcode": "A02",
            "freitext": "Verhinderungsgrund an der Marktlokation angezeigt",
        }),
    )
    .await
    .expect("the gMSB refuses the 17116");
    let ordrsp = outbox(&state, "ORDRSP").await;
    assert_eq!(ordrsp.len(), 1, "{ordrsp:?}");
    assert_eq!(ordrsp[0].0, GNB_MP_ID);
    assert_eq!(ordrsp[0].1["pid"], 19_119);
    assert_eq!(ordrsp[0].1["antwort_codeliste"], "E_1001");
}

#[tokio::test]
async fn weiterverpflichtung_answers_only_the_addressed_order_on_the_melo() {
    use crate::ingest_dispatcher::{EdifactIngestDispatcher, IngestOutcome};
    use edi_energy::EdiEnergyMessage as _;
    use mako_engine::deadline::DeadlineStore as _;
    use mako_engine::event_store::EventStore as _;
    use mako_engine::process::{Process, RunOptions};
    use mako_wim::weiterverpflichtung::{AUFTRAG_PID, WORKFLOW_NAME};
    for (msb, nb, configured_role, timestamp, approval_list, refusal_list) in [
        (
            MSB_MP_ID,
            NB_MP_ID,
            "MSB",
            "202611302300",
            "S_0061",
            "S_0062",
        ),
        (
            GMSB_MP_ID,
            GNB_MP_ID,
            "GMSB",
            "202612010500",
            "G_0072",
            "G_0073",
        ),
    ] {
        let state = state_for(msb, &[configured_role]).await;
        let dispatcher = EdifactIngestDispatcher::new(
            state.store.clone(),
            state.snapshot_store.clone(),
            100,
            state.tenant_id,
        )
        .with_mp_id_registry(state.parties.clone());
        let first_receipt = time::macros::datetime!(2026-10-02 09:00 UTC);
        let second_receipt = time::macros::datetime!(2026-10-06 09:00 UTC);
        let ingest = async |wire: String, received_at| {
            let msg = edi_energy::parse(wire.as_bytes()).unwrap();
            dispatcher
                .dispatch(&msg, WORKFLOW_NAME, AUFTRAG_PID, received_at)
                .await
        };
        let wire = skeleton_wire(AUFTRAG_PID, nb, msb);
        let at = wire.find("LOC+172+").unwrap() + "LOC+172+".len();
        let end = at + wire[at..].find([':', '\'', '+']).unwrap();
        let wire = format!("{}{MELO_ID}{}", &wire[..at], &wire[end..]);
        let start = wire.find("DTM+Z02:").unwrap();
        let end = start + wire[start..].find('\'').unwrap();
        let wire = format!(
            "{}DTM+Z02:{timestamp}?+00:303{}",
            &wire[..start],
            &wire[end..]
        );
        let wrong_group = edi_energy::parse(wire.replace("NAD+DP'", "NAD+SU'").as_bytes()).unwrap();
        let Err(err) =
            crate::adapters::wim_weiterverpflichtung_registry(mako_engine::types::Sparte::Strom)
                .dispatch(
                    &wrong_group,
                    &crate::ingest_dispatcher::detect_format_version(&wrong_group),
                )
        else {
            panic!("the Meldepunkt must be in the delivery address");
        };
        assert!(err.to_string().contains("NAD+DP"), "{err}");
        let first = ingest(wire.clone(), first_receipt).await.unwrap();
        let IngestOutcome::Spawned {
            process_id: first, ..
        } = first
        else {
            panic!("{first:?}")
        };
        let second = ingest(wire.replace("DOK17002", "DOC-B"), second_receipt)
            .await
            .unwrap();
        let IngestOutcome::Spawned {
            process_id: second, ..
        } = second
        else {
            panic!("{second:?}");
        };
        let msg = edi_energy::parse(wire.as_bytes()).unwrap();
        let trailer = wire.split('\'').find(|s| s.starts_with("UNT+")).unwrap();
        let count = trailer.split('+').nth(1).unwrap();
        let retry = wire
            .replace(&format!("UNH+{}+", msg.message_ref()), "UNH+RETRY+")
            .replace(trailer, &format!("UNT+{count}+RETRY"));
        let history = async || {
            state
                .store
                .load(&mako_engine::ids::StreamId::for_process(
                    state.tenant_id,
                    &first,
                ))
                .await
                .unwrap()
        };
        let original =
            crate::orchestrator::market_reference::received_order_event(&history().await[0])
                .expect("the original 17002");
        assert_eq!(original.document, "DOK17002");
        let send = async |body: serde_json::Value| {
            dispatch_command(
                &state,
                mako_engine::envelope::Akteur::System,
                "wim.weiterverpflichtung.beantworten",
                &body,
            )
            .await
        };
        let mut body = serde_json::json!({"melo_id": MELO_ID, "antwortcode":"Z13"});
        assert!(
            matches!(send(body.clone()).await, Err(DispatchError::MarketReferenceMismatch { ambiguous: true, candidates }) if candidates.len() == 2)
        );
        let mut wrong = serde_json::to_value(&original).unwrap();
        wrong["receiver"]["id"] = nb.into();
        body["market_reference"] = wrong;
        assert!(matches!(
            send(body.clone()).await,
            Err(DispatchError::MarketReferenceMismatch {
                ambiguous: false,
                ..
            })
        ));
        body["market_reference"] = serde_json::to_value(&original).unwrap();
        assert!(in_rolle("NB", send(body.clone())).await.is_err());
        assert!(outbox(&state, "ORDRSP").await.is_empty());
        let mut invalid = body.clone();
        invalid["abweichender_termin"] = "2026-12-01".into();
        assert!(matches!(
            send(invalid).await,
            Err(e) if e.refused_payload().is_some()
        ));
        send(body.clone()).await.unwrap();
        assert!(
            matches!(ingest(retry, second_receipt).await.unwrap(), IngestOutcome::Dispatched { process_id, .. } if process_id == first)
        );
        assert!(
            ingest(
                wire.replace(MELO_ID, "DE0004096999000000000000000000009"),
                second_receipt
            )
            .await
            .is_err()
        );
        let order_window = async |id, received_at| {
            let stream = mako_engine::ids::StreamId::for_process(state.tenant_id, &id);
            let deadlines = state
                .store
                .as_deadline_store()
                .for_stream(&stream)
                .await
                .unwrap();
            let mut matching = deadlines
                .into_iter()
                .filter(|d| d.label() == mako_wim::WEITERVERPFLICHTUNG_ANTWORT_WINDOW_LABEL);
            let due = matching.next().unwrap();
            assert!(matching.next().is_none());
            assert_eq!(
                due.due_at(),
                mako_fristen::antwort::antwort_deadline(AUFTRAG_PID, received_at).unwrap()
            );
            let identity = mako_engine::ids::ProcessIdentity::new(
                id,
                state.tenant_id,
                due.workflow_id().clone(),
            );
            (
                Process::<mako_wim::WimWeiterverpflichtungWorkflow, _>::from_identity(
                    state.store.clone(),
                    identity,
                ),
                due,
            )
        };
        let (answered, first_deadline) = order_window(first, first_receipt).await;
        let (open, second_deadline) = order_window(second, second_receipt).await;
        assert!(first_deadline.due_at() < second_deadline.due_at());
        assert!(matches!(
            answered
                .run_timeout(&second_deadline, RunOptions::system())
                .await,
            Err(mako_engine::error::EngineError::DeadlineOwnerMismatch)
        ));
        assert!(
            answered
                .run_timeout(&first_deadline, RunOptions::system())
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            open.run_timeout(&second_deadline, RunOptions::system())
                .await
                .unwrap()
                .is_some()
        );
        assert!(matches!(
            open.state().await.unwrap(),
            mako_wim::WeiterverpflichtungState::FristAbgelaufen { .. }
        ));
        assert!(matches!(
            answered.state().await.unwrap(),
            mako_wim::WeiterverpflichtungState::Beantwortet(_)
        ));
        let history = history().await;
        assert_eq!(
            crate::orchestrator::market_reference::received_order_event(&history[1]),
            Some(original)
        );
        assert!(matches!(
            send(body.clone()).await,
            Err(DispatchError::MarketReferenceMismatch {
                ambiguous: false,
                ..
            })
        ));
        body.as_object_mut().unwrap().remove("market_reference");
        body.as_object_mut().unwrap().remove("antwortcode");
        body["bestaetigtes_zuordnungsende"] = "2026-10-01".into();
        body["abmeldegrund"] = "vertragsende".into();
        body["bereits_ausgeschoepft"] = true.into();
        send(body.clone()).await.unwrap();
        let mut answers: Vec<_> = outbox(&state, "ORDRSP")
            .await
            .into_iter()
            .map(|(recipient, p)| {
                assert_eq!(recipient, nb);
                assert_eq!(
                    p["antwort_codeliste"],
                    if p["pid"] == 19_003 {
                        approval_list
                    } else {
                        refusal_list
                    }
                );
                (
                    p["pid"].as_u64().unwrap(),
                    p["order_reference"].as_str().unwrap().to_owned(),
                )
            })
            .collect();
        answers.sort();
        assert_eq!(
            answers,
            vec![(19003, "DOK17002".into()), (19004, "DOC-B".into())]
        );
        assert!(
            matches!(send(body).await, Err(DispatchError::MarketReferenceMismatch {ambiguous:false,candidates}) if candidates.is_empty())
        );
    }
}

// ── Änderung der Technik (17011 → 19005 / 19006) ─────────────────────────────

const MELO_ID: &str = "DE00056266802AO6G56M11SN51G21M24S";

async fn seed_technik_auftrag(state: &CommandsApiState) {
    use mako_wim::technik_aenderung::{
        AuftragKopf, BGM_DIREKTE_BEAUFTRAGUNG, TechnikAenderungCommand, WORKFLOW_NAME,
        WimTechnikAenderungWorkflow, auftrag_key,
    };
    seed::<WimTechnikAenderungWorkflow>(
        state,
        WORKFLOW_NAME,
        TechnikAenderungCommand::ReceiveAuftrag {
            orders_pid: Pruefidentifikator::const_new(17011),
            sender: MarktpartnerCode::new(NB_MP_ID),
            location_id: Some(MELO_ID.to_owned()),
            message_ref: MessageRef::new("UNH-17011"),
            kopf: AuftragKopf {
                empfaenger: MSB_MP_ID.to_owned(),
                dokumentennummer: "TECH-4711".to_owned(),
                beauftragung: BGM_DIREKTE_BEAUFTRAGUNG.to_owned(),
                requested_period: Some(mako_wim::technik_aenderung::ExecutionPeriod {
                    first_day: time::macros::date!(2027 - 01 - 01),
                    last_day: time::macros::date!(2027 - 01 - 01),
                }),
                produkte: vec!["9991000002305".to_owned()],
            },
            validation_passed: true,
            validation_errors: vec![],
        },
        &auftrag_key(NB_MP_ID, MSB_MP_ID, "TECH-4711"),
    )
    .await;
}

fn technik_antwort(besteller: &str, code: &str) -> serde_json::Value {
    serde_json::json!({
        "absender_mp_id": NB_MP_ID,
        "dokumentennummer": "TECH-4711",
        "besteller": besteller,
        "antwortcode": code,
        "ansprechpartner": {
            "name": "Technik-Hotline",
            "kommunikation": [{ "art": "telefon", "adresse": "+4922112345" }],
        },
    })
}

/// fristen-and-deadlines/SR-033: the MSB settles the confirmed visit only after the addressed IFTSTA passes its profile.
#[tokio::test]
async fn the_confirmed_technik_auftrag_remains_open_until_the_field_report() {
    let state = state_for(MSB_MP_ID, &["MSB"]).await;
    seed_technik_auftrag(&state).await;
    let mut other = state_for("9905550000005", &["MSB"]).await;
    other.store = state.store.clone();
    other.tenant_id = state.tenant_id;
    assert!(matches!(
        dispatch_command(
            &other,
            mako_engine::envelope::Akteur::System,
            mako_markt::commands::WIM_TECHNIK_AENDERUNG_BEANTWORTEN,
            &technik_antwort("NB", "A02"),
        )
        .await,
        Err(DispatchError::ProcessNotFound { .. })
    ));
    assert!(outbox(&state, "ORDRSP").await.is_empty());
    dispatch_command(
        &state,
        mako_engine::envelope::Akteur::System,
        mako_markt::commands::WIM_TECHNIK_AENDERUNG_BEANTWORTEN,
        &technik_antwort("NB", "A02"),
    )
    .await
    .expect("the MSB confirms the 17011");
    let ordrsp = outbox(&state, "ORDRSP").await;
    assert_eq!(ordrsp.len(), 1, "{ordrsp:?}");
    assert_eq!(ordrsp[0].0, NB_MP_ID);
    assert_eq!(ordrsp[0].1["pid"], 19_005);
    assert_eq!(ordrsp[0].1["antwort_codeliste"], "E_0249");
    let current = current_state::<mako_wim::technik_aenderung::WimTechnikAenderungWorkflow>(
        &state,
        &mako_wim::technik_aenderung::auftrag_key(NB_MP_ID, MSB_MP_ID, "TECH-4711"),
        mako_wim::technik_aenderung::WORKFLOW_NAME,
    )
    .await
    .expect("the process");
    assert!(!current.is_terminal(), "{current:?}");
    let recorded_on = time::macros::date!(2027 - 01 - 08);
    async fn send(
        state: &CommandsApiState,
        report: &serde_json::Value,
        recorded_on: time::Date,
    ) -> Result<super::DispatchOutcome, super::DispatchError> {
        super::als(
            mako_engine::envelope::Akteur::System,
            super::msb_antworten::dispatch_wim_execution(state, report, recorded_on),
        )
        .await
    }
    let mut report = serde_json::json!({"absender_mp_id": NB_MP_ID, "dokumentennummer": "TECH-4711",
        "field_report":"visit-6", "visit_on":"2027-01-01", "outcome":"SONSTIGES"});
    assert!(send(&state, &report, recorded_on).await.is_err());
    assert!(outbox(&state, "IFTSTA").await.is_empty());
    report["detail"] = "Access restricted to an unsafe installation area".into();
    send(&state, &report, recorded_on).await.unwrap();
    let messages = outbox(&state, "IFTSTA").await;
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].0, NB_MP_ID);
    assert_eq!(messages[0].1["pid"], 21027);
    assert_eq!(messages[0].1["antwort_codeliste"], "E_0286");
    assert_eq!(messages[0].1["antwort_code"], "A99");
    let completed = outbox(&state, "ProcessCompleted").await;
    assert_eq!(completed.len(), 1, "{completed:?}");
    assert_eq!(completed[0].1["outcome"], "failed");
    assert_eq!(completed[0].1["besuch_am"], "2027-01-01");
    assert_eq!(completed[0].1["own_role"], "MSB");
    assert!(send(&state, &report, recorded_on).await.is_err());
}

/// The Frist Ablehnung `A01` of `E_0249` rides 19006; a code of the LF's tree
/// on an NB's Auftrag is refused and writes nothing.
#[tokio::test]
async fn a_technik_ablehnung_comes_from_the_besteller_s_tree() {
    let state = state_for(MSB_MP_ID, &["MSB"]).await;
    seed_technik_auftrag(&state).await;
    let fremd = dispatch_command(
        &state,
        mako_engine::envelope::Akteur::System,
        mako_markt::commands::WIM_TECHNIK_AENDERUNG_BEANTWORTEN,
        &technik_antwort("NB", "A03"),
    )
    .await;
    assert!(fremd.is_err(), "{fremd:?}");
    assert!(outbox(&state, "ORDRSP").await.is_empty());
    dispatch_command(
        &state,
        mako_engine::envelope::Akteur::System,
        mako_markt::commands::WIM_TECHNIK_AENDERUNG_BEANTWORTEN,
        &technik_antwort("NB", "A01"),
    )
    .await
    .expect("the MSB refuses the 17011");
    assert_eq!(outbox(&state, "ORDRSP").await[0].1["pid"], 19_006);
}

// ── The one pre-send gate at the door ────────────────────────────────────────

/// The door's gate renders every EDIFACT type, not only UTILMD: an ORDRSP and
/// an ORDERS whose rendering violates its profile are refused before anything
/// is written, while a conformant ORDRSP passes.
#[tokio::test]
async fn an_ordrsp_and_an_orders_with_a_profile_defect_are_refused_at_the_door() {
    use mako_engine::outbox::PendingOutbox;
    let state = state_for(MSB_MP_ID, &["MSB"]).await;
    let fv = latest_format_version();
    let ordrsp = |document_code: &str| {
        PendingOutbox::new(
            "ORDRSP",
            NB_MP_ID,
            serde_json::json!({
                "pid": 19_118,
                "sender": MSB_MP_ID,
                "receiver": NB_MP_ID,
                "message_ref": "ORDRSP1",
                "document_code": document_code,
                "document_id": "ORDRSP1",
                "order_reference": "SPERR-4711",
                "antwort_code": "A05",
                "antwort_codeliste": "E_0488",
            }),
        )
    };
    super::eog_stammdaten::gate_verdict(&state, &fv, &[ordrsp("Z51")])
        .expect("a conformant 19118 passes");
    // `BGM` DE 1001 `Z52` is not admitted on 19118 (ORDRSP AHB 1.1b Kap. 4.3.1).
    let refused = super::eog_stammdaten::gate_verdict(&state, &fv, &[ordrsp("Z52")]);
    assert!(
        matches!(&refused, Err(DispatchError::InvalidPayload(m)) if m.contains("ORDRSP")),
        "{refused:?}"
    );

    // An Anfrage Sperrung 17116 without its Marktlokation (`SG2 LOC+172` Muss).
    let orders = PendingOutbox::new(
        "ORDERS",
        MSB_MP_ID,
        serde_json::json!({ "pid": 17_116, "sender": NB_MP_ID }),
    );
    let refused = super::eog_stammdaten::gate_verdict(&state, &fv, &[orders]);
    assert!(
        matches!(&refused, Err(DispatchError::InvalidPayload(m)) if m.contains("ORDERS")),
        "{refused:?}"
    );
}

// ── Datenabruf Ablehnungen (19102 / 19007 / 19114) ───────────────────────────

fn reading_reference(pid: u32) -> serde_json::Value {
    serde_json::json!({
        "sender_mp_id": NB_MP_ID, "receiver_mp_id": MSB_MP_ID,
        "document": format!("DOK{pid}"), "orders_pid": pid
    })
}

async fn seed_werte_anfrage(state: &CommandsApiState, pid: u32, bgm: &str, leistung: &str) {
    seed_reading_order(state, pid, bgm, leistung, &format!("DOK{pid}"), MSB_MP_ID).await;
}

async fn seed_reading_order(
    state: &CommandsApiState,
    pid: u32,
    bgm: &str,
    leistung: &str,
    document: &str,
    receiver: &str,
) {
    use mako_gpke::datenabruf_msb::{
        DatenabrufMsbCommand, GpkeDatenabrufMsbWorkflow, WORKFLOW_NAME, WerteAnfrage, anfrage_key,
    };
    seed::<GpkeDatenabrufMsbWorkflow>(
        state,
        WORKFLOW_NAME,
        DatenabrufMsbCommand::ReceiveAnfrage {
            pid: Pruefidentifikator::new(pid).expect("pid"),
            anfrage: WerteAnfrage {
                anfragender: MarktpartnerCode::new(NB_MP_ID),
                empfaenger: MarktpartnerCode::new(receiver),
                bgm: bgm.to_owned(),
                leistung: Some(leistung.to_owned()),
                dokumentennummer: document.to_owned(),
                lokation_id: MELO_ID.to_owned(),
                message_ref: MessageRef::new("UNH-W"),
            },
            validation_passed: true,
            validation_errors: vec![],
        },
        &anfrage_key(NB_MP_ID, document),
    )
    .await;
}

#[tokio::test]
async fn reading_answers_select_only_the_addressed_msbs_open_pid() {
    let state = state_for(MSB_MP_ID, &["MSB"]).await;
    seed_reading_order(&state, 17_004, "7", "Z13", "SHARED", MSB_MP_ID).await;
    seed_reading_order(&state, 17_102, "7", "Z12", "SHARED", MSB_MP_ID).await;
    seed_reading_order(&state, 17_113, "Z34", "Z11", "SHARED", NB_MP_ID).await;
    let reject = async |body| {
        dispatch_command(
            &state,
            mako_engine::envelope::Akteur::System,
            mako_markt::commands::GPKE_DATENABRUF_ABLEHNEN,
            &body,
        )
        .await
    };
    let reference = |pid: u32| {
        serde_json::json!({
            "sender_mp_id": NB_MP_ID, "document": "SHARED",
            "receiver_mp_id": MSB_MP_ID, "orders_pid": pid
        })
    };
    let mut body = serde_json::json!({
        "order": reference(17_004), "codeliste":"E_0219", "antwortcode":"Z19"
    });
    let mut foreign = body.clone();
    foreign["order"]["orders_pid"] = 17_113.into();
    let Err(DispatchError::OrderReferenceMismatch { open_orders }) = reject(foreign).await else {
        panic!("expected only the two local orders");
    };
    let choices = serde_json::to_value(open_orders).unwrap();
    assert_eq!(
        choices,
        serde_json::json!([reference(17_004), reference(17_102)])
    );
    let preview = probe::rehearse(
        &state,
        mako_markt::commands::GPKE_DATENABRUF_ABLEHNEN,
        "MSB".into(),
        &body,
    )
    .await
    .unwrap();
    assert!(
        matches!(preview.urteil, probe::Urteil::Besteht),
        "{preview:?}"
    );
    assert!(!preview.nachrichten.is_empty());
    body["order"] = choices[0].clone();
    assert!(outbox(&state, "ORDRSP").await.is_empty());
    reject(body.clone()).await.unwrap();
    let Err(DispatchError::OrderReferenceMismatch { open_orders }) = reject(body.clone()).await
    else {
        panic!("a settled order cannot be answered twice");
    };
    assert_eq!(
        serde_json::to_value(open_orders).unwrap(),
        serde_json::json!([reference(17_102)])
    );
    body["order"] = choices[1].clone();
    body["codeliste"] = "E_0442".into();
    body["antwortcode"] = "A04".into();
    // Closing a sibling must never make an incomplete address sufficient.
    for field in ["orders_pid", "receiver_mp_id", "sender_mp_id", "document"] {
        let mut partial = body.clone();
        partial["order"].as_object_mut().unwrap().remove(field);
        assert!(matches!(
            reject(partial).await,
            Err(DispatchError::InvalidPayload(_))
        ));
    }
    for (field, value) in [
        ("orders_pdi", 17_102.into()),
        ("orders_pid", serde_json::Value::Null),
        ("receiver_mp_id", serde_json::Value::Null),
        ("receiver_mp_id", NB_MP_ID.into()),
        ("sender_mp_id", "unknown".into()),
        ("document", " SHARED".into()),
    ] {
        let mut invalid = body.clone();
        invalid["order"][field] = value;
        assert!(matches!(
            reject(invalid).await,
            Err(DispatchError::InvalidPayload(_))
        ));
    }
    assert_eq!(outbox(&state, "ORDRSP").await.len(), 1);
    reject(body).await.unwrap();
    assert_eq!(outbox(&state, "ORDRSP").await.len(), 2);
}

/// Each Ablehnung leaves its ORDRSP — 19007 under `S_0073` to a NB, 19114 with
/// its Ansprechpartner, 19102 out of `E_0442` — passing its profile, and the
/// MSB's process ends.
#[tokio::test]
async fn an_answered_werte_anfrage_reaches_its_end_state() {
    let state = state_for(MSB_MP_ID, &["MSB"]).await;
    seed_werte_anfrage(&state, 17_004, "7", "Z13").await;
    seed_werte_anfrage(&state, 17_113, "Z34", "Z11").await;
    seed_werte_anfrage(&state, 17_102, "7", "Z12").await;
    let ablehnen = |pid: u32, tree: &str, code: &str| {
        let mut body = serde_json::json!({
            "order": reading_reference(pid),
            "codeliste": tree,
            "antwortcode": code,
        });
        if pid == 17_113 {
            body["ansprechpartner"] = serde_json::json!({
                "name": "Messwesen",
                "kommunikation": [{ "art": "email", "adresse": "messwesen@example.de" }],
            });
        }
        body
    };
    for (pid, tree, code) in [
        (17_004, "E_0219", "Z19"),
        (17_113, "E_0226", "Z54"),
        (17_102, "E_0442", "A04"),
    ] {
        dispatch_command(
            &state,
            mako_engine::envelope::Akteur::System,
            mako_markt::commands::GPKE_DATENABRUF_ABLEHNEN,
            &ablehnen(pid, tree, code),
        )
        .await
        .unwrap_or_else(|e| panic!("{pid}: {e:?}"));
        let current = current_state::<mako_gpke::GpkeDatenabrufMsbWorkflow>(
            &state,
            &mako_gpke::datenabruf_msb::anfrage_key(NB_MP_ID, &format!("DOK{pid}")),
            mako_gpke::datenabruf_msb::WORKFLOW_NAME,
        )
        .await
        .expect("the process");
        assert!(current.is_terminal(), "{pid}: {current:?}");
    }
    let mut pids: Vec<u64> = outbox(&state, "ORDRSP")
        .await
        .iter()
        .filter_map(|(_, p)| p["pid"].as_u64())
        .collect();
    pids.sort_unstable();
    assert_eq!(pids, vec![19_007, 19_102, 19_114]);
}

/// The MSB answers an Anfrage von Werten for Lastgangdaten with its MSCONS
/// 13018 — passing the gate, `SG1 RFF+AGI` naming the 17102 — and the process
/// ends; a Zählerstand Anfrage is refused at the door, naming why.
#[tokio::test]
async fn an_anfrage_von_werten_is_answered_with_its_lastgang() {
    let state = state_for(MSB_MP_ID, &["MSB"]).await;
    seed_werte_anfrage(&state, 17_102, "7", "Z11").await;
    use mako_gpke::datenabruf_msb::{ANTWORT_WINDOW_LABEL, GpkeDatenabrufMsbWorkflow, anfrage_key};
    let [identity]: [mako_engine::ids::ProcessIdentity; 1] = state
        .store
        .as_process_registry()
        .lookup_correlated(state.tenant_id, &anfrage_key(NB_MP_ID, "DOK17102"))
        .await
        .unwrap()
        .try_into()
        .unwrap();
    let deadline = mako_engine::deadline::Deadline::new(
        identity.stream_id().clone(),
        identity.process_id,
        identity.tenant_id,
        identity.workflow_id.clone(),
        ANTWORT_WINDOW_LABEL,
        time::macros::datetime!(2026-10-05 21:59 UTC),
    );
    let process = mako_engine::process::Process::<GpkeDatenabrufMsbWorkflow, _>::from_identity(
        state.store.clone(),
        identity,
    );
    assert!(
        process
            .run_timeout(&deadline, mako_engine::process::RunOptions::system())
            .await
            .unwrap()
            .is_some()
    );
    seed_reading_order(&state, 17_004, "7", "Z13", "DOK17102", MSB_MP_ID).await;
    let body = serde_json::json!({
        "order": reading_reference(17_102),
        "werte": [
            { "quantity_kwh": "1.250", "dtm_from": "202611012300+00",
              "dtm_to": "202611012315+00", "obis_code": "1-1:1.29.0" },
            { "quantity_kwh": "1.500", "dtm_from": "202611012315+00",
              "dtm_to": "202611012330+00", "obis_code": "1-1:1.29.0" },
        ],
    });
    let mut invalid = body.clone();
    invalid["order"]["orders_pid"] = 17_004.into();
    let preview = probe::rehearse(
        &state,
        mako_markt::commands::GPKE_DATENABRUF_WERTE_SENDEN,
        "MSB".into(),
        &invalid,
    )
    .await
    .unwrap();
    assert_eq!(
        serde_json::to_value(preview.selection.unwrap().open_orders).unwrap(),
        serde_json::json!([reading_reference(17_102)])
    );
    let preview = probe::rehearse(
        &state,
        mako_markt::commands::GPKE_DATENABRUF_WERTE_SENDEN,
        "MSB".into(),
        &body,
    )
    .await
    .unwrap();
    assert!(
        matches!(preview.urteil, probe::Urteil::Besteht),
        "{preview:?}"
    );
    assert!(!preview.nachrichten.is_empty());
    for field in ["orders_pid", "receiver_mp_id", "sender_mp_id", "document"] {
        let mut invalid = body.clone();
        invalid["order"].as_object_mut().unwrap().remove(field);
        assert!(matches!(
            dispatch_command(
                &state,
                mako_engine::envelope::Akteur::System,
                mako_markt::commands::GPKE_DATENABRUF_WERTE_SENDEN,
                &invalid
            )
            .await,
            Err(DispatchError::InvalidPayload(_))
        ));
    }
    assert!(outbox(&state, "MSCONS").await.is_empty());
    dispatch_command(
        &state,
        mako_engine::envelope::Akteur::System,
        mako_markt::commands::GPKE_DATENABRUF_WERTE_SENDEN,
        &body,
    )
    .await
    .expect("the values go out");
    assert!(process.state().await.unwrap().is_terminal());
    let sent = outbox(&state, "MSCONS").await;
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].1["pid"], 13_018);
    assert_eq!(sent[0].1["korrelation_ref"], "DOK17102");

    let zaehlerstand = state_for(MSB_MP_ID, &["MSB"]).await;
    seed_werte_anfrage(&zaehlerstand, 17_102, "7", "Z12").await;
    let refused = dispatch_command(
        &zaehlerstand,
        mako_engine::envelope::Akteur::System,
        mako_markt::commands::GPKE_DATENABRUF_WERTE_SENDEN,
        &serde_json::json!({
            "order": reading_reference(17_102),
            "werte": body["werte"],
        }),
    )
    .await;
    assert!(
        matches!(&refused, Err(e) if e.refused_payload().is_some_and(|m| m.contains("zaehlerstaende"))),
        "{refused:?}"
    );
}

/// A Zählerstand Anfrage (`IMD++Z12`) is answered through the same door with
/// its `zaehlerstaende` on MSCONS 13017 (MSCONS AHB 3.2 Kap. 6.3.1, S. 23–29);
/// a body that names neither the Zähler nor the Konfigurations-ID is refused
/// by name, before anything is written.
#[tokio::test]
async fn a_zaehlerstand_anfrage_is_answered_with_its_13017() {
    let state = state_for(MSB_MP_ID, &["MSB"]).await;
    seed_werte_anfrage(&state, 17_102, "7", "Z12").await;
    let stand = serde_json::json!({
        "obis_code": "1-1:1.8.0", "quantity": "12345.000",
        "gueltig": "2026-11-01", "ablesedatum": "2026-11-01",
    });
    let ohne_zaehler = dispatch_command(
        &state,
        mako_engine::envelope::Akteur::System,
        mako_markt::commands::GPKE_DATENABRUF_WERTE_SENDEN,
        &serde_json::json!({
            "order": reading_reference(17_102),
            "zaehlerstaende": [stand.clone()],
        }),
    )
    .await;
    assert!(
        matches!(&ohne_zaehler, Err(e) if e.refused_payload().is_some_and(|m| m.contains("geraetenummer"))),
        "{ohne_zaehler:?}"
    );
    assert!(outbox(&state, "MSCONS").await.is_empty());
    dispatch_command(
        &state,
        mako_engine::envelope::Akteur::System,
        mako_markt::commands::GPKE_DATENABRUF_WERTE_SENDEN,
        &serde_json::json!({
            "order": reading_reference(17_102),
            "geraetenummer": "ZHR-4711",
            "zaehlerstaende": [stand],
        }),
    )
    .await
    .expect("the Zählerstände go out");
    let current = current_state::<mako_gpke::GpkeDatenabrufMsbWorkflow>(
        &state,
        &mako_gpke::datenabruf_msb::anfrage_key(NB_MP_ID, "DOK17102"),
        mako_gpke::datenabruf_msb::WORKFLOW_NAME,
    )
    .await
    .expect("the process");
    assert!(current.is_terminal(), "{current:?}");
    let sent = outbox(&state, "MSCONS").await;
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].1["pid"], 13_017);
    assert_eq!(sent[0].1["geraetenummer"], "ZHR-4711");
}

/// An Energiemenge Anfrage is answered through the same door: `IMD++Z35` on
/// MSCONS 13019 with its two Messklassifizierungen (MSCONS AHB 3.2 S. 42–43,
/// `[2003]`), `BGM+Z28` on 13016 with its Leistungsmaximum (Anwendungsübersicht
/// der Prüfidentifikatoren 4.0, lfd. Nr. 25720 / 25740). Each rendered MSCONS
/// passes its profile, and a 13019 without the Messklassifizierungen is
/// refused before anything is written.
#[tokio::test]
async fn an_energiemenge_anfrage_is_answered_on_13019_or_13016() {
    use mako_gpke::datenabruf_msb::{
        DatenabrufMsbCommand, GpkeDatenabrufMsbWorkflow, WORKFLOW_NAME, WerteAnfrage, anfrage_key,
    };
    let state = state_for(MSB_MP_ID, &["MSB"]).await;
    for (document, bgm, leistung) in [("DOKZ35", "7", Some("Z35")), ("DOKZ28", "Z28", None)] {
        seed::<GpkeDatenabrufMsbWorkflow>(
            &state,
            WORKFLOW_NAME,
            DatenabrufMsbCommand::ReceiveAnfrage {
                pid: Pruefidentifikator::new(17_102).expect("pid"),
                anfrage: WerteAnfrage {
                    anfragender: MarktpartnerCode::new(NB_MP_ID),
                    empfaenger: MarktpartnerCode::new(MSB_MP_ID),
                    bgm: bgm.to_owned(),
                    leistung: leistung.map(str::to_owned),
                    dokumentennummer: document.to_owned(),
                    lokation_id: MALO_ID.to_owned(),
                    message_ref: MessageRef::new("UNH-E"),
                },
                validation_passed: true,
                validation_errors: vec![],
            },
            &anfrage_key(NB_MP_ID, document),
        )
        .await;
    }
    let order = |document: &str| {
        serde_json::json!({"sender_mp_id": NB_MP_ID, "receiver_mp_id": MSB_MP_ID,
                           "document": document, "orders_pid": 17102})
    };
    let arbeit = serde_json::json!({
        "quantity": "1234.5", "from": "202609302200+00", "to": "202610312300+00",
    });
    let send = async |body: serde_json::Value| {
        dispatch_command(
            &state,
            mako_engine::envelope::Akteur::System,
            mako_markt::commands::GPKE_DATENABRUF_WERTE_SENDEN,
            &body,
        )
        .await
    };
    let ohne = send(serde_json::json!({"order": order("DOKZ35"), "energiemenge": arbeit})).await;
    assert!(
        matches!(&ohne, Err(e) if e.refused_payload().is_some_and(|m| m.contains("Messklassifizierung"))),
        "{ohne:?}"
    );
    assert!(outbox(&state, "MSCONS").await.is_empty());
    send(serde_json::json!({
        "order": order("DOKZ35"), "energiemenge": arbeit,
        "messklassifizierung": ["Z36", "Z37"],
    }))
    .await
    .expect("the 13019 goes out");
    send(serde_json::json!({
        "order": order("DOKZ28"), "energiemenge": arbeit,
        "leistungsmaxima": [{"quantity": "42.0", "period": "202610"}],
    }))
    .await
    .expect("the 13016 goes out");
    let sent = outbox(&state, "MSCONS").await;
    let pids: std::collections::BTreeSet<_> = sent.iter().map(|(_, p)| p["pid"].as_u64()).collect();
    assert_eq!(pids, [Some(13_016), Some(13_019)].into_iter().collect());
    for document in ["DOKZ35", "DOKZ28"] {
        let current = current_state::<GpkeDatenabrufMsbWorkflow>(
            &state,
            &anfrage_key(NB_MP_ID, document),
            WORKFLOW_NAME,
        )
        .await
        .expect("the process");
        assert!(current.is_terminal(), "{document}: {current:?}");
    }
}

/// A received Reklamation einer Definition 17122 keeps the UTILTS it reclaims,
/// and the NB's 19123 echoes it in `SG1 RFF+ACW` / `RFF+TN` where the tree and
/// code require it (ORDRSP AHB 1.1b Kap. 4.5, S. 33–34, `[56]`–`[69]`); the
/// rendered ORDRSP passes its profile.
#[tokio::test]
async fn a_received_17122_is_answered_on_19123_with_its_utilts_reference() {
    use crate::ingest_dispatcher::{EdifactIngestDispatcher, IngestOutcome};
    use mako_gpke::KONFIGURATION_AENDERUNG_WORKFLOW_NAME;
    let state = state_for(NB_MP_ID, &["NB"]).await;
    let dispatcher = EdifactIngestDispatcher::new(
        state.store.clone(),
        state.snapshot_store.clone(),
        100,
        state.tenant_id,
    )
    .with_mp_id_registry(state.parties.clone());
    // The Reklamation of an Übersicht that is present (`FTX+Z08`) names its
    // UTILTS in `SG1 RFF+ACW` (ORDERS AHB 1.1b, 17122, `[65]`).
    let wire = skeleton_wire(17_122, LF_MP_ID, NB_MP_ID);
    let wire = if wire.contains("FTX+Z07") && !wire.contains("RFF+ACW") {
        let trailer = wire.split('\'').find(|s| s.starts_with("UNT+")).unwrap();
        let count: u32 = trailer.split('+').nth(1).unwrap().parse().unwrap();
        let rest = trailer.splitn(3, '+').nth(2).unwrap();
        wire.replace("FTX+Z07'", "FTX+Z08+++Zaehlzeit fehlt'")
            .replace("RFF+Z13:17122'", "RFF+ACW:UTILTS-4711'RFF+Z13:17122'")
            .replace(trailer, &format!("UNT+{}+{rest}", count + 1))
    } else {
        wire
    };
    let msg = edi_energy::parse(wire.as_bytes()).expect("the 17122 parses");
    let reclaimed = crate::orchestrator::adapters::definition_references(&msg)
        .expect("one kind of Reklamation");
    let overview = reclaimed.overview.expect("the skeleton names FTX Z07–Z10");
    assert!(
        reclaimed.document.is_some() || reclaimed.transaction.is_some(),
        "the 17122 names its UTILTS:\n{wire}"
    );
    let received = dispatcher
        .dispatch(
            &msg,
            KONFIGURATION_AENDERUNG_WORKFLOW_NAME,
            17_122,
            time::OffsetDateTime::now_utc(),
        )
        .await;
    assert!(
        matches!(received, Ok(IngestOutcome::Spawned { .. })),
        "{received:?}\n{wire}"
    );
    let document = crate::adapters::document_number(&msg).expect("BGM DE 1004");
    let (tree, code) = if overview {
        ("E_0544", "A01")
    } else {
        ("E_0548", "A02")
    };
    dispatch_command(
        &state,
        mako_engine::envelope::Akteur::System,
        mako_markt::commands::GPKE_KONFIGURATION_BEANTWORTEN,
        &serde_json::json!({
            "order": {"sender_mp_id": LF_MP_ID, "receiver_mp_id": NB_MP_ID,
                      "document": document, "orders_pid": 17122},
            "codeliste": tree, "antwortcode": code,
        }),
    )
    .await
    .expect("the 19123 goes out");
    let sent = outbox(&state, "ORDRSP").await;
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].1["pid"], 19_123);
    assert_queued_sendable(&state, "ORDRSP").await;
    if overview {
        assert_eq!(
            sent[0].1["korrelation_ref"].as_str(),
            reclaimed.document.as_deref()
        );
    } else {
        assert_eq!(
            sent[0].1["referenz_vorgangsnummer"].as_str(),
            reclaimed.transaction.as_deref()
        );
    }
}

// ── GPKE Teil 3 Konfiguration — the recipient's answer ───────────────────────

async fn seed_konfiguration_auftrag(state: &CommandsApiState, pid: u32, bgm: &str, document: &str) {
    use mako_gpke::konfiguration_aenderung::{EingangAuftrag, auftrag_key};
    use mako_gpke::{
        GpkeKonfigurationAenderungWorkflow, KONFIGURATION_AENDERUNG_WORKFLOW_NAME,
        KonfigurationAenderungCommand,
    };
    seed::<GpkeKonfigurationAenderungWorkflow>(
        state,
        KONFIGURATION_AENDERUNG_WORKFLOW_NAME,
        KonfigurationAenderungCommand::ReceiveAuftrag {
            pid: Pruefidentifikator::new(pid).expect("pid"),
            auftrag: EingangAuftrag {
                backend_values: false,
                assigned_supplier: None,
                absender: MarktpartnerCode::new(NB_MP_ID),
                empfaenger: MarktpartnerCode::new(MSB_MP_ID),
                lokation: Some(MELO_ID.to_owned()),
                dokumentennummer: document.to_owned(),
                bgm: bgm.to_owned(),
                definition: Default::default(),
                message_ref: MessageRef::new("UNH-K"),
            },
            validation_passed: true,
            validation_errors: vec![],
        },
        &auftrag_key(NB_MP_ID, MSB_MP_ID, document),
    )
    .await;
}

/// A received 17130 is answered with a 19132 out of `E_0526` and a 17121 with
/// a 19120; each passes its profile and ends the recipient's process.
#[tokio::test]
async fn the_recipient_answers_a_konfiguration_orders() {
    let state = state_for(MSB_MP_ID, &["MSB"]).await;
    seed_konfiguration_auftrag(&state, 17_130, "Z73", "SHARED").await;
    seed_konfiguration_auftrag(&state, 17_121, "Z68", "SHARED").await;
    let wrong = serde_json::json!({
        "order": {"sender_mp_id":NB_MP_ID, "receiver_mp_id":MSB_MP_ID,
                  "document":"SHARED", "orders_pid":17128},
        "codeliste":"E_0526", "antwortcode":"A07"
    });
    let preview = probe::rehearse(
        &state,
        mako_markt::commands::GPKE_KONFIGURATION_BEANTWORTEN,
        "MSB".into(),
        &wrong,
    )
    .await
    .unwrap();
    let choices = preview.selection.unwrap();
    assert_eq!(choices.code, "order_reference_mismatch");
    assert!(preview.grund.is_none());
    let Err(DispatchError::OrderReferenceMismatch { open_orders }) = dispatch_command(
        &state,
        mako_engine::envelope::Akteur::System,
        mako_markt::commands::GPKE_KONFIGURATION_BEANTWORTEN,
        &wrong,
    )
    .await
    else {
        panic!("both local orders must be offered");
    };
    assert_eq!(
        serde_json::to_value(&choices.open_orders).unwrap(),
        serde_json::to_value(&open_orders).unwrap()
    );
    assert_eq!(
        open_orders.iter().map(|o| o.orders_pid).collect::<Vec<_>>(),
        [17121, 17130]
    );
    assert!(outbox(&state, "ORDRSP").await.is_empty());
    for (pid, code) in [(17_130, "A07"), (17_121, "A05")] {
        dispatch_command(
            &state,
            mako_engine::envelope::Akteur::System,
            mako_markt::commands::GPKE_KONFIGURATION_BEANTWORTEN,
            &serde_json::json!({
                "order": {"sender_mp_id":NB_MP_ID, "receiver_mp_id":MSB_MP_ID,
                          "document":"SHARED", "orders_pid":pid},
                "codeliste": "E_0526",
                "antwortcode": code,
            }),
        )
        .await
        .unwrap_or_else(|e| panic!("{pid}: {e:?}"));
    }
    let mut pids: Vec<u64> = outbox(&state, "ORDRSP")
        .await
        .iter()
        .filter_map(|(_, p)| p["pid"].as_u64())
        .collect();
    pids.sort_unstable();
    assert_eq!(pids, vec![19_120, 19_132]);
}

#[tokio::test]
async fn configuration_correction_requires_an_exact_planned_minute() {
    let state = state_for(MSB_MP_ID, &["MSB"]).await;
    seed_konfiguration_auftrag(&state, 17_128, "Z76", "KONF17128").await;
    let mut body = serde_json::json!({
        "order": {"sender_mp_id":NB_MP_ID, "receiver_mp_id":MSB_MP_ID,
                  "document":"KONF17128", "orders_pid":17128},
        "codeliste": "E_0552", "antwortcode": "A06"
    });
    let send = async |body: &serde_json::Value| {
        dispatch_command(
            &state,
            mako_engine::envelope::Akteur::System,
            mako_markt::commands::GPKE_KONFIGURATION_BEANTWORTEN,
            body,
        )
        .await
    };
    assert!(send(&body).await.is_err());
    body["planned_correction_at"] = serde_json::json!("2026-12-15T00:15:01+01:00");
    assert!(send(&body).await.is_err());
    body["planned_correction_at"] = serde_json::json!("2026-12-15T00:15:00+01:00");
    body["antwortcode"] = serde_json::json!("A05");
    assert!(send(&body).await.is_err());
    assert!(outbox(&state, "ORDRSP").await.is_empty());
    body["antwortcode"] = serde_json::json!("A06");
    send(&body).await.unwrap();
    let replies = outbox(&state, "ORDRSP").await;
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0].1["pid"], 19_130);
    assert_eq!(replies[0].1["behebungszeitpunkt"], "202612142315");
    assert_queued_sendable(&state, "ORDRSP").await;
}

// ── The ORDERS columns the requesting doors send ─────────────────────────────

/// 17001, 17009 and 17004 render their AHB column (ORDERS AHB 1.1b Kap. 4.9.2,
/// 4.10, 4.13) and pass the gate.
#[tokio::test]
async fn the_requesting_orders_render_their_columns() {
    use mako_engine::outbox::PendingOutbox;
    let state = state_for(NB_MP_ID, &["NB"]).await;
    let fv = latest_format_version();
    // 17001 and 17009 run MSBN → MSBA (Anwendungsübersicht 4.0), so an MSB
    // sends them; the NB's MP-ID stands in for the receiving MSBA.
    let msbn = state_for(MSB_MP_ID, &["MSB"]).await;
    let msbn_cases = [
        serde_json::json!({
            "pid": 17_001,
            "sender": MSB_MP_ID,
            "document_id": "BEST-1",
            "angebotsnummer": "QUO-1",
            "ausfuehrungsdatum": "2026-12-01",
            "sparte": "strom",
            "ansprechpartner": {
                "name": "Technik",
                "kommunikation": [{ "art": "telefon", "adresse": "+4922112345" }],
            },
            "positionen": ["1", "2"],
        }),
        serde_json::json!({
            "pid": 17_009,
            "sender": MSB_MP_ID,
            "document_id": "GWA-1",
            "location": MELO_ID,
            "ausfuehrungsdatum": "2026-12-01",
            "sparte": "strom",
            "umfang": "Z58",
            "geraete": [{ "geraeteart": "ZD4", "geraetenummern": ["1ESY1161234567"] }],
        }),
    ];
    for payload in msbn_cases {
        let pid = payload["pid"].clone();
        let pending = PendingOutbox::new("ORDERS", NB_MP_ID, payload);
        super::eog_stammdaten::gate_verdict(&msbn, &fv, &[pending])
            .unwrap_or_else(|e| panic!("{pid}: {e:?}"));
    }
    let werte = serde_json::json!({
        "pid": 17_004,
        "sender": NB_MP_ID,
        "document_id": "DOK-1",
        "location": MELO_ID,
        "grund": "Z49",
        "wertzeitpunkt": "2026-11-01",
    });
    super::eog_stammdaten::gate_verdict(
        &state,
        &fv,
        &[PendingOutbox::new("ORDERS", MSB_MP_ID, werte)],
    )
    .unwrap_or_else(|e| panic!("17004: {e:?}"));
}

/// A command-sent 17004 leaves an ORDERS whose `BGM` DE 1004 is the
/// Dokumentennummer, and the MSB's 19007 echoing it in `SG1 RFF+ON` resumes
/// the process and ends it Abgelehnt.
#[tokio::test]
async fn a_command_sent_17004_is_resumed_by_its_19007() {
    use crate::ingest_dispatcher::{EdifactIngestDispatcher, IngestOutcome};
    let state = state_for(NB_MP_ID, &["NB"]).await;
    dispatch_command(
        &state,
        mako_engine::envelope::Akteur::System,
        mako_markt::commands::GPKE_DATENABRUF_ANFORDERN,
        &serde_json::json!({
            "msb_mp_id": MSB_MP_ID,
            "lokation_id": MELO_ID,
            "grund": "Z49",
            "wertzeitpunkt": "2026-11-01",
            "dokumentennummer": "WA-4711",
        }),
    )
    .await
    .expect("the Anforderung is sent");
    let orders = outbox(&state, "ORDERS").await;
    assert_eq!(orders.len(), 1);
    assert_eq!(orders[0].1["document_id"], "WA-4711");

    let wire = {
        use edi_energy::profile::SkeletonParties;
        let code = edi_energy::Pruefidentifikator::new(19_007).expect("pid");
        let profile = edi_energy::ReleaseRegistry::global()
            .all_profiles()
            .iter()
            .filter(|p| p.has_anwendungsfall(code))
            .max_by_key(|p| p.valid_from())
            .expect("a 19007 profile");
        let af = profile.anwendungsfall(19_007).expect("column");
        let bytes = profile
            .skeleton_interchange(
                af,
                &SkeletonParties {
                    sender: MSB_MP_ID.to_owned(),
                    receiver: NB_MP_ID.to_owned(),
                },
            )
            .expect("skeleton");
        String::from_utf8_lossy(&bytes).into_owned()
    };
    let at = wire.find("RFF+ON:").expect("RFF+ON") + "RFF+ON:".len();
    let end = at + wire[at..].find(['\'', ':', '+']).expect("terminated");
    let wire = format!("{}WA-4711{}", &wire[..at], &wire[end..]);
    let msg = edi_energy::parse(wire.as_bytes()).expect("parses");
    let dispatcher = EdifactIngestDispatcher::new(
        Arc::clone(&state.store),
        state.snapshot_store.clone(),
        100,
        state.tenant_id,
    );
    let outcome = dispatcher
        .dispatch(
            &msg,
            mako_gpke::DATENABRUF_WORKFLOW_NAME,
            19_007,
            time::OffsetDateTime::now_utc(),
        )
        .await
        .expect("dispatch");
    assert!(
        matches!(outcome, IngestOutcome::Dispatched { .. }),
        "{outcome:?}"
    );
    let current = current_state::<mako_gpke::GpkeDatenabrufWorkflow>(
        &state,
        &mako_service::market_reference::document_key(17_004, NB_MP_ID, MSB_MP_ID, "WA-4711"),
        mako_gpke::DATENABRUF_WORKFLOW_NAME,
    )
    .await
    .expect("the process");
    assert!(current.is_terminal(), "{current:?}");
}

fn skeleton_wire(pid: u32, sender: &str, receiver: &str) -> String {
    use edi_energy::profile::SkeletonParties;
    let code = edi_energy::Pruefidentifikator::new(pid).expect("pid");
    let profile = edi_energy::ReleaseRegistry::global()
        .all_profiles()
        .iter()
        .filter(|p| p.has_anwendungsfall(code))
        .max_by_key(|p| p.valid_from())
        .expect("a profile");
    let af = profile.anwendungsfall(pid).expect("column");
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

fn skeleton_answering(pid: u32, sender: &str, receiver: &str, order_ref: &str) -> String {
    let wire = skeleton_wire(pid, sender, receiver);
    let at = wire.find("RFF+ON:").expect("RFF+ON") + "RFF+ON:".len();
    let end = at + wire[at..].find(['\'', ':', '+']).expect("terminated");
    format!("{}{order_ref}{}", &wire[..at], &wire[end..])
}

/// A configuration reply must identify its issued order, both market parties and the published answer column.
#[tokio::test]
async fn configuration_order_matches_its_addressed_response() {
    use crate::ingest_dispatcher::{EdifactIngestDispatcher, IngestOutcome};
    use mako_gpke::konfiguration_aenderung::{WORKFLOW_NAME, issued_order_key};
    for (request, answer, role, tree, code) in [
        (17118, 19127, "MSB", "E_0527", "A01"),
        (17120, 19121, "LF", "E_0523", "A17"),
        (17121, 19120, "NB", "E_0526", "A07"),
        (17122, 19123, "LF", "E_0544", "A04"),
        (17123, 19124, "LF", "E_0523", "A17"),
        (17123, 19124, "LF", "E_0533", "A07"),
        (17128, 19130, "LF", "E_0553", "A05"),
        (17129, 19131, "LF", "E_0540", "A03"),
        (17130, 19132, "NB", "E_0526", "A07"),
        (17130, 19132, "LF", "E_0533", "A07"),
        (17130, 19132, "MSB", "E_0527", "A03"),
        (17129, 19131, "MSB", "E_0539", "A03"),
        (17133, 19133, "LF", "E_0595", "A20"),
    ] {
        let mut state = state_for(NB_MP_ID, &[role]).await;
        if request == 17123 {
            let party = |id: &str, role: &str, primary| crate::config::PartyConfig {
                mp_id: id.into(),
                roles: vec![role.into()],
                primary,
                agency: None,
                as4: None,
            };
            let receiver_role = if tree == "E_0523" { "NB" } else { "MSB" };
            state.parties = Arc::new(
                crate::party_registry::MpIdRegistry::from_config(&[
                    party(NB_MP_ID, role, true),
                    party(MSB_MP_ID, receiver_role, false),
                ])
                .unwrap(),
            );
        }
        let wire = skeleton_wire(request, NB_MP_ID, MSB_MP_ID);
        let start = wire.find("UNH+").unwrap();
        let end = wire.find("UNZ+").unwrap();
        let message = wire[start..end].trim();
        let original = edi_energy::parse(message.as_bytes()).unwrap();
        let number = crate::adapters::document_number(&original).unwrap();
        let post = async |message: &str| {
            dispatch_command(
                &state,
                mako_engine::envelope::Akteur::System,
                mako_markt::commands::GPKE_CONFIGURATION_ORDER,
                &serde_json::json!({"message":message}),
            )
            .await
        };
        assert!(
            post(&wire).await.is_err(),
            "a full interchange is not an ORDERS body"
        );
        post(message)
            .await
            .unwrap_or_else(|e| panic!("issue {request}: {e:?} / {message}"));
        assert!(matches!(
            post(message).await,
            Err(DispatchError::DuplicateProcess { .. })
        ));
        let sent = outbox(&state, "ORDERS").await;
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].1["nachricht"], message);
        let answer_wire = skeleton_answering(answer, MSB_MP_ID, NB_MP_ID, number);
        let (head, rest) = answer_wire.split_once("AJT+").unwrap();
        let (_, tail) = rest.split_once('\'').unwrap();
        let reply = format!("{head}AJT+{code}+{tree}'{tail}");
        let dispatcher = EdifactIngestDispatcher::new(
            state.store.clone(),
            state.snapshot_store.clone(),
            100,
            state.tenant_id,
        );
        for (wire, matching) in [
            (
                reply.replace(&format!("RFF+ON:{number}"), "RFF+ON:UNRELATED"),
                false,
            ),
            (reply.replace(MSB_MP_ID, "9908888000001"), false),
            (reply.replace(NB_MP_ID, "9908888000001"), false),
            (reply.replace(tree, "E_1001"), false),
            (reply, true),
        ] {
            let msg = edi_energy::parse(wire.as_bytes()).unwrap();
            let result = dispatcher
                .dispatch(&msg, WORKFLOW_NAME, answer, time::OffsetDateTime::now_utc())
                .await;
            assert_eq!(
                matches!(result, Ok(IngestOutcome::Dispatched { .. })),
                matching,
                "{request}/{answer}: {result:?}"
            );
        }
        if request == 17130 && role == "NB" {
            use crate::ingest_dispatcher::IngestReceipt;
            let source = skeleton_wire(13027, MSB_MP_ID, NB_MP_ID);
            let wire = source
                .replace("RFF+AGI:REF13027", &format!("RFF+AGI:{number}"))
                .replace(
                    "QTY+220:100'",
                    "QTY+220:100'DTM+163:202610042200?+00:303'DTM+164:202610042215?+00:303'",
                )
                .replace("UNT+14+", "UNT+16+");
            let receiver = dispatcher
                .clone()
                .with_mp_id_registry(state.parties.clone());
            let receive = async |body: &str, key: &str| {
                let message = edi_energy::parse(body.as_bytes()).unwrap();
                receiver
                    .dispatch_with_receipt(
                        &message,
                        "gpke-messwerte",
                        13027,
                        time::OffsetDateTime::now_utc(),
                        Some(IngestReceipt::As4(key)),
                    )
                    .await
            };
            for bad in [
                wire.replace(number, "UNRELATED"),
                wire.replace(MSB_MP_ID, "9908888000001"),
                wire.replace("LOC+172+DE", "LOC+172+FR"),
            ] {
                assert!(matches!(
                    receive(&bad, "as4:gpke-wrong").await,
                    Ok(IngestOutcome::Skipped { .. }) | Err(_)
                ));
            }
            let result = receive(&wire, "as4:gpke-readings").await;
            assert!(
                matches!(result, Ok(IngestOutcome::Spawned { .. })),
                "{result:?}"
            );
            for (doc, key) in [
                (wire.clone(), "as4:gpke-readings"),
                (
                    wire.replace("UNH+1+", "UNH+2+")
                        .replace("UNT+16+1'", "UNT+16+2'"),
                    "as4:gpke-repeat",
                ),
            ] {
                let outcome = receive(&doc, key).await.unwrap();
                assert!(
                    matches!(
                        outcome,
                        IngestOutcome::Skipped {
                            reason: "receipt_already_dispatched",
                            ..
                        }
                    ),
                    "{key}: {outcome:?}"
                );
            }
            let entries = state.store.pending_now(100).await.unwrap();
            assert_eq!(
                entries.iter().filter(|m| m.payload["pid"] == 13027).count(),
                1
            );
        }
        for (status_pid, status, expected) in [
            (
                21043,
                "Z43+A02:E_0529",
                matches!(request, 17120 | 17121)
                    || (request == 17123 && tree == "E_0523")
                    || (request == 17130 && matches!(role, "NB" | "MSB")),
            ),
            (21044, "105", request == 17130 && role != "MSB"),
        ] {
            let skeleton = skeleton_wire(status_pid, MSB_MP_ID, NB_MP_ID);
            let start = skeleton.find("STS+").unwrap();
            let after = start + skeleton[start..].find('\'').unwrap();
            let with_status = format!(
                "{}STS+Z21+{status}{}",
                &skeleton[..start],
                &skeleton[after..]
            );
            let (before, tail) = with_status.split_once("RFF+AGI:").unwrap();
            let (_, tail) = tail.split_once('\'').unwrap();
            let status_wire = format!("{before}RFF+AGI:{number}'{tail}");
            for (wire, matching) in [
                (status_wire.replace("RFF+AGI:", "RFF+ON:"), false),
                (status_wire.replace(MSB_MP_ID, "9908888000001"), false),
                (status_wire, expected),
            ] {
                let msg = edi_energy::parse(wire.as_bytes()).unwrap();
                let result = dispatcher
                    .dispatch(
                        &msg,
                        WORKFLOW_NAME,
                        status_pid,
                        time::OffsetDateTime::now_utc(),
                    )
                    .await;
                assert_eq!(
                    matches!(result, Ok(IngestOutcome::Dispatched { .. })),
                    matching,
                    "{request} status {status_pid}: {result:?}"
                );
            }
        }
        let current = current_state::<mako_gpke::GpkeKonfigurationAenderungWorkflow>(
            &state,
            &issued_order_key(NB_MP_ID, MSB_MP_ID, number),
            WORKFLOW_NAME,
        )
        .await
        .unwrap();
        if answer == 19133 {
            assert!(matches!(
                current,
                mako_gpke::KonfigurationAenderungState::AnfrageGesendet(_)
            ));
        } else {
            assert!(
                matches!(current,mako_gpke::KonfigurationAenderungState::Beantwortet {accepted,..} if Some(accepted)==mako_pruefung::codes::lookup(tree,code).unwrap().ist_zustimmung())
            );
        }
    }
}

fn msbn_order_key(msba: &str, pid: u32, document: &str) -> String {
    use mako_service::market_reference::Direction;

    crate::orchestrator::market_reference::order(
        Direction::Outbound,
        (NB_MP_ID, "MSB"),
        (msba, "MSB"),
        document,
        pid,
    )
    .key("")
}

async fn send_msbn_order(
    state: &CommandsApiState,
    pid: u32,
    msba: &str,
    document: &str,
) -> Result<DispatchOutcome, DispatchError> {
    use mako_markt::commands::{
        WIM_GERAETEUEBERNAHME_BESTELLEN, WIM_GERAETEWECHSELABSICHT_ANZEIGEN,
    };
    let (command, mut body) = match pid {
        17009 => (
            WIM_GERAETEWECHSELABSICHT_ANZEIGEN,
            serde_json::json!({
                "melo_id": MELO_ID, "geraetewechseltermin": "2026-12-01",
                "umfang": "Z58", "geraete": [{ "geraeteart": "ZD4", "geraetenummern": ["1ESY1161234567"] }],
            }),
        ),
        17001 => (
            WIM_GERAETEUEBERNAHME_BESTELLEN,
            serde_json::json!({
                "angebotsnummer": "QUO-1", "ausfuehrungsdatum": "2026-12-01",
                "ansprechpartner": { "name": "Technik", "kommunikation": [{ "art": "telefon", "adresse": "+4922112345" }] },
                "positionen": ["1"],
            }),
        ),
        _ => panic!("unsupported test order {pid}"),
    };
    body["dokumentennummer"] = document.into();
    body["msba_mp_id"] = msba.into();
    body["sparte"] = "strom".into();
    dispatch_command(state, mako_engine::envelope::Akteur::System, command, &body).await
}

/// The MSBN's Gerätewechselabsicht leaves an ORDERS 17009 that passes its
/// profile, and the MSBA's 19016 echoing its `BGM` DE 1004 resumes the
/// process and ends it Abgelehnt.
#[tokio::test]
async fn the_msbn_sends_a_17009_and_a_19016_ends_it_abgelehnt() {
    use crate::ingest_dispatcher::{EdifactIngestDispatcher, IngestOutcome};
    use mako_wim::geraeteubernahme_msbn::{
        MsbnState, WORKFLOW_NAME, WimGeraeteubernahmeMsbnWorkflow,
    };
    let state = state_for(NB_MP_ID, &["MSB"]).await;
    send_msbn_order(&state, 17009, MSB_MP_ID, "GWA-4711")
        .await
        .expect("the 17009 is sent");
    let orders = outbox(&state, "ORDERS").await;
    assert_eq!(orders.len(), 1);
    assert_eq!(orders[0].1["pid"], 17_009);

    let msg =
        edi_energy::parse(skeleton_answering(19_016, MSB_MP_ID, NB_MP_ID, "GWA-4711").as_bytes())
            .expect("parses");
    let dispatcher = EdifactIngestDispatcher::new(
        Arc::clone(&state.store),
        state.snapshot_store.clone(),
        100,
        state.tenant_id,
    );
    let outcome = dispatcher
        .dispatch(&msg, WORKFLOW_NAME, 19_016, time::OffsetDateTime::now_utc())
        .await
        .expect("dispatch");
    assert!(
        matches!(outcome, IngestOutcome::Dispatched { .. }),
        "{outcome:?}"
    );
    let current = current_state::<WimGeraeteubernahmeMsbnWorkflow>(
        &state,
        &msbn_order_key(MSB_MP_ID, 17009, "GWA-4711"),
        WORKFLOW_NAME,
    )
    .await
    .expect("the process");
    assert!(
        matches!(current, MsbnState::Abgelehnt { .. }),
        "{current:?}"
    );
}

/// After a confirmed 17009 the MSBN records the Ausbau and sends the IFTSTA
/// 21036; the rendered message passes its AHB column (IFTSTA AHB Kap. 6.5)
/// and goes to the MSBA, and the 21036 window is closed by it.
#[tokio::test]
async fn the_msbn_reports_the_ausbau_with_a_21036_that_passes_its_profile() {
    use crate::ingest_dispatcher::EdifactIngestDispatcher;
    use mako_wim::geraeteubernahme_msbn::{
        MsbnState, WORKFLOW_NAME, WimGeraeteubernahmeMsbnWorkflow,
    };
    let state = state_for(NB_MP_ID, &["MSB"]).await;
    send_msbn_order(&state, 17009, MSB_MP_ID, "GWA-4712")
        .await
        .expect("the 17009 is sent");
    let address = serde_json::json!({
        "msba_mp_id": MSB_MP_ID, "absicht": "GWA-4712", "sparte": "strom",
    });
    let mut erfassen = address.clone();
    erfassen["ausgebaut_am"] = "2026-12-01T09:00:00Z".into();
    let unconfirmed = dispatch_command(
        &state,
        mako_engine::envelope::Akteur::System,
        "wim.geraeteausbau.erfassen",
        &erfassen,
    )
    .await;
    assert!(
        matches!(
            &unconfirmed,
            Err(DispatchError::Engine(mako_engine::error::EngineError::Workflow(
                mako_engine::error::WorkflowError::InvalidState { expected, .. }
            ))) if expected == "Bestaetigt"
        ),
        "an unconfirmed 17009 has no Ausbau: {unconfirmed:?}"
    );
    let msg =
        edi_energy::parse(skeleton_answering(19_015, MSB_MP_ID, NB_MP_ID, "GWA-4712").as_bytes())
            .expect("parses");
    EdifactIngestDispatcher::new(
        Arc::clone(&state.store),
        state.snapshot_store.clone(),
        100,
        state.tenant_id,
    )
    .dispatch(&msg, WORKFLOW_NAME, 19_015, time::OffsetDateTime::now_utc())
    .await
    .expect("the 19015 resumes the 17009");
    dispatch_command(
        &state,
        mako_engine::envelope::Akteur::System,
        "wim.geraeteausbau.erfassen",
        &erfassen,
    )
    .await
    .expect("the Ausbau is recorded");
    let mut melden = address.clone();
    melden["dokumentennummer"] = "GAB-1".into();
    dispatch_command(
        &state,
        mako_engine::envelope::Akteur::System,
        "wim.geraeteausbau.melden",
        &melden,
    )
    .await
    .expect("the 21036 passes the gate");
    let iftsta = outbox(&state, "IFTSTA").await;
    assert_eq!(iftsta.len(), 1, "{iftsta:?}");
    assert_eq!(iftsta[0].0, MSB_MP_ID);
    assert_eq!(iftsta[0].1["pid"], 21_036);
    let current = current_state::<WimGeraeteubernahmeMsbnWorkflow>(
        &state,
        &msbn_order_key(MSB_MP_ID, 17009, "GWA-4712"),
        WORKFLOW_NAME,
    )
    .await
    .expect("the process");
    assert!(
        matches!(&current, MsbnState::Bestaetigt { ausbau: Some(a), .. }
            if a.meldung.as_deref() == Some("GAB-1")),
        "{current:?}"
    );
}

/// The MSBN's Bestellung leaves an ORDERS 17001 and a 19001 confirms it.
#[tokio::test]
async fn the_msbn_orders_with_17001_and_a_19001_confirms_it() {
    use crate::ingest_dispatcher::EdifactIngestDispatcher;
    use mako_wim::geraeteubernahme_msbn::{
        MsbnState, WORKFLOW_NAME, WimGeraeteubernahmeMsbnWorkflow,
    };
    let state = state_for(NB_MP_ID, &["MSB"]).await;
    send_msbn_order(&state, 17001, MSB_MP_ID, "GUE-4711")
        .await
        .expect("the 17001 is sent");
    let msg =
        edi_energy::parse(skeleton_answering(19_001, MSB_MP_ID, NB_MP_ID, "GUE-4711").as_bytes())
            .expect("parses");
    EdifactIngestDispatcher::new(
        Arc::clone(&state.store),
        state.snapshot_store.clone(),
        100,
        state.tenant_id,
    )
    .dispatch(&msg, WORKFLOW_NAME, 19_001, time::OffsetDateTime::now_utc())
    .await
    .expect("dispatch");
    let current = current_state::<WimGeraeteubernahmeMsbnWorkflow>(
        &state,
        &msbn_order_key(MSB_MP_ID, 17001, "GUE-4711"),
        WORKFLOW_NAME,
    )
    .await
    .expect("the process");
    assert!(
        matches!(current, MsbnState::Bestaetigt { .. }),
        "{current:?}"
    );
}

/// ORDRSP AHB 1.1b chapters 4.9.2 and 4.10, pp. 43–48, identify the
/// original by the header ON, both market parties and the order it answers.
#[tokio::test]
async fn the_msbn_matches_each_reply_to_the_order_it_sent_to_that_msba() {
    use crate::ingest_dispatcher::{EdifactIngestDispatcher, IngestOutcome};
    use edi_energy::EdiEnergyMessage as _;
    use mako_wim::geraeteubernahme_msbn::WORKFLOW_NAME;

    let state = state_for(NB_MP_ID, &["MSB"]).await;
    let dispatcher = EdifactIngestDispatcher::new(
        Arc::clone(&state.store),
        state.snapshot_store.clone(),
        100,
        state.tenant_id,
    );
    let other = "9900777000002";
    let document = "ORD-73";
    let reply = |pid: u32, wire: String| {
        let dispatcher = &dispatcher;
        async move {
            let msg = edi_energy::parse(wire.as_bytes()).expect("parses ORDRSP");
            dispatcher
                .dispatch(&msg, WORKFLOW_NAME, pid, time::OffsetDateTime::now_utc())
                .await
        }
    };
    let mut ids = Vec::new();
    for (pid, msba) in [(17009, MSB_MP_ID), (17009, other), (17001, MSB_MP_ID)] {
        let DispatchOutcome::Spawned { process_id } = send_msbn_order(&state, pid, msba, document)
            .await
            .expect("independent order")
        else {
            panic!("expected a new order")
        };
        ids.push(process_id);
    }

    let mut transport_ids = std::collections::BTreeSet::new();
    for msg in state.store.pending_now(10).await.unwrap() {
        let wire =
            crate::orchestrator::edifact_renderer::render_to_wire_bytes(&msg, &state.parties)
                .unwrap();
        let edi_energy::AnyMessage::Orders(order) = edi_energy::parse(&wire.bytes).unwrap() else {
            panic!("expected ORDERS")
        };
        assert_eq!(order.bgm().unwrap().document_id.as_deref(), Some(document));
        assert!(transport_ids.insert(order.message_ref().to_owned()));
    }
    assert_eq!(transport_ids.len(), 3);

    for (sender, receiver, original) in [
        ("9900999000001", NB_MP_ID, document),
        (MSB_MP_ID, other, document),
        (MSB_MP_ID, NB_MP_ID, "ORD-74"),
    ] {
        let outcome = reply(19015, skeleton_answering(19015, sender, receiver, original))
            .await
            .expect("unmatched reply");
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
    let valid = skeleton_answering(19015, MSB_MP_ID, NB_MP_ID, document);
    for invalid in [
        valid.replacen("RFF+ON:", "RFF+ACW:", 1),
        valid.replacen("RFF+ON:", "RFF+ON:ORD-74'RFF+ON:", 1),
    ] {
        let msg = edi_energy::parse(invalid.as_bytes()).expect("parses ORDRSP");
        let err = crate::orchestrator::adapters::wim_geraeteubernahme_msbn_registry()
            .dispatch(&msg, &crate::ingest_dispatcher::detect_format_version(&msg))
            .expect_err("requires one header ON");
        assert!(err.to_string().contains("one SG1 RFF+ON"), "{err}");
        let outcome = reply(19015, invalid).await;
        assert!(
            matches!(
                outcome,
                Err(_)
                    | Ok(IngestOutcome::Skipped {
                        reason: crate::ingest_dispatcher::SKIP_REFUSED_AT_DOOR,
                        ..
                    })
            ),
            "{outcome:?}"
        );
    }
    for (pid, msba, expected) in [
        (19015, other, ids[1]),
        (19002, MSB_MP_ID, ids[2]),
        (19016, MSB_MP_ID, ids[0]),
    ] {
        let wire = skeleton_answering(pid, msba, NB_MP_ID, document);
        let outcome = reply(pid, wire.clone()).await.expect("addressed reply");
        assert!(
            matches!(outcome, IngestOutcome::Dispatched { process_id, .. } if process_id == expected),
            "{outcome:?}"
        );
        use mako_engine::event_store::EventStore as _;
        let history = state
            .store
            .load(&mako_engine::ids::StreamId::for_process(
                state.tenant_id,
                &expected,
            ))
            .await
            .unwrap();
        assert_eq!(history.len(), 2);
        let reference = crate::orchestrator::market_reference::received_order_event(&history[0])
            .expect("sent order");
        assert_eq!(reference.document, document);
        assert_eq!(reference.receiver.id, msba);
        assert_eq!(
            reference.pruefidentifikator.as_deref(),
            Some(if pid == 19002 { "17001" } else { "17009" })
        );
        assert_eq!(
            crate::orchestrator::market_reference::received_order_event(&history[1]),
            Some(reference)
        );
        let raw = edi_energy::parse(wire.as_bytes()).unwrap();
        let trailer = wire.split('\'').find(|s| s.starts_with("UNT+")).unwrap();
        let count = trailer.split('+').nth(1).unwrap();
        let retry = wire
            .replace(&format!("UNH+{}+", raw.message_ref()), "UNH+RETRY+")
            .replace(trailer, &format!("UNT+{count}+RETRY"));
        let outcome = reply(pid, retry).await.unwrap();
        assert!(
            matches!(outcome, IngestOutcome::Dispatched { process_id, .. } if process_id == expected),
            "{outcome:?}"
        );
        let bgm = wire.split('\'').find(|s| s.starts_with("BGM+")).unwrap();
        let mut elements: Vec<_> = bgm.split('+').collect();
        elements[2] = "ANOTHER-ANSWER";
        let err = reply(pid, wire.replacen(bgm, &elements.join("+"), 1))
            .await
            .expect_err("conflicting answer");
        assert!(err.to_string().contains("different answer"), "{err}");
    }
    assert!(matches!(
        send_msbn_order(&state, 17009, MSB_MP_ID, document).await,
        Err(DispatchError::DuplicateProcess { .. })
    ));
}

/// Render an outbox payload as the outbox worker does and hold it to the
/// pre-send gate; the wire text.
fn sendable_wire(message_type: &str, recipient: &str, payload: serde_json::Value) -> String {
    use edi_energy::EdiEnergyMessage as _;
    use mako_engine::ids::{ConversationId, CorrelationId, EventId, ProcessId, StreamId};
    let msg = mako_engine::outbox::OutboxMessage::new(
        StreamId::new("test"),
        ProcessId::new(),
        mako_engine::ids::TenantId::new(),
        CorrelationId::new(),
        ConversationId::new(),
        EventId::new(),
        message_type,
        recipient,
        payload,
    );
    let registry =
        crate::party_registry::MpIdRegistry::from_config(&[crate::config::PartyConfig {
            mp_id: NB_MP_ID.to_owned(),
            roles: Vec::new(),
            primary: true,
            agency: None,
            as4: None,
        }])
        .expect("registry");
    let wire = crate::orchestrator::edifact_renderer::render_to_wire_bytes(&msg, &registry)
        .expect("renders");
    let report = edi_energy::parse(&wire.bytes)
        .expect("parses")
        .validate_on_date(mako_fristen::heute())
        .expect("validation runs");
    let text = String::from_utf8_lossy(&wire.bytes).into_owned();
    assert!(
        report.is_sendable(),
        "the pre-send gate refuses it: {:?}\n{text}",
        report.sending_refusals().collect::<Vec<_>>()
    );
    text
}

/// **A command-sent 17011 is resumed by its 19005.** ORDERS AHB 1.1b Kap.
/// 4.12 (S. 83–87): `BGM+Z12`, `DTM+203`, `LOC+172` the Messlokation and one
/// `SG29 LIN+Z19` with `PIA+5+<code>:Z11` per Produkt; the MSB's ORDRSP names
/// the 17011 by its `BGM` DE 1004 in `SG1 RFF+ON`.
#[tokio::test]
async fn a_command_sent_17011_is_resumed_by_its_19005() {
    use crate::ingest_dispatcher::{EdifactIngestDispatcher, IngestOutcome};
    let state = state_for(NB_MP_ID, &["NB"]).await;
    let body = |msb: &str| {
        serde_json::json!({
            "besteller": "NB",
            "msb_mp_id": msb,
            "melo_id": MELO_ID,
            "ausfuehrungsdatum": "2026-12-01",
            "produkte": ["9991000002305", "9991000002321"],
            "dokumentennummer": "TA-4711",
        })
    };
    let send = |msb: &str| {
        let body = body(msb);
        let state = &state;
        async move {
            dispatch_command(
                state,
                mako_engine::envelope::Akteur::System,
                mako_markt::commands::WIM_TECHNIK_AENDERUNG_BESTELLEN,
                &body,
            )
            .await
        }
    };
    send(MSB_MP_ID).await.expect("the Bestellung is sent");
    let orders = outbox(&state, "ORDERS").await;
    assert_eq!(orders.len(), 1);
    let text = sendable_wire("ORDERS", MSB_MP_ID, orders[0].1.clone());
    assert!(text.contains("BGM+Z12+TA-4711"), "{text}");
    assert!(text.contains(&format!("LOC+172+{MELO_ID}")), "{text}");
    assert!(text.contains("LIN+1+Z19'PIA+5+9991000002305:Z11"), "{text}");
    assert!(text.contains("LIN+2+Z19'PIA+5+9991000002321:Z11"), "{text}");
    assert!(text.contains("RFF+Z13:17011"), "{text}");

    const OTHER_MSB: &str = "9900077000006";
    assert!(matches!(
        send(MSB_MP_ID).await,
        Err(DispatchError::DuplicateProcess { .. })
    ));
    let DispatchOutcome::Spawned { process_id: second } = send(OTHER_MSB).await.unwrap() else {
        panic!("second order")
    };
    let answer = |pid, msb| {
        let wire =
            skeleton_answering(pid, msb, NB_MP_ID, "TA-4711").replace("BGM+Z93+", "BGM+Z12+");
        let (head, tail) = wire.split_once("AJT+").unwrap();
        let (_, remaining) = tail.split_once('\'').unwrap();
        let code = if pid == 19_005 { "A02" } else { "A01" };
        format!("{head}AJT+{code}+E_0249'{remaining}")
    };
    let wire = answer(19_005, MSB_MP_ID);
    let msg = edi_energy::parse(wire.as_bytes()).expect("parses");
    let dispatcher = EdifactIngestDispatcher::new(
        Arc::clone(&state.store),
        state.snapshot_store.clone(),
        100,
        state.tenant_id,
    )
    .with_mp_id_registry(Arc::clone(&state.parties));
    for wrong in [
        skeleton_answering(19_005, GMSB_MP_ID, NB_MP_ID, "TA-4711").replace("BGM+Z93+", "BGM+Z12+"),
        wire.replace("AJT+A02+E_0249", "AJT+A02+E_0250"),
        wire.replace("AJT+A02+E_0249", "AJT+A01+E_0249"),
        wire.replace("BGM+Z12+", "BGM+Z93+"),
        wire.replace("RFF+ON:TA-4711'", "RFF+ON:TA-4712'"),
    ] {
        let response = edi_energy::parse(wrong.as_bytes()).expect("ORDRSP");
        let verdict = dispatcher
            .dispatch(
                &response,
                mako_wim::technik_aenderung::WORKFLOW_NAME,
                19_005,
                time::OffsetDateTime::now_utc(),
            )
            .await
            .unwrap();
        assert!(
            matches!(verdict, IngestOutcome::Skipped { .. }),
            "{verdict:?}: {wrong}"
        );
    }
    let outcome = dispatcher
        .dispatch(
            &msg,
            mako_wim::technik_aenderung::WORKFLOW_NAME,
            19_005,
            time::OffsetDateTime::now_utc(),
        )
        .await
        .expect("dispatch");
    assert!(
        matches!(outcome, IngestOutcome::Dispatched { .. }),
        "{outcome:?}"
    );
    let current = current_state::<mako_wim::WimTechnikAenderungWorkflow>(
        &state,
        &crate::orchestrator::market_reference::order(
            mako_service::market_reference::Direction::Outbound,
            (NB_MP_ID, "NB"),
            (MSB_MP_ID, "MSB"),
            "TA-4711",
            17_011,
        )
        .key(""),
        mako_wim::technik_aenderung::WORKFLOW_NAME,
    )
    .await
    .expect("the process");
    assert!(current.is_terminal(), "{current:?}");
    let rejected = answer(19_006, OTHER_MSB);
    let msg = edi_energy::parse(rejected.as_bytes()).unwrap();
    let result = dispatcher
        .dispatch(
            &msg,
            mako_wim::technik_aenderung::WORKFLOW_NAME,
            19_006,
            time::OffsetDateTime::now_utc(),
        )
        .await
        .unwrap();
    assert!(
        matches!(result, IngestOutcome::Dispatched{process_id, ..} if process_id == second),
        "{result:?}"
    );
    assert!(matches!(
        send(MSB_MP_ID).await,
        Err(DispatchError::DuplicateProcess { .. })
    ));
}

/// A weitere Energieflussrichtung names the Marktlokation in `SG3 RFF+Z18`
/// and its MSB in `SG2 NAD+DEB` (Bedingungen `[152]`/`[571]`); a Lieferant
/// cannot order it (Codeliste der Konfigurationen 1.4 Kap. 7, S. 58).
#[tokio::test]
async fn a_weitere_energieflussrichtung_names_the_marktlokation_and_its_msb() {
    let state = state_for(NB_MP_ID, &["NB", "LF"]).await;
    let body = |besteller: &str| {
        serde_json::json!({
            "besteller": besteller,
            "msb_mp_id": MSB_MP_ID,
            "melo_id": MELO_ID,
            "ausfuehrungsdatum": "2026-12-01",
            "produkte": ["9991000002305", "9991000002339"],
            "marktlokation": MALO_ID,
            "msb_marktlokation": "9900077000006",
        })
    };
    let refused = dispatch_command(
        &state,
        mako_engine::envelope::Akteur::System,
        mako_markt::commands::WIM_TECHNIK_AENDERUNG_BESTELLEN,
        &body("LF"),
    )
    .await
    .expect_err("an LF cannot order it");
    assert!(format!("{refused:?}").contains("Lieferant"), "{refused:?}");
    dispatch_command(
        &state,
        mako_engine::envelope::Akteur::System,
        mako_markt::commands::WIM_TECHNIK_AENDERUNG_BESTELLEN,
        &body("NB"),
    )
    .await
    .expect("the NB orders it");
    let orders = outbox(&state, "ORDERS").await;
    let text = sendable_wire("ORDERS", MSB_MP_ID, orders[0].1.clone());
    assert!(text.contains(&format!("RFF+Z18:{MALO_ID}")), "{text}");
    assert!(text.contains("NAD+DEB+9900077000006"), "{text}");
}

/// ORDERS AHB 1.1b ch. 4.8 `[38]`/`[525]` and ORDRSP ch. 4.8 `[527]`.
#[tokio::test]
async fn reading_complaint_matches_the_delivered_meter_register_and_its_rejection() {
    use crate::ingest_dispatcher::{EdifactIngestDispatcher, IngestOutcome};
    let state = state_for(NB_MP_ID, &["NB"]).await;
    let dispatcher = EdifactIngestDispatcher::new(
        state.store.clone(),
        state.snapshot_store.clone(),
        100,
        state.tenant_id,
    )
    .with_mp_id_registry(state.parties.clone());
    let receive = async |wire: &str, workflow, pid| {
        let message = edi_energy::parse(wire.as_bytes()).unwrap();
        dispatcher
            .dispatch(&message, workflow, pid, time::OffsetDateTime::now_utc())
            .await
    };
    let issue = async |full: &str| {
        let wire = &full[full.find("UNH+").unwrap()..full.find("UNZ+").unwrap()];
        dispatch_command(
            &state,
            mako_engine::envelope::Akteur::System,
            mako_markt::commands::GPKE_READING_COMPLAINT,
            &serde_json::json!({"message":wire}),
        )
        .await
    };
    let order = skeleton_wire(17113, NB_MP_ID, MSB_MP_ID)
        .replace("IMD++Z11", "IMD++Z12")
        .replace("9991000002082:SRW", "1-1?:1.8.0:SRW")
        .replace("RFF+ACW:REF17113", "RFF+ACW:DOK13017")
        .replace(
            "DTM+163:202609302200?+00:303'DTM+164:202609302200?+00:303'",
            "DTM+7:202609302200?+00:303'",
        )
        .replace("UNT+19", "UNT+18");
    assert!(issue(&order).await.is_err());
    let delivered = skeleton_wire(13017, MSB_MP_ID, NB_MP_ID);
    let known = receive(&delivered, mako_gpke::messwerte::WORKFLOW_NAME, 13017).await;
    assert!(
        matches!(known, Ok(IngestOutcome::Spawned { .. })),
        "{known:?}"
    );
    for invalid in [
        order.replace("DTM+7:202609302200", "DTM+7:202610012200"),
        order.replace("DOK13017", "OTHERMETER"),
        order.replace("1-1?:1.8.0", "1-1?:2.8.0"),
        order
            .replace("RFF+ACW:DOK13017'", "")
            .replace("FTX+Z04'", "FTX+Z04'RFF+ACW:DOK13017'"),
        order.replace(MSB_MP_ID, "9908888000001"),
        order.replace("DE00056266802AO6G56M11SN51G21M24S", MALO_ID),
    ] {
        assert!(issue(&invalid).await.is_err(), "{invalid}");
    }
    issue(&order)
        .await
        .unwrap_or_else(|e| panic!("{e:?}: {order}"));
    // The Reklamation leaves as its 17113 column admits it.
    let sent_17113 = async |number: &str| {
        use edi_energy::EdiEnergyMessage as _;
        let sent: Vec<_> = outbox(&state, "ORDERS")
            .await
            .into_iter()
            .filter(|(to, payload)| {
                to == MSB_MP_ID
                    && payload["nachricht"].as_str().is_some_and(|n| {
                        n.split('\'').any(|segment| {
                            segment.starts_with("BGM+") && segment.ends_with(&format!("+{number}"))
                        })
                    })
            })
            .collect();
        let [(to, payload)] = sent.as_slice() else {
            panic!("{number}: {sent:?}");
        };
        let text = sendable_wire("ORDERS", to, payload.clone());
        assert_eq!(
            edi_energy::parse(text.as_bytes())
                .expect("the sent Reklamation parses")
                .detect_pruefidentifikator()
                .ok()
                .map(|p| p.as_u32()),
            Some(17113),
            "{text}"
        );
        text
    };
    let text = sent_17113("DOK17113").await;
    assert!(text.contains("RFF+ACW:DOK13017'"), "{text}");
    assert!(text.contains("FTX+Z04'"), "{text}");
    let reply = skeleton_answering(19114, MSB_MP_ID, NB_MP_ID, "DOK17113")
        .replace("IMD++Z11", "IMD++Z12")
        .replace("AJT+X+", "AJT+Z54+");
    for invalid in [
        reply.replace("DOK17113", "OTHER"),
        reply.replace("Z12", "Z11"),
        reply.replace("S_0076", "S_0078"),
        reply.replace("Z54", "UNKNOWN"),
        reply.replace(MSB_MP_ID, "9908888000001"),
        reply.replace(NB_MP_ID, "9908888000001"),
    ] {
        let result = receive(&invalid, mako_gpke::datenabruf::WORKFLOW_NAME, 19114).await;
        assert!(
            matches!(result, Err(_) | Ok(IngestOutcome::Skipped { .. })),
            "{result:?}: {invalid}"
        );
    }
    let valid = receive(&reply, mako_gpke::datenabruf::WORKFLOW_NAME, 19114).await;
    assert!(
        matches!(valid, Ok(IngestOutcome::Dispatched { .. })),
        "{valid:?}: {reply}"
    );
    let settled = current_state::<mako_gpke::GpkeDatenabrufWorkflow>(
        &state,
        &mako_service::market_reference::document_key(17113, NB_MP_ID, MSB_MP_ID, "DOK17113"),
        mako_gpke::datenabruf::WORKFLOW_NAME,
    )
    .await
    .unwrap();
    assert!(
        matches!(settled,mako_gpke::DatenabrufState::Abgelehnt{answer:Some(answer),..} if answer.code=="Z54" && answer.codeliste.as_deref()==Some("S_0076"))
    );
    let missing = order
        .replace("DOK17113", "MISSING")
        .replace("RFF+ACW:DOK13017'", "")
        .replace("FTX+Z04", "FTX+Z06")
        .replace("UNT+18", "UNT+17");
    issue(&missing)
        .await
        .unwrap_or_else(|e| panic!("{e:?}: {missing}"));
    let text = sent_17113("MISSING").await;
    assert!(!text.contains("RFF+ACW"), "{text}");
    assert!(text.contains("FTX+Z06'"), "{text}");
    let corrected = delivered
        .replace("DOK13017", "CORRECTED")
        .replace("RFF+Z13:13017'", "RFF+AGI:MISSING'RFF+Z13:13017'")
        .replace("UNT+15", "UNT+16");
    for invalid in [
        corrected.replace("MISSING", "UNKNOWN"),
        corrected.replace("1-1?:1.8.0", "1-1?:2.8.0"),
        corrected.replace("DTM+7:202609302200", "DTM+7:202609302300"),
    ] {
        assert!(
            matches!(
                receive(&invalid, mako_gpke::messwerte::WORKFLOW_NAME, 13017).await,
                Err(_) | Ok(IngestOutcome::Skipped { .. })
            ),
            "{invalid}"
        );
    }
    let fixed = receive(&corrected, mako_gpke::messwerte::WORKFLOW_NAME, 13017).await;
    assert!(
        matches!(fixed, Ok(IngestOutcome::Dispatched { .. })),
        "{fixed:?}"
    );
}

#[tokio::test]
async fn reading_complaint_reaches_an_msb_only_for_its_issued_delivery() {
    use crate::ingest_dispatcher::{EdifactIngestDispatcher, IngestOutcome};
    use mako_gpke::datenabruf_msb::WORKFLOW_NAME;
    let state = state_for(MSB_MP_ID, &["MSB"]).await;
    let dispatcher = EdifactIngestDispatcher::new(
        state.store.clone(),
        state.snapshot_store.clone(),
        100,
        state.tenant_id,
    )
    .with_mp_id_registry(state.parties.clone());
    let receive = async |wire: &str| {
        let msg = edi_energy::parse(wire.as_bytes()).unwrap();
        dispatcher
            .dispatch(&msg, WORKFLOW_NAME, 17113, time::OffsetDateTime::now_utc())
            .await
    };
    seed_werte_anfrage(&state, 17102, "7", "Z11").await;
    dispatch_command(&state,mako_engine::envelope::Akteur::System,mako_markt::commands::GPKE_DATENABRUF_WERTE_SENDEN,&serde_json::json!({"order": reading_reference(17_102),"werte":[{"quantity_kwh":"1.250","dtm_from":"202611012300+00","dtm_to":"202611012315+00","obis_code":"1-1:1.29.0"}]})).await.unwrap();
    let pending = state
        .store
        .pending_now(100)
        .await
        .unwrap()
        .into_iter()
        .find(|entry| entry.message_type.as_ref() == "MSCONS")
        .unwrap();
    let wire = crate::edifact_renderer::render_to_wire_bytes(&pending, &state.parties).unwrap();
    let sent = edi_energy::parse(&wire.bytes).unwrap();
    let document = crate::adapters::document_number(&sent).unwrap();
    let complaint = skeleton_wire(17113, NB_MP_ID, MSB_MP_ID)
        .replace("REF17113", document)
        .replace("9991000002082:SRW", "1-1?:1.29.0:SRW")
        .replace("DTM+163:202609302200", "DTM+163:202611012300")
        .replace("DTM+164:202609302200", "DTM+164:202611012315");
    for invalid in [
        complaint.replace("DTM+163:202611012300", "DTM+163:202611012245"),
        complaint.replace(document, "OTHER"),
        complaint.replace("1-1?:1.29.0", "1-1?:2.29.0"),
        complaint.replace(NB_MP_ID, "9908888000001"),
    ] {
        assert!(
            matches!(
                receive(&invalid).await,
                Err(_) | Ok(IngestOutcome::Skipped { .. })
            ),
            "{invalid}"
        );
    }
    let issued = receive(&complaint).await;
    assert!(
        matches!(issued, Ok(IngestOutcome::Spawned { .. })),
        "{issued:?}: {complaint}"
    );
    let repeated = complaint
        .replace("UNH+1+", "UNH+2+")
        .replace("UNT+19+1", "UNT+19+2");
    let retry = receive(&repeated).await;
    assert!(
        matches!(
            retry,
            Ok(IngestOutcome::Skipped {
                reason: "receipt_already_dispatched",
                ..
            })
        ),
        "{retry:?}"
    );
}

/// MSCONS AHB 3.2 ch. 6.2, p. 18 and ch. 12.3, pp. 135–136.
#[tokio::test]
async fn reading_complaint_melo_energy_correction_names_the_original_register_delivery() {
    use crate::ingest_dispatcher::{EdifactIngestDispatcher, IngestOutcome};
    let state = state_for(NB_MP_ID, &["NB"]).await;
    let dispatcher = EdifactIngestDispatcher::new(
        state.store.clone(),
        state.snapshot_store.clone(),
        100,
        state.tenant_id,
    )
    .with_mp_id_registry(state.parties.clone());
    let receive = async |wire: &str, pid| {
        let msg = edi_energy::parse(wire.as_bytes()).unwrap();
        dispatcher
            .dispatch(
                &msg,
                mako_gpke::messwerte::WORKFLOW_NAME,
                pid,
                time::OffsetDateTime::now_utc(),
            )
            .await
    };
    let original = skeleton_wire(13017, MSB_MP_ID, NB_MP_ID);
    let corrected = skeleton_wire(13019, MSB_MP_ID, NB_MP_ID)
        .replace("RFF+Z13:13019'", "RFF+AGI:DOK13017'RFF+Z13:13019'")
        .replace("DTM+163:202609302200", "DTM+163:202609302145")
        .replace("UNT+15", "STS+Z34++ZA3'UNT+17");
    assert!(matches!(
        receive(&corrected, 13019).await,
        Err(_) | Ok(IngestOutcome::Skipped { .. })
    ));
    let orig = receive(&original, 13017).await;
    assert!(
        matches!(orig, Ok(IngestOutcome::Spawned { .. })),
        "{orig:?}"
    );
    for invalid in [
        corrected
            .replace("RFF+AGI:DOK13017'", "")
            .replace("UNT+17", "UNT+16"),
        corrected.replace("DOK13017", "NOT-THE-READING"),
        corrected.replace("DTM+164:202609302200", "DTM+164:202609302230"),
        corrected
            .replace("STS+Z34++ZA3'", "")
            .replace("UNT+17", "UNT+16"),
        corrected.replace(MSB_MP_ID, "9908888000001"),
        corrected.replace(NB_MP_ID, "9908888000001"),
    ] {
        let result = receive(&invalid, 13019).await;
        assert!(
            matches!(result, Err(_) | Ok(IngestOutcome::Skipped { .. })),
            "{result:?} {invalid}"
        );
    }
    let accepted = receive(&corrected, 13019).await;
    assert!(
        matches!(accepted, Ok(IngestOutcome::Spawned { .. })),
        "{accepted:?}: {corrected}"
    );
    let retry = receive(
        &corrected
            .replace("UNH+1+", "UNH+8+")
            .replace("UNT+17+1", "UNT+17+8"),
        13019,
    )
    .await;
    assert!(
        matches!(
            retry,
            Ok(IngestOutcome::Skipped {
                reason: "receipt_already_dispatched",
                ..
            })
        ),
        "{retry:?}"
    );
}

/// MSCONS AHB 3.2 ch. 6–7, `[553]`. An AGI for a Reklamation must match its product, point, OBIS and period.
#[tokio::test]
async fn reading_complaint_interval_deliveries_match_the_requested_point_and_register() {
    use crate::ingest_dispatcher::{EdifactIngestDispatcher, IngestOutcome};
    for (pid, product, point, old_length, new_length) in [
        (13016, "Z35", MALO_ID, 13, 16),
        (13019, "Z35", MALO_ID, 15, 16),
        (13018, "Z11", MELO_ID, 17, 18),
        (13025, "Z11", MALO_ID, 17, 18),
    ] {
        let state = state_for(LF_MP_ID, &["LF"]).await;
        let dispatcher = EdifactIngestDispatcher::new(
            state.store.clone(),
            state.snapshot_store.clone(),
            100,
            state.tenant_id,
        )
        .with_mp_id_registry(state.parties.clone());
        let order = skeleton_wire(17113, LF_MP_ID, MSB_MP_ID)
            .replace("IMD++Z11", &format!("IMD++{product}"))
            .replace("RFF+ACW:REF17113'", "")
            .replace(MELO_ID, point)
            .replace("9991000002082:SRW", "1-1?:1.8.0:SRW")
            .replace("FTX+Z04", "FTX+Z06")
            .replace("DTM+163:202609302200", "DTM+163:202609292200")
            .replace("UNT+19", "UNT+18");
        let body = &order[order.find("UNH+").unwrap()..order.find("UNZ+").unwrap()];
        dispatch_command(
            &state,
            mako_engine::envelope::Akteur::System,
            mako_markt::commands::GPKE_READING_COMPLAINT,
            &serde_json::json!({"message":body}),
        )
        .await
        .unwrap_or_else(|e| panic!("{pid}: {e:?}"));
        let mut correction = skeleton_wire(pid, MSB_MP_ID, LF_MP_ID)
            .replace(
                &format!("RFF+Z13:{pid}"),
                &format!("RFF+AGI:DOK17113'RFF+Z13:{pid}"),
            )
            .replace(&format!("UNT+{old_length}+"), &format!("UNT+{new_length}+"))
            .replace("LOC+172'", &format!("LOC+172+{point}'"))
            .replace("LOC+172+41373559241'", &format!("LOC+172+{point}'"))
            .replace(&format!("LOC+172+{MELO_ID}'"), &format!("LOC+172+{point}'"))
            .replace("DTM+163:202609302200", "DTM+163:202609292200");
        if pid == 13016 {
            correction = correction.replace(
                "QTY+220:100'",
                "QTY+220:100'DTM+163:202609292200?+00:303'DTM+164:202609302200?+00:303'",
            );
        }
        let receive = async |wire: &str| {
            let msg = edi_energy::parse(wire.as_bytes()).unwrap();
            dispatcher
                .dispatch(
                    &msg,
                    mako_gpke::messwerte::WORKFLOW_NAME,
                    pid,
                    time::OffsetDateTime::now_utc(),
                )
                .await
        };
        let crossed = receive(&correction.replace("1-1?:1.8.0", "1-1?:2.8.0")).await;
        assert!(
            matches!(crossed, Err(_) | Ok(IngestOutcome::Skipped { .. })),
            "{pid}: {crossed:?}"
        );
        let correct = receive(&correction).await;
        assert!(
            matches!(correct, Ok(IngestOutcome::Dispatched { .. })),
            "{pid}: {correct:?}: {correction}"
        );
    }
}

#[tokio::test]
async fn control_answers_require_one_addressed_process_and_positive_execution_evidence() {
    use mako_engine::types::MarktpartnerCode;
    use mako_wim::steuerungsauftrag::{LocationId, WORKFLOW_NAME};
    use serde_json::json;
    let state = state_for(MSB_MP_ID, &["MSB"]).await;
    let tx = "control-ref";
    for sender in [NB_MP_ID, LF_MP_ID] {
        seed::<WimSteuerungsauftragWorkflow>(
            &state,
            WORKFLOW_NAME,
            SteuerungsauftragCommand::ReceiveInitialZustand {
                tx_id: tx.to_owned(),
                sender_mp_id: MarktpartnerCode::new(sender),
                location_id: LocationId::Nelo(
                    mako_markt::domain::NeloId::try_from("E0000000001").unwrap(),
                ),
                execution_time_from: "2026-10-12T06:00:00Z".into(),
            },
            tx,
        )
        .await;
    }
    let candidates = state
        .store
        .as_process_registry()
        .lookup_correlated(state.tenant_id, tx)
        .await
        .unwrap();
    let [one, _] = candidates.as_slice() else {
        panic!("two controls must share the transaction ID");
    };
    let id = one.process_id;
    for positive in [false, true] {
        assert!(matches!(
            dispatch_steuerungsauftrag_endantwort(
                &state,
                &json!({"tx_id":tx,"reference_id":"executed"}),
                positive
            )
            .await,
            Err(DispatchError::AmbiguousProcess { ref candidates, .. })
                if candidates.len() == 2 && candidates.contains(&id)
        ));
        assert!(matches!(
            dispatch_steuerungsauftrag_endantwort(
                &state,
                &json!({"tx_id":"other","process_id":id,"reference_id":"executed"}),
                positive
            )
            .await,
            Err(DispatchError::ProcessNotFound { .. })
        ));
    }
    let mut body = json!({"tx_id":tx,"process_id":id});
    assert!(matches!(
        dispatch_steuerungsauftrag_endantwort(&state, &body, true).await,
        Err(DispatchError::InvalidPayload(_))
    ));
    body["reference_id"] = json!("msb-42");
    let answer = als(
        mako_engine::envelope::Akteur::System,
        dispatch_steuerungsauftrag_endantwort(&state, &body, true),
    )
    .await
    .unwrap();
    assert!(matches!(answer, DispatchOutcome::Dispatched { process_id } if process_id == id));
}

/// WiM Teil 1 Kap. 3.1.2 Nr. 3, 5 and 6 (S. 46–48), as the MSBA receives
/// them over the wire: after its confirmed 17009 the MSBN's 21010 advances
/// that chain and only that chain, a 21010 for another Messlokation stays an
/// independent notice, and the Zählerstand MSCONS 13017 is recorded on the
/// chain — unanchored until the 21036 names the Ausbau, then measured on its
/// original receipt (SR-1402).
#[tokio::test]
async fn the_msba_records_the_nachlauf_of_its_confirmed_17009_over_the_wire() {
    use crate::ingest_dispatcher::{EdifactIngestDispatcher, IngestOutcome};
    use mako_engine::registry::ProcessRegistry as _;
    use mako_wim::geraeteubernahme::{
        GeraeteubernahmeState, WORKFLOW_NAME, WimGeraeteubernahmeWorkflow, ZaehlerstandBefund,
        wechsel_key,
    };

    // The MSBN announces the Gerätewechsel; its rendered ORDERS is the wire.
    let msbn = state_for(NB_MP_ID, &["MSB"]).await;
    send_msbn_order(&msbn, 17009, MSB_MP_ID, "GWA-4720")
        .await
        .expect("the 17009 is sent");
    let orders = msbn
        .store
        .pending_now(100)
        .await
        .expect("outbox")
        .into_iter()
        .find(|m| m.message_type.as_ref() == "ORDERS")
        .expect("an ORDERS");
    let wire = crate::edifact_renderer::render_to_wire_bytes(&orders, &msbn.parties)
        .expect("the 17009 renders");
    let anzeige = edi_energy::parse(&wire.bytes).expect("parses");

    // The MSBA is the previous operator of the Messlokation.
    let mut msba = state_for(MSB_MP_ID, &["MSB"]).await;
    msba.parties = Arc::new(
        crate::party_registry::MpIdRegistry::from_config(&[crate::config::PartyConfig {
            mp_id: MSB_MP_ID.to_owned(),
            roles: vec!["MSB".to_owned(), "AMSB".to_owned()],
            primary: true,
            agency: None,
            as4: None,
        }])
        .expect("registry"),
    );
    let receiver = EdifactIngestDispatcher::new(
        Arc::clone(&msba.store),
        msba.snapshot_store.clone(),
        100,
        msba.tenant_id,
    )
    .with_mp_id_registry(msba.parties.clone());
    let at = |s: &str| {
        time::OffsetDateTime::parse(s, &time::format_description::well_known::Rfc3339)
            .expect("instant")
    };
    let outcome = receiver
        .dispatch(&anzeige, WORKFLOW_NAME, 17009, at("2026-11-09T09:00:00Z"))
        .await
        .expect("the 17009 is received");
    assert!(
        matches!(outcome, IngestOutcome::Spawned { .. }),
        "{outcome:?}"
    );
    let [identity] = <[_; 1]>::try_from(
        msba.store
            .as_process_registry()
            .lookup_correlated(msba.tenant_id, &wechsel_key(MSB_MP_ID, MELO_ID))
            .await
            .expect("the chain index"),
    )
    .expect("one chain under MSBA and Messlokation");
    let chain = mako_engine::process::Process::<WimGeraeteubernahmeWorkflow, _>::from_identity(
        Arc::clone(&msba.store),
        identity.clone(),
    );
    let antwort = |pid: u32, nummer: &str| {
        serde_json::json!({
            "msbn_mp_id": NB_MP_ID, "pid": pid, "dokumentennummer": nummer, "antwort_code": "ZB4",
        })
    };
    for (body, why) in [
        (antwort(17009, "GWA-OTHER"), "an ORDERS never received"),
        (antwort(17001, "GWA-4720"), "the 17009 answered as a 17001"),
    ] {
        let refused = dispatch_command(
            &msba,
            mako_engine::envelope::Akteur::System,
            "wim.geraeteuebernahme.beantworten",
            &body,
        )
        .await;
        assert!(
            matches!(refused, Err(DispatchError::ProcessNotFound { .. })),
            "{why}: {refused:?}"
        );
    }
    let confirmed = dispatch_command(
        &msba,
        mako_engine::envelope::Akteur::System,
        "wim.geraeteuebernahme.beantworten",
        &antwort(17009, "GWA-4720"),
    )
    .await
    .expect("the MSBA confirms with 19015");
    assert!(
        matches!(confirmed, DispatchOutcome::Dispatched { process_id } if process_id == identity.process_id),
        "{confirmed:?}"
    );
    let ordrsp = outbox(&msba, "ORDRSP").await;
    assert_eq!(ordrsp.len(), 1, "{ordrsp:?}");
    assert_eq!(
        (ordrsp[0].0.as_str(), &ordrsp[0].1["pid"]),
        (NB_MP_ID, &serde_json::json!(19_015))
    );
    let nachlauf = || async {
        match chain.state().await.expect("state") {
            GeraeteubernahmeState::Beantwortet(data) => data.nachlauf,
            other => panic!("the confirmed 17009 stays Beantwortet: {other:?}"),
        }
    };
    let deliver = |pid: u32, wire: String, name: &'static str, received: &'static str| {
        let receiver = &receiver;
        async move {
            let msg = edi_energy::parse(wire.as_bytes()).expect("parses");
            receiver
                .dispatch(&msg, name, pid, at(received))
                .await
                .unwrap_or_else(|e| panic!("{pid}: {e}"))
        }
    };
    let iftsta = |pid: u32, dokument: &str, location: &str| {
        skeleton_wire(pid, NB_MP_ID, MSB_MP_ID)
            .replace(&format!("DOK{pid}"), dokument)
            .replace(MELO_ID, location)
            .replace("DTM+137:202609302200", "DTM+137:202612010930")
            .replace("DTM+293:202609302200", "DTM+293:202612010900")
    };

    // A 21010 for another Messlokation is no step of this chain.
    let fremd = deliver(
        21010,
        iftsta(21010, "UEB-FREMD", "DE00056266802AO6G56M11SN51G21M25T"),
        "wim-device-change",
        "2026-12-01T10:00:00Z",
    )
    .await;
    assert!(
        matches!(&fremd, IngestOutcome::Spawned { process_id, .. } if *process_id != identity.process_id),
        "an independent notice: {fremd:?}"
    );
    assert_eq!(nachlauf().await.uebernahme, None);

    let eigen = deliver(
        21010,
        iftsta(21010, "UEB-1", MELO_ID),
        "wim-device-change",
        "2026-12-01T10:05:00Z",
    )
    .await;
    assert!(
        matches!(&eigen, IngestOutcome::Dispatched { process_id, .. } if *process_id == identity.process_id),
        "{eigen:?}"
    );
    assert_eq!(nachlauf().await.uebernahme.as_deref(), Some("UEB-1"));

    // A reading of another Messlokation is no step of this chain either.
    let fremd = skeleton_wire(13017, NB_MP_ID, MSB_MP_ID)
        .replace("DOK13017", "ZST-FREMD")
        .replace(MELO_ID, "DE00056266802AO6G56M11SN51G21M25T");
    assert!(fremd.contains("LOC+172+DE00056266802AO6G56M11SN51G21M25T"));
    deliver(13017, fremd, "gpke-messwerte", "2026-12-02T08:00:00Z").await;
    assert!(nachlauf().await.zaehlerstand.is_none());

    // The Zählerstand before the 21036 has no anchor yet.
    deliver(
        13017,
        skeleton_wire(13017, NB_MP_ID, MSB_MP_ID).replace("DOK13017", "ZST-1"),
        "gpke-messwerte",
        "2026-12-02T09:00:00Z",
    )
    .await;
    let stand = nachlauf()
        .await
        .zaehlerstand
        .expect("the 13017 is on the chain");
    assert_eq!((stand.pid, stand.dokument.as_str()), (13_017, "ZST-1"));
    assert_eq!(stand.received_at, at("2026-12-02T09:00:00Z"));
    assert_eq!(stand.befund, ZaehlerstandBefund::Unverankert);

    // The 21036 anchors it: measured on the 13017's own receipt.
    let ausbau = deliver(
        21036,
        iftsta(21036, "AUS-1", MELO_ID),
        "wim-device-change",
        "2026-12-03T09:00:00Z",
    )
    .await;
    let recorded = nachlauf().await;
    assert_eq!(
        recorded.ausbau.map(|a| a.dokument).as_deref(),
        Some("AUS-1"),
        "{ausbau:?}"
    );
    let befund = recorded.zaehlerstand.expect("still recorded").befund;
    assert!(
        matches!(befund, ZaehlerstandBefund::Fristgerecht { faellig_am } if faellig_am >= time::macros::date!(2026 - 12 - 02)),
        "{befund:?}"
    );
}

/// The visit a confirmed 17011 owes, over every seam it crosses: makod's
/// notices through marktd's fan-out into processd, and processd's report back
/// into the command that sends the IFTSTA.
#[tokio::test]
#[ignore = "requires PostgreSQL via Docker"]
async fn a_confirmed_17011_reaches_processd_and_its_result_the_market() {
    use processd::feld::{ergebnis, ingest, model::Rolle, pg};
    use processd::obs::{pg::PgProcessProjectionRepository, project};

    let state = state_for(MSB_MP_ID, &["MSB"]).await;
    let tenant = state.tenant.as_str();
    let (pool, _container) = mako_test_support::postgres::postgres(4).await;
    processd::pg::MIGRATOR.run(&pool).await.unwrap();
    mako_service::outbox::ensure_schema(&pool).await.unwrap();
    let obs = project::ObsState {
        repo: PgProcessProjectionRepository::new(pool.clone()),
        tenant: tenant.into(),
        verbundene_lieferanten: Arc::default(),
    };
    let forward = async |kind: &str| {
        let entries = state.store.pending_now(100).await.unwrap();
        let entry = entries
            .iter()
            .find(|e| e.message_type.as_ref() == kind)
            .unwrap_or_else(|| panic!("makod says {kind}"));
        let event = crate::erp_adapter::erp_event(entry).unwrap().unwrap();
        let event: marktd::events::InboundMakoEvent =
            serde_json::from_value(crate::erp_adapter::cloud_event_json(event).unwrap()).unwrap();
        let event = serde_json::to_value(marktd::events::forward(event, tenant)).unwrap();
        project::project(&obs, &event).await.expect("projects");
        ingest::ingest(&pool, tenant, &event).await.expect("reads")
    };

    seed_technik_auftrag(&state).await;
    assert!(!forward("ProcessInitiated").await, "nobody goes yet");
    dispatch_command(
        &state,
        mako_engine::envelope::Akteur::System,
        mako_markt::commands::WIM_TECHNIK_AENDERUNG_BEANTWORTEN,
        &technik_antwort("NB", "A02"),
    )
    .await
    .unwrap();
    assert!(forward("ProcessAnswered").await);

    let msb = &[Rolle::Msb];
    let (orders, _) = pg::liste(&pool, tenant, msb, &pg::Auswahl::default(), 10)
        .await
        .unwrap();
    let [order] = orders.as_slice() else {
        panic!("one visit, not {orders:?}");
    };
    assert_eq!(order.einsatzort.melo_id.as_deref(), Some(MELO_ID));
    assert_eq!(order.auftragsreferenz.as_deref(), Some("TECH-4711"));
    assert!(order.produkte[0].bezeichnung.is_some(), "{order:?}");
    let result = ergebnis::pruefen(
        order.art,
        serde_json::json!({
            "ausgang": "gescheitert", "besuch_am": "2027-01-01", "bericht": "MT-1",
            "grund": "kein_zugang",
        }),
    )
    .unwrap();
    pg::berichten(&pool, tenant, msb, order.id, &result)
        .await
        .unwrap();
    let command: serde_json::Value =
        sqlx::query_scalar("SELECT envelope FROM event_outbox WHERE kind = 'command'")
            .fetch_one(&pool)
            .await
            .unwrap();
    let body: ErpCommand = serde_json::from_value(command["body"].clone())
        .unwrap_or_else(|e| panic!("{e}: {command}"));
    assert_eq!(
        body.command,
        mako_markt::commands::WIM_TECHNIK_AUSFUEHRUNG_MELDEN
    );
    super::als(
        mako_engine::envelope::Akteur::System,
        super::msb_antworten::dispatch_wim_execution(
            &state,
            &body.payload,
            time::macros::date!(2027 - 01 - 04),
        ),
    )
    .await
    .expect("makod takes the report");
    let iftsta = outbox(&state, "IFTSTA").await;
    assert_eq!(iftsta.len(), 1);
    assert_eq!(iftsta[0].1["pid"], 21027);
    assert!(
        forward("ProcessCompleted").await,
        "its own outcome is known"
    );
}
