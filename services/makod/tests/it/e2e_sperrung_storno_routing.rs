//! A Sperrung ORDRSP names the order by RFF+ON or its cancellation by RFF+ACW.
//! A published reply with no matching process reaches the orphan handler.

use std::sync::Arc;

use edi_energy::EdiEnergyMessage as _;
use mako_engine::{ids::TenantId, store_slatedb::SlateDbStore};
use makod::ingest_dispatcher::{EdifactIngestDispatcher, IngestOutcome};

const OWN_MP: &str = "9900357000004";

fn ordrsp(pid: u32, gas: bool) -> String {
    let wire = super::support::profile_wire(
        edi_energy::MessageType::Ordrsp,
        pid,
        "4012345000023",
        OWN_MP,
    );
    let ajt = wire
        .split("AJT+")
        .nth(1)
        .unwrap()
        .split('\'')
        .next()
        .unwrap();
    let (code, strom, gas_tree) = match pid {
        19116 => ("A08", "E_0470", "E_1000"),
        19117 => ("A01", "E_0470", "E_1000"),
        19118 => ("A01", "E_0488", "E_1001"),
        19119 => ("A02", "E_0488", "E_1001"),
        19128 => ("A03", "E_0468", "E_1006"),
        19129 => ("A05", "E_0468", "E_1006"),
        _ => panic!("unsupported fixture"),
    };
    let target = if gas { gas_tree } else { strom };
    let wire = wire.replace(&format!("AJT+{ajt}'"), &format!("AJT+{code}+{target}'"));
    if pid == 19119 && !wire.contains("FTX+AAP") {
        let wire = wire.replacen(
            &format!("AJT+{code}+{target}'"),
            &format!("AJT+{code}+{target}'FTX+AAP+++Field team unavailable'"),
            1,
        );
        let count = wire
            .split("UNT+")
            .nth(1)
            .unwrap()
            .split('+')
            .next()
            .unwrap()
            .parse::<usize>()
            .unwrap();
        return wire.replace(&format!("UNT+{count}+"), &format!("UNT+{}+", count + 1));
    }
    wire
}

async fn make_dispatcher() -> EdifactIngestDispatcher {
    let store = SlateDbStore::open_in_memory()
        .await
        .expect("in-memory store");
    let tenant = TenantId::from_tenant(OWN_MP);
    EdifactIngestDispatcher::new(
        Arc::new(store.clone()),
        store.as_snapshot_store(),
        100,
        tenant,
    )
}

/// Dispatch `pid` (as an ORDRSP) to `workflow` and assert it reaches the resume
/// path — i.e. it is NOT dropped with `pid_not_in_dispatch_table` /
/// `pid_not_in_resume_table`. With no registered process the expected outcome is
/// `Skipped { process_not_found }`.
async fn assert_reaches_resume(workflow: &str, pid: u32) {
    let dispatcher = make_dispatcher().await;
    let msg = edi_energy::parse(ordrsp(pid, workflow.starts_with("geli-gas")).as_bytes())
        .unwrap_or_else(|e| panic!("parse ORDRSP {pid} failed: {e:?}"));
    let outcome = dispatcher
        .dispatch(&msg, workflow, pid, time::OffsetDateTime::now_utc())
        .await
        .unwrap_or_else(|e| panic!("dispatch {pid} failed: {e:?}"));
    match outcome {
        IngestOutcome::Skipped { reason, .. } => assert_eq!(
            reason, "process_not_found",
            "{workflow} PID {pid} must reach the resume path (no open process), \
             not be dropped at routing"
        ),
        // Dispatched/Spawned would also mean "reached the arm"; only the
        // pid_not_in_* skips are the bug.
        other => panic!("unexpected outcome for {workflow} {pid}: {other:?}"),
    }
}

#[tokio::test]
async fn gpke_sperrung_lf_dispatches_storno_ordrsp_19128_19129() {
    assert_reaches_resume("gpke-sperrung-lf", 19128).await;
    assert_reaches_resume("gpke-sperrung-lf", 19129).await;
}

#[tokio::test]
async fn geli_gas_sperrung_lf_dispatches_storno_ordrsp_19128_19129() {
    assert_reaches_resume("geli-gas-sperrung-lf", 19128).await;
    assert_reaches_resume("geli-gas-sperrung-lf", 19129).await;
}

