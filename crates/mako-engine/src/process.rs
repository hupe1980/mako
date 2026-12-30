//! [`Process`] — ergonomic typed handle for a single MaKo process instance.
//!
//! Instead of threading `stream_id`, `workflow_id`, `tenant_id`, and a store
//! reference through every call to the write path, bind them once into a
//! `Process<W, S>` and call [`run`] / [`state`] directly.
//!
//! # Starting a new process
//!
//! ```rust,ignore
//! use mako_engine::{
//!     event_store::InMemoryEventStore,
//!     ids::TenantId,
//!     process::Process,
//!     version::WorkflowId,
//! };
//!
//! let store = InMemoryEventStore::new();
//! let process = Process::<MyWorkflow, _>::new(
//!     store,
//!     TenantId::new(),
//!     WorkflowId::new("my-workflow", "FV2024-10-01"),
//! );
//!
//! let envelopes = process.run(my_command, RunOptions::system()).await?;
//! let current   = process.state().await?;
//! ```
//!
//! # Resuming an existing process
//!
//! ```rust,ignore
//! let process = Process::<MyWorkflow, _>::from_stream(
//!     store, stream_id, process_id, tenant_id, workflow_id,
//! );
//! ```
//!
//! [`run`]: Process::run
//! [`state`]: Process::state

use std::marker::PhantomData;

use crate::{
    envelope::{Akteur, EventEnvelope},
    error::EngineError,
    event_store::AtomicAppend,
    event_store::EventStore,
    ids::{ProcessId, ProcessIdentity, StreamId, TenantId},
    snapshot::{NoSnapshot, Snapshot, SnapshotStore},
    version::WorkflowId,
    workflow::{CommandContext, Workflow, decide_and_append},
};

// ── Process ───────────────────────────────────────────────────────────────────

/// An ergonomic typed handle for a single MaKo process instance.
///
/// `Process` bundles the [`StreamId`], [`ProcessId`], [`TenantId`],
/// [`WorkflowId`], and event store into a single owned value so callers do not
/// need to pass them on every command dispatch.
///
/// ## Generic parameters
///
/// - `W` — the [`Workflow`] implementation. In practice this is a zero-size
///   marker struct; the type parameter carries the domain logic as associated
///   types.
/// - `S` — the [`EventStore`] backend. `InMemoryEventStore` (requires `testing` feature) is the default
///   for tests; production deployments wrap a persistent backend in
///   [`Arc`][std::sync::Arc] and use `Process<W, Arc<MyStore>>`.
///
/// ## Clone semantics
///
/// If `S: Clone` (e.g. `InMemoryEventStore` (requires `testing` feature) or `Arc<…>`), `Process` is also
/// `Clone` and all clones share the same underlying storage.
#[expect(
    clippy::struct_field_names,
    reason = "`process_id` and `stream_id` name engine-layer concepts, not redundant prefixes"
)]
pub struct Process<W: Workflow, S: EventStore> {
    stream_id: StreamId,
    process_id: ProcessId,
    tenant_id: TenantId,
    workflow_id: WorkflowId,
    rolle: Option<Box<str>>,
    store: S,
    _phantom: PhantomData<fn() -> W>,
}

impl<W: Workflow, S: EventStore> Process<W, S> {
    /// Create a fresh process instance.
    ///
    /// Generates a new [`ProcessId`] and derives the [`StreamId`] from
    /// `tenant_id` and `process_id` (`process/{tenant_id}/{process_id}`).
    /// Use this when starting a new MaKo process
    /// (e.g. on receipt of the first inbound UTILMD Lieferbeginn).
    #[must_use]
    pub fn new(store: S, tenant_id: TenantId, workflow_id: WorkflowId) -> Self {
        let process_id = ProcessId::new();
        let stream_id = StreamId::for_process(tenant_id, &process_id);
        Self {
            stream_id,
            process_id,
            tenant_id,
            workflow_id,
            rolle: None,
            store,
            _phantom: PhantomData,
        }
    }

    /// The process under `process_id` instead of a fresh one — for a caller that
    /// must find the same stream when it repeats its request.
    #[must_use]
    pub fn with_process_id(mut self, process_id: ProcessId) -> Self {
        self.stream_id = StreamId::for_process(self.tenant_id, &process_id);
        self.process_id = process_id;
        self
    }

    /// The process acting in `rolle` — recorded on its identity, which the
    /// spawn writes with its first events.
    #[must_use]
    pub fn with_rolle(mut self, rolle: Option<Box<str>>) -> Self {
        self.rolle = rolle;
        self
    }

    /// Attach to an existing process stream.
    ///
    /// Use this on service restart or when routing an inbound message to an
    /// already-running process whose identifiers were previously persisted.
    #[must_use]
    pub fn from_stream(
        store: S,
        stream_id: StreamId,
        process_id: ProcessId,
        tenant_id: TenantId,
        workflow_id: WorkflowId,
    ) -> Self {
        Self {
            stream_id,
            process_id,
            tenant_id,
            workflow_id,
            rolle: None,
            store,
            _phantom: PhantomData,
        }
    }

    /// The event stream identifier for this process.
    #[must_use]
    pub fn stream_id(&self) -> &StreamId {
        &self.stream_id
    }

    /// The stable process identifier.
    #[must_use]
    pub fn process_id(&self) -> ProcessId {
        self.process_id
    }

    /// The tenant that owns this process.
    #[must_use]
    pub fn tenant_id(&self) -> TenantId {
        self.tenant_id
    }

    /// The workflow version under which this process was created.
    #[must_use]
    pub fn workflow_id(&self) -> &WorkflowId {
        &self.workflow_id
    }

    /// Return a serializable value bundle of all four process identifiers.
    ///
    /// Persist this to a routing table (e.g. keyed by `conversation_id` or
    /// `correlation_id`) so inbound messages can be routed to the correct
    /// running process without the caller needing to manage four separate
    /// fields.
    ///
    /// Use [`Process::from_identity`] to re-attach to the same process stream
    /// on a subsequent request.
    ///
    /// ```rust,ignore
    /// let id = process.identity();
    /// routing_table.insert(conv_id, id.clone());
    ///
    /// // Later, on a subsequent inbound message:
    /// let id = routing_table.get(&conv_id)?;
    /// let process = Process::<MyWorkflow, _>::from_identity(store, id);
    /// ```
    #[must_use]
    pub fn identity(&self) -> ProcessIdentity {
        ProcessIdentity::new(self.process_id, self.tenant_id, self.workflow_id.clone())
            .with_rolle(self.rolle.clone())
    }

    /// Build a [`CommandContext`] for an inbound EDIFACT message dispatch.
    ///
    /// Derives a **deterministic** [`CorrelationId`] from `interchange_ref`
    /// (UUID v5) so repeated dispatches of the same EDIFACT message — e.g.
    /// AS4 retransmissions or idempotent REST replays — produce the same
    /// correlation root. This makes EDIFACT-level idempotency observable in
    /// distributed traces without any extra dedup logic at the engine level.
    ///
    /// Pass it to [`RunOptions::context`] when you need to propagate
    /// EDIFACT correlation metadata into the event stream. The returned
    /// context is passed to [`Process::run`] through the options.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let process = ctx.resume::<GpkeSupplierChangeWorkflow>(identity);
    /// let cmd_ctx = process.context_for_inbound(&utilmd_interchange_ref);
    /// process.run(command, RunOptions::system().context(cmd_ctx)).await?;
    /// ```
    ///
    /// [`CorrelationId`]: crate::ids::CorrelationId
    #[must_use]
    pub fn context_for_inbound(&self, interchange_ref: &str) -> CommandContext {
        CommandContext::new(self.tenant_id, self.process_id, self.workflow_id.clone())
            .with_correlation(crate::ids::CorrelationId::from_interchange_ref(
                interchange_ref,
            ))
    }

    /// Attach to an existing process stream from a previously persisted
    /// [`ProcessIdentity`].
    ///
    /// This is the companion to [`Process::identity`]: look up the identity
    /// from your routing table and call `from_identity` to get a live
    /// `Process` handle bound to `store`.
    #[must_use]
    pub fn from_identity(store: S, identity: ProcessIdentity) -> Self {
        Self {
            stream_id: identity.stream_id().clone(),
            process_id: identity.process_id,
            tenant_id: identity.tenant_id,
            workflow_id: identity.workflow_id,
            rolle: identity.rolle,
            store,
            _phantom: PhantomData,
        }
    }

