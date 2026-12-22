//! End-to-end loopback: ESA Wertebestellung handshake (WiM Strom Teil 2 Kap. 4)
//! driven through the **real** command dispatcher, outbox, EDIFACT renderer and
//! ingest dispatcher.
//!
//! What it proves: every step after the opening REQOTE correlates by the
//! Belegnummer its own Zuordnungsschlüssel names, because a conformant ORDERS,
//! ORDCHG or ORDRSP of Kapitel 4 carries **no location at all**.
//!
//! ```text
//!   ESA (tenant A)                                   MSB (tenant B)
//!   ─────────────────────────────────────────────────────────────────
//!   esa.werteanfrage.stellen ─ REQOTE 35003 ─►   spawn (LOC+172, ZO-T17)
//!            (resume by RFF+AAV) ◄─ QUOTES 15003 ─ wim.wertebestellung.anbieten
//!   esa.bestellung.beauftragen ─ ORDERS 17007 ─► resume by RFF+AAG (ZG-T24)
//!            (resume by RFF+ON) ◄─ ORDRSP 19011 ─ …bestellung-beantworten
//!   esa.stornierung.beauftragen ─ ORDCHG 39002 ─► resume by RFF+ON (ZG-T51)
//!            (resume by RFF+ACW) ◄─ ORDRSP 19013 ─ …stornierung-beantworten
//! ```
//!
//! Both roles share one store; each role owns its own tenant, command state and
//! ingest dispatcher, exactly as two market partners would. Party identifiers
//! are `mp_id`s (BDEW/DVGW market-participant codes), never "GLN".

use mako_engine::deadline::DeadlineStore as _;
use std::sync::Arc;

use edi_energy::{AnyMessage, EdiEnergyMessage as _};
use mako_engine::{ids::TenantId, outbox::OutboxStore, store_slatedb::SlateDbStore};
use makod::commands_api::{CommandsApiState, DispatchError, DispatchOutcome, dispatch_command};
use makod::ingest_dispatcher::{EdifactIngestDispatcher, IngestOutcome};

const ESA_MP_ID: &str = "9905550000005";
const MSB_MP_ID: &str = "9900357000004";
const MALO_ID: &str = "51238696012"; // 11-digit Marktlokations-ID

/// Build a `CommandsApiState` over the shared store for one market role.
fn command_state(
    store: &Arc<SlateDbStore>,
    tenant: TenantId,
    sender_mp_id: &str,
    marktrolle: &str,
) -> CommandsApiState {
    CommandsApiState {
        tenant_id: tenant,
        tenant: "stadtwerke-test".to_owned(),
        parties: Arc::new(
            makod::party_registry::MpIdRegistry::from_config(&[makod::config::PartyConfig {
                mp_id: sender_mp_id.to_owned(),
                roles: vec![marktrolle.to_owned()],
                primary: true,
                agency: None,
                as4: None,
            }])
            .unwrap(),
        ),
        configured_marktrollen: vec![marktrolle.to_uppercase()],
        max_body_bytes: 1_048_576,
        snapshot_interval: 100,
        cedar: Arc::new(
            makod::cedar_authz::CedarAuthorizer::unauthenticated().expect("infallible"),
        ),
        snapshot_store: store.as_snapshot_store(),
        malo_cache: Arc::new(makod::malo_cache::SlateDbMaloCache::new(
            (**store).clone(),
            tenant,
        )),
        maloid_result_cache: makod::malo_cache::MaloIdentResultCache::new((**store).clone()),
        store: Arc::clone(store),
        marktd_client: None,
    }
}

async fn consent_registry(
    active: bool,
    pause: Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>,
) -> Arc<mako_markt::marktd_client::MarktdClient> {
    consent_endpoint(active, pause, None).await
}

async fn consent_endpoint(
    active: bool,
    pause: Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>,
    inbound: Option<tokio::sync::mpsc::UnboundedSender<String>>,
) -> Arc<mako_markt::marktd_client::MarktdClient> {
    use axum::{Router, extract::Query, routing::get};
    use mako_markt::repository::{ConsentCode, ConsentDecision};
    use std::collections::HashMap;

    let app = Router::new().route(
        "/api/v1/esa/consent-check",
        get(move |Query(query): Query<HashMap<String, String>>| {
            let pause = pause.clone();
            let inbound = inbound.clone();
            async move {
                if let Some((checking, resume)) = pause {
                    checking.notify_one();
                    resume.notified().await;
                }
                let perspective = if let Some(inbound) = inbound {
                    inbound
                        .send(query.get("location_id").cloned().unwrap_or_default())
                        .unwrap();
                    "msb_inbound"
                } else {
                    "esa_outbound"
                };
                let code = if query.get("esa_mp_id").map(String::as_str) != Some(ESA_MP_ID)
                    || query.get("msb_mp_id").map(String::as_str) != Some(MSB_MP_ID)
                    || query.get("location_id").map(String::as_str) != Some(MALO_ID)
                    || query.get("perspective").map(String::as_str) != Some(perspective)
                {
                    ConsentCode::NoConsent
                } else if active {
                    ConsentCode::Active
                } else {
                    ConsentCode::Revoked
                };
                axum::Json(ConsentDecision::from_code(code))
            }
        }),
    );
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = socket.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });
    Arc::new(mako_markt::marktd_client::MarktdClient::new(
        format!("http://{addr}"),
        "test-key".into(),
        reqwest::Client::new(),
    ))
}

fn party_registry() -> makod::party_registry::MpIdRegistry {
    use makod::config::PartyConfig;
    makod::party_registry::MpIdRegistry::from_config(&[
        PartyConfig {
            mp_id: ESA_MP_ID.to_owned(),
            roles: vec!["ESA".to_owned()],
            primary: true,
            agency: None,
            as4: None,
        },
        PartyConfig {
            mp_id: MSB_MP_ID.to_owned(),
            roles: vec!["MSB".to_owned()],
            primary: false,
            agency: None,
            as4: None,
        },
    ])
    .expect("valid registry")
}

/// Malformed 21033 consignments and foreign originals leave both ESA requests open.
async fn check_wrong_refusal(dispatcher: &EdifactIngestDispatcher, valid: &str, msg: &AnyMessage) {
    let AnyMessage::Iftsta(report) = msg else {
        panic!("expected IFTSTA")
    };
    let original = report
        .quotation_refusal()
        .expect("addressed status")
        .request;
    let aav = format!("RFF+AAV:{original}'");
    let status = "STS+Z20+Z32+A03:E_0252'";
    let location = format!("LOC+172+{MALO_ID}'");
    let displaced = valid
        .replace(&aav, "")
        .replace("CNI+1'", &format!("{aav}CNI+1'"));
    for wrong in [
        valid.replace(&aav, ""),
        valid.replace(&aav, &format!("{aav}{aav}")),
        valid.replace(&aav, &format!("{aav}RFF+AAV:unrelated'")),
        displaced,
        valid.replace(&aav, "RFF+AAV:unrelated'"),
        valid.replace(MSB_MP_ID, "9900357000028"),
        valid.replace(ESA_MP_ID, "9900357000028"),
        valid.replace(&location, ""),
        valid.replace(&location, "LOC+172+51238696781'"),
        valid.replace(
            &format!("NAD+MR+{ESA_MP_ID}::293"),
            &format!("NAD+MR+{ESA_MP_ID}::332"),
        ),
        valid.replace("CNI+1'", "CNI+1'CNI+2'"),
        valid.replace("CNI+1'", ""),
        valid.replace(status, &format!("{status}{status}")),
        valid.replace(":E_0252'", ":E_0207'"),
        valid.replace("+A03:E_0252'", "+A99:E_0252'"),
        valid.replace(&aav, &format!("{aav}GID+1'FTX+ACB+++unsolicited'")),
    ] {
        assert_ne!(wrong, valid);
        let message = edi_energy::parse(wrong.as_bytes()).unwrap();
        let outcome = dispatcher
            .dispatch(
                &message,
                "wim-preisanfrage",
                21033,
                time::OffsetDateTime::now_utc(),
            )
            .await;
        assert!(
            matches!(outcome, Ok(IngestOutcome::Skipped { .. }) | Err(_)),
            "{wrong}: {outcome:?}"
        );
    }
}