#[tokio::test]
async fn geli_gas_sperrung_nb_dispatches_msb_ordrsp_19118_19119() {
    assert_reaches_resume("geli-gas-sperrung-nb", 19118).await;
    assert_reaches_resume("geli-gas-sperrung-nb", 19119).await;
}

#[tokio::test]
async fn the_msbs_reply_cannot_answer_a_supplier_order_with_the_same_document_number() {
    let at = time::macros::datetime!(2026-10-02 09:00 UTC);
    for workflow in ["gpke-sperrung", "geli-gas-sperrung-nb"] {
        let dispatcher = make_dispatcher().await;
        let order = super::support::profile_wire(
            edi_energy::MessageType::Orders,
            17115,
            "9900000000003",
            OWN_MP,
        );
        let order = edi_energy::parse(order.as_bytes()).unwrap();
        let document = order
            .segments()
            .iter()
            .find(|s| s.tag == "BGM")
            .unwrap()
            .component_str(1, 0)
            .unwrap();
        assert!(matches!(
            dispatcher
                .dispatch(&order, workflow, 17115, at)
                .await
                .unwrap(),
            IngestOutcome::Spawned { .. }
        ));
        for pid in [19118, 19119] {
            let wire = ordrsp(pid, workflow.starts_with("geli-gas"));
            let echo = wire
                .split("RFF+ON:")
                .nth(1)
                .unwrap()
                .split('\'')
                .next()
                .unwrap();
            let wire = wire.replace(&format!("RFF+ON:{echo}'"), &format!("RFF+ON:{document}'"));
            let reply = edi_energy::parse(wire.as_bytes()).unwrap();
            assert!(matches!(
                dispatcher
                    .dispatch(&reply, workflow, pid, at)
                    .await
                    .unwrap(),
                IngestOutcome::Skipped {
                    reason: "process_not_found",
                    ..
                }
            ));
        }
    }
}

