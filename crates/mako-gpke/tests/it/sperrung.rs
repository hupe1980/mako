//! The LF side of the Sperrprozess Strom (`gpke-sperrung-lf`): the LF sends the
//! Sperr- or Entsperrauftrag, awaits the NB's ORDRSP 19116 / 19117 and then the
//! Auftragsstatus IFTSTA 21039 (BK6-24-174 GPKE Teil 2 Kap. 3.5.1–3.5.3,
//! S. 103–115). The NB side is tested in `sperrung_nb`.

use mako_engine::process::RunOptions;
use mako_engine::{
    event_store::InMemoryEventStore,
    ids::{DeadlineId, TenantId},
    process::Process,
    types::{MaLo, MarktpartnerCode, MessageRef, Pruefidentifikator},
    version::WorkflowId,
};
use mako_gpke::{
    GpkeSperrungLfWorkflow, SPERRUNG_LF_ANTWORT_WINDOW_LABEL, SperrungLfCommand, SperrungLfState,
};

// ── Helpers ────────────────────────────────────────────────────────────────────

fn lf_process() -> Process<GpkeSperrungLfWorkflow, InMemoryEventStore> {
    Process::new(
        InMemoryEventStore::new(),
        TenantId::new(),
        WorkflowId::new("gpke-sperrung-lf", "FV2025-10-01"),
    )
}

fn supplier_instruction(restore: bool) -> mako_engine::payload::SupplierInstruction {
    use mako_engine::payload::{RestorationHours, SupplierInstruction, SupplierOrderTiming};
    SupplierInstruction {
        contact: mako_engine::partner::ContactPerson {
            name: "Operations".into(),
            channels: vec![mako_engine::partner::CommunicationChannel::new(
                "TE",
                "+492211234",
            )],
        },
        timing: if restore {
            SupplierOrderTiming::Restore(RestorationHours::WorkingHours)
        } else {
            SupplierOrderTiming::EarliestStart(time::macros::datetime!(2027-01-11 08:00 UTC))
        },
    }
}

fn nb_mp_id() -> MarktpartnerCode {
    MarktpartnerCode::new("9900357000004")
}