/// Drain every pending outbox entry, render it to wire, parse it, and hand it to
/// the matching role's ingest dispatcher. Returns the ingest outcomes in order.
///
/// This exercises the true relay path: workflow → outbox → renderer → parser →
/// ingest, with the `workflow_name` the runtime's `PidRouter` would assign.
async fn relay_pending(
    store: &Arc<SlateDbStore>,
    registry: &makod::party_registry::MpIdRegistry,
    dispatcher_esa: &EdifactIngestDispatcher,
    dispatcher_msb: &EdifactIngestDispatcher,
) -> Vec<IngestOutcome> {
    let now = time::OffsetDateTime::now_utc() + time::Duration::days(1);
    let pending = OutboxStore::pending(&**store, 100, now)
        .await
        .expect("pending outbox");
    let mut outcomes = Vec::new();
    for om in &pending {
        // ERP notices feed processd and APERAK acknowledges delivery. Neither advances the ESA handshake.
        if om.message_type.as_ref() == "ProcessInitiated" {
            continue;
        }
        if om.message_type.as_ref() == "APERAK" {
            OutboxStore::acknowledge(&**store, om.message_id)
                .await
                .expect("acknowledge");
            continue;
        }
        let wire = makod::edifact_renderer::render_to_wire_bytes(om, registry)
            .unwrap_or_else(|e| panic!("render {} failed: {e:?}", om.message_type));
        let msg = edi_energy::parse(&wire.bytes)
            .unwrap_or_else(|e| panic!("parse {} failed: {e:?}", om.message_type));
        let pid = detect_pid(&msg);
        // Route to (workflow_name, target dispatcher) the way the PidRouter would.
        let (workflow_name, dispatcher) = match (&*om.message_type, pid) {
            // 35003 is ESA-specific and registers straight to the
            // wertebestellung workflow — it never passes through the
            // Preisanfrage stream.
            ("REQOTE", 35003) => ("wim-wertebestellung", dispatcher_msb),
            ("QUOTES", 15003) => ("esa-wertebestellung", dispatcher_esa),
            // A multi-role deployment registers one static owner for 21033 and routes by NAD+MR.
            ("IFTSTA", 21033) => ("wim-preisanfrage", dispatcher_esa),
            ("ORDERS", 17007 | 17008) => ("wim-wertebestellung", dispatcher_msb),
            ("ORDCHG", 39002) => ("wim-wertebestellung", dispatcher_msb),
            ("ORDRSP", 19011..=19014) => ("esa-wertebestellung", dispatcher_esa),
            other => panic!("unexpected outbox message {other:?}"),
        };
        if matches!(pid, 35003 | 15003) {
            let document = msg
                .segments()
                .iter()
                .find(|s| s.tag == "BGM")
                .and_then(|b| b.component_str(1, 0))
                .unwrap();
            assert_ne!(
                msg.message_ref(),
                document,
                "the envelope and the business document have independent identities"
            );
        }
        if pid == 15003 {
            let valid = std::str::from_utf8(&wire.bytes).unwrap();
            let raw = |tag: &str, qualifier: &str| {
                msg.segments()
                    .iter()
                    .find(|s| s.tag == tag && s.component_str(0, 0) == Some(qualifier))
                    .unwrap()
            };
            let original = raw("RFF", "AAV").component_str(0, 1).unwrap();
            let sender = raw("NAD", "MS").component_str(1, 0).unwrap();
            let receiver = raw("NAD", "MR").component_str(1, 0).unwrap();
            let location = raw("LOC", "172").component_str(1, 0).unwrap();
            let aav = format!("RFF+AAV:{original}'");
            let without_aav = valid.replace(&aav, "");
            for wrong in [
                without_aav.replacen("BGM+", &format!("{aav}BGM+"), 1),
                without_aav.replacen("NAD+MS+", &format!("{aav}NAD+MS+"), 1),
                valid.replacen("RFF+AAV:", "RFF+ZZZ:", 1),
                valid.replacen("RFF+AAV:", "RFF+AAV:unrelated'RFF+AAV:", 1),
                valid.replacen("RFF+AAV:", &format!("RFF+AAV:{original}'RFF+AAV:"), 1),
                valid.replacen("NAD+DP'", &format!("NAD+DP'RFF+AAV:{original}'"), 1),
                valid.replacen("NAD+DP'", "NAD+DP'RFF+AAV:unrelated'", 1),
                valid.replacen("RFF+AAV:", "RFF+AAV:other-", 1),
                // Keep the interchange address consistent with NAD so this exercises process selection.
                valid.replace(sender, "9900357000028"),
                valid.replace(receiver, "9900357000028"),
                valid.replacen(&format!("LOC+172+{location}"), "LOC+172+51238696781", 1),
                valid.replacen("NAD+DP'", "NAD+ZZZ'", 1),
            ] {
                assert_ne!(wrong, valid);
                let changed = edi_energy::parse(wrong.as_bytes()).unwrap();
                let outcome = dispatcher
                    .dispatch(
                        &changed,
                        workflow_name,
                        pid,
                        time::OffsetDateTime::now_utc(),
                    )
                    .await
                    .unwrap();
                assert!(
                    matches!(outcome, IngestOutcome::Skipped { .. }),
                    "wrong party, location or original must not move this request: {outcome:?}"
                );
            }
            for marker in ["PRI+CAL:", "PIA+5+", "CUX+2:", "BGM+"] {
                let changed = valid.replace(marker, "ZZZ+");
                assert_ne!(changed, valid);
                let changed = edi_energy::parse(changed.as_bytes()).unwrap();
                let outcome = dispatcher
                    .dispatch(
                        &changed,
                        workflow_name,
                        pid,
                        time::OffsetDateTime::now_utc(),
                    )
                    .await;
                assert!(
                    matches!(outcome, Err(_) | Ok(IngestOutcome::Skipped { .. })),
                    "{marker}: {outcome:?}"
                );
            }
        }
        if pid == 21033 {
            check_wrong_refusal(dispatcher, std::str::from_utf8(&wire.bytes).unwrap(), &msg).await;
        }
        let follow_up = matches!(pid, 17007 | 17008 | 39002 | 19011..=19014);
        let wire_text = std::str::from_utf8(&wire.bytes).unwrap();
        let other_unh = |unh: &str| {
            wire_text
                .replacen(
                    &format!("UNH+{}+", msg.message_ref()),
                    &format!("UNH+{unh}+"),
                    1,
                )
                .replace(
                    &format!("+{}'UNZ+", msg.message_ref()),
                    &format!("+{unh}'UNZ+"),
                )
        };
        let with_new_unh;
        let delivery = if follow_up {
            let party = |role: &str| {
                msg.segments()
                    .iter()
                    .find(|s| s.tag == "NAD" && s.component_str(0, 0) == Some(role))
                    .unwrap()
                    .component_str(1, 0)
                    .unwrap()
            };
            let qualifier = match pid {
                17007 => "AAG",
                17008 | 19013 | 19014 => "ACW",
                _ => "ON",
            };
            let document = msg
                .segments()
                .iter()
                .find(|s| s.tag == "RFF" && s.component_str(0, 0) == Some(qualifier))
                .unwrap()
                .component_str(0, 1)
                .unwrap();
            let reference = format!("RFF+{qualifier}:{document}'");
            let missing = wire_text.replace(&reference, "");
            for wrong in [
                wire_text.replace(party("MS"), "9900357000028"),
                wire_text.replace(party("MR"), "9900357000028"),
                wire_text.replace(&reference, &format!("RFF+{qualifier}:OTHER'")),
                wire_text.replace(&reference, &format!("{reference}{reference}")),
                missing.replacen("BGM+", &format!("{reference}BGM+"), 1),
                missing.replacen("UNT+", &format!("{reference}UNT+"), 1),
            ] {
                assert_ne!(wire_text, wrong);
                let changed = edi_energy::parse(wrong.as_bytes()).unwrap();
                let result = dispatcher
                    .dispatch(
                        &changed,
                        workflow_name,
                        pid,
                        time::OffsetDateTime::now_utc(),
                    )
                    .await;
                assert!(
                    matches!(result, Ok(IngestOutcome::Skipped { .. }) | Err(_)),
                    "{pid} accepts an unaddressed reference: {result:?}"
                );
            }
            with_new_unh = edi_energy::parse(other_unh("FIRSTDELIVERY").as_bytes()).unwrap();
            &with_new_unh
        } else {
            &msg
        };
        let outcome = dispatcher
            .dispatch(
                delivery,
                workflow_name,
                pid,
                time::OffsetDateTime::now_utc(),
            )
            .await
            .unwrap_or_else(|e| panic!("dispatch {} failed: {e:?}", om.message_type));
        if follow_up && matches!(outcome, IngestOutcome::Dispatched { .. }) {
            let replay = edi_energy::parse(other_unh("SECONDDELIVERY").as_bytes()).unwrap();
            let replayed = dispatcher
                .dispatch(&replay, workflow_name, pid, time::OffsetDateTime::now_utc())
                .await
                .unwrap();
            assert!(matches!(
                replayed,
                IngestOutcome::Skipped {
                    reason: "receipt_already_dispatched",
                    ..
                }
            ));
            let datetime = msg
                .segments()
                .iter()
                .find(|s| s.tag == "DTM" && s.component_str(0, 0) == Some("137"))
                .unwrap()
                .component_str(0, 1)
                .unwrap();
            let contradictory = other_unh("CHANGED").replacen(
                &format!("DTM+137:{}", &datetime[..12]),
                "DTM+137:202401080830",
                1,
            );
            let contradictory = edi_energy::parse(contradictory.as_bytes()).unwrap();
            assert!(
                dispatcher
                    .dispatch(
                        &contradictory,
                        workflow_name,
                        pid,
                        time::OffsetDateTime::now_utc()
                    )
                    .await
                    .is_err()
            );
        }
        if matches!(pid, 15003 | 21033) {
            let IngestOutcome::Dispatched { process_id, .. } = &outcome else {
                panic!("offer must address its request")
            };
            let stream = mako_engine::ids::StreamId::for_process(
                TenantId::from_tenant(ESA_MP_ID),
                process_id,
            );
            let validity = async || {
                store
                    .as_deadline_store()
                    .for_stream(&stream)
                    .await
                    .unwrap()
                    .into_iter()
                    .filter(|d| d.label() == mako_wim::esa_wertebestellung::BINDUNGSFRIST_LABEL)
                    .map(|d| (d.deadline_id(), d.due_at()))
                    .collect::<Vec<_>>()
            };
            let first = validity().await;
            let text = std::str::from_utf8(&wire.bytes).unwrap();
            let repeated = text
                .replacen(&format!("UNH+{}+", msg.message_ref()), "UNH+REDLV+", 1)
                .replace(&format!("+{}'UNZ+", msg.message_ref()), "+REDLV'UNZ+");
            assert_ne!(repeated, text);
            let replay = edi_energy::parse(repeated.as_bytes()).unwrap();
            let replayed = dispatcher
                .dispatch(&replay, workflow_name, pid, time::OffsetDateTime::now_utc())
                .await
                .unwrap();
            assert!(
                matches!(replayed, IngestOutcome::Dispatched { process_id: id, .. } if id == *process_id)
            );
            assert_eq!(first, validity().await);
            let date = msg
                .segments()
                .iter()
                .find(|s| s.tag == "DTM" && s.component_str(0, 0) == Some("137"))
                .unwrap()
                .component_str(0, 1)
                .unwrap();
            let changed = repeated.replacen(
                &format!("DTM+137:{}", &date[..12]),
                "DTM+137:202401080830",
                1,
            );
            assert_ne!(repeated, changed);
            let contradictory = edi_energy::parse(changed.as_bytes()).unwrap();
            assert!(
                dispatcher
                    .dispatch(
                        &contradictory,
                        workflow_name,
                        pid,
                        time::OffsetDateTime::now_utc()
                    )
                    .await
                    .is_err()
            );
            assert_eq!(first, validity().await);
        }
        outcomes.push(outcome);
        OutboxStore::acknowledge(&**store, om.message_id)
            .await
            .expect("acknowledge");
    }
    outcomes
}

