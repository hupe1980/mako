//! SlateDB-backed stores for the Mako engine.
//!
//! Enabled by the `slatedb` feature flag. A single [`slatedb::Db`] handle
//! underpins all store types — they share the same database file/object-store
//! prefix while keeping logically separate key spaces.
//!
//! # Key schema
//!
//! ```text
//! e/{stream_id}/{seq:016x}        →  JSON(EventEnvelope)   [event payloads]
//! sv/{stream_id}                  →  u64 LE                 [stream version cache]
//! si/{stream_id}                  →  ""                     [stream existence index]
//! sn/{stream_id}                  →  JSON(Snapshot)         [aggregate snapshots]
//! om/{message_id}                 →  JSON(OutboxMessage)    [outbox payloads]
//! ot/{ts_nanos:016x}/{id}         →  ""                     [outbox time index]
//! dl/{deadline_id}                →  JSON(Deadline)         [deadline payloads]
//! dt/{due_nanos:016x}/{id}        →  ""                     [deadline time index]
//! pr/{tenant_id}/{routing_key}    →  JSON(ProcessIdentity)  [process routing 1:1]
//! ci/{tenant_id}/{tag}/{process_id} → JSON(ProcessIdentity) [correlated 1:many index]
//! pt/{tenant_id}/{mp_id}            →  JSON(PartnerRecord)    [trading-partner master data]
//! ib/{inbox_key}                  →  ""                     [inbox dedup sentinel]
//! it/{ts_nanos:016x}/{nonce_uuid} →  "{inbox_key}"          [inbox time index for TTL purge]
//! dr/{ts_nanos:016x}/{uuid}       →  JSON(DeadLetterRecord) [durable dead-letter queue]
//! cp/{projection_name}/{stream_id} →  u64 LE                         [projection cursor per stream]
//! ```
//!
//! # Atomicity
//!
//! [`AtomicAppend::append`] and all counter-maintaining outbox/deadline/registry writes use
//! **Serializable Snapshot Isolation (SSI)** transactions
//! (`IsolationLevel::SerializableSnapshot`). SSI is pinned explicitly — never
//! `IsolationLevel::default()` — so an upstream SlateDB change to its default
//! cannot silently degrade write isolation.
//!
//! SSI detects write-write conflicts on shared keys (e.g. `sv/{stream_id}`,
//! `_count/om`, `_count/dl`, `_count/pr`). When two concurrent writers race,
//! the second commit is rejected with `ErrorKind::Transaction`, mapped to
//! [`EngineError::VersionConflict`] — no TOCTOU window between the version
//! check and the write, which a blind `get → check → WriteBatch::write` has.
//!
//! # Opening
//!
//! ```rust,no_run
//! # async fn example() -> Result<(), mako_engine::error::EngineError> {
//! use mako_engine::store_slatedb::SlateDbStore;
//!
//! // Volatile in-memory store (tests / CI):
//! let store = SlateDbStore::open_in_memory().await?;
//!
//! // Persistent local filesystem:
//! let store = SlateDbStore::open_local("/var/lib/makod/events").await?;
//! # Ok(())
//! # }
//! ```

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use slatedb::config::{DurabilityLevel, ReadOptions, ScanOptions};
use slatedb::object_store::memory::InMemory;
use slatedb::{Db, ErrorKind, IsolationLevel, WriteBatch};

use time::OffsetDateTime;

use crate::{
    deadline::{Deadline, DeadlineStore, DueNowResult},
    envelope::{EventEnvelope, NewEvent},
    error::EngineError,
    event_store::{
        AppendBatch, AppendResult, AtomicAppend, EventStore, ExpectedVersion,
        validate_correlation_tag,
    },
    ids::{DeadlineId, OutboxMessageId, ProcessIdentity, StreamId, TenantId},
    inbox::InboxStore,
    outbox::{OutboxMessage, OutboxStore},
    registry::{ProcessRegistry, RegistryKey},
    snapshot::{Snapshot, SnapshotStore},
};

// A successful write is visible locally before its WAL reaches object storage.
// An outbox worker can settle the delivery only after the latter succeeds.
#[must_use = "propagate failures from both the write and its durability barrier"]
async fn write_durable(db: &Db, batch: WriteBatch) -> Result<(), slatedb::Error> {
    db.write(batch).await?.await_durable().await
}

#[must_use = "propagate conflicts and durability failures"]
async fn commit_durable(txn: slatedb::DbTransaction) -> Result<(), slatedb::Error> {
    if let Some(handle) = txn.commit().await? {
        handle.await_durable().await?;
    }
    Ok(())
}

// A worker can observe a write between local commit and the durability barrier.
// Both the queue index and the item must already be recoverable before dispatch.
fn durable_scan() -> ScanOptions {
    ScanOptions {
        durability_filter: DurabilityLevel::Remote,
        ..Default::default()
    }
}

fn durable_read() -> ReadOptions {
    ReadOptions {
        durability_filter: DurabilityLevel::Remote,
        ..Default::default()
    }
}

// ── Key helpers ───────────────────────────────────────────────────────────────

fn event_key(stream_id: &StreamId, seq: u64) -> String {
    format!("e/{stream_id}/{seq:016x}")
}

fn sv_key(stream_id: &StreamId) -> String {
    format!("sv/{stream_id}")
}

fn si_key(stream_id: &StreamId) -> String {
    format!("si/{stream_id}")
}

/// Snapshot key: `sn/{stream_id}` → `JSON(Snapshot)`.
///
/// One entry per stream — always overwritten by the most recent snapshot.
fn sn_key(stream_id: &StreamId) -> String {
    format!("sn/{stream_id}")
}

/// Checkpoint cursor key: `cp/{name}/{stream_id}` → u64 LE (8 bytes).
///
/// One entry per (projection, stream) pair. Stored as raw little-endian u64
/// rather than JSON so per-stream reads/writes are O(1) and the entire
/// checkpoint for `n` streams requires only `n × (key_len + 8)` bytes, with
/// no JSON serialisation overhead.
fn cp_cursor_key(name: &str, stream_id: &StreamId) -> String {
    format!("cp/{name}/{stream_id}")
}

/// Exclusive upper bound for all cursor keys belonging to projection `name`.
///
/// Key prefix is `cp/{name}/`; `'/'` is `0x2F` and `'0'` is `0x30`, so
/// `cp/{name}0` sorts strictly after every `cp/{name}/…` key — giving a
/// precise half-open range `[cp/{name}/, cp/{name}0)` for a prefix scan.
fn cp_prefix_end(name: &str) -> String {
    format!("cp/{name}0")
}

fn om_key(id: &OutboxMessageId) -> String {
    format!("om/{id}")
}

/// Counter key for the number of pending outbox messages.
///
/// Stored as 8-byte little-endian u64. Updated atomically in every
/// [`OutboxStore::enqueue`] and [`OutboxStore::acknowledge`] call.
const OM_COUNT_KEY: &[u8] = b"_count/om";

/// Read the `_count/om` counter within an in-progress transaction.
async fn read_om_count_txn(txn: &slatedb::DbTransaction) -> Result<u64, EngineError> {
    match txn.get(OM_COUNT_KEY).await.map_err(to_outbox_err)? {
        None => Ok(0), // counter not yet written — store is empty, expected on first enqueue
        Some(bytes) if bytes.len() == 8 => Ok(u64::from_le_bytes(bytes[..8].try_into().unwrap())),
        Some(bytes) => {
            // Wrong byte length: the counter key exists but is not a valid u64.
            // This indicates a corrupt write or schema mismatch. Return an
            // explicit error rather than silently zeroing the count, which would
            // cause the OutboxWorker to stop seeing pending messages.
            Err(EngineError::store(format!(
                "_count/om corrupt: expected 8-byte little-endian u64, got {} bytes",
                bytes.len()
            )))
        }
    }
}

/// Read the `_count/om` counter directly from the store (no transaction).
async fn read_om_count(db: &Db) -> Result<u64, EngineError> {
    match db.get(OM_COUNT_KEY).await.map_err(to_outbox_err)? {
        None => Ok(0), // counter not yet written — store is empty
        Some(bytes) if bytes.len() == 8 => Ok(u64::from_le_bytes(bytes[..8].try_into().unwrap())),
        Some(bytes) => {
            // Wrong byte length: counter is corrupt. Return an error rather
            // than silently returning 0, which would stop the OutboxWorker from
            // delivering pending messages and cause silent message loss.
            Err(EngineError::store(format!(
                "_count/om corrupt: expected 8-byte little-endian u64, got {} bytes",
                bytes.len()
            )))
        }
    }
}

/// Time-index key: `ot/{unix_nanos_u64:016x}/{message_id}`.
///
/// Lexicographic order equals chronological order because the timestamp is
/// zero-padded fixed-width hex. Post-epoch timestamps fit safely in u64
/// until year ~2554. Pre-epoch timestamps are clamped to zero (epoch)
/// rather than wrapping, which would otherwise place them near `u64::MAX`
/// and make them permanently invisible to the `pending` scanner.
fn ot_key(ts: OffsetDateTime, id: &OutboxMessageId) -> String {
    // i128 → u64: clamp pre-epoch (negative) values to 0 instead of wrapping.
    let nanos = u64::try_from(ts.unix_timestamp_nanos().max(0)).unwrap_or(u64::MAX);
    format!("ot/{nanos:016x}/{id}")
}

/// Exclusive upper bound for all event keys belonging to `stream_id`.
///
/// The event key prefix is `e/{stream_id}/`. ASCII `/` is `0x2F` and `0` is
/// `0x30`, so `e/{stream_id}0` sorts strictly after every `e/{stream_id}/…`
/// key, giving a precise half-open range `[start, end)` for a stream scan.
fn event_prefix_end(stream_id: &StreamId) -> String {
    format!("e/{stream_id}0")
}

// ── Deadline key helpers ──────────────────────────────────────────────────────

/// Deadline payload key: `dl/{deadline_id}` → `JSON(Deadline)`.
fn dl_key(id: &DeadlineId) -> String {
    format!("dl/{id}")
}

/// Deadline time-index key: `dt/{due_nanos:016x}/{deadline_id}`.
///
/// Lexicographic order equals chronological order. Pre-epoch timestamps are
/// clamped to zero, consistent with the outbox `ot_key` convention.
fn dt_key(due_at: OffsetDateTime, id: &DeadlineId) -> String {
    let nanos = u64::try_from(due_at.unix_timestamp_nanos().max(0)).unwrap_or(u64::MAX);
    format!("dt/{nanos:016x}/{id}")
}

/// Deadline stream-reverse-index key: `ds/{stream_id}/{deadline_id}` → `""`.
///
/// Enables `for_stream` O(k) lookups (k = deadlines on that stream) instead
/// of an O(n) full-scan over all `dl/` keys.
fn ds_key(stream_id: &StreamId, id: &DeadlineId) -> String {
    format!("ds/{}/{id}", stream_id.as_str())
}

/// Prefix for the stream-reverse index of a specific stream.
fn ds_stream_prefix(stream_id: &StreamId) -> String {
    format!("ds/{}/", stream_id.as_str())
}

// ── Process registry key helpers ──────────────────────────────────────────────

/// Process routing key: `pr/{tenant_id}/{routing_key}` → `JSON(ProcessIdentity)`.
///
/// `TenantId` is always a 36-char UUID, so `pr/{36-chars}/` is an
/// unambiguous fixed-length prefix. The routing key may contain `/` safely
/// because exact get/delete operations do not need to parse it back.
fn pr_key(tenant_id: TenantId, key: &RegistryKey) -> String {
    format!("pr/{tenant_id}/{}", key.as_str())
}

// ── Correlated-process index key helpers ───────────────────────────────────────

/// Correlated index key: `ci/{tenant_id}/{tag}/{process_id}` → `JSON(ProcessIdentity)`.
///
/// `TenantId` and `ProcessId` are both 36-char UUIDs, giving fixed-width prefix
/// segments. `tag` may contain any bytes that are valid UTF-8 except `\0` or `/`.
/// Multiple processes can be registered under the same `(tenant_id, tag)` pair.
fn ci_key(tenant_id: TenantId, tag: &str, process_id: crate::ids::ProcessId) -> String {
    format!("ci/{tenant_id}/{tag}/{process_id}")
}

/// Prefix for all correlated entries under `(tenant_id, tag)`.
///
/// Used for `scan_prefix` in `lookup_correlated`.
fn ci_tag_prefix(tenant_id: TenantId, tag: &str) -> String {
    format!("ci/{tenant_id}/{tag}/")
}

// ── Inbox key helpers ─────────────────────────────────────────────────────────

/// Inbox dedup sentinel key: `ib/{inbox_key}` → `""`.
fn ib_key(key: &str) -> String {
    format!("ib/{key}")
}

/// Inbox time-index key: `it/{ts_nanos:016x}/{nonce}` → `"{inbox_key}"`.
///
/// The nonce (a UUID string) prevents collisions when two different keys
/// arrive at the same nanosecond. The original inbox key is stored in the
/// value so the time-index scan can reconstruct the `ib/` key for deletion
/// without parsing the path component.
fn it_key(ts: OffsetDateTime, nonce: &str) -> String {
    let nanos = u64::try_from(ts.unix_timestamp_nanos().max(0)).unwrap_or(0);
    format!("it/{nanos:016x}/{nonce}")
}

// ── Error helpers ─────────────────────────────────────────────────────────────

/// Classify a `slatedb::Error` into a short, opaque description that is safe
/// to surface to callers.
///
/// `slatedb::Error::to_string()` can embed internal key bytes, object-store
/// paths, and sequence numbers. We strip those and keep only the `ErrorKind`
/// label, which is the information operators need for alerting / metrics
/// without leaking storage internals.
///
/// Detailed information is still available via structured logging (the caller
/// logs the full `slatedb::Error` at `tracing::error!` level before calling
/// these helpers, so no diagnostic value is lost).
fn slatedb_error_kind_str(e: &slatedb::Error) -> &'static str {
    use slatedb::ErrorKind;
    match e.kind() {
        ErrorKind::Transaction => "transaction conflict",
        ErrorKind::Closed(_) => "database closed",
        ErrorKind::Unavailable => "storage unavailable",
        ErrorKind::Invalid => "invalid storage operation",
        ErrorKind::Data => "data integrity error",
        ErrorKind::Internal => "internal storage error",
        // `#[non_exhaustive]` guard — new variants in future SlateDB releases
        // map to the same safe sentinel rather than a compile error.
        _ => "storage error",
    }
}

/// Classify a `slatedb::ErrorKind` as transient (safe to retry) or permanent.
///
/// | `ErrorKind`   | Transient? | Rationale |
/// |---|---|---|
/// | `Unavailable` | **yes** | Momentary S3 / GCS 503; will self-resolve |
/// | `Closed(_)`   | **yes** | Database closing during graceful shutdown |
/// | `Transaction` | no | Optimistic conflict → caller uses retry with reload |
/// | `Data`        | no | Checksum / corruption — retrying only makes it worse |
/// | `Invalid`     | no | API misuse — permanent until code is fixed |
/// | `Internal`    | no | SlateDB bug — treat as permanent, alert operator |
///
/// This function is the single authoritative source for retryability decisions.
/// [`EngineError::is_transient`] delegates here via the string labels produced
/// by [`slatedb_error_kind_str`]. Keeping both in sync is enforced by
/// [`tests::slatedb_error_transient_classification_consistent`].
///
/// [`EngineError::is_transient`]: crate::error::EngineError::is_transient
pub(crate) fn slatedb_error_is_transient(e: &slatedb::Error) -> bool {
    use slatedb::ErrorKind;
    matches!(e.kind(), ErrorKind::Unavailable | ErrorKind::Closed(_))
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "the signature fits the `map_err` it is passed to"
)]
fn to_store_err(e: slatedb::Error) -> EngineError {
    tracing::error!(error = %e, "event store error");
    if slatedb_error_is_transient(&e) {
        EngineError::transient_store(slatedb_error_kind_str(&e))
    } else {
        EngineError::store(slatedb_error_kind_str(&e))
    }
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "the signature fits the `map_err` it is passed to"
)]
fn to_outbox_err(e: slatedb::Error) -> EngineError {
    tracing::error!(error = %e, "outbox store error");
    if slatedb_error_is_transient(&e) {
        EngineError::transient_outbox(slatedb_error_kind_str(&e))
    } else {
        EngineError::outbox(slatedb_error_kind_str(&e))
    }
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "the signature fits the `map_err` it is passed to"
)]
fn to_deadline_err(e: slatedb::Error) -> EngineError {
    tracing::error!(error = %e, "deadline store error");
    if slatedb_error_is_transient(&e) {
        EngineError::transient_deadline(slatedb_error_kind_str(&e))
    } else {
        EngineError::deadline(slatedb_error_kind_str(&e))
    }
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "the signature fits the `map_err` it is passed to"
)]
fn to_registry_err(e: slatedb::Error) -> EngineError {
    tracing::error!(error = %e, "process registry error");
    if slatedb_error_is_transient(&e) {
        EngineError::transient_registry(slatedb_error_kind_str(&e))
    } else {
        EngineError::registry(slatedb_error_kind_str(&e))
    }
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "the signature fits the `map_err` it is passed to"
)]
fn to_inbox_err(e: slatedb::Error) -> EngineError {
    tracing::error!(error = %e, "inbox store error");
    if slatedb_error_is_transient(&e) {
        EngineError::transient_inbox(slatedb_error_kind_str(&e))
    } else {
        EngineError::inbox(slatedb_error_kind_str(&e))
    }
}

// ── SlateDbStore ──────────────────────────────────────────────────────────────

/// Durable [`EventStore`] + [`OutboxStore`] backed by SlateDB.
///
/// `SlateDbStore` is [`Clone`] and `Send + Sync`; share it freely across
/// tasks. The underlying [`Db`] handle reference-counts the database
/// internally.
///
/// ## Close semantics
///
/// The `closed` flag ensures that `close()` is a no-op (with a warning) after
/// the first successful call, regardless of how many `Arc`-backed clones exist.
/// This prevents ambiguous write-after-close errors that are hard to diagnose
/// when multiple store facades (event, outbox, deadline) share the same `Db`.
#[derive(Clone)]
pub struct SlateDbStore {
    clock: crate::clock::BusinessClock,
    db: Db,
    closed: Arc<AtomicBool>,
    /// Maximum number of events allowed per stream.
    ///
    /// `None` (the default) means unlimited.  When set, any `append` or
    /// `append` call that would push a stream past this limit
    /// returns [`EngineError::StreamQuotaExceeded`] before opening a
    /// transaction, acting as a hard guard against unbounded stream growth.
    max_stream_events: Option<u64>,
}

/// Why the store stopped serving, when the reason is not this process's own
/// shutdown.
///
/// Returned by [`SlateDbStore::closed_unrecoverably`]. Both variants are
/// terminal for the handle: there is no reopen path that would be correct, so
/// the only sound reaction is to stop the process and let the orchestrator
/// start a fresh one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreShutdown {
    /// Another writer took the lease. This handle's writes are refused from
    /// here on; continuing to accept traffic would acknowledge messages that
    /// can never be persisted.
    Fenced,
    /// A SlateDB background task panicked, so flush and compaction have
    /// stopped even though the handle still answers reads.
    Panic,
}

impl std::fmt::Display for StoreShutdown {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Fenced => f.write_str("fenced by another writer"),
            Self::Panic => f.write_str("a SlateDB background task panicked"),
        }
    }
}

impl SlateDbStore {
    /// Use the host's business clock for event and outbox timestamps.
    #[must_use]
    pub fn with_business_clock(mut self, clock: crate::clock::BusinessClock) -> Self {
        self.clock = clock;
        self
    }

    /// The shared clock used when committing an event and its messages.
    #[must_use]
    pub fn business_clock(&self) -> &crate::clock::BusinessClock {
        &self.clock
    }

    /// Open the store with an explicit `ObjectStore` backend.
    ///
    /// Use this constructor for cloud-native deployments (S3, GCS, Azure Blob,
    /// local filesystem via `object_store::local::LocalFileSystem`, …).
    ///
    /// # Errors
    ///
    /// Returns [`EngineError::Store`] if the database cannot be opened.
    pub async fn open(
        path: impl Into<slatedb::object_store::path::Path>,
        object_store: Arc<dyn slatedb::object_store::ObjectStore>,
    ) -> Result<Self, EngineError> {
        let db = Db::open(path, object_store).await.map_err(to_store_err)?;
        Ok(Self {
            clock: crate::clock::BusinessClock::Real,
            db,
            closed: Arc::new(AtomicBool::new(false)),
            max_stream_events: None,
        })
    }

