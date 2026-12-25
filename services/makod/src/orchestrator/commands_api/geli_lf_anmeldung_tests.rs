//! The GeLi Gas Anmeldung NN 44001 goes out as a message its AHB column
//! accepts (UTILMD AHB Gas 1.2 Kap. 5.6, S. 43–66).
//!
//! The column makes the Lieferant's contract facts Muss — Identifikationslogik,
//! Abrechnungsintervall, Gruppenzuordnung, Netznutzung, Gemeinderabatt, the
//! Kunde, his Korrespondenzanschrift and the Ablesekarte. A 44001 without them
//! is a message the pre-send gate dead-letters, so `geli.lieferbeginn.anmelden`
//! takes every one of them and refuses the command that lacks one.

use std::sync::Arc;

use mako_engine::ids::TenantId;
use mako_engine::outbox::OutboxStore as _;
use mako_engine::workflow::Workflow as _;

use super::*;

const LF_MP_ID: &str = "9805550000003";
const GNB_MP_ID: &str = "9800357000005";
const MALO_ID: &str = "51238696012";

async fn lfg_state() -> CommandsApiState {
    let store = mako_engine::store_slatedb::SlateDbStore::open_in_memory()
        .await
        .expect("open in-memory SlateDB");
    let state = CommandsApiState {
        tenant_id: TenantId::from_tenant(LF_MP_ID),
        tenant: "stadtwerke-test".to_owned(),
        parties: crate::party_registry::MpIdRegistry::single_as(LF_MP_ID, "LFG"),
        configured_marktrollen: vec!["LFG".to_owned()],
        max_body_bytes: 1_048_576,
        snapshot_interval: 100,
        cedar: Arc::new(CedarAuthorizer::unauthenticated().expect("infallible")),
        snapshot_store: store.as_snapshot_store(),
        malo_cache: Arc::new(SlateDbMaloCache::new(
            store.clone(),
            TenantId::from_tenant(LF_MP_ID),
        )),
        maloid_result_cache: MaloIdentResultCache::new(store.clone()),
        store: Arc::new(store),
        marktd_client: None,
    };
    let record: energy_api::models::electricity::MaloIdentResultPositive =
        serde_json::from_value(serde_json::json!({
            "dataMarketLocation": {
                "maloId": MALO_ID,
                "energyDirection": "consumption",
                "measurementTechnologyClassification": "conventionalMeasuringSystem",
                "optionalChangeForecastBasis": "notPossible",
                "dataMarketLocationProperties": [],
                "dataMarketLocationNetworkOperators": [
                    { "marketPartnerId": GNB_MP_ID, "executionTimeFrom": "2000-01-01T00:00:00Z" }
                ],
                "dataMarketLocationTransmissionSystemOperators": []
            }
        }))
        .expect("MaLo fixture matches the energy-api schema");
    state
        .malo_cache
        .upsert(&record)
        .await
        .expect("seed MaLo cache");
    state
}

/// A 44001 body as a Lieferant's full contract states it.
fn full_body() -> serde_json::Value {
    serde_json::json!({
        "malo_id": MALO_ID,
        "process_date": "20261201",
        "transaktionsgrund": "E03",
        "bilanzkreis": "THE0BFH000000001",
        "abrechnungsintervall_monate": 12,
        "haushaltskunde": true,
        "netznutzungsvertrag": "LIEFERANT_NB",
        "netznutzung_zahler": "LIEFERANT",
        "gemeinderabatt_prozent": "0",
        "kunde": {
            "vorname": "Erika",
            "nachname": "Mustermann",
            "anschrift": {
                "strasse": "Hauptstraße", "hausnummer": "1",
                "postleitzahl": "50667", "ort": "Köln", "landescode": "DE"
            }
        },
        "ablesekarte": {
            "vorname": "Erika",
            "nachname": "Mustermann",
            "anschrift": {
                "strasse": "Hauptstraße", "hausnummer": "1",
                "postleitzahl": "50667", "ort": "Köln", "landescode": "DE"
            }
        }
    })
}

/// The UTILMD outbox entries, as the outbox worker reads them.
async fn utilmd(state: &CommandsApiState) -> Vec<mako_engine::outbox::OutboxMessage> {
    state
        .store
        .pending_now(1_000)
        .await
        .expect("read outbox")
        .into_iter()
        .filter(|m| m.message_type.as_ref() == "UTILMD")
        .collect()
}

/// Render an outbox entry as the LFG sends it.
fn wire(msg: &mako_engine::outbox::OutboxMessage) -> String {
    let registry = crate::core::party_registry::MpIdRegistry::from_config(&[
        crate::core::config::PartyConfig {
            mp_id: LF_MP_ID.to_owned(),
            roles: vec!["LFG".to_owned()],
            primary: true,
            agency: None,
            as4: None,
        },
    ])
    .expect("registry");
    let rendered = crate::orchestrator::edifact_renderer::render_to_wire_bytes(msg, &registry)
        .unwrap_or_else(|e| panic!("the 44001 renders: {e}"));
    // UNOC is ISO 8859-1: one byte, one character.
    rendered.bytes.iter().map(|&b| char::from(b)).collect()
}

/// Commit the actual outgoing request through the local recipient's normal ingress.
pub(super) async fn deliver_gas_request(state: &CommandsApiState, pid: u32) {
    use crate::ingest_dispatcher::{EdifactIngestDispatcher, IngestReceipt};
    use edi_energy::EdiEnergyMessage as _;
    let request = utilmd(state)
        .await
        .into_iter()
        .find(|msg| msg.payload["pid"] == pid)
        .unwrap();
    let rendered =
        crate::orchestrator::edifact_renderer::render_to_wire_bytes(&request, &state.parties)
            .unwrap();
    let parsed = edi_energy::parse(&rendered.bytes).unwrap();
    let evidence = crate::as4_evidence::As4Evidence::new((*state.store).clone(), state.tenant_id);
    let (parent, observed) = evidence.delivery_owner(&request).unwrap().unwrap();
    assert_eq!(observed, pid);
    let receipt = crate::as4_evidence::As4Evidence::local_receipt_key(request.message_id);
    EdifactIngestDispatcher::new(
        state.store.clone(),
        state.snapshot_store.clone(),
        100,
        state.tenant_id,
    )
    .dispatch_with_receipt(
        &parsed,
        "geli-gas-supplier-change",
        pid,
        time::OffsetDateTime::now_utc(),
        Some(IngestReceipt::Local(&receipt)),
    )
    .await
    .unwrap();
    evidence
        .record_local_delivery(
            &request,
            parent,
            pid,
            parsed.message_ref(),
            &rendered.sender_mp_id,
        )
        .await
        .unwrap();
}

