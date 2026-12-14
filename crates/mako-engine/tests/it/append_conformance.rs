//! One conformance suite for every [`AtomicAppend`] store.
//!
//! [`AtomicAppend::append`] takes one [`AppendBatch`] — events, outbox,
//! deadlines and correlation entries — and either lands all four or none. The
//! same assertions run against the in-memory store and the SlateDB store, so a
//! store that persists only part of a batch fails here rather than in
//! production, where the missing part is a Frist that never fires or a reply
//! that finds no process.

#![cfg(all(feature = "testing", feature = "slatedb"))]

use mako_engine::{
    deadline::{Deadline, DeadlineStore},
    envelope::NewEvent,
    error::EngineError,
    event_store::{
        AppendBatch, AtomicAppend, CorrelationEntry, ExpectedVersion, InMemoryEventStore,
    },
    ids::{ConversationId, CorrelationId, ProcessId, ProcessIdentity, StreamId, TenantId},
    outbox::{OutboxMessage, OutboxStore, PendingOutbox},
    registry::ProcessRegistry,
    store_slatedb::SlateDbStore,
    version::WorkflowId,
};
use time::OffsetDateTime;

/// What the suite reads back from a store after a batch.
trait Inspect: AtomicAppend {
    async fn outbox(&self) -> Vec<OutboxMessage>;
    async fn deadlines(&self, stream_id: &StreamId) -> Vec<Deadline>;
    async fn resolves(&self, tenant: TenantId, tag: &str) -> Vec<ProcessId>;
}

impl Inspect for InMemoryEventStore {
    async fn outbox(&self) -> Vec<OutboxMessage> {
        self.outbox_messages().await
    }
    async fn deadlines(&self, stream_id: &StreamId) -> Vec<Deadline> {
        self.deadlines_for(stream_id).await
    }
    async fn resolves(&self, tenant: TenantId, tag: &str) -> Vec<ProcessId> {
        self.correlations()
            .await
            .into_iter()
            .filter(|c| c.tenant_id == tenant && c.tag == tag)
            .map(|c| c.process_id)
            .collect()
    }
}

impl Inspect for SlateDbStore {
    async fn outbox(&self) -> Vec<OutboxMessage> {
        self.pending(100, OffsetDateTime::now_utc() + time::Duration::days(1))
            .await
            .expect("pending")
    }
    async fn deadlines(&self, stream_id: &StreamId) -> Vec<Deadline> {
        self.as_deadline_store()
            .for_stream(stream_id)
            .await
            .expect("for_stream")
    }
    async fn resolves(&self, tenant: TenantId, tag: &str) -> Vec<ProcessId> {
        self.as_process_registry()
            .lookup_correlated(tenant, tag)
            .await
            .expect("lookup_correlated")
            .into_iter()
            .map(|identity| identity.process_id)
            .collect()
    }
}

fn wid() -> WorkflowId {
    WorkflowId::new("conformance", "FV2025-10-01")
}

fn event(tenant: TenantId, process: ProcessId) -> NewEvent {
    NewEvent::new(
        CorrelationId::new(),
        None,
        ConversationId::new(),
        process,
        tenant,
        wid(),
        "Spawned",
        1,
        serde_json::json!({"v": 1}),
        mako_engine::envelope::Akteur::System,
    )
}

/// A batch carrying all four parts lands all four, linked to the event.
async fn a_full_batch_lands_whole<S: Inspect>(store: &S) {
    let tenant = TenantId::new();
    let process = ProcessId::new();
    let stream = StreamId::for_process(tenant, &process);
    let deadline = Deadline::new(
        stream.clone(),
        process,
        tenant,
        wid(),
        "antwort",
        OffsetDateTime::UNIX_EPOCH,
    );
    let correlation = CorrelationEntry {
        tenant_id: tenant,
        tag: "51238696012".into(),
        process_id: process,
        identity: ProcessIdentity::new(process, tenant, wid()),
    };
    let outbox = PendingOutbox::aperak_anerkennung("9900000000002", "9900000000001", "UNH1");

    let result = store
        .append(
            AppendBatch::new(
                &stream,
                ExpectedVersion::NoStream,
                &[event(tenant, process)],
            )
            .outbox(std::slice::from_ref(&outbox))
            .deadlines(std::slice::from_ref(&deadline))
            .correlations(std::slice::from_ref(&correlation)),
        )
        .await
        .expect("a full batch appends");

    let events = store.load(&stream).await.unwrap();
    assert_eq!(events.len(), 1, "the event is persisted");
    assert_eq!(
        result.events.iter().map(|e| e.event_id).collect::<Vec<_>>(),
        events.iter().map(|e| e.event_id).collect::<Vec<_>>(),
        "the result carries the stamped events"
    );

    let sent = store.outbox().await;
    assert_eq!(sent.len(), 1, "the outbox entry is enqueued");
    assert_eq!(sent[0].causation_event_id, events[0].event_id);
    assert_eq!(
        result.outbox.len(),
        1,
        "the result carries the enqueued entry"
    );
    assert_eq!(result.outbox[0].message_id, sent[0].message_id);

    let due = store.deadlines(&stream).await;
    assert_eq!(due.len(), 1, "the deadline is registered");
    assert_eq!(due[0].label(), "antwort");

    assert_eq!(
        store.resolves(tenant, "51238696012").await,
        vec![process],
        "the business key resolves to the process"
    );
}

