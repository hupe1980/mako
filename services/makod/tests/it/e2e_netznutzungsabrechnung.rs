//! End-to-end test: GPKE Netznutzungsabrechnung / Mehr-Mindermengen —
//! INVOIC-based billing (PIDs 31001, 31002, 31005; workflow registers
//! 31001/31002/31005/31006).
//!
//! Models the NB (Netzbetreiber) side of the GPKE billing workflow.  The NB
//! processes an outbound INVOIC addressed to the supplier (LF) and tracks
//! whether the billing was settled, disputed, or timed out.
//!
//! **Note**: PID 31004 ("Stornorechnung") is a Sparte-neutral, cross-process
//! universal Storno (INVOIC AHB Kap. 3.1.2) — not a GPKE-specific billing PID. It is
//! checked generically by `invoicd`, so it is not registered by this workflow.
//! **Note**: PID 31009 ("MSB-Rechnung") is registered by `mako-wim`'s
//! `wim-invoic` workflow, not here — see `crates/mako-wim/src/invoic.rs`.
//!
//! # Regulatory basis
//!
//! - **APERAK AHB 1.1 Kap. 2.4.1** — 45 Minuten for UTILMD/ORDERS;
//!   the INVOIC answer itself is owed zum Zahlungsziel (`SG8 DTM+265`)
//! - **INVOIC AHB 1.0 / MIG 2.8e** — German energy-market invoice format
//! - **PIDs 31001/31002** — Abschlagsrechnung / NN-Rechnung (Netznutzungsabrechnung)
//! - **PIDs 31005–31008** — Mehr-/Mindermengen billing variants
//! - **PID 31009** — MSB-Rechnung (GPKE Teil 3, NB/MSB settlement)
//! - **PID 31004** — Stornorechnung (Sparte-neutral universal Storno — not GPKE-specific)
//!
//! # Lifecycle trace (settle — happy path)
//!
//! ```text
//!   NB (this workflow)                LF ERP
//!   ─────────────────────────────────────────────────────────────────
//!   receive_invoic(31001, valid)
//!     state: ValidationPassed
//!   settle_invoice()                 ──────────→ (CONTRL / ACK dispatched)
//!     state: Settled
//!   ─────────────────────────────────────────────────────────────────
//! ```
//!
//! # Lifecycle trace (dispute path)
//!
//! ```text
//!   NB (this workflow)                LF ERP
//!   ─────────────────────────────────────────────────────────────────
//!   receive_invoic(31002, valid)
//!     state: ValidationPassed
//!   dispute_invoice("reason")        ──────────→ (APERAK disputed dispatched)
//!     state: Disputed
//!   ─────────────────────────────────────────────────────────────────
//! ```

use super::{ScenarioStore, replay::Process};
use mako_engine::process::RunOptions;
use mako_engine::{
    ids::{DeadlineId, TenantId},
    types::{MarktpartnerCode, MessageRef, Pruefidentifikator},
    version::WorkflowId,
};
use mako_gpke::{ABRECHNUNG_WINDOW_LABEL, GPKE_INVOIC_PIDS, GpkeAbrechnungWorkflow};
use mako_invoic::{InvoicCommand, InvoicState};

// ── Constants ─────────────────────────────────────────────────────────────────

const NB_ID: &str = "9900357000004"; // Netzbetreiber GLN (sender of INVOIC)
const LF_ID: &str = "4012345000023"; // Lieferant GLN (recipient)
const FV: &str = "FV2025-10-01";

// ── Mock NB backend ───────────────────────────────────────────────────────────

/// Simulates the **NB's** billing workflow tracking an outbound INVOIC.
///
/// The NB dispatches an INVOIC to the LF and waits for the LF's
/// acknowledgement (CONTRL). This workflow records the outcome — settled
/// (positive CONTRL), disputed (negative CONTRL / APERAK), or timed out.
struct MockNb<S: ScenarioStore> {
    process: Process<GpkeAbrechnungWorkflow, S>,
}

