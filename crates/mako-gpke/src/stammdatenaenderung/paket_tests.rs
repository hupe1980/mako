use super::*;
use mako_markt::paket_assignment as impl_id;
use mako_markt::repository::{DatedPaketOperation, PaketChange, PaketOperation, PaketOrigin};

fn receive(operation: PaketOperation) -> StammdatenCommand {
    StammdatenCommand::ReceiveAenderung {
        vorgangsnummer: "paket-change".into(),
        pid: Pruefidentifikator::new(55_691).unwrap(),
        sender: MarktpartnerCode::new("9900357000004"),
        receiver: MarktpartnerCode::new("9900555000005"),
        location_id: MaLo::new("51238696012"),
        aenderungsdatum: String::new(),
        patch: serde_json::json!({}),
        paket: Some(Box::new(PaketChange {
            changes: vec![DatedPaketOperation {
                effective_at: time::macros::datetime!(2027-01-01 00:00 UTC),
                operation,
            }],
            origin: Some(PaketOrigin {
                process_id: None,
                tenant: "operator".into(),
                malo_id: "51238696012".parse().unwrap(),
                nba: "9900357000004".parse().unwrap(),
                receiver: "9900555000005".parse().unwrap(),
                pid: 55_691,
                fv: "FV2026-10-01".into(),
                receipt_ref: "as4:receipt:0".into(),
                receipt_digest: "archive-digest".into(),
                wire_base64: "YXJjaGl2ZWQtd2lyZQ==".into(),
                audit: serde_json::json!({}),
            }),
        })),
        message_ref: MessageRef::new("change"),
        validation_passed: true,
        validation_errors: vec![],
        received_at: time::macros::datetime!(2026-12-01 12:00 UTC),
    }
}

#[test]
fn assignment_and_withdrawal_survive_replay_and_emit_even_with_an_empty_patch() {
    for operation in [
        PaketOperation::Assigned {
            paket_id: rubo4e_id(),
        },
        PaketOperation::Withdrawn,
    ] {
        let output = GpkeStammdatenaenderungWorkflow::handle(
            &StammdatenState::New,
            receive(operation.clone()),
        )
        .unwrap();
        let replayed = output
            .events
            .iter()
            .fold(StammdatenState::New, GpkeStammdatenaenderungWorkflow::apply);
        let StammdatenState::ValidationPassed(data) = replayed else {
            panic!("validated")
        };
        let persisted = data.paket.unwrap();
        assert_eq!(persisted.changes[0].operation, operation);
        let completion = output
            .outbox
            .iter()
            .find(|o| o.message_type.as_ref() == "ProcessCompleted")
            .unwrap();
        let payload: PaketChange =
            serde_json::from_value(completion.payload["paket"].clone()).unwrap();
        assert_eq!(payload, *persisted);
        assert_eq!(
            completion.payload["stammdaten_patch"],
            serde_json::json!({})
        );
    }
}

fn rubo4e_id() -> impl_id::PaketId {
    impl_id::PaketId::from_base("P900000001").unwrap()
}

#[test]
fn a_paket_change_requires_its_bound_origin_and_explicit_operation() {
    for mutation in 0..5 {
        let mut command = receive(PaketOperation::Withdrawn);
        let StammdatenCommand::ReceiveAenderung { paket, .. } = &mut command else {
            unreachable!()
        };
        let change = paket.as_mut().unwrap();
        match mutation {
            0 => change.origin = None,
            1 => change.changes.clear(),
            2 => change.origin.as_mut().unwrap().pid = 55_692,
            3 => change.origin.as_mut().unwrap().nba = "9900555000005".parse().unwrap(),
            _ => *paket = None,
        }
        assert!(GpkeStammdatenaenderungWorkflow::handle(&StammdatenState::New, command).is_err());
    }
}
