//! HTTP and MCP command retries share a tenant-scoped key for 24 hours.
//! A completed retry replays the original response only for the same command,
//! authorized role, actor and payload. The daily retention worker removes expired records.

use mako_engine::error::EngineError;
use mako_engine::store_slatedb::{KvNamespace, SlateDbStore};
use sha2::{Digest as _, Sha256};
use time::OffsetDateTime;

/// Namespace holding one record per `(tenant, Idempotency-Key)`.
pub(crate) const IDEMPOTENCY: KvNamespace = KvNamespace::new("idem/");

/// Replay window for a recorded response.
pub(crate) const RETENTION: time::Duration = time::Duration::hours(24);

/// A stored response for one idempotency key.
#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct Record {
    /// Unix seconds at which the response was recorded.
    pub recorded_at: i64,
    /// SHA-256 of the request the key was first used for; a later request with
    /// the same key and a different fingerprint is refused.
    pub fingerprint: String,
    /// The `202 Accepted` body, replayed verbatim.
    pub body: serde_json::Value,
}

/// Outcome of consulting the store for an incoming request.
pub(crate) enum Lookup {
    /// No live record — dispatch the command.
    Fresh,
    /// This exact request already succeeded; replay `body` as `202 Accepted`.
    Replay(serde_json::Value),
    /// The key was used for a different request. Refusing is the only safe
    /// answer: replaying the first response would report a `process_id` that
    /// belongs to another command, and dispatching would make the key
    /// meaningless.
    Conflict,
}

/// Storage suffix for `(tenant, key)`.
fn suffix(tenant: &str, key: &str) -> String {
    let mut h = Sha256::new();
    h.update((tenant.len() as u64).to_be_bytes());
    h.update(tenant.as_bytes());
    h.update(key.as_bytes());
    hex::encode(h.finalize())
}

/// Serialises lookup, dispatch and recording for concurrent calls through either command endpoint.
pub(crate) async fn lock(tenant: &str, key: &str) -> tokio::sync::OwnedMutexGuard<()> {
    lock_digest(&suffix(tenant, key)).await
}

async fn lock_digest(digest: &str) -> tokio::sync::OwnedMutexGuard<()> {
    static LOCKS: std::sync::LazyLock<crate::ingest_dispatcher::BusinessKeyLocks> =
        std::sync::LazyLock::new(Default::default);
    LOCKS.acquire(digest).await
}

/// Binds a retry to the command, authorised role, attributed actor and payload.
#[must_use]
pub(crate) fn fingerprint(
    command: &str,
    role: &str,
    akteur: &mako_engine::envelope::Akteur,
    payload: &serde_json::Value,
) -> String {
    let request = serde_json::to_vec(&(command, role, akteur, payload))
        .expect("command identity and JSON payload serialize");
    hex::encode(Sha256::digest(request))
}

tokio::task_local! {
    /// The request running on this task, and how many processes it has spawned.
    static REQUEST: (uuid::Uuid, std::cell::Cell<u32>);
}

/// Run `fut` as the request `key` identifies.
///
/// The response is recorded only after the command has committed, so a crash
/// between the two leaves a retry that finds no record. Inside this scope every
/// spawned process takes its id from the request instead of at random, so that
/// retry meets the process the first attempt wrote.
pub(crate) async fn in_request<F: std::future::Future>(
    tenant: &str,
    key: &str,
    fingerprint: &str,
    fut: F,
) -> F::Output {
    const NAMESPACE: uuid::Uuid = uuid::uuid!("6f0a3c1e-2f0d-4c5b-9a56-0d3c8a1f7b42");
    let request = format!("{}/{fingerprint}", suffix(tenant, key));
    REQUEST
        .scope(
            (
                uuid::Uuid::new_v5(&NAMESPACE, request.as_bytes()),
                std::cell::Cell::new(0),
            ),
            fut,
        )
        .await
}

/// The id of the next process this request spawns; `None` outside
/// [`in_request`].
pub(crate) fn next_process_id() -> Option<mako_engine::ids::ProcessId> {
    REQUEST
        .try_with(|(request, spawned)| {
            let n = spawned.replace(spawned.get() + 1);
            mako_engine::ids::ProcessId::from_uuid(uuid::Uuid::new_v5(request, &n.to_be_bytes()))
        })
        .ok()
}

