//! Integration tests for the GeLi Gas Datenabruf workflow.
//!
//! Handles inbound ORDERS messages requesting Gas-specific metered values:
//! - PID 17103: Anfrage Abrechnungsbrennwert / Zustandszahl (LF → GNB/MSB)
//! - PID 17104: Anfrage MSB Gas an NB Strom (MSB Gas → NB Strom)
//!
//! Rejection responses: ORDRSP 19103 / 19104.
//! An addressed MSCONS answers 17103 and UTILMD 55194 answers 17104.
//!
//! # Regulatory basis
//!
//! BK7-24-01-009 — GeLi Gas 3.0. The 10 Werktage below are the NB's response
//! window, not the APERAK sending deadline.

use mako_engine::process::RunOptions;
use mako_engine::{
    event_store::InMemoryEventStore,
    ids::{DeadlineId, TenantId},
    process::Process,
    types::{MarktpartnerCode, MessageRef, Pruefidentifikator},
    version::WorkflowId,
};
use mako_geli_gas::{
    GELI_GAS_DATENABRUF_WORKFLOW_NAME, GeliGasDatenabrufCommand, GeliGasDatenabrufState,
    GeliGasDatenabrufWorkflow,
};

// ── Helpers ────────────────────────────────────────────────────────────────────

fn make_process() -> Process<GeliGasDatenabrufWorkflow, InMemoryEventStore> {
    Process::new(
        InMemoryEventStore::new(),
        TenantId::new(),
        WorkflowId::new("geli-gas-datenabruf", "FV2025-10-01"),
    )
}

fn lf_mp_id() -> MarktpartnerCode {
    MarktpartnerCode::new("4012345000023")
}

fn nb_mp_id() -> MarktpartnerCode {
    MarktpartnerCode::new("9900357000004")
}

fn msg(r: &str) -> MessageRef {
    MessageRef::new(r)
}

fn pid(n: u32) -> Pruefidentifikator {
    Pruefidentifikator::new(n).unwrap_or_else(|_| panic!("PID {n} must be valid"))
}

fn receive_anfrage(anfrage_pid: u32) -> GeliGasDatenabrufCommand {
    GeliGasDatenabrufCommand::ReceiveAnfrage {
        pid: pid(anfrage_pid),
        sender: lf_mp_id(),
        receiver: nb_mp_id(),
        message_ref: msg("ORDERS-17103-001"),
    }
}

fn issued_order(number: u32) -> GeliGasDatenabrufCommand {
    if number == 17104 {
        return GeliGasDatenabrufCommand::IssueMasterData {
            document: "ORDER".into(),
            sender: lf_mp_id(),
            receiver: nb_mp_id(),
            point: None,
            message: "reviewed ORDERS".into(),
        };
    }
    GeliGasDatenabrufCommand::InitiateAnfrage {
        pid: pid(number),
        sender: lf_mp_id(),
        receiver: nb_mp_id(),
        document_number: "ORDER".into(),
        message_ref: msg("UNH"),
        messlokation: mako_engine::types::MeLo::new("DE00056266802AO6G56M11SN51G21M24S"),
        zeitspanne_von: time::macros::date!(2026 - 09 - 01),
        zeitspanne_bis: time::macros::date!(2026 - 09 - 01),
    }
}
// ── Tests ──────────────────────────────────────────────────────────────────────

/// New → AnfrageGesendet: ORDERS 17103 (Brennwert) received.
#[tokio::test]
async fn receive_brennwert_anfrage_transitions_to_anfrage_gesendet() {
    let p = make_process();

    p.run(receive_anfrage(17103), RunOptions::system())
        .await
        .expect("ReceiveAnfrage (17103) must succeed from New");

    let state = p.state().await.expect("state");
    assert!(
        matches!(state, GeliGasDatenabrufState::AnfrageGesendet { .. }),
        "expected AnfrageGesendet, got: {state:?}",
    );
}

/// New → AnfrageGesendet: ORDERS 17104 (MSB Gas → NB Strom) received.
#[tokio::test]
async fn receive_msb_gas_anfrage_transitions_to_anfrage_gesendet() {
    let p = make_process();

    p.run(
        GeliGasDatenabrufCommand::ReceiveAnfrage {
            pid: pid(17104),
            sender: MarktpartnerCode::new("8888888000001"), // MSB Gas
            receiver: nb_mp_id(),
            message_ref: msg("ORDERS-17104-001"),
        },
        RunOptions::system(),
    )
    .await
    .expect("ReceiveAnfrage (17104) must succeed from New");

    let state = p.state().await.expect("state");
    assert!(
        matches!(state, GeliGasDatenabrufState::AnfrageGesendet { .. }),
        "expected AnfrageGesendet for 17104, got: {state:?}",
    );
}

/// AnfrageGesendet → Abgelehnt: ORDRSP 19103 rejection received.
#[tokio::test]
async fn receive_rejection_19103_transitions_to_abgelehnt() {
    let p = make_process();

    p.run(issued_order(17103), RunOptions::system())
        .await
        .expect("anfrage");

    p.run(
        GeliGasDatenabrufCommand::ReceiveAblehnung {
            pid: pid(19103),
            sender: nb_mp_id(),
            message_ref: msg("ORDRSP-19103-001"),
        },
        RunOptions::system(),
    )
    .await
    .expect("ReceiveAblehnung (19103) must succeed from AnfrageGesendet");

    let state = p.state().await.expect("state");
    assert!(
        matches!(state, GeliGasDatenabrufState::Abgelehnt),
        "expected Abgelehnt, got: {state:?}",
    );
}

