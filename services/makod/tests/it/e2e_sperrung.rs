//! The NB receives the LF's 17115 under the binding ORDERS profile.

use super::{ScenarioStore, replay::Process};
use edi_energy::EdiEnergyMessage as _;
use mako_engine::{
    ids::TenantId,
    process::RunOptions,
    version::{FormatVersion, WorkflowId},
};
use mako_gpke::{GpkeSperrungWorkflow, SperrungCommand, SperrungState, sperrung::FieldOutcome};
use makod::adapters::gpke_sperrung_registry;

const NB: &str = "9900357000004";
const LF: &str = "4012345000023";
const MALO: &str = "41373559241";
const FV: &str = "FV2026-10-01";

fn wire() -> String {
    super::support::profile_wire(edi_energy::MessageType::Orders, 17115, LF, NB)
}

async fn receive<S: ScenarioStore>(wire: &str) -> Process<GpkeSperrungWorkflow, S> {
    let order = edi_energy::parse(wire.as_bytes()).unwrap();
    let command = gpke_sperrung_registry()
        .dispatch(&order, &FormatVersion::new(FV))
        .unwrap();
    let SperrungCommand::ReceiveSperrung {
        sender,
        receiver,
        message_ref,
        ..
    } = &command
    else {
        panic!("expected a supplier order")
    };
    assert_eq!(sender.as_str(), LF);
    assert_eq!(receiver.as_str(), NB);
    assert_eq!(message_ref.as_str(), order.message_ref());
    let process = Process::new(
        S::fresh().await,
        TenantId::from_tenant("stadtwerk"),
        WorkflowId::new("gpke-sperrung", FV),
    );
    process.run(command, RunOptions::system()).await.unwrap();
    process
}

store_scenario!(e2e_sperrung_execution_success);
async fn e2e_sperrung_execution_success<S: ScenarioStore>() {
    let process = receive::<S>(&wire()).await;
    assert!(matches!(
        process.state().await.unwrap(),
        SperrungState::ValidationPassed(_)
    ));
    let outcome = FieldOutcome::Executed {
        completed_at: time::macros::datetime!(2026-10-02 12:00 UTC),
        code: "A07".into(),
        note: None,
    };
    process
        .run(
            SperrungCommand::RecordFieldOutcome { outcome },
            RunOptions::system(),
        )
        .await
        .unwrap();
    let SperrungState::Ausgefuehrt(order) = process.state().await.unwrap() else {
        panic!("expected executed order")
    };
    assert_eq!(order.location_id.as_str(), MALO);
    assert_eq!(order.sender.as_str(), LF);
    assert_eq!(order.pruefidentifikator.as_u32(), 17115);
}

store_scenario!(e2e_sperrung_execution_failure);
async fn e2e_sperrung_execution_failure<S: ScenarioStore>() {
    let process = receive::<S>(&wire()).await;
    let outcome = FieldOutcome::Failed {
        code: "A01".into(),
        reason: "Meter inaccessible".into(),
    };
    process
        .run(
            SperrungCommand::RecordFieldOutcome { outcome },
            RunOptions::system(),
        )
        .await
        .unwrap();
    assert!(
        matches!(process.state().await.unwrap(), SperrungState::Rejected {reason,..} if reason == "Meter inaccessible")
    );
}

store_scenario!(e2e_sperrung_validation_failure);
async fn e2e_sperrung_validation_failure<S: ScenarioStore>() {
    let malformed = wire().replace("LOC+172+", "LOC+7+");
    let process = receive::<S>(&malformed).await;
    assert!(matches!(
        process.state().await.unwrap(),
        SperrungState::Rejected { .. }
    ));
}

/// In a Strom+Gas deployment every Sperrung PID resolves by the recipient's
/// Sparte, whichever module registers first: GPKE and GeLi Gas share ORDERS
/// 17115–17117, ORDRSP 19116–19119 / 19128 / 19129 and ORDCHG 39000 / 39001,
/// and the Sparte-agnostic table is last-wins.
#[test]
fn a_sperrung_pid_routes_by_sparte_in_either_registration_order() {
    use mako_engine::builder::EngineModule;
    use mako_engine::marktrolle::DeploymentRoles;
    use mako_engine::pid_router::PidRouter;
    use mako_engine::types::Sparte;

    let roles = DeploymentRoles::all();
    let gpke: &dyn EngineModule = &mako_gpke::GpkeModule;
    let gas: &dyn EngineModule = &mako_geli_gas::GeliGasModule;
    for order in [[gpke, gas], [gas, gpke]] {
        let mut router = PidRouter::new();
        for m in order {
            m.register_pids_with_roles(&mut router, &roles);
        }
        for pid in [17_115, 17_116, 17_117, 39_000, 39_001, 19_118, 19_119] {
            let strom = router.route_with_sparte(pid, Sparte::Strom).expect("Strom");
            let gas = router.route_with_sparte(pid, Sparte::Gas).expect("Gas");
            assert!(strom.starts_with("gpke-"), "{pid} Strom → {strom}");
            assert!(gas.starts_with("geli-gas-"), "{pid} Gas → {gas}");
        }
        for pid in [19_116, 19_117, 19_128, 19_129] {
            assert_eq!(
                router.route_with_sparte(pid, Sparte::Strom),
                Some("gpke-sperrung-lf"),
                "{pid}"
            );
            assert_eq!(
                router.route_with_sparte(pid, Sparte::Gas),
                Some("geli-gas-sperrung-lf"),
                "{pid}"
            );
        }
    }
}