/// What the gate says about the 44001 the workflow writes for `stammdaten`.
fn gate_findings(stammdaten: mako_engine::payload::Stammdaten) -> Vec<String> {
    let cmd = GeliGasLfAnmeldungCommand::InitiateAnmeldung {
        document: mako_geli_gas::lf_anmeldung::GasDocument {
            number: "DOC-1".into(),
            transaction: "TX-1".into(),
        },
        pid: Pruefidentifikator::new(44001).expect("PID"),
        sender: MarktpartnerCode::new(LF_MP_ID),
        receiver: MarktpartnerCode::new(GNB_MP_ID),
        malo_id: MaLo::new(MALO_ID),
        process_date: "20261201".to_owned(),
        transaktionsgrund: Some("E03".to_owned()),
        bilanzkreis: Some("THE0BFH000000001".to_owned()),
        stammdaten,
        received_at: time::OffsetDateTime::now_utc(),
    };
    let out = GeliGasLfAnmeldungWorkflow::handle(&mako_geli_gas::GeliGasLfAnmeldungState::New, cmd)
        .expect("the workflow writes the 44001");
    let pending = out
        .outbox
        .iter()
        .find(|p| &*p.message_type == "UTILMD")
        .expect("a UTILMD");
    crate::orchestrator::edifact_renderer::utilmd_ahb_findings(
        pending,
        TenantId::from_tenant(LF_MP_ID),
        &latest_format_version(),
    )
    .expect("the 44001 renders")
}

/// The 44001 without the contract facts — Bilanzkreis, Transaktionsgrund and
/// Marktlokation alone — is refused by the pre-send gate, naming the Muss
/// segments it lacks. (The `IMD` is the renderer's; without it the full
/// contract below fails its column too.)
#[test]
fn a_44001_without_the_contract_facts_fails_the_pre_send_gate() {
    let findings = gate_findings(mako_engine::payload::Stammdaten::default());
    assert!(!findings.is_empty());
    let all = findings.join("\n");
    for place in [
        "Termine der Marktlokation",
        "Gruppenzuordnung",
        "Netznutzung",
        "Gemeinderabatt",
        "Kunde des Lieferanten",
        "Korrespondenzanschrift",
        "Ablesekarte",
    ] {
        assert!(all.contains(place), "{place} not named: {all}");
    }
}

/// The 44001 a full contract states passes the gate and its column, and
/// carries every Muss segment of Kap. 5.6 where the MIG puts it.
#[tokio::test]
async fn a_44001_from_a_full_contract_passes_its_profile() {
    let state = lfg_state().await;
    dispatch_command(
        &state,
        mako_engine::envelope::Akteur::System,
        "geli.lieferbeginn.anmelden",
        &full_body(),
    )
    .await
    .expect("a full 44001 is accepted");
    let sent = utilmd(&state).await;
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].recipient.as_ref(), GNB_MP_ID);

    let edi = wire(&sent[0]);
    crate::orchestrator::edifact_renderer::assert_sendable(&edi);

    for segment in [
        "RFF+Z13:44001'",
        "IMD++Z36+Z12'",
        "STS+7++E03'",
        "LOC+172+51238696012'",
        "RFF+Z18'DTM+Z20:12:802'",
        "SEQ+Z01'CCI+Z19++THE0BFH000000001'CCI+++Z15'CCI+++Z88'CAV+Z74:::Z09'CAV+Z73:::Z11'",
        "SEQ+Z12'QTY+Z16:0:P1'",
        "NAD+Z09+++Erika Mustermann:::::Z01'",
        "NAD+Z04+++Erika Mustermann:::::Z01+Hauptstraße 1+Köln++50667+DE'",
        "NAD+Z05+++Erika Mustermann:::::Z01+Hauptstraße 1+Köln++50667+DE'",
        "NAD+MR+9800357000005::332'",
    ] {
        assert!(edi.contains(segment), "{segment} missing:\n{edi}");
    }
    assert!(!edi.contains("zaehlpunkt"), "{edi}");
}

/// Each Muss fact the caller leaves out is refused by name, and nothing is
/// written.
#[tokio::test]
async fn each_missing_contract_fact_is_refused_by_name() {
    let state = lfg_state().await;
    for key in [
        "transaktionsgrund",
        "bilanzkreis",
        "abrechnungsintervall_monate",
        "haushaltskunde",
        "netznutzungsvertrag",
        "netznutzung_zahler",
        "gemeinderabatt_prozent",
        "kunde",
        "ablesekarte",
    ] {
        let mut body = full_body();
        body.as_object_mut().expect("object").remove(key);
        let refused = dispatch_command(
            &state,
            mako_engine::envelope::Akteur::System,
            "geli.lieferbeginn.anmelden",
            &body,
        )
        .await;
        assert!(
            matches!(&refused, Err(DispatchError::InvalidPayload(m)) if m.contains(key)),
            "{key}: {refused:?}"
        );
    }
    assert!(utilmd(&state).await.is_empty());
}