/// Consult the store for `key`.
///
/// # Errors
///
/// Returns [`EngineError`] on storage failure. A read failure is **not**
/// treated as `Fresh` by the caller: answering a retry by re-dispatching is the
/// behaviour this module exists to remove.
pub(crate) async fn lookup(
    store: &SlateDbStore,
    tenant: &str,
    key: &str,
    fingerprint: &str,
) -> Result<Lookup, EngineError> {
    let Some(raw) = store.kv_get(IDEMPOTENCY, &suffix(tenant, key)).await? else {
        return Ok(Lookup::Fresh);
    };
    let record: Record = serde_json::from_slice(&raw)
        .map_err(|e| EngineError::store(format!("invalid command idempotency record: {e}")))?;
    let age = OffsetDateTime::now_utc()
        .unix_timestamp()
        .saturating_sub(record.recorded_at);
    if age > RETENTION.whole_seconds() {
        return Ok(Lookup::Fresh);
    }
    if record.fingerprint != fingerprint {
        return Ok(Lookup::Conflict);
    }
    Ok(Lookup::Replay(record.body))
}

/// Record the accepted response for `key`.
///
/// # Errors
///
/// Returns [`EngineError`] on storage failure.
pub(crate) async fn record(
    store: &SlateDbStore,
    tenant: &str,
    key: &str,
    fingerprint: &str,
    body: &serde_json::Value,
) -> Result<(), EngineError> {
    let record = Record {
        recorded_at: OffsetDateTime::now_utc().unix_timestamp(),
        fingerprint: fingerprint.to_owned(),
        body: body.clone(),
    };
    let bytes = serde_json::to_vec(&record).map_err(|e| EngineError::store(e.to_string()))?;
    store
        .kv_put(IDEMPOTENCY, &suffix(tenant, key), &bytes)
        .await
}