    /// Open a volatile in-memory store.
    ///
    /// All data is lost when the store is dropped. Suitable for tests and
    /// local development without requiring any infrastructure.
    ///
    /// Each call creates a **fully independent** store even when using the
    /// same label; the label is advisory only and does not affect isolation.
    ///
    /// # Errors
    ///
    /// Returns [`EngineError::Store`] if the database cannot be initialised.
    pub async fn open_in_memory() -> Result<Self, EngineError> {
        Self::open_in_memory_with_label("mako-engine-test").await
    }

    /// Open a volatile in-memory store with an explicit label for log
    /// correlation.
    ///
    /// The label appears in SlateDB log output and helps distinguish
    /// concurrent stores in tests or development environments.
    ///
    /// # Errors
    ///
    /// Returns [`EngineError::Store`] if the database cannot be initialised.
    pub async fn open_in_memory_with_label(label: &str) -> Result<Self, EngineError> {
        let object_store = Arc::new(InMemory::new());
        Self::open(label, object_store).await
    }

    /// Open a persistent store on the local filesystem at `dir`.
    ///
    /// `dir` is created if it does not exist. Suitable for single-node
    /// deployments and integration tests that need persistence across restarts.
    ///
    /// The path is canonicalised after creation so that `..` components and
    /// symlinks are resolved before being handed to the object store. This
    /// prevents path-traversal attacks when `dir` originates from an
    /// operator-supplied config file or environment variable.
    ///
    /// # Errors
    ///
    /// Returns [`EngineError::Store`] if `dir` cannot be created or opened.
    pub async fn open_local(dir: impl AsRef<std::path::Path>) -> Result<Self, EngineError> {
        let dir = dir.as_ref();
        // Create the directory first so canonicalize can resolve the final path.
        std::fs::create_dir_all(dir)
            .map_err(|e| EngineError::store(format!("cannot create data-dir: {e}")))?;
        // Resolve symlinks and `..` components — rejects non-existent or
        // inaccessible paths with a clear error rather than an opaque
        // object_store failure later.
        let canonical = dir
            .canonicalize()
            .map_err(|e| EngineError::store(format!("invalid data-dir: {e}")))?;
        // object_store::local::LocalFileSystem is re-exported by slatedb.
        let local = slatedb::object_store::local::LocalFileSystem::new_with_prefix(&canonical)
            .map_err(|e| EngineError::store(e.to_string()))?;
        Self::open("db", Arc::new(local)).await
    }

    /// Set a per-stream event count limit for this store.
    ///
    /// Any [`AtomicAppend::append`] call
    /// that would push a stream beyond `max_events` returns
    /// [`EngineError::StreamQuotaExceeded`].
    ///
    /// This is a defence-in-depth guard against runaway streams exhausting
    /// object storage or causing unbounded replay times. The default (no limit)
    /// is appropriate for production deployments where streams are bounded by
    /// their natural workflow lifecycle.
    #[must_use]
    pub fn with_max_stream_events(mut self, max_events: u64) -> Self {
        self.max_stream_events = Some(max_events);
        self
    }

    /// Check whether appending `new_events` events to `stream_id` would
    /// exceed the configured [`Self::max_stream_events`] limit.
    fn check_quota(
        &self,
        stream_id: &StreamId,
        current: u64,
        new_events: usize,
    ) -> Result<(), EngineError> {
        if let Some(limit) = self.max_stream_events {
            let actual = current + new_events as u64;
            if actual > limit {
                // Log full detail internally; the error returned to callers
                // omits stream_id to avoid leaking stream topology.
                tracing::error!(
                    stream_id = %stream_id,
                    limit,
                    new_events,
                    actual,
                    "stream quota exceeded"
                );
                return Err(EngineError::StreamQuotaExceeded {
                    stream_id: stream_id.clone(),
                    limit,
                    new_events,
                    actual,
                });
            }
        }
        Ok(())
    }

    /// Flush all in-memory writes to the object store and close the database.
    ///
    /// Idempotent: subsequent calls on any clone of this store are no-ops
    /// (the closed flag is set on the first successful close, and later calls
    /// log a warning and return `Ok(())`). This prevents ambiguous
    /// write-after-close errors when multiple store facades (event, outbox,
    /// deadline) share the same underlying `Db` and each tries to close.
    ///
    /// **Prefer [`close_owned`]**: consuming `self` makes use-after-close of
    /// *this* value a compile error. `close(&self)` is for a caller that cannot
    /// give up ownership (a `Drop` impl, a shared `Arc`).
    ///
    /// # Clone semantics
    ///
    /// [`SlateDbStore`] is [`Clone`]; all clones share the same underlying
    /// [`slatedb::Db`] handle and the same `closed` flag via an `Arc`. Calling
    /// `close()` on **any** clone shuts down the shared database: all other
    /// clones immediately start returning `EngineError::Store` on their next
    /// operation.
    ///
    /// # Errors
    ///
    /// Returns [`EngineError::Store`] if the close fails.
    ///
    /// [`close_owned`]: SlateDbStore::close_owned
    pub async fn close(&self) -> Result<(), EngineError> {
        if self.closed.swap(true, Ordering::AcqRel) {
            tracing::warn!("SlateDbStore::close called more than once — this is a no-op");
            return Ok(());
        }
        self.db.close().await.map_err(to_store_err)
    }

    /// Wait until the underlying database closes for a reason this process
    /// cannot recover from.
    ///
    /// Resolves with [`StoreShutdown`] on a fence or a background-task panic,
    /// and with `None` when the handle closes cleanly (our own shutdown) or is
    /// dropped.
    ///
    /// # Why a service needs this
    ///
    /// SlateDB fences writers: a second process opening the same object-store
    /// path bumps the writer epoch and closes the older handle underneath its
    /// owner, which keeps answering while every read and write fails. A local
    /// data-dir lock prevents the second start; a cloud-backed deployment has
    /// none, and a rolling update overlaps two replicas by construction. A
    /// failing readiness probe removes the pod from the Service but does not
    /// restart it, so a service watches this signal and exits.
    pub async fn closed_unrecoverably(&self) -> Option<StoreShutdown> {
        let mut rx = self.db.subscribe();
        loop {
            match rx.borrow_and_update().close_reason {
                Some(slatedb::CloseReason::Fenced) => return Some(StoreShutdown::Fenced),
                Some(slatedb::CloseReason::Panic) => return Some(StoreShutdown::Panic),
                // `Clean` is our own `close()`; anything else added upstream is
                // not a reason to kill the process on its own.
                Some(_) => return None,
                None => {}
            }
            // The sender is the `Db`; it is dropped only when the last handle
            // goes, which means the process is already tearing down.
            if rx.changed().await.is_err() {
                return None;
            }
        }
    }

    /// Consuming close: flush and close the database, preventing double-close
    /// for this specific value at compile time.
    ///
    /// Behaves identically to [`close`] but consumes `self`, ensuring that
    /// this particular `SlateDbStore` value cannot be used after the call.
    /// Other [`Clone`]s of this store will receive errors after this call.
    ///
    /// # Errors
    ///
    /// Returns [`EngineError::Store`] if the close fails.
    ///
    /// [`close`]: SlateDbStore::close
    pub async fn close_owned(self) -> Result<(), EngineError> {
        self.close().await
    }

    // ── Internal helpers ──────────────────────────────────────────────────────

    async fn read_version(&self, stream_id: &StreamId) -> Result<u64, EngineError> {
        match self
            .db
            .get(sv_key(stream_id).as_bytes())
            .await
            .map_err(to_store_err)?
        {
            Some(bytes) if bytes.len() >= 8 => {
                Ok(u64::from_le_bytes(bytes[..8].try_into().unwrap()))
            }
            _ => Ok(0),
        }
    }

    // ── Companion store constructors ──────────────────────────────────────────

    /// Return a [`SlateDbDeadlineStore`] that shares the underlying database.
    ///
    /// All stores created from the same `SlateDbStore` share one SlateDB
    /// instance — they flush together and close together.
    #[must_use]
    pub fn as_deadline_store(&self) -> SlateDbDeadlineStore {
        SlateDbDeadlineStore {
            clock: self.clock.clone(),
            db: self.db.clone(),
        }
    }

    /// Enqueue outbox messages and register deadlines in **one** SSI transaction.
    ///
    /// For protocol-level obligations that have no domain event stream — the
    /// Gas CONTRL Empfangsbestätigung is the canonical case: the message is a
    /// synthetic interchange-level acknowledgement, but its 6-hour delivery
    /// window (CONTRL AHB 1.0 Kap. 2.3.1) is as regulatory as any workflow
    /// deadline. Writing the message and its deadline in two separate commits
    /// leaves a crash window in which the CONTRL is queued with no escalation
    /// deadline; this method removes that window.
    ///
    /// # Errors
    ///
    /// Returns [`EngineError`] when the transaction cannot be started,
    /// a write fails, or the commit conflicts.
    pub async fn enqueue_outbox_with_deadlines(
        &self,
        messages: &[crate::outbox::OutboxMessage],
        deadlines: &[crate::deadline::Deadline],
    ) -> Result<(), EngineError> {
        self.enqueue_protocol_answer(messages, deadlines, None)
            .await
    }

    /// Persist protocol messages, their deadlines and an optional receipt in one transaction.
    /// A repeated receipt already owns its answer and delivery window.
    ///
    /// # Errors
    /// Returns a storage error if the receipt lookup, writes or commit fail.
    #[must_use = "the answer must be persisted before acknowledging receipt"]
    pub async fn enqueue_protocol_answer(
        &self,
        messages: &[crate::outbox::OutboxMessage],
        deadlines: &[crate::deadline::Deadline],
        receipt: Option<&crate::event_store::CorrelationEntry>,
    ) -> Result<(), EngineError> {
        let txn = self
            .db
            .begin(IsolationLevel::SerializableSnapshot)
            .await
            .map_err(to_store_err)?;

        if let Some(c) = receipt
            && !claim_protocol_receipt(&txn, c).await?
        {
            return Ok(());
        }

        if !messages.is_empty() {
            let current_count = read_om_count_txn(&txn).await?;
            let new_count = current_count + messages.len() as u64;
            txn.put(OM_COUNT_KEY, new_count.to_le_bytes().as_slice())
                .map_err(to_outbox_err)?;
            write_outbox_entries_txn(&txn, messages)?;
        }

        write_deadlines_txn(&txn, deadlines).await?;

        commit_durable(txn).await.map_err(to_store_err)?;
        Ok(())
    }

    /// Atomically enqueue a notice once per immutable, caller-scoped evidence key.
    ///
    /// # Errors
    /// A transaction conflict can be retried with the same key.
    #[must_use = "retry until the notification has a durable owner"]
    pub async fn enqueue_evidence_once(
        &self,
        namespace: KvNamespace,
        key: &str,
        notice: &OutboxMessage,
    ) -> Result<(), EngineError> {
        self.enqueue_bound_once(namespace, key, b"published", notice)
            .await
            .map(|_| ())
    }

    /// Enqueue once and atomically remember the request binding. A different
    /// binding under the same key returns `false` without enqueueing.
    ///
    /// # Errors
    /// Retry a storage failure with the same key and binding.
    #[must_use = "a mismatched binding must not acknowledge the request"]
    pub async fn enqueue_bound_once(
        &self,
        namespace: KvNamespace,
        key: &str,
        binding: &[u8],
        notice: &OutboxMessage,
    ) -> Result<bool, EngineError> {
        let transaction = self
            .db
            .begin(IsolationLevel::SerializableSnapshot)
            .await
            .map_err(to_store_err)?;
        let key = namespace.key(key);
        if let Some(existing) = transaction
            .get(key.as_bytes())
            .await
            .map_err(to_store_err)?
        {
            return Ok(existing.as_ref() == binding);
        }
        let count = read_om_count_txn(&transaction).await?;
        transaction
            .put(OM_COUNT_KEY, (count + 1).to_le_bytes().as_slice())
            .map_err(to_outbox_err)?;
        write_outbox_entries_txn(&transaction, std::slice::from_ref(notice))?;
        transaction
            .put(key.as_bytes(), binding)
            .map_err(to_store_err)?;
        commit_durable(transaction).await.map_err(to_store_err)?;
        Ok(true)
    }

    /// Return a [`SlateDbProcessRegistry`] that shares the underlying database.
    #[must_use]
    pub fn as_process_registry(&self) -> SlateDbProcessRegistry {
        SlateDbProcessRegistry {
            db: self.db.clone(),
        }
    }

    /// Return a [`SlateDbSnapshotStore`] that shares the underlying database.
    ///
    /// Wire this into the engine to enable snapshot-accelerated state
    /// reconstruction, bounding replay cost to at most `snapshot_interval`
    /// tail events per command dispatch.
    #[must_use]
    pub fn as_snapshot_store(&self) -> SlateDbSnapshotStore {
        SlateDbSnapshotStore {
            db: self.db.clone(),
        }
    }

    /// Return a [`SlateDbInboxStore`] that shares the underlying database.
    #[must_use]
    pub fn as_inbox_store(&self) -> SlateDbInboxStore {
        SlateDbInboxStore {
            db: self.db.clone(),
            lease: crate::inbox::CLAIM_LEASE,
        }
    }

    // ── Low-level key-value access for service-layer caches ───────────────────
    //
    // These methods allow service-binary code (e.g. the malo cache in `makod`)
    // to store auxiliary data in the same SlateDB instance without depending
    // on SlateDB types directly.
    //
    // The namespace prefix is enforced structurally via [`KvNamespace`] so
    // callers cannot accidentally escape into the engine's reserved key space
    // (`e/`, `sv/`, `si/`, `om/`, `ot/`, `dl/`, `dt/`, `pr/`, `ib/`, `it/`,
    // `dr/`, `cp/`).

    /// Read a raw byte blob by `(namespace, suffix)`. Returns `Ok(None)` when the key is absent.
    ///
    /// The full storage key is `ns.as_str() + suffix`.
    ///
    /// # Errors
    ///
    /// Returns [`EngineError::Store`] on storage failure.
    pub async fn kv_get(
        &self,
        ns: KvNamespace,
        suffix: &str,
    ) -> Result<Option<Vec<u8>>, EngineError> {
        let key = ns.key(suffix);
        self.db
            .get(key.as_bytes())
            .await
            .map_err(to_store_err)
            .map(|opt| opt.map(|b| b.to_vec()))
    }

    /// Write a raw byte blob under `(namespace, suffix)`.
    ///
    /// The full storage key is `ns.as_str() + suffix`.
    ///
    /// # Errors
    ///
    /// Returns [`EngineError::Store`] on storage failure.
    pub async fn kv_put(
        &self,
        ns: KvNamespace,
        suffix: &str,
        value: &[u8],
    ) -> Result<(), EngineError> {
        let key = ns.key(suffix);
        let mut batch = WriteBatch::new();
        batch.put(key.as_bytes(), value);
        write_durable(&self.db, batch).await.map_err(to_store_err)
    }

    /// Store temporary data until the given lifetime elapses.
    ///
    /// # Errors
    ///
    /// Returns a storage error if the write fails or the lifetime is out of range.
    pub async fn kv_put_expiring(
        &self,
        ns: KvNamespace,
        suffix: &str,
        value: &[u8],
        lifetime: std::time::Duration,
    ) -> Result<(), EngineError> {
        // An overflowing relative TTL can become an unbounded lifetime in storage.
        let now = OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000;
        let expires = i64::try_from(lifetime.as_millis())
            .ok()
            .and_then(|millis| i64::try_from(now).ok()?.checked_add(millis))
            .ok_or_else(|| EngineError::store("KV lifetime exceeds the storage range"))?;
        let mut batch = WriteBatch::new();
        batch.put_with_options(
            ns.key(suffix).as_bytes(),
            value,
            &slatedb::config::PutOptions {
                ttl: slatedb::config::Ttl::ExpireAtMillis(expires),
            },
        );
        write_durable(&self.db, batch).await.map_err(to_store_err)
    }

    /// Keep the first value for a key, including when writers race.
    ///
    /// # Errors
    ///
    /// Returns a storage error if the value cannot be read or committed.
    pub async fn kv_put_if_absent(
        &self,
        ns: KvNamespace,
        suffix: &str,
        value: &[u8],
    ) -> Result<(), EngineError> {
        self.kv_put_missing(ns, &[(suffix, value)]).await
    }

    /// Insert absent entries in one transaction, keeping the first value of each key.
    ///
    /// # Errors
    ///
    /// Returns a storage error if the entries cannot be read or committed.
    pub async fn kv_put_missing(
        &self,
        ns: KvNamespace,
        entries: &[(&str, &[u8])],
    ) -> Result<(), EngineError> {
        for _ in 0..8 {
            let txn = self
                .db
                .begin(IsolationLevel::SerializableSnapshot)
                .await
                .map_err(to_store_err)?;
            let mut changed = false;
            for &(suffix, value) in entries {
                let key = ns.key(suffix);
                if txn
                    .get(key.as_bytes())
                    .await
                    .map_err(to_store_err)?
                    .is_none()
                {
                    txn.put(key.as_bytes(), value).map_err(to_store_err)?;
                    changed = true;
                }
            }
            if !changed {
                txn.rollback();
                return Ok(());
            }
            match commit_durable(txn).await {
                Ok(()) => return Ok(()),
                Err(e) if e.kind() == ErrorKind::Transaction => {}
                Err(e) => return Err(to_store_err(e)),
            }
        }
        Err(EngineError::store(
            "KV insert conflict after repeated attempts",
        ))
    }

