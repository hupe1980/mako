//! Integration tests for GeLi Gas Sperrung / Entsperrung workflows.
//!
//! Covers both sides of the gas disconnection / reconnection process:
//!
//! - **`geli-gas-sperrung-lf`** — LF side: the LF sends a Sperrauftrag (ORDERS
//!   17115) or Entsperrauftrag (ORDERS 17117) and awaits the GNB's ORDRSP. The
//!   state machine is [`mako_engine::sperrung_lf`], which `mako-gpke` exercises
//!   step by step; the cases here hold what Gas decides — the Sparte its orders
//!   state, the Entscheidungsbäume a 21039 names, and its window label.
//! - **`geli-gas-sperrung-nb`** — GNB side: the GNB receives the Anweisung,
//!   asks the gMSB (ORDERS 17116) and reads its ORDRSP 19118/19119.
//!
//! # Regulatory basis
//!
//! BDEW-AWH Sperrprozesse Gas V1.0 (22.09.2022) Kap. 3.2–3.4. GeLi Gas 3.0
//! (BK7-24-01-009) contains no Sperrprozess.

use mako_engine::process::RunOptions;
use mako_engine::{
    event_store::InMemoryEventStore,
    ids::{DeadlineId, TenantId},
    payload::{RestorationHours, SupplierInstruction, SupplierOrderTiming},
    process::Process,
    types::{MaLo, MarktpartnerCode, MessageRef, Pruefidentifikator},
    version::WorkflowId,
    workflow::Workflow as _,
};
use mako_geli_gas::sperrung_lf::{SperrungLfCommand, SperrungLfState};
use mako_geli_gas::{
    GELI_GAS_SPERRUNG_NB_ANTWORT_WINDOW_LABEL, GasSperrungNbCommand, GasSperrungNbState,
    GeliGasSperrungLfWorkflow, GeliGasSperrungNbWorkflow,
};

// ── Helpers ────────────────────────────────────────────────────────────────────

fn lf_process() -> Process<GeliGasSperrungLfWorkflow, InMemoryEventStore> {
    Process::new(
        InMemoryEventStore::new(),
        TenantId::new(),
        WorkflowId::new("geli-gas-sperrung-lf", "FV2025-10-01"),
    )
}

fn nb_process() -> Process<GeliGasSperrungNbWorkflow, InMemoryEventStore> {
    Process::new(
        InMemoryEventStore::new(),
        TenantId::new(),
        WorkflowId::new("geli-gas-sperrung-nb", "FV2025-10-01"),
    )
}

fn lf_gnb() -> MarktpartnerCode {
    MarktpartnerCode::new("9900357000004")
}

fn malo() -> MaLo {
    MaLo::new("DE00123456789012345678901234567890")
}

fn msg(r: &str) -> MessageRef {
    MessageRef::new(r)
}

fn pid(n: u32) -> Pruefidentifikator {
    Pruefidentifikator::new(n).unwrap_or_else(|_| panic!("PID {n} must be valid"))
}

// ── LF-side tests ─────────────────────────────────────────────────────────────

fn initiate(timing: SupplierOrderTiming) -> SperrungLfCommand {
    SperrungLfCommand::InitiateSperrung {
        issued_at: time::macros::datetime!(2026-10-15 09:00 UTC),
        lf_mp_id: MarktpartnerCode::new("9870012345678"),
        instruction: SupplierInstruction {
            contact: serde_json::from_value(serde_json::json!({
                "name": "Supply desk",
                "channels": [{"qualifier": "EM", "address": "supply@example.org"}]
            }))
            .expect("contact"),
            timing,
        },
        nb_mp_id: lf_gnb(),
        location_id: malo(),
        message_ref: msg("LF-SPERR-001"),
    }
}