fn lf_mp_id() -> MarktpartnerCode {
    MarktpartnerCode::new("4012345000023")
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

// ── LF-role (gpke-sperrung-lf) ────────────────────────────────────────────────

/// New → AuftragGesendet: LF initiates a Sperrauftrag (ORDERS 17115).
#[tokio::test]
async fn lf_initiate_sperrauftrag_transitions_to_auftrag_gesendet() {
    let p = lf_process();

    p.run(
        SperrungLfCommand::InitiateSperrung {
            issued_at: time::macros::datetime!(2027-01-01 09:00 UTC),
            lf_mp_id: lf_mp_id(),
            instruction: supplier_instruction(false),
            nb_mp_id: nb_mp_id(),
            location_id: malo(),
            message_ref: msg("LF-SPERR-002"),
        },
        RunOptions::system(),
    )
    .await
    .expect("InitiateSperrung must succeed from New");

    let state = p.state().await.expect("state");
    assert!(
        matches!(state, SperrungLfState::AuftragGesendet(_)),
        "expected AuftragGesendet, got: {state:?}",
    );
}

/// New → AuftragGesendet: LF initiates a Entsperrauftrag (ORDERS 17117).
#[tokio::test]
async fn lf_initiate_entsperrauftrag_transitions_to_auftrag_gesendet() {
    let p = lf_process();

    p.run(
        SperrungLfCommand::InitiateSperrung {
            issued_at: time::macros::datetime!(2027-01-01 09:00 UTC),
            lf_mp_id: lf_mp_id(),
            instruction: supplier_instruction(true),
            nb_mp_id: nb_mp_id(),
            location_id: malo(),
            message_ref: msg("LF-ENTSPERR-002"),
        },
        RunOptions::system(),
    )
    .await
    .expect("InitiateSperrung (Entsperrauftrag) must succeed from New");

    let state = p.state().await.expect("state");
    assert!(
        matches!(state, SperrungLfState::AuftragGesendet(_)),
        "expected AuftragGesendet for Entsperrauftrag, got: {state:?}",
    );
}

/// Happy path: New → AuftragGesendet → OrdrsepBestaetigt → Ausgefuehrt (via IFTSTA 21039).
#[tokio::test]
async fn lf_happy_path_auftrag_bestaetigt_then_ausgefuehrt() {
    let p = lf_process();

    p.run(
        SperrungLfCommand::InitiateSperrung {
            issued_at: time::macros::datetime!(2027-01-01 09:00 UTC),
            lf_mp_id: lf_mp_id(),
            instruction: supplier_instruction(false),
            nb_mp_id: nb_mp_id(),
            location_id: malo(),
            message_ref: msg("LF-SPERR-003"),
        },
        RunOptions::system(),
    )
    .await
    .expect("initiate");

    // NB confirms (ORDRSP 19116)
    p.run(
        SperrungLfCommand::ReceiveOrdrsp {
            pid: pid(19116),
            is_confirmed: true,
            message_ref: msg("NB-ORDRSP-001"),
            sender: nb_mp_id(),
            reason: None,
        },
        RunOptions::system(),
    )
    .await
    .expect("ReceiveOrdrsp (Bestätigung) must succeed from AuftragGesendet");

    let state = p.state().await.expect("state after ORDRSP");
    assert!(
        matches!(state, SperrungLfState::OrdrsepBestaetigt(_)),
        "expected OrdrsepBestaetigt after 19116, got: {state:?}",
    );

    // NB sends IFTSTA 21039 (Sperrung executed)
    p.run(
        SperrungLfCommand::ReceiveIftsta {
            document_at: time::macros::datetime!(2027-01-11 09:00 UTC),
            outcome_at: time::macros::datetime!(2027-01-11 09:00 UTC),
            receiver: lf_mp_id(),
            location_id: malo(),
            order_pid: pid(17115),
            outcome: mako_gpke::sperrung_lf::ExecutionStatus::Executed,
            pid: pid(21039),
            message_ref: msg("NB-IFTSTA-001"),
            sender: nb_mp_id(),
        },
        RunOptions::system(),
    )
    .await
    .expect("ReceiveIftsta must succeed from OrdrsepBestaetigt");

    let state = p.state().await.expect("state after IFTSTA");
    assert!(
        matches!(state, SperrungLfState::Ausgefuehrt(_)),
        "expected Ausgefuehrt after IFTSTA 21039, got: {state:?}",
    );
    assert!(state.is_terminal(), "Ausgefuehrt must be terminal");
}

/// LF-side: NB rejects Sperrauftrag → OrdrsepAbgelehnt (terminal).
#[tokio::test]
async fn lf_rejection_transitions_to_ordrsp_abgelehnt() {
    let p = lf_process();

    p.run(
        SperrungLfCommand::InitiateSperrung {
            issued_at: time::macros::datetime!(2027-01-01 09:00 UTC),
            lf_mp_id: lf_mp_id(),
            instruction: supplier_instruction(false),
            nb_mp_id: nb_mp_id(),
            location_id: malo(),
            message_ref: msg("LF-SPERR-004"),
        },
        RunOptions::system(),
    )
    .await
    .expect("initiate");

    p.run(
        SperrungLfCommand::ReceiveOrdrsp {
            pid: pid(19117),
            is_confirmed: false,
            message_ref: msg("NB-ORDRSP-002"),
            sender: nb_mp_id(),
            reason: Some("Keine Sperrpflicht an dieser Messlokation".to_owned()),
        },
        RunOptions::system(),
    )
    .await
    .expect("ReceiveOrdrsp (Ablehnung) must succeed");

    let state = p.state().await.expect("state");
    assert!(
        matches!(state, SperrungLfState::OrdrsepAbgelehnt { .. }),
        "expected OrdrsepAbgelehnt, got: {state:?}",
    );
    assert!(state.is_terminal(), "OrdrsepAbgelehnt must be terminal");
}

/// LF-side: send Stornierung before NB responds → StornierungGesendet.
#[tokio::test]
async fn lf_stornierung_before_ordrsp() {
    let p = lf_process();

    p.run(
        SperrungLfCommand::InitiateSperrung {
            issued_at: time::macros::datetime!(2027-01-01 09:00 UTC),
            lf_mp_id: lf_mp_id(),
            instruction: supplier_instruction(false),
            nb_mp_id: nb_mp_id(),
            location_id: malo(),
            message_ref: msg("LF-SPERR-005"),
        },
        RunOptions::system(),
    )
    .await
    .expect("initiate");

    p.run(
        SperrungLfCommand::SendStornierung {
            message_ref: msg("LF-STORNO-001"),
        },
        RunOptions::system(),
    )
    .await
    .expect("SendStornierung must succeed from AuftragGesendet");

    let state = p.state().await.expect("state");
    assert!(
        matches!(state, SperrungLfState::StornierungGesendet(_)),
        "expected StornierungGesendet, got: {state:?}",
    );
}

/// LF-side: full Stornierung path accepted → StornoBestaetigt (terminal).
#[tokio::test]
async fn lf_stornierung_accepted_path() {
    let p = lf_process();

    p.run(
        SperrungLfCommand::InitiateSperrung {
            issued_at: time::macros::datetime!(2027-01-01 09:00 UTC),
            lf_mp_id: lf_mp_id(),
            instruction: supplier_instruction(false),
            nb_mp_id: nb_mp_id(),
            location_id: malo(),
            message_ref: msg("LF-SPERR-006"),
        },
        RunOptions::system(),
    )
    .await
    .expect("initiate");

    p.run(
        SperrungLfCommand::SendStornierung {
            message_ref: msg("LF-STORNO-002"),
        },
        RunOptions::system(),
    )
    .await
    .expect("stornierung");

    // NB confirms stornierung (ORDRSP 19128)
    p.run(
        SperrungLfCommand::ReceiveStornoOrdrsp {
            pid: pid(19128),
            is_confirmed: true,
            message_ref: msg("NB-STORNO-001"),
            sender: nb_mp_id(),
        },
        RunOptions::system(),
    )
    .await
    .expect("ReceiveStornoOrdrsp (Bestätigung) must succeed from StornierungGesendet");

    let state = p.state().await.expect("state");
    assert!(
        matches!(state, SperrungLfState::StornoBestaetigt(_)),
        "expected StornoBestaetigt, got: {state:?}",
    );
    assert!(state.is_terminal(), "StornoBestaetigt must be terminal");
}

/// LF-side: the NB's answer window lapses → `FristAbgelaufen`, still open for
/// the NB's late ORDRSP.
#[tokio::test]
async fn lf_timeout_is_a_frist_breach() {
    let p = lf_process();

    p.run(
        SperrungLfCommand::InitiateSperrung {
            issued_at: time::macros::datetime!(2027-01-01 09:00 UTC),
            lf_mp_id: lf_mp_id(),
            instruction: supplier_instruction(false),
            nb_mp_id: nb_mp_id(),
            location_id: malo(),
            message_ref: msg("LF-SPERR-007"),
        },
        RunOptions::system(),
    )
    .await
    .expect("initiate");

    p.run(
        SperrungLfCommand::TimeoutExpired {
            deadline_id: DeadlineId::new(),
            label: Box::from(SPERRUNG_LF_ANTWORT_WINDOW_LABEL),
        },
        RunOptions::system(),
    )
    .await
    .expect("TimeoutExpired must succeed from AuftragGesendet");

    let state = p.state().await.expect("state");
    assert!(
        matches!(state, SperrungLfState::FristAbgelaufen { .. }),
        "expected FristAbgelaufen, got: {state:?}",
    );
    assert!(
        !state.is_terminal(),
        "a lapsed window leaves the Sperrauftrag waiting for the NB's answer"
    );
}

/// The LF-side label names its process and **not** a duration.
///
/// A label carrying a number is a number in a second place: the window is the
/// Werktag deadline `mako_fristen::antwort` resolves per Prüfidentifikator, and
/// a label saying `24h` would outlive the day someone corrects that table. Both
/// halves are asserted, because a disjunction here would accept `24h` as one of
/// two right answers.
#[test]
fn lf_antwort_window_label_names_the_process_not_a_duration() {
    assert!(
        SPERRUNG_LF_ANTWORT_WINDOW_LABEL.contains("gpke-sperrung-lf"),
        "the label must name its process: {SPERRUNG_LF_ANTWORT_WINDOW_LABEL}",
    );
    assert!(
        !SPERRUNG_LF_ANTWORT_WINDOW_LABEL.contains("24h"),
        "the Sperrung window is „der 1. WT nach dem ÜT\" (BK6-24-174 GPKE Teil 2 \
         Kap. 3.5.1.2), not 24 wall-clock hours: {SPERRUNG_LF_ANTWORT_WINDOW_LABEL}",
    );
}

/// The Sperrauftrag and its Stornierung read back as their typed payloads:
/// the ORDERS names the Marktlokation in `location` (its `SG2 LOC+172`) and
/// its Sparte, and the ORDCHG names the ORDERS it cancels by its `BGM` DE
/// 1004 (`SG1 RFF+ON`).
#[test]
fn the_sperrauftrag_and_its_stornierung_read_back_typed() {
    use mako_engine::payload::{OrdchgPayload, OrdersPayload, OutboundPayload as _};
    use mako_engine::workflow::Workflow as _;
    let out = GpkeSperrungLfWorkflow::handle(
        &SperrungLfState::New,
        SperrungLfCommand::InitiateSperrung {
            issued_at: time::macros::datetime!(2027-01-01 09:00 UTC),
            lf_mp_id: lf_mp_id(),
            instruction: supplier_instruction(false),
            nb_mp_id: nb_mp_id(),
            location_id: malo(),
            message_ref: msg("LF-SPERR-T"),
        },
    )
    .expect("initiated");
    let orders = OrdersPayload::from_payload(&out.outbox[0].payload).expect("typed ORDERS");
    assert_eq!(orders.location.as_deref(), Some(malo().as_str()));
    assert_eq!(orders.document_id.as_deref(), Some("LF-SPERR-T"));
    assert_eq!(orders.sparte, Some(mako_engine::types::Sparte::Strom));
    let state = out
        .events
        .iter()
        .fold(SperrungLfState::New, GpkeSperrungLfWorkflow::apply);
    let out = GpkeSperrungLfWorkflow::handle(
        &state,
        SperrungLfCommand::SendStornierung {
            message_ref: msg("LF-STORNO-T"),
        },
    )
    .expect("storniert");
    let ordchg = OrdchgPayload::from_payload(&out.outbox[0].payload).expect("typed ORDCHG");
    assert_eq!(ordchg.pid, Some(39000));
    assert_eq!(ordchg.order_reference.as_deref(), Some("LF-SPERR-T"));
}