/// A value the column cannot carry is refused naming its segment and
/// Bedingung; a key the body does not declare is refused too.
#[tokio::test]
async fn a_value_the_column_cannot_carry_is_refused() {
    let state = lfg_state().await;
    let cases: [(&str, serde_json::Value, &str); 6] = [
        (
            "abrechnungsintervall_monate",
            serde_json::json!(2),
            "DTM+Z20",
        ),
        ("netznutzung_zahler", serde_json::json!("KUNDE"), "[216]"),
        (
            "gemeinderabatt_prozent",
            serde_json::json!("10.5"),
            "QTY+Z16",
        ),
        (
            "gemeinderabatt_prozent",
            serde_json::json!("1.255"),
            "QTY+Z16",
        ),
        (
            "kunde",
            serde_json::json!({ "nachname": "Mustermann" }),
            "anschrift",
        ),
        ("zaehlpunkt", serde_json::json!("DE0001"), "zaehlpunkt"),
    ];
    for (key, value, named) in cases {
        let mut body = full_body();
        body[key] = value;
        let refused = dispatch_command(
            &state,
            mako_engine::envelope::Akteur::System,
            "geli.lieferbeginn.anmelden",
            &body,
        )
        .await;
        assert!(
            matches!(&refused, Err(DispatchError::InvalidPayload(m)) if m.contains(named)),
            "{key}: {refused:?}"
        );
    }
    assert!(utilmd(&state).await.is_empty());

    // The Kunde pays the Netznutzung under his own Netznutzungsvertrag.
    let mut body = full_body();
    body["netznutzungsvertrag"] = "KUNDE_NB".into();
    body["netznutzung_zahler"] = "KUNDE".into();
    dispatch_command(
        &state,
        mako_engine::envelope::Akteur::System,
        "geli.lieferbeginn.anmelden",
        &body,
    )
    .await
    .expect("Z08 with Z10 is the pair [216] admits");
    assert!(wire(&utilmd(&state).await[0]).contains("CAV+Z74:::Z08'CAV+Z73:::Z10'"));
}

/// The Abmeldung names its Marktlokation alone — no Zählpunkt is asked for.
#[tokio::test]
async fn a_44004_needs_no_zaehlpunkt() {
    let state = lfg_state().await;
    dispatch_command(
        &state,
        mako_engine::envelope::Akteur::System,
        "geli.lieferende.anmelden",
        &serde_json::json!({
            "malo_id": MALO_ID, "process_date": "20261231", "transaktionsgrund": "ZT5"
        }),
    )
    .await
    .expect("the Abmeldung is accepted");
    let sent = utilmd(&state).await;
    assert_eq!(sent.len(), 1);
    assert!(sent[0].payload.get("zaehlpunkt").is_none());
}

/// What the profile in force says about the one UTILMD `body` makes `command`
/// write: empty when it passes.
async fn door_findings(command: &str, body: serde_json::Value) -> Vec<String> {
    let state = lfg_state().await;
    if let Err(e) = dispatch_command(
        &state,
        mako_engine::envelope::Akteur::System,
        command,
        &body,
    )
    .await
    {
        return vec![format!("{command} refused: {e:?}")];
    }
    let sent = utilmd(&state).await;
    assert_eq!(sent.len(), 1, "{command}: one UTILMD");
    let edi = wire(&sent[0]);
    let mut found = crate::orchestrator::edifact_renderer::sending_refusals(&edi);
    if !found.is_empty() {
        found.push(edi.replace('\'', "'\n"));
    }
    found
}

const LFA_MP_ID: &str = "9805550000010";

/// The Abmeldung 44004 the door writes passes its column (UTILMD AHB Gas 1.2
/// Kap. 5.5), under an Ende-Grund and under an Aufhebung, which names the
/// confirmed Beginn instead.
#[tokio::test]
async fn a_44004_from_the_door_passes_its_profile() {
    for (grund, date) in [("ZT5", "DTM+93:"), ("E01", "DTM+93:"), ("ZH2", "DTM+92:")] {
        let body = serde_json::json!({
            "malo_id": MALO_ID, "process_date": "20261231", "transaktionsgrund": grund
        });
        let found = door_findings("geli.lieferende.anmelden", body.clone()).await;
        assert!(found.is_empty(), "44004 {grund}:\n{}", found.join("\n"));
        let state = lfg_state().await;
        dispatch_command(
            &state,
            mako_engine::envelope::Akteur::System,
            "geli.lieferende.anmelden",
            &body,
        )
        .await
        .expect("accepted");
        let edi = wire(&utilmd(&state).await[0]);
        assert!(edi.contains(&format!("STS+7++{grund}'")), "{edi}");
        assert!(edi.contains(date), "{grund}: {edi}");
    }
}

/// A 44004 without a Transaktionsgrund, or with one the column does not admit,
/// is refused and nothing is written.
#[tokio::test]
async fn a_44004_needs_a_grund_its_column_admits() {
    let state = lfg_state().await;
    for body in [
        serde_json::json!({ "malo_id": MALO_ID, "process_date": "20261231" }),
        serde_json::json!({
            "malo_id": MALO_ID, "process_date": "20261231", "transaktionsgrund": "E03"
        }),
    ] {
        let refused = dispatch_command(
            &state,
            mako_engine::envelope::Akteur::System,
            "geli.lieferende.anmelden",
            &body,
        )
        .await;
        assert!(
            matches!(&refused, Err(DispatchError::InvalidPayload(_))),
            "{body}: {refused:?}"
        );
    }
    assert!(utilmd(&state).await.is_empty());
}

/// The Kündigung 44016 goes to the Altlieferant the caller names — not to the
/// grid operator — and passes its column (UTILMD AHB Gas 1.2 Kap. 5.3).
#[tokio::test]
async fn a_44016_goes_to_the_altlieferant_and_passes_its_profile() {
    let body = serde_json::json!({
        "malo_id": MALO_ID, "process_date": "20261231", "lfa_mp_id": LFA_MP_ID
    });
    let found = door_findings("geli.kuendigung.anmelden", body.clone()).await;
    assert!(found.is_empty(), "44016:\n{}", found.join("\n"));

    let state = lfg_state().await;
    dispatch_command(
        &state,
        mako_engine::envelope::Akteur::System,
        "geli.kuendigung.anmelden",
        &body,
    )
    .await
    .expect("accepted");
    let sent = utilmd(&state).await;
    assert_eq!(sent[0].recipient.as_ref(), LFA_MP_ID);
    let edi = wire(&sent[0]);
    assert!(edi.contains("RFF+Z13:44016'"), "{edi}");
    assert!(edi.contains(&format!("NAD+MR+{LFA_MP_ID}::332'")), "{edi}");

    let refused = dispatch_command(
        &state,
        mako_engine::envelope::Akteur::System,
        "geli.kuendigung.anmelden",
        &serde_json::json!({ "malo_id": MALO_ID, "process_date": "20261231" }),
    )
    .await;
    assert!(
        matches!(&refused, Err(DispatchError::InvalidPayload(m)) if m.contains("lfa_mp_id")),
        "{refused:?}"
    );
}