async fn current_esa_decision(
    state: &CommandsApiState,
    pid: u32,
    product: &str,
) -> (mako_engine::outbox::OutboxMessage, serde_json::Value) {
    let events = state.store.pending_now(100).await.unwrap();
    let mut notices = events.into_iter().filter(|m| {
        m.tenant_id == state.tenant_id
            && m.message_type.as_ref() == "ProcessInitiated"
            && m.payload["pid"] == pid
            && m.payload["messprodukt"] == product
    });
    let notice = notices.next().expect("pending ESA notification");
    assert!(notices.next().is_none());
    let body = serde_json::json!({"malo_id":notice.payload["malo_id"],"messprodukt":product,"esa_mp_id":notice.payload["esa_mp_id"],"request_document":notice.payload["request_document"],"process_id":notice.process_id});
    (notice, body)
}

async fn issue_offer(state: &CommandsApiState, product: &str) {
    let (notice, mut body) = current_esa_decision(state, 35003, product).await;
    body["contact"] = "Messservice".into();
    body["contact_comm"] = "msb@example.de".into();
    body["obis"] = serde_json::json!(["1-1:1.29.0"]);
    body["preise"] =
        serde_json::json!([{ "artikel_id": format!("{product}-02"), "betrag": "0.004500" }]);
    use makod::commands_api::probe::{Urteil, rehearse};
    let command = "wim.wertebestellung.anbieten";
    let before = state.store.pending_now(100).await.unwrap();
    for patch in [
        serde_json::json!({"bindungsfrist": "tomorrow"}),
        serde_json::json!({"bindungsfrist_tage": 0}),
        serde_json::json!({"bindungsfrist_tage": 1.5}),
        serde_json::json!({"bindungsfrist_tage": null}),
        serde_json::json!({"fruehester_start": null}),
        serde_json::json!({"bindungsfrsit": "2027-01-01T00:00:00Z"}),
        serde_json::json!({"melo_id": MALO_ID}),
        serde_json::json!({"obis": ["1-1:1.29.0", 1]}),
        serde_json::json!({"waehrung": "EUR", "currency": "USD"}),
        serde_json::json!({"preise": [{"artikel_id":"9991000003056-02", "betrag":"0.02", "einhet":"KWH"}]}),
        serde_json::json!({"preise": [{"artikel_id":"9991000003056-02", "betrag":"NaN"}]}),
    ] {
        let mut bad = body.clone();
        bad.as_object_mut()
            .unwrap()
            .extend(patch.as_object().unwrap().clone());
        let result = rehearse(state, command, "MSB".into(), &bad).await.unwrap();
        assert_eq!(result.urteil, Urteil::Abgelehnt, "{patch}");
        assert!(
            matches!(
                dispatch_command(state, mako_engine::envelope::Akteur::System, command, &bad).await,
                Err(DispatchError::InvalidPayload(_))
            ),
            "{patch}"
        );
    }
    let result = rehearse(state, command, "MSB".into(), &body).await.unwrap();
    assert_eq!(result.urteil, Urteil::Besteht, "{result:?}");
    assert_eq!(result.nachrichten[0].nachrichtentyp, "QUOTES");
    assert_eq!(
        state.store.pending_now(100).await.unwrap().len(),
        before.len()
    );
    dispatch_command(
        state,
        mako_engine::envelope::Akteur::System,
        "wim.wertebestellung.anbieten",
        &body,
    )
    .await
    .unwrap();
    state.store.acknowledge(notice.message_id).await.unwrap();
}

/// The operator, automation and rehearsal take the same address from the durable notification.
async fn answer_notified(
    state: &CommandsApiState,
    pid: u32,
    product: &str,
    command: &str,
    code: &str,
) {
    let events = state.store.pending_now(100).await.unwrap();
    let (notice, mut body) = current_esa_decision(state, pid, product).await;
    body["antwort_code"] = code.into();
    for (field, wrong) in [
        ("process_id", uuid::Uuid::new_v4().to_string()),
        ("request_documnt", "unrelated".to_owned()),
        ("request_document", "unrelated".to_owned()),
        ("esa_mp_id", MSB_MP_ID.into()),
    ] {
        let mut bad = body.clone();
        bad[field] = wrong.into();
        assert!(
            dispatch_command(state, mako_engine::envelope::Akteur::System, command, &bad)
                .await
                .is_err()
        );
        let rehearsal = makod::commands_api::probe::rehearse(state, command, "MSB".into(), &bad)
            .await
            .unwrap();
        assert_eq!(
            rehearsal.urteil,
            makod::commands_api::probe::Urteil::Abgelehnt
        );
    }
    let probe = makod::commands_api::probe::rehearse(state, command, "MSB".into(), &body)
        .await
        .unwrap();
    assert_eq!(
        probe.urteil,
        makod::commands_api::probe::Urteil::Besteht,
        "{:?}",
        probe.grund
    );
    assert_eq!(
        state.store.pending_now(100).await.unwrap().len(),
        events.len()
    );
    dispatch_command(state, mako_engine::envelope::Akteur::System, command, &body)
        .await
        .unwrap();
    state.store.acknowledge(notice.message_id).await.unwrap();
}

fn detect_pid(msg: &AnyMessage) -> u32 {
    use edi_energy::EdiEnergyMessage as _;
    msg.detect_pruefidentifikator()
        .expect("PID detectable")
        .as_u32()
}