#[tokio::test]
async fn supplier_suspension_applies_only_the_addressed_reply_and_execution_report() {
    use mako_engine::{
        envelope::Akteur, event_store::EventStore as _, ids::StreamId, outbox::OutboxStore as _,
    };
    use makod::commands_api::{DispatchOutcome, dispatch_command};
    use serde_json::json;
    const NB: &str = "4012345000023";
    const MALO: &str = "51238696012";
    let store = SlateDbStore::open_in_memory().await.unwrap();
    let mut state = super::erp_response_dispatch::state_over(store.clone(), &["LF"]);
    seed_supplier_location(&mut state, (OWN_MP, "LF"), NB, MALO).await;
    let schedule = (time::OffsetDateTime::now_utc() + time::Duration::days(40))
        .replace_time(time::macros::time!(09:00))
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap();
    let id = uuid::Uuid::new_v4();
    let mut command = json!({
        "order_id":id,
        "malo_id": MALO, "lf_mp_id": OWN_MP, "earliest_start": schedule,
        "contact": {"name":"Supply desk", "channels":[{"qualifier":"TE","address":"+492218765"}]}
    });
    let missing = dispatch_command(
        &state,
        Akteur::System,
        "gpke.sperrung.beauftragen",
        &json!({"malo_id":MALO}),
    )
    .await;
    assert!(matches!(
        missing,
        Err(makod::commands_api::DispatchError::InvalidPayload(_))
    ));
    assert!(store.pending_now(10).await.unwrap().is_empty());
    for fields in [
        json!({"earliest_start":"2000-01-01T10:00:00Z"}),
        json!({"court_appointment":schedule}),
        json!({"contact":{"name":"Unreachable","channels":[]}}),
        json!({"lf_mp_id":"9900001000001"}),
    ] {
        let mut invalid = command.clone();
        invalid
            .as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        assert!(
            dispatch_command(
                &state,
                Akteur::System,
                "gpke.sperrung.beauftragen",
                &invalid
            )
            .await
            .is_err()
        );
    }
    assert!(store.pending_now(10).await.unwrap().is_empty());
    let DispatchOutcome::Spawned { process_id } = dispatch_command(
        &state,
        Akteur::System,
        "gpke.sperrung.beauftragen",
        &command,
    )
    .await
    .unwrap() else {
        panic!("expected a new supplier order")
    };
    let dispatcher = EdifactIngestDispatcher::new(
        state.store.clone(),
        store.as_snapshot_store(),
        100,
        state.tenant_id,
    );
    let at = time::OffsetDateTime::now_utc();
    let stream = StreamId::for_process(state.tenant_id, &process_id);
    let out = store.pending_now(100).await.unwrap();
    let original = out
        .iter()
        .find(|m| m.message_type.as_ref() == "ORDERS")
        .unwrap();
    assert_eq!(original.payload["sender"], OWN_MP);
    assert_eq!(original.payload["document_code"], "Z51");
    let document = original.payload["document_id"].as_str().unwrap();
    assert_eq!(document, id.simple().to_string());
    let wire = reply_to(19116, "ON", document);
    for variant in [
        wire.replace(NB, "9900077000006"),
        wire.replace(OWN_MP, "9900077000006"),
        wire.replace("BGM+Z51", "BGM+Z52"),
        wire.replace("AJT+A08+E_0470", "AJT+A01+E_0470"),
        wire.replace("AJT+A08+E_0470", "AJT+A08+E_1000"),
    ] {
        let reply = edi_energy::parse(variant.as_bytes()).unwrap();
        assert!(matches!(
            dispatcher
                .dispatch(&reply, "gpke-sperrung-lf", 19116, at)
                .await
                .unwrap(),
            IngestOutcome::Skipped { .. }
        ));
    }
    assert_eq!(store.load(&stream).await.unwrap().len(), 1);
    let reply = edi_energy::parse(wire.as_bytes()).unwrap();
    assert!(
        matches!(dispatcher.dispatch(&reply, "gpke-sperrung-lf", 19116, at).await.unwrap(), IngestOutcome::Dispatched {process_id: id,..} if id == process_id)
    );

    let mut cancel = json!({"malo_id": MALO, "market_reference": {
        "document":"unrelated", "sender":{"role":"LF","id":OWN_MP}, "receiver":{"role":"NB","id":NB},
        "direction":"outbound", "pruefidentifikator":"17115"
    }});
    let result =
        dispatch_command(&state, Akteur::System, "gpke.sperrung.stornieren", &cancel).await;
    assert!(matches!(
        result,
        Err(makod::commands_api::DispatchError::MarketReferenceMismatch { .. })
    ));
    cancel["market_reference"]["document"] = json!(document);
    dispatch_command(&state, Akteur::System, "gpke.sperrung.stornieren", &cancel)
        .await
        .unwrap();
    let pending = store.pending_now(100).await.unwrap();
    let cancellation = pending
        .iter()
        .find(|m| m.message_type.as_ref() == "ORDCHG")
        .unwrap();
    assert_eq!(cancellation.payload["order_reference"], document);
    let cancel_document = cancellation.payload["message_ref"].as_str().unwrap();
    let contradictory =
        reply_to(19128, "ACW", cancel_document).replace("AJT+A03+E_0468", "AJT+A05+E_0468");
    let contradictory = edi_energy::parse(contradictory.as_bytes()).unwrap();
    assert!(matches!(
        dispatcher
            .dispatch(&contradictory, "gpke-sperrung-lf", 19128, at)
            .await
            .unwrap(),
        IngestOutcome::Skipped { .. }
    ));
    for (echo, expected) in [(document, false), (cancel_document, true)] {
        let wire = reply_to(19129, "ACW", echo);
        let reply = edi_energy::parse(wire.as_bytes()).unwrap();
        let outcome = dispatcher
            .dispatch(&reply, "gpke-sperrung-lf", 19129, at)
            .await
            .unwrap();
        assert_eq!(
            matches!(outcome, IngestOutcome::Dispatched {process_id:id,..} if id == process_id),
            expected,
            "{outcome:?}"
        );
    }
    let exact = json!({"malo_id":MALO, "lf_mp_id":OWN_MP, "order_id":id});
    assert!(matches!(
        dispatch_command(&state, Akteur::System, "gpke.sperrung.stornieren", &exact).await,
        Err(makod::commands_api::DispatchError::SuspensionOutcome {
            code: "suspension_outcome_pending",
            ..
        })
    ));
    let status = suspension_report(NB, OWN_MP, MALO, at);
    let outcome = dispatcher
        .dispatch(&status, "gpke-sperrung-lf", 21039, at)
        .await
        .unwrap();
    assert!(
        matches!(outcome, IngestOutcome::Dispatched {process_id: id,..} if id == process_id),
        "{outcome:?}"
    );
    let history = store.load(&stream).await.unwrap();
    assert_eq!(history.last().unwrap().payload["data"]["outcome"], "Failed");
    assert!(matches!(
        dispatch_command(&state, Akteur::System, "gpke.sperrung.stornieren", &exact).await,
        Err(makod::commands_api::DispatchError::SuspensionOutcome {
            code: "suspension_not_executed",
            ..
        })
    ));
    let replay = dispatch_command(
        &state,
        Akteur::System,
        "gpke.sperrung.beauftragen",
        &command,
    )
    .await
    .unwrap();
    assert!(matches!(replay,DispatchOutcome::Spawned {process_id:id} if id==process_id));
    let mut conflicting = command.clone();
    conflicting["contact"]["name"] = json!("Another desk");
    assert!(matches!(
        dispatch_command(
            &state,
            Akteur::System,
            "gpke.sperrung.beauftragen",
            &conflicting
        )
        .await,
        Err(makod::commands_api::DispatchError::InvalidPayload(_))
    ));
    command["order_id"] = json!(uuid::Uuid::new_v4());
    let DispatchOutcome::Spawned { .. } = dispatch_command(
        &state,
        Akteur::System,
        "gpke.sperrung.beauftragen",
        &command,
    )
    .await
    .unwrap() else {
        panic!("a failed order releases its MaLo")
    };
    let outcome = dispatcher
        .dispatch(&status, "gpke-sperrung-lf", 21039, at)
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
}