    /// Return the number of events currently in the stream.
    ///
    /// Uses [`EventStore::stream_version`] for an efficient O(1) metadata
    /// query on backends that override it. Falls back to loading all events
    /// on stores that use the default implementation.
    ///
    /// Use this to decide whether to take a snapshot — e.g. with
    /// [`Snapshot::should_take`]:
    ///
    /// ```rust,ignore
    /// if Snapshot::should_take(process.event_count().await?, 100) {
    ///     process.take_snapshot(&snap_store, 100).await?;
    /// }
    /// ```
    ///
    /// # Errors
    ///
    /// Returns [`EngineError::Store`] on storage failures.
    ///
    /// [`Snapshot::should_take`]: crate::snapshot::Snapshot::should_take
    pub async fn event_count(&self) -> Result<u64, EngineError> {
        self.store.stream_version(&self.stream_id).await
    }

    /// Reconstruct the current workflow state by replaying all persisted events.
    ///
    /// This is a **read-only** operation — it loads events but does not
    /// acquire any write lock or check optimistic concurrency. Use it to:
    ///
    /// - Inspect process status in tests without dispatching a command.
    /// - Build a diagnostic snapshot for observability or health checks.
    /// - Answer a query that needs the full typed state.
    ///
    /// To accelerate replay for long-lived streams, use
    /// [`Process::state_with_snapshot`] instead.
    ///
    /// # Errors
    ///
    /// - [`EngineError::Store`] on storage failures.
    /// - [`EngineError::Deserialization`] when a stored event cannot be decoded
    ///   into `W::Event`.
    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(skip(self), fields(
            workflow = %self.workflow_id,
            stream_id = %self.stream_id,
        ))
    )]
    pub async fn state(&self) -> Result<W::State, EngineError> {
        Ok(self.fold_state(W::State::default(), 0).await?.0)
    }

    async fn fold_state(
        &self,
        state: W::State,
        after: u64,
    ) -> Result<(W::State, u64), EngineError> {
        self.store
            .fold_stream(&self.stream_id, after, (state, after), |(state, _), env| {
                let event = W::decode_event(&env.event_type, env.schema_version, env.payload)?;
                Ok((W::apply(state, &event), env.sequence_number))
            })
            .await
    }

    // ── Snapshot-aware state reconstruction ──────────────────────────────────

    /// Reconstruct current state using a snapshot as the starting point.
    ///
    /// Loads the most recent snapshot for this stream from `snap_store`. If
    /// one exists, deserializes it into `W::State` and then replays only
    /// events appended **after** the snapshot's `sequence_number`
    /// (O(k) instead of O(n)). Falls back to full replay when no snapshot
    /// exists.
    ///
    /// ## When to use
    ///
    /// Use this instead of [`Process::state`] for long-lived processes where
    /// the event count grows large. Pair it with [`Process::take_snapshot`]
    /// to keep the snapshot store current after each command.
    ///
    /// ## Schema version compatibility
    ///
    /// Snapshots whose `state` field cannot be deserialized into `W::State`
    /// (e.g. after a breaking state schema change) will return
    /// [`EngineError::Deserialization`]. In that case, fall back to
    /// [`Process::state`] (full replay) and take a fresh snapshot.
    ///
    /// # Errors
    ///
    /// - [`EngineError::Store`] on snapshot or event storage failures.
    /// - [`EngineError::Deserialization`] when the snapshot state or a tail
    ///   event cannot be decoded.
    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(skip(self, snap_store), fields(
            workflow = %self.workflow_id,
            stream_id = %self.stream_id,
        ))
    )]
    pub async fn state_with_snapshot<Snap: SnapshotStore>(
        &self,
        snap_store: &Snap,
    ) -> Result<W::State, EngineError>
    where
        W::State: serde::de::DeserializeOwned,
    {
        let maybe_snap = snap_store.load(&self.stream_id).await?;

        let (initial_state, from_sequence) = match maybe_snap {
            Some(snap) => {
                if snap.state_schema_version == W::state_schema_version() {
                    let state = serde_json::from_value::<W::State>(snap.state)
                        .map_err(|e| EngineError::Deserialization(e.to_string()))?;
                    (state, snap.sequence_number)
                } else {
                    // Schema version mismatch: discard the stale snapshot and
                    // fall back to full replay. The caller should take a fresh
                    // snapshot after this reconstruction completes.
                    tracing::warn!(
                        expected = W::state_schema_version(),
                        actual   = snap.state_schema_version,
                        stream_id = %self.stream_id,
                        "snapshot schema version mismatch; falling back to full replay"
                    );
                    (W::State::default(), 0)
                }
            }
            None => (W::State::default(), 0),
        };

        Ok(self.fold_state(initial_state, from_sequence).await?.0)
    }

    /// Reconstruct current state and save a snapshot if the event-count
    /// threshold is reached.
    ///
    /// Checks [`Snapshot::should_take`] with `interval`. When at least
    /// `interval` new events have accumulated since the last snapshot,
    /// reconstructs state via full replay, serializes it, and calls
    /// [`SnapshotStore::save`].
    ///
    /// Returns `true` when a snapshot was taken, `false` when the threshold
    /// was not reached or `interval` is `0`.
    ///
    /// ## Integration pattern
    ///
    /// ```rust,ignore
    /// // After every successful command:
    /// process.run(command, RunOptions::system()).await?;
    /// process.take_snapshot(&snap_store, 100).await?;
    ///
    /// // On the read path — O(k) instead of O(n):
    /// let state = process.state_with_snapshot(&snap_store).await?;
    /// ```
    ///
    /// # Errors
    ///
    /// - [`EngineError::Store`] on snapshot storage failures.
    /// - [`EngineError::Serialization`] when the state cannot be JSON-encoded.
    /// - [`EngineError::Deserialization`] when a stored event cannot be decoded.
    ///
    /// [`Snapshot::should_take`]: crate::snapshot::Snapshot::should_take
    pub async fn take_snapshot<Snap: SnapshotStore>(
        &self,
        snap_store: &Snap,
        interval: u64,
    ) -> Result<bool, EngineError>
    where
        W::State: serde::Serialize,
    {
        let count = self.event_count().await?;
        // Load the last snapshot (if any) to get its sequence number.
        let last_snap_seq = snap_store
            .load(&self.stream_id)
            .await?
            .map_or(0, |s| s.sequence_number);
        if !Snapshot::should_take(count, last_snap_seq, interval) {
            return Ok(false);
        }
        // A concurrent append can land between the interval check and the fold.
        let (state, through) = self.fold_state(W::State::default(), 0).await?;
        let payload =
            serde_json::to_value(&state).map_err(|e| EngineError::Serialization(e.to_string()))?;
        let snap = Snapshot::new(
            self.stream_id.clone(),
            through,
            W::state_schema_version(),
            payload,
        );
        snap_store.save(&snap).await?;
        Ok(true)
    }

    // ── Running a command ────────────────────────────────────────────────────

    /// Run `command` and persist everything it produces in one atomic write.
    ///
    /// The one way a command reaches a process. The state is replayed, the
    /// workflow handles the command, and its events, outbox entries and
    /// deadlines — with the extra deadlines and correlation entries `opts`
    /// carries — land in one [`AtomicAppend::append`], or none does. Nothing a
    /// workflow returns can be dropped by the choice of call, because there is
    /// no other call.
    ///
    /// A [`VersionConflict`] is retried up to [`RunOptions::attempts`] times,
    /// each attempt on freshly replayed state after a jittered back-off: the
    /// conflicting write may change what `handle` decides. Every attempt
    /// carries the same [`CommandContext`], so the correlation root does not
    /// depend on the retry count.
    ///
    /// ```rust,ignore
    /// let ran = process.run(command, RunOptions::system()).await?;
    ///
    /// // A spawn: the process's Frist and business key in the same write.
    /// process
    ///     .run(command, RunOptions::system().deadlines(&frist).correlations(&keys))
    ///     .await?;
    /// ```
    ///
    /// # Errors
    ///
    /// - [`EngineError::VersionConflict`] — every attempt lost the race.
    /// - [`EngineError::Workflow`] — the workflow rejected the command.
    /// - [`EngineError::UnownedDeadlineLabel`] — a deadline under a label the
    ///   workflow does not own.
    /// - [`EngineError::UnrecordedEffect`] — an outbox entry or deadline
    ///   without an event.
    /// - [`EngineError::Deserialization`] — a stored event cannot be decoded.
    /// - Storage errors from the store; nothing was written.
    ///
    /// [`VersionConflict`]: EngineError::VersionConflict
    /// [`AtomicAppend::append`]: crate::event_store::AtomicAppend::append
    #[cfg_attr(
        feature = "tracing",
        tracing::instrument(skip(self, command, opts), fields(
            workflow = %self.workflow_id,
            process_id = %self.process_id,
            stream_id = %self.stream_id,
        ))
    )]
    pub async fn run<Snap>(
        &self,
        command: W::Command,
        opts: RunOptions<'_, Snap>,
    ) -> Result<RunOutcome, EngineError>
    where
        S: AtomicAppend,
        Snap: SnapshotAfterRun<W>,
    {
        let ran = self
            .decide_and_run(&mut move |_: &W::State| Some(command.clone()), opts, None)
            .await?;
        Ok(ran.unwrap_or_default())
    }

    /// Run the command [`Workflow::on_deadline`] decides for a fired deadline.
    ///
    /// The deadline-shaped entry to [`Process::run`]: the same write, the same
    /// options, the same retry — only the command is not the caller's but the
    /// workflow's own, decided on the current state. A label outside
    /// [`Workflow::DEADLINE_LABELS`] — a delivery window, or a label the
    /// workflow never registered — is answered `Ok(None)` without consulting
    /// the hook.
    ///
    /// Every attempt replays the state and asks `on_deadline` again: the write
    /// that caused a conflict may be the very answer that closed the window, and
    /// a decision taken on the stale state would act on it anyway.
    ///
    /// Returns `Ok(Some(_))` when the hook acted and `Ok(None)` when the label
    /// is not the workflow's or the window was already closed. The events are
    /// stamped [`Akteur::System`] whatever actor `opts` names.
    ///
    /// # Errors
    ///
    /// As [`Process::run`].
    ///
    /// [`Workflow::on_deadline`]: crate::workflow::Workflow::on_deadline
    /// [`Workflow::DEADLINE_LABELS`]: crate::workflow::Workflow::DEADLINE_LABELS
    pub async fn run_timeout<Snap>(
        &self,
        deadline: &crate::deadline::Deadline,
        opts: RunOptions<'_, Snap>,
    ) -> Result<Option<RunOutcome>, EngineError>
    where
        S: AtomicAppend,
        Snap: SnapshotAfterRun<W>,
    {
        deadline.check_owner(
            &self.stream_id,
            self.process_id,
            self.tenant_id,
            &self.workflow_id,
        )?;
        if !W::DEADLINE_LABELS.contains(&deadline.label()) {
            return Ok(None);
        }
        // A fired deadline is the system's act, whoever registered it.
        let opts = RunOptions {
            akteur: Akteur::System,
            ..opts
        };
        // A Frist announces its lapse: the notice rides the write the
        // workflow's lapse makes, and only that one — a closed window decides
        // nothing and writes nothing.
        self.decide_and_run(
            &mut |state: &W::State| W::on_deadline(deadline, state),
            opts,
            Some(deadline),
        )
        .await
    }

    /// The loop both entries share: decide on fresh state, append, retry a
    /// version conflict, then take the snapshot `opts` asks for.
    async fn decide_and_run<Snap>(
        &self,
        decide: &mut (impl FnMut(&W::State) -> Option<W::Command> + Send),
        opts: RunOptions<'_, Snap>,
        fired: Option<&crate::deadline::Deadline>,
    ) -> Result<Option<RunOutcome>, EngineError>
    where
        S: AtomicAppend,
        Snap: SnapshotAfterRun<W>,
    {
        // Pinned before the loop: every attempt shares one correlation root.
        let ctx = opts.context.clone().unwrap_or_else(|| {
            CommandContext::new(self.tenant_id, self.process_id, self.workflow_id.clone())
        });
        let attempts = opts.attempts.max(1);
        let lapse = fired
            .filter(|d| W::FRIST_LABELS.contains(&d.label()))
            .map(lapse_notice);
        let mut attempt = 0;
        let decided = loop {
            // State is replayed from the log on every attempt. Never carry it
            // across attempts: the winning writer's events must be visible to
            // the retry, or it decides on a state that no longer exists.
            match decide_and_append::<W, S>(
                &self.store,
                &self.stream_id,
                &ctx,
                decide,
                crate::workflow::AppendExtras {
                    deadlines: opts.deadlines,
                    delivery_windows: opts.delivery_windows,
                    correlations: opts.correlations,
                    received_at: opts.received_at,
                    receipt_key: opts.receipt_key,
                    acknowledgement: opts.acknowledgement,
                    lapse: lapse.as_ref(),
                    fired,
                    akteur: &opts.akteur,
                    intern: opts.intern,
                },
            )
            .await
            {
                Err(e) if e.is_version_conflict() && attempt + 1 < attempts => {
                    // Back off before re-reading: several writers on one
                    // Marktlokation would otherwise spin against each other and
                    // spend the budget in a few milliseconds. Uniform in
                    // [0, 10 ms × attempt], capped at 80 ms, from the OS CSPRNG
                    // so two writers that collided do not re-collide.
                    let window_ms: u64 = (10 * (u64::from(attempt) + 1)).min(80);
                    let jitter_ms = rand::random::<u64>() % window_ms;
                    tokio::time::sleep(std::time::Duration::from_millis(jitter_ms)).await;
                    attempt += 1;
                }
                other => break other?,
            }
        };
        let Some((appended, deadlines)) = decided else {
            return Ok(None);
        };

        let snapshot_taken = match opts.snapshot {
            Some((snap_store, interval)) if interval > 0 => {
                // A snapshot accelerates reads; it is not part of the write's
                // durability. The write has committed, so a failed snapshot is
                // reported, never returned as the command's failure — a caller
                // retrying it would run the command twice.
                match snap_store.snapshot_after(self, interval).await {
                    Ok(taken) => taken,
                    Err(e) => {
                        tracing::warn!(
                            process_id = %self.process_id,
                            error = %e,
                            "snapshot after a committed command failed (non-fatal — replay is slower)",
                        );
                        false
                    }
                }
            }
            _ => false,
        };

        Ok(Some(RunOutcome {
            events: appended.events,
            outbox: appended.outbox,
            deadlines,
            snapshot_taken,
        }))
    }
}