#[tokio::test]
async fn esa_ordrsp_answer_correlates_by_order_reference_not_malo() {
    let store = Arc::new(
        SlateDbStore::open_in_memory()
            .await
            .expect("in-memory store"),
    );
    let tenant_esa = TenantId::from_tenant(ESA_MP_ID);
    let tenant_msb = TenantId::from_tenant(MSB_MP_ID);

    let mut esa = command_state(&store, tenant_esa, ESA_MP_ID, "ESA");
    esa.marktd_client = Some(consent_registry(true, None).await);
    let msb = command_state(&store, tenant_msb, MSB_MP_ID, "MSB");

    let dispatcher_esa = EdifactIngestDispatcher::new(
        Arc::clone(&store),
        store.as_snapshot_store(),
        100,
        tenant_esa,
    );
    // No ESA-partner registration is needed: REQOTE 35003 is ESA-specific
    // (REQOTE AHB 1.2 Kap. 4.3, Kommunikation *ESA an MSB*), so the MSB routes it on
    // the Prüfidentifikator alone — the Preisanfrage family uses
    // 35001/35002/35004/35005 and the two never share a PID.
    let (observed, mut checks) = tokio::sync::mpsc::unbounded_channel();
    let dispatcher_msb = EdifactIngestDispatcher::new(
        Arc::clone(&store),
        store.as_snapshot_store(),
        100,
        tenant_msb,
    )
    .with_marktd_client(Some(consent_endpoint(true, None, Some(observed)).await));

    let registry = party_registry();

    // 1. ESA originates the Werteanfrage (REQOTE 35003) for the Pflicht
    //    Messprodukt „ESA, Marktlokation Wirkarbeit Lastgang ¼ h".
    let request = serde_json::json!({
        "contact": "Messservice", "contact_comm": "esa@example.de",
        "msb_mp_id": MSB_MP_ID, "malo_id": MALO_ID,
        "messprodukt": "9991000003056", "wunschtermin": "2026-03-01",
    });
    let active = esa.marktd_client.take();
    assert!(matches!(
        dispatch_command(
            &esa,
            mako_engine::envelope::Akteur::System,
            "esa.werteanfrage.stellen",
            &request
        )
        .await,
        Err(DispatchError::MarktdUnavailable(_))
    ));
    assert!(
        OutboxStore::pending(
            &*store,
            100,
            time::OffsetDateTime::now_utc() + time::Duration::days(1)
        )
        .await
        .unwrap()
        .is_empty()
    );
    esa.marktd_client = active;
    let out = dispatch_command(
        &esa,
        mako_engine::envelope::Akteur::System,
        "esa.werteanfrage.stellen",
        &request,
    )
    .await
    .expect("werteanfrage");
    assert!(matches!(out, DispatchOutcome::Spawned { .. }), "{out:?}");

    // REQOTE relayed to the MSB spawns its wim-wertebestellung process.
    let outcomes = relay_pending(&store, &registry, &dispatcher_esa, &dispatcher_msb).await;
    assert!(
        matches!(outcomes.as_slice(), [IngestOutcome::Spawned { .. }]),
        "REQOTE must spawn the MSB process; got {outcomes:?}"
    );

    // The ESA matches the backend offer to its REQOTE by RFF+AAV and reads the quoted register.
    issue_offer(&msb, "9991000003056").await;
    let outcomes = relay_pending(&store, &registry, &dispatcher_esa, &dispatcher_msb).await;
    assert!(
        matches!(outcomes.as_slice(), [IngestOutcome::Dispatched { .. }]),
        "QUOTES must resume the ESA process by RFF+AAV; got {outcomes:?}"
    );

    let order = serde_json::json!({"malo_id": MALO_ID});
    let active = esa.marktd_client.take();
    assert!(matches!(
        dispatch_command(
            &esa,
            mako_engine::envelope::Akteur::System,
            "esa.bestellung.beauftragen",
            &order
        )
        .await,
        Err(DispatchError::MarktdUnavailable(_))
    ));
    esa.marktd_client = Some(consent_registry(false, None).await);
    assert!(matches!(
        dispatch_command(
            &esa,
            mako_engine::envelope::Akteur::System,
            "esa.bestellung.beauftragen",
            &order
        )
        .await,
        Err(DispatchError::EsaConsentDenied(_))
    ));
    esa.marktd_client = active;
    assert!(matches!(
        dispatch_command(
            &esa,
            mako_engine::envelope::Akteur::System,
            "esa.bestellung.beauftragen",
            &serde_json::json!({"malo_id": MALO_ID, "msb_mp_id": ESA_MP_ID})
        )
        .await,
        Err(DispatchError::InvalidPayload(_))
    ));
    assert!(
        OutboxStore::pending(
            &*store,
            100,
            time::OffsetDateTime::now_utc() + time::Duration::days(1)
        )
        .await
        .unwrap()
        .iter()
        .all(|message| message.message_type.as_ref() != "ORDERS")
    );

    // 3. ESA places the Bestellung (ORDERS 17007). It references the Angebot in
    //    `RFF+AAG` — its published Zuordnungsschlüssel — and carries no LOC;
    //    the ESA process is indexed under the order Belegnummer for the answer.
    let checking = Arc::new(tokio::sync::Notify::new());
    let resume = Arc::new(tokio::sync::Notify::new());
    esa.marktd_client =
        Some(consent_registry(true, Some((checking.clone(), resume.clone()))).await);
    let place_order = dispatch_command(
        &esa,
        mako_engine::envelope::Akteur::System,
        "esa.bestellung.beauftragen",
        &order,
    );
    let concurrent_withdrawal = async {
        checking.notified().await;
        let stop = dispatch_command(
            &esa,
            mako_engine::envelope::Akteur::System,
            "esa.abbestellung.beauftragen",
            &order,
        );
        tokio::pin!(stop);
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(200), &mut stop)
                .await
                .is_err(),
            "a withdrawal cannot settle during the order's active consent lookup"
        );
        resume.notify_one();
        assert!(matches!(stop.await, Err(DispatchError::EsaStopPending)));
    };
    let (placed, ()) = tokio::time::timeout(std::time::Duration::from_secs(15), async {
        tokio::join!(place_order, concurrent_withdrawal)
    })
    .await
    .expect("order and withdrawal complete");
    assert_eq!(checks.try_recv().as_deref(), Ok(MALO_ID));
    assert!(checks.try_recv().is_err());
    placed.expect("bestellung");
    let outcomes = relay_pending(&store, &registry, &dispatcher_esa, &dispatcher_msb).await;
    assert!(
        matches!(outcomes.as_slice(), [IngestOutcome::Dispatched { .. }]),
        "ORDERS must resume the MSB process; got {outcomes:?}"
    );

    // The order has no LOC. Its consent check must use the location of the offer.
    assert_eq!(checks.try_recv().as_deref(), Ok(MALO_ID));
    assert!(checks.try_recv().is_err());

    // 4. MSB confirms the Bestellung with an ORDRSP 19011 — which carries NO
    //    LOC. It must still resume the ESA process, via the `RFF+ON` reference
    //    to the ORDERS (`ZG-T14`). `A11` is `E_0256`'s only Zustimmungscode,
    //    and its Cluster — not a boolean — is what selects 19011 over 19012.
    answer_notified(
        &msb,
        17007,
        "9991000003056",
        "wim.wertebestellung.bestellung-beantworten",
        "A11",
    )
    .await;
    let outcomes = relay_pending(&store, &registry, &dispatcher_esa, &dispatcher_msb).await;
    assert!(
        matches!(
            outcomes.as_slice(),
            [IngestOutcome::Dispatched {
                workflow_name: "esa-wertebestellung",
                ..
            }]
        ),
        "the LOC-less ORDRSP 19011 must resume the ESA process by RFF+ON; got {outcomes:?}"
    );

    // 5. ESA cancels the not-yet-delivered Bestellung (ORDCHG 39002). The
    //    Stornierung carries NO LOC — it references the original Bestellung in
    //    RFF+ON, and must resume the *same* MSB subscription process (39002 is
    //    consolidated onto the wertebestellung lifecycle, not a standalone flow).
    for bad in [
        serde_json::json!({"malo_id": MALO_ID, "msb_mp_id": ESA_MP_ID}),
        serde_json::json!({"malo_id": MALO_ID, "messproduckt": "9991000003056"}),
        serde_json::json!({"malo_id": MALO_ID, "lokations_id": MALO_ID}),
    ] {
        assert!(matches!(
            dispatch_command(
                &esa,
                mako_engine::envelope::Akteur::System,
                "esa.stornierung.beauftragen",
                &bad
            )
            .await,
            Err(DispatchError::InvalidPayload(_))
        ));
    }
    dispatch_command(
        &esa,
        mako_engine::envelope::Akteur::System,
        "esa.stornierung.beauftragen",
        &serde_json::json!({ "malo_id": MALO_ID }),
    )
    .await
    .expect("stornierung");
    let outcomes = relay_pending(&store, &registry, &dispatcher_esa, &dispatcher_msb).await;
    assert!(
        matches!(
            outcomes.as_slice(),
            [IngestOutcome::Dispatched {
                workflow_name: "wim-wertebestellung",
                ..
            }]
        ),
        "the LOC-less ORDCHG 39002 must resume the MSB process by RFF+ON; got {outcomes:?}"
    );

    // 6. MSB confirms the Stornierung (ORDRSP 19013) — again no LOC; the ESA
    //    resumes by the ORDCHG's Belegnummer echoed in RFF+ACW.
    // `A04` — „Stornierung wird bestätigt", the Zustimmungscode of `E_0257`.
    answer_notified(
        &msb,
        39002,
        "9991000003056",
        "wim.wertebestellung.stornierung-beantworten",
        "A04",
    )
    .await;
    let outcomes = relay_pending(&store, &registry, &dispatcher_esa, &dispatcher_msb).await;
    assert!(
        matches!(
            outcomes.as_slice(),
            [IngestOutcome::Dispatched {
                workflow_name: "esa-wertebestellung",
                ..
            }]
        ),
        "the LOC-less ORDRSP 19013 must resume the ESA process by RFF+ACW; got {outcomes:?}"
    );
}

