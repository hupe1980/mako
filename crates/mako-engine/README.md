# mako-engine

[![Crates.io](https://img.shields.io/crates/v/mako-engine?label=mako-engine&color=f59e0b&logo=rust)](https://crates.io/crates/mako-engine)

The event-sourced process runtime the MaKo domain crates build on. A `Workflow`
is a pair of pure functions; `Process::run` replays its events, handles one
command and persists the resulting events, outbox messages, deadlines and
correlation keys in one atomic write. The engine routes inbound messages by
Prüfidentifikator and schedules deadlines. It parses no EDIFACT (that is
`edi-energy`) and holds no process rule — those live in the domain crates.

A format migration checks that the target workflow can reconstruct the migrated state from the event stream before saving a snapshot.

## Example

```rust
use mako_engine::builder::EngineBuilder;
use mako_engine::error::WorkflowError;
use mako_engine::event_store::InMemoryEventStore;
use mako_engine::ids::TenantId;
use mako_engine::process::RunOptions;
use mako_engine::version::WorkflowId;
use mako_engine::workflow::{CommandPayload, EventPayload, Workflow, WorkflowOutput};
use serde::{Deserialize, Serialize};

#[derive(Clone)]
struct Receive { pid: u32 }
impl CommandPayload for Receive {}

#[derive(Serialize, Deserialize)]
struct Received { pid: u32 }
impl EventPayload for Received {
    fn event_type(&self) -> &'static str { "Received" }
}

struct Inbox;
impl Workflow for Inbox {
    type State = Vec<u32>;
    type Event = Received;
    type Command = Receive;

    // Pure: fold one event into the state.
    fn apply(mut state: Vec<u32>, event: &Received) -> Vec<u32> {
        state.push(event.pid);
        state
    }

    // Pure: no I/O, no clock. An empty output means "already processed".
    fn handle(state: &Vec<u32>, cmd: Receive) -> Result<WorkflowOutput<Received>, WorkflowError> {
        if state.contains(&cmd.pid) {
            return Ok(vec![].into());
        }
        Ok(vec![Received { pid: cmd.pid }].into())
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // EngineBuilder::new() and InMemoryEventStore need the `testing` feature.
    let ctx = EngineBuilder::new()
        .with_event_store(InMemoryEventStore::new())
        .build();

    let process = ctx.spawn::<Inbox>(TenantId::new(), WorkflowId::new("inbox", "FV2026-10-01"));
    process.run(Receive { pid: 55001 }, RunOptions::system()).await?;
    process.run(Receive { pid: 55001 }, RunOptions::system()).await?; // a redelivery: no-op

    assert_eq!(process.state().await?, vec![55001]);
    Ok(())
}
```

## What it covers

| Item | Role |
|---|---|
| `Workflow` | pure `handle` and `apply`; `DEADLINE_LABELS` and `on_deadline` for the Fristen it owns |
| `Process`, `RunOptions` | `run`, `run_timeout`, `state`, `state_with_snapshot`; every option travels in `RunOptions` |
| `EngineBuilder`, `EngineContext` | wire stores and `EngineModule`s; `spawn` and `resume` processes |
| `AtomicAppend` | the store's one write, `append(AppendBatch)`, with no default body |
| `EventStore`, `SnapshotStore` | the append-only log and the optional snapshot layer |
| `OutboxStore`, `DeadlineStore` | outbound delivery and registered deadlines |
| `WorkflowDriver` | a workflow registered once, by type, in `EngineModule::drivers` |
| `PidRouter`, `ProcessRegistry` | route an inbound message by Prüfidentifikator; find its process |
| `MessageAdapter`, `AdapterRegistry` | the inbound message's own format version picks its adapter |
| `DeadLetterSink` | unroutable or duplicate messages, with a structured reason |
| `payload` | typed outbound payloads (`AperakPayload`, …) shared by workflow and renderer |

## Contracts

- **Stored events.** `Workflow::decode_event` applies the workflow’s versioned reader and checks that the decoded event matches the envelope type. Each event type starts at version 1. Append a named conversion to `EventPayload::UPCASTS` for each incompatible change. The engine derives the writer version from that list and replays only the remaining conversions. Pin each conversion in `xtask/src/check_event_readers.rs` with a test that decodes the stored payload.
- **One write.** An outbox entry or deadline without an event is refused
  (`EngineError::UnrecordedEffect`).
- **Owned deadlines.** A label outside the workflow's `DEADLINE_LABELS` is
  refused unless it is a delivery window. Deadlines are never cancelled, so
  `on_deadline` checks that the window is still open.
- **Deadline history.** The originating event records each deadline's ID, label
  and due instant. A firing that changes the process records the same ID. For an
  inbound message, the event also retains the transport receipt key and time.
- **Format versions coexist.** A process keeps the `WorkflowId` it was created
  with; `AdapterRegistry::uncovered_format_versions` names a format version no
  adapter covers.
- **The windows live in `mako-fristen`**, never beside a call site.

The SlateDB adapter waits for object-store durability on each batch and transaction. Outbox and deadline workers read durable entries and check the current due time against the scanned index. An obsolete index entry cannot release a rescheduled item early.

Run `just test-histories` from the workspace to exercise stored event readers, re-run decisions and verify both stores under injected append failures. The inventory includes every driver returned by the production modules, including decisions that refuse a command before persistence.

## Features

| Feature | Enables |
|---|---|
| `slatedb` | `SlateDbStore`, the durable SlateDB event and outbox store — binary crates only |
| `testing` | the `InMemory*` and `Noop*` stores, `faulty::Faulty<S>` for one injected failure on the nth append or acknowledgement, and `EngineBuilder::new()` — never in production |
| `tracing` | `#[instrument]` spans on `Process::run`, `state` and `state_with_snapshot` |

Architecture: [Engine](https://hupe1980.github.io/mako/docs/architecture/engine/) ·
API: <https://docs.rs/mako-engine>

License: MIT OR Apache-2.0