/// The requesting supplier applies the Altlieferant’s wire answer against the cancellation IDE.
#[tokio::test]
async fn the_supplier_applies_only_the_altlieferants_addressed_cancellation_answer() {
    use crate::ingest_dispatcher::{EdifactIngestDispatcher, IngestOutcome};
    const CONFIRMED: &str = include_str!(
        "../../../../../crates/edi-energy/tests/fixtures/utilmd/valid/beispiel_44023_bestaetigung_stornierung_gas.edi"
    );
    const REFUSED: &str = include_str!(
        "../../../../../crates/edi-energy/tests/fixtures/utilmd/valid/beispiel_44024_ablehnung_stornierung_gas.edi"
    );
    for (pid, fixture) in [(44_023, CONFIRMED), (44_024, REFUSED)] {
        let state = lfg_state().await;
        let DispatchOutcome::Spawned {process_id: original_id} = dispatch_command(
            &state, mako_engine::envelope::Akteur::System, "geli.kuendigung.anmelden",
            &serde_json::json!({ "malo_id": MALO_ID, "process_date": "20261231", "lfa_mp_id": LFA_MP_ID })
        ).await.unwrap() else { panic!("expected original Gas request") };
        let premature = dispatch_command(
            &state,
            mako_engine::envelope::Akteur::System,
            "geli.stornierung.initiieren",
            &serde_json::json!({"malo_id": MALO_ID}),
        )
        .await;
        assert!(
            matches!(premature, Err(DispatchError::InvalidPayload(m)) if m.contains("no confirmed delivery"))
        );
        deliver_gas_request(&state, 44_016).await;
        let original = utilmd(&state).await;
        let original: mako_engine::payload::UtilmdPayload =
            serde_json::from_value(original[0].payload.clone()).unwrap();
        let DispatchOutcome::Dispatched {
            process_id: expected,
        } = dispatch_command(
            &state,
            mako_engine::envelope::Akteur::System,
            "geli.stornierung.initiieren",
            &serde_json::json!({"malo_id": MALO_ID}),
        )
        .await
        .unwrap()
        else {
            panic!("expected cancellation")
        };
        assert_eq!(expected, original_id);
        let sent = utilmd(&state).await;
        let cancellation = sent
            .iter()
            .find(|msg| msg.payload["pid"] == 44_022)
            .unwrap();
        let text = wire(cancellation);
        assert!(
            text.contains(&format!("NAD+MR+{LFA_MP_ID}::332'")),
            "{text}"
        );
        assert!(text.contains("BGM+E35+"), "{text}");
        assert!(
            text.contains(&format!("RFF+ACW:{}'", original.vorgangsnummer.unwrap())),
            "{text}"
        );
        let tn = cancellation.payload["vorgangsnummer"].as_str().unwrap();
        let response = fixture
            .replace("9807317000007", LFA_MP_ID)
            .replace("4012345000023", LF_MP_ID)
            .replace(":14", ":502")
            .replace("::9'", "::332'")
            .replace("BGM+E01+", "BGM+E35+")
            .replace("X:G_0004", "E15:G_0004")
            .replace("X:G_0003", "ZE1:G_0003")
            .replace(&format!("REF{pid}"), tn);
        assert!(response.contains(&format!("RFF+TN:{tn}'")), "{response}");
        let dispatcher = EdifactIngestDispatcher::new(
            state.store.clone(),
            state.snapshot_store.clone(),
            100,
            state.tenant_id,
        );
        for invalid in [
            response.replace("STS+7++E05", "STS+7++E01"),
            response.replace("IDE+24+VORGANG0001", "IDE+24+"),
            response.replace("STS+E01", "STS+E01++E14:G_0003'STS+E01"),
        ] {
            let msg = edi_energy::parse(invalid.as_bytes()).expect("UTILMD");
            let outcome = dispatcher
                .dispatch(
                    &msg,
                    mako_geli_gas::LF_ANMELDUNG_WORKFLOW_NAME,
                    pid,
                    time::OffsetDateTime::now_utc(),
                )
                .await;
            assert!(
                matches!(outcome, Err(_) | Ok(IngestOutcome::Skipped { .. })),
                "{outcome:?}: {invalid}"
            );
        }
        for (wire, matching) in [
            (response.replace(LFA_MP_ID, GNB_MP_ID), false),
            (response.replace(tn, MALO_ID), false),
            (response.replace("BGM+E35+", "BGM+E01+"), false),
            (response.replace("RFF+TN:", "RFF+ACW:"), false),
            (response.clone(), true),
            (
                response
                    .replace("UNH+0000", "UNH+1000")
                    .replace("UNT+11+0000", "UNT+11+1000"),
                false,
            ),
        ] {
            let msg = edi_energy::parse(wire.as_bytes()).expect("UTILMD");
            let verdict = dispatcher
                .dispatch(
                    &msg,
                    mako_geli_gas::LF_ANMELDUNG_WORKFLOW_NAME,
                    pid,
                    time::OffsetDateTime::now_utc(),
                )
                .await
                .unwrap();
            if matching {
                assert!(
                    matches!(verdict, IngestOutcome::Dispatched {process_id, ..} if process_id == expected),
                    "{verdict:?}"
                );
            } else {
                assert!(
                    matches!(verdict, IngestOutcome::Skipped { .. }),
                    "{verdict:?}"
                );
            }
        }
        let completions: Vec<_> = state
            .store
            .pending_now(1_000)
            .await
            .expect("outbox")
            .into_iter()
            .filter(|m| m.message_type.as_ref() == "ProcessCompleted")
            .collect();
        if pid == 44_023 {
            assert_eq!(completions.len(), 1);
            assert_eq!(completions[0].payload["pid"], 44_023);
            assert_eq!(completions[0].payload["outcome"], "cancelled");
        } else {
            assert!(completions.is_empty());
        }
        use mako_engine::deadline::DeadlineStore as _;
        use mako_geli_gas::GeliGasLfAnmeldungState;
        let current = current_state::<GeliGasLfAnmeldungWorkflow>(
            &state,
            MALO_ID,
            mako_geli_gas::LF_ANMELDUNG_WORKFLOW_NAME,
        )
        .await
        .unwrap();
        assert_eq!(
            matches!(current, GeliGasLfAnmeldungState::Cancelled(_)),
            pid == 44_023
        );
        assert_eq!(
            matches!(current, GeliGasLfAnmeldungState::Pending(_)),
            pid == 44_024
        );
        let deadlines = state
            .store
            .as_deadline_store()
            .for_stream(&mako_engine::ids::StreamId::for_process(
                state.tenant_id,
                &original_id,
            ))
            .await
            .unwrap();
        let original_window = deadlines
            .iter()
            .find(|deadline| deadline.label() == mako_geli_gas::LF_ANMELDUNG_RESPONSE_WINDOW_LABEL)
            .unwrap();
        assert_eq!(
            GeliGasLfAnmeldungWorkflow::on_deadline(original_window, &current).is_some(),
            pid == 44_024
        );
    }
}