/// REQOTE AHB 1.2 ch. 4.3 pp. 11–12 and QUOTES AHB 1.1a ch. 4.3 pp. 19–21.
#[tokio::test]
async fn each_addressed_esa_request_owns_its_answer_and_first_frist() {
    use crate::e2e_esa_werteanfrage_reqote::{render, werteanfrage};
    use mako_engine::ids::StreamId;
    use mako_wim::wertebestellung::{ANGEBOT_WINDOW_LABEL, WORKFLOW_NAME};

    let store = Arc::new(SlateDbStore::open_in_memory().await.unwrap());
    let tenant = TenantId::from_tenant("esa-requests");
    let msb = command_state(&store, tenant, MSB_MP_ID, "MSB");
    let dispatcher =
        EdifactIngestDispatcher::new(Arc::clone(&store), store.as_snapshot_store(), 100, tenant)
            .with_mp_id_registry(Arc::new(party_registry()));
    let received_at = time::macros::datetime!(2026-10-05 09:00 UTC);
    let send = async |wire: &str, at| {
        let msg = edi_energy::parse(wire.as_bytes()).unwrap();
        dispatcher.dispatch(&msg, WORKFLOW_NAME, 35003, at).await
    };
    let mut payload = werteanfrage();
    payload["document_id"] = serde_json::json!("ESA-REQUEST-1");
    payload["message_ref"] = serde_json::json!("ABC123");
    let wire = render(payload).unwrap();
    for replacement in ["ZZZ+", "BGM+Z57+conflicting'BGM+"] {
        let wrong = wire.replacen("BGM+", replacement, 1);
        let outcome = send(&wrong, received_at).await;
        assert!(
            matches!(outcome, Err(_) | Ok(IngestOutcome::Skipped { .. })),
            "{wrong}: {outcome:?}"
        );
    }
    let later = received_at + time::Duration::days(2);
    let other_esa = "9900357000028";
    let other_msb = wire.replace(MSB_MP_ID, ESA_MP_ID);
    assert!(matches!(
        send(&other_msb, received_at).await.unwrap(),
        IngestOutcome::Skipped {
            reason: "unaddressed_recipient",
            ..
        }
    ));
    let IngestOutcome::Spawned {
        process_id: first, ..
    } = send(&wire, received_at).await.unwrap()
    else {
        panic!("first request must start a process")
    };
    let stream = StreamId::for_process(tenant, &first);
    let fristen = async || {
        store
            .as_deadline_store()
            .for_stream(&stream)
            .await
            .unwrap()
            .into_iter()
            .filter(|d| d.label() == ANGEBOT_WINDOW_LABEL)
            .map(|d| (d.deadline_id(), d.due_at()))
            .collect::<Vec<_>>()
    };
    let initial = fristen().await;
    assert_eq!(initial.len(), 1);
    let repeated = wire.replace("ABC123", "DEF456");
    assert_ne!(wire, repeated);
    assert!(
        matches!(send(&repeated, later).await.unwrap(), IngestOutcome::Dispatched { process_id, .. } if process_id == first)
    );
    assert_eq!(fristen().await, initial);
    let changed = repeated.replace("Acme ESA Service", "Other contact");
    assert_ne!(repeated, changed);
    assert!(send(&changed, later).await.is_err());
    let changed_location = repeated.replace(MALO_ID, "51238696781");
    assert!(send(&changed_location, later).await.is_err());
    let other = repeated.replace(ESA_MP_ID, other_esa);
    let IngestOutcome::Spawned {
        process_id: second, ..
    } = send(&other, later).await.unwrap()
    else {
        panic!("another ESA owns its request")
    };
    assert_ne!(first, second);
    let third_wire = repeated.replace("ESA-REQUEST-1", "ESA-REQUEST-2");
    let IngestOutcome::Spawned {
        process_id: third, ..
    } = send(&third_wire, later).await.unwrap()
    else {
        panic!("another BGM owns its request")
    };
    assert_ne!(first, third);
    let answer = async |body: &serde_json::Value| {
        dispatch_command(
            &msb,
            mako_engine::envelope::Akteur::System,
            "wim.wertebestellung.anfrage-ablehnen",
            body,
        )
        .await
    };
    let mut body =
        serde_json::json!({"malo_id":MALO_ID, "messprodukt":"9991000003056", "antwort_code":"A03"});
    assert!(matches!(
        answer(&body).await,
        Err(DispatchError::InvalidPayload(_))
    ));
    body["request_document"] = serde_json::json!("ESA-REQUEST-1");
    assert!(matches!(
        answer(&body).await,
        Err(DispatchError::InvalidPayload(_))
    ));
    body["esa_mp_id"] = serde_json::json!(other_esa);
    body["process_id"] = serde_json::json!(first);
    assert!(answer(&body).await.is_err());
    body["process_id"] = serde_json::json!(second);
    let queued = store.pending_now(100).await.unwrap().len();
    let preview = makod::commands_api::probe::rehearse(
        &msb,
        "wim.wertebestellung.anfrage-ablehnen",
        "MSB".to_owned(),
        &body,
    )
    .await
    .unwrap();
    assert_eq!(
        preview.urteil,
        makod::commands_api::probe::Urteil::Besteht,
        "{:?}",
        preview.grund
    );
    let [message] = preview.nachrichten.as_slice() else {
        panic!("one refusal")
    };
    assert_eq!(message.pruefidentifikator, Some(21033));
    assert_eq!(message.empfaenger, other_esa);
    assert!(message.wire.contains("RFF+AAV:ESA-REQUEST-1'"));
    assert_eq!(store.pending_now(100).await.unwrap().len(), queued);
    answer(&body).await.unwrap();
    let pending = store.pending_now(100).await.unwrap();
    let refusals: Vec<_> = pending
        .iter()
        .filter(|e| e.message_type.as_ref() == "IFTSTA")
        .collect();
    assert_eq!(refusals.len(), 1);
    assert_eq!(refusals[0].payload["pid"], 21033);
    assert_eq!(refusals[0].payload["antwort_code"], "A03");
    assert_eq!(refusals[0].payload["antwort_codeliste"], "E_0252");
    assert_eq!(refusals[0].recipient.as_ref(), other_esa);
    assert_eq!(refusals[0].payload["korrelation_ref"], "ESA-REQUEST-1");
    assert!(
        matches!(send(&other, later).await.unwrap(), IngestOutcome::Dispatched { process_id, .. } if process_id == second)
    );
    assert_eq!(
        store
            .pending_now(100)
            .await
            .unwrap()
            .iter()
            .filter(|e| e.message_type.as_ref() == "IFTSTA")
            .count(),
        1
    );
}