    /// Apply a batch only if all observed values still match. A missing
    /// value in a precondition means absent, in a write it means delete.
    ///
    /// # Errors
    /// Storage failures propagate. Rebuild the batch on `false`.
    #[must_use = "retry a stale snapshot"]
    pub async fn kv_compare_exchange(
        &self,
        expected: &[KvEntry<'_>],
        writes: &[KvEntry<'_>],
    ) -> Result<bool, EngineError> {
        let txn = self
            .db
            .begin(IsolationLevel::SerializableSnapshot)
            .await
            .map_err(to_store_err)?;
        for &(ns, suffix, value) in expected {
            if txn
                .get(ns.key(suffix).as_bytes())
                .await
                .map_err(to_store_err)?
                .as_deref()
                != value
            {
                txn.rollback();
                return Ok(false);
            }
        }
        for &(ns, suffix, value) in writes {
            let key = ns.key(suffix);
            match value {
                Some(bytes) => txn.put(key.as_bytes(), bytes),
                None => txn.delete(key.as_bytes()),
            }
            .map_err(to_store_err)?;
        }
        match commit_durable(txn).await {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == ErrorKind::Transaction => Ok(false),
            Err(e) => Err(to_store_err(e)),
        }
    }

    /// Delete a raw byte blob. A no-op when the key is absent.
    ///
    /// The full storage key is `ns.as_str() + suffix`.
    ///
    /// # Errors
    ///
    /// Returns [`EngineError::Store`] on storage failure.
    pub async fn kv_delete(&self, ns: KvNamespace, suffix: &str) -> Result<(), EngineError> {
        let key = ns.key(suffix);
        let mut batch = WriteBatch::new();
        batch.delete(key.as_bytes());
        write_durable(&self.db, batch).await.map_err(to_store_err)
    }

    /// Scan all keys within `ns` and return `(suffix, value)` pairs.
    ///
    /// Returns keys **without** the namespace prefix (i.e. just the suffix
    /// component) in lexicographic order. Callers should define suffix schemas
    /// that end with `/` delimiters for hierarchical scans.
    ///
    /// # Errors
    ///
    /// Returns [`EngineError::Store`] on storage failure or on invalid UTF-8
    /// in a key.
    pub async fn kv_scan_prefix(
        &self,
        ns: KvNamespace,
    ) -> Result<Vec<(String, Vec<u8>)>, EngineError> {
        self.kv_scan_prefix_at(ns, "").await
    }

    /// Scan only the matching suffixes, returning keys relative to the namespace.
    ///
    /// # Errors
    ///
    /// Returns a storage error if a key cannot be read or decoded.
    pub async fn kv_scan_prefix_at(
        &self,
        ns: KvNamespace,
        suffix: &str,
    ) -> Result<Vec<(String, Vec<u8>)>, EngineError> {
        let prefix = ns.key(suffix);
        let mut iter = self
            .db
            .scan_prefix(prefix.as_bytes(), ..)
            .await
            .map_err(to_store_err)?;
        let mut results = Vec::new();
        while let Some(kv) = iter.next().await.map_err(to_store_err)? {
            let full_key =
                std::str::from_utf8(&kv.key).map_err(|e| EngineError::store(e.to_string()))?;
            // Strip the namespace prefix so callers receive the suffix only.
            let suffix = full_key
                .strip_prefix(ns.as_str())
                .unwrap_or(full_key)
                .to_owned();
            results.push((suffix, kv.value.to_vec()));
        }
        Ok(results)
    }
}

// ── KvNamespace ───────────────────────────────────────────────────────────────

/// Namespace, key suffix and optional value for a conditional KV batch.
pub type KvEntry<'a> = (KvNamespace, &'a str, Option<&'a [u8]>);

/// A type-safe namespace prefix for raw KV operations on [`SlateDbStore`].
///
/// Prevents accidental writes to the engine's reserved key prefixes
/// (`e/`, `sv/`, `si/`, `om/`, `ot/`, `dl/`, `dt/`, `pr/`, `ib/`, `it/`,
/// `dr/`, `cp/`) by requiring callers to declare their prefix as a typed
/// constant rather than an inline `&str`.
///
/// ## Conventions
///
/// - Always end the prefix with `/` to keep namespaces unambiguous.
/// - Define namespaces as `const` in the module that owns the data.
/// - Never define a namespace that starts with an engine-reserved prefix.
///
/// ## Example
///
/// ```rust,no_run
/// use mako_engine::store_slatedb::KvNamespace;
///
/// const MY_NS: KvNamespace = KvNamespace::new("my_cache/");
///
/// # async fn example(store: mako_engine::store_slatedb::SlateDbStore) -> Result<(), mako_engine::error::EngineError> {
/// store.kv_put(MY_NS, "key1", b"hello").await?;
/// let val = store.kv_get(MY_NS, "key1").await?;
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct KvNamespace(&'static str);

impl KvNamespace {
    /// Create a new namespace constant.
    ///
    /// The prefix **must** be non-empty and end with `/`. This invariant is
    /// enforced by `assert!` — because all callers are `const` expressions,
    /// the check is evaluated at compile time and never incurs runtime cost.
    /// A missing trailing `/` causes cross-namespace key collisions:
    /// `kv_get(ns, "key")` produces `"my_cachex"` instead of `"my_cache/x"`.
    ///
    /// # Panics
    ///
    /// Panics at compile time if `prefix` is empty or does not end with `'/'`.
    #[must_use]
    pub const fn new(prefix: &'static str) -> Self {
        assert!(
            !prefix.is_empty() && matches!(prefix.as_bytes().last(), Some(&b'/')),
            "KvNamespace prefix must be non-empty and end with '/'"
        );
        Self(prefix)
    }

    /// Return the raw prefix string.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        self.0
    }

    /// Build the full storage key: `prefix + suffix`.
    #[must_use]
    pub fn key(self, suffix: &str) -> String {
        format!("{}{}", self.0, suffix)
    }
}

// ── Free helpers for append ───────────────────────────────────────────────────

fn check_version(expected: ExpectedVersion, actual: u64) -> Result<(), EngineError> {
    match expected {
        ExpectedVersion::NoStream if actual != 0 => Err(EngineError::VersionConflict {
            expected: 0,
            actual,
        }),
        ExpectedVersion::Exact(v) if actual != v => Err(EngineError::VersionConflict {
            expected: v,
            actual,
        }),
        _ => Ok(()),
    }
}

/// Read the stream version within an in-progress transaction.
///
/// The `get` call establishes a read dependency on `sv/{stream_id}` inside
/// the transaction's snapshot. With `Snapshot` isolation, this is enough to
/// ensure that two concurrent writers detect their write-write conflict on the
/// version key at commit time.
async fn read_version_in_txn(
    txn: &slatedb::DbTransaction,
    stream_id: &StreamId,
) -> Result<u64, EngineError> {
    match txn
        .get(sv_key(stream_id).as_bytes())
        .await
        .map_err(to_store_err)?
    {
        Some(bytes) if bytes.len() >= 8 => Ok(u64::from_le_bytes(bytes[..8].try_into().unwrap())),
        _ => Ok(0),
    }
}

/// Stamp `events` with store-assigned fields and buffer them into a transaction.
///
/// Also updates the stream-version cache (`sv/…`) and the stream-existence
/// index (`si/…`) in the same transaction buffer.
fn stamp_events_txn(
    txn: &slatedb::DbTransaction,
    stream_id: &StreamId,
    current_version: u64,
    events: &[NewEvent],
    now: OffsetDateTime,
) -> Result<Vec<EventEnvelope>, EngineError> {
    let mut envelopes = Vec::with_capacity(events.len());
    for (i, new_event) in events.iter().enumerate() {
        let seq = current_version + 1 + i as u64;
        let envelope = EventEnvelope::from_new(new_event.clone(), stream_id.clone(), seq, now);
        let value = serde_json::to_vec(&envelope).map_err(|e| EngineError::store(e.to_string()))?;
        txn.put(event_key(stream_id, seq).as_bytes(), value.as_slice())
            .map_err(to_store_err)?;
        envelopes.push(envelope);
    }
    let new_version = current_version + events.len() as u64;
    txn.put(
        sv_key(stream_id).as_bytes(),
        new_version.to_le_bytes().as_slice(),
    )
    .map_err(to_store_err)?;
    txn.put(si_key(stream_id).as_bytes(), b"")
        .map_err(to_store_err)?;
    Ok(envelopes)
}

/// Buffer outbox message payloads and their time-index entries into a transaction.
fn write_outbox_entries_txn(
    txn: &slatedb::DbTransaction,
    messages: &[OutboxMessage],
) -> Result<(), EngineError> {
    for msg in messages {
        let value = serde_json::to_vec(msg).map_err(|e| EngineError::outbox(e.to_string()))?;
        let ts_key = ot_key(msg.deliver_after.unwrap_or(msg.created_at), &msg.message_id);
        txn.put(om_key(&msg.message_id).as_bytes(), value.as_slice())
            .map_err(to_outbox_err)?;
        txn.put(ts_key.as_bytes(), b"").map_err(to_outbox_err)?;
    }
    Ok(())
}

/// Map a SlateDB transaction commit error to an [`EngineError`].
///
/// `ErrorKind::Transaction` means another writer committed `sv_key` between
/// our snapshot read and our commit — equivalent to a version conflict.
fn map_txn_commit_err(
    e: slatedb::Error,
    expected_version: ExpectedVersion,
    snapshot_version: u64,
) -> EngineError {
    if e.kind() == slatedb::ErrorKind::Transaction {
        let expected = match expected_version {
            ExpectedVersion::NoStream => 0,
            ExpectedVersion::Exact(v) => v,
            // Any: no check intended, but conflict still occurred; use
            // snapshot_version + 1 as a conservative lower bound for `actual`.
            ExpectedVersion::Any => snapshot_version,
        };
        // The true actual version is at least snapshot_version + 1 (the winner
        // appended at least one event). Callers use `is_version_conflict()` for
        // retry logic, not the exact actual value.
        EngineError::VersionConflict {
            expected,
            actual: snapshot_version + 1,
        }
    } else {
        to_store_err(e)
    }
}

// ── EventStore impl ───────────────────────────────────────────────────────────

impl EventStore for SlateDbStore {
    async fn load(&self, stream_id: &StreamId) -> Result<Vec<EventEnvelope>, EngineError> {
        self.load_from(stream_id, 0).await
    }

    async fn load_from(
        &self,
        stream_id: &StreamId,
        from_sequence: u64,
    ) -> Result<Vec<EventEnvelope>, EngineError> {
        // Use a range scan instead of a full prefix scan + in-process filter.
        // This avoids deserialising events that will be discarded, giving
        // O(k) behaviour where k = number of events returned rather than
        // O(n) where n = total events in the stream.
        let start_seq = from_sequence.saturating_add(1);
        let start = event_key(stream_id, start_seq);
        let end = event_prefix_end(stream_id);
        let mut iter = self
            .db
            .scan(start.as_bytes()..end.as_bytes())
            .await
            .map_err(to_store_err)?;
        let mut events = Vec::new();
        while let Some(kv) = iter.next().await.map_err(to_store_err)? {
            let event_env: EventEnvelope =
                serde_json::from_slice(&kv.value).map_err(|e| EngineError::store(e.to_string()))?;
            events.push(event_env);
        }
        Ok(events)
    }

    async fn fold_stream<T, F>(
        &self,
        stream_id: &StreamId,
        from_sequence: u64,
        initial: T,
        mut f: F,
    ) -> Result<T, EngineError>
    where
        T: Send,
        F: FnMut(T, EventEnvelope) -> Result<T, EngineError> + Send,
    {
        // Stream events one at a time without materialising a Vec, giving
        // constant-memory behaviour for large or long-lived streams.
        let start_seq = from_sequence.saturating_add(1);
        let start = event_key(stream_id, start_seq);
        let end = event_prefix_end(stream_id);
        let mut iter = self
            .db
            .scan(start.as_bytes()..end.as_bytes())
            .await
            .map_err(to_store_err)?;
        let mut acc = initial;
        while let Some(kv) = iter.next().await.map_err(to_store_err)? {
            let event_env: EventEnvelope =
                serde_json::from_slice(&kv.value).map_err(|e| EngineError::store(e.to_string()))?;
            acc = f(acc, event_env)?;
        }
        Ok(acc)
    }

    async fn stream_version(&self, stream_id: &StreamId) -> Result<u64, EngineError> {
        self.read_version(stream_id).await
    }

    async fn list_streams(&self, prefix: Option<&str>) -> Result<Vec<StreamId>, EngineError> {
        let scan_prefix = match prefix {
            Some(p) => format!("si/{p}"),
            None => "si/".to_string(),
        };
        let mut iter = self
            .db
            .scan_prefix(scan_prefix.as_bytes(), ..)
            .await
            .map_err(to_store_err)?;
        let mut streams = Vec::new();
        while let Some(kv) = iter.next().await.map_err(to_store_err)? {
            let key =
                std::str::from_utf8(&kv.key).map_err(|e| EngineError::store(e.to_string()))?;
            if let Some(stream_id_str) = key.strip_prefix("si/") {
                streams.push(
                    StreamId::try_new(stream_id_str)
                        .map_err(|e| EngineError::store(e.to_string()))?,
                );
            }
        }
        Ok(streams)
    }

    /// Paginated stream scan — native cursor-based implementation avoids
    /// materialising the full `si/` key space.
    ///
    /// Uses the `si/{prefix}{cursor_exclusive}` scan start position so the
    /// underlying SlateDB scan begins at the right lexicographic position,
    /// reading at most `limit` entries without loading the rest of the index.
    async fn list_streams_page(
        &self,
        prefix: Option<&str>,
        cursor: Option<&StreamId>,
        limit: usize,
    ) -> Result<Vec<StreamId>, EngineError> {
        if limit == 0 {
            return Ok(Vec::new());
        }

        let si_prefix = match prefix {
            Some(p) => format!("si/{p}"),
            None => "si/".to_string(),
        };

        // Determine the scan start key. When a cursor is provided, we advance
        // one byte beyond the cursor key to get an exclusive start (since
        // SlateDB's scan_range is inclusive on the left bound).
        //
        // We construct the exclusive start by appending a null byte (0x00) to
        // the cursor key — this is lexicographically the smallest key that sorts
        // strictly after the cursor key in a UTF-8 / ASCII stream-ID space.
        let start_key: Vec<u8> = match cursor {
            None => si_prefix.as_bytes().to_vec(),
            Some(c) => {
                let mut key = format!("si/{}{}", prefix.unwrap_or(""), c.as_str()).into_bytes();
                key.push(0x00); // exclusive: smallest key > cursor
                key
            }
        };

        // End key is the exclusive upper bound: `si/{prefix}` with the last
        // character incremented so the scan stops at the prefix boundary.
        // Build it by incrementing the last byte of the prefix — this gives the
        // correct lexicographic upper bound even for non-ASCII prefixes.
        let end_key: Option<Vec<u8>> = {
            let mut upper = si_prefix.into_bytes();
            // Find the last byte and increment; if overflow, pop and carry.
            let mut carried = true;
            while carried {
                if let Some(last) = upper.last_mut() {
                    if *last == u8::MAX {
                        upper.pop();
                    } else {
                        *last += 1;
                        carried = false;
                    }
                } else {
                    // All bytes overflowed → scan to end of key space.
                    carried = false;
                }
            }
            if upper.is_empty() {
                None // scan to end of entire key space
            } else {
                Some(upper)
            }
        };

        let mut iter = match end_key {
            Some(end) => self
                .db
                .scan(start_key.as_slice()..end.as_slice())
                .await
                .map_err(to_store_err)?,
            None => self
                .db
                .scan(start_key.as_slice()..)
                .await
                .map_err(to_store_err)?,
        };

        let si_prefix_str = match prefix {
            Some(p) => format!("si/{p}"),
            None => "si/".to_string(),
        };
        let mut streams = Vec::with_capacity(limit);
        while streams.len() < limit {
            match iter.next().await.map_err(to_store_err)? {
                None => break,
                Some(kv) => {
                    let key = std::str::from_utf8(&kv.key)
                        .map_err(|e| EngineError::store(e.to_string()))?;
                    if let Some(stream_id_str) = key.strip_prefix(&si_prefix_str) {
                        // Skip empty suffixes (guard for malformed keys).
                        if !stream_id_str.is_empty() {
                            streams.push(
                                StreamId::try_new(stream_id_str)
                                    .map_err(|e| EngineError::store(e.to_string()))?,
                            );
                        }
                    }
                }
            }
        }
        Ok(streams)
    }
}

// ── AtomicAppend impl ─────────────────────────────────────────────────────────

/// Reserve the receipt in the same transaction as its protocol answer.
async fn claim_protocol_receipt(
    txn: &slatedb::DbTransaction,
    c: &crate::event_store::CorrelationEntry,
) -> Result<bool, EngineError> {
    validate_correlation_tag(&c.tag)?;
    let prefix = ci_tag_prefix(c.tenant_id, &c.tag);
    let mut existing = txn
        .scan_prefix(prefix.as_bytes(), ..)
        .await
        .map_err(to_registry_err)?;
    if existing.next().await.map_err(to_registry_err)?.is_some() {
        return Ok(false);
    }
    let key = ci_key(c.tenant_id, &c.tag, c.process_id);
    let value =
        serde_json::to_vec(&c.identity).map_err(|e| EngineError::registry(e.to_string()))?;
    txn.put(key.as_bytes(), value.as_slice())
        .map_err(to_registry_err)?;
    Ok(true)
}

/// Register `deadlines` inside `txn`, keeping the `_count/dl` counter in step.
async fn write_deadlines_txn(
    txn: &slatedb::DbTransaction,
    deadlines: &[Deadline],
) -> Result<(), EngineError> {
    if deadlines.is_empty() {
        return Ok(());
    }
    let mut added = 0u64;
    for deadline in deadlines {
        let payload =
            serde_json::to_vec(deadline).map_err(|e| EngineError::deadline(e.to_string()))?;
        let dl_k = dl_key(&deadline.deadline_id());
        let time_key = dt_key(deadline.due_at(), &deadline.deadline_id());
        let stream_key = ds_key(deadline.stream_id(), &deadline.deadline_id());
        if let Some(bytes) = txn.get(dl_k.as_bytes()).await.map_err(to_deadline_err)? {
            let previous: Deadline =
                serde_json::from_slice(&bytes).map_err(|e| EngineError::deadline(e.to_string()))?;
            if previous.due_at() != deadline.due_at() {
                txn.delete(dt_key(previous.due_at(), &previous.deadline_id()).as_bytes())
                    .map_err(to_deadline_err)?;
            }
            if previous.stream_id() != deadline.stream_id() {
                txn.delete(ds_key(previous.stream_id(), &previous.deadline_id()).as_bytes())
                    .map_err(to_deadline_err)?;
            }
        } else {
            added += 1;
        }
        txn.put(dl_k.as_bytes(), payload.as_slice())
            .map_err(to_deadline_err)?;
        txn.put(time_key.as_bytes(), b"").map_err(to_deadline_err)?;
        txn.put(stream_key.as_bytes(), b"")
            .map_err(to_deadline_err)?;
    }
    if added > 0 {
        let count = read_dl_count_txn(txn).await?;
        txn.put(DL_COUNT_KEY, (count + added).to_le_bytes().as_slice())
            .map_err(to_deadline_err)?;
    }
    Ok(())
}

impl AtomicAppend for SlateDbStore {
    /// Write `batch` — events, outbox entries, deadlines and correlation
    /// entries — in one SSI transaction.
    ///
    /// ## Durability guarantee (WAL)
    ///
    /// SlateDB uses a write-ahead log (WAL) backed by the same object store as
    /// the SSTable data. `commit_durable` waits for the WAL entry to be
    /// flushed and acknowledged by the
    /// object store, so once this returns `Ok(_)` the whole batch survives a
    /// process crash and is replayed from the WAL on the next `open*`.
    ///
    /// Because all four parts land in the **same** transaction, they are all
    /// present or all absent after a crash: no committed event without its
    /// APERAK, its Frist, or the business key its counterparty's reply
    /// resolves through.
    async fn append(&self, batch: AppendBatch<'_>) -> Result<AppendResult, EngineError> {
        // Refuse a malformed batch before opening the transaction.
        batch.validate()?;
        let AppendBatch {
            stream_id,
            expected_version,
            events,
            outbox,
            deadlines,
            correlations,
        } = batch;

        //  always use SSI — never IsolationLevel::default() — so an
        // upstream SlateDB change to its default cannot silently degrade isolation.
        let txn = self
            .db
            .begin(IsolationLevel::SerializableSnapshot)
            .await
            .map_err(to_store_err)?;

        let current = read_version_in_txn(&txn, stream_id).await?;
        check_version(expected_version, current)?;
        self.check_quota(stream_id, current, events.len())?;

        let now = self.clock.now();
        let envelopes = stamp_events_txn(&txn, stream_id, current, events, now)?;

        // ── Outbox ────────────────────────────────────────────────────────────
        let messages: Vec<OutboxMessage> = outbox
            .iter()
            .map(|p| crate::outbox::materialise(p, stream_id, &envelopes, now))
            .collect();
        if !messages.is_empty() {
            let current_count = read_om_count_txn(&txn).await?;
            let new_count = current_count + messages.len() as u64;
            txn.put(OM_COUNT_KEY, new_count.to_le_bytes().as_slice())
                .map_err(to_outbox_err)?;
            write_outbox_entries_txn(&txn, &messages)?;
        }

        // ── Deadlines ─────────────────────────────────────────────────────────
        write_deadlines_txn(&txn, deadlines).await?;

        // ── Correlation index ─────────────────────────────────────────────────
        //
        // Same batch as the events, so a process is either wholly visible or
        // wholly absent: a key written afterwards could fail on its own and
        // leave a live process its counterparty's reply cannot find.
        for c in correlations {
            let k = ci_key(c.tenant_id, &c.tag, c.process_id);
            let v = serde_json::to_vec(&c.identity)
                .map_err(|e| EngineError::registry(e.to_string()))?;
            txn.put(k.as_bytes(), v.as_slice())
                .map_err(to_registry_err)?;
        }

        commit_durable(txn)
            .await
            .map_err(|e| map_txn_commit_err(e, expected_version, current))?;

        Ok(AppendResult {
            last_sequence: current + events.len() as u64,
            events: envelopes,
            outbox: messages,
        })
    }
}

impl crate::projection::ProjectionCheckpointStore for SlateDbStore {
    /// Load the checkpoint for `name` from per-stream cursor keys.
    ///
    /// Scans the prefix `cp/{name}/` and reconstructs a
    /// [`crate::projection::GlobalProjectionCheckpoint`] from the individual u64 LE cursor
    /// values.  Returns an empty checkpoint (all cursors zero) when no keys
    /// exist under the prefix yet, triggering a full replay from the
    /// beginning.
    async fn load_projection_checkpoint(
        &self,
        name: &str,
    ) -> Result<crate::projection::GlobalProjectionCheckpoint, EngineError> {
        let prefix = format!("cp/{name}/");
        let end = cp_prefix_end(name);
        let mut iter = self
            .db
            .scan(prefix.as_bytes()..end.as_bytes())
            .await
            .map_err(to_store_err)?;
        let mut cp = crate::projection::GlobalProjectionCheckpoint::new();
        while let Some(kv) = iter.next().await.map_err(to_store_err)? {
            let key_str = std::str::from_utf8(&kv.key)
                .map_err(|e| EngineError::store(format!("checkpoint key utf8: {e}")))?;
            let stream_id_str = key_str.strip_prefix(&prefix).ok_or_else(|| {
                EngineError::store(format!("unexpected checkpoint key: {key_str}"))
            })?;
            if kv.value.len() != 8 {
                return Err(EngineError::store(format!(
                    "checkpoint cursor for '{key_str}' is {} bytes, expected 8",
                    kv.value.len()
                )));
            }
            let seq = u64::from_le_bytes(kv.value[..8].try_into().unwrap());
            cp.advance(&StreamId::new(stream_id_str), seq);
        }
        Ok(cp)
    }

    /// Persist all cursors from `checkpoint` as individual per-stream keys.
    ///
    /// Writes the full set of cursors in a single `WriteBatch` so the
    /// operation is atomic — readers either see the previous generation or
    /// the new one, never a partial mix.
    async fn save_projection_checkpoint(
        &self,
        name: &str,
        checkpoint: &crate::projection::GlobalProjectionCheckpoint,
    ) -> Result<(), EngineError> {
        let mut batch = WriteBatch::new();
        for (stream_id, &seq) in &checkpoint.cursors {
            let key = cp_cursor_key(name, stream_id);
            batch.put(key.as_bytes(), seq.to_le_bytes().as_slice());
        }
        write_durable(&self.db, batch).await.map_err(to_store_err)?;
        Ok(())
    }

    /// Write only the cursors that advanced since `previous`.
    ///
    /// For deployments with tens of thousands of streams this is O(changed)
    /// instead of O(total), avoiding redundant writes on every catch-up cycle
    /// when only a handful of streams received new events.
    async fn advance_projection_cursors(
        &self,
        name: &str,
        previous: &crate::projection::GlobalProjectionCheckpoint,
        current: &crate::projection::GlobalProjectionCheckpoint,
    ) -> Result<(), EngineError> {
        let mut batch = WriteBatch::new();
        for (stream_id, &seq) in &current.cursors {
            if seq > previous.cursor_for(stream_id) {
                let key = cp_cursor_key(name, stream_id);
                batch.put(key.as_bytes(), seq.to_le_bytes().as_slice());
            }
        }
        // Only write if there is at least one changed cursor — SlateDB rejects empty batches.
        if batch.is_empty() {
            return Ok(());
        }
        write_durable(&self.db, batch).await.map_err(to_store_err)?;
        Ok(())
    }
}

// ── OutboxStore impl ──────────────────────────────────────────────────────────

impl OutboxStore for SlateDbStore {
    /// Atomically enqueues `messages` and increments the `_count/om` counter.
    ///
    /// Uses a snapshot-isolation transaction so the counter read-modify-write
    /// is safe under concurrent callers.  The outbox entries themselves have
    /// fresh UUIDs so there is no logical conflict risk — the transaction
    /// exists solely to keep the counter consistent.
    async fn enqueue(&self, messages: &[OutboxMessage]) -> Result<(), EngineError> {
        if messages.is_empty() {
            return Ok(());
        }
        //  always use SSI — never IsolationLevel::default().
        let txn = self
            .db
            .begin(IsolationLevel::SerializableSnapshot)
            .await
            .map_err(to_outbox_err)?;
        let current_count = read_om_count_txn(&txn).await?;
        let new_count = current_count + messages.len() as u64;
        txn.put(OM_COUNT_KEY, new_count.to_le_bytes().as_slice())
            .map_err(to_outbox_err)?;
        write_outbox_entries_txn(&txn, messages)?;
        commit_durable(txn).await.map_err(to_outbox_err)?;
        Ok(())
    }

    async fn pending(
        &self,
        limit: usize,
        now: OffsetDateTime,
    ) -> Result<Vec<OutboxMessage>, EngineError> {
        // Clamp pre-epoch to zero consistent with ot_key.
        let now_nanos = u64::try_from(now.unix_timestamp_nanos().max(0)).unwrap_or(u64::MAX);
        // Use a bounded range scan up to and including `now_nanos` so the
        // underlying LSM iterator never seeks past the present time boundary
        // even when there are many future-dated (rescheduled) entries.
        // This turns an O(n_past + n_future) scan into O(n_due).
        // The end key uses U+FFFF as the trailing byte so that all UUIDs for
        // a given timestamp nanosecond are included in the range.
        let end_key = format!("ot/{now_nanos:016x}/\u{FFFF}");
        let mut iter = self
            .db
            .scan_with_options(b"ot/".as_slice()..end_key.as_bytes(), &durable_scan())
            .await
            .map_err(to_outbox_err)?;
        let mut result = Vec::new();
        while let Some(kv) = iter.next().await.map_err(to_outbox_err)? {
            // Check limit FIRST before any parsing work.
            if result.len() >= limit {
                break;
            }
            // key = "ot/{ts_hex16}/{message_id_uuid}"
            let key =
                std::str::from_utf8(&kv.key).map_err(|e| EngineError::outbox(e.to_string()))?;
            let Some((_, msg_id_str)) = key
                .strip_prefix("ot/")
                .and_then(|rest| rest.split_once('/'))
            else {
                continue;
            };
            let msg_key = format!("om/{msg_id_str}");
            if let Some(msg_bytes) = self
                .db
                .get_with_options(msg_key.as_bytes(), &durable_read())
                .await
                .map_err(to_outbox_err)?
            {
                let msg: OutboxMessage = serde_json::from_slice(&msg_bytes)
                    .map_err(|e| EngineError::outbox(e.to_string()))?;
                // A reschedule between the scan and lookup invalidates the old index entry.
                let due = msg.deliver_after.unwrap_or(msg.created_at);
                if due <= now && key == ot_key(due, &msg.message_id) {
                    result.push(msg);
                }
            }
        }
        Ok(result)
    }

    /// Removes a delivered message and decrements the `_count/om` counter.
    ///
    /// Uses a snapshot-isolation transaction to keep the counter consistent
    /// with the `om/` key space under concurrent acknowledgers.
    ///
    /// Retries on a write conflict, exactly as [`reschedule`][Self::reschedule]
    /// does. Every acknowledgement writes the same `_count/om` key, so under two
    /// concurrent workers conflicts are routine, not exceptional. Returning the
    /// conflict made the caller read a delivered message as undelivered: it
    /// stayed in the outbox, came back on the next poll, and was sent again —
    /// a live loop that delivers duplicates for as long as the contention
    /// lasts, which is what a busy queue guarantees.
    async fn acknowledge(&self, id: OutboxMessageId) -> Result<(), EngineError> {
        const MAX_ACK_RETRIES: usize = 8;
        let msg_key = om_key(&id);
        for _attempt in 0..MAX_ACK_RETRIES {
            //  always use SSI — never IsolationLevel::default().
            let txn = self
                .db
                .begin(IsolationLevel::SerializableSnapshot)
                .await
                .map_err(to_outbox_err)?;
            let Some(msg_bytes) = txn.get(msg_key.as_bytes()).await.map_err(to_outbox_err)? else {
                // Already acknowledged — by an earlier attempt of this call, or
                // by another worker. Either way the message is gone, which is
                // what the caller asked for.
                txn.rollback();
                return Ok(());
            };
            let msg: OutboxMessage = serde_json::from_slice(&msg_bytes)
                .map_err(|e| EngineError::outbox(e.to_string()))?;
            let ts_key = ot_key(msg.deliver_after.unwrap_or(msg.created_at), &id);
            let current_count = read_om_count_txn(&txn).await?;
            let new_count = current_count.saturating_sub(1);
            txn.delete(msg_key.as_bytes()).map_err(to_outbox_err)?;
            txn.delete(ts_key.as_bytes()).map_err(to_outbox_err)?;
            txn.put(OM_COUNT_KEY, new_count.to_le_bytes().as_slice())
                .map_err(to_outbox_err)?;
            match commit_durable(txn).await {
                Ok(()) => return Ok(()),
                Err(e) if e.kind() == ErrorKind::Transaction => {
                    // Conflict: retry against the freshly-read state.
                }
                Err(e) => return Err(to_outbox_err(e)),
            }
        }
        Err(EngineError::outbox(
            "acknowledge conflict: too many retries",
        ))
    }

    async fn reschedule(
        &self,
        id: OutboxMessageId,
        deliver_after: OffsetDateTime,
    ) -> Result<(), EngineError> {
        //  use an SSI transaction instead of WriteBatch to prevent a
        // concurrent reschedule race.  Under WriteBatch two racing calls could
        // each read the old timestamp, compute a new ts_key, then write — the
        // loser's delete would silently remove an already-updated entry.
        const MAX_RESCHEDULE_RETRIES: usize = 8;
        let msg_key = om_key(&id);
        for _attempt in 0..MAX_RESCHEDULE_RETRIES {
            let txn = self
                .db
                .begin(IsolationLevel::SerializableSnapshot)
                .await
                .map_err(to_outbox_err)?;
            let Some(msg_bytes) = txn.get(msg_key.as_bytes()).await.map_err(to_outbox_err)? else {
                // Message was acknowledged while we were rescheduling — no-op.
                txn.rollback();
                return Ok(());
            };
            let mut msg: OutboxMessage = serde_json::from_slice(&msg_bytes)
                .map_err(|e| EngineError::outbox(e.to_string()))?;
            let old_ts_key = ot_key(msg.deliver_after.unwrap_or(msg.created_at), &id);
            msg.deliver_after = Some(deliver_after);
            msg.attempt_count += 1;
            let new_ts_key = ot_key(deliver_after, &id);
            let new_value =
                serde_json::to_vec(&msg).map_err(|e| EngineError::outbox(e.to_string()))?;
            txn.delete(old_ts_key.as_bytes()).map_err(to_outbox_err)?;
            txn.put(msg_key.as_bytes(), new_value.as_slice())
                .map_err(to_outbox_err)?;
            txn.put(new_ts_key.as_bytes(), b"").map_err(to_outbox_err)?;
            match commit_durable(txn).await {
                Ok(()) => return Ok(()),
                Err(e) if e.kind() == ErrorKind::Transaction => {
                    // Conflict: retry with the freshly-read state.
                }
                Err(e) => return Err(to_outbox_err(e)),
            }
        }
        Err(EngineError::outbox("reschedule conflict: too many retries"))
    }

    async fn record_first_attempt(
        &self,
        id: OutboxMessageId,
        at: OffsetDateTime,
    ) -> Result<Option<OffsetDateTime>, EngineError> {
        // SSI read-modify-write, like `reschedule`: a concurrent reschedule of
        // the same entry must not lose the stamp, and the stamp must not
        // overwrite a reschedule's attempt count.
        const MAX_RETRIES: usize = 8;
        let msg_key = om_key(&id);
        for _attempt in 0..MAX_RETRIES {
            let txn = self
                .db
                .begin(IsolationLevel::SerializableSnapshot)
                .await
                .map_err(to_outbox_err)?;
            let Some(msg_bytes) = txn.get(msg_key.as_bytes()).await.map_err(to_outbox_err)? else {
                txn.rollback();
                return Ok(None);
            };
            let mut msg: OutboxMessage = serde_json::from_slice(&msg_bytes)
                .map_err(|e| EngineError::outbox(e.to_string()))?;
            if let Some(recorded) = msg.first_attempt_at {
                txn.rollback();
                return Ok(Some(recorded));
            }
            msg.first_attempt_at = Some(at);
            let value = serde_json::to_vec(&msg).map_err(|e| EngineError::outbox(e.to_string()))?;
            txn.put(msg_key.as_bytes(), value.as_slice())
                .map_err(to_outbox_err)?;
            match commit_durable(txn).await {
                Ok(()) => return Ok(Some(at)),
                Err(e) if e.kind() == ErrorKind::Transaction => {}
                Err(e) => return Err(to_outbox_err(e)),
            }
        }
        Err(EngineError::outbox(
            "record_first_attempt conflict: too many retries",
        ))
    }

    /// Returns the number of pending outbox messages.
    ///
    /// **O(1)** — reads the `_count/om` counter key that is maintained
    /// atomically by [`enqueue`][Self::enqueue] and
    /// [`acknowledge`][Self::acknowledge].
    async fn len(&self) -> Result<usize, EngineError> {
        Ok(usize::try_from(read_om_count(&self.db).await?).unwrap_or(usize::MAX))
    }
}

/// Counter key for the number of registered deadlines.
///
/// Stored as 8-byte little-endian u64. Updated atomically in every
/// [`DeadlineStore::register`] and [`DeadlineStore::cancel`] call.
const DL_COUNT_KEY: &[u8] = b"_count/dl";

/// Read the `_count/dl` counter within an in-progress transaction.
async fn read_dl_count_txn(txn: &slatedb::DbTransaction) -> Result<u64, EngineError> {
    match txn.get(DL_COUNT_KEY).await.map_err(to_deadline_err)? {
        None => Ok(0), // counter not yet written — store is empty, expected on first register
        Some(bytes) if bytes.len() == 8 => Ok(u64::from_le_bytes(bytes[..8].try_into().unwrap())),
        Some(bytes) => Err(EngineError::deadline(format!(
            "_count/dl corrupt: expected 8-byte little-endian u64, got {} bytes",
            bytes.len()
        ))),
    }
}

/// Counter key for the number of registered process identity entries (`pr/` keys).
///
/// Stored as 8-byte little-endian u64. Updated atomically in every
/// [`ProcessRegistry::register`] and [`ProcessRegistry::remove`] call.
const PR_COUNT_KEY: &[u8] = b"_count/pr";

/// Read the `_count/pr` counter within an in-progress transaction.
async fn read_pr_count_txn(txn: &slatedb::DbTransaction) -> Result<u64, EngineError> {
    match txn.get(PR_COUNT_KEY).await.map_err(to_registry_err)? {
        None => Ok(0), // counter not yet written — store is empty, expected on first register
        Some(bytes) if bytes.len() == 8 => Ok(u64::from_le_bytes(bytes[..8].try_into().unwrap())),
        Some(bytes) => Err(EngineError::registry(format!(
            "_count/pr corrupt: expected 8-byte little-endian u64, got {} bytes",
            bytes.len()
        ))),
    }
}

// ── SlateDbDeadlineStore ──────────────────────────────────────────────────────

/// Durable [`DeadlineStore`] backed by SlateDB.
///
/// Key schema:
/// - `dl/{deadline_id}` → `JSON(Deadline)` — deadline payload
/// - `dt/{due_nanos:016x}/{deadline_id}` → `""` — time-sorted index for `due_now`
/// - `ds/{stream_id}/{deadline_id}` → `""` — reverse index for `for_stream` (O(k))
/// - `_count/dl` → u64 LE — O(1) total deadline count
///
/// All writes use SSI transactions: registering increments `_count/dl` and
/// writes all three payload/index entries atomically; cancelling decrements the
/// counter and deletes all three entries atomically.
///
/// Obtain via [`SlateDbStore::as_deadline_store`].
#[derive(Clone)]
pub struct SlateDbDeadlineStore {
    clock: crate::clock::BusinessClock,
    db: Db,
}

enum DeadlineWrite<'a> {
    Register(&'a Deadline),
    Cancel(DeadlineId),
}

impl SlateDbDeadlineStore {
    // Independent deadlines share the counter. Repeat the full mutation against
    // a fresh snapshot after a write conflict, including reading the old indexes.
    async fn update(&self, change: DeadlineWrite<'_>) -> Result<(), EngineError> {
        for _ in 0..8 {
            let txn = self
                .db
                .begin(IsolationLevel::SerializableSnapshot)
                .await
                .map_err(to_deadline_err)?;
            match change {
                DeadlineWrite::Register(deadline) => {
                    write_deadlines_txn(&txn, std::slice::from_ref(deadline)).await?;
                }
                DeadlineWrite::Cancel(id) => {
                    let key = dl_key(&id);
                    let Some(bytes) = txn.get(key.as_bytes()).await.map_err(to_deadline_err)?
                    else {
                        return Ok(());
                    };
                    let deadline: Deadline = serde_json::from_slice(&bytes)
                        .map_err(|e| EngineError::deadline(e.to_string()))?;
                    let count = read_dl_count_txn(&txn).await?;
                    txn.put(
                        DL_COUNT_KEY,
                        count.saturating_sub(1).to_le_bytes().as_slice(),
                    )
                    .map_err(to_deadline_err)?;
                    txn.delete(key.as_bytes()).map_err(to_deadline_err)?;
                    txn.delete(dt_key(deadline.due_at(), &id).as_bytes())
                        .map_err(to_deadline_err)?;
                    txn.delete(ds_key(deadline.stream_id(), &id).as_bytes())
                        .map_err(to_deadline_err)?;
                }
            }
            match commit_durable(txn).await {
                Ok(()) => return Ok(()),
                Err(e) if e.kind() == ErrorKind::Transaction => tokio::task::yield_now().await,
                Err(e) => return Err(to_deadline_err(e)),
            }
        }
        Err(EngineError::transient_deadline(
            "deadline update conflict: too many retries",
        ))
    }
}

impl DeadlineStore for SlateDbDeadlineStore {
    async fn register(&self, deadline: &Deadline) -> Result<(), EngineError> {
        self.update(DeadlineWrite::Register(deadline)).await
    }

    async fn cancel(&self, id: DeadlineId) -> Result<(), EngineError> {
        self.update(DeadlineWrite::Cancel(id)).await
    }

    async fn due_now(&self, limit: usize) -> Result<DueNowResult, EngineError> {
        self.due_at(limit, self.clock.now()).await
    }

    async fn due_at(&self, limit: usize, now: OffsetDateTime) -> Result<DueNowResult, EngineError> {
        let now_nanos = u64::try_from(now.unix_timestamp_nanos().max(0)).unwrap_or(u64::MAX);
        // Use a bounded range scan up to and including `now_nanos` so the
        // underlying LSM iterator stops at the present time boundary rather than
        // scanning all future-dated entries before our application-level break
        // Bounded dt/ scan pattern, mirrors load_from for events.
        let end_key = format!("dt/{now_nanos:016x}/\u{FFFF}");
        let mut iter = self
            .db
            .scan_with_options(b"dt/".as_slice()..end_key.as_bytes(), &durable_scan())
            .await
            .map_err(to_deadline_err)?;
        let mut deadlines = Vec::new();

        while let Some(kv) = iter.next().await.map_err(to_deadline_err)? {
            let key =
                std::str::from_utf8(&kv.key).map_err(|e| EngineError::deadline(e.to_string()))?;
            // key = "dt/{16 hex}/{deadline_id_uuid}"
            let Some((_, id_str)) = key
                .strip_prefix("dt/")
                .and_then(|rest| rest.split_once('/'))
            else {
                continue;
            };
            let dl_k = format!("dl/{id_str}");
            if let Some(bytes) = self
                .db
                .get_with_options(dl_k.as_bytes(), &durable_read())
                .await
                .map_err(to_deadline_err)?
            {
                let deadline: Deadline = serde_json::from_slice(&bytes)
                    .map_err(|e| EngineError::deadline(e.to_string()))?;
                // A concurrent reschedule can replace the record after the index scan.
                if deadline.due_at() > now
                    || key != dt_key(deadline.due_at(), &deadline.deadline_id())
                {
                    continue;
                }
                if deadlines.len() == limit {
                    return Ok(DueNowResult {
                        deadlines,
                        has_more: true,
                    });
                }
                deadlines.push(deadline);
            }
        }

        Ok(DueNowResult {
            deadlines,
            has_more: false,
        })
    }

    async fn for_stream(&self, stream_id: &StreamId) -> Result<Vec<Deadline>, EngineError> {
        // O(k) lookup via the `ds/{stream_id}/` reverse index.
        // k = number of deadlines registered for this stream (typically 0–2).
        let prefix = ds_stream_prefix(stream_id);
        let mut iter = self
            .db
            .scan_prefix(prefix.as_bytes(), ..)
            .await
            .map_err(to_deadline_err)?;
        let mut result = Vec::new();
        while let Some(kv) = iter.next().await.map_err(to_deadline_err)? {
            // ds-key format: "ds/{stream_id}/{deadline_id}"
            let key =
                std::str::from_utf8(&kv.key).map_err(|e| EngineError::deadline(e.to_string()))?;
            let deadline_id_str = match key.strip_prefix(prefix.as_str()) {
                Some(id) if !id.is_empty() => id,
                _ => continue,
            };
            let dl_k = format!("dl/{deadline_id_str}");
            if let Some(bytes) = self
                .db
                .get(dl_k.as_bytes())
                .await
                .map_err(to_deadline_err)?
            {
                let deadline: Deadline = serde_json::from_slice(&bytes)
                    .map_err(|e| EngineError::deadline(e.to_string()))?;
                if deadline.stream_id() == stream_id {
                    result.push(deadline);
                }
            }
        }
        Ok(result)
    }

    /// Returns the number of registered deadlines.
    ///
    /// # Performance
    ///
    /// **O(1)** — reads the `_count/dl` counter key maintained by
    /// [`register`][Self::register] and [`cancel`][Self::cancel].
    ///
    /// On first call against a store that was created before the counter key
    /// existed (upgrade path), performs a one-time O(n) bootstrap scan,
    /// persists the count, and returns the result. All subsequent calls are O(1).
    async fn len(&self) -> Result<usize, EngineError> {
        // Try O(1) counter first.
        match self.db.get(DL_COUNT_KEY).await.map_err(to_deadline_err)? {
            Some(bytes) if bytes.len() == 8 => {
                return Ok(
                    usize::try_from(u64::from_le_bytes(bytes[..8].try_into().unwrap()))
                        .unwrap_or(usize::MAX),
                );
            }
            _ => {} // not yet initialised — fall through to bootstrap scan
        }
        // One-time bootstrap: scan all dl/ keys and persist the counter.
        let mut iter = self
            .db
            .scan_prefix(b"dl/", ..)
            .await
            .map_err(to_deadline_err)?;
        let mut count = 0u64;
        while iter.next().await.map_err(to_deadline_err)?.is_some() {
            count += 1;
        }
        let mut batch = WriteBatch::new();
        batch.put(DL_COUNT_KEY, count.to_le_bytes().as_slice());
        // Best-effort write — len() is a health-check helper; ignore errors.
        let _ = write_durable(&self.db, batch).await;
        Ok(usize::try_from(count).unwrap_or(usize::MAX))
    }
}

// ── SlateDbProcessRegistry ────────────────────────────────────────────────────

/// Durable [`ProcessRegistry`] backed by SlateDB.
///
/// Key schema:
/// - `pr/{tenant_id}/{routing_key}` → `JSON(ProcessIdentity)` — 1:1 routing
/// - `ci/{tenant_id}/{tag}/{process_id}` → `JSON(ProcessIdentity)` — 1:many correlated index
///
/// `TenantId` is always a 36-character UUID, giving fixed-length prefixes
/// `pr/{36-chars}/` and `ci/{36-chars}/` that efficiently scope per-tenant scans.
///
/// Obtain via [`SlateDbStore::as_process_registry`].
#[derive(Clone)]
pub struct SlateDbProcessRegistry {
    db: Db,
}

impl ProcessRegistry for SlateDbProcessRegistry {
    async fn register(
        &self,
        tenant_id: TenantId,
        key: &RegistryKey,
        identity: ProcessIdentity,
    ) -> Result<(), EngineError> {
        let k = pr_key(tenant_id, key);
        let v = serde_json::to_vec(&identity).map_err(|e| EngineError::registry(e.to_string()))?;
        // An SSI transaction writes the routing entry and increments the
        // _count/pr counter atomically; a blind WriteBatch would let two
        // concurrent writers lose an increment.
        let txn = self
            .db
            .begin(IsolationLevel::SerializableSnapshot)
            .await
            .map_err(to_registry_err)?;
        // Only increment if this is a new key (not an update of an existing entry).
        let is_new = txn
            .get(k.as_bytes())
            .await
            .map_err(to_registry_err)?
            .is_none();
        if is_new {
            let current_count = read_pr_count_txn(&txn).await?;
            txn.put(PR_COUNT_KEY, (current_count + 1).to_le_bytes().as_slice())
                .map_err(to_registry_err)?;
        }
        txn.put(k.as_bytes(), v.as_slice())
            .map_err(to_registry_err)?;
        commit_durable(txn).await.map_err(to_registry_err)?;
        Ok(())
    }

    async fn lookup(
        &self,
        tenant_id: TenantId,
        key: &RegistryKey,
    ) -> Result<Option<ProcessIdentity>, EngineError> {
        let k = pr_key(tenant_id, key);
        match self.db.get(k.as_bytes()).await.map_err(to_registry_err)? {
            Some(bytes) => {
                let identity: ProcessIdentity = serde_json::from_slice(&bytes)
                    .map_err(|e| EngineError::registry(e.to_string()))?;
                Ok(Some(identity))
            }
            None => Ok(None),
        }
    }

    async fn remove(&self, tenant_id: TenantId, key: &RegistryKey) -> Result<(), EngineError> {
        let k = pr_key(tenant_id, key);
        // Use SSI transaction to atomically delete the entry and decrement
        // _count/pr. No-op if the key does not exist.
        let txn = self
            .db
            .begin(IsolationLevel::SerializableSnapshot)
            .await
            .map_err(to_registry_err)?;
        if txn
            .get(k.as_bytes())
            .await
            .map_err(to_registry_err)?
            .is_some()
        {
            let current_count = read_pr_count_txn(&txn).await?;
            txn.put(
                PR_COUNT_KEY,
                current_count.saturating_sub(1).to_le_bytes().as_slice(),
            )
            .map_err(to_registry_err)?;
            txn.delete(k.as_bytes()).map_err(to_registry_err)?;
        }
        commit_durable(txn).await.map_err(to_registry_err)?;
        Ok(())
    }

    /// Returns the number of registered process identity entries.
    ///
    /// # Performance
    ///
    /// **O(1)** — reads the `_count/pr` counter key maintained by
    /// [`register`][Self::register] and [`remove`][Self::remove].
    ///
    /// On first call against a store created before the counter key existed
    /// (upgrade path), performs a one-time O(n) bootstrap scan, persists the
    /// count, and returns the result. All subsequent calls are O(1).
    async fn len(&self) -> Result<usize, EngineError> {
        // Try O(1) counter first.
        match self.db.get(PR_COUNT_KEY).await.map_err(to_registry_err)? {
            Some(bytes) if bytes.len() == 8 => {
                return Ok(
                    usize::try_from(u64::from_le_bytes(bytes[..8].try_into().unwrap()))
                        .unwrap_or(usize::MAX),
                );
            }
            _ => {} // not yet initialised — fall through to bootstrap scan
        }
        // One-time bootstrap: scan all pr/ keys and persist the counter.
        let mut iter = self
            .db
            .scan_prefix(b"pr/", ..)
            .await
            .map_err(to_registry_err)?;
        let mut count = 0u64;
        while iter.next().await.map_err(to_registry_err)?.is_some() {
            count += 1;
        }
        let mut batch = WriteBatch::new();
        batch.put(PR_COUNT_KEY, count.to_le_bytes().as_slice());
        // Best-effort write — len() is a health-check helper; ignore errors.
        let _ = write_durable(&self.db, batch).await;
        Ok(usize::try_from(count).unwrap_or(usize::MAX))
    }

    /// Associate `process_id`/`identity` with `tag` for `tenant_id`.
    ///
    /// Key: `ci/{tenant_id}/{tag}/{process_id}` → `JSON(ProcessIdentity)`.
    /// Multiple processes can be registered under the same `(tenant_id, tag)`.
    async fn register_correlated(
        &self,
        tenant_id: TenantId,
        tag: &str,
        process_id: crate::ids::ProcessId,
        identity: ProcessIdentity,
    ) -> Result<(), EngineError> {
        validate_correlation_tag(tag)?;
        let k = ci_key(tenant_id, tag, process_id);
        let v = serde_json::to_vec(&identity).map_err(|e| EngineError::registry(e.to_string()))?;
        let mut batch = WriteBatch::new();
        batch.put(k.as_bytes(), v.as_slice());
        write_durable(&self.db, batch)
            .await
            .map_err(to_registry_err)?;
        Ok(())
    }

    /// Return all `ProcessIdentity` values registered under `(tenant_id, tag)`.
    ///
    /// Scans the `ci/{tenant_id}/{tag}/` prefix — O(k) where k is the number
    /// of processes under this tag. For MABIS billing aggregation with a single
    /// Bilanzkreis, k is typically ≤ 100 (one per MaLo).
    async fn lookup_correlated(
        &self,
        tenant_id: TenantId,
        tag: &str,
    ) -> Result<Vec<ProcessIdentity>, EngineError> {
        validate_correlation_tag(tag)?;
        let prefix = ci_tag_prefix(tenant_id, tag);
        let mut iter = self
            .db
            .scan_prefix(prefix.as_bytes(), ..)
            .await
            .map_err(to_registry_err)?;

        let mut results = Vec::new();
        while let Some(entry) = iter.next().await.map_err(to_registry_err)? {
            let identity: ProcessIdentity = serde_json::from_slice(&entry.value)
                .map_err(|e| EngineError::registry(e.to_string()))?;
            results.push(identity);
        }
        Ok(results)
    }

    /// Remove `process_id` from the `(tenant_id, tag)` fan-out set.
    ///
    /// Deletes the `ci/{tenant_id}/{tag}/{process_id}` key. No-op when the
    /// entry does not exist.
    async fn remove_correlated(
        &self,
        tenant_id: TenantId,
        tag: &str,
        process_id: crate::ids::ProcessId,
    ) -> Result<(), EngineError> {
        validate_correlation_tag(tag)?;
        let k = ci_key(tenant_id, tag, process_id);
        let mut batch = WriteBatch::new();
        batch.delete(k.as_bytes());
        write_durable(&self.db, batch)
            .await
            .map_err(to_registry_err)?;
        Ok(())
    }
}

// ── SlateDbSnapshotStore ──────────────────────────────────────────────────────

/// Durable [`SnapshotStore`] backed by SlateDB.
///
/// Key schema:
/// - `sn/{stream_id}` → `JSON(Snapshot)` — most recent snapshot per stream.
///
/// One snapshot is retained per stream. `save` atomically overwrites the
/// previous snapshot via a `WriteBatch`. This is safe because snapshots are
/// performance hints only — if a snapshot is lost in a crash between writes,
/// the engine falls back to full event replay, which is always correct.
///
/// # Snapshot interval recommendation
///
/// Take a snapshot every 100 events (`Snapshot::should_take(count, last, 100)`).
/// This bounds replay to at most 100 tail events per command dispatch even for
/// streams that have accumulated thousands of events (e.g. MABIS billing,
/// long-lived GPKE processes).
///
/// Obtain via [`SlateDbStore::as_snapshot_store`].
#[derive(Clone)]
pub struct SlateDbSnapshotStore {
    db: Db,
}

fn to_snapshot_err(e: &slatedb::Error) -> EngineError {
    tracing::error!(error = %e, "snapshot store error");
    if slatedb_error_is_transient(e) {
        EngineError::transient_snapshot(slatedb_error_kind_str(e))
    } else {
        EngineError::snapshot(slatedb_error_kind_str(e))
    }
}

impl SnapshotStore for SlateDbSnapshotStore {
    async fn save(&self, snapshot: &Snapshot) -> Result<(), EngineError> {
        let key = sn_key(&snapshot.stream_id);
        let value =
            serde_json::to_vec(snapshot).map_err(|e| EngineError::snapshot(e.to_string()))?;
        let mut batch = WriteBatch::new();
        batch.put(key.as_bytes(), value.as_slice());
        write_durable(&self.db, batch)
            .await
            .map_err(|e| to_snapshot_err(&e))?;
        Ok(())
    }

    async fn load(&self, stream_id: &StreamId) -> Result<Option<Snapshot>, EngineError> {
        let key = sn_key(stream_id);
        match self
            .db
            .get(key.as_bytes())
            .await
            .map_err(|e| to_snapshot_err(&e))?
        {
            None => Ok(None),
            Some(bytes) => {
                let snapshot: Snapshot = serde_json::from_slice(&bytes)
                    .map_err(|e| EngineError::snapshot(e.to_string()))?;
                Ok(Some(snapshot))
            }
        }
    }
}

// ── SlateDbInboxStore ─────────────────────────────────────────────────────────

/// Durable [`InboxStore`] backed by SlateDB with TTL support.
///
/// Key schema:
/// - `ib/{inbox_key}` → `C{claim id}{lease expiry}` while claimed, `A` once
///   accepted
/// - `it/{ts_nanos:016x}/{nonce_uuid}` → `"{inbox_key}"` — time-sorted index for TTL purge
///
/// The time index enables [`purge_expired`] to range-delete all entries older
/// than a configurable TTL window without scanning the full `ib/` namespace.
///
/// # Atomicity
///
/// `claim`, `accept` and `abandon` each run as one **Serializable Snapshot
/// Isolation** transaction (`IsolationLevel::SerializableSnapshot`): the read
/// of `ib/{key}` enters the transaction's read set, so a concurrent write to
/// the key is a commit conflict that is retried on the state it left. That
/// makes claiming linearisable across Tokio tasks and across `makod` instances
/// sharing one SlateDB, and it is what fences settlement: `accept` and
/// `abandon` write only while the stored claim id is theirs.
///
/// # Retention
///
/// Call [`purge_expired`] periodically to reclaim storage; nothing else
/// purges. The retention is the caller's: `makod` keeps keys for 8 days,
/// above the 7 days asx 0.24 requires of an AS4 dedup store.
///
/// Obtain via [`SlateDbStore::as_inbox_store`].
///
/// [`purge_expired`]: SlateDbInboxStore::purge_expired
#[derive(Clone)]
pub struct SlateDbInboxStore {
    db: Db,
    /// How long an unsettled claim holds its key ([`crate::inbox::CLAIM_LEASE`]
    /// unless [`Self::with_claim_lease`] set another).
    lease: std::time::Duration,
}

impl SlateDbInboxStore {
    /// The same store with an unsettled claim held for `lease` instead of
    /// [`crate::inbox::CLAIM_LEASE`].
    ///
    /// The lease runs on the wall clock, so a test that waits it out — a
    /// store conformance suite — sets a lease of seconds.
    #[must_use]
    pub fn with_claim_lease(mut self, lease: std::time::Duration) -> Self {
        self.lease = lease;
        self
    }

    /// Delete all inbox entries whose registration timestamp is older than
    /// `before`.
    ///
    /// Scans the `it/` time index up to `before`, deletes both the time-index
    /// entry and the corresponding `ib/` sentinel in a single `WriteBatch`
    /// per scanned entry.
    ///
    /// Recommended TTL: `OffsetDateTime::now_utc() - Duration::hours(96)`
    /// (72h AS4 retry window + 24h safety margin).
    ///
    /// # Errors
    ///
    /// Returns [`EngineError::Inbox`] on storage failure.
    pub async fn purge_expired(&self, before: OffsetDateTime) -> Result<usize, EngineError> {
        let cutoff_nanos = u64::try_from(before.unix_timestamp_nanos().max(0)).unwrap_or(0);
        let mut iter = self
            .db
            .scan_prefix(b"it/", ..)
            .await
            .map_err(to_inbox_err)?;
        let mut purged = 0usize;
        // Collect all deletions into a single batch per 1000 entries to avoid
        // O(n) round-trips.
        let mut batch = WriteBatch::new();

        while let Some(kv) = iter.next().await.map_err(to_inbox_err)? {
            let key_str =
                std::str::from_utf8(&kv.key).map_err(|e| EngineError::inbox(e.to_string()))?;
            // key_str = "it/{16 hex}/{nonce_uuid}"
            let rest = match key_str.strip_prefix("it/") {
                Some(r) if r.len() >= 17 => r,
                _ => continue,
            };
            let entry_nanos = u64::from_str_radix(&rest[..16], 16).unwrap_or(u64::MAX);
            if entry_nanos >= cutoff_nanos {
                break;
            }
            // value = the original inbox key
            let inbox_key =
                std::str::from_utf8(&kv.value).map_err(|e| EngineError::inbox(e.to_string()))?;
            let ib_k = ib_key(inbox_key);
            batch.delete(kv.key.as_ref());
            batch.delete(ib_k.as_bytes());
            purged += 1;
            // Flush every 1000 deletions to bound memory usage.
            if purged.is_multiple_of(1000) {
                write_durable(&self.db, std::mem::replace(&mut batch, WriteBatch::new()))
                    .await
                    .map_err(to_inbox_err)?;
            }
        }
        // Flush any remaining deletions. Use WriteBatch::is_empty() rather than
        // `purged % 1000 != 0` to avoid the off-by-one where a final batch that
        // lands on an exact multiple of 1000 is silently skipped.
        if !batch.is_empty() {
            write_durable(&self.db, batch).await.map_err(to_inbox_err)?;
        }
        Ok(purged)
    }
}

use crate::ids::InboxClaimId;
use crate::inbox::InboxClaim;

/// Refuse a key too long to store, on every phase.
///
/// All three phases check it rather than `claim` alone: `accept` and `abandon`
/// are reachable from a recovery path that did not just claim, and a key the
/// backend cannot store must fail loudly wherever it arrives.
fn check_inbox_key_len(key: &str) -> Result<(), EngineError> {
    if key.len() > crate::inbox::MAX_INBOX_KEY_LEN {
        return Err(EngineError::inbox(format!(
            "inbox key is {} bytes, exceeds maximum of {}",
            key.len(),
            crate::inbox::MAX_INBOX_KEY_LEN,
        )));
    }
    Ok(())
}

impl SlateDbInboxStore {
    /// Encode an unsettled claim: `C`, the claim id (36 characters), then the
    /// lease expiry as RFC 3339.
    fn claimed_value(id: InboxClaimId, until: OffsetDateTime) -> Vec<u8> {
        let mut v = vec![b'C'];
        v.extend_from_slice(id.to_string().as_bytes());
        v.extend_from_slice(
            until
                .format(&time::format_description::well_known::Rfc3339)
                .unwrap_or_default()
                .as_bytes(),
        );
        v
    }

    /// The claim id and lease expiry of a stored claim; `None` when the value
    /// is not a claim or does not decode.
    fn decode_claim(value: &[u8]) -> Option<(InboxClaimId, Option<OffsetDateTime>)> {
        let rest = value.strip_prefix(b"C")?;
        let id = std::str::from_utf8(rest.get(..36)?).ok()?;
        let id = InboxClaimId::from_uuid(uuid::Uuid::parse_str(id).ok()?);
        let until = std::str::from_utf8(&rest[36..]).ok().and_then(|t| {
            OffsetDateTime::parse(t, &time::format_description::well_known::Rfc3339).ok()
        });
        Some((id, until))
    }

    /// Whether a stored claim's lease has run out and may be taken over.
    ///
    /// An undecodable value counts as expired: the alternative is a key no
    /// delivery can ever claim, which strands the message permanently. A
    /// corrupt lease should cost one reprocessing, not the message.
    fn lease_expired(value: &[u8], now: OffsetDateTime) -> bool {
        Self::decode_claim(value)
            .and_then(|(_, until)| until)
            .is_none_or(|until| until <= now)
    }

    /// Settle the claim `claim` on `key`: `Some(value)` writes the value,
    /// `None` deletes the key. Fenced: only the claim that holds the key
    /// settles it, and a refused settlement writes nothing.
    async fn settle(
        &self,
        phase: &str,
        key: &str,
        claim: InboxClaimId,
        value: Option<&[u8]>,
    ) -> Result<(), EngineError> {
        const MAX_SETTLE_RETRIES: usize = 8;
        check_inbox_key_len(key)?;
        let ib_k = ib_key(key);
        for _attempt in 0..MAX_SETTLE_RETRIES {
            let txn = self
                .db
                .begin(IsolationLevel::SerializableSnapshot)
                .await
                .map_err(to_inbox_err)?;
            let held = txn
                .get(ib_k.as_bytes())
                .await
                .map_err(to_inbox_err)?
                .as_deref()
                .and_then(Self::decode_claim)
                .is_some_and(|(id, _)| id == claim);
            if !held {
                txn.rollback();
                return Err(crate::inbox::stale_claim(phase, key));
            }
            match value {
                Some(v) => txn.put(ib_k.as_bytes(), v).map_err(to_inbox_err)?,
                None => txn.delete(ib_k.as_bytes()).map_err(to_inbox_err)?,
            }
            match commit_durable(txn).await {
                Ok(()) => return Ok(()),
                // A concurrent claim or settlement of the same key: re-read,
                // and the fence decides on the state it left.
                Err(e) if e.kind() == ErrorKind::Transaction => {}
                Err(e) => return Err(to_inbox_err(e)),
            }
        }
        Err(EngineError::inbox(format!(
            "inbox {phase} conflict: too many retries"
        )))
    }
}

impl InboxStore for SlateDbInboxStore {
    async fn claim(&self, key: &str) -> Result<InboxClaim, EngineError> {
        const MAX_CLAIM_RETRIES: usize = 8;
        check_inbox_key_len(key)?;
        let ib_k = ib_key(key);

        // Serializable Snapshot Isolation makes inspect-and-write one atomic
        // step, within a process and across `makod` instances sharing the same
        // SlateDB. Reading `ib_k` puts it in the transaction's read set, so a
        // concurrent commit to it is a conflict we retry rather than a claim
        // two deliveries both believe they hold.
        for _attempt in 0..MAX_CLAIM_RETRIES {
            let txn = self
                .db
                .begin(IsolationLevel::SerializableSnapshot)
                .await
                .map_err(to_inbox_err)?;

            let now = OffsetDateTime::now_utc();
            let existing = txn.get(ib_k.as_bytes()).await.map_err(to_inbox_err)?;

            match existing.as_deref() {
                // Settled as handled — every later delivery is a replay.
                Some([b'A', ..]) => {
                    txn.rollback();
                    return Ok(InboxClaim::Duplicate);
                }
                // Someone else holds an unsettled claim that has not run out.
                Some(v @ [b'C', ..]) if !Self::lease_expired(v, now) => {
                    txn.rollback();
                    return Ok(InboxClaim::InFlight);
                }
                // Absent, or an expired lease — claimable.
                _ => {}
            }

            let id = InboxClaimId::new();
            let lease = time::Duration::try_from(self.lease).unwrap_or(time::Duration::minutes(5));
            let nonce = uuid::Uuid::new_v4().to_string();
            let time_key = it_key(now, &nonce);
            txn.put(ib_k.as_bytes(), Self::claimed_value(id, now + lease))
                .map_err(to_inbox_err)?;
            txn.put(time_key.as_bytes(), key.as_bytes())
                .map_err(to_inbox_err)?;

            match commit_durable(txn).await {
                Ok(()) => return Ok(InboxClaim::Claimed(id)),
                Err(e) if e.kind() == ErrorKind::Transaction => {
                    // A competing delivery committed between our read and our
                    // commit. Retry; the next read observes its write.
                }
                Err(e) => return Err(to_inbox_err(e)),
            }
        }
        Err(EngineError::inbox(
            "inbox claim conflict: too many retries (concurrent claim storm)",
        ))
    }

    async fn accept(&self, key: &str, claim: InboxClaimId) -> Result<(), EngineError> {
        self.settle("accept", key, claim, Some(b"A")).await
    }

    async fn abandon(&self, key: &str, claim: InboxClaimId) -> Result<(), EngineError> {
        // Deleting only the `ib/` sentinel leaves the `it/` index entry, which
        // the retention purge removes; a re-claim writes a fresh one.
        self.settle("abandon", key, claim, None).await
    }
}

// ── SlateDbDeadLetterSink ─────────────────────────────────────────────────────

/// A [`DeadLetterSink`] that writes every rejection to SlateDB before
/// [`reject`](crate::dead_letter::DeadLetterSink::reject) resolves.
///
/// The transaction waits for the write handle's durability signal, so an `Ok`
/// means the record is in the store. There is no buffer between the caller
/// and the write: a record held in memory is lost on a crash, a shutdown or an
/// overflow while its caller has already settled the AS4 claim or deleted the
/// outbox entry on the strength of it. A write that fails — the store closed
/// or unreachable — is returned to the caller as [`EngineError::DeadLetter`],
/// so it can keep the message instead.
///
/// Each record is written with its `DeadLetterRecorded` notice
/// ([`dead_letter_notice`](crate::dead_letter::dead_letter_notice)) in one
/// transaction, so the ERP sees every dead letter the queue holds.
///
/// ```rust,no_run
/// # async fn example(store: mako_engine::store_slatedb::SlateDbStore) {
/// let dl_sink = store.as_dead_letter_sink(mako_engine::ids::TenantId::new());
/// // Wire dl_sink into EngineBuilder::with_dead_letter_sink(dl_sink).
/// # }
/// ```
///
/// [`DeadLetterSink`]: crate::dead_letter::DeadLetterSink
#[derive(Clone)]
pub struct SlateDbDeadLetterSink {
    db: Db,
    /// The tenant the [`DEAD_LETTER_RECORDED`] notice of each record is
    /// written for.
    ///
    /// [`DEAD_LETTER_RECORDED`]: crate::dead_letter::DEAD_LETTER_RECORDED
    tenant_id: crate::ids::TenantId,
}

impl std::fmt::Debug for SlateDbDeadLetterSink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SlateDbDeadLetterSink")
            .finish_non_exhaustive()
    }
}

