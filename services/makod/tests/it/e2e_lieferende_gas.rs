//! End-to-end test: LFN Gas ↔ GNB Abmeldung NN Gas (PID 44004).
//!
//! A mock GNB (Gasnetzbetreiber) receives a UTILMD G 44004 from the LFN
//! (Gaslieferant) and dispatches a positive or negative APERAK response.
//!
//! # Protocol trace
//!
//! ```text
//!   LFN Gas ERP (wire fixture)                 GNB ERP (MockGnb)
//!   ──────────────────────────────────────────────────────────────
//!                        ──── UTILMD G 44004 ─►
//!                                               receive_utilmd(wire)
//!                                                 → adapter: ReceiveUtilmd
//!                                                 → state: ValidationPassed
//!                                               dispatch_aperak(positive=true)
//!                                                 → DispatchAperak
//!                                                 → state: AperakSent
//!                                               activate()
//!                                                 → Activate
//!                                                 → state: Active
//!   ──────────────────────────────────────────────────────────────
//! ```
//!
//! # APERAK outbox
//!
//! `DispatchAperak` enqueues exactly one `"Aperak"` [`OutboxMessage`] addressed
//! to the LFN Gas (the original UTILMD G sender).
//!
//! # Regulatory context
//!
//! - **PID 44004**: Abmeldung NN (LF → NB, GeLi Gas AHB G1.1)
//! - **APERAK Frist**: **10 Werktage** (BNetzA BK7 GeLi Gas 3.0, BK7-24-01-009)
//! - **Saturdays, Sundays and federal public holidays are not Werktage.**
//!   This is distinct from GPKE (a clock time on the 1. WT) and WiM (5 Werktage).
//! - The GNB state machine:
//!   `New → Initiated → ValidationPassed → AperakSent → Active` (positive)
//!   `New → Initiated → ValidationPassed → Rejected` (negative APERAK)

use mako_engine::process::RunOptions;
use std::any::Any;

use super::{ScenarioStore, replay::Process};
use edi_energy::{EdiEnergyMessage, Platform};
use mako_engine::{
    ids::TenantId,
    outbox::OutboxMessage,
    version::{FormatVersion, WorkflowId},
};
use mako_geli_gas::{
    GasSupplierChangeCommand, GasSupplierChangeState, GeliGasSupplierChangeWorkflow,
};
use makod::adapters::geli_gas_registry;

// ── Constants ─────────────────────────────────────────────────────────────────

const LFN_GAS_ID: &str = "4012345000023"; // Gaslieferant (sender of UTILMD G)
const GNB_ID: &str = "9900357000004"; // Gasnetzbetreiber (receiver)
const MALO_GAS_ID: &str = "52695662076"; // Marktlokations-ID (Gas)
const FV: &str = "FV2025-10-01";

// ── UTILMD G 44004 wire fixture ───────────────────────────────────────────────
//
// Minimal EDIFACT UTILMD G1.1 Anfrage Abmeldung NN Gas (PID 44004).
// Direction: LFN Gas (sender NAD+MS) → GNB (receiver NAD+MR).
//
// Source: GeLi Gas AHB G1.1 (BNetzA BK7), FV2025-10-01.
const UTILMD_44004_BYTES: &[u8] = b"\
UNB+UNOC:3+4012345000023:14+9900357000004:500+250115:0900+GAS-2025-002'\
UNH+MSG-002+UTILMD:D:11A:UN:G1.1'\
BGM+E03:::+00044004::+9'\
DTM+137:202501150900?+00:303'\
NAD+MS+4012345000023::293'\
NAD+MR+9900357000004::293'\
IDE+24+VORGANG-0001'\
LOC+Z16+52695662076'\
RFF+Z13:44004'\
UNT+9+MSG-002'\
UNZ+1+GAS-2025-002'";

// ── Mock GNB ERP backend ──────────────────────────────────────────────────────

/// Simulates the **Gasnetzbetreiber's ERP** receiving and processing a GeLi Gas
/// Lieferende request.
struct MockGnb<S: ScenarioStore> {
    process: Process<GeliGasSupplierChangeWorkflow, S>,
    platform: Platform,
    fv: FormatVersion,
}

impl<S: ScenarioStore> MockGnb<S> {
    async fn new() -> Self {
        Self {
            process: Process::new(
                S::fresh().await,
                TenantId::from_tenant(GNB_ID),
                WorkflowId::new("geli-gas-supplier-change", FV),
            ),
            platform: Platform::with_all_profiles(),
            fv: FormatVersion::new(FV),
        }
    }