/// Two different Kapitel-4.6 Messprodukte at the **same** Marktlokation are two
/// subscriptions, not a duplicate.
///
/// The catalogue offers `9991 00000 305 6` (Wirkarbeit Lastgang ¼ h) and
/// `9991 00000 314 7` (Energiemenge über ein Zeitintervall) for a Marktlokation,
/// and nothing in WiM Teil 2 limits an ESA to one at a time — so the duplicate
/// guard is keyed on the (Meldepunkt, Messprodukt) pair, not the location.
#[tokio::test]
async fn two_messprodukte_at_one_marktlokation_are_two_subscriptions() {
    let store = Arc::new(
        SlateDbStore::open_in_memory()
            .await
            .expect("in-memory store"),
    );
    let tenant_esa = TenantId::from_tenant(ESA_MP_ID);
    let mut esa = command_state(&store, tenant_esa, ESA_MP_ID, "ESA");
    esa.marktd_client = Some(consent_registry(true, None).await);

    let order = |messprodukt: &str| {
        serde_json::json!({
            "contact": "ESA", "contact_comm": "esa@example.de",
            "msb_mp_id": MSB_MP_ID,
            "malo_id": MALO_ID,
            "messprodukt": messprodukt,
            "wunschtermin": "2026-03-01",
        })
    };

    let first = dispatch_command(
        &esa,
        mako_engine::envelope::Akteur::System,
        "esa.werteanfrage.stellen",
        &order("9991000003056"),
    )
    .await
    .expect("Lastgang order");
    assert!(
        matches!(first, DispatchOutcome::Spawned { .. }),
        "{first:?}"
    );

    // A second Werteanfrage for the *same* product is the duplicate the guard
    // exists for.
    let dup = dispatch_command(
        &esa,
        mako_engine::envelope::Akteur::System,
        "esa.werteanfrage.stellen",
        &order("9991000003056"),
    )
    .await
    .expect_err("same product must be refused as a duplicate");
    assert!(
        format!("{dup:?}").contains("DuplicateProcess"),
        "expected a duplicate, got {dup:?}"
    );

    // A different product at the same location is a separate subscription.
    let second = dispatch_command(
        &esa,
        mako_engine::envelope::Akteur::System,
        "esa.werteanfrage.stellen",
        &order("9991000003147"),
    )
    .await
    .expect("Energiemenge order must not collide with the Lastgang order");
    assert!(
        matches!(second, DispatchOutcome::Spawned { .. }),
        "{second:?}"
    );
    let (
        DispatchOutcome::Spawned { process_id: first },
        DispatchOutcome::Spawned { process_id: second },
    ) = (first, second)
    else {
        panic!("two ESA requests are open")
    };
    assert_ne!(first, second);
    for id in [&first, &second] {
        let stream = mako_engine::ids::StreamId::for_process(tenant_esa, id);
        let deadlines = store.as_deadline_store().for_stream(&stream).await.unwrap();
        assert_eq!(
            deadlines
                .iter()
                .filter(|d| d.label() == mako_wim::esa_wertebestellung::ANGEBOT_WINDOW_LABEL)
                .count(),
            1
        );
    }
    let tenant_msb = TenantId::from_tenant(MSB_MP_ID);
    let msb = command_state(&store, tenant_msb, MSB_MP_ID, "MSB");
    let registry = party_registry();
    let dispatcher = |tenant| {
        EdifactIngestDispatcher::new(Arc::clone(&store), store.as_snapshot_store(), 100, tenant)
            .with_mp_id_registry(Arc::new(party_registry()))
    };
    let esa_dispatcher = dispatcher(tenant_esa);
    let msb_dispatcher = dispatcher(tenant_msb);
    let received = relay_pending(&store, &registry, &esa_dispatcher, &msb_dispatcher).await;
    assert_eq!(received.len(), 2);
    for (product, expected) in [("9991000003147", second), ("9991000003056", first)] {
        answer_notified(
            &msb,
            35003,
            product,
            "wim.wertebestellung.anfrage-ablehnen",
            "A03",
        )
        .await;
        let outcomes = relay_pending(&store, &registry, &esa_dispatcher, &msb_dispatcher).await;
        assert!(
            matches!(outcomes.as_slice(), [IngestOutcome::Dispatched {workflow_name: "esa-wertebestellung", process_id}] if *process_id == expected),
            "{outcomes:?}"
        );
    }
}

/// ORDRSP AHB 1.1b ch. 4.15 pp. 61–62 echoes the ORDERS BGM and its Abo mode.
#[tokio::test]
async fn two_orders_at_one_location_receive_their_own_replies_in_reverse_order() {
    use mako_engine::envelope::Akteur;
    use mako_engine::event_store::EventStore as _;
    let store = Arc::new(SlateDbStore::open_in_memory().await.unwrap());
    let tenant = TenantId::from_tenant(ESA_MP_ID);
    let mut esa = command_state(&store, tenant, ESA_MP_ID, "ESA");
    esa.marktd_client = Some(consent_registry(true, None).await);
    let msb = command_state(&store, TenantId::from_tenant(MSB_MP_ID), MSB_MP_ID, "MSB");
    let dispatcher = |state: &CommandsApiState| {
        EdifactIngestDispatcher::new(
            store.clone(),
            store.as_snapshot_store(),
            100,
            state.tenant_id,
        )
        .with_mp_id_registry(Arc::new(party_registry()))
    };
    let esa_dispatcher = dispatcher(&esa);
    let msb_dispatcher = dispatcher(&msb);
    let parties = party_registry();
    let mut orders = Vec::new();
    for (product, mode) in [("9991000003056", "Z01"), ("9991000003147", "Z03")] {
        let outcome=dispatch_command(&esa,Akteur::System,"esa.werteanfrage.stellen",&serde_json::json!({"contact":"Messservice","contact_comm":"esa@example.de","msb_mp_id":MSB_MP_ID,"malo_id":MALO_ID,"messprodukt":product,"abonnement":mode,"wunschtermin":"2026-03-01"})).await.unwrap();
        let DispatchOutcome::Spawned { process_id } = outcome else {
            panic!("expected a new order")
        };
        relay_pending(&store, &parties, &esa_dispatcher, &msb_dispatcher).await;
        issue_offer(&msb, product).await;
        relay_pending(&store, &parties, &esa_dispatcher, &msb_dispatcher).await;
        dispatch_command(
            &esa,
            Akteur::System,
            "esa.bestellung.beauftragen",
            &serde_json::json!({"malo_id":MALO_ID,"messprodukt":product}),
        )
        .await
        .unwrap();
        relay_pending(&store, &parties, &esa_dispatcher, &msb_dispatcher).await;
        let (_, address) = current_esa_decision(&msb, 17007, product).await;
        orders.push((
            process_id,
            product,
            address["request_document"].as_str().unwrap().to_owned(),
        ));
    }
    let mut replies = Vec::new();
    for (_, product, order) in &orders {
        answer_notified(
            &msb,
            17007,
            product,
            "wim.wertebestellung.bestellung-beantworten",
            "A11",
        )
        .await;
        let native = store
            .pending_now(100)
            .await
            .unwrap()
            .into_iter()
            .find(|m| {
                m.message_type.as_ref() == "ORDRSP"
                    && m.payload["korrelation_ref"] == order.as_str()
            })
            .unwrap();
        let wire = makod::edifact_renderer::render_to_wire_bytes(&native, &parties).unwrap();
        replies.push(String::from_utf8(wire.bytes).unwrap());
    }
    let receive = async |body: &str| {
        esa_dispatcher
            .dispatch(
                &edi_energy::parse(body.as_bytes()).unwrap(),
                "esa-wertebestellung",
                19011,
                time::OffsetDateTime::now_utc(),
            )
            .await
    };
    for (i, j) in [(1, 0), (0, 1)] {
        let target = mako_engine::ids::StreamId::for_process(tenant, &orders[j].0);
        let before = store.stream_version(&target).await.unwrap();
        let crossed = replies[i].replace(
            &format!("RFF+ON:{}", orders[i].2),
            &format!("RFF+ON:{}", orders[j].2),
        );
        assert_ne!(crossed, replies[i]);
        let wrong_tree = replies[i].replace("E_0256", "E_0254");
        assert_ne!(wrong_tree, replies[i]);
        assert!(matches!(
            receive(&wrong_tree).await,
            Err(_) | Ok(IngestOutcome::Skipped { .. })
        ));
        assert!(matches!(
            receive(&crossed).await,
            Err(_) | Ok(IngestOutcome::Skipped { .. })
        ));
        assert_eq!(store.stream_version(&target).await.unwrap(), before);
    }
    for i in [1, 0] {
        let result = receive(&replies[i]).await;
        assert!(
            matches!(result, Ok(IngestOutcome::Dispatched{process_id,..}) if process_id==orders[i].0),
            "{result:?}"
        );
    }
}