async fn seed_supplier_location(
    state: &mut makod::commands_api::CommandsApiState,
    (lf, role): (&str, &str),
    nb: &str,
    malo: &str,
) {
    use serde_json::json;
    state.parties = Arc::new(
        makod::party_registry::MpIdRegistry::from_config(&[makod::config::PartyConfig {
            mp_id: lf.to_owned(),
            roles: vec![role.to_owned()],
            primary: true,
            agency: None,
            as4: None,
        }])
        .unwrap(),
    );
    let record = serde_json::from_value(json!({"dataMarketLocation": {
        "maloId": malo, "energyDirection":"consumption",
        "measurementTechnologyClassification":"conventionalMeasuringSystem",
        "optionalChangeForecastBasis":"notPossible", "dataMarketLocationProperties":[],
        "dataMarketLocationTransmissionSystemOperators":[],
        "dataMarketLocationNetworkOperators":[{"marketPartnerId":nb,"executionTimeFrom":"2000-01-01T00:00:00Z"}]
    }})).unwrap();
    state.malo_cache.upsert(&record).await.unwrap();
}

/// What the Sperrprozess calls the same step in each Sparte: GPKE Teil 2
/// Kap. 3.5 for Strom, BDEW-AWH Sperrprozesse Gas V1.0 Kap. 3.2–3.4 for Gas,
/// and the Entscheidungsbäume of EBD 4.3 Kap. 6.12–6.14 and 18.2–18.4.
struct Sektor {
    gas: bool,
    role: &'static str,
    lf: &'static str,
    workflow: &'static str,
    beauftragen: &'static str,
    entsperren: &'static str,
    stornieren: &'static str,
    /// Report trees of a Sperrung and an Entsperrung.
    trees: [&'static str; 2],
}

const STROM: Sektor = Sektor {
    gas: false,
    role: "LF",
    lf: OWN_MP,
    workflow: "gpke-sperrung-lf",
    beauftragen: "gpke.sperrung.beauftragen",
    entsperren: "gpke.entsperrung.beauftragen",
    stornieren: "gpke.sperrung.stornieren",
    trees: ["E_0472", "E_0499"],
};

const GAS: Sektor = Sektor {
    gas: true,
    role: "LFG",
    lf: "9870012345678",
    workflow: "geli-gas-sperrung-lf",
    beauftragen: "geli.sperrung.beauftragen",
    entsperren: "geli.entsperrung.beauftragen",
    stornieren: "geli.sperrung.stornieren",
    trees: ["E_1003", "E_1005"],
};

#[tokio::test]
async fn supplier_sperrung_writes_each_timing_and_requires_a_dated_success_report() {
    order_and_report(&STROM, &GAS).await;
}

#[tokio::test]
async fn a_gas_supplier_order_writes_each_timing_and_requires_a_dated_success_report() {
    order_and_report(&GAS, &STROM).await;
}

async fn order_and_report(sektor: &Sektor, other: &Sektor) {
    use mako_engine::{envelope::Akteur, outbox::OutboxStore as _};
    use makod::commands_api::{DispatchError, DispatchOutcome, dispatch_command};
    use serde_json::json;
    let nb = "4012345000023";
    let malo = "51238696012";
    let at = (time::OffsetDateTime::now_utc() + time::Duration::days(40))
        .replace_time(time::macros::time!(09:00));
    let instant = at
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap();
    let wire_time = at
        .format(time::macros::format_description!(
            "[year][month][day][hour][minute]"
        ))
        .unwrap();
    for (command_name, field, value, segment) in [
        (
            sektor.beauftragen,
            "earliest_start",
            instant.as_str(),
            "DTM+469:",
        ),
        (
            sektor.beauftragen,
            "court_appointment",
            instant.as_str(),
            "DTM+203:",
        ),
        (
            sektor.entsperren,
            "restoration_hours",
            "working_hours",
            "IMD++Z53'",
        ),
        (
            sektor.entsperren,
            "restoration_hours",
            "including_outside_working_hours",
            "IMD++Z54'",
        ),
    ] {
        let store = SlateDbStore::open_in_memory().await.unwrap();
        let mut state = super::erp_response_dispatch::state_over(store.clone(), &[sektor.role]);
        seed_supplier_location(&mut state, (sektor.lf, sektor.role), nb, malo).await;
        use makod::cedar_authz::{CedarAuthorizer, DefaultPolicy, NamedKey};
        state.cedar = Arc::new(
            CedarAuthorizer::new(
                vec![NamedKey {
                    name: "accountingd".into(),
                    token: secrecy::SecretString::new("evidence-reader".into()),
                }],
                None,
                None,
                None,
                DefaultPolicy::PermitAll,
            )
            .unwrap(),
        );
        let state = Arc::new(state);
        let mut body = json!({"malo_id":malo,"contact":{"name":"Supply desk","channels":[{"qualifier":"EM","address":"supply@example.org"}]}});
        body[field] = json!(value);
        let DispatchOutcome::Spawned { process_id } =
            dispatch_command(&state, Akteur::System, command_name, &body)
                .await
                .unwrap()
        else {
            panic!("supplier order")
        };
        let queued = store.pending_now(30).await.unwrap();
        let order = queued
            .iter()
            .find(|msg| msg.message_type.as_ref() == "ORDERS")
            .unwrap();
        let wire = String::from_utf8(
            makod::edifact_renderer::render_to_wire_bytes(order, &state.parties)
                .unwrap()
                .bytes,
        )
        .unwrap();
        assert!(
            wire.contains(segment) && wire.contains("supply@example.org:EM"),
            "{wire}"
        );
        super::support::assert_sendable(wire.as_bytes());
        let read = async |credential: &str| {
            use tower::ServiceExt as _;
            let router: axum::Router = makod::commands_api::routes(state.clone()).into();
            let response = router
                .oneshot(
                    axum::http::Request::get(format!(
                        "/api/v1/processes/{process_id}/supplier-execution"
                    ))
                    .header("authorization", format!("Bearer {credential}"))
                    .body(axum::body::Body::empty())
                    .unwrap(),
                )
                .await
                .unwrap();
            let status = response.status();
            let bytes = axum::body::to_bytes(response.into_body(), 8192)
                .await
                .unwrap();
            (
                status,
                serde_json::from_slice::<serde_json::Value>(&bytes).unwrap(),
            )
        };
        assert_eq!(read("foreign").await.0, 401);
        let (code, pending) = read("evidence-reader").await;
        assert_eq!(code, 200, "{pending}");
        assert_eq!(pending["process_id"], json!(process_id));
        assert_eq!(pending["malo_id"], malo);
        assert!(pending["executed_at"].is_null());
        let restore = field == "restoration_hours";
        assert_eq!(pending["pid"], if restore { 17117 } else { 17115 });
        let dispatcher = EdifactIngestDispatcher::new(
            state.store.clone(),
            store.as_snapshot_store(),
            100,
            state.tenant_id,
        );
        let success = edi_energy::builders::IftstaBuilder::new(edi_energy::Release::new("2.1"))
            .sender(nb)
            .receiver(sektor.lf)
            .document_code("Z33")
            .document_id("STATUS-42")
            .message_ref("202")
            .document_date(&wire_time)
            .vorgangsnummer("1")
            .meldepunkt(malo)
            .status(if restore { "Z38" } else { "Z37" }, "Z14")
            .pruefschritt(
                if restore { "A01" } else { "A07" },
                sektor.trees[usize::from(restore)],
            )
            .pruefidentifikator(21039);
        let invalid = success.clone().build().unwrap();
        let invalid = edi_energy::parse(&invalid.serialize().unwrap()).unwrap();
        assert!(!matches!(
            dispatcher
                .dispatch(&invalid, sektor.workflow, 21039, at)
                .await,
            Ok(IngestOutcome::Dispatched { .. })
        ));
        let stale = success
            .clone()
            .fertigstellung("200101010900")
            .serialize()
            .unwrap();
        let stale = edi_energy::parse(&stale).unwrap();
        assert!(!matches!(
            dispatcher
                .dispatch(&stale, sektor.workflow, 21039, at)
                .await,
            Ok(IngestOutcome::Dispatched { .. })
        ));
        let foreign_tree = success
            .clone()
            .fertigstellung(&wire_time)
            .pruefschritt(
                if restore { "A01" } else { "A07" },
                other.trees[usize::from(restore)],
            )
            .serialize()
            .unwrap();
        let foreign_tree = edi_energy::parse(&foreign_tree).unwrap();
        assert!(
            !matches!(
                dispatcher
                    .dispatch(&foreign_tree, sektor.workflow, 21039, at)
                    .await,
                Ok(IngestOutcome::Dispatched { .. })
            ),
            "a report out of the other Sparte's tree decides nothing"
        );
        let proof = success.fertigstellung(&wire_time).serialize().unwrap();
        let proof = edi_energy::parse(&proof).unwrap();
        assert!(
            dispatcher
                .dispatch(
                    &proof,
                    sektor.workflow,
                    21039,
                    at - time::Duration::minutes(1)
                )
                .await
                .is_err()
        );
        assert!(
            matches!(dispatcher.dispatch(&proof,sektor.workflow,21039,at).await.unwrap(),IngestOutcome::Dispatched{process_id:id,..} if id==process_id)
        );
        let (_, reported) = read("evidence-reader").await;
        assert_eq!(reported["order_id"], pending["order_id"]);
        assert_eq!(reported["executed_at"], at.unix_timestamp());
        if restore {
            continue;
        }
        let exact = json!({"malo_id":malo,"lf_mp_id":sektor.lf,"process_id":process_id});
        assert!(matches!(
            dispatch_command(&state, Akteur::System, sektor.stornieren, &exact).await,
            Err(DispatchError::SuspensionOutcome {
                code: "suspension_executed",
                ..
            })
        ));
    }
}

/// „jederzeit … solange der Sperrauftrag bzw. Entsperrauftrag vom NB beim
/// Anschlussnutzer noch nicht durchgeführt wurde" (AWH Sperrprozesse Gas V1.0
/// Kap. 3.4.1, S. 21): the NB's Bestätigung does not close the door on the LF.
#[tokio::test]
async fn a_confirmed_supplier_order_can_be_cancelled_in_both_sparten() {
    use mako_engine::{envelope::Akteur, outbox::OutboxStore as _};
    use makod::commands_api::{DispatchError, DispatchOutcome, dispatch_command};
    use serde_json::json;
    let nb = "4012345000023";
    let malo = "51238696012";
    let at = time::OffsetDateTime::now_utc();
    let start = (at + time::Duration::days(40))
        .replace_time(time::macros::time!(09:00))
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap();
    for sektor in [&STROM, &GAS] {
        let store = SlateDbStore::open_in_memory().await.unwrap();
        let mut state = super::erp_response_dispatch::state_over(store.clone(), &[sektor.role]);
        seed_supplier_location(&mut state, (sektor.lf, sektor.role), nb, malo).await;
        let state = Arc::new(state);
        let dispatcher = EdifactIngestDispatcher::new(
            state.store.clone(),
            store.as_snapshot_store(),
            100,
            state.tenant_id,
        );
        let sent = async |kind: &str| {
            let queued = store.pending_now(30).await.unwrap();
            let message = queued
                .iter()
                .find(|m| m.message_type.as_ref() == kind)
                .unwrap_or_else(|| panic!("an {kind}"));
            let wire = String::from_utf8(
                makod::edifact_renderer::render_to_wire_bytes(message, &state.parties)
                    .unwrap()
                    .bytes,
            )
            .unwrap();
            super::support::assert_sendable(wire.as_bytes());
            wire
        };
        let document = |wire: &str| {
            let bgm = wire.split("BGM+").nth(1).unwrap();
            let id = bgm.split(['+', '\'']).nth(1).unwrap();
            id.to_owned()
        };
        let reply = |pid: u32, qualifier: &str, document: &str| {
            let wire = answer(pid, sektor.gas, qualifier, document).replace(OWN_MP, sektor.lf);
            edi_energy::parse(wire.as_bytes()).unwrap()
        };

        let body = json!({"malo_id":malo,"earliest_start":start,"contact":{"name":"Supply desk","channels":[{"qualifier":"EM","address":"supply@example.org"}]}});
        let DispatchOutcome::Spawned { process_id } =
            dispatch_command(&state, Akteur::System, sektor.beauftragen, &body)
                .await
                .unwrap()
        else {
            panic!("supplier order")
        };
        let order = sent("ORDERS").await;
        assert!(order.contains("RFF+Z13:17115'"), "{order}");
        let confirmed = reply(19116, "ON", &document(&order));
        assert!(matches!(
            dispatcher.dispatch(&confirmed, sektor.workflow, 19116, at).await.unwrap(),
            IngestOutcome::Dispatched { process_id: id, .. } if id == process_id
        ));

        let exact = json!({"malo_id":malo,"process_id":process_id});
        dispatch_command(&state, Akteur::System, sektor.stornieren, &exact)
            .await
            .unwrap();
        let storno = sent("ORDCHG").await;
        assert!(storno.contains("RFF+Z13:39000'"), "{storno}");
        let accepted = reply(19128, "ACW", &document(&storno));
        assert!(matches!(
            dispatcher.dispatch(&accepted, sektor.workflow, 19128, at).await.unwrap(),
            IngestOutcome::Dispatched { process_id: id, .. } if id == process_id
        ));
        assert!(matches!(
            dispatch_command(&state, Akteur::System, sektor.stornieren, &exact).await,
            Err(DispatchError::SuspensionOutcome {
                code: "suspension_not_executed",
                ..
            })
        ));
    }
}

fn reply_to(pid: u32, qualifier: &str, document: &str) -> String {
    answer(pid, false, qualifier, document)
}

fn answer(pid: u32, gas: bool, qualifier: &str, document: &str) -> String {
    let wire = ordrsp(pid, gas);
    let prefix = format!("RFF+{qualifier}:");
    let echo = wire
        .split(&prefix)
        .nth(1)
        .unwrap()
        .split('\'')
        .next()
        .unwrap();
    wire.replace(&format!("{prefix}{echo}'"), &format!("{prefix}{document}'"))
}

/// IFTSTA AHB 2.1 ch. 7.2, pp. 45–46 and EBD 4.3 ch. 6.12.4, p. 244.
pub(super) fn suspension_report(
    nb: &str,
    lf: &str,
    malo: &str,
    issued_at: time::OffsetDateTime,
) -> edi_energy::AnyMessage {
    let wire = edi_energy::builders::IftstaBuilder::new(edi_energy::Release::new("2.1"))
        .sender(nb)
        .receiver(lf)
        .document_code("Z33")
        .document_date(
            issued_at
                .format(time::macros::format_description!(
                    "[year][month][day][hour][minute]"
                ))
                .unwrap(),
        )
        .document_id("STATUS-42")
        .message_ref("102")
        .vorgangsnummer("1")
        .meldepunkt(malo)
        .status("Z37", "Z13")
        .pruefschritt("A01", "E_0472")
        .pruefidentifikator(21039)
        .serialize()
        .unwrap();
    edi_energy::parse(&wire).unwrap()
}
