//! ORDCHG AHB 1.1 ch. 3.1, pp. 6–7. A cancellation names the original addressed order.

use edi_energy::{EdiEnergyMessage as _, MessageType};
use mako_engine::{ids::TenantId, store_slatedb::SlateDbStore};
use makod::ingest_dispatcher::{EdifactIngestDispatcher, IngestOutcome};
use std::sync::Arc;

const RECEIVER: &str = "9900357000004";
const SENDER: &str = "4012345000023";
const OTHER: &str = "9900077000006";

fn cancellation(pid: u32, sender: &str, reference: &str) -> String {
    let wire = super::support::profile_wire(MessageType::Ordchg, pid, sender, RECEIVER);
    let echo = wire
        .split("RFF+ON:")
        .nth(1)
        .unwrap()
        .split('\'')
        .next()
        .unwrap();
    wire.replace(&format!("RFF+ON:{echo}'"), &format!("RFF+ON:{reference}'"))
}

#[tokio::test]
async fn a_cancellation_names_the_order_and_both_parties_in_each_sparte() {
    let at = time::macros::datetime!(2026-10-02 09:00 UTC);
    for (workflow, order_pid, cancel_pid) in [
        ("gpke-sperrung", 17115, 39000),
        ("geli-gas-sperrung-nb", 17115, 39000),
        ("gpke-sperrung-msb", 17116, 39001),
        ("geli-gas-sperrung-msb", 17116, 39001),
    ] {
        let store = SlateDbStore::open_in_memory().await.unwrap();
        let dispatcher = EdifactIngestDispatcher::new(
            Arc::new(store.clone()),
            store.as_snapshot_store(),
            100,
            TenantId::from_tenant("stadtwerk"),
        );
        let mut originals = Vec::new();
        for sender in [SENDER, OTHER] {
            let wire =
                super::support::profile_wire(MessageType::Orders, order_pid, sender, RECEIVER);
            let order = edi_energy::parse(wire.as_bytes()).unwrap();
            let document = order
                .segments()
                .iter()
                .find(|s| s.tag == "BGM")
                .unwrap()
                .component_str(1, 0)
                .unwrap()
                .to_owned();
            let outcome = dispatcher
                .dispatch(&order, workflow, order_pid, at)
                .await
                .unwrap();
            let IngestOutcome::Spawned { process_id, .. } = outcome else {
                panic!("{workflow}: {outcome:?}")
            };
            originals.push((sender, document, process_id));
        }
        assert_eq!(originals[0].1, originals[1].1);
        assert_ne!(originals[0].2, originals[1].2);
        let wire = cancellation(cancel_pid, "9900000000003", &originals[0].1);
        let wrong = edi_energy::parse(wire.as_bytes()).unwrap();
        assert!(matches!(
            dispatcher
                .dispatch(&wrong, workflow, cancel_pid, at)
                .await
                .unwrap(),
            IngestOutcome::Skipped {
                reason: "process_not_found",
                ..
            }
        ));
        for (sender, document, id) in originals {
            let wire = cancellation(cancel_pid, sender, &document);
            let wrong_op =
                edi_energy::parse(wire.replace("BGM+Z51", "BGM+Z52").as_bytes()).unwrap();
            assert!(matches!(
                dispatcher
                    .dispatch(&wrong_op, workflow, cancel_pid, at)
                    .await
                    .unwrap(),
                IngestOutcome::Skipped { .. }
            ));
            let msg = edi_energy::parse(wire.as_bytes()).unwrap();
            let outcome = dispatcher
                .dispatch(&msg, workflow, cancel_pid, at)
                .await
                .unwrap();
            assert!(
                matches!(outcome, IngestOutcome::Dispatched {process_id,..} if process_id == id),
                "{workflow}: {outcome:?}"
            );
        }
    }
}

#[tokio::test]
async fn two_lfs_orders_with_one_document_number_are_answered_apart() {
    use mako_engine::{envelope::Akteur, outbox::OutboxStore as _};
    use makod::commands_api::{DispatchOutcome, dispatch_command};
    use serde_json::json;
    let store = SlateDbStore::open_in_memory().await.unwrap();
    let state = super::erp_response_dispatch::state_over(store.clone(), &["NB"]);
    let dispatcher = EdifactIngestDispatcher::new(
        state.store.clone(),
        store.as_snapshot_store(),
        100,
        state.tenant_id,
    );
    let mut ids = Vec::new();
    for sender in [SENDER, OTHER] {
        let wire = super::support::profile_wire(MessageType::Orders, 17115, sender, RECEIVER);
        let order = edi_energy::parse(wire.as_bytes()).unwrap();
        let outcome = dispatcher
            .dispatch(
                &order,
                "gpke-sperrung",
                17115,
                time::OffsetDateTime::now_utc(),
            )
            .await
            .unwrap();
        let IngestOutcome::Spawned { process_id, .. } = outcome else {
            panic!("{outcome:?}")
        };
        ids.push(process_id);
    }
    for (id, sender) in [(ids[0], SENDER), (ids[1], OTHER)] {
        let answer = json!({"process_id":id,"malo_id":"41373559241","antwortcode":"A08"});
        let outcome =
            dispatch_command(&state, Akteur::System, "gpke.sperrung.beantworten", &answer)
                .await
                .unwrap();
        assert!(matches!(outcome, DispatchOutcome::Dispatched { process_id } if process_id == id));
        let queued = store.pending_now(100).await.unwrap();
        let ordrsp = queued
            .iter()
            .find(|m| m.process_id == id && &*m.message_type == "ORDRSP")
            .expect("an answer");
        assert_eq!(&*ordrsp.recipient, sender);
    }
    let failed = json!({"process_id":ids[1],"malo_id":"41373559241",
        "ergebnis":{"status":"failed","code":"A04","reason":"Zähler unzugänglich"}});
    dispatch_command(
        &state,
        Akteur::System,
        "gpke.sperrung.ausfuehrung.melden",
        &failed,
    )
    .await
    .unwrap();
    let queued = store.pending_now(100).await.unwrap();
    let reports: Vec<_> = queued
        .iter()
        .filter(|m| &*m.message_type == "IFTSTA")
        .collect();
    assert_eq!(reports.len(), 1);
    assert_eq!(
        (&*reports[0].recipient, reports[0].process_id),
        (OTHER, ids[1])
    );
    let wire = super::support::profile_wire(MessageType::Orders, 17115, OTHER, RECEIVER);
    let repeat = edi_energy::parse(wire.as_bytes()).unwrap();
    let outcome = dispatcher
        .dispatch(
            &repeat,
            "gpke-sperrung",
            17115,
            time::OffsetDateTime::now_utc(),
        )
        .await
        .unwrap();
    assert!(matches!(outcome, IngestOutcome::Dispatched {process_id,..} if process_id == ids[1]));
}