/// MSCONS AHB 3.2 ch. 11.2 pp. 130–133 binds a delivery to its order and location.
#[tokio::test]
async fn only_the_confirmed_addressed_order_receives_its_readings_once() {
    use mako_engine::envelope::Akteur;
    const PRODUCT: &str = "9991000003056";
    let store = Arc::new(SlateDbStore::open_in_memory().await.unwrap());
    let tenant = TenantId::from_tenant(ESA_MP_ID);
    let mut esa = command_state(&store, tenant, ESA_MP_ID, "ESA");
    esa.marktd_client = Some(consent_registry(true, None).await);
    let msb = command_state(&store, TenantId::from_tenant(MSB_MP_ID), MSB_MP_ID, "MSB");
    let dispatcher = |state: &CommandsApiState| {
        EdifactIngestDispatcher::new(
            store.clone(),
            store.as_snapshot_store(),
            100,
            state.tenant_id,
        )
        .with_mp_id_registry(Arc::new(party_registry()))
    };
    let esa_dispatcher = dispatcher(&esa);
    let msb_dispatcher = dispatcher(&msb);
    let registry = party_registry();
    let request=dispatch_command(&esa,Akteur::System,"esa.werteanfrage.stellen",&serde_json::json!({
        "contact":"Messservice","contact_comm":"esa@example.de","msb_mp_id":MSB_MP_ID,"malo_id":MALO_ID,
        "messprodukt":PRODUCT, "abonnement":"Z01","wunschtermin":"2026-03-01"
    })).await.unwrap();
    let DispatchOutcome::Spawned { process_id } = request else {
        panic!("ESA request must open a process")
    };
    relay_pending(&store, &registry, &esa_dispatcher, &msb_dispatcher).await;
    issue_offer(&msb, PRODUCT).await;
    relay_pending(&store, &registry, &esa_dispatcher, &msb_dispatcher).await;
    dispatch_command(
        &esa,
        Akteur::System,
        "esa.bestellung.beauftragen",
        &serde_json::json!({"malo_id":MALO_ID,"messprodukt":PRODUCT}),
    )
    .await
    .unwrap();
    relay_pending(&store, &registry, &esa_dispatcher, &msb_dispatcher).await;
    let (_, address) = current_esa_decision(&msb, 17007, PRODUCT).await;
    let order = address["request_document"].as_str().unwrap();
    let wire = super::e2e_mscons_values_reach_the_erp::rendered_13027()
        .replace("9900555000005", ESA_MP_ID)
        .replace("51238696781", MALO_ID)
        .replace("ORDERDOC0001", order)
        .replace("1-0?:1.29.0", "1-1?:1.29.0");
    let receive = |wire: String| {
        let dispatcher = &esa_dispatcher;
        async move {
            let msg = edi_energy::parse(wire.as_bytes()).unwrap();
            dispatcher
                .dispatch(
                    &msg,
                    "gpke-messwerte",
                    13027,
                    time::OffsetDateTime::now_utc(),
                )
                .await
        }
    };
    let refused = |outcome| matches!(outcome, Err(_) | Ok(IngestOutcome::Skipped { .. }));
    assert!(
        refused(receive(wire.clone()).await),
        "an unconfirmed order cannot receive a delivery"
    );
    answer_notified(
        &msb,
        17007,
        PRODUCT,
        "wim.wertebestellung.bestellung-beantworten",
        "A11",
    )
    .await;
    relay_pending(&store, &registry, &esa_dispatcher, &msb_dispatcher).await;
    let mut delivery = address.clone();
    delivery["reads"] = serde_json::json!([{"dtm_from":"2026-06-01T00:00:00+00:00",
        "dtm_to":"2026-06-01T00:15:00+00:00","quantity_kwh":"0.250","obis_code":"1-1:1.29.0"}]);
    let send = async |body: &serde_json::Value| {
        dispatch_command(&msb, Akteur::System, "wim.wertebestellung.liefern", body).await
    };
    for (field, value) in [
        ("process_id", uuid::Uuid::new_v4().to_string()),
        ("esa_mp_id", MSB_MP_ID.into()),
        ("request_document", "another-order".into()),
        ("messprodukt", "9991000000432".into()),
        ("lokations_id", MALO_ID.into()),
        ("extra", "ignored".into()),
    ] {
        let mut wrong = delivery.clone();
        wrong[field] = value.into();
        assert!(send(&wrong).await.is_err(), "{field}");
    }
    let reference = format!("RFF+AGI:{order}'");
    assert!(wire.contains(&reference), "{wire}");
    for (index, bad) in [
        wire.replace(&reference, "RFF+AGI:UNRELATED'"),
        wire.replace(&reference, "")
            .replace("LIN+", &format!("{reference}LIN+")),
        wire.replace(&reference, &format!("{reference}{reference}")),
        wire.replace(MSB_MP_ID, "9900357000028"),
        wire.replace(ESA_MP_ID, "9900357000028"),
        wire.replace(MALO_ID, "51238696781"),
        wire.replace("1-1?:1.29.0", "1-0?:1.29.0"),
    ]
    .into_iter()
    .enumerate()
    {
        assert_ne!(bad, wire, "unchanged mutation {index}: {wire}");
        let result = receive(bad).await;
        assert!(
            matches!(result, Err(_) | Ok(IngestOutcome::Skipped { .. })),
            "mutation {index} delivered: {result:?}"
        );
    }
    let outcome = receive(wire.clone()).await.unwrap();
    assert!(
        matches!(outcome,IngestOutcome::Dispatched{workflow_name:"esa-wertebestellung",process_id:id} if id==process_id),
        "{outcome:?}"
    );
    let msg = edi_energy::parse(wire.as_bytes()).unwrap();
    let replay = wire
        .replace(&format!("UNH+{}+", msg.message_ref()), "UNH+2+")
        .replace(&format!("+{}'UNZ+", msg.message_ref()), "+2'UNZ+");
    let outcome = receive(replay).await.unwrap();
    assert!(
        matches!(
            outcome,
            IngestOutcome::Skipped {
                reason: "receipt_already_dispatched",
                ..
            }
        ),
        "{outcome:?}"
    );
    let entries = store.pending_now(100).await.unwrap();
    let delivered: Vec<_> = entries
        .iter()
        .filter(|m| m.payload["pid"] == 13027)
        .collect();
    assert_eq!(delivered.len(), 1);
    assert_eq!(delivered[0].process_id, process_id);
    assert_eq!(delivered[0].payload["reads"].as_array().unwrap().len(), 2);

    // The MSB's outbound document is distinct from the ESA's receipt on this shared store.
    send(&delivery).await.unwrap();
    let pending = store.pending_now(100).await.unwrap();
    let outgoing: Vec<_> = pending
        .iter()
        .filter(|m| m.payload["pid"] == 13027 && m.process_id != process_id)
        .collect();
    assert_eq!(outgoing.len(), 1);
    assert_eq!(
        serde_json::json!(outgoing[0].process_id),
        address["process_id"]
    );
}