/// Delete every record older than the 24-hour retention window; returns how
/// many were removed.
///
/// Run by the daily inbox-purge worker. The namespace is keyed by digest rather
/// than by time, so this is a full scan — acceptable at one pass a day over a
/// namespace bounded by a day's command volume.
///
/// # Errors
///
/// Returns [`EngineError`] on storage failure.
pub async fn purge_expired(
    store: &SlateDbStore,
    now: OffsetDateTime,
) -> Result<usize, EngineError> {
    let cutoff = now.unix_timestamp() - RETENTION.whole_seconds();
    let mut removed = 0usize;
    for (suffix, raw) in store.kv_scan_prefix(IDEMPOTENCY).await? {
        let expired = serde_json::from_slice::<Record>(&raw).is_ok_and(|r| r.recorded_at < cutoff);
        if expired {
            let _guard = lock_digest(&suffix).await;
            if store.kv_get(IDEMPOTENCY, &suffix).await?.as_deref() != Some(raw.as_slice()) {
                continue;
            }
            store.kv_delete(IDEMPOTENCY, &suffix).await?;
            removed += 1;
        }
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::{Lookup, fingerprint, lookup, purge_expired, record};
    use serde_json::json;

    async fn store() -> mako_engine::store_slatedb::SlateDbStore {
        mako_engine::store_slatedb::SlateDbStore::open_in_memory()
            .await
            .expect("open in-memory SlateDB")
    }

    #[tokio::test]
    async fn an_unreadable_record_cannot_release_an_accepted_request() {
        let store = store().await;
        store
            .kv_put(super::IDEMPOTENCY, &super::suffix("tenant", "key"), b"{")
            .await
            .unwrap();
        assert!(lookup(&store, "tenant", "key", "same").await.is_err());
        assert_eq!(
            purge_expired(&store, time::OffsetDateTime::now_utc())
                .await
                .unwrap(),
            0
        );
    }

    #[tokio::test]
    async fn an_unused_key_is_fresh() {
        let s = store().await;
        let fp = fingerprint(
            "gpke.lieferbeginn.anmelden",
            "LF",
            &mako_engine::envelope::Akteur::System,
            &json!({"malo_id": "1"}),
        );
        assert!(matches!(
            lookup(&s, "9900357000004", "k1", &fp).await.unwrap(),
            Lookup::Fresh
        ));
    }

    #[tokio::test]
    async fn the_same_request_replays_the_recorded_response() {
        let s = store().await;
        let fp = fingerprint(
            "gpke.lieferbeginn.anmelden",
            "LF",
            &mako_engine::envelope::Akteur::System,
            &json!({"malo_id": "1"}),
        );
        let body = json!({"status": "accepted", "process_id": "p-1"});
        record(&s, "9900357000004", "k1", &fp, &body).await.unwrap();
        match lookup(&s, "9900357000004", "k1", &fp).await.unwrap() {
            Lookup::Replay(v) => assert_eq!(v, body),
            _ => panic!("a recorded key must replay"),
        }
    }

    /// A key reused for a different command must not answer with the first
    /// command's `process_id`.
    #[test]
    fn a_reused_key_under_another_actor_is_idempotency_key_reuse() {
        let payload = json!({"malo_id": "1"});
        let system = fingerprint(
            "gpke.lieferbeginn.anmelden",
            "LF",
            &mako_engine::envelope::Akteur::System,
            &payload,
        );
        let person = fingerprint(
            "gpke.lieferbeginn.anmelden",
            "LF",
            &mako_engine::envelope::Akteur::Person {
                principal: "erika".into(),
            },
            &payload,
        );
        assert_ne!(
            system, person,
            "the same key under another actor is another request, refused as reuse"
        );
    }

    #[tokio::test]
    async fn a_role_cannot_replay_another_roles_response() {
        let store = store().await;
        let actor = mako_engine::envelope::Akteur::System;
        let payload = json!({});
        let request = |role| fingerprint("wim.geraetewechsel.beauftragen", role, &actor, &payload);
        record(
            &store,
            "tenant",
            "retry",
            &request("NB"),
            &json!({"process_id": "p1"}),
        )
        .await
        .unwrap();
        assert!(matches!(
            lookup(&store, "tenant", "retry", &request("MSB"))
                .await
                .unwrap(),
            Lookup::Conflict
        ));
    }

    #[tokio::test]
    async fn reusing_a_key_for_a_different_request_conflicts() {
        let s = store().await;
        let first = fingerprint(
            "gpke.lieferbeginn.anmelden",
            "LF",
            &mako_engine::envelope::Akteur::System,
            &json!({"malo_id": "1"}),
        );

        let second = fingerprint(
            "gpke.lieferende.abmelden",
            "LF",
            &mako_engine::envelope::Akteur::System,
            &json!({"malo_id": "1"}),
        );
        record(
            &s,
            "9900357000004",
            "k1",
            &first,
            &json!({"process_id": "p-1"}),
        )
        .await
        .unwrap();
        assert!(matches!(
            lookup(&s, "9900357000004", "k1", &second).await.unwrap(),
            Lookup::Conflict
        ));
    }

    /// Two operators' keys never collide, and one cannot read the other's
    /// recorded response.
    #[tokio::test]
    async fn records_are_scoped_to_the_tenant() {
        let s = store().await;
        let fp = fingerprint(
            "gpke.lieferbeginn.anmelden",
            "LF",
            &mako_engine::envelope::Akteur::System,
            &json!({"malo_id": "1"}),
        );
        record(
            &s,
            "9900357000004",
            "k1",
            &fp,
            &json!({"process_id": "p-1"}),
        )
        .await
        .unwrap();
        assert!(matches!(
            lookup(&s, "9900111000001", "k1", &fp).await.unwrap(),
            Lookup::Fresh
        ));
    }

    /// A caller-supplied key containing path separators and control bytes must
    /// not reach the storage key.
    #[tokio::test]
    async fn a_hostile_key_is_stored_under_a_digest() {
        assert_ne!(
            super::suffix("tenant", "unit\0order"),
            super::suffix("tenant\0unit", "order")
        );
        let s = store().await;
        let fp = fingerprint(
            "gpke.lieferbeginn.anmelden",
            "LF",
            &mako_engine::envelope::Akteur::System,
            &json!({}),
        );
        let hostile = "../../e/tenant/stream\u{0}\u{1}";
        record(&s, "9900357000004", hostile, &fp, &json!({"ok": true}))
            .await
            .unwrap();
        let keys = s
            .kv_scan_prefix(super::IDEMPOTENCY)
            .await
            .expect("scan")
            .into_iter()
            .map(|(k, _)| k)
            .collect::<Vec<_>>();
        assert_eq!(keys.len(), 1);
        assert!(
            keys[0].len() == 64 && keys[0].chars().all(|c| c.is_ascii_hexdigit()),
            "the storage suffix must be a hex digest, got {:?}",
            keys[0]
        );
    }

    #[tokio::test]
    async fn expired_records_are_swept() {
        let s = store().await;
        let fp = fingerprint(
            "gpke.lieferbeginn.anmelden",
            "LF",
            &mako_engine::envelope::Akteur::System,
            &json!({}),
        );
        record(&s, "9900357000004", "k1", &fp, &json!({"ok": true}))
            .await
            .unwrap();
        // A sweep 25 hours from now sees the record as expired.
        let later = time::OffsetDateTime::now_utc() + time::Duration::hours(25);
        assert_eq!(purge_expired(&s, later).await.unwrap(), 1);
        assert!(matches!(
            lookup(&s, "9900357000004", "k1", &fp).await.unwrap(),
            Lookup::Fresh
        ));
    }
}
