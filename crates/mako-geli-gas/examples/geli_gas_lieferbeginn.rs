//! # GeLi Gas Lieferbeginn — mako-geli-gas + edi-energy end-to-end example
//!
//! Demonstrates the full write→store→read cycle for a GeLi Gas "Lieferbeginn
//! Gas" (PID 44001 — Lieferbeginn Gas Anmeldung, GL → GNB) process using the `mako-engine` event-sourced runtime,
//! `mako-geli-gas` domain logic, and `edi-energy` for EDIFACT parsing.
//!
//! ## Key difference from GPKE and WiM
//!
//! GeLi Gas uses a **10-Werktage** APERAK deadline. The object is a
//! Marktlokation (MaLo), not a Messlokation (MeLo). The grid operator is
//! called Gasnetzbetreiber (GNB), not Netzbetreiber (NB).
//!
//! ## Deadline helpers — reference table
//!
//! | Process | Frist | Helper |
//! |---|---|---|
//! | GPKE Lieferbeginn Strom | 11:00 Uhr des 1. WT nach dem ÜT | `mako_fristen::antwort` |
//! | WiM Gerätewechsel | 5 Werktage | `fristen::add_werktage(5, BdewMaKo)` |
//! | GeLi Gas Lieferbeginn | **10 Werktage** | `fristen::add_werktage(10, BdewMaKo)` |
//!
//! ## Run
//!
//! ```text
//! cargo run --example geli_gas_lieferbeginn -p mako-geli-gas
//! ```

use edi_energy::{AnyMessage, EdiEnergyMessage, Platform};
use mako_engine::process::RunOptions;
use mako_engine::{
    builder::EngineBuilder,
    deadline::{Deadline, DeadlineStore, InMemoryDeadlineStore},
    event_store::{EventStore, InMemoryEventStore},
    ids::TenantId,
    inbox::{InMemoryInboxStore, InboxClaim, InboxStore, inbox_key},
    outbox::{InMemoryOutboxStore, OutboxMessage, OutboxStore},
    projection::ProjectionRunner,
    registry::{InMemoryProcessRegistry, ProcessRegistry, RegistryKey},
    snapshot::InMemorySnapshotStore,
    types::{MaLo, MarktpartnerCode, MessageRef, Pruefidentifikator},
    version::WorkflowId,
    workflow::CommandContext,
};
use mako_fristen::{self as fristen};
use mako_geli_gas::{
    GasSupplierChangeCommand, GasSupplierChangeProjection, GeliGasSupplierChangeWorkflow,
};

// ── EDIFACT fixture ───────────────────────────────────────────────────────────
//
// Minimal GeLi Gas UTILMD G Lieferbeginn Anmeldung (PID 44001 — Lieferbeginn Gas, GL → GNB).
// BGM+E01 is used for GeLi Gas Anmeldung in UTILMD G.
// NAD+MS = neuer Gaslieferant (sender)
// NAD+MR = Gasnetzbetreiber (receiver)
// - IDE+24 DE 7402 = the sender's **Vorgangsnummer**, not a Lokations-ID.
// - SG5 LOC+172 = the Marktlokation. Gas files it under the `172` Meldepunkt
//   qualifier where Strom uses `Z16`; both name a MaLo, not a MeLo.
// - MaLo ID: 52695662076 (11 characters, BDEW check digit)
const UTILMD_LIEFERBEGINN_GAS: &[u8] = b"\
UNB+UNOC:3+4012345000023:14+9800357000004:502+250115:0800+GELI-2025-001'\
UNH+MSG-001+UTILMD:D:11A:UN:G1.1'\
BGM+E01+MSG-001'\
DTM+137:202501150800?+00:303'\
NAD+MS+4012345000023::9'\
NAD+MR+9800357000004::332'\
IDE+24+VORGANG-0001'\
IMD++Z36+Z12'\
DTM+92:202502010500?+00:303'\
STS+7++E01'\
LOC+172+52695662076'\
RFF+Z13:44001'\
RFF+Z18'\
DTM+Z20:2025:802'\
SEQ+Z01'\
CCI+Z19++X'\
CCI+++Z15'\
CCI+++Z88'\
CAV+Z74:::Z08'\
CAV+Z73:::Z11'\
SEQ+Z12'\
QTY+Z16:100:P1'\
NAD+Z09+++Mustermann:::::Z01'\
NAD+Z04+++Mustermann:::::Z01+Musterstr. 1+Berlin++10115+DE'\
NAD+Z05+++Mustermann:::::Z01+Musterstr. 1+Berlin++10115+DE'\
UNT+25+MSG-001'\
UNZ+1+GELI-2025-001'";