/// A location-wide withdrawal stops each product once, including orders awaiting confirmation.
#[tokio::test]
async fn a_widerruf_stops_every_subscription_at_the_location() {
    let store = Arc::new(
        SlateDbStore::open_in_memory()
            .await
            .expect("in-memory store"),
    );
    let tenant_esa = TenantId::from_tenant(ESA_MP_ID);
    let tenant_msb = TenantId::from_tenant(MSB_MP_ID);
    let mut esa = command_state(&store, tenant_esa, ESA_MP_ID, "ESA");
    esa.marktd_client = Some(consent_registry(true, None).await);
    let msb = command_state(&store, tenant_msb, MSB_MP_ID, "MSB");
    let dispatcher_esa = EdifactIngestDispatcher::new(
        Arc::clone(&store),
        store.as_snapshot_store(),
        100,
        tenant_esa,
    );
    let dispatcher_msb = EdifactIngestDispatcher::new(
        Arc::clone(&store),
        store.as_snapshot_store(),
        100,
        tenant_msb,
    );
    let registry = party_registry();

    // Two subscriptions at one Marktlokation, both driven to a running delivery
    // — and deliberately one of each Abo mode. A one-shot is *stornierbar,
    // nicht abbestellbar* (`E_0254` Prüfschritt 1 answers its Beendigung with
    // `A01` by construction), so a Widerruf that only knows how to send a 17008
    // would fail for it — and failing to stop is the one outcome GDPR
    // Art. 7(3) does not allow.
    let withdrawal = serde_json::json!({
        "malo_id": MALO_ID, "esa_mp_id": ESA_MP_ID, "grund": "einwilligung_widerrufen",
    });
    const PRODUKTE: [(&str, &str); 2] = [("9991000003056", "Z01"), ("9991000003147", "Z03")];
    for (messprodukt, abonnement) in PRODUKTE {
        dispatch_command(
            &esa,
            mako_engine::envelope::Akteur::System,
            "esa.werteanfrage.stellen",
            &serde_json::json!({
            "contact": "Messservice", "contact_comm": "esa@example.de",
                "msb_mp_id": MSB_MP_ID,
                "malo_id": MALO_ID,
                "messprodukt": messprodukt,
                "abonnement": abonnement,
                "wunschtermin": "2026-03-01",
            }),
        )
        .await
        .expect("werteanfrage");
        relay_pending(&store, &registry, &dispatcher_esa, &dispatcher_msb).await;

        issue_offer(&msb, messprodukt).await;
        relay_pending(&store, &registry, &dispatcher_esa, &dispatcher_msb).await;

        dispatch_command(
            &esa,
            mako_engine::envelope::Akteur::System,
            "esa.bestellung.beauftragen",
            &serde_json::json!({ "malo_id": MALO_ID, "messprodukt": messprodukt }),
        )
        .await
        .expect("bestellung");
        relay_pending(&store, &registry, &dispatcher_esa, &dispatcher_msb).await;

        if abonnement == "Z03" {
            let refuse = async |payload: &serde_json::Value| {
                dispatch_command(
                    &esa,
                    mako_engine::envelope::Akteur::System,
                    "esa.abbestellung.beauftragen",
                    payload,
                )
                .await
            };
            for patch in [
                serde_json::json!({"messproduckt":messprodukt}),
                serde_json::json!({"lokations_id":MALO_ID}),
                serde_json::json!({"request_document":"another-order"}),
                serde_json::json!({"grund":null}),
                serde_json::json!({"beendigung_zum":"2027-01-01","ausfuehrungsdatum":"2027-02-01"}),
            ] {
                let mut invalid = withdrawal.clone();
                invalid
                    .as_object_mut()
                    .unwrap()
                    .extend(patch.as_object().unwrap().clone());
                assert!(
                    matches!(
                        refuse(&invalid).await,
                        Err(DispatchError::InvalidPayload(_))
                    ),
                    "{invalid}"
                );
            }
            let malformed = serde_json::json!({"malo_id": MALO_ID, "messprodukt": false});
            assert!(matches!(
                refuse(&malformed).await,
                Err(DispatchError::InvalidPayload(_))
            ));
            let invalid_end = serde_json::json!({"malo_id": MALO_ID, "beendigung_zum": false});
            assert!(matches!(
                refuse(&invalid_end).await,
                Err(DispatchError::InvalidPayload(_))
            ));
            let other_party = serde_json::json!({"malo_id": MALO_ID, "esa_mp_id": MSB_MP_ID});
            assert!(matches!(
                refuse(&other_party).await,
                Err(DispatchError::ProcessNotFound { .. })
            ));
            assert!(matches!(
                refuse(&withdrawal).await,
                Err(DispatchError::EsaStopPending)
            ));
            assert!(matches!(
                refuse(&withdrawal).await,
                Err(DispatchError::EsaStopPending)
            ));
            let now = time::OffsetDateTime::now_utc() + time::Duration::days(1);
            let pending = OutboxStore::pending(&*store, 100, now).await.unwrap();
            assert_eq!(
                pending.iter().filter(|m| m.payload["pid"] == 17008).count(),
                1
            );
        }

        answer_notified(
            &msb,
            17007,
            messprodukt,
            "wim.wertebestellung.bestellung-beantworten",
            "A11",
        )
        .await;
        relay_pending(&store, &registry, &dispatcher_esa, &dispatcher_msb).await;
    }

    esa.marktd_client = Some(Arc::new(crate::support::unreachable_marktd()));
    for _ in 0..2 {
        dispatch_command(
            &esa,
            mako_engine::envelope::Akteur::System,
            "esa.abbestellung.beauftragen",
            &withdrawal,
        )
        .await
        .expect("finish withdrawal");
    }

    // One stop message per subscription, not one for the location — and each in
    // the shape its own Abo mode admits.
    let now = time::OffsetDateTime::now_utc() + time::Duration::days(1);
    let pending = OutboxStore::pending(&*store, 100, now)
        .await
        .expect("pending outbox");
    let count = |mt: &str, pid: u64| {
        pending
            .iter()
            .filter(|om| &*om.message_type == mt && om.payload["pid"].as_u64() == Some(pid))
            .count()
    };
    assert_eq!(
        count("ORDERS", 17008),
        0,
        "the first stop is already on the wire"
    );
    assert_eq!(
        count("ORDCHG", 39002),
        1,
        "the one-shot subscription is stopped with an ORDCHG 39002, not a 17008 \
         E_0254 would refuse with A01"
    );
    let received = relay_pending(&store, &registry, &dispatcher_esa, &dispatcher_msb).await;
    assert!(matches!(
        received.as_slice(),
        [IngestOutcome::Dispatched {
            workflow_name: "wim-wertebestellung",
            ..
        }]
    ));
    for (product, command, reason) in [
        (
            PRODUKTE[0].0,
            "wim.wertebestellung.abbestellung-beantworten",
            "A04",
        ),
        (
            PRODUKTE[1].0,
            "wim.wertebestellung.stornierung-beantworten",
            "A02",
        ),
    ] {
        answer_notified(
            &msb,
            if command.contains("abbestellung") {
                17008
            } else {
                39002
            },
            product,
            command,
            reason,
        )
        .await;
        let outcomes = relay_pending(&store, &registry, &dispatcher_esa, &dispatcher_msb).await;
        assert!(
            matches!(
                outcomes.as_slice(),
                [IngestOutcome::Dispatched {
                    workflow_name: "esa-wertebestellung",
                    ..
                }]
            ),
            "{outcomes:?}"
        );
    }
}

store_scenario!(offer_duration_replays_from_the_send_instant);
async fn offer_duration_replays_from_the_send_instant<S: super::ScenarioStore>() {
    use super::replay::Process;
    use mako_engine::{
        ids::TenantId,
        process::RunOptions,
        types::{MarktpartnerCode, MessageRef},
        version::WorkflowId,
    };
    use mako_wim::{
        esa::{Abonnement, Angebot, Bestellgegenstand, Lokationsebene, Preisposition, Preistyp},
        esa_wertebestellung::{
            self as buyer, Ansprechpartner, EsaWertebestellungCommand as Request, QuotedRequest,
        },
        wertebestellung::{self as seller, WertebestellungCommand as Offer, Zustellquittung},
    };
    use time::macros::{date, datetime};

    let esa = Process::<buyer::EsaWertebestellungWorkflow, S>::new(
        S::fresh().await,
        TenantId::from_tenant("service-provider"),
        WorkflowId::new(buyer::WORKFLOW_NAME, "FV2025-10-01"),
    );
    let msb = Process::<seller::WimWertebestellungWorkflow, S>::new(
        S::fresh().await,
        TenantId::from_tenant("meter-operator"),
        WorkflowId::new(seller::WORKFLOW_NAME, "FV2025-10-01"),
    );
    let request = QuotedRequest {
        esa: MarktpartnerCode::new("9905550000005"),
        msb: MarktpartnerCode::new("9900357000004"),
        location: "51238696012".into(),
        document: "ESA-WA-1".into(),
    };
    let product = Box::new(Bestellgegenstand {
        messprodukt: "9991000003056".into(),
        wunschtermin: date!(2026 - 03 - 01),
        zeitraum_bis: None,
        abonnement: Abonnement::StartAbo,
        smgw: None,
    });
    let contact = Ansprechpartner {
        name: "Messservice".into(),
        kommunikation: "service@example.de".into(),
    };
    esa.run(
        Request::SendWerteanfrage {
            esa: request.esa.clone(),
            msb: request.msb.clone(),
            ebene: Lokationsebene::Marktlokation,
            lokations_id: request.location.clone(),
            gegenstand: product.clone(),
            document_number: request.document.clone(),
            message_ref: MessageRef::new("UNH-35003"),
            gesendet_am: datetime!(2026-02-02 09:00 UTC),
            ansprechpartner: contact.clone(),
        },
        RunOptions::system(),
    )
    .await
    .unwrap();
    msb.run(
        Offer::ReceiveAnfrage {
            pid: seller::ANFRAGE_PID,
            esa: request.esa.clone(),
            msb: request.msb.clone(),
            ebene: Lokationsebene::Marktlokation,
            lokations_id: request.location.clone(),
            gegenstand: product.clone(),
            document_number: request.document.clone(),
            content_digest: "request-content".into(),
            message_ref: MessageRef::new("UNH-35003"),
            quittung: Zustellquittung::positive(datetime!(2026-03-02 09:00 UTC)),
            consent_block: None,
        },
        RunOptions::system(),
    )
    .await
    .unwrap();
    let angebot = Box::new(Angebot {
        waehrung: Some("EUR".into()),
        preise: vec![Preisposition {
            artikel_id: "9991000003056-02".into(),
            preistyp: Preistyp::Betrieb,
            betrag: "0.004500".into(),
            einheit: "DAY".into(),
        }],
        obis_kennzahlen: vec!["1-1:1.29.0".into()],
        einrichtung_bis: None,
    });
    let bindungsfrist = datetime!(2026-03-16 10:00 UTC);
    let response = msb
        .run(
            Offer::SendAngebot {
                ansprechpartner: contact,
                angebot: angebot.clone(),
                fruehester_start: None,
                document_number: "OFFER-BGM".into(),
                message_ref: MessageRef::new("UNH-15003"),
                bindungsfrist_tage: std::num::NonZeroU32::new(14).unwrap(),
                gesendet_am: datetime!(2026-03-02 10:00 UTC),
            },
            RunOptions::system(),
        )
        .await
        .unwrap();
    assert_eq!(response.outbox[0].payload["bindungsfrist_tage"], 14);
    esa.run(
        Request::ReceiveAngebot {
            request,
            messprodukt: product.messprodukt,
            document_number: "OFFER-BGM".into(),
            content_digest: "quote-content".into(),
            message_ref: MessageRef::new("UNH-15003"),
            bindungsfrist,
            fruehester_start: None,
            angebot,
        },
        RunOptions::system(),
    )
    .await
    .unwrap();
    esa.run(
        Request::SendBestellung {
            message_ref: MessageRef::new("ORD-1"),
            gesendet_am: datetime!(2026-03-09 09:00 UTC),
        },
        RunOptions::system(),
    )
    .await
    .unwrap();
    assert!(matches!(
        esa.state().await.unwrap(),
        buyer::EsaWertebestellungState::BestellungGesendet(_)
    ));
}
