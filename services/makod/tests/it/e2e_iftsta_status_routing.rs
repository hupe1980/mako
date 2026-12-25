//! IFTSTA wire tests for addressed replies, independent notices and role-specific deadlines.

use std::sync::Arc;

use mako_engine::{ids::TenantId, store_slatedb::SlateDbStore};
use makod::ingest_dispatcher::{EdifactIngestDispatcher, IngestOutcome};

const OWN_MP: &str = "4078901000029";
const LOCATION: &str = "51238696012";

/// A minimal IFTSTA for `pid` carrying the addressed location in a LOC segment.
fn iftsta(pid: u32) -> String {
    super::support::profile_wire(
        edi_energy::MessageType::Iftsta,
        pid,
        "4012345000023",
        OWN_MP,
    )
}

async fn make_dispatcher() -> EdifactIngestDispatcher {
    dispatcher_for("MSB").await.0
}

async fn dispatcher_for(role: &str) -> (EdifactIngestDispatcher, SlateDbStore) {
    dispatcher_for_parties(&[(OWN_MP, role)]).await
}

async fn dispatcher_for_parties(
    parties: &[(&str, &str)],
) -> (EdifactIngestDispatcher, SlateDbStore) {
    let store = SlateDbStore::open_in_memory()
        .await
        .expect("in-memory store");
    let tenant = TenantId::from_tenant(OWN_MP);
    let dispatcher = EdifactIngestDispatcher::new(
        Arc::new(store.clone()),
        store.as_snapshot_store(),
        100,
        tenant,
    )
    .with_mp_id_registry(Arc::new(
        makod::party_registry::MpIdRegistry::from_config(
            &parties
                .iter()
                .enumerate()
                .map(|(index, &(mp_id, role))| makod::config::PartyConfig {
                    mp_id: mp_id.into(),
                    roles: vec![role.into()],
                    primary: index == 0,
                    agency: None,
                    as4: None,
                })
                .collect::<Vec<_>>(),
        )
        .expect("configured party"),
    ));
    (dispatcher, store)
}

/// An Ersteinbau answer as IFTSTA AHB 2.1 shapes it for 21030/21031:
/// `STS+Z19+<DE 4405>+<DE 9013>:E_0233` — the status, then the answer code.
fn ersteinbau_antwort(pid: u32, code: &str) -> String {
    let status = if pid == 21031 { "Z31" } else { "Z30" };
    use edi_energy::EdiEnergyMessage as _;
    let mut builder = edi_energy::builders::IftstaBuilder::new(edi_energy::Release::new("2.1"))
        .sender("9900077000006")
        .receiver(OWN_MP)
        .document_code("Z09")
        .document_date("202607070959")
        .pruefidentifikator(pid)
        .message_ref("1")
        .vorgangsnummer("1")
        .meldepunkt("DE0004096999000000000000000000009")
        .status("Z19", status)
        .pruefschritt(code, "E_0233")
        .referenz_nachricht("announce-1")
        .referenz_vorgang("1");
    if pid == 21030 {
        builder = builder.leistungsbeginn("20270101");
    }
    String::from_utf8(builder.build().unwrap().serialize().unwrap()).unwrap()
}

async fn assert_reaches_resume(workflow: &str, pid: u32) {
    assert_message_reaches_resume(workflow, pid, &iftsta(pid)).await;
}

async fn assert_message_reaches_resume(workflow: &str, pid: u32, edi: &str) {
    let dispatcher = make_dispatcher().await;
    let msg = edi_energy::parse(edi.as_bytes())
        .unwrap_or_else(|e| panic!("parse IFTSTA {pid} failed: {e:?}"));
    let outcome = dispatcher
        .dispatch(&msg, workflow, pid, time::OffsetDateTime::now_utc())
        .await
        .unwrap_or_else(|e| panic!("dispatch {pid} failed: {e:?}"));
    match outcome {
        IngestOutcome::Skipped { reason, .. } => assert_eq!(
            reason, "process_not_found",
            "{workflow} IFTSTA {pid} must reach the resume path, not be dropped at routing"
        ),
        other => panic!("unexpected outcome for {workflow} {pid}: {other:?}"),
    }
}