// ── Main ──────────────────────────────────────────────────────────────────────

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("╔════════════════════════════════════════════════════════════╗");
    println!("║  mako-geli-gas — GeLi Gas Lieferbeginn end-to-end example  ║");
    println!("╚════════════════════════════════════════════════════════════╝");
    println!();

    // ── Infrastructure via EngineBuilder ──────────────────────────────────────
    let ctx = EngineBuilder::new()
        .with_event_store(InMemoryEventStore::new())
        .with_snapshot_store(InMemorySnapshotStore::new())
        .with_outbox_store(InMemoryOutboxStore::new())
        .with_deadline_store(InMemoryDeadlineStore::new())
        .with_registry(InMemoryProcessRegistry::new())
        .build();

    let inbox = InMemoryInboxStore::new();

    const SNAP_INTERVAL: u64 = 2;

    let process = ctx.spawn::<GeliGasSupplierChangeWorkflow>(
        TenantId::new(),
        WorkflowId::new("geli-gas-supplier-change", "FV2025-10-01"),
    );

    println!("  Stream : {}", process.stream_id());
    println!();

    // ── Step 1: Parse + validate EDIFACT — transport boundary ─────────────────
    println!("[1/6] Parsing EDIFACT bytes with edi-energy...");

    let msg = Platform::with_all_profiles().parse(UTILMD_LIEFERBEGINN_GAS)?;
    let msg_type = msg
        .try_message_type()
        .map(|t| t.as_str().to_owned())
        .unwrap_or_else(|| "Unknown".to_owned());
    let release = msg.detect_release()?.as_str().to_owned();
    let pid = Pruefidentifikator::new(msg.detect_pruefidentifikator()?.as_u32())
        .map_err(|e| anyhow::anyhow!(e))?;
    let msg_ref = MessageRef::new(msg.message_ref());

    let (sender, receiver, malo_id, document_date) = if let AnyMessage::Utilmd(u) = &msg {
        (
            MarktpartnerCode::new(
                u.sender()
                    .and_then(|n| n.party_id.as_deref())
                    .unwrap_or_default(),
            ),
            MarktpartnerCode::new(
                u.receiver()
                    .and_then(|n| n.party_id.as_deref())
                    .unwrap_or_default(),
            ),
            // `SG5 LOC+172`, not `IDE+24`. DE 7402 carries the sender's
            // **Vorgangsnummer** — the Geschäftsvorfall's own reference — and
            // reading it as the Lokation puts „VORGANG-0001" wherever a MaLo-ID
            // belongs. Gas names the Marktlokation under the `172` Meldepunkt
            // qualifier, not the `Z16` Strom uses.
            MaLo::new(
                u.transactions()
                    .first()
                    .and_then(|tx| tx.lokation())
                    .unwrap_or_default(),
            ),
            u.dtm()
                .iter()
                .find(|d| d.is_document_date())
                .and_then(|d| d.value.clone())
                .unwrap_or_default(),
        )
    } else {
        unreachable!("fixture is always UTILMD")
    };

    let report = msg.validate()?;
    let validation_passed = report.is_valid();
    let validation_errors: Vec<String> = report
        .errors()
        .iter()
        .map(|i| {
            if let Some(rid) = i.rule_id() {
                format!("[{rid}] {i}")
            } else {
                format!("{i}")
            }
        })
        .collect();

    println!("  ✓ Message type    : {msg_type}");
    println!("  ✓ Release         : {release}");
    println!("  ✓ PID             : {pid}  (GeLi Gas Lieferbeginn Gas Anmeldung — GL → GNB)");
    println!("  ✓ Sender (GL)     : {sender}  (neuer Gaslieferant)");
    println!("  ✓ Receiver (GNB)  : {receiver}  (Gasnetzbetreiber)");
    println!("  ✓ MaLo            : {malo_id}");
    println!(
        "  ✓ Validation      : {} ({} issues)",
        if validation_passed {
            "passed"
        } else {
            "failed"
        },
        validation_errors.len()
    );

    // ── Step 2: Inbox deduplication ───────────────────────────────────────────
    println!();
    println!("[2/6] Inbox deduplication...");

    let key = inbox_key(sender.as_str(), msg_ref.as_str()).map_err(|e| anyhow::anyhow!(e))?;
    // Claim the key, and settle it once the message is handled. A two-state
    // "seen?" check would record the key before the workflow ran, so a failure
    // after it could never be retried: the retransmission carries the same key
    // and would be dismissed as a duplicate.
    let InboxClaim::Claimed(claim) = inbox.claim(&key).await? else {
        println!("  ✗ DUPLICATE — idempotency key: {key}");
        return Ok(());
    };
    println!("  ✓ New message claimed — key: {key}");

    // Settled below, once the message has actually been handled. Claiming and
    // settling are separate steps on purpose: a store that recorded the key
    // here would make a message that fails afterwards unretryable, because the
    // retransmission carries the same key and would be dismissed as a
    // duplicate while nothing was done.

    // ── Step 3: ReceiveUtilmd — domain command (pure, no I/O) ────────────────
    println!();
    println!("[3/6] Dispatching ReceiveUtilmd...");

    let envs = process
        .run(
            GasSupplierChangeCommand::ReceiveUtilmd {
                pid,
                sender: sender.clone(),
                receiver: receiver.clone(),
                malo_id: malo_id.clone(),
                document_date: document_date.clone(),
                process_date: String::new(),
                message_ref: msg_ref.clone(),
                validation_passed,
                validation_errors: validation_errors.clone(),
                received_at: time::OffsetDateTime::now_utc(),
                bilanzierungsmethode: None,
                vorgang: Default::default(),
                fallgruppe: None,
                gasqualitaet: None,
            },
            RunOptions::system(),
        )
        .await?;

    for env in &envs {
        println!(
            "  ✓ {} (seq {}, schema_v{})",
            env.event_type, env.sequence_number, env.schema_version
        );
    }

    let utilmd_conversation_id = envs[0].conversation_id;
    let utilmd_event_id = envs[0].event_id;

    // ── The Antwortfrist of the 44001 ────────────────────────────────────────
    //
    // Two clocks run on this message and they are not interchangeable. The
    // **APERAK** says the UTILMD could be processed at all — in Gas, „nächster
    // Werktag 12:00" for a Folgeprozess and 3 Werktage for an Initialprozess
    // (APERAK AHB 1.1 Kap. 2.3), which `mako_fristen::aperak_gas_*` computes. The
    // **Antwortfrist** is when the NB owes its business answer, and for 44001
    // the AWH GeLi Gas publishes „Ablauf des 4. Werktags"
    // (BNetzA BK7-24-01-009). Neither is ten Werktage: that figure is the LFN's
    // *Vorlauffrist* for sending the Anmeldung, not a window for answering it.
    //
    // The number is never written here — `mako_fristen::antwort` holds it per
    // Prüfidentifikator, and a literal in a call site is how the two drift.
    let received_at = time::OffsetDateTime::now_utc();
    let antwort_due_at = fristen::antwort::antwort_deadline(44_001, received_at)
        .expect("44001 has a published Antwortfrist");

    let antwort_deadline = Deadline::new(
        process.stream_id().clone(),
        process.process_id(),
        process.tenant_id(),
        process.workflow_id().clone(),
        "geli-gas-lieferbeginn-antwort",
        antwort_due_at,
    );
    let antwort_deadline_id = antwort_deadline.deadline_id();
    ctx.deadline_store().register(&antwort_deadline).await?;
    println!(
        "  [deadline] Antwortfrist registered (44001 — due {antwort_due_at}, id: {}…)",
        &antwort_deadline_id.to_string()[..8]
    );

    ctx.registry()
        .register(
            process.tenant_id(),
            &RegistryKey::from_conversation_and_sender(utilmd_conversation_id, sender.as_str()),
            process.identity(),
        )
        .await?;
    println!(
        "  [registry] Registered under conversation_id {}…",
        &utilmd_conversation_id.to_string()[..8]
    );

    // ── Step 4: SendAntwort ───────────────────────────────────────────────────
    println!();
    println!("[4/6] Sending positive Antwort (same conversation as UTILMD)...");

    let aperak_ctx = CommandContext::new(
        envs[0].tenant_id,
        envs[0].process_id,
        envs[0].workflow_id.clone(),
    )
    .with_conversation(utilmd_conversation_id)
    .with_causation(utilmd_event_id.into());

    let aperak_envs = process
        .run(
            GasSupplierChangeCommand::SendAntwort {
                bilanzierungsbeginn: None,
                beendigung: None,
                accepted: true,
                antwort_code: "E15".to_owned(),
                antwort_ebd: None,
                bemerkung: None,
                obligations: vec![],
                displacements: None,
                stammdaten: mako_engine::payload::Stammdaten::default(),
                termin: None,
                kuendigungsangaben: mako_engine::lf_vorgang::Kuendigungsangaben::default(),
                ablehnung: mako_geli_gas::lieferbeginn::AnmeldungAblehnung::default(),
            },
            RunOptions::system().context(aperak_ctx),
        )
        .await?;

    for env in &aperak_envs {
        println!(
            "  ✓ {} (seq {}, conv {}…)",
            env.event_type,
            env.sequence_number,
            &env.conversation_id.to_string()[..8]
        );
    }

    let aperak_env = &aperak_envs[0];
    ctx.outbox_store()
        .enqueue(&[OutboxMessage::new(
            process.stream_id().clone(),
            aperak_env.process_id,
            aperak_env.tenant_id,
            aperak_env.correlation_id,
            aperak_env.conversation_id,
            aperak_env.event_id,
            "APERAK",
            receiver.as_str(),
            serde_json::json!({
                "positive":       true,
                "message_ref":    "APERAK-GELI-001",
                "in_response_to": aperak_env.correlation_id.to_string(),
            }),
        )])
        .await?;
    ctx.deadline_store().cancel(antwort_deadline_id).await?;
    println!(
        "  [outbox] APERAK queued ({} pending)",
        ctx.outbox_store().len().await?
    );
    println!("  [deadline] 10-Werktage window cancelled (APERAK dispatched in time)");

    // ── Step 5: Activate ──────────────────────────────────────────────────────
    println!();
    println!("[5/6] Activating gas supply relationship...");

    let activate_envs = process
        .run(GasSupplierChangeCommand::Activate, RunOptions::system())
        .await?;
    for env in &activate_envs {
        println!("  ✓ {} (seq {})", env.event_type, env.sequence_number);
    }

    let snapped = process
        .take_snapshot(ctx.snapshot_store(), SNAP_INTERVAL)
        .await?;
    println!(
        "  [snap] Snapshot taken: {snapped} (event count {})",
        process.event_count().await?
    );

    // ── Step 6: State + projections ───────────────────────────────────────────
    println!();
    println!("[6/6] Inspecting typed process state...");

    let state = process.state_with_snapshot(ctx.snapshot_store()).await?;
    println!("  Status               : {}", state.status_str());
    // Access typed data from the enum variant — no unwrap() required.
    if let mako_geli_gas::GasSupplierChangeState::ValidationPassed(ref data)
    | mako_geli_gas::GasSupplierChangeState::AntwortGesendet { ref data, .. }
    | mako_geli_gas::GasSupplierChangeState::Active(ref data)
    | mako_geli_gas::GasSupplierChangeState::Initiated(ref data) = state
    {
        println!("  MaLo (Marktlok.)     : {}", data.malo_id);
        println!("  Sender (GLN)         : {}", data.sender);
        println!("  Receiver (GLN)       : {}", data.receiver);
        println!("  Prüfidentifikator    : {}", data.pruefidentifikator);
    }

    println!();
    println!("  [6b] Full-replay projection (GasSupplierChangeProjection)...");
    let all_events = ctx.event_store().load(process.stream_id()).await?;
    let mut proj = GasSupplierChangeProjection::default();
    ProjectionRunner::run(&mut proj, &all_events);
    if let Some(rec) = proj.records.get(process.stream_id().as_str()) {
        println!(
            "  Status: {}  (events: {}, cursor seq: {})",
            rec.status(),
            rec.event_count(),
            proj.last_seq
        );
    }

    println!();
    println!("  [6c] Incremental catch-up projection...");
    let mut partial = GasSupplierChangeProjection::default();
    ProjectionRunner::run(&mut partial, &all_events[..2]);
    println!(
        "  Partial cursor (after ReceiveUtilmd): seq {}",
        partial.last_seq
    );
    ProjectionRunner::catch_up(&mut partial, &all_events);
    if let Some(rec) = partial.records.get(process.stream_id().as_str()) {
        println!(
            "  After catch-up: seq {} — status: {}",
            partial.last_seq,
            rec.status()
        );
    }

    // ── Guards ────────────────────────────────────────────────────────────────
    println!();
    println!("[+] Guard: stale ReceiveUtilmd on completed process is rejected...");
    let guard_err = process
        .run(
            GasSupplierChangeCommand::ReceiveUtilmd {
                pid,
                sender: sender.clone(),
                receiver: receiver.clone(),
                malo_id: malo_id.clone(),
                document_date: document_date.clone(),
                process_date: String::new(),
                message_ref: msg_ref.clone(),
                validation_passed: true,
                validation_errors: vec![],
                received_at: time::OffsetDateTime::now_utc(),
                bilanzierungsmethode: None,
                vorgang: Default::default(),
                fallgruppe: None,
                gasqualitaet: None,
            },
            RunOptions::system(),
        )
        .await
        .unwrap_err();
    assert!(
        guard_err
            .as_workflow_error()
            .is_some_and(|we| we.is_invalid_state())
    );
    println!("  ✓ Rejected: {guard_err}");

    println!();
    // An unsettled claim is *in flight*, not a duplicate — nothing has been
    // handled yet, so answering "duplicate" would acknowledge a message that
    // may still fail.
    println!("[+] Guard: an unsettled claim is in flight, not a duplicate...");
    assert_eq!(inbox.claim(&key).await?, InboxClaim::InFlight);

    // Settle it: the process above ran to completion, so the message is
    // handled and every later delivery of it is a replay.
    inbox.accept(&key, claim).await?;

    println!("[+] Guard: AS4 retry duplicate is rejected by inbox...");
    assert_eq!(
        inbox.claim(&key).await?,
        InboxClaim::Duplicate,
        "a settled key is a duplicate on replay"
    );
    println!("  ✓ Duplicate UTILMD G rejected");

    println!();
    println!("[+] Guard: outbox delivery and drain...");
    let pending = ctx.outbox_store().pending_now(10).await?;
    assert_eq!(pending.len(), 1, "expected one pending APERAK");
    ctx.outbox_store()
        .acknowledge(pending[0].message_id)
        .await?;
    println!(
        "  ✓ Outbox drained ({} remaining)",
        ctx.outbox_store().len().await?
    );

    println!();
    println!("[+] Guard: no overdue deadlines after cancellation...");
    assert!(ctx.deadline_store().due_now(10).await?.deadlines.is_empty());
    println!("  ✓ No overdue deadlines");

    println!();
    println!("[+] Guard: registry lookup by conversation_id...");
    let found = ctx
        .registry()
        .lookup(
            process.tenant_id(),
            &RegistryKey::from_conversation_and_sender(utilmd_conversation_id, sender.as_str()),
        )
        .await?
        .expect("must be registered");
    assert_eq!(found.process_id, process.process_id());
    let resumed = ctx.resume::<GeliGasSupplierChangeWorkflow>(found);
    println!(
        "  ✓ Resumed process event count: {}",
        resumed.event_count().await?
    );

    println!();
    println!("══════════════════════════════════════════════════════════════════");
    println!("  All checks passed — mako-geli-gas + edi-energy round-trip OK.");
    println!("══════════════════════════════════════════════════════════════════");

    Ok(())
}