impl<S: ScenarioStore> MockNb<S> {
    async fn new() -> Self {
        Self {
            process: Process::new(
                S::fresh().await,
                TenantId::from_tenant(NB_ID),
                WorkflowId::new("gpke-abrechnung", FV),
            ),
        }
    }

    /// Record an inbound INVOIC (or outbound billing event) on the NB side.
    ///
    /// `validation_passed = true` → `ValidationPassed`
    /// `validation_passed = false` → `Rejected`
    async fn receive_invoic(&self, pid: u32, invoice_ref: &str, validation_passed: bool) {
        let errors = if validation_passed {
            vec![]
        } else {
            vec!["profile rule Z01 violated: missing LIN segment".to_owned()]
        };
        self.process
            .run(
                InvoicCommand::ReceiveInvoic {
                    second_answer_due: None,
                    pid: Pruefidentifikator::new(pid).unwrap(),
                    sender: MarktpartnerCode::new(NB_ID),
                    recipient: MarktpartnerCode::new(LF_ID),
                    invoice_ref: MessageRef::new(invoice_ref),
                    document_date: "2025-01-15".to_owned(),
                    validation_passed,
                    validation_errors: errors,
                    rechnung: None,
                    bestellung_ref: None,
                    rechnungstyp: None,
                },
                RunOptions::system(),
            )
            .await
            .expect("ReceiveInvoic");
    }

    /// NB settles the invoice (positive CONTRL received from LF).
    async fn settle_invoice(&self) {
        self.process
            .run(
                InvoicCommand::SettleInvoice {
                    message_ref: mako_engine::types::MessageRef::new("REMADV-OK"),
                },
                RunOptions::system(),
            )
            .await
            .expect("SettleInvoice");
    }

    /// NB disputes the invoice (negative CONTRL / APERAK from LF).
    async fn dispute_invoice(&self, reason: &str) {
        self.process
            .run(
                InvoicCommand::DisputeInvoice {
                    message_ref: mako_engine::types::MessageRef::new("REMADV-NOK"),
                    reason: reason.to_owned(),
                    antwort: Some(mako_invoic::RemadvAntwort {
                        ebd: "E_0406".to_owned(),
                        befunde: vec![mako_invoic::RemadvBefund {
                            code: "A70".to_owned(),
                            ebene: "summe".to_owned(),
                            positionsnummer: None,
                            detail: None,
                        }],
                        remadv_pid: 33_003,
                    }),
                },
                RunOptions::system(),
            )
            .await
            .expect("DisputeInvoice");
    }

    async fn state(&self) -> InvoicState {
        self.process.state().await.unwrap()
    }
}

// ── Tests ─────────────────────────────────────────────────────────────────────

store_scenario!(e2e_gpke_abrechnung_31001_settle);
/// GPKE Abrechnung — happy path: Abschlagsrechnung (PID 31001) received and
/// settled.
///
/// Lifecycle: New → ValidationPassed → Settled.
async fn e2e_gpke_abrechnung_31001_settle<S: ScenarioStore>() {
    let nb = MockNb::<S>::new().await;

    nb.receive_invoic(31001, "INVOIC-AB-2025-001", true).await;

    let state = nb.state().await;
    match &state {
        InvoicState::ValidationPassed(d) => {
            assert_eq!(d.pruefidentifikator.as_u32(), 31001);
            assert_eq!(d.sender.as_str(), NB_ID);
            assert_eq!(d.recipient.as_str(), LF_ID);
            assert_eq!(d.invoice_ref.as_str(), "INVOIC-AB-2025-001");
            assert_eq!(d.document_date, "2025-01-15");
        }
        _ => panic!("expected ValidationPassed; got: {state:?}"),
    }

    nb.settle_invoice().await;

    let state = nb.state().await;
    match state {
        InvoicState::Settled(d) => {
            assert_eq!(d.pruefidentifikator.as_u32(), 31001);
            assert_eq!(d.sender.as_str(), NB_ID);
            assert_eq!(d.recipient.as_str(), LF_ID);
        }
        _ => panic!("expected Settled; got: {state:?}"),
    }
}