// ── SnapshotAfterRun ──────────────────────────────────────────────────────────

/// A snapshot store [`RunOptions::snapshot`] can name.
///
/// Implemented for every [`SnapshotStore`] — which needs the state to
/// serialise — and for [`NoSnapshot`], which needs nothing, so a workflow
/// whose state is never snapshotted still runs.
#[expect(
    async_fn_in_trait,
    reason = "the trait is implemented and awaited within this workspace, where the future's Send bound is known"
)]
pub trait SnapshotAfterRun<W: Workflow> {
    /// Snapshot `process` into `self` when `interval` events have accumulated.
    ///
    /// # Errors
    ///
    /// As [`Process::take_snapshot`].
    async fn snapshot_after<S: EventStore>(
        &self,
        process: &Process<W, S>,
        interval: u64,
    ) -> Result<bool, EngineError>;
}

impl<W: Workflow> SnapshotAfterRun<W> for NoSnapshot {
    async fn snapshot_after<S: EventStore>(
        &self,
        _process: &Process<W, S>,
        _interval: u64,
    ) -> Result<bool, EngineError> {
        match *self {}
    }
}

impl<W, T> SnapshotAfterRun<W> for T
where
    W: Workflow,
    W::State: serde::Serialize,
    T: SnapshotStore,
{
    async fn snapshot_after<S: EventStore>(
        &self,
        process: &Process<W, S>,
        interval: u64,
    ) -> Result<bool, EngineError> {
        process.take_snapshot(self, interval).await
    }
}

// ── RunOptions ────────────────────────────────────────────────────────────────

/// How [`Process::run`] runs a command: everything that is an option rather
/// than a different method.
///
/// ```rust,ignore
/// RunOptions::system()                           // 3 attempts, fresh context, Akteur::System
///     .context(ctx)                              // propagate an inbound correlation
///     .deadlines(&spawn_frist)                   // caller-computed Fristen
///     .correlations(&business_keys)              // index the process in the same write
///     .snapshot(&snap_store, 100)                // snapshot every 100 events
/// ```
#[derive(Debug)]
#[must_use = "RunOptions does nothing until passed to Process::run"]
pub struct RunOptions<'a, Snap = NoSnapshot> {
    context: Option<CommandContext>,
    attempts: u32,
    deadlines: &'a [crate::deadline::Deadline],
    delivery_windows: &'a [crate::deadline::Deadline],
    correlations: &'a [crate::event_store::CorrelationEntry],
    received_at: Option<time::OffsetDateTime>,
    receipt_key: Option<&'a str>,
    acknowledgement: Option<&'a crate::outbox::PendingOutbox>,
    snapshot: Option<(&'a Snap, u64)>,
    akteur: Akteur,
    intern: bool,
}

/// The attempts [`RunOptions::by`] allows a command before a version
/// conflict is returned.
pub const DEFAULT_ATTEMPTS: u32 = 3;