/// The order and its Stornierung state the Sparte Gas, which picks the sending
/// Marktrolle and the Entscheidungsbäume; the GNB's Bestätigung leaves the
/// order cancellable (AWH Kap. 3.4.1, S. 21).
#[tokio::test]
async fn lf_orders_and_cancellations_state_the_sparte_gas() {
    for (timing, code) in [
        (
            SupplierOrderTiming::EarliestStart(time::macros::datetime!(2026-11-02 08:00 UTC)),
            17115,
        ),
        (
            SupplierOrderTiming::Restore(RestorationHours::WorkingHours),
            17117,
        ),
    ] {
        let order =
            GeliGasSperrungLfWorkflow::handle(&SperrungLfState::default(), initiate(timing))
                .expect("order");
        let orders = &order.outbox[0].payload;
        assert_eq!(
            (&orders["pid"], &orders["sparte"]),
            (&code.into(), &"gas".into())
        );

        let p = lf_process();
        p.run(initiate(timing), RunOptions::system())
            .await
            .expect("order");
        p.run(
            SperrungLfCommand::ReceiveOrdrsp {
                pid: pid(19116),
                is_confirmed: true,
                message_ref: msg("GNB-ORDRSP-001"),
                sender: lf_gnb(),
                reason: None,
            },
            RunOptions::system(),
        )
        .await
        .expect("confirmed");
        let confirmed = p.state().await.expect("state");
        let storno = GeliGasSperrungLfWorkflow::handle(
            &confirmed,
            SperrungLfCommand::SendStornierung {
                message_ref: msg("LF-STORNO-001"),
            },
        )
        .expect("a confirmed order is still cancellable");
        let ordchg = &storno.outbox[0].payload;
        assert_eq!(
            (&ordchg["pid"], &ordchg["sparte"]),
            (&39000.into(), &"gas".into())
        );
    }
}

/// Each Sparte reads a 21039 out of its own trees: `E_1003`/`E_1002` and
/// `E_1005` for Gas (EBD 4.3 Kap. 18.2.4, 18.2.3 and 18.3.2).
#[test]
fn a_21039_is_read_out_of_the_trees_of_its_sparte() {
    use mako_engine::{sperrung_lf::ExecutionStatus, types::Sparte};
    let read = |sparte, qualifier, code, tree| {
        ExecutionStatus::from_sts(sparte, qualifier, "Z14", code, tree)
    };
    for (qualifier, code, gas, strom, order) in [
        ("Z37", "A07", "E_1003", "E_0472", 17115),
        ("Z38", "A01", "E_1005", "E_0499", 17117),
    ] {
        let executed = Some((order, ExecutionStatus::Executed));
        assert_eq!(read(Sparte::Gas, qualifier, code, gas), executed);
        assert_eq!(read(Sparte::Strom, qualifier, code, strom), executed);
        assert_eq!(read(Sparte::Gas, qualifier, code, strom), None);
        assert_eq!(read(Sparte::Strom, qualifier, code, gas), None);
    }
}

/// The GNB's answer window is Gas's own label; its lapse leaves the order
/// waiting for the GNB.
#[tokio::test]
async fn lf_timeout_is_a_frist_breach() {
    let p = lf_process();
    p.run(
        initiate(SupplierOrderTiming::Restore(RestorationHours::WorkingHours)),
        RunOptions::system(),
    )
    .await
    .expect("order");
    p.run(
        SperrungLfCommand::TimeoutExpired {
            deadline_id: DeadlineId::new(),
            label: Box::from(mako_geli_gas::sperrung_lf::ANTWORT_WINDOW_LABEL),
        },
        RunOptions::system(),
    )
    .await
    .expect("lapse");
    let state = p.state().await.expect("state");
    assert!(
        matches!(state, SperrungLfState::FristAbgelaufen { .. }) && !state.is_terminal(),
        "{state:?}"
    );
}

// ── GNB-side tests ────────────────────────────────────────────────────────────

fn receive_sperrung_cmd(validation_passed: bool) -> GasSperrungNbCommand {
    GasSperrungNbCommand::ReceiveSperrung {
        document_number: "ORD-1".into(),
        content_digest: "digest".into(),
        pid: pid(17115),
        sender: MarktpartnerCode::new("4012345000023"),
        receiver: lf_gnb(),
        location_id: malo(),
        document_date: "20250601".to_owned(),
        message_ref: msg("NB-RECV-001"),
        validation_passed,
        validation_errors: if validation_passed {
            vec![]
        } else {
            vec!["ORDERS segment BGM missing mandatory reference qualifier".to_owned()]
        },
    }
}

