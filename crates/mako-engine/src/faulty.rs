//! One-shot failure injection at the store boundary for replay and delivery tests.

use std::{
    num::NonZeroUsize,
    sync::atomic::{AtomicUsize, Ordering},
};

use crate::{
    envelope::EventEnvelope,
    error::EngineError,
    event_store::{AppendBatch, AppendResult, AtomicAppend, EventStore},
    ids::{OutboxMessageId, StreamId},
    outbox::{OutboxMessage, OutboxStore},
};
use time::OffsetDateTime;

/// Fail exactly the selected append or acknowledgement before it reaches the store.
#[derive(Debug)]
pub struct Faulty<S> {
    inner: S,
    operation: Operation,
    remaining: AtomicUsize,
}

/// The operation whose invocations count towards the failure.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Operation {
    /// Persist one complete batch.
    Append,
    /// Remove one delivered outbox message.
    Acknowledge,
}

impl<S> Faulty<S> {
    /// Start counting at one. Reads and unrelated operations never consume the fault.
    #[must_use]
    pub fn new(inner: S, operation: Operation, nth: NonZeroUsize) -> Self {
        Self {
            inner,
            operation,
            remaining: AtomicUsize::new(nth.get()),
        }
    }

    fn fail(&self, operation: Operation) -> bool {
        self.operation == operation
            && self
                .remaining
                .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_sub(1))
                == Ok(1)
    }
}

impl<S: EventStore> EventStore for Faulty<S> {
    async fn load(&self, stream_id: &StreamId) -> Result<Vec<EventEnvelope>, EngineError> {
        self.inner.load(stream_id).await
    }

    async fn load_from(
        &self,
        stream_id: &StreamId,
        from_sequence: u64,
    ) -> Result<Vec<EventEnvelope>, EngineError> {
        self.inner.load_from(stream_id, from_sequence).await
    }

    async fn stream_version(&self, stream_id: &StreamId) -> Result<u64, EngineError> {
        self.inner.stream_version(stream_id).await
    }

    async fn list_streams(&self, prefix: Option<&str>) -> Result<Vec<StreamId>, EngineError> {
        self.inner.list_streams(prefix).await
    }

    async fn list_streams_page(
        &self,
        prefix: Option<&str>,
        cursor: Option<&StreamId>,
        limit: usize,
    ) -> Result<Vec<StreamId>, EngineError> {
        self.inner.list_streams_page(prefix, cursor, limit).await
    }

    async fn fold_stream<T, F>(
        &self,
        stream_id: &StreamId,
        from_sequence: u64,
        initial: T,
        f: F,
    ) -> Result<T, EngineError>
    where
        T: Send,
        F: FnMut(T, EventEnvelope) -> Result<T, EngineError> + Send,
    {
        self.inner
            .fold_stream(stream_id, from_sequence, initial, f)
            .await
    }
}

impl<S: AtomicAppend> AtomicAppend for Faulty<S> {
    async fn append(&self, batch: AppendBatch<'_>) -> Result<AppendResult, EngineError> {
        if self.fail(Operation::Append) {
            return Err(EngineError::store("injected append failure"));
        }
        self.inner.append(batch).await
    }
}

impl<S: OutboxStore> OutboxStore for Faulty<S> {
    async fn enqueue(&self, messages: &[OutboxMessage]) -> Result<(), EngineError> {
        self.inner.enqueue(messages).await
    }

    async fn pending(
        &self,
        limit: usize,
        now: OffsetDateTime,
    ) -> Result<Vec<OutboxMessage>, EngineError> {
        self.inner.pending(limit, now).await
    }

    async fn acknowledge(&self, id: OutboxMessageId) -> Result<(), EngineError> {
        if self.fail(Operation::Acknowledge) {
            return Err(EngineError::outbox("injected acknowledgement failure"));
        }
        self.inner.acknowledge(id).await
    }

    async fn reschedule(
        &self,
        id: OutboxMessageId,
        deliver_after: OffsetDateTime,
    ) -> Result<(), EngineError> {
        self.inner.reschedule(id, deliver_after).await
    }

    async fn record_first_attempt(
        &self,
        id: OutboxMessageId,
        at: OffsetDateTime,
    ) -> Result<Option<OffsetDateTime>, EngineError> {
        self.inner.record_first_attempt(id, at).await
    }

    async fn len(&self) -> Result<usize, EngineError> {
        self.inner.len().await
    }
}
