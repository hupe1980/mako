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
            },
            validation_passed: true,
            validation_errors: vec![],
        },
        &auftrag_key(NB_MP_ID, "TECH-4711"),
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
        &mako_wim::technik_aenderung::auftrag_key(NB_MP_ID, "TECH-4711"),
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

async fn seed_werte_anfrage(state: &CommandsApiState, pid: u32, bgm: &str, leistung: &str) {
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
                empfaenger: MarktpartnerCode::new(MSB_MP_ID),
                bgm: bgm.to_owned(),
                leistung: Some(leistung.to_owned()),
                dokumentennummer: format!("DOK{pid}"),
                lokation_id: MELO_ID.to_owned(),
                message_ref: MessageRef::new("UNH-W"),
            },
            validation_passed: true,
            validation_errors: vec![],
        },
        &anfrage_key(NB_MP_ID, &format!("DOK{pid}")),
    )
    .await;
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
            "anfragender_mp_id": NB_MP_ID,
            "dokumentennummer": format!("DOK{pid}"),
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
    let body = serde_json::json!({
        "anfragender_mp_id": NB_MP_ID,
        "dokumentennummer": "DOK17102",
        "werte": [
            { "quantity_kwh": "1.250", "dtm_from": "202611012300+00",
              "dtm_to": "202611012315+00", "obis_code": "1-1:1.29.0" },
            { "quantity_kwh": "1.500", "dtm_from": "202611012315+00",
              "dtm_to": "202611012330+00", "obis_code": "1-1:1.29.0" },
        ],
    });
    dispatch_command(
        &state,
        mako_engine::envelope::Akteur::System,
        mako_markt::commands::GPKE_DATENABRUF_WERTE_SENDEN,
        &body,
    )
    .await
    .expect("the values go out");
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
    assert_eq!(sent[0].1["pid"], 13_018);
    assert_eq!(sent[0].1["korrelation_ref"], "DOK17102");

    let zaehlerstand = state_for(MSB_MP_ID, &["MSB"]).await;
    seed_werte_anfrage(&zaehlerstand, 17_102, "7", "Z12").await;
    let refused = dispatch_command(
        &zaehlerstand,
        mako_engine::envelope::Akteur::System,
        mako_markt::commands::GPKE_DATENABRUF_WERTE_SENDEN,
        &serde_json::json!({
            "anfragender_mp_id": NB_MP_ID,
            "dokumentennummer": "DOK17102",
            "werte": body["werte"],
        }),
    )
    .await;
    assert!(
        matches!(&refused, Err(DispatchError::InvalidPayload(m)) if m.contains("zaehlerstaende")),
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
            "anfragender_mp_id": NB_MP_ID,
            "dokumentennummer": "DOK17102",
            "zaehlerstaende": [stand.clone()],
        }),
    )
    .await;
    assert!(
        matches!(&ohne_zaehler, Err(DispatchError::InvalidPayload(m)) if m.contains("geraetenummer")),
        "{ohne_zaehler:?}"
    );
    assert!(outbox(&state, "MSCONS").await.is_empty());
    dispatch_command(
        &state,
        mako_engine::envelope::Akteur::System,
        mako_markt::commands::GPKE_DATENABRUF_WERTE_SENDEN,
        &serde_json::json!({
            "anfragender_mp_id": NB_MP_ID,
            "dokumentennummer": "DOK17102",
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

// ── GPKE Teil 3 Konfiguration — the recipient's answer ───────────────────────

async fn seed_konfiguration_auftrag(state: &CommandsApiState, pid: u32, bgm: &str) {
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
                assigned_supplier: None,
                absender: MarktpartnerCode::new(NB_MP_ID),
                empfaenger: MarktpartnerCode::new(MSB_MP_ID),
                lokation: Some(MELO_ID.to_owned()),
                dokumentennummer: format!("KONF{pid}"),
                bgm: bgm.to_owned(),
                message_ref: MessageRef::new("UNH-K"),
            },
            validation_passed: true,
            validation_errors: vec![],
        },
        &auftrag_key(NB_MP_ID, &format!("KONF{pid}")),
    )
    .await;
}