/// A refused batch leaves nothing behind — not the deadline, not the key.
async fn a_refused_batch_lands_nothing<S: Inspect>(store: &S) {
    let tenant = TenantId::new();
    let process = ProcessId::new();
    let stream = StreamId::for_process(tenant, &process);
    store
        .append(AppendBatch::new(
            &stream,
            ExpectedVersion::NoStream,
            &[event(tenant, process)],
        ))
        .await
        .unwrap();

    let deadline = Deadline::new(
        stream.clone(),
        process,
        tenant,
        wid(),
        "antwort",
        OffsetDateTime::UNIX_EPOCH,
    );
    let correlation = CorrelationEntry {
        tenant_id: tenant,
        tag: "51238696012".into(),
        process_id: process,
        identity: ProcessIdentity::new(process, tenant, wid()),
    };
    let outbox = PendingOutbox::new("APERAK", "9900000000001", serde_json::json!({}));
    let effects = [event(tenant, process)];
    let batch = |expected| {
        AppendBatch::new(&stream, expected, &effects)
            .outbox(std::slice::from_ref(&outbox))
            .deadlines(std::slice::from_ref(&deadline))
            .correlations(std::slice::from_ref(&correlation))
    };
    let err = store
        .append(batch(ExpectedVersion::NoStream))
        .await
        .expect_err("a stale expected version is refused");
    assert!(
        matches!(err, EngineError::VersionConflict { .. }),
        "{err:?}"
    );

    assert_eq!(store.load(&stream).await.unwrap().len(), 1);
    assert!(store.outbox().await.is_empty(), "no outbox entry");
    assert!(store.deadlines(&stream).await.is_empty(), "no deadline");
    assert!(store.resolves(tenant, "51238696012").await.is_empty());
    let seen = store.load(&stream).await.unwrap().len() as u64;
    let committed = store
        .append(batch(ExpectedVersion::Exact(seen)))
        .await
        .unwrap();
    assert!(matches!(
        store.append(batch(ExpectedVersion::Exact(seen))).await,
        Err(EngineError::VersionConflict { .. })
    ));
    assert_eq!(store.load(&stream).await.unwrap().len(), 2);
    let entries = store.outbox().await;
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].causation_event_id, committed.events[0].event_id);
    assert_eq!(store.deadlines(&stream).await.len(), 1);
    assert_eq!(store.resolves(tenant, "51238696012").await, [process]);
}

/// An outbox entry needs an event to name as its cause; a batch without one
/// is refused rather than enqueuing a message no event accounts for.
async fn an_outbox_entry_without_an_event_is_refused<S: Inspect>(store: &S) {
    let stream = StreamId::new("process/conformance/no-event");
    let outbox = PendingOutbox::new("APERAK", "9900000000001", serde_json::json!({}));
    store
        .append(
            AppendBatch::new(&stream, ExpectedVersion::NoStream, &[])
                .outbox(std::slice::from_ref(&outbox)),
        )
        .await
        .expect_err("an outbox entry with no event is refused");
    assert!(store.outbox().await.is_empty());
}