/// A Gas answer names the original IDE in SG6 RFF+TN, including a refusal without a location.
#[tokio::test]
async fn each_supplier_change_answer_resolves_its_original_transaction() {
    use crate::ingest_dispatcher::{EdifactIngestDispatcher, IngestOutcome};
    use edi_energy::profile::SkeletonParties;

    for &pid in mako_geli_gas::lf_anmeldung::ANTWORT_PIDS_LF {
        let state = lfg_state().await;
        let (door, respondent, body) = match pid {
            44_002 | 44_003 => ("geli.lieferbeginn.anmelden", GNB_MP_ID, full_body()),
            44_005 | 44_006 => (
                "geli.lieferende.anmelden",
                GNB_MP_ID,
                serde_json::json!({"malo_id": MALO_ID, "process_date": "20261231", "transaktionsgrund": "ZT5"}),
            ),
            44_017 | 44_018 => (
                "geli.kuendigung.anmelden",
                LFA_MP_ID,
                serde_json::json!({"malo_id": MALO_ID, "process_date": "20261231", "lfa_mp_id": LFA_MP_ID}),
            ),
            _ => panic!("missing answer fixture for {pid}"),
        };
        let DispatchOutcome::Spawned {
            process_id: expected,
        } = dispatch_command(&state, mako_engine::envelope::Akteur::System, door, &body)
            .await
            .unwrap()
        else {
            panic!("expected outgoing request")
        };
        let opening = utilmd(&state).await;
        let tx = opening[0].payload["vorgangsnummer"].as_str().unwrap();
        let code = edi_energy::Pruefidentifikator::new(pid).unwrap();
        let profile = edi_energy::ReleaseRegistry::global()
            .all_profiles()
            .iter()
            .filter(|profile| profile.has_anwendungsfall(code))
            .max_by_key(|profile| profile.valid_from())
            .unwrap();
        let bytes = profile
            .skeleton_interchange(
                profile.anwendungsfall(pid).unwrap(),
                &SkeletonParties {
                    sender: respondent.into(),
                    receiver: LF_MP_ID.into(),
                },
            )
            .unwrap();
        let skeleton = String::from_utf8_lossy(&bytes);
        let (head, tail) = skeleton.split_once("RFF+TN:").unwrap();
        let (_, remaining) = tail.split_once('\'').unwrap();
        let answer = format!("{head}RFF+TN:{tx}'{remaining}");
        let dispatcher = EdifactIngestDispatcher::new(
            state.store.clone(),
            state.snapshot_store.clone(),
            100,
            state.tenant_id,
        );
        for (wire, matching) in [
            (answer.replace(tx, MALO_ID), false),
            (answer.replace(respondent, "9807317000007"), false),
            (answer.clone(), true),
        ] {
            let msg = edi_energy::parse(wire.as_bytes()).unwrap();
            let verdict = dispatcher
                .dispatch(
                    &msg,
                    mako_geli_gas::LF_ANMELDUNG_WORKFLOW_NAME,
                    pid,
                    time::OffsetDateTime::now_utc(),
                )
                .await
                .unwrap();
            if matching {
                assert!(
                    matches!(verdict, IngestOutcome::Dispatched {process_id, ..} if process_id == expected),
                    "{pid}: {verdict:?}"
                );
            } else {
                assert!(
                    matches!(verdict, IngestOutcome::Skipped { .. }),
                    "{pid}: {verdict:?}"
                );
            }
        }
        let parsed = edi_energy::parse(answer.as_bytes()).unwrap();
        let reference = edi_energy::EdiEnergyMessage::message_ref(&parsed);
        let replay = answer
            .replace(&format!("UNH+{reference}+"), "UNH+RETRIED+")
            .replace(&format!("+{reference}'UNZ"), "+RETRIED'UNZ");
        assert_ne!(replay, answer);
        let deliver = |wire: String| {
            let dispatcher = &dispatcher;
            async move {
                let message = edi_energy::parse(wire.as_bytes()).unwrap();
                dispatcher
                    .dispatch(
                        &message,
                        mako_geli_gas::LF_ANMELDUNG_WORKFLOW_NAME,
                        pid,
                        time::OffsetDateTime::now_utc(),
                    )
                    .await
            }
        };
        assert!(matches!(
            deliver(replay.clone()).await.unwrap(),
            IngestOutcome::Skipped {
                reason: "receipt_already_dispatched",
                ..
            }
        ));
        let changed = replay.replace(&format!("RFF+TN:{tx}'"), "RFF+TN:OTHER'");
        assert!(
            deliver(changed).await.is_err(),
            "{pid} reused its answered document"
        );
        let cancel = dispatch_command(
            &state,
            mako_engine::envelope::Akteur::System,
            "geli.stornierung.initiieren",
            &serde_json::json!({"malo_id": MALO_ID}),
        )
        .await;
        assert!(
            matches!(cancel, Err(DispatchError::InvalidPayload(m)) if m.contains("no unanswered"))
        );
    }
}