    /// ERP notification: receive LFN Gas UTILMD G 44004 wire bytes, adapt, and execute.
    ///
    /// AHB validation is forced to `true` — the hand-crafted fixture does not
    /// satisfy all G1.1 profile rules; AHB conformance is tested separately in
    /// `crates/edi-energy/tests/`.
    async fn receive_utilmd(&self, wire: &[u8]) {
        let raw = self
            .platform
            .parse(wire)
            .expect("GNB: parse LFN Gas UTILMD G wire");

        let unh_ref = raw.message_ref().to_owned();

        let cmd = geli_gas_registry(super::replay::RECEIVED_AT)
            .dispatch(&raw as &dyn Any, &self.fv)
            .expect("GNB: adapt UTILMD G 44004 to GasSupplierChangeCommand");

        let cmd = match cmd {
            GasSupplierChangeCommand::ReceiveUtilmd {
                pid,
                sender,
                receiver,
                malo_id,
                document_date,
                message_ref,
                bilanzierungsmethode: None,
                fallgruppe: None,
                gasqualitaet: None,
                ..
            } => {
                assert_eq!(pid.as_u32(), 44004, "adapter must extract PID 44004");
                assert_eq!(sender.as_str(), LFN_GAS_ID, "sender GLN must match NAD+MS");
                assert_eq!(receiver.as_str(), GNB_ID, "receiver GLN must match NAD+MR");
                assert_eq!(malo_id.as_str(), MALO_GAS_ID, "MaLo must match IDE+24");
                assert_eq!(
                    message_ref.as_str(),
                    unh_ref.as_str(),
                    "message_ref must preserve UNH ref"
                );
                GasSupplierChangeCommand::ReceiveUtilmd {
                    pid,
                    sender,
                    receiver,
                    malo_id,
                    document_date,
                    process_date: String::new(),
                    vorgang: Default::default(),
                    message_ref,
                    bilanzierungsmethode: None,
                    fallgruppe: None,
                    gasqualitaet: None,
                    validation_passed: true,
                    validation_errors: vec![],
                    received_at: super::replay::RECEIVED_AT,
                }
            }
            _ => panic!("expected GasSupplierChangeCommand::ReceiveUtilmd"),
        };

        self.process
            .run(cmd, RunOptions::system())
            .await
            .expect("GNB: execute ReceiveUtilmd 44004");
    }

    /// ERP action: send Antwort (positive or negative) for the received Lieferende.
    async fn dispatch_aperak(&self, positive: bool, reason: Option<&str>) -> Vec<OutboxMessage> {
        let (_, outbox) = self
            .process
            .run(
                GasSupplierChangeCommand::SendAntwort {
                    bilanzierungsbeginn: None,
                    beendigung: None,
                    accepted: positive,
                    antwort_code: if positive { "E15" } else { "E17" }.to_owned(),
                    antwort_ebd: None,
                    bemerkung: reason.map(str::to_owned),
                    obligations: vec![],
                    displacements: None,
                    stammdaten: mako_engine::payload::Stammdaten::default(),
                    termin: None,
                    kuendigungsangaben: mako_engine::lf_vorgang::Kuendigungsangaben::default(),
                    ablehnung: mako_geli_gas::lieferbeginn::AnmeldungAblehnung::default(),
                },
                RunOptions::system(),
            )
            .await
            .map(|ran| (ran.events, ran.outbox))
            .expect("GNB: execute SendAntwort");
        outbox
    }

    async fn state(&self) -> GasSupplierChangeState {
        self.process.state().await.unwrap()
    }
}

// ── Tests ─────────────────────────────────────────────────────────────────────

store_scenario!(e2e_lieferende_gas_positive_aperak);
/// GeLi Gas Lieferende — positive Antwort path (PID 44004 → AntwortGesendet → Completed).
///
/// The GNB receives a 44004 Anfrage Lieferende, validates it, sends a positive
/// Antwort (44005 Bestätigung), and the workflow completes.
///
/// BNetzA BK7 GeLi Gas: Antwort must be sent within **10 Werktage**.
/// Saturdays, Sundays and federal holidays are not Werktage.
async fn e2e_lieferende_gas_positive_aperak<S: ScenarioStore>() {
    let gnb = MockGnb::<S>::new().await;

    gnb.receive_utilmd(UTILMD_44004_BYTES).await;
    assert!(
        matches!(
            gnb.state().await,
            GasSupplierChangeState::ValidationPassed(_)
        ),
        "GNB must be ValidationPassed after ReceiveUtilmd 44004"
    );

    let aperak_outbox = gnb.dispatch_aperak(true, None).await;
    assert_eq!(
        aperak_outbox
            .iter()
            .map(|o| o.message_type.as_ref())
            .collect::<Vec<_>>(),
        ["UTILMD", "ProcessCompleted"],
        "the answer enqueues its UTILMD and the completion the GNB's marktd moves the supplier on"
    );
    let aperak = &aperak_outbox[0];
    assert_eq!(aperak.message_type.as_ref(), "UTILMD");
    assert_eq!(
        aperak.recipient.as_ref(),
        LFN_GAS_ID,
        "Antwort must be addressed to LFN Gas sender"
    );
    let payload = aperak
        .payload
        .as_object()
        .expect("UTILMD answer payload must be a JSON object");
    assert_eq!(
        payload["pid"].as_u64().unwrap(),
        44005_u64,
        "the Bestätigung of the 44004 is the 44005"
    );
    assert_eq!(payload["malo"].as_str().unwrap(), MALO_GAS_ID);

    assert!(
        matches!(
            gnb.state().await,
            GasSupplierChangeState::AntwortGesendet { .. }
        ),
        "GNB must be AntwortGesendet after positive SendAntwort"
    );

    // Lieferende Gas ends after Antwort is sent — no Activate step.
    let final_state = gnb.state().await;
    assert!(
        matches!(final_state, GasSupplierChangeState::AntwortGesendet { .. }),
        "GNB must stay in AntwortGesendet (terminal for LieferendeGas); got: {final_state:?}"
    );
    if let GasSupplierChangeState::AntwortGesendet { data, .. } = final_state {
        assert_eq!(
            data.pruefidentifikator.as_u32(),
            44004,
            "persisted data must carry PID 44004"
        );
        assert_eq!(data.sender.as_str(), LFN_GAS_ID);
        assert_eq!(data.receiver.as_str(), GNB_ID);
        assert_eq!(data.malo_id.as_str(), MALO_GAS_ID);
    }
}

