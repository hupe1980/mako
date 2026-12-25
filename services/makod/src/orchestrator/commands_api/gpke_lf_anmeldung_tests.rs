//! The GPKE Lieferant's Anfragen go out as messages their AHB column accepts,
//! to the party the column names (UTILMD AHB Strom 2.2).
//!
//! The Anmeldung 55001 makes `SG4 STS+7` Muss with `E01`/`E03` (Kap. 8.2,
//! S. 73); the Abmeldung 55004 with its Ergänzung (Kap. 5.4, S. 165–166); the
//! Kündigung 55016 is „LFN an LFA" — it goes to the
//! Altlieferant, never the grid operator.

use std::sync::Arc;

use mako_engine::ids::TenantId;
use mako_engine::outbox::OutboxStore as _;

use super::*;

const LF_MP_ID: &str = "9900555000003";
const NB_MP_ID: &str = "9900357000004";
const LFA_MP_ID: &str = "9900555000010";
const MALO_ID: &str = "51238696012";

async fn lf_state() -> CommandsApiState {
    let store = mako_engine::store_slatedb::SlateDbStore::open_in_memory()
        .await
        .expect("open in-memory SlateDB");
    let state = CommandsApiState {
        tenant_id: TenantId::from_tenant(LF_MP_ID),
        tenant: "stadtwerke-test".to_owned(),
        parties: crate::party_registry::MpIdRegistry::single(LF_MP_ID),
        configured_marktrollen: vec!["LF".to_owned()],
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
                    { "marketPartnerId": NB_MP_ID, "executionTimeFrom": "2000-01-01T00:00:00Z" }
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

/// Render an outbox entry as the LF sends it.
fn wire(msg: &mako_engine::outbox::OutboxMessage) -> String {
    let registry = crate::core::party_registry::MpIdRegistry::from_config(&[
        crate::core::config::PartyConfig {
            mp_id: LF_MP_ID.to_owned(),
            roles: vec!["LF".to_owned()],
            primary: true,
            agency: None,
            as4: None,
        },
    ])
    .expect("registry");
    let rendered = crate::orchestrator::edifact_renderer::render_to_wire_bytes(msg, &registry)
        .unwrap_or_else(|e| panic!("the UTILMD renders: {e}"));
    rendered.bytes.iter().map(|&b| char::from(b)).collect()
}

/// What the profile in force says about the one UTILMD `body` makes `command`
/// write, and the wire: empty findings when it passes.
async fn door(command: &str, body: &serde_json::Value) -> (Vec<String>, String, String) {
    let state = lf_state().await;
    if let Err(e) =
        dispatch_command(&state, mako_engine::envelope::Akteur::System, command, body).await
    {
        return (
            vec![format!("{command} refused: {e:?}")],
            String::new(),
            String::new(),
        );
    }
    let sent = utilmd(&state).await;
    assert_eq!(sent.len(), 1, "{command}: one UTILMD");
    let edi = wire(&sent[0]);
    let mut found = crate::orchestrator::edifact_renderer::sending_refusals(&edi);
    if !found.is_empty() {
        found.push(edi.replace('\'', "'\n"));
    }
    (found, sent[0].recipient.to_string(), edi)
}

/// A 55001 body as the Lieferant's contract states it.
fn anmeldung(grund: Option<&str>) -> serde_json::Value {
    let mut body = serde_json::json!({
        "malo_id": MALO_ID,
        "lieferbeginn_datum": "2026-12-01",
        "bilanzkreis": "11XBK-LF-------9",
        "haushaltskunde": true,
        "enfg_grundlage": "ZG1",
        "kunde": {
            "vorname": "Erika",
            "nachname": "Mustermann",
            "anschrift": {
                "strasse": "Hauptstraße", "hausnummer": "1",
                "postleitzahl": "50667", "ort": "Köln", "landescode": "DE"
            }
        },
    });
    if let Some(grund) = grund {
        body["transaktionsgrund"] = grund.into();
    }
    body
}

/// The Anmeldung 55001 the door writes passes its column under either Grund
/// it admits, `E01` Ein-/Auszug and `E03` Wechsel, with the `ZW4` Ergänzung
/// (UTILMD AHB Strom 2.2 Kap. 8.2, S. 73).
#[tokio::test]
async fn a_55001_from_the_door_passes_its_profile() {
    for grund in ["E01", "E03"] {
        let (found, recipient, edi) =
            door("gpke.lieferbeginn.anmelden", &anmeldung(Some(grund))).await;
        assert!(found.is_empty(), "55001 {grund}:\n{}", found.join("\n"));
        assert_eq!(recipient, NB_MP_ID);
        assert!(edi.contains(&format!("STS+7++{grund}+ZW4'")), "{edi}");
        for place in [
            "SEQ+Z01'CCI+++Z15'",
            "SEQ+Z75'CCI+Z61++ZG1'",
            "NAD+Z09",
            "NAD+Z04",
        ] {
            assert!(edi.contains(place), "{place} in {edi}");
        }
    }
}

/// The UTILMD a process writes carries the format version the process runs
/// under, so the renderer can send it in that release after a cutover.
#[tokio::test]
async fn the_outbox_entry_carries_its_process_format_version() {
    let state = lf_state().await;
    dispatch_command(
        &state,
        mako_engine::envelope::Akteur::System,
        "gpke.lieferbeginn.anmelden",
        &anmeldung(Some("E03")),
    )
    .await
    .expect("the 55001 is written");
    let sent = utilmd(&state).await;
    assert_eq!(sent.len(), 1);
    assert_eq!(
        sent[0].format_version.as_ref(),
        Some(&super::latest_format_version())
    );
}

/// The Kunde a 55001 names is Muss — the Gruppenzuordnung, the Grundlage nach
/// EnFG and the Kunde des Lieferanten with his Korrespondenzanschrift (UTILMD
/// AHB Strom 2.2 Kap. 8.2, S. 83–86). A body without one, or whose EnFG
/// Grundlage claims a privilege without naming it, is refused naming the
/// segment.
#[tokio::test]
async fn a_55001_names_its_kunde() {
    let state = lf_state().await;
    for (key, value, named) in [
        ("kunde", None, "kunde"),
        ("haushaltskunde", None, "haushaltskunde"),
        ("enfg_grundlage", None, "enfg_grundlage"),
        ("enfg_grundlage", Some(serde_json::json!("ZF9")), "SG10 CAV"),
        ("enfg_grundlage", Some(serde_json::json!("Z99")), "SEQ+Z75"),
        (
            "kunde",
            Some(serde_json::json!({ "nachname": "Mustermann" })),
            "NAD+Z09",
        ),
    ] {
        let mut body = anmeldung(Some("E03"));
        match value {
            Some(v) => body[key] = v,
            None => {
                body.as_object_mut().expect("an object").remove(key);
            }
        }
        let refused = dispatch_command(
            &state,
            mako_engine::envelope::Akteur::System,
            "gpke.lieferbeginn.anmelden",
            &body,
        )
        .await;
        assert!(
            matches!(&refused, Err(DispatchError::InvalidPayload(m)) if m.contains(named)),
            "{key}: {refused:?}"
        );
    }
    assert!(utilmd(&state).await.is_empty());
}

/// A 55001 without its `SG4 STS+7` Transaktionsgrund is refused naming the
/// segment, and one with a code the column does not admit is refused too;
/// nothing is written.
#[tokio::test]
async fn a_55001_needs_a_grund_its_column_admits() {
    let state = lf_state().await;
    let refused = dispatch_command(
        &state,
        mako_engine::envelope::Akteur::System,
        "gpke.lieferbeginn.anmelden",
        &anmeldung(None),
    )
    .await;
    assert!(
        matches!(&refused, Err(DispatchError::InvalidPayload(m))
            if m.contains("SG4 STS+7") && m.contains("transaktionsgrund")),
        "{refused:?}"
    );
    let mut foreign_ergaenzung = anmeldung(Some("E03"));
    foreign_ergaenzung["transaktionsgrund_ergaenzung"] = "ZW3".into();
    for body in [
        anmeldung(Some("E02")),
        anmeldung(Some("ZT5")),
        anmeldung(Some("")),
        foreign_ergaenzung,
    ] {
        let refused = dispatch_command(
            &state,
            mako_engine::envelope::Akteur::System,
            "gpke.lieferbeginn.anmelden",
            &body,
        )
        .await;
        assert!(
            matches!(&refused, Err(e) if e.refused_payload().is_some_and(|m| m.contains("STS+7"))),
            "{body}: {refused:?}"
        );
    }
    assert!(utilmd(&state).await.is_empty());
}

/// The Abmeldung 55004 the door writes passes its column, under an Ende-Grund
/// and under an Aufhebung, which names the confirmed Beginn instead (`[7]`).
#[tokio::test]
async fn a_55004_from_the_door_passes_its_profile() {
    for (grund, ergaenzung, date) in [
        ("ZT5", "ZW4", "DTM+93:"),
        ("E01", "ZW4", "DTM+93:"),
        ("ZT5", "ZW3", "DTM+93:"),
        ("ZH2", "ZW4", "DTM+92:"),
    ] {
        let body = serde_json::json!({
            "malo_id": MALO_ID,
            "lieferende_datum": "2026-12-31",
            "transaktionsgrund": grund,
            "transaktionsgrund_ergaenzung": ergaenzung,
        });
        let (found, recipient, edi) = door("gpke.lieferende.anmelden", &body).await;
        assert!(
            found.is_empty(),
            "55004 {grund}/{ergaenzung}:\n{}",
            found.join("\n")
        );
        assert_eq!(recipient, NB_MP_ID);
        assert!(edi.contains("RFF+Z13:55004'"), "{edi}");
        assert!(
            edi.contains(&format!("STS+7++{grund}+{ergaenzung}'")),
            "{edi}"
        );
        assert!(edi.contains(date), "{grund}: {edi}");
    }
}

/// A 55004 without its Transaktionsgrund, or with a code the column does not
/// admit, is refused and nothing is written.
#[tokio::test]
async fn a_55004_needs_a_grund_its_column_admits() {
    let state = lf_state().await;
    for body in [
        serde_json::json!({ "malo_id": MALO_ID, "lieferende_datum": "2026-12-31" }),
        serde_json::json!({
            "malo_id": MALO_ID, "lieferende_datum": "2026-12-31", "transaktionsgrund": "E03"
        }),
        serde_json::json!({
            "malo_id": MALO_ID, "lieferende_datum": "2026-12-31", "transaktionsgrund": "ZT5",
            "transaktionsgrund_ergaenzung": "ZW0"
        }),
    ] {
        let refused = dispatch_command(
            &state,
            mako_engine::envelope::Akteur::System,
            "gpke.lieferende.anmelden",
            &body,
        )
        .await;
        assert!(
            matches!(&refused, Err(e) if e.refused_payload().is_some()),
            "{body}: {refused:?}"
        );
    }
    assert!(utilmd(&state).await.is_empty());
}

/// Without a stated Ergänzung the 55004 names the Lokationsart the NB's
/// MaLo-Ident record gives — `consumption` is the verbrauchende `ZW4`.
#[tokio::test]
async fn an_unstated_ergaenzung_is_the_malos_energy_direction() {
    let body = serde_json::json!({
        "malo_id": MALO_ID, "lieferende_datum": "2026-12-31", "transaktionsgrund": "ZT5"
    });
    let (found, _, edi) = door("gpke.lieferende.anmelden", &body).await;
    assert!(found.is_empty(), "{}", found.join("\n"));
    assert!(edi.contains("STS+7++ZT5+ZW4'"), "{edi}");
}

/// The Kündigung 55016 goes to the Altlieferant the caller names — not to the
/// grid operator — and passes its column.
#[tokio::test]
async fn a_55016_goes_to_the_altlieferant_and_passes_its_profile() {
    let body = serde_json::json!({
        "malo_id": MALO_ID,
        "kuendigung_datum": "2026-12-31",
        "lfa_mp_id": LFA_MP_ID,
    });
    let (found, recipient, edi) = door("gpke.kuendigung.anmelden", &body).await;
    assert!(found.is_empty(), "55016:\n{}", found.join("\n"));
    assert_eq!(recipient, LFA_MP_ID);
    assert!(edi.contains("RFF+Z13:55016'"), "{edi}");
    assert!(edi.contains(&format!("NAD+MR+{LFA_MP_ID}::293'")), "{edi}");

    let state = lf_state().await;
    let refused = dispatch_command(
        &state,
        mako_engine::envelope::Akteur::System,
        "gpke.kuendigung.anmelden",
        &serde_json::json!({ "malo_id": MALO_ID, "kuendigung_datum": "2026-12-31" }),
    )
    .await;
    assert!(
        matches!(&refused, Err(DispatchError::InvalidPayload(m)) if m.contains("lfa_mp_id")),
        "{refused:?}"
    );
}

/// Guard: every Anfrage door whose AHB column is „LFN an LFA" sends to the
/// Altlieferant it is given, never to the grid operator the MaLo cache names.
///
/// The column's own „Kommunikation von" decides which doors this covers, so a
/// new Kündigung door is held here the moment it is registered: one missing
/// from [`LFA_DOORS`] fails until it states its body.
#[tokio::test]
async fn every_lfn_an_lfa_door_sends_to_the_altlieferant() {
    /// `(command, sender, Altlieferant, body)` — each in its own Sparte's
    /// codes: a BDEW-Codenummer for Strom, a DVGW-Codenummer for Gas.
    const LFA_DOORS: &[(&str, &str, &str, &str)] = &[
        (
            "gpke.kuendigung.anmelden",
            "9900555000003",
            "9900555000010",
            r#"{"malo_id":"51238696012","kuendigung_datum":"2026-12-31","lfa_mp_id":"9900555000010"}"#,
        ),
        (
            "geli.kuendigung.anmelden",
            "9805550000003",
            "9805550000010",
            r#"{"malo_id":"51238696012","process_date":"20261231","lfa_mp_id":"9805550000010"}"#,
        ),
    ];
    let communication = |pid: u32| {
        edi_energy::registry::ReleaseRegistry::global()
            .all_profiles()
            .iter()
            .filter_map(|p| p.anwendungsfall(pid))
            .find_map(|af| af.communication.clone())
    };
    let gated: Vec<&str> = super::registry::COMMAND_REGISTRY
        .iter()
        .filter(|d| {
            d.primary_pid
                .is_some_and(|p| communication(p.as_u32()).as_deref() == Some("LFN an LFA"))
        })
        .map(|d| d.name)
        .collect();
    assert!(
        gated.len() >= 2,
        "found only {gated:?} — the profile lookup reads nothing"
    );
    for name in &gated {
        let Some((_, sender, lfa, body)) = LFA_DOORS.iter().find(|(n, ..)| n == name) else {
            panic!("{name} is „LFN an LFA“ and has no body in LFA_DOORS");
        };
        let mut state = lf_state().await;
        state.configured_marktrollen = vec!["LF".to_owned(), "LFG".to_owned()];
        state.parties = crate::party_registry::MpIdRegistry::single(sender);
        let body: serde_json::Value = serde_json::from_str(body).expect("body");
        dispatch_command(&state, mako_engine::envelope::Akteur::System, name, &body)
            .await
            .unwrap_or_else(|e| panic!("{name}: {e:?}"));
        let sent = utilmd(&state).await;
        assert_eq!(sent.len(), 1, "{name}");
        assert_eq!(
            sent[0].recipient.as_ref(),
            *lfa,
            "{name} went to {}",
            sent[0].recipient
        );
    }
}

/// The eight ordinary replies address one supplier transaction (UTILMD AHB Strom 2.2 ch. 8, pp. 63, 70, 87, 168).
#[tokio::test]
async fn each_supplier_change_answer_resolves_its_original_transaction() {
    use crate::ingest_dispatcher::{EdifactIngestDispatcher, IngestOutcome};
    use edi_energy::profile::SkeletonParties;

    for &pid in mako_gpke::lf_anmeldung::ANTWORT_PIDS_LF {
        let state = lf_state().await;
        let (request, respondent, body, date_field) = match pid {
            55002 | 55003 => (
                55001,
                NB_MP_ID,
                anmeldung(Some("E03")),
                "lieferbeginn_datum",
            ),
            55005 | 55006 => (
                55004,
                NB_MP_ID,
                serde_json::json!({"malo_id": MALO_ID, "lieferende_datum": "2026-12-31", "transaktionsgrund": "ZT5"}),
                "lieferende_datum",
            ),
            55017 | 55018 => (
                55016,
                LFA_MP_ID,
                serde_json::json!({"malo_id": MALO_ID, "kuendigung_datum": "2026-12-31", "lfa_mp_id": LFA_MP_ID}),
                "kuendigung_datum",
            ),
            55078 | 55080 => (
                55077,
                NB_MP_ID,
                serde_json::json!({"malo_id": MALO_ID, "lieferbeginn_datum": "2026-12-31", "bilanzkreis": "11XBK-LF-------9", "transaktionsgrund": "E03", "transaktionsgrund_ergaenzung": "ZW0"}),
                "lieferbeginn_datum",
            ),
            _ => panic!("missing answer fixture for {pid}"),
        };
        let DispatchOutcome::Spawned {
            process_id: expected,
        } = als(
            mako_engine::envelope::Akteur::System,
            gpke::dispatch_lf_anmeldung(&state, &body, request, date_field),
        )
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
            (answer.replace(respondent, "9908888000001"), false),
            (answer.replace(LF_MP_ID, "9908888000001"), false),
            (answer.replace("RFF+TN:", "RFF+ACW:"), false),
            (answer.clone(), true),
        ] {
            let msg = edi_energy::parse(wire.as_bytes()).unwrap();
            let verdict = dispatcher
                .dispatch(
                    &msg,
                    mako_gpke::lf_anmeldung::WORKFLOW_NAME,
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
                        mako_gpke::lf_anmeldung::WORKFLOW_NAME,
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
    }
}

#[tokio::test]
async fn continuation_pins_the_operator_at_berlin_midnight() {
    use mako_engine::ids::{ConversationId, CorrelationId, EventId, ProcessId, StreamId};
    let state = lf_state().await;
    let mut record = state.malo_cache.get(MALO_ID).await.unwrap().unwrap();
    let slices = &mut record
        .data_market_location
        .data_market_location_network_operators;
    let mut next = slices[0].clone();
    next.market_partner_id = "9900357000003".parse().unwrap();
    next.execution_time_from = "2026-11-30T23:00:00Z".into();
    slices[0].execution_time_until = Some(next.execution_time_from.clone());
    slices.push(next);
    state.malo_cache.upsert(&record).await.unwrap();
    let tx_id = uuid::Uuid::new_v4().to_string();
    let result = crate::malo_cache::MaloIdentResolved {
        tx_id: tx_id.clone(),
        malo_id: MALO_ID.into(),
        nb_mp_id: NB_MP_ID.into(),
        resolved_at: time::OffsetDateTime::UNIX_EPOCH,
    };
    let notice = mako_engine::outbox::OutboxMessage::new(
        StreamId::new("api-webdienste/maloid"),
        ProcessId::new(),
        state.tenant_id,
        CorrelationId::new(),
        ConversationId::new(),
        EventId::new(),
        "MaloIdentified",
        "erp",
        serde_json::json!({"tx_id":tx_id, "malo_id":MALO_ID, "nb_mp_id":NB_MP_ID,
            "sender_market_partner_id":LF_MP_ID, "tenant_id":state.tenant_id.to_string()}),
    );
    state
        .maloid_result_cache
        .publish_result(&result, &notice)
        .await
        .unwrap();
    let mut body = anmeldung(Some("E03"));
    body.as_object_mut().unwrap().remove("malo_id");
    body["tx_id"] = tx_id.into();
    let resume = |payload| {
        dispatch_command(
            &state,
            mako_engine::envelope::Akteur::System,
            "maloid.lieferbeginn.fortsetzen",
            payload,
        )
    };
    let refused = resume(&body).await;
    assert!(
        matches!(refused, Err(DispatchError::InvalidPayload(ref reason)) if reason.contains("network operator")),
        "{refused:?}"
    );
    let mut body = body.clone();
    body["lieferbeginn_datum"] = "2026-11-30".into();
    let mut extra = body.clone();
    extra["typo"] = true.into();
    assert!(resume(&extra).await.is_err());
    assert!(utilmd(&state).await.is_empty());
    resume(&body).await.unwrap();
    assert_eq!(&*utilmd(&state).await[0].recipient, NB_MP_ID);
}

/// The Lieferant withdraws an unanswered Anfrage of each category with a
/// 55022 its column accepts, and the receiver's 55023 / 55024 reaches that
/// Anfrage by the 55022's `IDE+24` and `BGM` category alone (UTILMD AHB Strom
/// 2.2 Kap. 9.6): a 55023 withdraws it, a 55024 leaves it waiting. An answer
/// naming another Vorgang, another category or another party reaches nothing.
#[tokio::test]
async fn the_lf_withdraws_an_unanswered_anfrage_and_applies_the_addressed_answer() {
    use crate::ingest_dispatcher::{EdifactIngestDispatcher, IngestOutcome};
    use edi_energy::profile::SkeletonParties;
    use mako_gpke::lf_anmeldung::{GpkeLfAnmeldungWorkflow, LfAnmeldungState};

    let abmeldung = serde_json::json!({
        "malo_id": MALO_ID, "lieferende_datum": "2026-12-31", "transaktionsgrund": "ZT5"
    });
    let kuendigung = serde_json::json!({
        "malo_id": MALO_ID, "kuendigung_datum": "2026-12-31", "lfa_mp_id": LFA_MP_ID
    });
    for (request, respondent, body, date_field, category) in [
        (
            55001,
            NB_MP_ID,
            anmeldung(Some("E03")),
            "lieferbeginn_datum",
            "E01",
        ),
        (55004, NB_MP_ID, abmeldung, "lieferende_datum", "E02"),
        (55016, LFA_MP_ID, kuendigung, "kuendigung_datum", "E35"),
    ] {
        for (pid, code) in [(55_023, "E15"), (55_024, "ZE1")] {
            let state = lf_state().await;
            let storno = serde_json::json!({ "malo_id": MALO_ID });
            let nothing_open = dispatch_command(
                &state,
                mako_engine::envelope::Akteur::System,
                "gpke.stornierung.initiieren",
                &storno,
            )
            .await;
            assert!(
                matches!(&nothing_open, Err(DispatchError::InvalidPayload(m)) if m.contains("no unanswered Anfrage")),
                "{nothing_open:?}"
            );
            let DispatchOutcome::Spawned {
                process_id: expected,
            } = als(
                mako_engine::envelope::Akteur::System,
                gpke::dispatch_lf_anmeldung(&state, &body, request, date_field),
            )
            .await
            .unwrap()
            else {
                panic!("expected the Anfrage {request}")
            };
            let original = utilmd(&state).await[0].payload["vorgangsnummer"]
                .as_str()
                .unwrap()
                .to_owned();
            let outcome = dispatch_command(
                &state,
                mako_engine::envelope::Akteur::System,
                "gpke.stornierung.initiieren",
                &storno,
            )
            .await
            .unwrap();
            assert!(
                matches!(outcome, DispatchOutcome::Dispatched { process_id } if process_id == expected),
                "{request}: the 55022 belongs to its Anfrage"
            );
            let sent = utilmd(&state).await;
            let cancellation = sent
                .iter()
                .find(|msg| msg.payload["pid"] == 55_022)
                .expect("the 55022 is queued");
            assert_eq!(cancellation.recipient.as_ref(), respondent, "{request}");
            let edi = wire(cancellation);
            let found = crate::orchestrator::edifact_renderer::sending_refusals(&edi);
            assert!(found.is_empty(), "{request}: {found:#?}\n{edi}");
            assert!(edi.contains(&format!("BGM+{category}+")), "{edi}");
            assert!(edi.contains(&format!("RFF+ACW:{original}'")), "{edi}");
            assert!(edi.contains("STS+7++E05'"), "{edi}");
            let tn = cancellation.payload["vorgangsnummer"].as_str().unwrap();
            // A second 55022 waits for the answer to the first.
            assert!(
                dispatch_command(
                    &state,
                    mako_engine::envelope::Akteur::System,
                    "gpke.stornierung.initiieren",
                    &storno,
                )
                .await
                .is_err(),
                "{request}: one Stornierung at a time"
            );

            let code_id = edi_energy::Pruefidentifikator::new(pid).unwrap();
            let profile = edi_energy::ReleaseRegistry::global()
                .all_profiles()
                .iter()
                .filter(|profile| profile.has_anwendungsfall(code_id))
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
            let skeleton = String::from_utf8_lossy(&bytes).into_owned();
            let set = |wire: &str, segment: &str, value: &str| {
                let (head, rest) = wire
                    .split_once(segment)
                    .unwrap_or_else(|| panic!("{pid} lacks {segment}: {wire}"));
                let (_, tail) = rest.split_once('\'').unwrap();
                format!("{head}{segment}{value}'{tail}")
            };
            let liste = mako_gpke::lf_stornierung::codeliste(pid).unwrap();
            let answer = set(&skeleton, "RFF+TN:", tn);
            let answer = set(&answer, "STS+E01++", &format!("{code}:{liste}"));
            let (head, rest) = answer.split_once("BGM+").unwrap();
            let (_, tail) = rest.split_once('+').unwrap();
            let answer = format!("{head}BGM+{category}+{tail}");
            let other_category = if category == "E01" { "E02" } else { "E01" };
            let dispatcher = EdifactIngestDispatcher::new(
                state.store.clone(),
                state.snapshot_store.clone(),
                100,
                state.tenant_id,
            );
            for (wire, matching) in [
                (answer.replace(tn, &original), false),
                (answer.replace(respondent, "9908888000001"), false),
                (
                    answer.replace(
                        &format!("BGM+{category}+"),
                        &format!("BGM+{other_category}+"),
                    ),
                    false,
                ),
                (answer.replace("RFF+TN:", "RFF+ACW:"), false),
                (answer.clone(), true),
            ] {
                let msg = edi_energy::parse(wire.as_bytes()).unwrap();
                let verdict = dispatcher
                    .dispatch(
                        &msg,
                        mako_gpke::lf_anmeldung::WORKFLOW_NAME,
                        pid,
                        time::OffsetDateTime::now_utc(),
                    )
                    .await;
                if matching {
                    assert!(
                        matches!(verdict, Ok(IngestOutcome::Dispatched { process_id, .. }) if process_id == expected),
                        "{request}/{pid}: {verdict:?}\n{wire}"
                    );
                } else {
                    assert!(
                        matches!(verdict, Err(_) | Ok(IngestOutcome::Skipped { .. })),
                        "{request}/{pid}: {verdict:?}"
                    );
                }
            }
            let identity = find_identity(&state, MALO_ID, mako_gpke::lf_anmeldung::WORKFLOW_NAME)
                .await
                .unwrap();
            let current =
                mako_engine::process::Process::<GpkeLfAnmeldungWorkflow, _>::from_identity(
                    state.store.clone(),
                    identity,
                )
                .state()
                .await
                .unwrap();
            if pid == 55_023 {
                assert!(
                    matches!(current, LfAnmeldungState::Storniert(_)),
                    "{request}: {current:?}"
                );
                // The withdrawn Anfrage no longer holds the Marktlokation.
                als(
                    mako_engine::envelope::Akteur::System,
                    gpke::dispatch_lf_anmeldung(&state, &body, request, date_field),
                )
                .await
                .unwrap_or_else(|e| panic!("{request}: a new Anfrage after the 55023: {e:?}"));
            } else {
                assert!(
                    matches!(current, LfAnmeldungState::Pending(_)),
                    "{request}: {current:?}"
                );
                assert_eq!(
                    current
                        .stornierung()
                        .and_then(|s| s.antwort.as_ref())
                        .map(|a| a.code.as_str()),
                    Some(code)
                );
            }
        }
    }
}