store_scenario!(e2e_gpke_abrechnung_31002_settle);
/// GPKE Abrechnung — happy path: NN-Rechnung (PID 31002) received and settled.
///
/// PID 31002 is the annual Netznutzungsabrechnung (network-use invoice).
async fn e2e_gpke_abrechnung_31002_settle<S: ScenarioStore>() {
    let nb = MockNb::<S>::new().await;

    nb.receive_invoic(31002, "INVOIC-NN-2025-001", true).await;

    let state = nb.state().await;
    assert!(
        matches!(state, InvoicState::ValidationPassed(ref d) if d.pruefidentifikator.as_u32() == 31002),
        "expected ValidationPassed(31002); got: {state:?}"
    );

    nb.settle_invoice().await;

    assert!(
        matches!(nb.state().await, InvoicState::Settled(_)),
        "must be Settled"
    );
}

store_scenario!(e2e_gpke_abrechnung_31005_mmm_settle);
/// GPKE Abrechnung — happy path: MMM-Rechnung (PID 31005).
///
/// PID 31005 covers Mehr-/Mindermengensaldo billing.  The state machine is
/// identical to 31001/31002 — only the PID embedded in the process differs.
async fn e2e_gpke_abrechnung_31005_mmm_settle<S: ScenarioStore>() {
    let nb = MockNb::<S>::new().await;

    nb.receive_invoic(31005, "INVOIC-MMM-2025-001", true).await;

    let state = nb.state().await;
    assert!(
        matches!(state, InvoicState::ValidationPassed(ref d) if d.pruefidentifikator.as_u32() == 31005),
        "expected ValidationPassed(31005); got: {state:?}"
    );

    nb.settle_invoice().await;

    assert!(matches!(nb.state().await, InvoicState::Settled(_)));
}

store_scenario!(e2e_gpke_abrechnung_all_pids_accepted);
/// GPKE Abrechnung — all active INVOIC PIDs are accepted by the workflow.
///
/// Validates that `GPKE_INVOIC_PIDS` = {31001, 31002, 31005, 31006, 31007,
/// 31008, 31009} all produce `ValidationPassed` (no PID-guard rejections).
/// PID 31004 is excluded here — it is the Sparte-neutral universal Storno
/// (INVOIC AHB Kap. 3.1.2), checked generically by `invoicd`, not a GPKE billing PID.
async fn e2e_gpke_abrechnung_all_pids_accepted<S: ScenarioStore>() {
    for &pid in GPKE_INVOIC_PIDS {
        let nb = MockNb::<S>::new().await;
        nb.receive_invoic(pid, &format!("INVOIC-{pid}-2025"), true)
            .await;

        let state = nb.state().await;
        assert!(
            matches!(state, InvoicState::ValidationPassed(ref d) if d.pruefidentifikator.as_u32() == pid),
            "PID {pid}: expected ValidationPassed; got: {state:?}"
        );
    }
}

store_scenario!(e2e_gpke_abrechnung_dispute);
/// GPKE Abrechnung — dispute path: NN-Rechnung (PID 31002) received and
/// disputed.
///
/// The LF raises a billing dispute (APERAK / negative CONTRL).  State
/// transitions: New → ValidationPassed → Disputed.
async fn e2e_gpke_abrechnung_dispute<S: ScenarioStore>() {
    let nb = MockNb::<S>::new().await;

    nb.receive_invoic(31002, "INVOIC-NN-DISPUTE-001", true)
        .await;

    nb.dispute_invoice("Messstellenkosten für DE0001000001234567890 weichen um 18 % ab")
        .await;

    let state = nb.state().await;
    match &state {
        InvoicState::Disputed { data, reason } => {
            assert_eq!(data.pruefidentifikator.as_u32(), 31002);
            assert!(
                reason.contains("DE0001000001234567890"),
                "dispute reason must be preserved verbatim; got: {reason:?}"
            );
        }
        _ => panic!("expected Disputed; got: {state:?}"),
    }
}