#[tokio::test]
async fn unrelated_status_messages_do_not_route_to_a_supplier_change() {
    let dispatcher = make_dispatcher().await;
    for pid in [21024, 21025, 21026, 21027, 21028, 21035, 21045, 21047] {
        let wire = iftsta(pid);
        let msg = edi_energy::parse(wire.as_bytes()).unwrap();
        let outcome = dispatcher
            .dispatch(
                &msg,
                "gpke-supplier-change",
                pid,
                time::OffsetDateTime::now_utc(),
            )
            .await
            .unwrap();
        assert!(
            matches!(
                outcome,
                IngestOutcome::Skipped {
                    workflow_name: "gpke-supplier-change",
                    reason: "pid_not_in_spawn_table"
                } | IngestOutcome::Skipped {
                    workflow_name: "wim-ersteinbau" | "wim-technik-aenderung",
                    ..
                }
            ),
            "{pid}: {outcome:?}"
        );
    }
}

#[tokio::test]
async fn gpke_sperrung_lf_dispatches_iftsta_21039() {
    let at = time::macros::datetime!(2026-12-12 08:00 UTC);
    let msg = super::e2e_sperrung_storno_routing::suspension_report(
        "4012345000023",
        OWN_MP,
        LOCATION,
        at,
    );
    let outcome = dispatcher_for("LF")
        .await
        .0
        .dispatch(&msg, "gpke-sperrung-lf", 21039, at)
        .await
        .unwrap();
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

#[tokio::test]
async fn wim_device_change_dispatches_iftsta_status() {
    for pid in [21009u32, 21013] {
        assert_reaches_resume("wim-device-change", pid).await;
    }
}

#[tokio::test]
async fn independent_wim_statuses_have_one_record_per_addressed_document() {
    for pid in [21007, 21015, 21018, 21036] {
        let dispatcher = make_dispatcher().await;
        let wire = iftsta(pid);
        let msg = edi_energy::parse(wire.as_bytes()).unwrap();
        let now = time::OffsetDateTime::now_utc();
        let outcome = dispatcher
            .dispatch(&msg, "wim-device-change", pid, now)
            .await
            .unwrap();
        assert!(
            matches!(outcome, IngestOutcome::Spawned { .. }),
            "{pid}: {outcome:?}"
        );
        let repeat = dispatcher
            .dispatch(&msg, "wim-device-change", pid, now)
            .await
            .unwrap();
        assert!(
            matches!(
                repeat,
                IngestOutcome::Skipped {
                    reason: "receipt_already_dispatched",
                    ..
                }
            ),
            "{pid}: {repeat:?}"
        );
    }
}

#[tokio::test]
async fn removal_notice_replays_the_reported_instant() {
    use mako_engine::projection::Projection;
    use mako_engine::{event_store::EventStore as _, ids::StreamId, workflow::Workflow};
    use mako_wim::geraetewechsel::{
        DeviceChangeProjection, DeviceChangeState, WimDeviceChangeWorkflow,
    };

    let (dispatcher, store) = dispatcher_for("MSB").await;
    let mut wire = iftsta(21036);
    let at = wire.find("DTM+293:").expect("SG15 completion time");
    let end = at + wire[at..].find('\'').unwrap();
    wire.replace_range(at..end, "DTM+293:200110282330?+00:303");
    let received_at = time::macros::datetime!(2026-12-12 08:00 UTC);
    let future = wire.replace("200110282330", "209910282330");
    let invalid = edi_energy::parse(future.as_bytes()).unwrap();
    assert!(matches!(
        dispatcher
            .dispatch(&invalid, "wim-device-change", 21036, received_at)
            .await
            .unwrap(),
        IngestOutcome::Skipped {
            reason: "invalid_status_transaction",
            ..
        }
    ));
    let message = edi_energy::parse(wire.as_bytes()).unwrap();
    let outcome = dispatcher
        .dispatch(&message, "wim-device-change", 21036, received_at)
        .await
        .unwrap();
    let IngestOutcome::Spawned { process_id, .. } = outcome else {
        panic!("{outcome:?}")
    };
    let stream = StreamId::for_process(TenantId::from_tenant(OWN_MP), &process_id);
    let mut state = DeviceChangeState::default();
    let mut projection = DeviceChangeProjection::default();
    for envelope in store.load(&stream).await.unwrap() {
        projection.handle_event(&envelope);
        let event = WimDeviceChangeWorkflow::decode_event(
            &envelope.event_type,
            envelope.schema_version,
            envelope.payload,
        )
        .unwrap();
        state = WimDeviceChangeWorkflow::apply(state, &event);
    }
    assert_eq!(
        projection.records[stream.as_str()].status(),
        "RemovalRecorded"
    );
    let DeviceChangeState::RemovalRecorded(removal) = state else {
        panic!("{state:?}")
    };
    let reading = removal.reading.as_ref().expect("addressed Strom MSB");
    assert_eq!(reading.pid, 13017);
    // Buß- und Bettag falls on 21 November in the BDEW calendar.
    assert_eq!(reading.due_on, time::macros::date!(2001 - 11 - 20));
    assert_eq!(removal.received_at, received_at);
    // The BDEW calendar skips Reformationstag and Allerheiligen.
    assert_eq!(removal.due_on, time::macros::date!(2001 - 11 - 05));
    assert!(removal.overdue);
    assert_eq!(
        removal.removed_at,
        time::macros::datetime!(2001-10-28 23:30 UTC)
    );
    assert_eq!(
        mako_fristen::berlin_date(removal.removed_at),
        time::macros::date!(2001 - 10 - 29)
    );
}

/// IFTSTA AHB 2.1 ch. 6.1–6.2 pp. 17–20 assigns copies to additional receivers.
#[tokio::test]
async fn status_copies_preserve_the_scoped_references_without_a_local_report() {
    use mako_engine::{event_store::EventStore as _, ids::StreamId};
    for (role, pid) in [
        ("AMSB", 21010),
        ("AMSB", 21011),
        ("LF", 21011),
        ("LF", 21013),
        ("AMSB", 21013),
        ("LF", 21007),
    ] {
        let (dispatcher, store) = dispatcher_for(role).await;
        let mut wire = iftsta(pid);
        if pid == 21007 {
            wire = wire
                .replace("RFF+Z13:21007'", "RFF+Z13:21007'RFF+TN:MSBNORDER'")
                .replace("UNT+12+1'", "UNT+13+1'");
        }
        let now = time::OffsetDateTime::now_utc();
        let receive = |wire: String| {
            let dispatcher = &dispatcher;
            async move {
                dispatcher
                    .dispatch(
                        &edi_energy::parse(wire.as_bytes()).unwrap(),
                        "wim-device-change",
                        pid,
                        now,
                    )
                    .await
                    .unwrap()
            }
        };
        let misplaced = match pid {
            21007 => wire
                .replace("RFF+TN:MSBNORDER'", "")
                .replace("LOC+172+", "RFF+TN:MSBNORDER'LOC+172+"),
            21011 => wire.replace("RFF+ACW:", "RFF+ACW:SECOND'RFF+ACW:"),
            _ => wire.replace("RFF+Z13:", "RFF+ACW:UNEXPECTED'RFF+Z13:"),
        };
        assert!(matches!(
            receive(misplaced).await,
            IngestOutcome::Skipped { .. }
        ));
        let received = receive(wire.clone()).await;
        let IngestOutcome::Spawned { process_id, .. } = received else {
            panic!("{pid} to {role}: {received:?}")
        };
        let events = store
            .load(&StreamId::for_process(
                TenantId::from_tenant(OWN_MP),
                &process_id,
            ))
            .await
            .unwrap();
        let event = events
            .iter()
            .find(|e| e.event_type.as_ref() == "WimDeviceChangeInformationEmpfangen")
            .unwrap();
        let status = &event.payload["data"]["status"];
        assert!(
            status["document"]["dokumentennummer"].is_string(),
            "{:?}",
            event.payload
        );
        if pid == 21007 {
            assert_eq!(status["original_transaction"], "MSBNORDER");
        } else if pid == 21011 {
            assert!(status["original_document"].is_string());
            assert!(status["original_transaction"].is_string());
        }
        assert!(matches!(
            receive(
                wire.replace("UNH+1+", "UNH+2+")
                    .replace("+1'UNZ+", "+2'UNZ+")
            )
            .await,
            IngestOutcome::Skipped {
                reason: "receipt_already_dispatched",
                ..
            }
        ));
    }
}

/// WiM Teil 1 Kap. 3.5.2 Nr. 1–4, S. 61–64 assigns the answer only to the wMSB.
#[tokio::test]
async fn only_the_addressed_strom_msb_gets_the_ims_answer_deadline() {
    use mako_engine::deadline::DeadlineStore as _;
    let receipt = time::macros::datetime!(2026-07-07 10:00 UTC);
    for (role, status, spawned, has_window) in [
        ("MSB", "Z19", true, true),
        ("LF", "Z19", true, false),
        ("NB", "Z19", true, false),
        ("BKV", "Z19", false, false),
        ("LFG", "Z19", false, false),
        ("LF", "Z24", false, false),
        ("MSB", "Z24", false, false),
    ] {
        let (dispatcher, store) = dispatcher_for(role).await;
        let mut builder = edi_energy::builders::IftstaBuilder::new(edi_energy::Release::new("2.1"))
            .sender("9900077000006")
            .receiver(OWN_MP)
            .document_code("Z09")
            .document_date("202607070959")
            .pruefidentifikator(21029)
            .vorgangsnummer("1")
            .meldepunkt("DE0004096999000000000000000000009")
            .status(status, "Z17")
            .leistungsbeginn("20270101");
        if role == "LF" {
            builder = builder.marktlokation(LOCATION).preisschluesselstamm("P1");
        }
        let msg = edi_energy::AnyMessage::Iftsta(builder.build().expect("IFTSTA notice"));
        let outcome = dispatcher
            .dispatch(&msg, "wim-ersteinbau", 21029, receipt)
            .await
            .expect("dispatch 21029");
        assert_eq!(
            matches!(outcome, IngestOutcome::Spawned { .. }),
            spawned,
            "{role} {status}: {outcome:?}"
        );
        if spawned {
            use mako_engine::outbox::OutboxStore as _;
            if !has_window {
                let replay = dispatcher
                    .dispatch(&msg, "wim-ersteinbau", 21029, receipt)
                    .await
                    .expect("replayed notice");
                assert!(
                    matches!((outcome, replay), (IngestOutcome::Spawned { process_id: first, .. },
                    IngestOutcome::Dispatched { process_id: second, .. }) if first == second)
                );
            }
            let entries = store.pending_now(100).await.expect("read notifications");
            let kind = if has_window {
                "ProcessInitiated"
            } else {
                "ProcessCompleted"
            };
            assert!(
                entries.iter().any(|item| item.message_type.as_ref() == kind
                    && item.payload["own_mp_id"] == OWN_MP
                    && item.payload["empfaengerrolle"] == role),
                "{role}: missing {kind}"
            );
        }
        let due = store
            .as_deadline_store()
            .due_now(100)
            .await
            .expect("read deadlines");
        let answer = due
            .deadlines
            .iter()
            .find(|d| d.label() == mako_wim::ersteinbau::ANTWORT_WINDOW_LABEL);
        let expected =
            has_window.then(|| mako_fristen::antwort::antwort_deadline(21029, receipt).unwrap());
        assert_eq!(answer.map(|d| d.due_at()), expected, "{role} {status}");
    }
}

/// fristen-and-deadlines/SR-022, fristen-and-deadlines/SR-024.
#[tokio::test]
async fn one_melo_keeps_each_addressed_announcement_and_deadline() {
    use edi_energy::EdiEnergyMessage as _;
    use mako_engine::{deadline::DeadlineStore as _, outbox::OutboxStore as _};
    let lf = "9900077000006";
    let nb = "9900204000001";
    let parties = [(OWN_MP, "MSB"), (lf, "LF"), (nb, "NB")];
    let (dispatcher, store) = dispatcher_for_parties(&parties).await;
    let receipt = time::macros::datetime!(2026-07-07 10:00 UTC);
    let mut streams = std::collections::HashSet::new();
    for (receiver, doc, cni) in [
        (OWN_MP, "DOC1", "1"),
        (OWN_MP, "DOC3", "1"),
        (OWN_MP, "DOC2", "1"),
        (lf, "DOC1", "1"),
        (nb, "DOC1", "1"),
        ("9900999000001", "DOC1", "1"),
    ] {
        let mut builder = edi_energy::builders::IftstaBuilder::new(edi_energy::Release::new("2.1"))
            .sender("9900998000002")
            .receiver(receiver)
            .document_code("Z09")
            .message_ref("ORIGINAL")
            .document_id(doc)
            .document_date("202607070959")
            .pruefidentifikator(21029)
            .vorgangsnummer(cni)
            .meldepunkt("DE0004096999000000000000000000009")
            .status("Z19", "Z17")
            .leistungsbeginn("20270101");
        if receiver == lf {
            builder = builder.marktlokation(LOCATION).preisschluesselstamm("P1");
        }
        let msg = edi_energy::AnyMessage::Iftsta(builder.build().unwrap());
        let route = || dispatcher.dispatch(&msg, "wim-ersteinbau", 21029, receipt);
        let first = route().await.unwrap();
        if !parties.iter().any(|(id, _)| id == &receiver) {
            assert!(matches!(
                first,
                IngestOutcome::Skipped {
                    reason: "unsupported_ersteinbau_recipient",
                    ..
                }
            ));
            continue;
        }
        let IngestOutcome::Spawned { process_id, .. } = first else {
            panic!("{first:?}")
        };
        assert!(streams.insert(process_id));
        assert!(
            matches!(route().await.expect("duplicate receipt"), IngestOutcome::Dispatched {process_id: found, ..} if found == process_id)
        );
        let wire = String::from_utf8(msg.serialize().unwrap()).unwrap();
        let new_unh = wire.replace("ORIGINAL", "REDELIVERY");
        assert_ne!(new_unh, wire);
        let retransmission = edi_energy::parse(new_unh.as_bytes()).unwrap();
        assert!(
            matches!(dispatcher.dispatch(&retransmission, "wim-ersteinbau", 21029, receipt + time::Duration::days(2)).await.unwrap(), IngestOutcome::Dispatched {process_id: resumed, ..} if resumed == process_id)
        );
        if receiver == lf {
            let multiple_prices = wire.replace("Z17:P1'", "Z17:P1'RFF+Z17:P1'RFF+Z45:P2'");
            let ambiguous = edi_energy::parse(multiple_prices.as_bytes()).unwrap();
            let fv = mako_engine::version::FormatVersion::parse("FV2026-10-01").unwrap();
            assert!(
                makod::adapters::wim_ersteinbau_registry("LF")
                    .dispatch(&ambiguous, &fv)
                    .is_err()
            );
            let from_nb = wire.replace("9900998000002", nb);
            let invalid_sender = edi_energy::parse(from_nb.as_bytes()).unwrap();
            assert!(matches!(
                dispatcher
                    .dispatch(&invalid_sender, "wim-ersteinbau", 21029, receipt)
                    .await
                    .unwrap(),
                IngestOutcome::Skipped {
                    reason: "unsupported_ersteinbau_sender",
                    ..
                }
            ));
            for changed in [
                wire.replace("Z17:P1", "Z17:P2"),
                wire.replace("AVE:51238696012", "AVE:51238696020"),
                wire.replace("76:20270101", "76:20270201"),
            ] {
                assert_ne!(wire, changed);
                let altered = edi_energy::parse(changed.as_bytes()).unwrap();
                assert!(
                    dispatcher
                        .dispatch(&altered, "wim-ersteinbau", 21029, receipt)
                        .await
                        .is_err()
                );
            }
        }
    }
    // Each new UNH gets its own protocol acknowledgment alongside the original business stream.
    assert_eq!(
        store
            .pending_now(100)
            .await
            .unwrap()
            .iter()
            .filter(|m| m.message_type.as_ref() == "APERAK"
                && m.payload["orig_message_ref"] == "REDELIVERY")
            .count(),
        5
    );
    assert_eq!(streams.len(), 5);
    assert_eq!(
        store
            .pending_now(100)
            .await
            .unwrap()
            .iter()
            .filter(|m| matches!(
                m.message_type.as_ref(),
                "ProcessInitiated" | "ProcessCompleted"
            ))
            .count(),
        5
    );
    assert!(
        store
            .pending_now(100)
            .await
            .unwrap()
            .iter()
            .filter(|m| matches!(
                m.message_type.as_ref(),
                "ProcessInitiated" | "ProcessCompleted"
            ))
            .all(|m| m.occurred_at == Some(receipt))
    );
    let deadlines = store.as_deadline_store().due_now(100).await.unwrap();
    let due: Vec<_> = deadlines
        .deadlines
        .iter()
        .filter(|d| d.label() == mako_wim::ersteinbau::ANTWORT_WINDOW_LABEL)
        .map(|d| d.due_at())
        .collect();
    assert_eq!(
        due,
        vec![mako_wim::ersteinbau::antwort_deadline(receipt).unwrap(); 3]
    );
}

#[tokio::test]
async fn ambiguous_21029_status_cannot_create_an_answer_or_deadline() {
    use mako_engine::{deadline::DeadlineStore as _, outbox::OutboxStore as _};
    let (dispatcher, store) = dispatcher_for("MSB").await;
    for statuses in [
        "",
        "STS+Z19+Z17'STS+Z24+Z17'",
        "STS+Z19+Z17'STS+Z19+Z17'",
        "STS+Z19+Z30'",
    ] {
        let wire = iftsta(21029).replace("STS+Z19+Z17'", statuses);
        let expected = if statuses == "STS+Z19+Z30'" {
            makod::ingest_dispatcher::SKIP_REFUSED_AT_DOOR
        } else {
            "not_single_ims_vorabinformation"
        };
        let msg = edi_energy::parse(wire.as_bytes()).expect("parse status groups");
        let outcome = dispatcher
            .dispatch(
                &msg,
                "wim-ersteinbau",
                21029,
                time::macros::datetime!(2026-07-07 10:00 UTC),
            )
            .await
            .expect("route status");
        assert!(
            matches!(
                outcome,
                IngestOutcome::Skipped {
                    reason,
                    ..
                } if reason == expected
            ),
            "{statuses}: {outcome:?}"
        );
    }
    assert!(
        store
            .pending_now(100)
            .await
            .unwrap()
            .iter()
            .all(|m| m.message_type.as_ref() == "APERAK")
    );
    assert!(
        store
            .as_deadline_store()
            .due_now(100)
            .await
            .unwrap()
            .deadlines
            .iter()
            .all(|d| d.label() != mako_wim::ersteinbau::ANTWORT_WINDOW_LABEL)
    );
}

#[tokio::test]
async fn contradictory_parties_and_repeated_answer_references_are_refused() {
    use mako_engine::{deadline::DeadlineStore as _, outbox::OutboxStore as _};
    let (dispatcher, store) = dispatcher_for("MSB").await;
    let notice = iftsta(21029);
    let answer = ersteinbau_antwort(21030, "A03");
    let ambiguous_recipient = format!("NAD+MR+{OWN_MP}::9'NAD+MR+9900077000006::293'");
    for (pid, wire, reason) in [
        (
            21029,
            notice.replace(&format!("NAD+MR+{OWN_MP}::9'"), &ambiguous_recipient),
            "ambiguous_ersteinbau_parties",
        ),
        (
            21029,
            notice.replace("4012345000023", OWN_MP),
            "ersteinbau_parties_identical",
        ),
        (
            21030,
            answer.replace("RFF+ADY:1'", "RFF+ADY:1'RFF+ADY:2'"),
            "no_correlation_key",
        ),
        (
            21030,
            answer.replace("RFF+ACW:announce-1'", "RFF+ACW:announce-1'RFF+ACW:other'"),
            "no_correlation_key",
        ),
    ] {
        let msg = edi_energy::parse(wire.as_bytes()).unwrap();
        let outcome = dispatcher
            .dispatch(
                &msg,
                "wim-ersteinbau",
                pid,
                time::macros::datetime!(2026-07-07 10:00 UTC),
            )
            .await
            .unwrap();
        assert!(
            matches!(outcome, IngestOutcome::Skipped { reason: actual, .. } if actual == reason),
            "{outcome:?}"
        );
    }
    assert!(store.pending_now(100).await.unwrap().is_empty());
    assert!(
        store
            .as_deadline_store()
            .due_now(100)
            .await
            .unwrap()
            .deadlines
            .is_empty()
    );
}

#[tokio::test]
async fn the_ersteinbau_answers_reach_the_resume_path() {
    for (pid, code) in [(21030u32, "A03"), (21031, "A04")] {
        assert_message_reaches_resume("wim-ersteinbau", pid, &ersteinbau_antwort(pid, code)).await;
    }
}

/// An inbound 21030/21031 reaches this party as the **gMSB** — the answer's
/// recipient (WiM Teil 1 Kap. 3.5.2 Nr. 2: „Das Ergebnis der Prüfung teilt der
/// MSB dem gMSB mit"). The adapter builds the recording command, never the
/// wMSB's `DispatchAntwort`, which would send an IFTSTA to the gMSB — to this
/// party itself.
#[test]
fn an_inbound_ersteinbau_answer_is_recorded_not_answered() {
    use mako_wim::ersteinbau::ErsteinbauCommand;
    let fv = mako_engine::version::FormatVersion::parse("FV2026-10-01").expect("fv");
    for (pid, code) in [(21030u32, "A03"), (21031, "A04")] {
        let msg =
            edi_energy::parse(ersteinbau_antwort(pid, code).as_bytes()).expect("parse IFTSTA");
        let cmd = makod::adapters::wim_ersteinbau_registry("MSB")
            .dispatch(&msg as &dyn std::any::Any, &fv)
            .unwrap_or_else(|e| panic!("adapt {pid}: {e:?}"));
        match cmd {
            ErsteinbauCommand::ReceiveAntwort {
                pid: got,
                antwort_code,
                message_ref,
                ..
            } => {
                assert_eq!(got.as_u32(), pid);
                // DE 9013, not the DE 4405 status beside it.
                assert_eq!(antwort_code, code);
                assert_eq!(message_ref.as_str(), "1", "the UNH reference is kept");
            }
            _ => panic!("{pid} must adapt to ReceiveAntwort"),
        }
    }
}

/// An Ersteinbau answer with no `E_0233` code is refused: the code is the
/// whole answer, and reading its absence as a Zustimmung would record one the
/// wMSB never gave.
#[test]
fn an_ersteinbau_answer_without_its_code_is_refused() {
    let fv = mako_engine::version::FormatVersion::parse("FV2026-10-01").expect("fv");
    let edi = iftsta(21030).replace("+X:E_0233'", "'");
    let msg = edi_energy::parse(edi.as_bytes()).expect("parse IFTSTA");
    assert!(
        makod::adapters::wim_ersteinbau_registry("MSB")
            .dispatch(&msg as &dyn std::any::Any, &fv)
            .is_err()
    );
}

/// 21015 is a **Gas** Informationsmeldung NB → MSBA that IFTSTA AHB 2.1
/// withdraws (Änd-ID 27061: „wird gemäß AWH WiM Gas 2.0 nicht mehr benötigt").
/// It survives here only because `fv20251001` still carries it and EDIFACT has
/// no Übergangsfrist — a counterparty on that format version may still send
/// one, and dropping it would dead-letter a conformant message.
///
/// Its neighbours 21014/21016/21017 have never existed in any published
/// Anwendungsübersicht, so routing one would accept a message no counterparty
/// can lawfully send.
#[tokio::test]
async fn only_the_published_iftsta_pids_are_routed() {
    assert!(
        mako_wim::geraetewechsel::IFTSTA_PIDS.contains(&21_015),
        "21015 is still published in IFTSTA AHB 2.0g / fv20251001"
    );
    for pid in [21014u32, 21016, 21017] {
        assert!(
            !mako_wim::geraetewechsel::IFTSTA_PIDS.contains(&pid),
            "{pid} is in no published Anwendungsübersicht and must not be routed"
        );
    }
}

/// IFTSTA AHB 2.1 ch. 6.2, pp. 18–20. An answer identifies the sent report by
/// its document and transaction references even when two reports share a MeLo.
#[tokio::test]
async fn gesamtvorgang_answer_resumes_only_the_addressed_report() {
    use mako_engine::event_store::CorrelationEntry;
    use mako_engine::process::{Process, RunOptions};
    use mako_engine::types::{MarktpartnerCode, MeLo, MessageRef, Pruefidentifikator};
    use mako_engine::version::WorkflowId;
    use mako_wim::{DeviceChangeCommand as C, WimDeviceChangeWorkflow};

    const MELO: &str = "DE0004096999000000000000000000009";
    const NB: &str = "9900357000004";
    let tenant = TenantId::from_tenant(OWN_MP);
    let (dispatcher, store) = dispatcher_for("MSB").await;
    let mut processes = Vec::new();
    for report in ["report-1", "report-2"] {
        let process = Process::<WimDeviceChangeWorkflow, _>::new(
            Arc::new(store.clone()),
            tenant,
            WorkflowId::new(mako_wim::WORKFLOW_NAME, "FV2026-10-01"),
        );
        let key = CorrelationEntry {
            tenant_id: tenant,
            tag: MELO.into(),
            process_id: process.process_id(),
            identity: process.identity(),
        };
        process
            .run(
                C::InitiateDeviceChange {
                    pid: Pruefidentifikator::new(55_042).unwrap(),
                    sender: MarktpartnerCode::new(OWN_MP),
                    receiver: MarktpartnerCode::new(NB),
                    melo_id: MeLo::new(MELO),
                    process_date: "20260316".into(),
                    message_ref: MessageRef::new(report),
                    angaben: Default::default(),
                },
                RunOptions::system().correlations(&[key]),
            )
            .await
            .unwrap();
        process
            .run(
                C::ReceiveAntwort {
                    pid: Pruefidentifikator::new(55_043).unwrap(),
                    sender: MarktpartnerCode::new(NB),
                    reason: None,
                    bestaetigter_termin: Some("20260316".into()),
                    message_ref: MessageRef::new("confirmation"),
                },
                RunOptions::system(),
            )
            .await
            .unwrap();
        processes.push(process);
    }
    let status = edi_energy::AnyMessage::Iftsta(
        edi_energy::builders::IftstaBuilder::new(edi_energy::Release::new("2.1"))
            .sender(NB)
            .receiver(OWN_MP)
            .document_code("Z09")
            .document_date("202603170930")
            .pruefidentifikator(21013)
            .message_ref("N1")
            .vorgangsnummer("1")
            .meldepunkt(MELO)
            .status("Z10", "Z13")
            .status_code("E17")
            .build()
            .unwrap(),
    );
    let receipt = time::macros::datetime!(2026-03-17 10:00 UTC);
    let outcome = dispatcher
        .dispatch(&status, mako_wim::WORKFLOW_NAME, 21013, receipt)
        .await
        .unwrap();
    assert!(
        matches!(
            outcome,
            IngestOutcome::Skipped {
                reason: "ambiguous_market_reference",
                ..
            }
        ),
        "{outcome:?}"
    );
    for (process, report) in processes.iter().zip(["report-1", "report-2"]) {
        assert_eq!(
            process.state().await.unwrap().status_str(),
            "AuftragBestaetigt"
        );
        process
            .run(
                C::MeldeGesamtvorgang {
                    document_id: report.into(),
                    erfolgreich: true,
                    zuordnungsbeginn: Some("20260316".into()),
                },
                RunOptions::system(),
            )
            .await
            .unwrap();
    }
    let answer = |sender: &str, doc: &str, transaction: &str| {
        edi_energy::AnyMessage::Iftsta(
            edi_energy::builders::IftstaBuilder::new(edi_energy::Release::new("2.1"))
                .sender(sender)
                .receiver(OWN_MP)
                .document_code("Z09")
                .document_date("202603170930")
                .pruefidentifikator(21012)
                .message_ref("R1")
                .vorgangsnummer("1")
                .meldepunkt(MELO)
                .status("Z10", "Z14")
                .referenz_nachricht(doc)
                .referenz_vorgang(transaction)
                .fertigstellung("202603152300+00")
                .build()
                .unwrap(),
        )
    };
    let receipt = time::macros::datetime!(2026-03-17 10:00 UTC);
    for msg in [
        answer("9900077000006", "report-2", "1"),
        answer(NB, "unknown", "1"),
        answer(NB, "report-2", "2"),
    ] {
        assert!(matches!(
            dispatcher
                .dispatch(&msg, mako_wim::WORKFLOW_NAME, 21012, receipt)
                .await
                .unwrap(),
            IngestOutcome::Skipped {
                reason: "process_not_found",
                ..
            }
        ));
    }
    let msg = answer(NB, "report-2", "1");
    assert!(
        matches!(dispatcher.dispatch(&msg, mako_wim::WORKFLOW_NAME, 21012, receipt).await.unwrap(),
        IngestOutcome::Dispatched { process_id, .. } if process_id == processes[1].process_id())
    );
    assert_eq!(
        processes[0].state().await.unwrap().status_str(),
        "GesamtvorgangGemeldet"
    );
    assert_eq!(
        processes[1].state().await.unwrap().status_str(),
        "Completed"
    );
}