impl SlateDbDeadLetterSink {
    /// The key and serialised record of a dead letter for `reason`, with its
    /// metric and log emitted.
    fn record(
        reason: &crate::dead_letter::DeadLetterReason,
    ) -> Result<(String, uuid::Uuid, String, Vec<u8>), EngineError> {
        let label = reason.label();
        let detail = reason.to_string();

        // Metrics (sync, no I/O). Per-PID label for unknown-PID alerts.
        let metric_label: std::borrow::Cow<'static, str> = match reason {
            crate::dead_letter::DeadLetterReason::UnknownPid { pid, .. } => {
                format!("unknown_pid:{pid}").into()
            }
            _ => label.into(),
        };
        crate::metrics::EngineMetrics::global().dead_letter_recorded(&metric_label);

        tracing::warn!(
            reason = label,
            detail = %detail,
            "dead letter: persisting to the durable DLQ",
        );

        let now = OffsetDateTime::now_utc();
        let id = uuid::Uuid::new_v4();
        let key = dr_key(now, &id.to_string());
        // RFC 3339, the form every reader parses; `Display` is not it.
        let rejected_at = now
            .format(&time::format_description::well_known::Rfc3339)
            .map_err(|e| EngineError::dead_letter(format!("format instant: {e}")))?;
        let record = DeadLetterRecord {
            rejected_at: rejected_at.clone(),
            reason_label: label.to_owned(),
            reason_code: match reason {
                crate::dead_letter::DeadLetterReason::NotDispatchable { reason, .. } => {
                    Some(reason.clone())
                }
                _ => None,
            },
            reason_detail: detail,
        };
        let bytes = serde_json::to_vec(&record)
            .map_err(|e| EngineError::dead_letter(format!("serialise record: {e}")))?;
        Ok((key, id, rejected_at, bytes))
    }

    /// Write the record for `reason`, its [`DEAD_LETTER_RECORDED`] notice and
    /// `answers` in one transaction, with the outbox count they move.
    ///
    /// Every outbox write moves the one `_count/om` key, so concurrent
    /// rejections, acknowledges and appends conflict routinely; a conflict is
    /// retried against the fresh count rather than refused. Each retry follows
    /// a commit that won, so a rejection storm drains rather than spins.
    ///
    /// [`DEAD_LETTER_RECORDED`]: crate::dead_letter::DEAD_LETTER_RECORDED
    async fn persist(
        &self,
        reason: &crate::dead_letter::DeadLetterReason,
        answers: &[crate::outbox::OutboxMessage],
        deadlines: &[crate::deadline::Deadline],
        receipt: Option<&crate::event_store::CorrelationEntry>,
    ) -> Result<(), EngineError> {
        const MAX_RETRIES: usize = 4096;
        let (key, id, rejected_at, bytes) = Self::record(reason)?;
        let mut entries = answers.to_vec();
        entries.extend(crate::dead_letter::dead_letter_notice(
            self.tenant_id,
            id,
            &rejected_at,
            reason,
        ));
        let fail = |e: &slatedb::Error| {
            tracing::error!(
                reason = reason.label(),
                error = %e,
                "dead letter: could not persist the record, its notice and its answer",
            );
            EngineError::dead_letter(slatedb_error_kind_str(e))
        };
        for _attempt in 0..MAX_RETRIES {
            let txn = self
                .db
                .begin(IsolationLevel::SerializableSnapshot)
                .await
                .map_err(|e| EngineError::dead_letter(slatedb_error_kind_str(&e)))?;
            if let Some(receipt) = receipt
                && !claim_protocol_receipt(&txn, receipt).await?
            {
                return Ok(());
            }
            write_deadlines_txn(&txn, deadlines).await?;
            txn.put(key.as_bytes(), &bytes)
                .map_err(|e| EngineError::dead_letter(slatedb_error_kind_str(&e)))?;
            if !entries.is_empty() {
                let count = read_om_count_txn(&txn).await?;
                txn.put(
                    OM_COUNT_KEY,
                    (count + entries.len() as u64).to_le_bytes().as_slice(),
                )
                .map_err(|e| EngineError::dead_letter(slatedb_error_kind_str(&e)))?;
                write_outbox_entries_txn(&txn, &entries)?;
            }
            match commit_durable(txn).await {
                Ok(()) => return Ok(()),
                Err(e) if e.kind() == ErrorKind::Transaction => tokio::task::yield_now().await,
                Err(e) => return Err(fail(&e)),
            }
        }
        Err(EngineError::dead_letter(
            "dead letter: transaction conflict, too many retries",
        ))
    }
}