async fn loaded_events_keep_append_order<S: Inspect>(store: &S) {
    let tenant = TenantId::new();
    let process = ProcessId::new();
    let stream = StreamId::for_process(tenant, &process);
    for values in [[7, 4], [9, 3]] {
        let batch = values.map(|v| {
            let mut item = event(tenant, process);
            item.payload = serde_json::json!(v);
            item
        });
        store
            .append(AppendBatch::new(&stream, ExpectedVersion::Any, &batch))
            .await
            .unwrap();
    }
    let loaded = store.load(&stream).await.unwrap();
    assert_eq!(
        loaded
            .iter()
            .map(|e| (e.sequence_number, e.payload.as_i64().unwrap()))
            .collect::<Vec<_>>(),
        [(1, 7), (2, 4), (3, 9), (4, 3)]
    );
}

// Delay individual polls as well as the first entry into the store. A seed
// repeats our yields, while the database schedules its own background tasks.
async fn scheduled<F: Future>(seed: u64, operation: F) -> F::Output {
    use rand::{RngExt, SeedableRng, rngs::StdRng};
    use std::{future::poll_fn, pin::pin, task::Poll};
    let mut rng = StdRng::seed_from_u64(seed);
    let mut operation = pin!(operation);
    let mut delay = rng.random_range(0..=3);
    poll_fn(|cx| {
        if delay > 0 {
            delay -= 1;
            cx.waker().wake_by_ref();
            return Poll::Pending;
        }
        delay = rng.random_range(0..=3);
        operation.as_mut().poll(cx)
    })
    .await
}

async fn competing_batches<S: Inspect>(store: &S, seed: u64) {
    let tenant = TenantId::new();
    let process = ProcessId::new();
    let stream = StreamId::for_process(tenant, &process);
    let target = &stream;
    let write = |side: &'static str| async move {
        let mut candidate = event(tenant, process);
        candidate.payload = serde_json::json!(side);
        let message = PendingOutbox::aperak_anerkennung("9900000000002", "9900000000001", side);
        let deadline = Deadline::new(
            target.clone(),
            process,
            tenant,
            wid(),
            side,
            OffsetDateTime::UNIX_EPOCH,
        );
        store
            .append(
                AppendBatch::new(target, ExpectedVersion::NoStream, &[candidate])
                    .outbox(&[message])
                    .deadlines(&[deadline]),
            )
            .await
    };
    let pair =
        tokio::join!(biased; scheduled(seed, write("left")), scheduled(!seed, write("right")));
    let (winner, side) = match pair {
        (Ok(w), Err(EngineError::VersionConflict { .. })) => (w, "left"),
        (Err(EngineError::VersionConflict { .. }), Ok(w)) => (w, "right"),
        _ => panic!("seed {seed}: expected one commit and one version conflict: {pair:?}"),
    };
    let events = store.load(&stream).await.unwrap();
    let sent: Vec<_> = store
        .outbox()
        .await
        .into_iter()
        .filter(|m| m.stream_id == stream)
        .collect();
    let deadlines = store.deadlines(&stream).await;
    assert_eq!(
        (events.len(), sent.len(), deadlines.len()),
        (1, 1, 1),
        "seed {seed}"
    );
    assert_eq!(events[0].payload, side, "seed {seed}");
    assert_eq!(
        sent[0].message_id, winner.outbox[0].message_id,
        "seed {seed}"
    );
    assert_eq!(
        sent[0].causation_event_id, events[0].event_id,
        "seed {seed}"
    );
    assert_eq!(deadlines[0].label(), side, "seed {seed}");
}

async fn competing_acks<O: OutboxStore>(store: &O, seed: u64) {
    let process = ProcessId::new();
    let tenant = TenantId::new();
    let message = || {
        OutboxMessage::new(
            StreamId::for_process(tenant, &process),
            process,
            tenant,
            CorrelationId::new(),
            ConversationId::new(),
            mako_engine::ids::EventId::new(),
            "APERAK",
            "9900000000001",
            serde_json::json!({}),
        )
    };
    let batch = [message(), message()];
    store.enqueue(&batch).await.unwrap();
    let at = batch[0].created_at.max(batch[1].created_at);
    let first = batch[0].message_id;
    let second = batch[1].message_id;
    let (a, b, duplicate) = tokio::join!(biased;
        scheduled(seed, store.acknowledge(first)),
        scheduled(!seed, store.acknowledge(second)),
        scheduled(seed + 100, store.acknowledge(first)),
    );
    for result in [a, b, duplicate] {
        assert!(result.is_ok(), "seed {seed}: {result:?}");
    }
    assert_eq!(store.len().await.unwrap(), 0, "seed {seed}");
    assert!(
        store.pending(2, at).await.unwrap().is_empty(),
        "seed {seed}"
    );
}