/// 44022 on the wire addresses the receiving GNB's or Altlieferant's original process.
#[tokio::test]
async fn the_addressed_recipient_withdraws_only_its_original_gas_request() {
    use crate::ingest_dispatcher::{EdifactIngestDispatcher, IngestOutcome};
    use mako_geli_gas::{GasSupplierChangeState, GeliGasSupplierChangeWorkflow};
    for (pid, command, input, role, own) in [
        (
            44_001,
            "geli.lieferbeginn.anmelden",
            full_body(),
            "GNB",
            GNB_MP_ID,
        ),
        (
            44_004,
            "geli.lieferende.anmelden",
            serde_json::json!({"malo_id":MALO_ID,"process_date":"20261231","transaktionsgrund":"E01"}),
            "GNB",
            GNB_MP_ID,
        ),
        (
            44_016,
            "geli.kuendigung.anmelden",
            serde_json::json!({"malo_id":MALO_ID,"process_date":"20261231","lfa_mp_id":LFA_MP_ID}),
            "LFG",
            LFA_MP_ID,
        ),
    ] {
        let sender = lfg_state().await;
        dispatch_command(
            &sender,
            mako_engine::envelope::Akteur::System,
            command,
            &input,
        )
        .await
        .unwrap();
        deliver_gas_request(&sender, pid).await;
        dispatch_command(
            &sender,
            mako_engine::envelope::Akteur::System,
            "geli.stornierung.initiieren",
            &serde_json::json!({"malo_id":MALO_ID}),
        )
        .await
        .unwrap();
        let docs = utilmd(&sender).await;
        let original = docs.iter().find(|doc| doc.payload["pid"] == pid).unwrap();
        let cancel = docs
            .iter()
            .find(|doc| doc.payload["pid"] == 44_022)
            .unwrap();
        let mut receiver = lfg_state().await;
        receiver.configured_marktrollen = vec![role.to_owned()];
        receiver.parties = Arc::new(
            crate::party_registry::MpIdRegistry::from_config(&[crate::config::PartyConfig {
                mp_id: own.into(),
                roles: vec![role.into()],
                primary: true,
                agency: None,
                as4: None,
            }])
            .unwrap(),
        );
        let dispatcher = EdifactIngestDispatcher::new(
            receiver.store.clone(),
            receiver.snapshot_store.clone(),
            100,
            receiver.tenant_id,
        );
        let parse = |text: &str| edi_energy::parse(text.as_bytes()).expect("parse wire");
        let time = time::OffsetDateTime::now_utc();
        let IngestOutcome::Spawned { process_id, .. } = dispatcher
            .dispatch(
                &parse(&wire(original)),
                mako_geli_gas::lieferbeginn::WORKFLOW_NAME,
                pid,
                time,
            )
            .await
            .unwrap()
        else {
            panic!("original must be received")
        };
        let request = wire(cancel);
        let transaction = cancel.payload["vorgangsnummer"].as_str().unwrap();
        let acw = original.payload["vorgangsnummer"].as_str().unwrap();
        let decision = serde_json::json!({"requester_mp_id":LF_MP_ID, "vorgang_id":transaction});
        for (invalid, sender, id) in [
            (
                request
                    .replace(&format!("ACW:{acw}"), "ACW:DIFFERENT")
                    .replace(&format!("IDE+24+{transaction}"), "IDE+24+UNOWNED"),
                LF_MP_ID,
                "UNOWNED",
            ),
            (
                request.replace(LF_MP_ID, "9807317000007"),
                "9807317000007",
                transaction,
            ),
        ] {
            dispatcher
                .dispatch(
                    &parse(&invalid),
                    mako_geli_gas::STORNIERUNG_WORKFLOW_NAME,
                    44_022,
                    time,
                )
                .await
                .unwrap();
            let unmatched = serde_json::json!({"requester_mp_id":sender, "vorgang_id":id});
            assert!(
                dispatch_command(
                    &receiver,
                    mako_engine::envelope::Akteur::System,
                    "geli.stornierung.bestaetigen",
                    &unmatched
                )
                .await
                .is_err()
            );
        }
        let handled = dispatcher
            .dispatch(
                &parse(&request),
                mako_geli_gas::STORNIERUNG_WORKFLOW_NAME,
                44_022,
                time,
            )
            .await
            .unwrap();
        assert!(
            matches!(handled,IngestOutcome::Dispatched{process_id:matched,..} if matched==process_id),
            "{pid}: {handled:?}"
        );
        let changed_original = request.replace(&format!("ACW:{acw}"), "ACW:DIFFERENT");
        assert!(
            dispatcher
                .dispatch(
                    &parse(&changed_original),
                    mako_geli_gas::STORNIERUNG_WORKFLOW_NAME,
                    44_022,
                    time
                )
                .await
                .is_err()
        );
        let decide = || {
            dispatch_command(
                &receiver,
                mako_engine::envelope::Akteur::System,
                "geli.stornierung.bestaetigen",
                &decision,
            )
        };
        // Both HTTP requests contend for the same original stream.
        let (first, second) = tokio::join!(decide(), decide());
        assert!(first.is_ok() || second.is_ok());
        decide().await.expect("idempotent confirmation");
        assert!(matches!(
            current_state::<GeliGasSupplierChangeWorkflow>(
                &receiver,
                MALO_ID,
                mako_geli_gas::lieferbeginn::WORKFLOW_NAME
            )
            .await
            .unwrap(),
            GasSupplierChangeState::Withdrawn(_)
        ));
        let outgoing = utilmd(&receiver).await;
        assert_eq!(outgoing.len(), 1, "{pid}");
        assert_eq!(outgoing[0].payload["pid"], 44_023);
        assert_eq!(outgoing[0].payload["receiver"], LF_MP_ID);
        assert_eq!(outgoing[0].payload["referenz_vorgangsnummer"], transaction);
        let rendered = crate::orchestrator::edifact_renderer::render_to_wire_bytes(
            &outgoing[0],
            &receiver.parties,
        )
        .unwrap();
        let reply = edi_energy::parse(&rendered.bytes).unwrap();
        let origin = EdifactIngestDispatcher::new(
            sender.store.clone(),
            sender.snapshot_store.clone(),
            100,
            sender.tenant_id,
        );
        assert!(matches!(
            origin
                .dispatch(
                    &reply,
                    mako_geli_gas::LF_ANMELDUNG_WORKFLOW_NAME,
                    44_023,
                    time
                )
                .await
                .unwrap(),
            IngestOutcome::Dispatched { .. }
        ));
        let duplicate = request.replace(&format!("IDE+24+{transaction}"), "IDE+24+SECOND");
        dispatcher
            .dispatch(
                &parse(&duplicate),
                mako_geli_gas::STORNIERUNG_WORKFLOW_NAME,
                44_022,
                time,
            )
            .await
            .unwrap();
        assert!(
            utilmd(&receiver)
                .await
                .iter()
                .any(|d| d.payload["pid"] == 44_024
                    && d.payload["antwort_code"] == "Z14"
                    && d.payload["referenz_vorgangsnummer"] == "SECOND")
        );
    }
}