/// New → ValidationPassed: GNB receives a valid Sperrauftrag.
#[tokio::test]
async fn nb_receive_valid_sperrauftrag_validation_passed() {
    let p = nb_process();

    p.run(receive_sperrung_cmd(true), RunOptions::system())
        .await
        .expect("ReceiveSperrung (valid) must succeed from New");

    let state = p.state().await.expect("state");
    assert!(
        matches!(state, GasSperrungNbState::ValidationPassed(_)),
        "expected ValidationPassed, got: {state:?}",
    );
}

/// New → Rejected: GNB receives an invalid Sperrauftrag (validation failed).
#[tokio::test]
async fn nb_receive_invalid_sperrauftrag_transitions_to_rejected() {
    let p = nb_process();

    p.run(receive_sperrung_cmd(false), RunOptions::system())
        .await
        .expect("ReceiveSperrung (invalid) must not return Err — it emits Rejected event");

    let state = p.state().await.expect("state");
    assert!(
        matches!(state, GasSperrungNbState::Rejected { .. }),
        "expected Rejected after failed validation, got: {state:?}",
    );
    assert!(state.is_terminal(), "Rejected must be terminal");
}

/// Happy path: New → ValidationPassed → Ausgefuehrt.
#[tokio::test]
async fn nb_happy_path_ausgefuehrt() {
    let p = nb_process();

    p.run(receive_sperrung_cmd(true), RunOptions::system())
        .await
        .expect("receive");

    p.run(
        GasSperrungNbCommand::BestaetigueSperrung {
            durchgefuehrt: true,
            reason: None,
        },
        RunOptions::system(),
    )
    .await
    .expect("BestaetigueSperrung must succeed from ValidationPassed");

    let state = p.state().await.expect("state");
    assert!(
        matches!(state, GasSperrungNbState::Ausgefuehrt(_)),
        "expected Ausgefuehrt, got: {state:?}",
    );
    assert!(state.is_terminal(), "Ausgefuehrt must be terminal");
}

/// GNB-side: confirm with `durchgefuehrt = false` → Rejected (non-execution recorded as failure).
///
/// When the GNB cannot carry out the Sperrung, the process is rejected — not
/// considered executed. `Ausgefuehrt` only applies when `durchgefuehrt = true`.
#[tokio::test]
async fn nb_bestaetige_nicht_durchgefuehrt_transitions_to_rejected() {
    let p = nb_process();

    p.run(receive_sperrung_cmd(true), RunOptions::system())
        .await
        .expect("receive");

    p.run(
        GasSperrungNbCommand::BestaetigueSperrung {
            durchgefuehrt: false,
            reason: Some("Kundenanlage nicht zugänglich".to_owned()),
        },
        RunOptions::system(),
    )
    .await
    .expect("BestaetigueSperrung (nicht durchgeführt) must succeed");

    let state = p.state().await.expect("state");
    assert!(
        matches!(state, GasSperrungNbState::Rejected { .. }),
        "expected Rejected when durchgefuehrt=false, got: {state:?}",
    );
    assert!(state.is_terminal(), "Rejected must be terminal");
}

/// GNB-side: receive gMSB Bestätigung (ORDRSP 19118) is recorded.
#[tokio::test]
async fn nb_receive_msb_antwort_bestaetigung() {
    let p = nb_process();

    p.run(receive_sperrung_cmd(true), RunOptions::system())
        .await
        .expect("receive");

    p.run(
        GasSperrungNbCommand::ReceiveMsbAntwort {
            pid: pid(19118),
            is_confirmed: true,
            message_ref: msg("MSB-ORDRSP-001"),
        },
        RunOptions::system(),
    )
    .await
    .expect("ReceiveMsbAntwort (Bestätigung) must succeed from ValidationPassed");

    // After gMSB confirms, GNB must still explicitly BestaetigueSperrung
    let state = p.state().await.expect("state");
    assert!(
        !state.is_terminal(),
        "process must not be terminal after gMSB Bestätigung alone — GNB must confirm execution",
    );
}