async fn boundary_read<D: DeadlineStore>(
    store: &D,
    seed: u64,
    publish: impl AsyncFnOnce(&Deadline) -> Result<(), EngineError>,
) {
    let tenant = TenantId::new();
    let process = ProcessId::new();
    let at = OffsetDateTime::from_unix_timestamp(1_800_000_000).unwrap();
    let deadline = Deadline::new(
        StreamId::for_process(tenant, &process),
        process,
        tenant,
        wid(),
        "boundary",
        at,
    );
    let (write, read) = tokio::join!(biased;
        scheduled(seed, publish(&deadline)),
        scheduled(!seed, store.due_at(2, at)),
    );
    write.unwrap();
    let visible = read.unwrap().deadlines;
    assert!(
        visible.is_empty()
            || (visible.len() == 1 && visible[0].deadline_id() == deadline.deadline_id()),
        "seed {seed}"
    );
    assert!(
        store
            .due_at(2, at - time::Duration::NANOSECOND)
            .await
            .unwrap()
            .deadlines
            .is_empty(),
        "seed {seed}"
    );
    let due = store.due_at(2, at).await.unwrap().deadlines;
    assert_eq!(due.len(), 1, "seed {seed}");
    assert_eq!(due[0].deadline_id(), deadline.deadline_id(), "seed {seed}");
    store.cancel(deadline.deadline_id()).await.unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn seeded_store_interleavings() {
    let memory = InMemoryEventStore::new();
    let outbox = mako_engine::outbox::InMemoryOutboxStore::new();
    let deadlines = mako_engine::deadline::InMemoryDeadlineStore::new();
    let batches = slatedb().await;
    let queues = slatedb().await;
    for seed in 0..8 {
        eprintln!("store interleaving seed {seed}");
        competing_batches(&memory, seed).await;
        competing_batches(&batches, seed).await;
        competing_acks(&outbox, seed).await;
        competing_acks(&queues, seed).await;
        // The memory scheduler owns a separate queue. SlateDB publishes
        // deadlines to its scheduler in the event transaction.
        boundary_read(&deadlines, seed, async |d| deadlines.register(d).await).await;
        boundary_read(&queues.as_deadline_store(), seed, async |d| {
            let events = [event(d.tenant_id(), d.process_id())];
            queues
                .append(
                    AppendBatch::new(d.stream_id(), ExpectedVersion::NoStream, &events)
                        .deadlines(std::slice::from_ref(d)),
                )
                .await?;
            Ok(())
        })
        .await;
    }
}

async fn concurrent_deadline_writes<D: DeadlineStore>(store: &D) {
    let tenant = TenantId::new();
    let process = ProcessId::new();
    let stream = StreamId::for_process(tenant, &process);
    let other = ProcessId::new();
    let other_stream = StreamId::for_process(tenant, &other);
    let at = OffsetDateTime::UNIX_EPOCH;
    for _ in 0..8 {
        let first = Deadline::new(stream.clone(), process, tenant, wid(), "first", at);
        let second = Deadline::new(other_stream.clone(), other, tenant, wid(), "second", at);
        let (left, right) = tokio::join!(store.register(&first), store.register(&second));
        left.unwrap();
        right.unwrap();
        assert_eq!(store.len().await.unwrap(), 2);
        for (id, expected) in [(&stream, &first), (&other_stream, &second)] {
            let entries = store.for_stream(id).await.unwrap();
            assert_eq!(entries.len(), 1);
            assert_eq!(entries[0].deadline_id(), expected.deadline_id());
        }
        let (left, right) = tokio::join!(
            store.cancel(first.deadline_id()),
            store.cancel(second.deadline_id())
        );
        left.unwrap();
        right.unwrap();
        assert_eq!(store.len().await.unwrap(), 0);
        assert!(store.for_stream(&stream).await.unwrap().is_empty());
        assert!(store.for_stream(&other_stream).await.unwrap().is_empty());
        assert!(store.due_at(2, at).await.unwrap().deadlines.is_empty());
    }
}

async fn exact_deadline_and_ack<D: DeadlineStore, O: OutboxStore>(deadlines: &D, outbox: &O) {
    let tenant = TenantId::new();
    let process = ProcessId::new();
    let stream = StreamId::for_process(tenant, &process);
    let at = OffsetDateTime::from_unix_timestamp(1_800_000_000).unwrap();
    let deadline = Deadline::new(stream.clone(), process, tenant, wid(), "antwort", at);
    deadlines.register(&deadline).await.unwrap();
    assert!(
        deadlines
            .due_at(1, at - time::Duration::NANOSECOND)
            .await
            .unwrap()
            .deadlines
            .is_empty()
    );
    assert_eq!(
        deadlines.due_at(1, at).await.unwrap().deadlines[0].deadline_id(),
        deadline.deadline_id()
    );

    let message = OutboxMessage::new(
        stream,
        process,
        tenant,
        CorrelationId::new(),
        ConversationId::new(),
        mako_engine::ids::EventId::new(),
        "APERAK",
        "9900000000001",
        serde_json::json!({}),
    );
    outbox
        .enqueue(std::slice::from_ref(&message))
        .await
        .unwrap();
    assert_eq!(
        outbox.pending(1, message.created_at).await.unwrap()[0].message_id,
        message.message_id
    );
    outbox.acknowledge(message.message_id).await.unwrap();
    outbox.acknowledge(message.message_id).await.unwrap();
    assert!(
        outbox
            .pending(1, message.created_at)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn the_in_memory_store_conforms() {
    concurrent_deadline_writes(&mako_engine::deadline::InMemoryDeadlineStore::new()).await;
    loaded_events_keep_append_order(&InMemoryEventStore::new()).await;
    exact_deadline_and_ack(
        &mako_engine::deadline::InMemoryDeadlineStore::new(),
        &mako_engine::outbox::InMemoryOutboxStore::new(),
    )
    .await;
    a_full_batch_lands_whole(&InMemoryEventStore::new()).await;
    a_refused_batch_lands_nothing(&InMemoryEventStore::new()).await;
    an_outbox_entry_without_an_event_is_refused(&InMemoryEventStore::new()).await;
}

async fn slatedb() -> SlateDbStore {
    SlateDbStore::open_in_memory()
        .await
        .expect("in-memory SlateDB")
}

#[tokio::test]
async fn the_slatedb_store_conforms() {
    let store = slatedb().await;
    concurrent_deadline_writes(&store.as_deadline_store()).await;
    loaded_events_keep_append_order(&store).await;
    exact_deadline_and_ack(&store.as_deadline_store(), &store).await;
    a_full_batch_lands_whole(&slatedb().await).await;
    a_refused_batch_lands_nothing(&slatedb().await).await;
    an_outbox_entry_without_an_event_is_refused(&slatedb().await).await;
}

async fn sweep_append_failures<S: Inspect + Clone>(store: S) {
    use mako_engine::{
        event_store::EventStore as _,
        faulty::{Faulty, Operation},
    };
    let tenant = TenantId::new();
    for nth in 1..=3 {
        let process = ProcessId::new();
        let stream = StreamId::for_process(tenant, &process);
        let faulty = Faulty::new(
            store.clone(),
            Operation::Append,
            std::num::NonZeroUsize::new(nth).unwrap(),
        );
        for step in 1..=3 {
            let events = [event(tenant, process)];
            let entries = [PendingOutbox::aperak_anerkennung(
                "9900000000002",
                "9900000000001",
                "UNH1",
            )];
            let batch = AppendBatch::new(&stream, ExpectedVersion::Exact(step - 1), &events)
                .outbox(&entries);
            let result = faulty.append(batch).await;
            if step == nth as u64 {
                assert!(matches!(result, Err(EngineError::Store { .. })));
                assert_eq!(faulty.stream_version(&stream).await.unwrap(), step - 1);
                let before = store.outbox().await;
                assert_eq!(
                    before.iter().filter(|m| m.stream_id == stream).count() as u64,
                    step - 1
                );
                faulty.append(batch).await.unwrap();
            } else {
                result.unwrap();
            }
            let recorded = store.load(&stream).await.unwrap();
            let sent = store.outbox().await;
            let causes: std::collections::BTreeSet<_> = sent
                .iter()
                .filter(|m| m.stream_id == stream)
                .map(|m| m.causation_event_id)
                .collect();
            assert_eq!(recorded.len() as u64, step);
            assert_eq!(
                sent.iter().filter(|m| m.stream_id == stream).count() as u64,
                step
            );
            assert_eq!(causes, recorded.iter().map(|e| e.event_id).collect());
        }
    }
}

#[tokio::test]
async fn each_failed_append_preserves_the_committed_prefix() {
    sweep_append_failures(InMemoryEventStore::new()).await;
    sweep_append_failures(slatedb().await).await;
}