/// Whichever arrives first, a business reply and consent to withdraw cannot both leave.
#[tokio::test]
async fn the_altlieferant_refuses_a_late_withdrawal_and_can_decline_a_timely_one() {
    use crate::ingest_dispatcher::{EdifactIngestDispatcher, IngestOutcome};
    let mut state = lfg_state().await;
    let actor = mako_engine::envelope::Akteur::System;
    dispatch_command(
        &state,
        actor.clone(),
        "geli.kuendigung.anmelden",
        &serde_json::json!({"malo_id":MALO_ID,"process_date":"20261231","lfa_mp_id":LFA_MP_ID}),
    )
    .await
    .unwrap();
    deliver_gas_request(&state, 44_016).await;
    dispatch_command(
        &state,
        actor.clone(),
        "geli.stornierung.initiieren",
        &serde_json::json!({"malo_id":MALO_ID}),
    )
    .await
    .unwrap();
    let docs = utilmd(&state).await;
    let cancellation = docs
        .iter()
        .find(|doc| doc.payload["pid"] == 44_022)
        .unwrap();
    let transaction = cancellation.payload["vorgangsnummer"].as_str().unwrap();
    let request = wire(cancellation);
    state.parties = Arc::new(
        crate::party_registry::MpIdRegistry::from_config(&[crate::config::PartyConfig {
            mp_id: LFA_MP_ID.into(),
            roles: vec!["LFG".into()],
            primary: true,
            agency: None,
            as4: None,
        }])
        .unwrap(),
    );
    let dispatcher = EdifactIngestDispatcher::new(
        state.store.clone(),
        state.snapshot_store.clone(),
        100,
        state.tenant_id,
    );
    let time = time::OffsetDateTime::now_utc();
    let incoming = |bytes: &str| edi_energy::parse(bytes.as_bytes()).expect("wire");
    let deliver =
        |msg| dispatcher.dispatch(msg, mako_geli_gas::STORNIERUNG_WORKFLOW_NAME, 44_022, time);
    let decline_original = serde_json::json!({"malo_id":MALO_ID,"antwort_code":"Z12",
        "abweichender_termin":"2028-01-01","kuendigungsfrist":"01MT"});
    let msg = incoming(&request);
    assert!(matches!(
        deliver(&msg).await.unwrap(),
        IngestOutcome::Dispatched { .. }
    ));
    assert!(
        dispatch_command(
            &state,
            actor.clone(),
            "geli.kuendigung.ablehnen",
            &decline_original
        )
        .await
        .is_err()
    );
    let false_reason = serde_json::json!({"requester_mp_id":LF_MP_ID,"vorgang_id":transaction,"antwortcode":"ZE1"});
    assert!(
        dispatch_command(
            &state,
            actor.clone(),
            "geli.stornierung.ablehnen",
            &false_reason
        )
        .await
        .is_err()
    );
    let decline = serde_json::json!({"requester_mp_id":LF_MP_ID,"vorgang_id":transaction,"antwortcode":"E14","bemerkung":"Angaben widersprüchlich"});
    dispatch_command(&state, actor.clone(), "geli.stornierung.ablehnen", &decline)
        .await
        .unwrap();
    // Without the contract facts of its code the Ablehnung stays unsent.
    let bare = serde_json::json!({"malo_id":MALO_ID,"antwort_code":"Z12"});
    let err = dispatch_command(&state, actor.clone(), "geli.kuendigung.ablehnen", &bare)
        .await
        .unwrap_err();
    assert!(
        format!("{err:?}").contains("abweichender_termin, kuendigungsfrist"),
        "{err:?}"
    );
    dispatch_command(
        &state,
        actor.clone(),
        "geli.kuendigung.ablehnen",
        &decline_original,
    )
    .await
    .unwrap();
    let late = incoming(&request.replace(&format!("IDE+24+{transaction}"), "IDE+24+SECOND"));
    for _ in 0..2 {
        assert!(matches!(
            deliver(&late).await.unwrap(),
            IngestOutcome::Dispatched { .. }
        ));
    }
    let docs = utilmd(&state).await;
    assert_eq!(
        docs.iter().filter(|d| d.payload["pid"] == 44_018).count(),
        1
    );
    let sent = wire(docs.iter().find(|d| d.payload["pid"] == 44_018).unwrap());
    for segment in [
        "DTM+157:202801010500?+00:303'",
        "DTM+Z01:01MT:Z01'",
        "DTM+Z10:0101:106'",
    ] {
        assert!(sent.contains(segment), "{segment} in {sent}");
    }
    assert!(!docs.iter().any(|d| d.payload["pid"] == 44_023));
    let refusals: Vec<_> = docs.iter().filter(|d| d.payload["pid"] == 44_024).collect();
    assert_eq!(refusals.len(), 2);
    assert!(refusals.iter().any(|d| d.payload["antwort_code"] == "E14"
        && d.payload["referenz_vorgangsnummer"] == transaction));
    assert!(
        refusals.iter().any(|d| d.payload["antwort_code"] == "ZE1"
            && d.payload["referenz_vorgangsnummer"] == "SECOND")
    );
}

