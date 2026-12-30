//! Benchmarks for outbox and deadline polling.
//!
//! These measure the core hot-paths that are directly on the regulatory
//! critical path:
//!
//! - **`bench_outbox_pending_now`** — `OutboxStore::pending_now()` at varying
//!   queue depths.  This is the innermost loop of the outbox delivery worker;
//!   it must stay well under the GPKE 24-hour and APERAK 45-minute deadlines.
//!
//! - **`bench_deadline_due_now`** — `DeadlineStore::due_now()` at varying
//!   deadline counts.  Called on every poll cycle of the deadline scheduler.
//!
//! # Running
//!
//! ```bash
//! cargo bench -p mako-engine --bench workers --features testing
//! ```
//!
//! Results are written to `target/criterion/workers/`.

use std::hint::black_box;

use criterion::{BenchmarkId, Criterion, criterion_group, criterion_main};
use mako_engine::{
    deadline::{Deadline, DeadlineStore as _, InMemoryDeadlineStore},
    ids::{ConversationId, CorrelationId, EventId, ProcessId, StreamId, TenantId},
    outbox::{InMemoryOutboxStore, OutboxMessage, OutboxStore as _},
    version::WorkflowId,
};
use tokio::runtime::Runtime;

// ── Helpers ───────────────────────────────────────────────────────────────────

fn make_rt() -> Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

fn wid() -> WorkflowId {
    WorkflowId::new("gpke-lf-anmeldung", "FV2025-10-01")
}

fn make_outbox_message() -> OutboxMessage {
    OutboxMessage::new(
        StreamId::new("bench/outbox-stream"),
        ProcessId::new(),
        TenantId::new(),
        CorrelationId::new(),
        ConversationId::new(),
        EventId::new(),
        "UTILMD",
        "9900357000004",
        serde_json::json!({
            "message_type": "UTILMD",
            "pid": 55001,
            "sender": "4012345000023",
            "receiver": "9900357000004"
        }),
    )
}

fn make_deadline(past: time::OffsetDateTime) -> Deadline {
    Deadline::new(
        StreamId::new("bench/dl-stream"),
        ProcessId::new(),
        TenantId::new(),
        wid(),
        "gpke-response-window",
        past,
    )
}

/// Seed an outbox store with `depth` pending messages; return the store.
fn seeded_outbox(rt: &Runtime, depth: usize) -> InMemoryOutboxStore {
    let store = InMemoryOutboxStore::new();
    let msgs: Vec<OutboxMessage> = (0..depth).map(|_| make_outbox_message()).collect();
    rt.block_on(async {
        store.enqueue(&msgs).await.expect("seeded enqueue");
    });
    store
}

/// Seed a deadline store with `count` deadlines that are all overdue.
fn seeded_deadlines_overdue(rt: &Runtime, count: usize) -> InMemoryDeadlineStore {
    let store = InMemoryDeadlineStore::new();
    let past = time::OffsetDateTime::now_utc() - time::Duration::hours(1);
    rt.block_on(async {
        for _ in 0..count {
            store
                .register(&make_deadline(past))
                .await
                .expect("seeded register");
        }
    });
    store
}

// ── Benchmarks ────────────────────────────────────────────────────────────────

/// Benchmark `OutboxStore::pending_now(batch_size)` at varying queue depths.
///
/// Simulates the hot path of the outbox delivery worker: pick up a batch of
/// pending messages from the store.
fn bench_outbox_pending_now(c: &mut Criterion) {
    let rt = make_rt();
    let batch_size = 50usize;
    let mut group = c.benchmark_group("outbox/pending_now");

    for depth in [10, 100, 500, 1_000] {
        let store = seeded_outbox(&rt, depth);
        group.bench_with_input(BenchmarkId::new("depth", depth), &depth, |b, _depth| {
            b.to_async(&rt).iter(|| async {
                let batch = store
                    .pending_now(black_box(batch_size))
                    .await
                    .expect("pending_now");
                black_box(batch)
            });
        });
    }
    group.finish();
}

/// Benchmark `DeadlineStore::due_now(batch_size)` at varying overdue deadline counts.
///
/// Simulates the hot path of the deadline scheduler: poll for fired deadlines.
fn bench_deadline_due_now(c: &mut Criterion) {
    let rt = make_rt();
    let batch_size = 100usize;
    let mut group = c.benchmark_group("deadline/due_now");

    for count in [10, 100, 500, 1_000] {
        let store = seeded_deadlines_overdue(&rt, count);
        group.bench_with_input(BenchmarkId::new("overdue", count), &count, |b, _count| {
            b.to_async(&rt).iter(|| async {
                let result = store.due_now(black_box(batch_size)).await.expect("due_now");
                black_box(result)
            });
        });
    }
    group.finish();
}

// `criterion_group!` (criterion 0.5) expands to an undocumented `pub fn`; a private
// module keeps the group functions out of the crate's exported items.
mod groups {
    use super::*;

    criterion_group!(workers, bench_outbox_pending_now, bench_deadline_due_now);
}

criterion_main!(groups::workers);