/// A received 17130 is answered with a 19132 out of `E_0526` and a 17121 with
/// a 19120; each passes its profile and ends the recipient's process.
#[tokio::test]
async fn the_recipient_answers_a_konfiguration_orders() {
    let state = state_for(MSB_MP_ID, &["MSB"]).await;
    seed_konfiguration_auftrag(&state, 17_130, "Z73").await;
    seed_konfiguration_auftrag(&state, 17_121, "Z68").await;
    for (pid, code) in [(17_130, "A07"), (17_121, "A05")] {
        dispatch_command(
            &state,
            mako_engine::envelope::Akteur::System,
            mako_markt::commands::GPKE_KONFIGURATION_BEANTWORTEN,
            &serde_json::json!({
                "absender_mp_id": NB_MP_ID,
                "dokumentennummer": format!("KONF{pid}"),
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

// ── The ORDERS columns the requesting doors send ─────────────────────────────

/// 17001, 17009 and 17004 render their AHB column (ORDERS AHB 1.1b Kap. 4.9.2,
/// 4.10, 4.13) and pass the gate.
#[tokio::test]
async fn the_requesting_orders_render_their_columns() {
    use mako_engine::outbox::PendingOutbox;
    let state = state_for(NB_MP_ID, &["NB", "MSB"]).await;
    let fv = latest_format_version();
    let cases = [
        serde_json::json!({
            "pid": 17_001,
            "sender": NB_MP_ID,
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
            "sender": NB_MP_ID,
            "document_id": "GWA-1",
            "location": MELO_ID,
            "ausfuehrungsdatum": "2026-12-01",
            "sparte": "strom",
            "umfang": "Z58",
            "geraete": [{ "geraeteart": "ZD4", "geraetenummern": ["1ESY1161234567"] }],
        }),
        serde_json::json!({
            "pid": 17_004,
            "sender": NB_MP_ID,
            "document_id": "DOK-1",
            "location": MELO_ID,
            "grund": "Z49",
            "wertzeitpunkt": "2026-11-01",
        }),
    ];
    for payload in cases {
        let pid = payload["pid"].clone();
        let pending = PendingOutbox::new("ORDERS", MSB_MP_ID, payload);
        super::eog_stammdaten::gate_verdict(&state, &fv, &[pending])
            .unwrap_or_else(|e| panic!("{pid}: {e:?}"));
    }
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
        "WA-4711",
        mako_gpke::DATENABRUF_WORKFLOW_NAME,
    )
    .await
    .expect("the process");
    assert!(current.is_terminal(), "{current:?}");
}

/// The newest profile's skeleton of `pid` from `sender` to `receiver`, with
/// the first `RFF+ON` set to `order_ref`.
fn skeleton_answering(pid: u32, sender: &str, receiver: &str, order_ref: &str) -> String {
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
    let wire = String::from_utf8_lossy(&bytes).into_owned();
    let at = wire.find("RFF+ON:").expect("RFF+ON") + "RFF+ON:".len();
    let end = at + wire[at..].find(['\'', ':', '+']).expect("terminated");
    format!("{}{order_ref}{}", &wire[..at], &wire[end..])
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
    dispatch_command(
        &state,
        mako_engine::envelope::Akteur::System,
        mako_markt::commands::WIM_TECHNIK_AENDERUNG_BESTELLEN,
        &serde_json::json!({
            "besteller": "NB",
            "msb_mp_id": MSB_MP_ID,
            "melo_id": MELO_ID,
            "ausfuehrungsdatum": "2026-12-01",
            "produkte": ["9991000002305", "9991000002321"],
            "dokumentennummer": "TA-4711",
        }),
    )
    .await
    .expect("the Bestellung is sent");
    let orders = outbox(&state, "ORDERS").await;
    assert_eq!(orders.len(), 1);
    let text = sendable_wire("ORDERS", MSB_MP_ID, orders[0].1.clone());
    assert!(text.contains("BGM+Z12+TA-4711"), "{text}");
    assert!(text.contains(&format!("LOC+172+{MELO_ID}")), "{text}");
    assert!(text.contains("LIN+1+Z19'PIA+5+9991000002305:Z11"), "{text}");
    assert!(text.contains("LIN+2+Z19'PIA+5+9991000002321:Z11"), "{text}");
    assert!(text.contains("RFF+Z13:17011"), "{text}");

    let wire = skeleton_answering(19_005, MSB_MP_ID, NB_MP_ID, "TA-4711");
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
        "TA-4711",
        mako_wim::technik_aenderung::WORKFLOW_NAME,
    )
    .await
    .expect("the process");
    assert!(current.is_terminal(), "{current:?}");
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