/// A stand-in marktd serving a Gas Marktlokation with its Kunde and address.
async fn stammdaten_marktd() -> mako_markt::marktd_client::MarktdClient {
    use axum::{extract::Path, routing::get};
    let anschrift = mako_markt::utilmd_stammdaten::Anschrift {
        strasse: Some("Musterstr.".into()),
        hausnummer: Some("1".into()),
        postleitzahl: Some("12345".into()),
        ort: Some("Musterstadt".into()),
        ortsteil: None,
        landescode: Some("DE".into()),
    };
    let record = mako_markt::utilmd_stammdaten::MaloUtilmdStammdaten {
        malo_id: MALO_ID.into(),
        sparte: mako_markt::domain::Sparte::Gas,
        stichtag: time::macros::date!(2026 - 12 - 31),
        netzebene: None,
        gasqualitaet: None,
        marktgebiet: None,
        anschrift: Some(anschrift.clone()),
        kunde: Some(mako_markt::utilmd_stammdaten::Kunde {
            nachname: Some("Mustermann".into()),
            vorname: Some("Erika".into()),
            organisationsname: None,
            anschrift: Some(anschrift),
        }),
        zaehlwerke: vec![],
        bilanzierung: None,
        netznutzung: None,
        messlokationen: vec![],
    };
    let app = axum::Router::new().route(
        "/api/v1/malos/{id}/utilmd-stammdaten",
        get(move |Path(_): Path<String>| {
            let record = record.clone();
            async move { axum::Json(record) }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind stand-in marktd");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move { axum::serve(listener, app).await.expect("serve") });
    mako_markt::marktd_client::MarktdClient::new(
        format!("http://{addr}"),
        secrecy::SecretString::from("test-key"),
        reqwest::Client::new(),
    )
}

/// The Altlieferant's Bestätigung Kündigung 44017 states its Vorjahresverbrauch
/// beside the Kunde des LF and the Marktlokationsanschrift marktd holds, and
/// passes its profile (UTILMD AHB Gas 1.2 Kap. 5.3, S. 33–35); without the
/// figure, or with it on the Ablehnung, the door refuses.
#[tokio::test]
async fn the_altlieferants_44017_carries_its_stammdaten_and_passes_its_profile() {
    let mut state = lfg_state().await;
    let actor = mako_engine::envelope::Akteur::System;
    dispatch_command(
        &state,
        actor.clone(),
        "geli.kuendigung.anmelden",
        &serde_json::json!({"malo_id":MALO_ID,"process_date":"20261231","lfa_mp_id":LFA_MP_ID}),
    )
    .await
    .unwrap();
    deliver_gas_request(&state, 44_016).await;
    state.parties = Arc::new(
        crate::party_registry::MpIdRegistry::from_config(&[crate::config::PartyConfig {
            mp_id: LFA_MP_ID.into(),
            roles: vec!["LFG".into()],
            primary: true,
            agency: None,
            as4: None,
        }])
        .unwrap(),
    );
    state.marktd_client = Some(Arc::new(stammdaten_marktd().await));

    let ohne = serde_json::json!({"malo_id":MALO_ID,"antwort_code":"E15"});
    let err = dispatch_command(&state, actor.clone(), "geli.kuendigung.bestaetigen", &ohne)
        .await
        .unwrap_err();
    assert!(
        format!("{err:?}").contains("vorjahresverbrauch_kwh"),
        "{err:?}"
    );
    let ablehnung = serde_json::json!({"malo_id":MALO_ID,"antwort_code":"Z12",
        "abweichender_termin":"2028-01-01","kuendigungsfrist":"01MT","vorjahresverbrauch_kwh":18_000});
    assert!(
        dispatch_command(
            &state,
            actor.clone(),
            "geli.kuendigung.ablehnen",
            &ablehnung
        )
        .await
        .is_err()
    );

    let mit =
        serde_json::json!({"malo_id":MALO_ID,"antwort_code":"E15","vorjahresverbrauch_kwh":18_000});
    dispatch_command(&state, actor, "geli.kuendigung.bestaetigen", &mit)
        .await
        .unwrap();
    let sent = utilmd(&state)
        .await
        .into_iter()
        .find(|m| m.payload["pid"] == 44_017)
        .expect("the 44017 is written");
    let rendered =
        crate::orchestrator::edifact_renderer::render_to_wire_bytes(&sent, &state.parties).unwrap();
    let text: String = rendered.bytes.iter().map(|&b| char::from(b)).collect();
    for place in [
        "SEQ+Z01'",
        "QTY+Z09:18000:KWH'",
        "NAD+Z09+++",
        "NAD+DP++++Musterstr. 1+Musterstadt++12345+DE'",
    ] {
        assert!(text.contains(place), "{place} in {text}");
    }
    let pending = mako_engine::outbox::PendingOutbox::new(
        &*sent.message_type,
        &*sent.recipient,
        sent.payload.clone(),
    );
    let findings = crate::orchestrator::edifact_renderer::utilmd_ahb_findings(
        &pending,
        state.tenant_id,
        &latest_format_version(),
    )
    .expect("the 44017 renders");
    assert!(findings.is_empty(), "44017: {findings:#?}");
}