impl crate::dead_letter::DeadLetterSink for SlateDbDeadLetterSink {
    fn reject<'a>(
        &'a self,
        reason: &'a crate::dead_letter::DeadLetterReason,
    ) -> crate::dead_letter::RejectFuture<'a> {
        Box::pin(self.persist(reason, &[], &[], None))
    }

    fn reject_answered<'a>(
        &'a self,
        reason: &'a crate::dead_letter::DeadLetterReason,
        answers: &'a [crate::outbox::OutboxMessage],
        deadlines: &'a [crate::deadline::Deadline],
        receipt: Option<&'a crate::event_store::CorrelationEntry>,
    ) -> crate::dead_letter::RejectFuture<'a> {
        Box::pin(self.persist(reason, answers, deadlines, receipt))
    }
}

/// A structured record of a single rejected inbound message.
///
/// Serialised as JSON and stored under `dr/{ts_nanos:016x}/{uuid}`.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct DeadLetterRecord {
    /// When the message was rejected, RFC 3339 in UTC.
    pub rejected_at: String,
    /// Rejection category (maps to [`DeadLetterReason::label`]).
    ///
    /// [`DeadLetterReason::label`]: crate::dead_letter::DeadLetterReason::label
    pub reason_label: String,
    /// Stable dispatch refusal code, when the workflow supplies one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason_code: Option<String>,
    /// Human-readable description of the rejection.
    pub reason_detail: String,
}