/// AnfrageGesendet → Abgelehnt: ORDRSP 19104 rejection received.
#[tokio::test]
async fn receive_rejection_19104_transitions_to_abgelehnt() {
    let p = make_process();

    p.run(issued_order(17104), RunOptions::system())
        .await
        .expect("anfrage");

    p.run(
        GeliGasDatenabrufCommand::ReceiveAblehnung {
            pid: pid(19104),
            sender: nb_mp_id(),
            message_ref: msg("ORDRSP-19104-001"),
        },
        RunOptions::system(),
    )
    .await
    .expect("ReceiveAblehnung (19104) must succeed from AnfrageGesendet");

    let state = p.state().await.expect("state");
    assert!(
        matches!(state, GeliGasDatenabrufState::Abgelehnt),
        "expected Abgelehnt for 19104, got: {state:?}",
    );
}

#[tokio::test]
async fn master_data_answers_the_issued_order() {
    let p = make_process();
    p.run(issued_order(17104), RunOptions::system())
        .await
        .unwrap();
    p.run(
        GeliGasDatenabrufCommand::ReceiveMasterData {
            original: "ORDER".into(),
            issuer: nb_mp_id().as_str().into(),
            recipient: lf_mp_id().as_str().into(),
            points: vec!["DE00056266802AO6G56M11SN51G21M24S".into()],
            document: "ANSWER".into(),
        },
        RunOptions::system(),
    )
    .await
    .unwrap();
    assert!(matches!(
        p.state().await.unwrap(),
        GeliGasDatenabrufState::DatenErhalten
    ));
}

/// AnfrageGesendet → FristAbgelaufen: the answer window lapses, and the
/// Anfrage still waits for its answer.
#[tokio::test]
async fn timeout_is_a_frist_breach() {
    let p = make_process();

    p.run(receive_anfrage(17103), RunOptions::system())
        .await
        .expect("anfrage");

    p.run(
        GeliGasDatenabrufCommand::TimeoutExpired {
            deadline_id: DeadlineId::new(),
            label: Box::from(mako_geli_gas::datenabruf::ANTWORT_WINDOW_LABEL),
        },
        RunOptions::system(),
    )
    .await
    .expect("TimeoutExpired must succeed from AnfrageGesendet");

    let state = p.state().await.expect("state");
    assert!(
        matches!(state, GeliGasDatenabrufState::FristAbgelaufen { .. }),
        "expected FristAbgelaufen, got: {state:?}",
    );
}

/// Sender and PID are preserved in AnfrageGesendet state.
#[tokio::test]
async fn anfrage_data_preserved_in_anfrage_gesendet() {
    let p = make_process();

    let sender = lf_mp_id();

    p.run(
        GeliGasDatenabrufCommand::ReceiveAnfrage {
            pid: pid(17103),
            sender: sender.clone(),
            receiver: nb_mp_id(),
            message_ref: msg("ORDERS-DATA"),
        },
        RunOptions::system(),
    )
    .await
    .expect("anfrage");

    let state = p.state().await.expect("state");
    match &state {
        GeliGasDatenabrufState::AnfrageGesendet {
            pid: state_pid,
            sender: state_sender,
            ..
        } => {
            assert_eq!(*state_pid, pid(17103), "PID preserved");
            assert_eq!(*state_sender, sender, "sender preserved");
        }
        other => panic!("unexpected state: {other:?}"),
    }
}

/// Deadline fires on Abgelehnt state — already terminal, stays Abgelehnt.
#[tokio::test]
async fn timeout_on_already_abgelehnt_is_idempotent() {
    let p = make_process();

    p.run(issued_order(17103), RunOptions::system())
        .await
        .expect("anfrage");

    p.run(
        GeliGasDatenabrufCommand::ReceiveAblehnung {
            pid: pid(19103),
            sender: nb_mp_id(),
            message_ref: msg("ORDRSP-19103-002"),
        },
        RunOptions::system(),
    )
    .await
    .expect("reject");

    // Fire deadline on already-Abgelehnt process
    p.run(
        GeliGasDatenabrufCommand::TimeoutExpired {
            deadline_id: DeadlineId::new(),
            label: Box::from(mako_geli_gas::datenabruf::ANTWORT_WINDOW_LABEL),
        },
        RunOptions::system(),
    )
    .await
    .expect("TimeoutExpired on Abgelehnt must not fail");

    let state = p.state().await.expect("state");
    assert!(
        matches!(state, GeliGasDatenabrufState::Abgelehnt),
        "Abgelehnt must be preserved when deadline fires after rejection, got: {state:?}",
    );
}

/// Workflow name constant is correct.
#[test]
fn workflow_name_is_geli_gas_datenabruf() {
    assert_eq!(GELI_GAS_DATENABRUF_WORKFLOW_NAME, "geli-gas-datenabruf");
}