store_scenario!(e2e_gpke_abrechnung_validation_failure_rejected);
/// GPKE Abrechnung — validation failure: INVOIC with profile errors is rejected
/// immediately without requiring an ERP action.
///
/// `validation_passed = false` → `Rejected` (no `SettleInvoice` needed).
/// This models the case where the incoming INVOIC fails AHB profile validation.
async fn e2e_gpke_abrechnung_validation_failure_rejected<S: ScenarioStore>() {
    let nb = MockNb::<S>::new().await;

    nb.receive_invoic(31001, "INVOIC-INVALID-001", false).await;

    let state = nb.state().await;
    match &state {
        InvoicState::Rejected { reason } => {
            assert!(
                reason.contains("Z01"),
                "rejection reason must carry validation error details; got: {reason:?}"
            );
        }
        _ => panic!("expected Rejected after validation failure; got: {state:?}"),
    }
}

store_scenario!(e2e_gpke_abrechnung_invalid_pid_rejected);
/// GPKE Abrechnung — guard: non-GPKE PID rejected before any event.
///
/// PID 31003 (WiM-Rechnung) does not belong to this workflow and must return
/// a `WorkflowError` without emitting events.  State must remain `New`.
async fn e2e_gpke_abrechnung_invalid_pid_rejected<S: ScenarioStore>() {
    let nb = MockNb::<S>::new().await;

    let result = nb
        .process
        .run(
            InvoicCommand::ReceiveInvoic {
                second_answer_due: None,
                pid: Pruefidentifikator::new(31003).unwrap(),
                sender: MarktpartnerCode::new(NB_ID),
                recipient: MarktpartnerCode::new(LF_ID),
                invoice_ref: MessageRef::new("INVOIC-WRONG-PID"),
                document_date: "2025-01-15".to_owned(),
                validation_passed: true,
                validation_errors: vec![],
                rechnung: None,
                bestellung_ref: None,
                rechnungstyp: None,
            },
            RunOptions::system(),
        )
        .await;

    assert!(
        result.is_err(),
        "PID 31003 (WiM-Rechnung) must be rejected by GpkeAbrechnungWorkflow"
    );
    let state = nb.state().await;
    assert!(
        matches!(state, InvoicState::New),
        "state must remain New after rejected PID; got: {state:?}"
    );
}

store_scenario!(e2e_gpke_abrechnung_duplicate_receive_rejected);
/// GPKE Abrechnung — guard: `ReceiveInvoic` on a non-New process is rejected.
///
/// Ensures idempotency is enforced: a second INVOIC for the same process must
/// return an error and leave state unchanged.
async fn e2e_gpke_abrechnung_duplicate_receive_rejected<S: ScenarioStore>() {
    let nb = MockNb::<S>::new().await;

    nb.receive_invoic(31001, "INVOIC-DUP-001", true).await;
    assert!(matches!(nb.state().await, InvoicState::ValidationPassed(_)));

    let result = nb
        .process
        .run(
            InvoicCommand::ReceiveInvoic {
                second_answer_due: None,
                pid: Pruefidentifikator::new(31001).unwrap(),
                sender: MarktpartnerCode::new(NB_ID),
                recipient: MarktpartnerCode::new(LF_ID),
                invoice_ref: MessageRef::new("INVOIC-DUP-002"),
                document_date: "2025-01-15".to_owned(),
                validation_passed: true,
                validation_errors: vec![],
                rechnung: None,
                bestellung_ref: None,
                rechnungstyp: None,
            },
            RunOptions::system(),
        )
        .await;

    assert!(
        result.is_err(),
        "ReceiveInvoic on non-New state must return error"
    );
    // State must remain ValidationPassed — the second receive must be idempotent
    assert!(
        matches!(nb.state().await, InvoicState::ValidationPassed(_)),
        "state must remain ValidationPassed after duplicate receive"
    );
}