fn dr_key(ts: OffsetDateTime, uuid: &str) -> String {
    // Consistent with ot_key / dt_key / it_key: use unix_timestamp_nanos() so
    // lexicographic order equals chronological order.  Pre-epoch timestamps are
    // clamped to zero (only relevant in tests; all regulatory messages are 2000+).
    let nanos = u64::try_from(ts.unix_timestamp_nanos().max(0)).unwrap_or(0);
    format!("dr/{nanos:016x}/{uuid}")
}

impl SlateDbStore {
    /// Create a dead-letter sink that writes each rejection, and the
    /// `DeadLetterRecorded` notice for `tenant_id` beside it, before
    /// returning; see [`SlateDbDeadLetterSink`].
    #[must_use]
    pub fn as_dead_letter_sink(&self, tenant_id: crate::ids::TenantId) -> SlateDbDeadLetterSink {
        SlateDbDeadLetterSink {
            db: self.db.clone(),
            tenant_id,
        }
    }

    /// Return up to `limit` dead-letter records in **reverse-chronological**
    /// order (most-recent first).
    ///
    /// Scans the entire `dr/` key space (write-once, typically small).
    /// Suitable for operator dashboards and integration tests.
    ///
    /// # Errors
    ///
    /// Returns [`EngineError::DeadLetter`] on storage failures.
    pub async fn list_dead_letters(
        &self,
        limit: usize,
    ) -> Result<Vec<DeadLetterRecord>, EngineError> {
        if limit == 0 {
            return Ok(Vec::new());
        }

        // Keys sort chronologically; reverse to give most-recent-first ordering.
        let mut iter = self
            .db
            .scan_prefix(b"dr/", ..)
            .await
            .map_err(|e| EngineError::dead_letter(slatedb_error_kind_str(&e)))?;

        let mut all: Vec<Vec<u8>> = Vec::new();
        while let Some(kv) = iter
            .next()
            .await
            .map_err(|e| EngineError::dead_letter(slatedb_error_kind_str(&e)))?
        {
            all.push(kv.value.to_vec());
        }

        all.reverse();
        all.truncate(limit);

        let mut records = Vec::with_capacity(all.len());
        for bytes in all {
            let record: DeadLetterRecord = serde_json::from_slice(&bytes)
                .map_err(|e| EngineError::dead_letter(e.to_string()))?;
            records.push(record);
        }

        Ok(records)
    }

    /// Return a [`SlateDbPartnerStore`] that shares the underlying database.
    #[must_use]
    pub fn as_partner_store(&self) -> SlateDbPartnerStore {
        SlateDbPartnerStore {
            db: self.db.clone(),
        }
    }
}

// ── SlateDbPartnerStore ───────────────────────────────────────────────────────

/// Durable [`crate::partner::PartnerStore`] backed by SlateDB.
///
/// Key schema:
/// - `pt/{tenant_id}/{mp_id}` → `JSON(PartnerRecord)`
///
/// `TenantId` is always a 36-character UUID and GLN is always 13 digits,
/// giving a fixed-width `pt/{36-chars}/{13-chars}` key that bounds efficient
/// per-tenant scans.
///
/// Upsert reads the existing record, merges via
/// [`crate::partner::PartnerRecord::merge_from_partin`], and writes the merged result within
/// the same snapshot-isolation transaction to prevent write races.
///
/// Obtain via [`SlateDbStore::as_partner_store`].
#[derive(Clone)]
pub struct SlateDbPartnerStore {
    db: Db,
}

fn pt_key(tenant_id: TenantId, mp_id: &crate::types::MarktpartnerCode) -> String {
    format!("pt/{tenant_id}/{mp_id}")
}

fn pt_tenant_prefix(tenant_id: TenantId) -> String {
    format!("pt/{tenant_id}/")
}

fn to_partner_err(e: &slatedb::Error) -> EngineError {
    tracing::error!(error = %e, "partner store error");
    if slatedb_error_is_transient(e) {
        EngineError::transient_partner(slatedb_error_kind_str(e))
    } else {
        EngineError::partner(slatedb_error_kind_str(e))
    }
}

impl crate::partner::PartnerStore for SlateDbPartnerStore {
    async fn upsert(
        &self,
        tenant_id: TenantId,
        record: &crate::partner::PartnerRecord,
    ) -> Result<(), EngineError> {
        const MAX_UPSERT_RETRIES: usize = 8;
        let key = pt_key(tenant_id, &record.mp_id);

        // Read-then-merge inside a serializable-snapshot transaction to
        // prevent two concurrent PARTIN upserts from racing.
        for _attempt in 0..MAX_UPSERT_RETRIES {
            let txn = self
                .db
                .begin(IsolationLevel::SerializableSnapshot)
                .await
                .map_err(|e| to_partner_err(&e))?;

            let merged = match txn
                .get(key.as_bytes())
                .await
                .map_err(|e| to_partner_err(&e))?
            {
                Some(bytes) => {
                    let mut existing: crate::partner::PartnerRecord =
                        serde_json::from_slice(&bytes)
                            .map_err(|e| EngineError::partner(e.to_string()))?;
                    existing.merge_from_partin(record.clone());
                    existing
                }
                None => record.clone(),
            };

            let v = serde_json::to_vec(&merged).map_err(|e| EngineError::partner(e.to_string()))?;
            txn.put(key.as_bytes(), v.as_slice())
                .map_err(|e| to_partner_err(&e))?;

            match commit_durable(txn).await {
                Ok(()) => return Ok(()),
                Err(e) if e.kind() == ErrorKind::Transaction => {}
                Err(e) => return Err(to_partner_err(&e)),
            }
        }
        Err(EngineError::partner(
            "partner upsert conflict: too many retries (concurrent update storm)",
        ))
    }

    async fn get(
        &self,
        tenant_id: TenantId,
        mp_id: &crate::types::MarktpartnerCode,
    ) -> Result<Option<crate::partner::PartnerRecord>, EngineError> {
        let key = pt_key(tenant_id, mp_id);
        match self
            .db
            .get(key.as_bytes())
            .await
            .map_err(|e| to_partner_err(&e))?
        {
            None => Ok(None),
            Some(bytes) => {
                let record: crate::partner::PartnerRecord = serde_json::from_slice(&bytes)
                    .map_err(|e| EngineError::partner(e.to_string()))?;
                Ok(Some(record))
            }
        }
    }

    async fn remove(
        &self,
        tenant_id: TenantId,
        mp_id: &crate::types::MarktpartnerCode,
    ) -> Result<(), EngineError> {
        let key = pt_key(tenant_id, mp_id);
        let mut batch = WriteBatch::new();
        batch.delete(key.as_bytes());
        write_durable(&self.db, batch)
            .await
            .map_err(|e| to_partner_err(&e))?;
        Ok(())
    }

    async fn list(
        &self,
        tenant_id: TenantId,
    ) -> Result<Vec<crate::partner::PartnerRecord>, EngineError> {
        let prefix = pt_tenant_prefix(tenant_id);
        let mut iter = self
            .db
            .scan_prefix(prefix.as_bytes(), ..)
            .await
            .map_err(|e| to_partner_err(&e))?;

        let mut results = Vec::new();
        while let Some(entry) = iter.next().await.map_err(|e| to_partner_err(&e))? {
            let record: crate::partner::PartnerRecord = serde_json::from_slice(&entry.value)
                .map_err(|e| EngineError::partner(e.to_string()))?;
            results.push(record);
        }
        Ok(results)
    }
}

