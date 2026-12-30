//! The LF side of the Sperrprozess Gas (`geli-gas-sperrung-lf`): the LF sends a
//! Sperrauftrag (ORDERS 17115) or Entsperrauftrag (ORDERS 17117) and awaits the
//! GNB's ORDRSP. The state machine is [`mako_engine::sperrung_lf`], which
//! `mako-gpke` exercises step by step; the cases here hold what Gas decides — the
//! Sparte its orders state, the Entscheidungsbäume a 21039 names, and its window
//! label. The GNB side is tested in `sperrung_nb`.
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
use mako_geli_gas::GeliGasSperrungLfWorkflow;
use mako_geli_gas::sperrung_lf::{SperrungLfCommand, SperrungLfState};

// ── Helpers ────────────────────────────────────────────────────────────────────

fn lf_process() -> Process<GeliGasSperrungLfWorkflow, InMemoryEventStore> {
    Process::new(
        InMemoryEventStore::new(),
        TenantId::new(),
        WorkflowId::new("geli-gas-sperrung-lf", "FV2025-10-01"),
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