/// GNB-side: Stornierung received from LF → Storniert.
#[tokio::test]
async fn nb_receive_stornierung_transitions_to_storniert() {
    let p = nb_process();

    p.run(receive_sperrung_cmd(true), RunOptions::system())
        .await
        .expect("receive");

    p.run(
        GasSperrungNbCommand::ReceiveStornierung {
            pid: pid(39000),
            sender: MarktpartnerCode::new("4012345000023"),
            message_ref: msg("LF-STORNO-NB-001"),
        },
        RunOptions::system(),
    )
    .await
    .expect("ReceiveStornierung must succeed from ValidationPassed");

    let state = p.state().await.expect("state");
    assert!(
        matches!(state, GasSperrungNbState::Storniert(_)),
        "expected Storniert, got: {state:?}",
    );
    assert!(state.is_terminal(), "Storniert must be terminal");
}

/// GNB-side: its own answer window lapses → `FristAbgelaufen`, a Frist breach
/// the operator sees; the Sperrauftrag is still owed its answer.
#[tokio::test]
async fn nb_timeout_is_a_frist_breach() {
    let p = nb_process();

    p.run(receive_sperrung_cmd(true), RunOptions::system())
        .await
        .expect("receive");

    let label = Box::from(GELI_GAS_SPERRUNG_NB_ANTWORT_WINDOW_LABEL);
    p.run(
        GasSperrungNbCommand::TimeoutExpired {
            deadline_id: DeadlineId::new(),
            label,
        },
        RunOptions::system(),
    )
    .await
    .expect("TimeoutExpired must succeed from active state");

    let state = p.state().await.expect("state");
    assert!(
        state.label() == "FristAbgelaufen" && !state.is_terminal(),
        "state after TimeoutExpired must be FristAbgelaufen, got: {state:?}",
    );
}

/// GNB-side: domain data is preserved through state transitions.
#[tokio::test]
async fn nb_domain_data_preserved_in_validation_passed() {
    let p = nb_process();

    let location = MaLo::new("DE00123456789012345678901234567890");
    let sender = MarktpartnerCode::new("4012345000023");

    p.run(
        GasSperrungNbCommand::ReceiveSperrung {
            document_number: "ORD-1".into(),
            content_digest: "digest".into(),
            pid: pid(17115),
            sender: sender.clone(),
            receiver: lf_gnb(),
            location_id: location.clone(),
            document_date: "20250601".to_owned(),
            message_ref: msg("NB-RECV-DATA"),
            validation_passed: true,
            validation_errors: vec![],
        },
        RunOptions::system(),
    )
    .await
    .expect("receive");

    let state = p.state().await.expect("state");
    let data = state
        .sperrung_data()
        .expect("ValidationPassed must have domain data");

    assert_eq!(data.location_id, location, "location_id preserved");
    assert_eq!(data.sender, sender, "sender preserved");
    assert_eq!(data.document_date, "20250601", "document_date preserved");
}

/// APERAK Frist constant: the GNB-side deadline label matches the 10-WT window.
#[test]
fn nb_antwort_window_label_is_correct() {
    assert!(
        GELI_GAS_SPERRUNG_NB_ANTWORT_WINDOW_LABEL.contains("geli-gas-sperrung-nb")
            && !GELI_GAS_SPERRUNG_NB_ANTWORT_WINDOW_LABEL.contains("10wt"),
        "the Gas Sperrung answer window is 1 Werktag on the Sparte-neutral 17115/17117 \
         row, not the 10 Werktage the old label advertised from a Festlegung that has \
         no Sperrprozess in it: {GELI_GAS_SPERRUNG_NB_ANTWORT_WINDOW_LABEL}",
    );
}