// ── Tests ─────────────────────────────────────────────────────────────────────
#[cfg(test)]
mod tests {
    use super::*;
    use crate::event_store::AppendBatch;
    use crate::outbox::PendingOutbox;
    use time::{Duration, OffsetDateTime};
    // Trait methods are called via method syntax; the explicit imports ensure
    // the compiler resolves them in a `--no-default-features` context.
    #[allow(
        unused_imports,
        reason = "used only in some feature or target combinations"
    )]
    use crate::{
        deadline::Deadline,
        envelope::NewEvent,
        event_store::{AtomicAppend, EventStore, ExpectedVersion},
        ids::{
            ConversationId, CorrelationId, EventId, OutboxMessageId, ProcessId, StreamId, TenantId,
        },
        inbox::InboxStore,
        outbox::{OutboxMessage, OutboxStore},
        registry::RegistryKey,
        version::WorkflowId,
    };

    ///  SlateDB's default isolation level is `Snapshot`, **not** SSI.
    ///
    /// This test documents the current upstream default so that any future
    /// upgrade that changes it will produce a visible failure and a prompt to
    /// re-evaluate whether the explicit `IsolationLevel::SerializableSnapshot`
    /// calls in this module are still necessary.
    #[test]
    fn isolation_level_default_is_snapshot_not_ssi() {
        assert_eq!(
            IsolationLevel::default(),
            IsolationLevel::Snapshot,
            "SlateDB changed IsolationLevel::default() — check whether explicit \
             SerializableSnapshot calls in store_slatedb.rs are still required",
        );
        // Double-check that SSI is a distinct, stronger variant.
        assert_ne!(
            IsolationLevel::SerializableSnapshot,
            IsolationLevel::Snapshot,
            "SerializableSnapshot and Snapshot must not be the same variant",
        );
    }

    ///  `slatedb_error_is_transient` and `EngineError::is_transient` must
    /// agree for all `ErrorKind` values we classify as transient.
    ///
    /// Typed constructors set `transient: true/false` directly. This test guards
    /// against the two sides drifting when new `ErrorKind` variants are added.
    #[test]
    fn slatedb_error_transient_classification_consistent() {
        use crate::error::EngineError;

        // Transient constructors.
        assert!(EngineError::transient_store("storage unavailable").is_transient());
        assert!(EngineError::transient_outbox("outbox unavailable").is_transient());
        assert!(EngineError::transient_deadline("deadline unavailable").is_transient());
        assert!(EngineError::transient_registry("registry unavailable").is_transient());
        assert!(EngineError::transient_inbox("inbox unavailable").is_transient());
        assert!(EngineError::transient_snapshot("snapshot unavailable").is_transient());
        assert!(EngineError::transient_partner("partner unavailable").is_transient());
        assert!(EngineError::transient_dead_letter("dead-letter unavailable").is_transient());

        // Permanent constructors.
        assert!(!EngineError::store("data integrity error").is_transient());
        assert!(!EngineError::outbox("outbox conflict").is_transient());
        assert!(!EngineError::dead_letter("serialization error").is_transient());

        // Always-transient / always-permanent variants.
        assert!(
            EngineError::Transport {
                endpoint: "http://test".into(),
                message: "connection refused".into(),
            }
            .is_transient()
        );
        assert!(
            !EngineError::PartnerUnknown {
                recipient: "0123456789012".into()
            }
            .is_transient()
        );
    }

    /// A recorded dead letter reads back its rejection instant as RFC 3339 —
    /// the format every reader parses — never as `OffsetDateTime`'s
    /// `Display`, which no reader does.
    #[tokio::test]
    async fn a_dead_letter_reads_back_an_rfc3339_instant() {
        use crate::dead_letter::DeadLetterSink as _;
        let store = make_store().await;
        store
            .as_dead_letter_sink(crate::ids::TenantId::new())
            .reject(&crate::dead_letter::DeadLetterReason::UnknownPid {
                pid: crate::ids::Pid::new(55001),
                context: crate::dead_letter::AuditContext::now(),
            })
            .await
            .unwrap();
        let records = store.list_dead_letters(10).await.unwrap();
        assert_eq!(records.len(), 1);
        let at = OffsetDateTime::parse(
            &records[0].rejected_at,
            &time::format_description::well_known::Rfc3339,
        )
        .unwrap_or_else(|e| panic!("`{}` is not RFC 3339: {e}", records[0].rejected_at));
        assert_eq!(at.offset(), time::UtcOffset::UTC);
    }

    #[tokio::test]
    async fn dispatch_refusals_retain_the_machine_code_for_operator_reads() {
        use crate::dead_letter::{AuditContext, DeadLetterReason, DeadLetterSink as _};
        let store = make_store().await;
        store
            .as_dead_letter_sink(crate::ids::TenantId::new())
            .reject(&DeadLetterReason::NotDispatchable {
                workflow_name: "redispatch-aktivierung".into(),
                reason: "invalid_redispatch_assessment".into(),
                context: AuditContext::now().with_pid(crate::ids::Pid::new(21038)),
            })
            .await
            .unwrap();
        let records = store.list_dead_letters(1).await.unwrap();
        assert_eq!(
            records[0].reason_code.as_deref(),
            Some("invalid_redispatch_assessment")
        );
    }

    /// A refusal and its answer land in one write: the dead letter and the
    /// outbox entry are both there afterwards.
    #[tokio::test]
    async fn a_refusal_and_its_answer_are_written_together() {
        use crate::dead_letter::DeadLetterSink as _;
        use crate::outbox::OutboxStore as _;
        let store = make_store().await;
        let answer = crate::outbox::OutboxMessage::new(
            make_stream("refusal"),
            crate::ids::ProcessId::new(),
            crate::ids::TenantId::new(),
            crate::ids::CorrelationId::new(),
            crate::ids::ConversationId::new(),
            crate::ids::EventId::new(),
            "APERAK",
            "4012345000023",
            serde_json::json!({}),
        );
        store
            .as_dead_letter_sink(crate::ids::TenantId::new())
            .reject_answered(
                &crate::dead_letter::DeadLetterReason::UnknownPid {
                    pid: crate::ids::Pid::new(55001),
                    context: crate::dead_letter::AuditContext::now(),
                },
                std::slice::from_ref(&answer),
                &[],
                None,
            )
            .await
            .unwrap();
        assert_eq!(store.list_dead_letters(10).await.unwrap().len(), 1);
        let queued = store.pending_now(10).await.unwrap();
        assert_eq!(queued.len(), 2, "the answer and the dead-letter notice");
        assert!(queued.iter().any(|m| m.message_id == answer.message_id));
        assert!(
            queued
                .iter()
                .any(|m| &*m.message_type == crate::dead_letter::DEAD_LETTER_RECORDED)
        );
    }

    // ── Helpers ────────────────────────────────────────────────────────────
    // These are all called from `#[tokio::test]` functions; Rust's dead-code
    // analysis doesn't cross the async-test boundary for helper fns.
    async fn make_store() -> SlateDbStore {
        SlateDbStore::open_in_memory_with_label("test")
            .await
            .unwrap()
    }

    fn make_stream(name: &str) -> StreamId {
        StreamId::new(name)
    }

    fn make_event(seq_hint: u64) -> NewEvent {
        let wf = WorkflowId::new("test-workflow", "FV2025-10-01");
        NewEvent {
            correlation_id: CorrelationId::new(),
            causation_id: None,
            conversation_id: ConversationId::new(),
            process_id: ProcessId::new(),
            tenant_id: TenantId::new(),
            workflow_id: wf,
            event_type: format!("TestEvent{seq_hint}").into(),
            schema_version: 1,
            payload: serde_json::json!({ "n": seq_hint }),
            verlauf: None,
            antwort: None,
            akteur: crate::envelope::Akteur::System,
            received_at: None,
            receipt_key: None,
            deadlines: Vec::new(),
            intern: false,
        }
    }

    fn make_outbox_msg(deliver_in: Duration) -> OutboxMessage {
        let now = OffsetDateTime::now_utc();
        OutboxMessage {
            message_id: OutboxMessageId::new(),
            stream_id: StreamId::new("test/stream"),
            process_id: ProcessId::new(),
            tenant_id: TenantId::new(),
            correlation_id: CorrelationId::new(),
            conversation_id: ConversationId::new(),
            causation_event_id: EventId::new(),
            message_type: "APERAK".into(),
            recipient: "9900000000001".into(),
            payload: serde_json::json!({ "type": "APERAK" }),
            payload_schema: None,
            created_at: now,
            occurred_at: None,
            deliver_after: Some(now + deliver_in),
            attempt_count: 0,
            first_attempt_at: None,
            workflow_name: "".into(),
            format_version: None,
            trace_context: crate::trace_ctx::current().map(Into::into),
            akteur: crate::envelope::Eingriffsklasse::System,
            antwort: None,
        }
    }

    // ── Event store tests ──────────────────────────────────────────────────

    #[tokio::test]
    async fn append_load_round_trip() {
        let store = make_store().await;
        let stream = make_stream("test/round-trip");

        let events = vec![make_event(1), make_event(2), make_event(3)];
        let result = store
            .append(AppendBatch::new(
                &stream,
                ExpectedVersion::NoStream,
                &events,
            ))
            .await
            .unwrap();

        assert_eq!(result.last_sequence, 3);
        assert_eq!(result.events.len(), 3);

        let loaded = store.load(&stream).await.unwrap();
        assert_eq!(loaded.len(), 3);
        assert_eq!(loaded[0].sequence_number, 1);
        assert_eq!(loaded[1].sequence_number, 2);
        assert_eq!(loaded[2].sequence_number, 3);
        assert_eq!(loaded[0].event_type.as_ref(), "TestEvent1");
        assert_eq!(loaded[2].event_type.as_ref(), "TestEvent3");
    }

    #[tokio::test]
    async fn version_conflict_on_concurrent_append() {
        let store = make_store().await;
        let stream = make_stream("test/conflict");

        // First append at NoStream succeeds.
        store
            .append(AppendBatch::new(
                &stream,
                ExpectedVersion::NoStream,
                &[make_event(1)],
            ))
            .await
            .unwrap();

        // Second append at the same version must fail.
        let err = store
            .append(AppendBatch::new(
                &stream,
                ExpectedVersion::Exact(0),
                &[make_event(2)],
            ))
            .await
            .unwrap_err();
        assert!(
            matches!(
                err,
                EngineError::VersionConflict {
                    expected: 0,
                    actual: 1
                }
            ),
            "expected VersionConflict, got {err:?}",
        );
    }

    /// Two tasks race to be the first writer on the same stream.
    /// Exactly one must succeed; the other must receive `VersionConflict`.
    /// The final stream version must be 1 (not 2 — only one event appended).
    #[tokio::test]
    async fn concurrent_race_produces_exactly_one_conflict() {
        use std::sync::Arc;
        let store = Arc::new(make_store().await);
        let stream = make_stream("test/race");

        // Seed version 0 so both tasks can target ExpectedVersion::Exact(0).
        store
            .append(AppendBatch::new(
                &stream,
                ExpectedVersion::NoStream,
                &[make_event(0)],
            ))
            .await
            .unwrap();

        let s1 = Arc::clone(&store);
        let st1 = stream.clone();
        let s2 = Arc::clone(&store);
        let st2 = stream.clone();

        // Launch both tasks; they race to append at version 1 (Exact(1)).
        let t1 = tokio::spawn(async move {
            s1.append(AppendBatch::new(
                &st1,
                ExpectedVersion::Exact(1),
                &[make_event(10)],
            ))
            .await
        });
        let t2 = tokio::spawn(async move {
            s2.append(AppendBatch::new(
                &st2,
                ExpectedVersion::Exact(1),
                &[make_event(20)],
            ))
            .await
        });

        let r1 = t1.await.expect("task 1 panicked");
        let r2 = t2.await.expect("task 2 panicked");

        // Classify outcomes.
        let successes = [&r1, &r2].iter().filter(|r| r.is_ok()).count();
        let conflicts = [&r1, &r2]
            .iter()
            .filter(|r| matches!(r, Err(EngineError::VersionConflict { .. })))
            .count();

        assert_eq!(
            successes, 1,
            "exactly one task should succeed; r1={r1:?}, r2={r2:?}"
        );
        assert_eq!(
            conflicts, 1,
            "exactly one task should get VersionConflict; r1={r1:?}, r2={r2:?}"
        );

        // Final version: initial seed (1 event) + the one successful append (1 event) = 2.
        assert_eq!(
            store.stream_version(&stream).await.unwrap(),
            2,
            "final stream version must be 2 (seed + one winner)",
        );
    }

    #[tokio::test]
    async fn stream_version_tracks_appends() {
        let store = make_store().await;
        let stream = make_stream("test/version");

        assert_eq!(store.stream_version(&stream).await.unwrap(), 0);

        store
            .append(AppendBatch::new(
                &stream,
                ExpectedVersion::NoStream,
                &[make_event(1)],
            ))
            .await
            .unwrap();
        assert_eq!(store.stream_version(&stream).await.unwrap(), 1);

        store
            .append(AppendBatch::new(
                &stream,
                ExpectedVersion::Exact(1),
                &[make_event(2), make_event(3)],
            ))
            .await
            .unwrap();
        assert_eq!(store.stream_version(&stream).await.unwrap(), 3);
    }

    #[tokio::test]
    async fn load_from_skips_earlier_events() {
        let store = make_store().await;
        let stream = make_stream("test/load-from");

        let events: Vec<NewEvent> = (1..=10).map(make_event).collect();
        store
            .append(AppendBatch::new(
                &stream,
                ExpectedVersion::NoStream,
                &events,
            ))
            .await
            .unwrap();

        // Load from sequence 7 should return events 8, 9, 10.
        let tail = store.load_from(&stream, 7).await.unwrap();
        assert_eq!(tail.len(), 3);
        assert_eq!(tail[0].sequence_number, 8);
        assert_eq!(tail[2].sequence_number, 10);
    }

    #[tokio::test]
    async fn fold_stream_streams_without_vec() {
        let store = make_store().await;
        let stream = make_stream("test/fold");

        let events: Vec<NewEvent> = (1..=5).map(make_event).collect();
        store
            .append(AppendBatch::new(
                &stream,
                ExpectedVersion::NoStream,
                &events,
            ))
            .await
            .unwrap();

        let sum = store
            .fold_stream(&stream, 0, 0u64, |acc, env| Ok(acc + env.sequence_number))
            .await
            .unwrap();

        // 1 + 2 + 3 + 4 + 5 = 15
        assert_eq!(sum, 15);
    }

    #[tokio::test]
    async fn fold_stream_from_sequence_filters_correctly() {
        let store = make_store().await;
        let stream = make_stream("test/fold-from");

        let events: Vec<NewEvent> = (1..=5).map(make_event).collect();
        store
            .append(AppendBatch::new(
                &stream,
                ExpectedVersion::NoStream,
                &events,
            ))
            .await
            .unwrap();

        // fold from sequence 3: should see events 4 and 5 only.
        let sum = store
            .fold_stream(&stream, 3, 0u64, |acc, env| Ok(acc + env.sequence_number))
            .await
            .unwrap();

        // 4 + 5 = 9
        assert_eq!(sum, 9);
    }

    #[tokio::test]
    async fn list_streams_with_prefix_filter() {
        let store = make_store().await;

        store
            .append(AppendBatch::new(
                &make_stream("process/alpha"),
                ExpectedVersion::NoStream,
                &[make_event(1)],
            ))
            .await
            .unwrap();
        store
            .append(AppendBatch::new(
                &make_stream("process/beta"),
                ExpectedVersion::NoStream,
                &[make_event(1)],
            ))
            .await
            .unwrap();
        store
            .append(AppendBatch::new(
                &make_stream("other/gamma"),
                ExpectedVersion::NoStream,
                &[make_event(1)],
            ))
            .await
            .unwrap();

        let process_streams = store.list_streams(Some("process/")).await.unwrap();
        assert_eq!(process_streams.len(), 2);
        assert!(
            process_streams
                .iter()
                .any(|s| s.as_str() == "process/alpha")
        );
        assert!(process_streams.iter().any(|s| s.as_str() == "process/beta"));

        let all_streams = store.list_streams(None).await.unwrap();
        assert_eq!(all_streams.len(), 3);
    }

    // ── Outbox store tests ─────────────────────────────────────────────────

    #[tokio::test]
    async fn pending_returns_due_messages_in_order() {
        let store = make_store().await;

        let past = make_outbox_msg(Duration::hours(-2));
        let now = make_outbox_msg(Duration::ZERO);
        let future = make_outbox_msg(Duration::hours(1));

        store
            .enqueue(&[past.clone(), now.clone(), future.clone()])
            .await
            .unwrap();

        let cutoff = OffsetDateTime::now_utc() + Duration::milliseconds(50);
        let pending = store.pending(10, cutoff).await.unwrap();

        assert_eq!(pending.len(), 2, "only past and now-due messages expected");
        // Oldest deliver_after first (sorted by ot/ key).
        assert!(
            pending[0].deliver_after <= pending[1].deliver_after,
            "pending messages must be in chronological order",
        );
        // Future message not returned.
        assert!(!pending.iter().any(|m| m.message_id == future.message_id));
    }

    #[tokio::test]
    async fn acknowledge_removes_message_and_time_index() {
        let store = make_store().await;
        let msg = make_outbox_msg(Duration::hours(-1));
        let id = msg.message_id;
        store.enqueue(&[msg]).await.unwrap();

        let before = store.pending(10, OffsetDateTime::now_utc()).await.unwrap();
        assert_eq!(before.len(), 1);

        store.acknowledge(id).await.unwrap();

        let after = store.pending(10, OffsetDateTime::now_utc()).await.unwrap();
        assert_eq!(
            after.len(),
            0,
            "message must not be visible after acknowledge"
        );
        assert_eq!(store.len().await.unwrap(), 0, "om/ entry must be deleted");
    }

    /// Two workers acknowledging at the same time must both succeed.
    ///
    /// Every acknowledgement writes `_count/om`, so concurrent acks conflict
    /// under SSI as a matter of course. Surfacing that conflict to the caller
    /// made a delivered message look undelivered — it stayed in the outbox and
    /// was sent again on the next poll, which is duplicate delivery on the
    /// healthy path, not a rare race.
    #[tokio::test]
    async fn concurrent_acknowledges_all_succeed() {
        let store = std::sync::Arc::new(make_store().await);
        let msgs: Vec<_> = (0..8)
            .map(|_| make_outbox_msg(Duration::hours(-1)))
            .collect();
        let ids: Vec<_> = msgs.iter().map(|m| m.message_id).collect();
        store.enqueue(&msgs).await.unwrap();

        let acks: Vec<_> = ids
            .into_iter()
            .map(|id| {
                let store = std::sync::Arc::clone(&store);
                tokio::spawn(async move { store.acknowledge(id).await })
            })
            .collect();
        for ack in acks {
            ack.await
                .expect("ack task panicked")
                .expect("a conflicting acknowledge must retry, not fail");
        }

        assert_eq!(
            store
                .pending(10, OffsetDateTime::now_utc())
                .await
                .unwrap()
                .len(),
            0,
            "every acknowledged message must be gone from the outbox",
        );
        assert_eq!(store.len().await.unwrap(), 0, "the counter must reach zero");
    }

    #[tokio::test]
    async fn reschedule_moves_time_index_and_increments_attempt_count() {
        let store = make_store().await;
        let msg = make_outbox_msg(Duration::hours(-1));
        let id = msg.message_id;
        store.enqueue(&[msg]).await.unwrap();

        // Move deliver_after 1 hour into the future.
        let future = OffsetDateTime::now_utc() + Duration::hours(1);
        store.reschedule(id, future).await.unwrap();

        // Message must no longer be visible as due.
        let pending = store.pending(10, OffsetDateTime::now_utc()).await.unwrap();
        assert_eq!(pending.len(), 0, "rescheduled message must not be due yet");

        // Fetch the raw message to verify attempt_count.
        let msg_key = om_key(&id);
        let bytes = store.db.get(msg_key.as_bytes()).await.unwrap().unwrap();
        let updated: OutboxMessage = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(updated.attempt_count, 1);
        assert_eq!(updated.deliver_after, Some(future));
    }

    /// The first-attempt stamp is durable, survives a reschedule and is never
    /// overwritten — the retry signs the first attempt's timestamp.
    #[tokio::test]
    async fn the_first_attempt_is_durable_and_kept_across_a_reschedule() {
        let store = make_store().await;
        let msg = make_outbox_msg(Duration::hours(-1));
        let id = msg.message_id;
        store.enqueue(&[msg]).await.unwrap();
        let first = OffsetDateTime::now_utc().replace_nanosecond(0).unwrap();
        assert_eq!(
            store.record_first_attempt(id, first).await.unwrap(),
            Some(first)
        );
        store
            .reschedule(id, OffsetDateTime::now_utc() - Duration::seconds(1))
            .await
            .unwrap();
        let later = first + Duration::minutes(30);
        assert_eq!(
            store.record_first_attempt(id, later).await.unwrap(),
            Some(first)
        );
        let pending = store.pending(10, OffsetDateTime::now_utc()).await.unwrap();
        assert_eq!(pending[0].first_attempt_at, Some(first));
        assert_eq!(pending[0].attempt_count, 1);
        store.acknowledge(id).await.unwrap();
        assert_eq!(store.record_first_attempt(id, later).await.unwrap(), None);
    }

    #[tokio::test]
    async fn append_with_outbox_entries_is_atomic() {
        let store = make_store().await;
        let stream = make_stream("test/atomic");

        let event = make_event(1);
        let pending_outbox =
            PendingOutbox::aperak_anerkennung("9900000000002", "9900000000001", "UNH1");

        store
            .append(
                AppendBatch::new(&stream, ExpectedVersion::NoStream, &[event])
                    .outbox(&[pending_outbox]),
            )
            .await
            .unwrap();

        // Both the event and the materialised outbox message must be visible.
        let events = store.load(&stream).await.unwrap();
        assert_eq!(events.len(), 1);

        let pending = store.pending(10, OffsetDateTime::now_utc()).await.unwrap();
        assert_eq!(pending.len(), 1);
        // Verify the outbox message has the correct causation linkage.
        assert_eq!(pending[0].causation_event_id, events[0].event_id);
        assert_eq!(pending[0].message_type.as_ref(), "APERAK");
    }

    /// A spawn's correlation-index entry must land in the same batch as its
    /// events.
    ///
    /// # Why this is a test
    ///
    /// A process is not usable when its events are durable — it is usable when
    /// its business key resolves to it — so the correlation entry is written in
    /// the same transaction as the append. Written after it, warn-only on
    /// failure, a crash in between leaves a live process no reply can find:
    /// every one resolves to `Skipped(process_not_found)`, the process's own
    /// Frist expires as a false timeout, and the business key stays blocked
    /// against a fresh spawn.
    #[tokio::test]
    async fn a_spawn_writes_its_correlation_entry_in_the_same_batch() {
        use crate::{
            event_store::{AtomicAppend as _, CorrelationEntry},
            ids::{ProcessId, ProcessIdentity},
            registry::ProcessRegistry as _,
        };

        let store = make_store().await;
        let stream = make_stream("process/spawn-correlation");
        let registry = store.as_process_registry();

        let tenant_id = TenantId::new();
        let process_id = ProcessId::new();
        let workflow_id = WorkflowId::new("gpke-supplier-change", "FV2025-10-01");
        let identity = ProcessIdentity::new(process_id, tenant_id, workflow_id.clone());

        // The MaLo the counterparty's reply will arrive under, plus a second key
        // standing in for an order reference a LOC-less ORDRSP would echo.
        let malo = "51238696012";
        let order_ref = "BELEG-4711";

        store
            .append(
                AppendBatch::new(&stream, ExpectedVersion::NoStream, &[make_event(1)])
                    .outbox(&[PendingOutbox::new(
                        "UTILMD",
                        "9900000000001",
                        serde_json::json!({ "pid": "55001" }),
                    )])
                    .deadlines(&[Deadline::new(
                        stream.clone(),
                        process_id,
                        tenant_id,
                        workflow_id,
                        "aperak-24h",
                        OffsetDateTime::now_utc() + Duration::days(1),
                    )])
                    .correlations(&[
                        CorrelationEntry {
                            tenant_id,
                            tag: malo.to_owned(),
                            process_id,
                            identity: identity.clone(),
                        },
                        CorrelationEntry {
                            tenant_id,
                            tag: order_ref.to_owned(),
                            process_id,
                            identity: identity.clone(),
                        },
                    ]),
            )
            .await
            .unwrap();

        assert_eq!(
            store.load(&stream).await.unwrap().len(),
            1,
            "event persisted"
        );

        for tag in [malo, order_ref] {
            let found = registry.lookup_correlated(tenant_id, tag).await.unwrap();
            assert_eq!(
                found.len(),
                1,
                "the reply arriving under {tag} must resolve to the spawned process",
            );
            assert_eq!(found[0].process_id, process_id);
        }
    }

    /// A malformed business key must be refused before anything is written.
    ///
    /// Staging events and then failing on the tag would leave the caller unable
    /// to tell a rejected spawn from a committed one.
    #[tokio::test]
    async fn a_malformed_correlation_tag_writes_nothing() {
        use crate::{
            event_store::{AtomicAppend as _, CorrelationEntry},
            ids::{ProcessId, ProcessIdentity},
        };

        let store = make_store().await;
        let stream = make_stream("process/bad-tag");
        let tenant_id = TenantId::new();
        let process_id = ProcessId::new();
        let identity = ProcessIdentity::new(
            process_id,
            tenant_id,
            WorkflowId::new("gpke-supplier-change", "FV2025-10-01"),
        );

        let result = store
            .append(
                AppendBatch::new(&stream, ExpectedVersion::NoStream, &[make_event(1)])
                    .outbox(&[])
                    .deadlines(&[])
                    .correlations(&[CorrelationEntry {
                        // `/` is the key-space separator, so it cannot appear in a tag.
                        tenant_id,
                        tag: "malo/with/separators".to_owned(),
                        process_id,
                        identity,
                    }]),
            )
            .await;

        assert!(result.is_err(), "a malformed tag must be rejected");
        assert!(
            store.load(&stream).await.unwrap().is_empty(),
            "no event may be written when the spawn was rejected",
        );
    }

    /// `append` must persist events, outbox entries,
    /// and deadline registrations in a single transaction.
    ///
    /// After the call, all three sets of data must be visible:
    /// - The event appears in the stream.
    /// - The outbox message appears in `pending`.
    /// - The deadline appears in `for_stream` / `len`.
    #[tokio::test]
    async fn append_with_deadlines_is_atomic() {
        use crate::{deadline::DeadlineStore as _, event_store::AtomicAppend as _, ids::ProcessId};

        let store = make_store().await;
        let stream = make_stream("test/atomic-dl");
        let dl_store = store.as_deadline_store();

        let event = make_event(1);
        let pending_outbox =
            PendingOutbox::aperak_anerkennung("9900000000002", "9900000000001", "UNH1");
        let deadline = Deadline::new(
            stream.clone(),
            ProcessId::new(),
            TenantId::new(),
            WorkflowId::new("test-workflow", "FV2025-10-01"),
            "aperak-24h",
            OffsetDateTime::now_utc() + Duration::days(1),
        );
        let deadline_id = deadline.deadline_id();

        store
            .append(
                AppendBatch::new(&stream, ExpectedVersion::NoStream, &[event])
                    .outbox(&[pending_outbox])
                    .deadlines(&[deadline]),
            )
            .await
            .unwrap();

        // ── Event must be persisted ───────────────────────────────────────────
        let events = store.load(&stream).await.unwrap();
        assert_eq!(events.len(), 1, "event must be persisted");

        // ── Outbox message must be persisted ──────────────────────────────────
        let pending = store.pending(10, OffsetDateTime::now_utc()).await.unwrap();
        assert_eq!(pending.len(), 1, "outbox entry must be persisted");
        assert_eq!(pending[0].causation_event_id, events[0].event_id);

        // ── Deadline must be persisted ────────────────────────────────────────
        assert_eq!(
            dl_store.len().await.unwrap(),
            1,
            "deadline must be persisted"
        );
        let stream_deadlines = dl_store.for_stream(&stream).await.unwrap();
        assert_eq!(
            stream_deadlines.len(),
            1,
            "deadline must be indexed by stream"
        );
        assert_eq!(
            stream_deadlines[0].deadline_id(),
            deadline_id,
            "persisted deadline must have the correct id"
        );
    }

    #[tokio::test]
    async fn ot_key_pre_epoch_clamps_to_epoch() {
        // Negative timestamps must not wrap to near u64::MAX.
        let pre_epoch = OffsetDateTime::UNIX_EPOCH - Duration::hours(1);
        let id = OutboxMessageId::new();
        let key = ot_key(pre_epoch, &id);
        let epoch_key = ot_key(OffsetDateTime::UNIX_EPOCH, &id);
        // Both should sort at or before the epoch key (pre_epoch clamped to 0).
        assert!(
            key <= epoch_key,
            "pre-epoch key {key} must sort at or before epoch key {epoch_key}",
        );
    }

    // ── SlateDbDeadlineStore tests ────────────────────────────────────

    async fn make_deadline_store() -> (SlateDbStore, SlateDbDeadlineStore) {
        let s = SlateDbStore::open_in_memory_with_label("deadlines-test")
            .await
            .unwrap();
        let ds = s.as_deadline_store();
        (s, ds)
    }

    fn make_deadline(due_at: OffsetDateTime) -> Deadline {
        use crate::ids::ProcessId;
        Deadline::new(
            StreamId::new("process/test"),
            ProcessId::new(),
            TenantId::new(),
            WorkflowId::new("test-workflow", "FV2025-10-01"),
            "aperak-response-window",
            due_at,
        )
    }

    #[tokio::test]
    async fn deadline_register_and_cancel() {
        let (_, ds) = make_deadline_store().await;
        let d = make_deadline(OffsetDateTime::now_utc() + Duration::days(1));
        let id = d.deadline_id();

        ds.register(&d).await.unwrap();
        assert_eq!(ds.len().await.unwrap(), 1);

        ds.cancel(id).await.unwrap();
        assert_eq!(ds.len().await.unwrap(), 0);
    }

    #[tokio::test]
    async fn deadline_due_now_only_returns_overdue() {
        let (_, ds) = make_deadline_store().await;
        let past = make_deadline(OffsetDateTime::now_utc() - Duration::seconds(1));
        let future = make_deadline(OffsetDateTime::now_utc() + Duration::days(5));

        ds.register(&past).await.unwrap();
        ds.register(&future).await.unwrap();

        let result = ds.due_now(100).await.unwrap();
        assert_eq!(result.deadlines.len(), 1);
        assert!(!result.has_more);
    }

    #[tokio::test]
    async fn deadline_due_now_has_more_when_over_limit() {
        let (_, ds) = make_deadline_store().await;
        let past = OffsetDateTime::now_utc() - Duration::seconds(1);
        for _ in 0..5 {
            ds.register(&make_deadline(past)).await.unwrap();
        }

        let r = ds.due_now(3).await.unwrap();
        assert_eq!(r.deadlines.len(), 3);
        assert!(r.has_more);

        let r2 = ds.due_now(10).await.unwrap();
        assert_eq!(r2.deadlines.len(), 5);
        assert!(!r2.has_more);
    }

    #[tokio::test]
    async fn deadline_for_stream_filters_correctly() {
        let (_, ds) = make_deadline_store().await;
        let stream1 = StreamId::new("process/aaa");
        let stream2 = StreamId::new("process/bbb");

        let wf = WorkflowId::new("test-workflow", "FV2025-10-01");
        let d1 = Deadline::new(
            stream1.clone(),
            ProcessId::new(),
            TenantId::new(),
            wf.clone(),
            "label",
            OffsetDateTime::now_utc() + Duration::days(1),
        );
        let d2 = Deadline::new(
            stream2.clone(),
            ProcessId::new(),
            TenantId::new(),
            wf,
            "label",
            OffsetDateTime::now_utc() + Duration::days(1),
        );
        ds.register(&d1).await.unwrap();
        ds.register(&d2).await.unwrap();

        let for1 = ds.for_stream(&stream1).await.unwrap();
        assert_eq!(for1.len(), 1);
        assert_eq!(for1[0].stream_id(), &stream1);

        let for2 = ds.for_stream(&stream2).await.unwrap();
        assert_eq!(for2.len(), 1);
        assert_eq!(for2[0].stream_id(), &stream2);
    }

    #[tokio::test]
    async fn deadline_register_upserts_same_id() {
        let (_, ds) = make_deadline_store().await;
        let original = make_deadline(OffsetDateTime::now_utc());
        let next = make_deadline(original.due_at() + Duration::hours(1));
        let mut document = serde_json::to_value(&next).unwrap();
        document["deadline_id"] = serde_json::to_value(original.deadline_id()).unwrap();
        let moved: Deadline = serde_json::from_value(document).unwrap();
        ds.register(&original).await.unwrap();
        ds.register(&moved).await.unwrap();
        assert!(
            ds.due_at(1, original.due_at())
                .await
                .unwrap()
                .deadlines
                .is_empty()
        );
        let due = ds.due_at(1, moved.due_at()).await.unwrap();
        assert_eq!(due.deadlines.len(), 1);
        assert!(!due.has_more);
        assert_eq!(
            ds.len().await.unwrap(),
            1,
            "upsert must not grow the payload count"
        );
    }

    // ── SlateDbProcessRegistry tests ──────────────────────────────────

    fn make_reg_store(base: &SlateDbStore) -> SlateDbProcessRegistry {
        base.as_process_registry()
    }

    fn make_identity() -> ProcessIdentity {
        use crate::{ids::ProcessId, version::WorkflowId};
        ProcessIdentity::new(
            ProcessId::new(),
            TenantId::new(),
            WorkflowId::new("test", "FV2024-10-01"),
        )
    }

    #[tokio::test]
    async fn registry_register_and_lookup() {
        let (store, _) = make_deadline_store().await;
        let reg = make_reg_store(&store);
        let tenant = TenantId::new();
        let key = RegistryKey::parse("conv:abc").expect("valid key");
        let id = make_identity();

        reg.register(tenant, &key, id.clone()).await.unwrap();
        let found = reg
            .lookup(tenant, &key)
            .await
            .unwrap()
            .expect("must be found");
        assert_eq!(found.process_id, id.process_id);
    }

    #[tokio::test]
    async fn registry_lookup_returns_none_for_unknown() {
        let (store, _) = make_deadline_store().await;
        let reg = make_reg_store(&store);
        assert!(
            reg.lookup(
                TenantId::new(),
                &RegistryKey::parse("nope").expect("valid key")
            )
            .await
            .unwrap()
            .is_none()
        );
    }

    #[tokio::test]
    async fn registry_remove_clears_mapping() {
        let (store, _) = make_deadline_store().await;
        let reg = make_reg_store(&store);
        let tenant = TenantId::new();
        let key = RegistryKey::parse("k1").expect("valid key");

        reg.register(tenant, &key, make_identity()).await.unwrap();
        reg.remove(tenant, &key).await.unwrap();
        assert!(reg.lookup(tenant, &key).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn registry_upsert_overwrites_existing() {
        let (store, _) = make_deadline_store().await;
        let reg = make_reg_store(&store);
        let tenant = TenantId::new();
        let key = RegistryKey::parse("k1").expect("valid key");
        let id1 = make_identity();
        let id2 = make_identity();

        reg.register(tenant, &key, id1).await.unwrap();
        reg.register(tenant, &key, id2.clone()).await.unwrap();

        let found = reg.lookup(tenant, &key).await.unwrap().unwrap();
        assert_eq!(found.process_id, id2.process_id);
        assert_eq!(reg.len().await.unwrap(), 1);
    }

    #[tokio::test]
    async fn registry_tenant_isolation() {
        let (store, _) = make_deadline_store().await;
        let reg = make_reg_store(&store);
        let t1 = TenantId::new();
        let t2 = TenantId::new();
        let key = RegistryKey::parse("k1").expect("valid key");

        reg.register(t1, &key, make_identity()).await.unwrap();
        assert!(reg.contains(t1, &key).await.unwrap());
        assert!(!reg.contains(t2, &key).await.unwrap());
    }

    // ── Correlated-process index tests ────────────────────────────────

    #[tokio::test]
    async fn correlated_register_and_lookup() {
        let (store, _) = make_deadline_store().await;
        let reg = make_reg_store(&store);
        let tenant = TenantId::new();
        let id1 = make_identity();
        let id2 = make_identity();

        reg.register_correlated(tenant, "DE0001234567890", id1.process_id, id1.clone())
            .await
            .unwrap();
        reg.register_correlated(tenant, "DE0001234567890", id2.process_id, id2.clone())
            .await
            .unwrap();

        let mut results = reg
            .lookup_correlated(tenant, "DE0001234567890")
            .await
            .unwrap();
        assert_eq!(results.len(), 2);
        results.sort_by_key(|id| id.process_id.to_string());
        let mut expected = vec![id1.process_id, id2.process_id];
        expected.sort_by_key(std::string::ToString::to_string);
        assert_eq!(
            results.iter().map(|id| id.process_id).collect::<Vec<_>>(),
            expected,
        );
    }

    #[tokio::test]
    async fn correlated_lookup_empty_for_unknown_tag() {
        let (store, _) = make_deadline_store().await;
        let reg = make_reg_store(&store);
        let results = reg
            .lookup_correlated(TenantId::new(), "unknown-malo")
            .await
            .unwrap();
        assert!(results.is_empty());
    }

    #[tokio::test]
    async fn correlated_remove_single_entry() {
        let (store, _) = make_deadline_store().await;
        let reg = make_reg_store(&store);
        let tenant = TenantId::new();
        let id1 = make_identity();
        let id2 = make_identity();

        reg.register_correlated(tenant, "malo-1", id1.process_id, id1.clone())
            .await
            .unwrap();
        reg.register_correlated(tenant, "malo-1", id2.process_id, id2.clone())
            .await
            .unwrap();
        reg.remove_correlated(tenant, "malo-1", id1.process_id)
            .await
            .unwrap();

        let results = reg.lookup_correlated(tenant, "malo-1").await.unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].process_id, id2.process_id);
    }

    #[tokio::test]
    async fn correlated_tenant_isolation() {
        let (store, _) = make_deadline_store().await;
        let reg = make_reg_store(&store);
        let t1 = TenantId::new();
        let t2 = TenantId::new();
        let id = make_identity();

        reg.register_correlated(t1, "shared-tag", id.process_id, id.clone())
            .await
            .unwrap();

        assert_eq!(
            reg.lookup_correlated(t1, "shared-tag").await.unwrap().len(),
            1
        );
        assert_eq!(
            reg.lookup_correlated(t2, "shared-tag").await.unwrap().len(),
            0
        );
    }

    // ── SlateDbInboxStore tests ───────────────────────────────────────

    fn make_inbox_store(base: &SlateDbStore) -> SlateDbInboxStore {
        base.as_inbox_store()
    }

    async fn inbox_claimed(inbox: &SlateDbInboxStore, key: &str) -> InboxClaimId {
        match inbox.claim(key).await.unwrap() {
            InboxClaim::Claimed(id) => id,
            other => panic!("expected a claim, got {other:?}"),
        }
    }

    #[test]
    fn inbox_lease_expires_at_its_persisted_deadline() {
        let until = OffsetDateTime::UNIX_EPOCH + time::Duration::seconds(4);
        let claim = SlateDbInboxStore::claimed_value(InboxClaimId::new(), until);
        assert!(!SlateDbInboxStore::lease_expired(
            &claim,
            until - time::Duration::nanoseconds(1)
        ));
        assert!(SlateDbInboxStore::lease_expired(&claim, until));
    }

    #[tokio::test]
    async fn inbox_new_message_is_claimed() {
        let (store, _) = make_deadline_store().await;
        let inbox = make_inbox_store(&store);
        inbox_claimed(&inbox, "sender:ref-001").await;
    }

    /// Only a *settled* key is a duplicate; an unsettled one is in flight.
    #[tokio::test]
    async fn inbox_duplicate_is_only_after_acceptance() {
        let (store, _) = make_deadline_store().await;
        let inbox = make_inbox_store(&store);
        let id = inbox_claimed(&inbox, "sender:ref-001").await;
        assert_eq!(
            inbox.claim("sender:ref-001").await.unwrap(),
            InboxClaim::InFlight
        );
        inbox.accept("sender:ref-001", id).await.unwrap();
        assert_eq!(
            inbox.claim("sender:ref-001").await.unwrap(),
            InboxClaim::Duplicate
        );
    }

    /// Settlement is fenced by the claim id: once an expired lease has been
    /// taken over, the first holder can neither accept nor release the key,
    /// and the second holder still settles it.
    #[tokio::test]
    async fn inbox_a_stale_holder_cannot_settle_a_taken_over_claim() {
        let (store, _) = make_deadline_store().await;
        let inbox = make_inbox_store(&store).with_claim_lease(std::time::Duration::ZERO);
        let first = inbox_claimed(&inbox, "sender:ref-001").await;
        let second = inbox_claimed(&inbox, "sender:ref-001").await;
        assert_ne!(first, second, "a re-claim carries a fresh id");
        assert!(inbox.accept("sender:ref-001", first).await.is_err());
        assert!(inbox.abandon("sender:ref-001", first).await.is_err());
        inbox.accept("sender:ref-001", second).await.unwrap();
        assert_eq!(
            inbox.claim("sender:ref-001").await.unwrap(),
            InboxClaim::Duplicate
        );
        assert!(
            inbox.abandon("sender:ref-001", second).await.is_err(),
            "an accepted key is never released"
        );
    }

    #[tokio::test]
    async fn inbox_different_senders_same_ref_are_independent() {
        use crate::inbox::inbox_key;
        let (store, _) = make_deadline_store().await;
        let inbox = make_inbox_store(&store);
        inbox_claimed(&inbox, &inbox_key("sender-A", "ref-001").unwrap()).await;
        inbox_claimed(&inbox, &inbox_key("sender-B", "ref-001").unwrap()).await;
    }

    #[tokio::test]
    async fn inbox_purge_expired_removes_old_entries() {
        let (store, _) = make_deadline_store().await;
        let inbox = make_inbox_store(&store);

        let id = inbox_claimed(&inbox, "sender:old-ref").await;
        inbox.accept("sender:old-ref", id).await.unwrap();

        // Purge everything before well into the future.
        let far_future = OffsetDateTime::now_utc() + Duration::hours(200);
        let purged = inbox.purge_expired(far_future).await.unwrap();
        assert_eq!(purged, 1, "one entry should have been purged");

        // The key must be gone — claimable as new again.
        inbox_claimed(&inbox, "sender:old-ref").await;
    }

    // ── ProjectionCheckpointStore tests ───────────────────────────────────────

    #[tokio::test]
    async fn projection_checkpoint_round_trip() {
        use crate::projection::{GlobalProjectionCheckpoint, ProjectionCheckpointStore};

        let store = make_store().await;

        // Loading a non-existent checkpoint returns an empty one (all zeros).
        let empty = store.load_projection_checkpoint("billing").await.unwrap();
        assert_eq!(empty.cursor_for(&StreamId::new("any")), 0);

        // Save a checkpoint with two cursor entries.
        let mut cp = GlobalProjectionCheckpoint::new();
        cp.advance(&StreamId::new("process/t1/p1"), 42);
        cp.advance(&StreamId::new("process/t1/p2"), 7);
        store
            .save_projection_checkpoint("billing", &cp)
            .await
            .unwrap();

        // Reload and verify cursors are preserved.
        let loaded = store.load_projection_checkpoint("billing").await.unwrap();
        assert_eq!(loaded.cursor_for(&StreamId::new("process/t1/p1")), 42);
        assert_eq!(loaded.cursor_for(&StreamId::new("process/t1/p2")), 7);
        assert_eq!(loaded.cursor_for(&StreamId::new("process/t1/p3")), 0);
    }

    #[tokio::test]
    async fn projection_checkpoints_are_independent_by_name() {
        use crate::projection::{GlobalProjectionCheckpoint, ProjectionCheckpointStore};

        let store = make_store().await;

        let mut cp_a = GlobalProjectionCheckpoint::new();
        cp_a.advance(&StreamId::new("s1"), 10);
        store
            .save_projection_checkpoint("proj-a", &cp_a)
            .await
            .unwrap();

        let mut cp_b = GlobalProjectionCheckpoint::new();
        cp_b.advance(&StreamId::new("s1"), 99);
        store
            .save_projection_checkpoint("proj-b", &cp_b)
            .await
            .unwrap();

        let loaded_a = store.load_projection_checkpoint("proj-a").await.unwrap();
        let loaded_b = store.load_projection_checkpoint("proj-b").await.unwrap();
        assert_eq!(loaded_a.cursor_for(&StreamId::new("s1")), 10);
        assert_eq!(loaded_b.cursor_for(&StreamId::new("s1")), 99);
    }

    #[tokio::test]
    async fn advance_projection_cursors_only_writes_changed_streams() {
        use crate::projection::{GlobalProjectionCheckpoint, ProjectionCheckpointStore};

        let store = make_store().await;

        // Save an initial checkpoint with two streams.
        let mut prev = GlobalProjectionCheckpoint::new();
        prev.advance(&StreamId::new("p/a"), 10);
        prev.advance(&StreamId::new("p/b"), 20);
        store
            .save_projection_checkpoint("adv-test", &prev)
            .await
            .unwrap();

        // Only stream "p/b" advances; "p/a" stays at 10.
        let mut curr = prev.clone();
        curr.advance(&StreamId::new("p/b"), 30);
        store
            .advance_projection_cursors("adv-test", &prev, &curr)
            .await
            .unwrap();

        // After advance, both cursors should be visible and correct.
        let loaded = store.load_projection_checkpoint("adv-test").await.unwrap();
        assert_eq!(loaded.cursor_for(&StreamId::new("p/a")), 10);
        assert_eq!(loaded.cursor_for(&StreamId::new("p/b")), 30);
    }
}