impl RunOptions<'_, NoSnapshot> {
    /// Run on behalf of `akteur`: [`DEFAULT_ATTEMPTS`] attempts, a fresh
    /// [`CommandContext`], no extra deadlines or correlation entries, no
    /// snapshot.
    ///
    /// There is no actor-less constructor: every event names who caused it.
    pub fn by(akteur: Akteur) -> Self {
        Self {
            context: None,
            attempts: DEFAULT_ATTEMPTS,
            deadlines: &[],
            delivery_windows: &[],
            correlations: &[],
            received_at: None,
            receipt_key: None,
            acknowledgement: None,
            snapshot: None,
            akteur,
            intern: false,
        }
    }

    /// [`by`](Self::by) [`Akteur::System`] — an inbound message, a fired
    /// deadline or a module's own follow-up.
    pub fn system() -> Self {
        Self::by(Akteur::System)
    }
}

impl<'a, Snap> RunOptions<'a, Snap> {
    /// Stamp the events with `ctx` — e.g. one from
    /// [`Process::context_for_inbound`] or [`CommandContext::from_envelope`] —
    /// instead of a fresh correlation root.
    pub fn context(mut self, ctx: CommandContext) -> Self {
        self.context = Some(ctx);
        self
    }

    /// Allow `attempts` tries against a version conflict. `0` is read as `1`.
    pub fn attempts(mut self, attempts: u32) -> Self {
        self.attempts = attempts;
        self
    }

    /// Register `deadlines` in the same write as the command's events, beside
    /// those `handle` returns. Each label must be one the workflow owns.
    pub fn deadlines(mut self, deadlines: &'a [crate::deadline::Deadline]) -> Self {
        self.deadlines = deadlines;
        self
    }

    /// Register each of `windows` in the same write **only when** the command
    /// enqueues a message that discharges it
    /// ([`mako_fristen::discharges_delivery_window`]).
    ///
    /// The shape of a delivery window owed only when its message is: a Gas
    /// APERAK is sent for a Verarbeitbarkeitsfehler alone (APERAK AHB 1.1
    /// Kap. 2.3), so a window registered on a processable message would fire on
    /// the healthy path and report a breach nobody is in. Each must be a
    /// delivery window ([`mako_fristen::is_delivery_window`]).
    pub fn delivery_windows(mut self, windows: &'a [crate::deadline::Deadline]) -> Self {
        self.delivery_windows = windows;
        self
    }

    /// The instant the door received the inbound message this command carries.
    ///
    /// Every outbox entry the command enqueues reports an occurrence of that
    /// instant ([`PendingOutbox::occurred_at`]) — the CloudEvent `time` a
    /// consumer counts an arrival-anchored Frist from — unless the workflow
    /// set its own.
    ///
    /// [`PendingOutbox::occurred_at`]: crate::outbox::PendingOutbox::occurred_at
    pub fn received_at(mut self, received_at: time::OffsetDateTime) -> Self {
        self.received_at = Some(received_at);
        self
    }

    /// Identify the first transport receipt for this market message.
    pub fn receipt_key(mut self, key: Option<&'a str>) -> Self {
        self.receipt_key = key;
        self
    }

    /// Mark the run's message events as passed between two of the
    /// deployment's own Marktrollen — delivered in-process, not over AS4.
    pub fn intern(mut self, intern: bool) -> Self {
        self.intern = intern;
        self
    }

    /// Enqueue `ack` in the same write when the command records events and
    /// enqueues no message of `ack`'s type itself — the acknowledgement a host
    /// owes every processable message it receives, which a workflow that
    /// answers with its own (an Ablehnung, a decided Anerkennung) supersedes.
    ///
    /// A command that records nothing writes nothing, so it acknowledges
    /// nothing either.
    pub fn acknowledgement(mut self, ack: &'a crate::outbox::PendingOutbox) -> Self {
        self.acknowledgement = Some(ack);
        self
    }

    /// [`acknowledgement`](Self::acknowledgement) when there is one.
    pub fn acknowledgement_opt(mut self, ack: Option<&'a crate::outbox::PendingOutbox>) -> Self {
        self.acknowledgement = ack;
        self
    }

    /// Index the process under `correlations` in the same write — the spawn
    /// shape: a process its counterparty's reply cannot find is not running.
    pub fn correlations(
        mut self,
        correlations: &'a [crate::event_store::CorrelationEntry],
    ) -> Self {
        self.correlations = correlations;
        self
    }

    /// After the write, snapshot the state into `store` once `interval`
    /// events have accumulated since the last snapshot.
    pub fn snapshot<S2: SnapshotStore>(self, store: &'a S2, interval: u64) -> RunOptions<'a, S2> {
        RunOptions {
            context: self.context,
            attempts: self.attempts,
            deadlines: self.deadlines,
            delivery_windows: self.delivery_windows,
            correlations: self.correlations,
            received_at: self.received_at,
            receipt_key: self.receipt_key,
            acknowledgement: self.acknowledgement,
            snapshot: Some((store, interval)),
            akteur: self.akteur,
            intern: self.intern,
        }
    }
}

// ── RunOutcome ────────────────────────────────────────────────────────────────

/// What one [`Process::run`] wrote.
///
/// Dereferences to the persisted events, so `outcome.len()`, indexing and
/// iteration read the events directly.
#[derive(Debug, Clone, Default)]
pub struct RunOutcome {
    /// The persisted events, stamped by the store. Empty when the command
    /// changed nothing.
    pub events: Vec<EventEnvelope>,
    /// The outbox entries enqueued with them, as the store materialised them.
    pub outbox: Vec<crate::outbox::OutboxMessage>,
    /// The deadlines registered with them — the caller's and the workflow's.
    pub deadlines: Vec<crate::deadline::Deadline>,
    /// Whether a snapshot was taken after the write.
    pub snapshot_taken: bool,
}

impl std::ops::Deref for RunOutcome {
    type Target = [EventEnvelope];

    fn deref(&self) -> &Self::Target {
        &self.events
    }
}

impl IntoIterator for RunOutcome {
    type Item = EventEnvelope;
    type IntoIter = std::vec::IntoIter<EventEnvelope>;

    fn into_iter(self) -> Self::IntoIter {
        self.events.into_iter()
    }
}

impl<'a> IntoIterator for &'a RunOutcome {
    type Item = &'a EventEnvelope;
    type IntoIter = std::slice::Iter<'a, EventEnvelope>;

    fn into_iter(self) -> Self::IntoIter {
        self.events.iter()
    }
}

impl<W: Workflow, S: EventStore + Clone> Clone for Process<W, S> {
    fn clone(&self) -> Self {
        Self {
            stream_id: self.stream_id.clone(),
            process_id: self.process_id,
            tenant_id: self.tenant_id,
            workflow_id: self.workflow_id.clone(),
            rolle: self.rolle.clone(),
            store: self.store.clone(),
            _phantom: PhantomData,
        }
    }
}

impl<W: Workflow, S: EventStore + std::fmt::Debug> std::fmt::Debug for Process<W, S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Process")
            .field("stream_id", &self.stream_id)
            .field("process_id", &self.process_id)
            .field("workflow_id", &self.workflow_id)
            .finish_non_exhaustive()
    }
}

// ── Unit tests ────────────────────────────────────────────────────────────────