store_scenario!(e2e_lieferende_gas_negative_aperak);
/// GeLi Gas Lieferende — negative APERAK path (PID 44004 → Rejected).
///
/// The GNB rejects the Lieferende request (e.g. Marktlokation unknown).
/// A negative APERAK outbox entry is enqueued and the workflow reaches Rejected.
async fn e2e_lieferende_gas_negative_aperak<S: ScenarioStore>() {
    let gnb = MockGnb::<S>::new().await;

    gnb.receive_utilmd(UTILMD_44004_BYTES).await;
    assert!(
        matches!(
            gnb.state().await,
            GasSupplierChangeState::ValidationPassed(_)
        ),
        "GNB must be ValidationPassed after ReceiveUtilmd 44004"
    );

    let aperak_outbox = gnb
        .dispatch_aperak(
            false,
            Some("Marktlokation nicht im Netzgebiet des GNB registriert"),
        )
        .await;
    assert_eq!(
        aperak_outbox
            .iter()
            .map(|o| o.message_type.as_ref())
            .collect::<Vec<_>>(),
        ["UTILMD", "ProcessCompleted"],
        "the answer enqueues its UTILMD and the completion the GNB's marktd moves the supplier on"
    );
    let aperak = &aperak_outbox[0];
    assert_eq!(aperak.message_type.as_ref(), "UTILMD");
    assert_eq!(aperak.recipient.as_ref(), LFN_GAS_ID);
    let payload = aperak
        .payload
        .as_object()
        .expect("UTILMD answer payload must be a JSON object");
    assert_eq!(payload["pid"].as_u64().unwrap(), 44006, "the Ablehnung PID");
    assert!(
        payload["bemerkung"]
            .as_str()
            .unwrap()
            .contains("Marktlokation"),
        "outbox payload must include rejection reason"
    );

    let final_state = gnb.state().await;
    assert!(
        matches!(final_state, GasSupplierChangeState::Rejected { .. }),
        "GNB must be Rejected after negative DispatchAperak; got: {final_state:?}"
    );
}

store_scenario!(e2e_lieferende_gas_ahb_validation_failure);
/// GeLi Gas Lieferende — AHB validation failure (PID 44004 → immediate Rejected).
///
/// If the received UTILMD G 44004 fails AHB validation, the workflow transitions
/// to `Rejected` immediately after `ReceiveUtilmd`, without a `DispatchAperak`.
async fn e2e_lieferende_gas_ahb_validation_failure<S: ScenarioStore>() {
    let gnb = MockGnb::<S>::new().await;

    gnb.process
        .run(
            GasSupplierChangeCommand::ReceiveUtilmd {
                pid: mako_engine::types::Pruefidentifikator::new(44004).unwrap(),
                sender: mako_engine::types::MarktpartnerCode::new(LFN_GAS_ID),
                receiver: mako_engine::types::MarktpartnerCode::new(GNB_ID),
                malo_id: mako_engine::types::MaLo::new(MALO_GAS_ID),
                document_date: "2025-01-15".to_owned(),
                process_date: String::new(),
                vorgang: Default::default(),
                message_ref: mako_engine::types::MessageRef::new("MSG-GAS-003"),
                bilanzierungsmethode: None,
                fallgruppe: None,
                gasqualitaet: None,
                validation_passed: false,
                validation_errors: vec![
                    "UTILMD G segment IDE missing mandatory Z18 Marktlokation reference".to_owned(),
                ],
                received_at: super::replay::RECEIVED_AT,
            },
            RunOptions::system(),
        )
        .await
        .expect("ReceiveUtilmd with invalid message must not panic");

    let final_state = gnb.state().await;
    assert!(
        matches!(final_state, GasSupplierChangeState::Rejected { .. }),
        "invalid UTILMD G 44004 must reach Rejected without DispatchAperak; got: {final_state:?}"
    );
}