store_scenario!(e2e_gpke_abrechnung_timeout_is_a_frist_breach);
/// GPKE Abrechnung — deadline: the settlement window expires.
///
/// If neither `SettleInvoice` nor `DisputeInvoice` is dispatched within the
/// window, the deadline fires and the process records `FristAbgelaufen`: no
/// Festlegung gives the payer's silence an outcome, so the invoice still
/// awaits its REMADV.
async fn e2e_gpke_abrechnung_timeout_is_a_frist_breach<S: ScenarioStore>() {
    let nb = MockNb::<S>::new().await;

    nb.receive_invoic(31001, "INVOIC-TIMEOUT-001", true).await;

    let deadline_id = DeadlineId::new();
    nb.process
        .run(
            InvoicCommand::TimeoutExpired {
                deadline_id,
                label: ABRECHNUNG_WINDOW_LABEL.into(),
            },
            RunOptions::system(),
        )
        .await
        .expect("TimeoutExpired must be accepted from ValidationPassed");

    let state = nb.state().await;
    match &state {
        InvoicState::FristAbgelaufen { label, .. } => {
            assert_eq!(
                label, ABRECHNUNG_WINDOW_LABEL,
                "the lapse must name the deadline label"
            );
        }
        _ => panic!("expected FristAbgelaufen after timeout; got: {state:?}"),
    }
}

store_scenario!(e2e_gpke_abrechnung_late_timeout_absorbed_on_settled);
/// GPKE Abrechnung — late deadline absorbed on Settled process.
///
/// A late-firing deadline on an already-Settled process must be a no-op:
/// the event is absorbed and the state remains `Settled`.
async fn e2e_gpke_abrechnung_late_timeout_absorbed_on_settled<S: ScenarioStore>() {
    let nb = MockNb::<S>::new().await;

    nb.receive_invoic(31001, "INVOIC-LATE-001", true).await;
    nb.settle_invoice().await;
    assert!(matches!(nb.state().await, InvoicState::Settled(_)));

    let deadline_id = DeadlineId::new();
    nb.process
        .run(
            InvoicCommand::TimeoutExpired {
                deadline_id,
                label: ABRECHNUNG_WINDOW_LABEL.into(),
            },
            RunOptions::system(),
        )
        .await
        .expect("TimeoutExpired on Settled must be absorbed without error");

    assert!(
        matches!(nb.state().await, InvoicState::Settled(_)),
        "state must remain Settled after late timeout"
    );
}

store_scenario!(e2e_gpke_abrechnung_late_timeout_absorbed_on_disputed);
/// GPKE Abrechnung — late deadline absorbed on Disputed process.
///
/// Same absorption guarantee as the Settled case — terminals are immune.
async fn e2e_gpke_abrechnung_late_timeout_absorbed_on_disputed<S: ScenarioStore>() {
    let nb = MockNb::<S>::new().await;

    nb.receive_invoic(31002, "INVOIC-DISP-LATE-001", true).await;
    nb.dispute_invoice("Rechnungsbetrag nicht nachvollziehbar")
        .await;
    assert!(matches!(nb.state().await, InvoicState::Disputed { .. }));

    let deadline_id = DeadlineId::new();
    nb.process
        .run(
            InvoicCommand::TimeoutExpired {
                deadline_id,
                label: ABRECHNUNG_WINDOW_LABEL.into(),
            },
            RunOptions::system(),
        )
        .await
        .expect("TimeoutExpired on Disputed must be absorbed without error");

    assert!(
        matches!(nb.state().await, InvoicState::Disputed { .. }),
        "state must remain Disputed after late timeout"
    );
}