/// The `AntwortfristAbgelaufen` ERP notice of a lapsed Frist: the label and
/// the deadline it names. It addresses no Marktpartner — the ERP worker owns
/// the message type, never a wire transport.
fn lapse_notice(deadline: &crate::deadline::Deadline) -> crate::outbox::PendingOutbox {
    crate::outbox::PendingOutbox::new(
        crate::erp::LAPSE_NOTICE,
        "",
        serde_json::json!({
            "deadline_label": deadline.label(),
            "deadline_id": deadline.deadline_id(),
            "due_at": deadline
                .due_at()
                .format(&time::format_description::well_known::Rfc3339)
                .ok(),
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event_store::AppendBatch;
    use crate::{
        envelope::NewEvent,
        error::WorkflowError,
        event_store::{ExpectedVersion, InMemoryEventStore},
        ids::{ConversationId, CorrelationId, TenantId},
        snapshot::{InMemorySnapshotStore, NoopSnapshotStore},
        version::WorkflowId,
        workflow::{CommandPayload, EventPayload},
    };

    // ── Minimal test workflow ─────────────────────────────────────────────────

    #[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
    enum CounterEvent {
        Incremented { by: u32 },
        Reset,
    }

    impl EventPayload for CounterEvent {
        fn event_type(&self) -> &'static str {
            match self {
                Self::Incremented { .. } => "Incremented",
                Self::Reset => "Reset",
            }
        }
    }

    #[derive(Debug, Clone)]
    enum CounterCommand {
        Increment { by: u32 },
        Reset,
    }

    impl CommandPayload for CounterCommand {}

    #[derive(Debug, Default, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
    struct CounterState {
        value: u32,
    }

    struct CounterWorkflow;

    #[test]
    fn the_default_event_reader_requires_version_one() {
        let wire = serde_json::to_value(CounterEvent::Incremented { by: 3 }).unwrap();
        assert_eq!(
            CounterWorkflow::decode_event("Incremented", 1, wire.clone()).unwrap(),
            CounterEvent::Incremented { by: 3 }
        );
        for version in [0, 2] {
            assert!(CounterWorkflow::decode_event("Incremented", version, wire.clone()).is_err());
        }
    }

    #[test]
    fn replay_requires_the_envelope_to_name_the_decoded_event() {
        let wire = serde_json::to_value(CounterEvent::Incremented { by: 3 }).unwrap();
        let err = CounterWorkflow::decode_event("Reset", 1, wire).unwrap_err();
        assert!(matches!(err, EngineError::Deserialization(message)
            if message == "stored event Reset decodes as Incremented"));
    }

    impl Workflow for CounterWorkflow {
        type State = CounterState;
        type Event = CounterEvent;
        type Command = CounterCommand;

        fn apply(mut state: CounterState, event: &CounterEvent) -> CounterState {
            match event {
                CounterEvent::Incremented { by } => state.value += by,
                CounterEvent::Reset => state.value = 0,
            }
            state
        }

        fn handle(
            _state: &CounterState,
            command: CounterCommand,
        ) -> Result<crate::workflow::WorkflowOutput<CounterEvent>, WorkflowError> {
            Ok(match command {
                CounterCommand::Increment { by } => vec![CounterEvent::Incremented { by }].into(),
                CounterCommand::Reset => vec![CounterEvent::Reset].into(),
            })
        }
    }

    fn make_process() -> Process<CounterWorkflow, InMemoryEventStore> {
        Process::new(
            InMemoryEventStore::new(),
            TenantId::new(),
            WorkflowId::new("counter", "FV2024-10-01"),
        )
    }

    // ── run + state round-trip ────────────────────────────────────────────────

    #[tokio::test]
    async fn run_then_state_round_trip() {
        let p = make_process();

        p.run(CounterCommand::Increment { by: 3 }, RunOptions::system())
            .await
            .unwrap();
        p.run(CounterCommand::Increment { by: 7 }, RunOptions::system())
            .await
            .unwrap();

        let state = p.state().await.unwrap();
        assert_eq!(state.value, 10);
    }

    #[tokio::test]
    async fn event_count_matches_dispatched_commands() {
        let p = make_process();

        assert_eq!(p.event_count().await.unwrap(), 0);
        p.run(CounterCommand::Increment { by: 1 }, RunOptions::system())
            .await
            .unwrap();
        assert_eq!(p.event_count().await.unwrap(), 1);
        p.run(CounterCommand::Reset, RunOptions::system())
            .await
            .unwrap();
        assert_eq!(p.event_count().await.unwrap(), 2);
    }

    // ── identity round-trip ───────────────────────────────────────────────────

    #[tokio::test]
    async fn identity_round_trip_via_from_identity() {
        let store = InMemoryEventStore::new();
        let p1 = Process::<CounterWorkflow, _>::new(
            store.clone(),
            TenantId::new(),
            WorkflowId::new("counter", "FV2024-10-01"),
        );

        p1.run(CounterCommand::Increment { by: 5 }, RunOptions::system())
            .await
            .unwrap();

        let identity = p1.identity();
        assert_eq!(*identity.stream_id(), *p1.stream_id());
        assert_eq!(identity.process_id, p1.process_id());

        // Re-attach from identity and confirm state is visible.
        let p2 = Process::<CounterWorkflow, _>::from_identity(store, identity);
        let state = p2.state().await.unwrap();
        assert_eq!(state.value, 5);
    }

    #[test]
    fn process_identity_is_serializable() {
        let p = make_process();
        let id = p.identity();
        let json = serde_json::to_string(&id).expect("ProcessIdentity must be serializable");
        let back: ProcessIdentity = serde_json::from_str(&json).unwrap();
        assert_eq!(*back.stream_id(), *id.stream_id());
        assert_eq!(back.process_id, id.process_id);
    }

    // ── snapshot-accelerated state reconstruction ─────────────────────────────

    #[tokio::test]
    async fn snapshot_sequence_tracks_the_last_event_folded_during_a_concurrent_append() {
        struct AppendOnLookup<'a> {
            process: &'a Process<CounterWorkflow, InMemoryEventStore>,
            saved: InMemorySnapshotStore,
        }
        impl SnapshotStore for AppendOnLookup<'_> {
            async fn load(&self, _: &StreamId) -> Result<Option<Snapshot>, EngineError> {
                self.process
                    .run(CounterCommand::Increment { by: 2 }, RunOptions::system())
                    .await?;
                Ok(None)
            }

            async fn save(&self, snapshot: &Snapshot) -> Result<(), EngineError> {
                self.saved.save(snapshot).await
            }
        }

        let process = make_process();
        process
            .run(CounterCommand::Increment { by: 1 }, RunOptions::system())
            .await
            .unwrap();
        let snapshots = AppendOnLookup {
            process: &process,
            saved: InMemorySnapshotStore::new(),
        };
        assert!(process.take_snapshot(&snapshots, 1).await.unwrap());
        assert_eq!(
            process
                .state_with_snapshot(&snapshots.saved)
                .await
                .unwrap()
                .value,
            3
        );
    }

    #[tokio::test]
    async fn take_snapshot_and_state_with_snapshot() {
        let snap_store = InMemorySnapshotStore::new();
        let p = make_process();

        // Dispatch 4 commands; the interval is 4.
        for i in 1u32..=4 {
            p.run(CounterCommand::Increment { by: i }, RunOptions::system())
                .await
                .unwrap();
        }

        let took = p.take_snapshot(&snap_store, 4).await.unwrap();
        assert!(took, "snapshot must be taken at event_count = 4");

        // Dispatch one more command after the snapshot.
        p.run(CounterCommand::Increment { by: 10 }, RunOptions::system())
            .await
            .unwrap();

        let state = p.state_with_snapshot(&snap_store).await.unwrap();
        // 1+2+3+4 = 10, plus the final +10 = 20.
        assert_eq!(state.value, 20);
    }

    #[tokio::test]
    async fn state_with_snapshot_falls_back_to_full_replay() {
        let p = make_process();
        p.run(CounterCommand::Increment { by: 42 }, RunOptions::system())
            .await
            .unwrap();

        // NoopSnapshotStore always returns None → full replay.
        let state = p.state_with_snapshot(&NoopSnapshotStore).await.unwrap();
        assert_eq!(state.value, 42);
    }

    #[tokio::test]
    async fn take_snapshot_skipped_between_intervals() {
        let snap_store = InMemorySnapshotStore::new();
        let p = make_process();

        p.run(CounterCommand::Increment { by: 1 }, RunOptions::system())
            .await
            .unwrap();
        p.run(CounterCommand::Increment { by: 1 }, RunOptions::system())
            .await
            .unwrap();
        p.run(CounterCommand::Increment { by: 1 }, RunOptions::system())
            .await
            .unwrap();

        // 3 events, interval = 4 → must not take.
        let took = p.take_snapshot(&snap_store, 4).await.unwrap();
        assert!(!took);
        assert!(snap_store.is_empty().await);
    }

    /// Regression test for when a persisted snapshot carries a
    /// `state_schema_version` that does not match the current workflow's
    /// `state_schema_version()`, `state_with_snapshot` must silently discard
    /// the stale snapshot and fall back to full event replay.
    ///
    /// This guards against silent data corruption when state layout changes
    /// incompatibly — e.g. after adding a new required field to `CounterState`.
    #[tokio::test]
    async fn stale_snapshot_schema_version_falls_back_to_full_replay() {
        // CounterWorkflow uses state_schema_version() == 1 (the default).
        // We simulate a "migrated" workflow by injecting a snapshot whose
        // state_schema_version is bumped to 99, representing a schema that the
        // current workflow code does not understand.
        let snap_store = InMemorySnapshotStore::new();
        let p = make_process();

        // Dispatch some events so there is something to replay.
        p.run(CounterCommand::Increment { by: 5 }, RunOptions::system())
            .await
            .unwrap();
        p.run(CounterCommand::Increment { by: 3 }, RunOptions::system())
            .await
            .unwrap();

        // Manually save a stale snapshot with schema_version = 99.
        // The state payload is intentionally wrong — it should never be used.
        let stale = crate::snapshot::Snapshot::new(
            p.stream_id().clone(),
            2,                                    // sequence_number after 2 events
            99,                                   // ← unknown schema version
            serde_json::json!({ "value": 9999 }), // ← wrong value; must not be read
        );
        snap_store.save(&stale).await.unwrap();

        // state_with_snapshot must discard the stale snapshot and replay all
        // events from sequence 0, producing the correct state (5+3=8).
        let current_state = p.state_with_snapshot(&snap_store).await.unwrap();
        assert_eq!(
            current_state.value, 8,
            "stale snapshot must be discarded; full replay must yield correct state"
        );
    }

    // ── run: one write for the whole output ─────────────────────────────────

    /// A workflow whose `handle` returns an event, an outbox entry and a
    /// deadline — or, on `Bare`, the effects without an event.
    struct FullWorkflow;

    #[derive(Debug, Clone)]
    enum FullCommand {
        Spawn,
        Bare,
        /// As `Spawn`, but the outbox entry is an APERAK.
        Aperak,
    }
    impl CommandPayload for FullCommand {}

    impl Workflow for FullWorkflow {
        type State = CounterState;
        type Event = CounterEvent;
        type Command = FullCommand;

        const DEADLINE_LABELS: &'static [&'static str] = &["antwort", "spawn-frist"];

        fn apply(state: CounterState, event: &CounterEvent) -> CounterState {
            CounterWorkflow::apply(state, event)
        }

        fn handle(
            _state: &CounterState,
            command: FullCommand,
        ) -> Result<crate::workflow::WorkflowOutput<CounterEvent>, WorkflowError> {
            let (events, message_type) = match command {
                FullCommand::Spawn => (vec![CounterEvent::Incremented { by: 1 }], "UTILMD"),
                FullCommand::Aperak => (vec![CounterEvent::Incremented { by: 1 }], "APERAK"),
                FullCommand::Bare => (Vec::new(), "UTILMD"),
            };
            Ok(crate::workflow::WorkflowOutput::with_outbox_and_deadline(
                events,
                vec![crate::outbox::PendingOutbox::new(
                    message_type,
                    "9900000000001",
                    serde_json::json!({}),
                )],
                crate::workflow::PendingDeadline::new("antwort", time::OffsetDateTime::UNIX_EPOCH),
            ))
        }
    }

    /// Events, outbox, the workflow's and the caller's deadlines, and the
    /// caller's correlation entries all land through the one `run`.
    #[tokio::test]
    async fn run_lands_events_outbox_deadlines_and_correlations_together() {
        let store = InMemoryEventStore::new();
        let p = Process::<FullWorkflow, _>::new(
            store.clone(),
            TenantId::new(),
            WorkflowId::new("full", "FV2025-10-01"),
        );
        let frist = crate::deadline::Deadline::new(
            p.stream_id().clone(),
            p.process_id(),
            p.tenant_id(),
            p.workflow_id().clone(),
            "spawn-frist",
            time::OffsetDateTime::UNIX_EPOCH,
        );
        let key = crate::event_store::CorrelationEntry {
            tenant_id: p.tenant_id(),
            tag: "51238696012".into(),
            process_id: p.process_id(),
            identity: p.identity(),
        };

        let ran = p
            .run(
                FullCommand::Spawn,
                RunOptions::system()
                    .deadlines(std::slice::from_ref(&frist))
                    .correlations(std::slice::from_ref(&key)),
            )
            .await
            .unwrap();

        assert_eq!(ran.len(), 1, "the event");
        assert_eq!(ran.outbox.len(), 1, "the outbox entry");
        assert_eq!(ran.outbox[0].causation_event_id, ran[0].event_id);
        assert_eq!(store.outbox_messages().await.len(), 1);
        let labels: Vec<String> = store
            .deadlines_for(p.stream_id())
            .await
            .iter()
            .map(|d| d.label().to_owned())
            .collect();
        assert_eq!(labels, ["spawn-frist", "antwort"], "both deadlines");
        assert_eq!(ran.deadlines.len(), 2);
        for (record, deadline) in ran[0].deadlines.iter().zip(&ran.deadlines) {
            assert_eq!(record.id, deadline.deadline_id());
            assert_eq!(record.due_at, deadline.due_at());
            assert_eq!(&*record.label, deadline.label());
            assert!(!record.fired);
        }
        assert_eq!(ran[0].deadlines.len(), ran.deadlines.len());
        assert_eq!(store.correlations().await.len(), 1, "the business key");
    }

    /// A delivery window passed to `delivery_windows` is registered only beside
    /// a message that discharges it, and `received_at` becomes the occurrence
    /// instant of every entry the run enqueues.
    #[tokio::test]
    async fn a_delivery_window_rides_only_its_message() {
        let received = time::macros::datetime!(2026-07-07 10:00 UTC);
        for (command, registered) in [(FullCommand::Spawn, false), (FullCommand::Aperak, true)] {
            let store = InMemoryEventStore::new();
            let p = Process::<FullWorkflow, _>::new(
                store.clone(),
                TenantId::new(),
                WorkflowId::new("full", "FV2025-10-01"),
            );
            let window = crate::deadline::Deadline::new(
                p.stream_id().clone(),
                p.process_id(),
                p.tenant_id(),
                p.workflow_id().clone(),
                mako_fristen::APERAK_GAS_FOLGEPROZESS_LABEL,
                received,
            );
            let ran = p
                .run(
                    command.clone(),
                    RunOptions::system()
                        .received_at(received)
                        .delivery_windows(std::slice::from_ref(&window)),
                )
                .await
                .unwrap();
            let has_window = store
                .deadlines_for(p.stream_id())
                .await
                .iter()
                .any(|d| d.label() == mako_fristen::APERAK_GAS_FOLGEPROZESS_LABEL);
            assert_eq!(has_window, registered, "{command:?}");
            assert_eq!(ran.outbox[0].occurred_at, Some(received), "{command:?}");
        }
    }

    /// The host's acknowledgement rides the write unless the workflow enqueues
    /// a message of its type itself.
    #[tokio::test]
    async fn an_acknowledgement_yields_to_the_workflows_own() {
        let ack = crate::outbox::PendingOutbox::aperak_anerkennung(
            "9900000000002",
            "9900000000001",
            "ACK-UNH",
        );
        for (command, aperaks, ours) in [
            (FullCommand::Spawn, 1, true),
            (FullCommand::Aperak, 1, false),
        ] {
            let store = InMemoryEventStore::new();
            let p = Process::<FullWorkflow, _>::new(
                store.clone(),
                TenantId::new(),
                WorkflowId::new("full", "FV2025-10-01"),
            );
            let ran = p
                .run(command.clone(), RunOptions::system().acknowledgement(&ack))
                .await
                .unwrap();
            let sent: Vec<_> = ran
                .outbox
                .iter()
                .filter(|o| &*o.message_type == "APERAK")
                .collect();
            assert_eq!(sent.len(), aperaks, "{command:?}");
            assert_eq!(sent[0].payload == ack.payload, ours, "{command:?}");
        }
    }

    /// An outbox entry or deadline without an event is refused, not dropped.
    #[tokio::test]
    async fn an_effect_without_an_event_is_refused() {
        let store = InMemoryEventStore::new();
        let p = Process::<FullWorkflow, _>::new(
            store.clone(),
            TenantId::new(),
            WorkflowId::new("full", "FV2025-10-01"),
        );
        let err = p
            .run(FullCommand::Bare, RunOptions::system())
            .await
            .expect_err("an unrecorded effect is refused");
        assert!(
            matches!(err, EngineError::UnrecordedEffect { .. }),
            "{err:?}"
        );
        assert!(store.outbox_messages().await.is_empty());
        assert!(store.deadlines_for(p.stream_id()).await.is_empty());
    }

    /// `attempts(0)` still runs the command once.
    #[tokio::test]
    async fn zero_attempts_run_once() {
        let p = make_process();
        let envs = p
            .run(
                CounterCommand::Increment { by: 99 },
                RunOptions::system().attempts(0),
            )
            .await
            .unwrap();
        assert_eq!(envs.len(), 1);
        assert_eq!(p.state().await.unwrap().value, 99);
    }

    /// A snapshot named in the options is taken after the write.
    #[tokio::test]
    async fn run_takes_the_snapshot_it_is_asked_for() {
        let snap_store = InMemorySnapshotStore::new();
        let p = make_process();
        let first = p
            .run(
                CounterCommand::Increment { by: 1 },
                RunOptions::system().snapshot(&snap_store, 2),
            )
            .await
            .unwrap();
        assert!(!first.snapshot_taken, "one event is below the interval");
        let second = p
            .run(
                CounterCommand::Increment { by: 1 },
                RunOptions::system().snapshot(&snap_store, 2),
            )
            .await
            .unwrap();
        assert!(second.snapshot_taken);
        assert_eq!(p.state_with_snapshot(&snap_store).await.unwrap().value, 2);
    }

    // ── run with an explicit context ─────────────────────────────────────────

    #[tokio::test]
    async fn run_with_explicit_context_propagates_ids() {
        use crate::ids::{ConversationId, CorrelationId};
        let p = make_process();

        let corr = CorrelationId::new();
        let conv = ConversationId::new();
        let ctx = CommandContext::new(p.tenant_id(), p.process_id(), p.workflow_id().clone())
            .with_correlation(corr)
            .with_conversation(conv);

        let envs = p
            .run(
                CounterCommand::Increment { by: 1 },
                RunOptions::system().context(ctx),
            )
            .await
            .unwrap();
        assert_eq!(envs.len(), 1);
        assert_eq!(envs[0].correlation_id, corr);
        assert_eq!(envs[0].conversation_id, conv);
    }

    // ── upcast / schema-migration ─────────────────────────────────────────────
    //
    // The untagged payload forces replay to select conversions from the envelope.

    #[derive(Debug, Default, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
    struct TagState {
        total: u32,
        last_label: String,
    }

    /// v1 carries a count, v2 adds a caption and v3 names it label.
    #[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
    #[serde(untagged)]
    enum TagEvent {
        Tagged { count: u32, label: String },
    }

    impl EventPayload for TagEvent {
        fn event_type(&self) -> &'static str {
            "Tagged"
        }
        const UPCASTS: &'static [crate::workflow::EventUpcast] =
            &[("Tagged", add_caption), ("Tagged", rename_caption)];
    }

    #[must_use = "replay must propagate conversion errors"]
    fn add_caption(mut payload: serde_json::Value) -> Result<serde_json::Value, EngineError> {
        let obj = payload
            .as_object_mut()
            .ok_or_else(|| EngineError::Deserialization("Tagged requires an object".into()))?;
        obj.insert("caption".into(), serde_json::json!(""));
        Ok(payload)
    }

    #[must_use = "replay must propagate conversion errors"]
    fn rename_caption(mut payload: serde_json::Value) -> Result<serde_json::Value, EngineError> {
        let caption = payload
            .get_mut("caption")
            .ok_or_else(|| EngineError::Deserialization("v2 Tagged requires a caption".into()))?
            .take();
        payload["label"] = caption;
        Ok(payload)
    }

    #[derive(Debug, Clone)]
    struct TagCommand {
        count: u32,
        label: String,
    }
    impl CommandPayload for TagCommand {}

    struct TagWorkflow;

    impl Workflow for TagWorkflow {
        type State = TagState;
        type Event = TagEvent;
        type Command = TagCommand;

        fn apply(mut state: TagState, event: &TagEvent) -> TagState {
            let TagEvent::Tagged { count, label } = event;
            state.total += count;
            state.last_label = label.clone();
            state
        }

        fn handle(
            _state: &TagState,
            cmd: TagCommand,
        ) -> Result<crate::workflow::WorkflowOutput<TagEvent>, WorkflowError> {
            Ok(vec![TagEvent::Tagged {
                count: cmd.count,
                label: cmd.label,
            }]
            .into())
        }
    }

    #[test]
    fn upcast_starts_at_the_stored_revision() {
        let v2 = serde_json::json!({"count": 3, "caption": "keep"});
        let v3 = serde_json::json!({"count": 3, "label": "keep"});
        let expected = TagEvent::Tagged {
            count: 3,
            label: "keep".into(),
        };
        for (version, payload) in [(2, v2), (3, v3)] {
            assert_eq!(
                TagWorkflow::decode_event("Tagged", version, payload).unwrap(),
                expected
            );
        }
        let missing = serde_json::json!({"count": 3});
        assert!(TagWorkflow::decode_event("Tagged", 2, missing).is_err());
    }

    #[tokio::test]
    async fn upcast_v1_event_adds_default_label() {
        let store = InMemoryEventStore::new();
        let p = Process::<TagWorkflow, _>::new(
            store.clone(), // shares the underlying Arc<RwLock<_>>
            TenantId::new(),
            WorkflowId::new("tag", "FV2025-10-01"),
        );

        // v1 payload: flat struct fields, no `label` (untagged serde repr).
        let v1_payload = serde_json::json!({ "count": 7 });
        let raw = NewEvent {
            correlation_id: CorrelationId::new(),
            causation_id: None,
            conversation_id: ConversationId::new(),
            process_id: p.process_id(),
            tenant_id: p.tenant_id(),
            workflow_id: p.workflow_id().clone(),
            event_type: "Tagged".into(),
            schema_version: 1, // ← schema_version 1 (old format)
            payload: v1_payload,
            verlauf: None,
            antwort: None,
            akteur: crate::envelope::Akteur::System,
            received_at: None,
            receipt_key: None,
            deadlines: Vec::new(),
            intern: false,
        };
        store
            .append(AppendBatch::new(
                p.stream_id(),
                ExpectedVersion::Any,
                &[raw],
            ))
            .await
            .expect("inject v1 event");

        let state = p.state().await.expect("state must replay without error");
        assert_eq!(state.total, 7, "count must be accumulated");
        assert_eq!(
            state.last_label, "",
            "missing v1 label must default to empty string"
        );

        let snapshots = crate::snapshot::InMemorySnapshotStore::new();
        assert!(p.take_snapshot(&snapshots, 1).await.unwrap());
        let written = p
            .run(
                TagCommand {
                    count: 3,
                    label: "hello".into(),
                },
                RunOptions::system(),
            )
            .await
            .unwrap();
        assert_eq!(written[0].schema_version, 3);
        let state2 = p.state().await.unwrap();
        assert_eq!(state2.total, 10);
        assert_eq!(state2.last_label, "hello");
        assert_eq!(p.state_with_snapshot(&snapshots).await.unwrap(), state2);
    }

    // ── One timeout guard ─────────────────────────────────────────────────────

    #[cfg(feature = "slatedb")]
    mod one_guard {
        use super::*;
        use crate::store_slatedb::SlateDbStore;
        use std::sync::Arc;

        /// A workflow with one window, open while the counter is zero, whose hook
        /// would answer *any* label — so a test can tell the engine's filter from
        /// the hook's.
        struct WindowWorkflow;

        #[derive(Debug, Clone)]
        enum WindowCommand {
            Arm { label: &'static str },
            Lapse,
        }

        impl CommandPayload for WindowCommand {}

        impl Workflow for WindowWorkflow {
            type State = CounterState;
            type Event = CounterEvent;
            type Command = WindowCommand;

            const DEADLINE_LABELS: &'static [&'static str] = &["window"];

            fn on_deadline(
                _deadline: &crate::deadline::Deadline,
                state: &CounterState,
            ) -> Option<WindowCommand> {
                (state.value == 0).then_some(WindowCommand::Lapse)
            }

            fn apply(state: CounterState, event: &CounterEvent) -> CounterState {
                CounterWorkflow::apply(state, event)
            }

            fn handle(
                _state: &CounterState,
                command: WindowCommand,
            ) -> Result<crate::workflow::WorkflowOutput<CounterEvent>, WorkflowError> {
                Ok(match command {
                    WindowCommand::Arm { label } => crate::workflow::WorkflowOutput {
                        events: vec![CounterEvent::Reset],
                        outbox: Vec::new(),
                        deadlines: vec![crate::workflow::PendingDeadline::new(
                            label,
                            time::OffsetDateTime::UNIX_EPOCH,
                        )],
                    },
                    WindowCommand::Lapse => vec![CounterEvent::Incremented { by: 1 }].into(),
                })
            }
        }

        async fn window_process() -> Process<WindowWorkflow, Arc<SlateDbStore>> {
            Process::new(
                Arc::new(
                    SlateDbStore::open_in_memory()
                        .await
                        .expect("in-memory store"),
                ),
                TenantId::new(),
                WorkflowId::new("window", "FV2024-10-01"),
            )
        }

        fn fired(
            p: &Process<WindowWorkflow, Arc<SlateDbStore>>,
            label: &str,
        ) -> crate::deadline::Deadline {
            crate::deadline::Deadline::new(
                p.stream_id().clone(),
                p.process_id(),
                p.tenant_id(),
                p.workflow_id().clone(),
                label,
                time::OffsetDateTime::UNIX_EPOCH,
            )
        }

        /// The hook decides an owned label once, and the closed window then
        /// decides nothing.
        #[tokio::test]
        async fn an_owned_label_reaches_the_hook_until_its_window_closes() {
            let p = window_process().await;
            let acted = p
                .run_timeout(&fired(&p, "window"), RunOptions::system().attempts(3))
                .await
                .unwrap();
            assert!(acted.is_some_and(|e| e.len() == 1));
            let again = p
                .run_timeout(&fired(&p, "window"), RunOptions::system().attempts(3))
                .await
                .unwrap();
            assert!(again.is_none(), "the window closed on the first firing");
        }

        /// A label outside `DEADLINE_LABELS` never reaches the hook — not a
        /// delivery window, not a stray label — however eager the hook is.
        #[tokio::test]
        async fn an_unowned_label_never_reaches_the_hook() {
            let p = window_process().await;
            for label in [mako_fristen::APERAK_STROM_WINDOW_LABEL, "stray"] {
                let acted = p
                    .run_timeout(&fired(&p, label), RunOptions::system().attempts(1))
                    .await
                    .unwrap();
                assert!(acted.is_none(), "{label} must not reach on_deadline");
            }
            assert_eq!(p.state().await.unwrap().value, 0);
        }

        #[tokio::test]
        async fn a_foreign_deadline_cannot_be_registered_or_fired() {
            let process = window_process().await;
            let other = window_process().await;
            let foreign = fired(&other, "window");
            let result = process.run_timeout(&foreign, RunOptions::system()).await;
            assert!(matches!(result, Err(EngineError::DeadlineOwnerMismatch)));
            let result = process
                .run(
                    WindowCommand::Arm { label: "window" },
                    RunOptions::system().deadlines(&[foreign]),
                )
                .await;
            assert!(matches!(result, Err(EngineError::DeadlineOwnerMismatch)));
            assert_eq!(process.state().await.unwrap().value, 0);
        }

        /// A deadline under a label the workflow does not own is refused, not
        /// stored; a delivery window is accepted.
        #[tokio::test]
        async fn an_unowned_label_cannot_be_registered() {
            let p = window_process().await;
            let err = p
                .run(WindowCommand::Arm { label: "stray" }, RunOptions::system())
                .await
                .expect_err("a stray label must be refused");
            assert!(
                matches!(&err, EngineError::UnownedDeadlineLabel { label, .. } if &**label == "stray"),
                "{err:?}"
            );
            assert!(p.state().await.unwrap() == CounterState::default());

            p.run(
                WindowCommand::Arm {
                    label: mako_fristen::APERAK_STROM_WINDOW_LABEL,
                },
                RunOptions::system(),
            )
            .await
            .expect("a delivery window is owned by the outbox, not refused");
            p.run(WindowCommand::Arm { label: "window" }, RunOptions::system())
                .await
                .expect("an owned label registers");
        }
    }

    // ── Lapse notices and the answer on the outbox ───────────────────────────

    #[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
    enum LapseEvent {
        Lapsed,
        Refused,
        Completed,
    }

    impl EventPayload for LapseEvent {
        fn event_type(&self) -> &'static str {
            match self {
                Self::Lapsed => "Lapsed",
                Self::Refused => "Refused",
                Self::Completed => "Completed",
            }
        }

        fn antwort(&self) -> Option<crate::envelope::Antwortcode> {
            matches!(self, Self::Refused)
                .then(|| crate::envelope::Antwortcode::new("A02", Some("E_0622")))
        }
    }

    #[derive(Debug, Clone)]
    enum LapseCommand {
        Fired,
        OwnNotice,
        Answer,
    }
    impl CommandPayload for LapseCommand {}

    /// A workflow with one Frist (`antwort`), one schedule (`aktivierung`),
    /// and a Frist whose lapse builds its own notice (`eigene`).
    struct LapseWorkflow;

    impl Workflow for LapseWorkflow {
        type State = CounterState;
        type Event = LapseEvent;
        type Command = LapseCommand;

        const DEADLINE_LABELS: &'static [&'static str] = &["antwort", "aktivierung", "eigene"];
        const FRIST_LABELS: &'static [&'static str] = &["antwort", "eigene"];
        const SCHEDULE_LABELS: &'static [&'static str] = &["aktivierung"];

        fn apply(state: CounterState, _event: &LapseEvent) -> CounterState {
            state
        }

        fn handle(
            _state: &CounterState,
            command: LapseCommand,
        ) -> Result<crate::workflow::WorkflowOutput<LapseEvent>, WorkflowError> {
            Ok(match command {
                LapseCommand::Fired => vec![LapseEvent::Lapsed].into(),
                LapseCommand::OwnNotice => crate::workflow::WorkflowOutput::with_outbox(
                    vec![LapseEvent::Lapsed],
                    vec![crate::outbox::PendingOutbox::new(
                        crate::erp::LAPSE_NOTICE,
                        "9900000000001",
                        serde_json::json!({ "own": true }),
                    )],
                ),
                LapseCommand::Answer => crate::workflow::WorkflowOutput::with_outbox(
                    vec![LapseEvent::Refused, LapseEvent::Completed],
                    vec![
                        crate::outbox::PendingOutbox::new(
                            "ProcessCompleted",
                            "9900000000001",
                            serde_json::json!({}),
                        )
                        .caused_by(1),
                    ],
                ),
            })
        }

        fn on_deadline(
            deadline: &crate::deadline::Deadline,
            _state: &CounterState,
        ) -> Option<LapseCommand> {
            Some(if deadline.label() == "eigene" {
                LapseCommand::OwnNotice
            } else {
                LapseCommand::Fired
            })
        }
    }

    fn lapse_process() -> Process<LapseWorkflow, InMemoryEventStore> {
        Process::new(
            InMemoryEventStore::new(),
            TenantId::new(),
            WorkflowId::new("lapse", "FV2025-10-01"),
        )
    }

    fn fired(
        p: &Process<LapseWorkflow, InMemoryEventStore>,
        label: &str,
    ) -> crate::deadline::Deadline {
        crate::deadline::Deadline::new(
            p.stream_id().clone(),
            p.process_id(),
            p.tenant_id(),
            p.workflow_id().clone(),
            label,
            time::OffsetDateTime::UNIX_EPOCH,
        )
    }

    fn notices(ran: &RunOutcome) -> Vec<serde_json::Value> {
        ran.outbox
            .iter()
            .filter(|o| &*o.message_type == crate::erp::LAPSE_NOTICE)
            .map(|o| o.payload.clone())
            .collect()
    }

    /// A Frist that lapses announces itself in the write of the lapse; a
    /// schedule firing is the process going on and announces nothing; a
    /// workflow's own notice supersedes the engine's, so there is one.
    #[tokio::test]
    async fn a_lapsed_frist_announces_itself_once() {
        let p = lapse_process();
        let ran = p
            .run_timeout(&fired(&p, "antwort"), RunOptions::system())
            .await
            .expect("run")
            .expect("acted");
        let n = notices(&ran);
        let [record] = ran[0].deadlines.as_slice() else {
            panic!("one fired deadline")
        };
        assert!(record.fired);
        assert_eq!(
            serde_json::to_value(record.id).unwrap(),
            n[0]["deadline_id"]
        );
        assert_eq!(n.len(), 1, "{:?}", ran.outbox);
        assert_eq!(n[0]["deadline_label"], "antwort");

        let ran = p
            .run_timeout(&fired(&p, "aktivierung"), RunOptions::system())
            .await
            .expect("run")
            .expect("acted");
        assert!(notices(&ran).is_empty(), "a schedule is no lapse");

        let ran = p
            .run_timeout(&fired(&p, "eigene"), RunOptions::system())
            .await
            .expect("run")
            .expect("acted");
        let n = notices(&ran);
        assert_eq!(n.len(), 1, "the workflow's own notice, alone");
        assert_eq!(n[0]["own"], true);
    }

    /// The outbox message carries the answer its write records — the latest
    /// envelope up to the causing one that states an Antwortcode — so the ERP
    /// completion names the code the process ended on.
    #[tokio::test]
    async fn the_outbox_carries_the_answer_of_its_write() {
        let p = lapse_process();
        let ran = p
            .run(LapseCommand::Answer, RunOptions::system())
            .await
            .expect("run");
        let antwort = ran.outbox[0].antwort.as_ref().expect("the answer");
        assert_eq!(
            (antwort.code.as_str(), antwort.codeliste.as_deref()),
            ("A02", Some("E_0622"))
        );
        let ran = p
            .run(LapseCommand::Fired, RunOptions::system())
            .await
            .expect("run");
        assert!(ran.outbox.is_empty());
    }
}
