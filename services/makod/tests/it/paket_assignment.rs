//! Parsed 55691 operations survive workflow replay and completion rendering.

use base64::Engine as _;
use edi_energy::EdiEnergyMessage as _;
use mako_engine::{ids::*, workflow::Workflow};
use mako_gpke::{
    GpkeStammdatenaenderungWorkflow as W, StammdatenCommand, stammdatenaenderung::StammdatenState,
};

fn set(wire: &str, prefix: &str, value: &str) -> String {
    let (head, rest) = wire.split_once(prefix).unwrap();
    let (_, tail) = rest.split_once('\'').unwrap();
    format!("{head}{prefix}{value}'{tail}")
}

#[test]
fn parsed_operations_replay_and_render_with_their_process_bound_source() {
    let profile = edi_energy::ReleaseRegistry::global()
        .profiles_for(edi_energy::MessageType::Utilmd)
        .filter(|p| p.anwendungsfall(55_691).is_some())
        .max_by_key(|p| p.valid_from())
        .unwrap();
    let wire = String::from_utf8(
        profile
            .skeleton_interchange(
                profile.anwendungsfall(55_691).unwrap(),
                &edi_energy::profile::SkeletonParties {
                    sender: "9900357000004".into(),
                    receiver: "9900555000005".into(),
                },
            )
            .unwrap(),
    )
    .unwrap();
    let wire = set(&wire, "LOC+Z16+", "51238696012");
    let wire = set(
        &wire,
        "CCI+Z67++",
        rubo4e::identifiers::PaketId::from_base("P900000001")
            .unwrap()
            .as_ref(),
    );
    let wire = set(&wire, "DTM+Z25:", "202701010000?+00:303");
    let (head, tail) = wire.split_once("SEQ+Z01").unwrap();
    let (_, party) = tail.split_once("NAD+").unwrap();
    let withdrawal = format!("{}NAD+{party}", head.replace("RFF+Z49", "RFF+Z53"));
    let edi_energy::AnyMessage::Utilmd(parsed) = edi_energy::parse(withdrawal.as_bytes()).unwrap()
    else {
        unreachable!()
    };
    let withdrawal = set(
        &withdrawal,
        "UNT+",
        &format!(
            "{}+{}",
            parsed
                .segments()
                .iter()
                .skip_while(|s| s.tag != "UNH")
                .take_while(|s| s.tag != "UNT")
                .count()
                + 1,
            parsed.message_ref()
        ),
    );
    for (wire, expected) in [(wire, "assigned"), (withdrawal, "withdrawn")] {
        let mut msg = edi_energy::Parser::with_config(
            edi_energy::ParseConfig::default()
                .with_reference_date(time::macros::date!(2026 - 12 - 12)),
        )
        .parse(wire.as_bytes())
        .unwrap();
        msg.set_partner_context(edi_energy::profile::PartnerContext::from_roles(
            Some("NB".into()),
            Some("LF".into()),
        ));
        let report = msg
            .validate_on_date(time::macros::date!(2026 - 12 - 12))
            .expect("the 55691 profile is available");
        assert!(report.is_valid(), "{:?}", report.errors());
        let mut command = makod::adapters::gpke_stammdaten_registry(
            time::macros::datetime!(2026-12-12 10:00 UTC),
        )
        .dispatch(
            &msg,
            &mako_engine::version::FormatVersion::parse("FV2026-10-01").unwrap(),
        )
        .unwrap();
        let StammdatenCommand::ReceiveAenderung {
            paket: Some(change),
            validation_passed,
            validation_errors,
            ..
        } = &mut command
        else {
            panic!("dated change")
        };
        assert!(*validation_passed, "{validation_errors:?}");
        let tenant = TenantId::from_tenant("stadtwerke-musterstadt");
        change.origin = Some(mako_markt::repository::PaketOrigin {
            process_id: None,
            tenant: tenant.to_string(),
            malo_id: "51238696012".parse().unwrap(),
            nba: "9900357000004".parse().unwrap(),
            receiver: "9900555000005".parse().unwrap(),
            pid: 55691,
            fv: "FV2026-10-01".into(),
            receipt_ref: "as4:receipt:0".into(),
            receipt_digest: "archive-digest".into(),
            wire_base64: base64::engine::general_purpose::STANDARD.encode(wire.as_bytes()),
            audit: serde_json::json!({"synthetic":true}),
        });
        let output = W::handle(&StammdatenState::New, command).unwrap();
        let events: Vec<mako_gpke::stammdatenaenderung::StammdatenEvent> =
            serde_json::from_value(serde_json::to_value(&output.events).unwrap()).unwrap();
        let state = events.iter().fold(StammdatenState::New, W::apply);
        let StammdatenState::ValidationPassed(data) = state else {
            panic!("replay")
        };
        assert_eq!(
            serde_json::to_value(data.paket.unwrap()).unwrap()["changes"][0]["operation"]["status"],
            expected
        );
        let pending = output
            .outbox
            .into_iter()
            .find(|o| o.message_type.as_ref() == "ProcessCompleted")
            .unwrap();
        let process = ProcessId::new();
        let mut message = mako_engine::outbox::OutboxMessage::new(
            StreamId::for_process(tenant, &process),
            process,
            tenant,
            CorrelationId::new(),
            ConversationId::new(),
            EventId::new(),
            "ProcessCompleted",
            "",
            pending.payload,
        );
        message.workflow_name = "gpke-stammdatenaenderung".into();
        let event = makod::erp_adapter::erp_event(&message).unwrap().unwrap();
        let envelope = makod::erp_adapter::cloud_event_json(event).unwrap();
        assert_eq!(
            envelope["data"]["paket"]["changes"][0]["operation"]["status"],
            expected
        );
        assert_eq!(
            envelope["data"]["paket"]["origin"]["process_id"],
            process.to_string()
        );
        assert_eq!(
            envelope["data"]["paket"]["changes"][0]["effective_at"],
            "2027-01-01T00:00:00Z"
        );
        assert_eq!(envelope["subject"], process.to_string());
    }
}
