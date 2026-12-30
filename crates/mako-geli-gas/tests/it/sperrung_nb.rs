//! The NB side of the Sperrprozess Gas: what the Sparte decides.
//!
//! BDEW-AWH Sperrprozesse Gas V1.0 (22.09.2022) Kap. 3.2–3.4; codes from EBD
//! 4.3 Kap. 18.2–18.4. `mako-gpke` runs the same workflow through every step.

use mako_engine::{
    outbox::PendingOutbox,
    payload::{IftstaPayload, OrdrspPayload, OutboundPayload as _},
    types::{MaLo, MarktpartnerCode, MessageRef, Pruefidentifikator},
    workflow::Workflow as _,
};
use mako_geli_gas::sperrung_nb::{
    ANTWORT_WINDOW_LABEL, Ausfuehrung, GeliGasSperrungNbWorkflow, STORNIERUNG_WINDOW_LABEL,
    SperrungNbCommand, SperrungNbState, Vorgaben,
};

fn tue(state: &mut SperrungNbState, command: SperrungNbCommand) -> Vec<PendingOutbox> {
    let out = GeliGasSperrungNbWorkflow::handle(state, command).expect("accepted");
    *state = out
        .events
        .iter()
        .fold(std::mem::take(state), GeliGasSperrungNbWorkflow::apply);
    out.outbox
}

fn auftrag(pid: u32) -> SperrungNbCommand {
    SperrungNbCommand::ReceiveSperrung {
        document_number: "ORD-1".into(),
        content_digest: "digest".into(),
        pid: Pruefidentifikator::const_new(pid),
        sender: MarktpartnerCode::new("9870012345678"),
        receiver: MarktpartnerCode::new("9800357000004"),
        location_id: MaLo::new("51238696012"),
        document_date: Some(time::macros::datetime!(2027-01-04 09:00 UTC)),
        message_ref: MessageRef::new("LF-1"),
        vorgaben: Box::new(Vorgaben::default()),
        validation_passed: true,
        validation_errors: vec![],
    }
}

fn antwort(code: &str) -> SperrungNbCommand {
    SperrungNbCommand::SendAntwort {
        code: code.into(),
        freitext: None,
        kosten: None,
        message_ref: MessageRef::new("NB-1"),
    }
}

fn bestaetigt(pid: u32) -> SperrungNbState {
    let mut state = SperrungNbState::New;
    tue(&mut state, auftrag(pid));
    tue(
        &mut state,
        antwort(if pid == 17115 { "A08" } else { "A03" }),
    );
    state
}

fn ordrsp(outbox: &[PendingOutbox]) -> OrdrspPayload {
    OrdrspPayload::from_payload(&outbox[0].payload).expect("typed ORDRSP")
}

/// Gas acknowledges no accepted message with an APERAK (APERAK AHB 1.1
/// Kap. 2.3).
#[test]
fn an_accepted_order_is_announced_as_gas_and_sends_no_aperak() {
    let mut state = SperrungNbState::New;
    let outbox = tue(&mut state, auftrag(17115));
    let arten: Vec<_> = outbox.iter().map(|m| &*m.message_type).collect();
    assert_eq!(arten, ["ProcessInitiated"]);
    assert_eq!(outbox[0].payload["sparte"], "GAS");
}

#[test]
fn both_answers_are_read_from_the_gas_trees() {
    for (order, code, tree) in [(17115, "A08", "E_1000"), (17117, "A03", "E_1004")] {
        let mut state = SperrungNbState::New;
        tue(&mut state, auftrag(order));
        let answer = ordrsp(&tue(&mut state, antwort(code)));
        assert_eq!(answer.pid, Some(19116));
        assert_eq!(answer.antwort_codeliste.as_deref(), Some(tree));
    }
    let mut state = bestaetigt(17115);
    tue(
        &mut state,
        SperrungNbCommand::ReceiveStornierung {
            pid: Pruefidentifikator::const_new(39000),
            document_number: "ST-1".into(),
            sender: MarktpartnerCode::new("9870012345678"),
            message_ref: MessageRef::new("LF-2"),
            received_at: time::macros::datetime!(2027-01-05 09:00 UTC),
        },
    );
    let answer = ordrsp(&tue(
        &mut state,
        SperrungNbCommand::SendStornierungsantwort {
            code: "A03".into(),
            message_ref: MessageRef::new("NB-2"),
        },
    ));
    assert_eq!(answer.pid, Some(19128));
    assert_eq!(answer.antwort_codeliste.as_deref(), Some("E_1006"));
}

#[test]
fn the_outcome_names_the_gas_trees() {
    let ausgefuehrt = |code: &str| Ausfuehrung::Executed {
        completed_at: time::macros::datetime!(2027-01-11 09:30 UTC),
        code: code.into(),
        note: None,
    };
    let verweigert = Ausfuehrung::Refused {
        code: "A01".into(),
        reason: "MSB lehnt ab".into(),
    };
    for (order, outcome, tree) in [
        (17115, ausgefuehrt("A07"), "E_1003"),
        (17115, verweigert, "E_1002"),
        (17117, ausgefuehrt("A01"), "E_1005"),
    ] {
        let mut state = bestaetigt(order);
        let outbox = tue(
            &mut state,
            SperrungNbCommand::ReportAusfuehrung {
                outcome,
                message_ref: MessageRef::new("NB-3"),
                msb: None,
            },
        );
        let iftsta = IftstaPayload::from_payload(&outbox[0].payload).expect("typed IFTSTA");
        assert_eq!(iftsta.pid, 21039);
        assert_eq!(iftsta.antwort_codeliste.as_deref(), Some(tree));
    }
}

/// The label names the process, never a duration: the window is the Werktag
/// deadline `mako_fristen::antwort` resolves.
#[test]
fn the_labels_name_the_process() {
    for label in [ANTWORT_WINDOW_LABEL, STORNIERUNG_WINDOW_LABEL] {
        assert!(label.starts_with("geli-gas-sperrung-nb-"), "{label}");
        assert!(!label.contains(|c: char| c.is_ascii_digit()), "{label}");
    }
}
