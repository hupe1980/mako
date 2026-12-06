//! PostgreSQL storage: [`PgVersorgungsStatusRepository`].

use mako_markt::{
    domain::MaloId,
    error::MdmError,
    repository::{
        LfZuordnung, LieferStatus, PageResult, VersorgungsStatusHistoryRecord,
        VersorgungsStatusRecord,
    },
};
use rust_decimal::Decimal;
use sqlx::{PgConnection, PgPool, Row, postgres::PgRow, types::Json};
use std::str::FromStr as _;
use time::Date;

/// The LFZ interval named by the signed supplier confirmation.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DisplacedSupplier {
    original_application: Option<uuid::Uuid>,
    supplier: String,
    location: String,
    tranche: bool,
    start: String,
}

/// PostgreSQL-backed VersorgungsStatus repository.
///
/// The scalar state lives in `versorgungsstatus`, one row per
/// `(malo_id, tenant)`; **who supplies the Marktlokation** lives in
/// `lf_zuordnung`, one row per assignment, because a tranchierte Marktlokation
/// has several at once. Reads assemble the two in one query, so there is one
/// round trip and one consistent view.
///
/// All full-row writes use optimistic concurrency — `upsert` with
/// `if_version = Some(v)` issues `WHERE version = v` and returns
/// `MdmError::Conflict` on a 0-row update.
///
/// Every successful write appends a row to `versorgungsstatus_history`,
/// carrying the assignment list as a JSONB snapshot, which is what `find_at`
/// resolves a point-in-time query against.
///
/// Each mutation is also available as an inherent `*_tx` function taking a
/// `&mut PgConnection`, so callers (event ingest, PUT handlers) can commit the
/// state change atomically with their idempotency marker and outbox enqueue.
#[derive(Clone, Debug)]
pub struct PgVersorgungsStatusRepository {
    pool: PgPool,
}

impl PgVersorgungsStatusRepository {
    #[must_use]
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

fn internal(e: impl std::fmt::Display) -> MdmError {
    MdmError::Internal(e.to_string())
}

/// The assignment list of the `versorgungsstatus` row aliased `v`, as a JSONB
/// array shaped like [`LfZuordnung`].
///
/// A correlated subquery rather than a `LEFT JOIN`: the parent row must come
/// back exactly once whether the Marktlokation carries no assignment, one, or
/// the several a tranchierte one has, and a join would fan it out.
///
/// `prozent` is cast to `text` because a `Decimal` deserialises from its exact
/// decimal string — the same reason the column is `NUMERIC` and not a float.
const ZUORDNUNGEN_JSON: &str = r#"COALESCE((
        SELECT jsonb_agg(jsonb_build_object(
                   'lf_mp_id',         z.lf_mp_id,
                   'prozent',          z.prozent::text,
                   'tranche_id',       z.tranche_id,
                   'status',           z.status,
                   'zuordnungsbeginn', to_char(z.zuordnungsbeginn, 'YYYY-MM-DD'),
                   'zuordnungsende',   to_char(z.zuordnungsende, 'YYYY-MM-DD'),
                   'process_id',       z.process_id,
                   'received_at',      r.received_at
               ) ORDER BY z.status, z.lf_mp_id, z.tranche_id, z.process_id, z.id)
        FROM lf_zuordnung z
        LEFT JOIN anmeldung_receipt r ON (r.tenant, r.process_id, r.lf_mp_id)
                                     = (z.tenant, z.process_id, z.lf_mp_id)
                                     AND r.malo_id IN (z.malo_id, z.tranche_id)
        WHERE z.malo_id = v.malo_id AND z.tenant = v.tenant
    ), '[]'::jsonb) AS zuordnungen"#;

const UNMEASURED_APPLICATIONS_JSON: &str = r#"COALESCE((
    SELECT jsonb_agg(jsonb_build_object('lf_mp_id', r.lf_mp_id, 'process_id', r.process_id,
            'received_at', r.received_at) ORDER BY r.received_at, r.process_id)
      FROM anmeldung_receipt r WHERE r.tenant = v.tenant AND r.malo_id = v.malo_id AND r.unmeasured AND NOT r.resolved
        AND NOT EXISTS (SELECT 1 FROM lf_zuordnung z WHERE (z.tenant, z.process_id) = (r.tenant, r.process_id))
), '[]'::jsonb) AS unmeasured_applications"#;

fn decode<E: std::fmt::Display>(index: &'static str, e: E) -> sqlx::Error {
    sqlx::Error::ColumnDecode {
        index: index.into(),
        source: Box::new(std::io::Error::other(e.to_string())),
    }
}

fn row_malo_id(row: &PgRow) -> Result<MaloId, sqlx::Error> {
    row.try_get::<String, _>("malo_id")?
        .parse::<MaloId>()
        .map_err(|e| decode("malo_id", e))
}

fn row_lieferstatus(row: &PgRow) -> Result<LieferStatus, sqlx::Error> {
    LieferStatus::from_str(&row.try_get::<String, _>("lieferstatus")?)
        .map_err(|e| decode("lieferstatus", e))
}

fn row_zuordnungen(row: &PgRow) -> Result<Vec<LfZuordnung>, sqlx::Error> {
    Ok(row.try_get::<Json<Vec<LfZuordnung>>, _>("zuordnungen")?.0)
}

fn map_row(row: &PgRow) -> Result<VersorgungsStatusRecord, sqlx::Error> {
    Ok(VersorgungsStatusRecord {
        malo_id: row_malo_id(row)?,
        lieferstatus: row_lieferstatus(row)?,
        zuordnungen: row_zuordnungen(row)?,
        unmeasured_applications: row.try_get::<Json<_>, _>("unmeasured_applications")?.0,
        lieferende: row.try_get("lieferende")?,
        msb_mp_id: row.try_get("msb_mp_id")?,
        nb_mp_id: row.try_get("nb_mp_id")?,
        eog_seit: row.try_get("eog_seit")?,
        last_process_id: row.try_get("last_process_id")?,
        updated_at: row.try_get("updated_at")?,
        tenant: row.try_get("tenant")?,
        version: row.try_get("version")?,
    })
}

fn map_history_row(row: &PgRow) -> Result<VersorgungsStatusHistoryRecord, sqlx::Error> {
    Ok(VersorgungsStatusHistoryRecord {
        id: row.try_get("id")?,
        malo_id: row_malo_id(row)?,
        tenant: row.try_get("tenant")?,
        lieferstatus: row_lieferstatus(row)?,
        zuordnungen: row_zuordnungen(row)?,
        unmeasured_applications: row.try_get::<Json<_>, _>("unmeasured_applications")?.0,
        lieferende: row.try_get("lieferende")?,
        msb_mp_id: row.try_get("msb_mp_id")?,
        nb_mp_id: row.try_get("nb_mp_id")?,
        last_process_id: row.try_get("last_process_id")?,
        version: row.try_get("version")?,
        valid_from: row.try_get("valid_from")?,
    })
}

/// Reconstruct a [`VersorgungsStatusRecord`] from a history row, including the
/// snapshotted `eog_seit`.  `updated_at` is set to `valid_from` (the instant
/// the snapshot was recorded).
fn map_history_row_as_current(row: &PgRow) -> Result<VersorgungsStatusRecord, sqlx::Error> {
    let h = map_history_row(row)?;
    Ok(VersorgungsStatusRecord {
        malo_id: h.malo_id,
        tenant: h.tenant,
        lieferstatus: h.lieferstatus,
        zuordnungen: h.zuordnungen,
        unmeasured_applications: h.unmeasured_applications,
        lieferende: h.lieferende,
        msb_mp_id: h.msb_mp_id,
        nb_mp_id: h.nb_mp_id,
        eog_seit: row.try_get("eog_seit")?,
        last_process_id: h.last_process_id,
        updated_at: h.valid_from,
        version: h.version,
    })
}

/// Snapshot the current `versorgungsstatus` row — assignment list included —
/// into the history table.
async fn append_history_snapshot(
    conn: &mut PgConnection,
    malo_id: &MaloId,
    tenant: &str,
) -> Result<(), MdmError> {
    sqlx::query(mako_service::sql::dynamic(format!(
        r#"INSERT INTO versorgungsstatus_history
           (malo_id, tenant, lieferstatus, zuordnungen, unmeasured_applications, lieferende,
            msb_mp_id, nb_mp_id, eog_seit, last_process_id, version, valid_from)
           SELECT v.malo_id, v.tenant, v.lieferstatus, {ZUORDNUNGEN_JSON}, {UNMEASURED_APPLICATIONS_JSON}, v.lieferende,
                  v.msb_mp_id, v.nb_mp_id, v.eog_seit, v.last_process_id, v.version, now()
           FROM versorgungsstatus v
           WHERE v.malo_id = $1 AND v.tenant = $2"#
    )))
    .bind(malo_id.as_ref())
    .bind(tenant)
    .execute(conn)
    .await
    .map_err(internal)?;
    Ok(())
}

/// Bump the parent row's version and touch its provenance.
///
/// The assignment tables carry no version of their own: `versorgungsstatus` is
/// the aggregate root, so one version guards the Marktlokation's whole supply
/// state and an ETag stays meaningful across an assignment-only change.
async fn touch(
    conn: &mut PgConnection,
    malo_id: &MaloId,
    tenant: &str,
    process_id: Option<uuid::Uuid>,
) -> Result<(), MdmError> {
    sqlx::query(
        r#"UPDATE versorgungsstatus
           SET last_process_id = $3, updated_at = now(), version = version + 1
           WHERE malo_id = $1 AND tenant = $2"#,
    )
    .bind(malo_id.as_ref())
    .bind(tenant)
    .bind(process_id)
    .execute(conn)
    .await
    .map_err(internal)?;
    Ok(())
}

/// Insert the parent row as `Unbeliefert` if the Marktlokation is not in the
/// projection yet, so an assignment always has a root to hang off.
///
/// `lf_zuordnung` carries a foreign key to it: an assignment for a
/// Marktlokation with no supply state is not a state this projection can hold.
async fn ensure_root(
    conn: &mut PgConnection,
    malo_id: &MaloId,
    tenant: &str,
    nb_mp_id: &str,
) -> Result<(), MdmError> {
    sqlx::query(
        r#"INSERT INTO versorgungsstatus
           (malo_id, tenant, lieferstatus, nb_mp_id, updated_at, version)
           VALUES ($1, $2, 'Unbeliefert', $3, now(), 0)
           ON CONFLICT (malo_id, tenant) DO NOTHING"#,
    )
    .bind(malo_id.as_ref())
    .bind(tenant)
    .bind(nb_mp_id)
    .execute(&mut *conn)
    .await
    .map_err(internal)?;
    lock_supply(conn, malo_id, tenant).await
}

/// Serialize assignment changes with the aggregate version and its history snapshot.
async fn lock_supply(
    conn: &mut PgConnection,
    malo_id: &MaloId,
    tenant: &str,
) -> Result<(), MdmError> {
    sqlx::query("SELECT 1 FROM versorgungsstatus WHERE malo_id = $1 AND tenant = $2 FOR UPDATE")
        .bind(malo_id.as_ref())
        .bind(tenant)
        .execute(conn)
        .await
        .map_err(internal)?;
    Ok(())
}

/// A decision identifies one pending assignment by process and any supplier named on the event.
async fn pending_assignment(
    conn: &mut PgConnection,
    malo_id: &MaloId,
    tenant: &str,
    lf_mp_id: Option<&str>,
    process_id: Option<uuid::Uuid>,
) -> Result<Option<i64>, MdmError> {
    lock_supply(conn, malo_id, tenant).await?;
    let ids = sqlx::query_scalar::<_, i64>(
        "SELECT id FROM lf_zuordnung
         WHERE malo_id = $1 AND tenant = $2 AND status = 'Angekuendigt'
           AND process_id = $3
           AND ($4::text IS NULL OR lf_mp_id = $4)
         LIMIT 2",
    )
    .bind(malo_id.as_ref())
    .bind(tenant)
    .bind(process_id)
    .bind(lf_mp_id)
    .fetch_all(conn)
    .await
    .map_err(internal)?;
    Ok(match ids.as_slice() {
        [id] => Some(*id),
        _ => None,
    })
}

/// Install a locked Anmeldung in the effective schedule of its MaLo or Tranche.
async fn confirm_interval(
    conn: &mut PgConnection,
    tenant: &str,
    id: i64,
    lfa_lieferende: Option<Date>,
) -> Result<(), MdmError> {
    let start: Option<Date> = sqlx::query_scalar(
        "SELECT zuordnungsbeginn FROM lf_zuordnung WHERE id = $1 AND tenant = $2",
    )
    .bind(id)
    .bind(tenant)
    .fetch_one(&mut *conn)
    .await
    .map_err(internal)?;
    let start = start.ok_or_else(|| MdmError::Unprocessable {
        reason: "the originating Anmeldung has no Zuordnungsbeginn".into(),
    })?;
    let last_day = start
        .previous_day()
        .ok_or_else(|| MdmError::Unprocessable {
            reason: "Zuordnungsbeginn has no preceding civil date".into(),
        })?;
    let end = lfa_lieferende.map_or(last_day, |agreed| agreed.min(last_day));

    // A confirmation can arrive after a later switch has already been decided.
    let successor: Option<Date> = sqlx::query_scalar(
            "SELECT min(a.zuordnungsbeginn) FROM lf_zuordnung a JOIN lf_zuordnung n
               ON a.malo_id = n.malo_id AND a.tenant = n.tenant
             WHERE n.id = $1 AND n.tenant = $3 AND a.status <> 'Angekuendigt' AND a.zuordnungsbeginn > $2
               AND (a.tranche_id = n.tranche_id OR a.prozent = 100 OR n.prozent = 100)",
        )
        .bind(id)
        .bind(start).bind(tenant)
        .fetch_one(&mut *conn)
        .await
        .map_err(internal)?;

    // An assignment displaced at its own start has no effective interval.
    sqlx::query(
        "DELETE FROM lf_zuordnung a USING lf_zuordnung n
             WHERE n.id = $1 AND n.tenant = $4 AND a.malo_id = n.malo_id AND a.tenant = n.tenant
               AND a.status <> 'Angekuendigt' AND a.zuordnungsbeginn BETWEEN $2::date + 1 AND $3
               AND (a.tranche_id = n.tranche_id OR n.prozent = 100)",
    )
    .bind(id)
    .bind(end)
    .bind(start)
    .bind(tenant)
    .execute(&mut *conn)
    .await
    .map_err(super::write_error)?;
    sqlx::query(
            "UPDATE lf_zuordnung a SET status = 'Abgeloest', zuordnungsende = $2, updated_at = now()
             FROM lf_zuordnung n WHERE n.id = $1 AND n.tenant = $3 AND a.malo_id = n.malo_id AND a.tenant = n.tenant
               AND a.status <> 'Angekuendigt' AND (a.zuordnungsbeginn IS NULL OR a.zuordnungsbeginn <= $2)
               AND (a.zuordnungsende IS NULL OR a.zuordnungsende > $2)
               AND (a.tranche_id = n.tranche_id OR n.prozent = 100)",
        ).bind(id).bind(end).bind(tenant).execute(&mut *conn).await.map_err(super::write_error)?;
    sqlx::query(
            "UPDATE lf_zuordnung SET status = CASE WHEN $2::date IS NULL THEN 'Aktiv' ELSE 'Abgeloest' END,
                zuordnungsende = least(zuordnungsende, $2::date - 1), updated_at = now() WHERE id = $1 AND tenant = $3",
        ).bind(id).bind(successor).bind(tenant).execute(&mut *conn).await.map_err(super::write_error)?;
    Ok(())
}

/// Set `lieferstatus` from what is left in `lf_zuordnung`.
///
/// A Marktlokation is `Beliefert` while **any** assignment runs. One LFA
/// leaving a tranchierte Marktlokation does not make it unsupplied, and
/// treating it as if it did would open a §38 EnWG Ersatzversorgung against a
/// Marktlokation that still has suppliers.
///
/// Only ever moves between `Beliefert` and `Unbeliefert`: `Ruhend`,
/// `Stillgelegt` and the two fallback states are decisions of their own
/// processes, not consequences of an assignment count.
async fn resync_lieferstatus(
    conn: &mut PgConnection,
    malo_id: &MaloId,
    tenant: &str,
) -> Result<(), MdmError> {
    sqlx::query(
        r#"UPDATE versorgungsstatus v
           SET lieferstatus = CASE
                   WHEN EXISTS (
                       SELECT 1 FROM lf_zuordnung z
                       WHERE z.malo_id = v.malo_id AND z.tenant = v.tenant
                         AND z.status = 'Aktiv'
                   ) THEN 'Beliefert' ELSE 'Unbeliefert' END,
               eog_seit = NULL
           WHERE v.malo_id = $1 AND v.tenant = $2
             AND v.lieferstatus IN ('Beliefert', 'Unbeliefert',
                                    'Ersatzversorgung', 'Grundversorgung')"#,
    )
    .bind(malo_id.as_ref())
    .bind(tenant)
    .execute(conn)
    .await
    .map_err(internal)?;
    Ok(())
}

// ── Transactional building blocks ─────────────────────────────────────────────
//
// Each function performs one supply-state transition on a caller-provided
// connection/transaction and returns the error instead of swallowing it, so
// the caller can roll back its idempotency marker and force a redelivery.
impl PgVersorgungsStatusRepository {
    /// Advance the supply snapshot when only an unresolved application entered or left the roster.
    pub async fn snapshot_unmeasured(
        conn: &mut PgConnection,
        tenant: &str,
        malo: &MaloId,
        process: uuid::Uuid,
    ) -> Result<(), MdmError> {
        lock_supply(conn, malo, tenant).await?;
        let recorded: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM anmeldung_receipt r WHERE tenant = $1 AND malo_id = $2 AND process_id = $3 AND unmeasured
            AND NOT EXISTS (SELECT 1 FROM lf_zuordnung z WHERE (z.tenant, z.process_id) = (r.tenant, r.process_id)))")
            .bind(tenant).bind(malo.as_ref()).bind(process).fetch_one(&mut *conn).await.map_err(internal)?;
        if recorded {
            touch(conn, malo, tenant, Some(process)).await?;
            append_history_snapshot(conn, malo, tenant).await?;
        }
        Ok(())
    }

    /// Full-row upsert, assignment list included.
    ///
    /// Returns the actual new row version (`RETURNING version`), which the
    /// caller must use for the ETag and emitted events. The assignment list is
    /// replaced wholesale — this is the „write the record I read" path, and a
    /// merge would silently keep an assignment the caller had removed.
    pub async fn upsert_tx(
        conn: &mut PgConnection,
        rec: &VersorgungsStatusRecord,
        if_version: Option<i64>,
    ) -> Result<i64, MdmError> {
        let new_version: Option<i64> = if let Some(expected) = if_version {
            sqlx::query_scalar(
                r#"UPDATE versorgungsstatus
                   SET lieferstatus    = $4,
                       lieferende      = $5,
                       msb_mp_id       = $6,
                       nb_mp_id        = $7,
                       last_process_id = $8,
                       eog_seit        = $9,
                       updated_at      = now(),
                       version         = version + 1
                   WHERE malo_id = $1 AND tenant = $2 AND version = $3
                   RETURNING version"#,
            )
            .bind(rec.malo_id.as_ref())
            .bind(&rec.tenant)
            .bind(expected)
            .bind(rec.lieferstatus.to_string())
            .bind(rec.lieferende)
            .bind(&rec.msb_mp_id)
            .bind(&rec.nb_mp_id)
            .bind(rec.last_process_id)
            .bind(rec.eog_seit)
            .fetch_optional(&mut *conn)
            .await
            .map_err(internal)?
        } else {
            sqlx::query_scalar(
                r#"INSERT INTO versorgungsstatus
                   (malo_id, tenant, lieferstatus, lieferende,
                    msb_mp_id, nb_mp_id, last_process_id, eog_seit, updated_at, version)
                   VALUES ($1, $2, $3, $4, $5, $6, $7, $8, now(), 1)
                   ON CONFLICT (malo_id, tenant) DO UPDATE
                   SET lieferstatus    = EXCLUDED.lieferstatus,
                       lieferende      = EXCLUDED.lieferende,
                       msb_mp_id       = EXCLUDED.msb_mp_id,
                       nb_mp_id        = EXCLUDED.nb_mp_id,
                       last_process_id = EXCLUDED.last_process_id,
                       eog_seit        = EXCLUDED.eog_seit,
                       updated_at      = now(),
                       version         = versorgungsstatus.version + 1
                   RETURNING version"#,
            )
            .bind(rec.malo_id.as_ref())
            .bind(&rec.tenant)
            .bind(rec.lieferstatus.to_string())
            .bind(rec.lieferende)
            .bind(&rec.msb_mp_id)
            .bind(&rec.nb_mp_id)
            .bind(rec.last_process_id)
            .bind(rec.eog_seit)
            .fetch_optional(&mut *conn)
            .await
            .map_err(internal)?
        };

        let Some(new_version) = new_version else {
            return Err(MdmError::VersionConflict {
                expected: if_version.map_or_else(|| "new".into(), |v| v.to_string()),
                actual: "(concurrent update)".into(),
            });
        };

        replace_zuordnungen(conn, &rec.malo_id, &rec.tenant, &rec.zuordnungen).await?;
        append_history_snapshot(conn, &rec.malo_id, &rec.tenant).await?;
        Ok(new_version)
    }

    /// Confirmed parent and percentage of the named Tranche on its application date.
    pub async fn tranche_assignment_on(
        conn: &mut PgConnection,
        tenant: &str,
        tranche: &str,
        on: Date,
    ) -> Result<Option<(String, Decimal)>, MdmError> {
        sqlx::query_as(
            "SELECT malo_id, prozent FROM lf_zuordnung
             WHERE tenant = $1 AND tranche_id = $2 AND malo_id <> tranche_id
               AND prozent = round(prozent, 2) AND status <> 'Angekuendigt'
               AND zuordnungsbeginn <= $3 AND (zuordnungsende IS NULL OR zuordnungsende >= $3)",
        )
        .bind(tenant)
        .bind(tranche)
        .bind(on)
        .fetch_optional(conn)
        .await
        .map_err(internal)
    }

    /// NB received a Lieferbeginn-Anfrage — record the announced assignment.
    ///
    /// The E_0622 check for a competing Anmeldung needs each pending supplier.
    ///
    /// Re-announcing the same `(lf_mp_id, tranche_id, process_id)` updates in place, so an
    /// at-least-once redelivery is idempotent rather than cumulative.
    ///
    /// Returns `true` when a row actually changed.
    #[expect(
        clippy::too_many_arguments,
        reason = "one assignment carries its full identity"
    )]
    pub async fn announce_lf_next_tx(
        conn: &mut PgConnection,
        malo_id: &MaloId,
        tenant: &str,
        lf_mp_id_next: &str,
        lf_next_lieferbeginn: Option<Date>,
        last_day: Option<Date>,
        prozent: Decimal,
        tranche_id: Option<&str>,
        nb_mp_id: &str,
        process_id: Option<uuid::Uuid>,
    ) -> Result<bool, MdmError> {
        ensure_root(&mut *conn, malo_id, tenant, nb_mp_id).await?;
        let r = sqlx::query(
            r#"INSERT INTO lf_zuordnung
               (malo_id, tenant, lf_mp_id, prozent, tranche_id, status,
                zuordnungsbeginn, process_id, zuordnungsende, updated_at)
               VALUES ($1, $2, $3, $4, $5, 'Angekuendigt', $6, $7, $8, now())
               ON CONFLICT (tenant, malo_id, lf_mp_id, tranche_id, process_id)
               WHERE status = 'Angekuendigt' DO UPDATE
               SET prozent          = EXCLUDED.prozent,
                   zuordnungsbeginn = EXCLUDED.zuordnungsbeginn,
                   zuordnungsende   = EXCLUDED.zuordnungsende,
                   updated_at       = now()
               WHERE (lf_zuordnung.prozent, lf_zuordnung.zuordnungsbeginn, lf_zuordnung.zuordnungsende)
                  IS DISTINCT FROM (EXCLUDED.prozent, EXCLUDED.zuordnungsbeginn, EXCLUDED.zuordnungsende)"#,
        )
        .bind(malo_id.as_ref())
        .bind(tenant)
        .bind(lf_mp_id_next)
        .bind(prozent)
        .bind(tranche_id)
        .bind(lf_next_lieferbeginn)
        .bind(process_id)
        .bind(last_day)
        .execute(&mut *conn)
        .await
        .map_err(super::write_error)?;

        if r.rows_affected() == 0 {
            return Ok(false);
        }
        touch(&mut *conn, malo_id, tenant, process_id).await?;
        append_history_snapshot(conn, malo_id, tenant).await?;
        Ok(true)
    }

    /// Bind the signed confirmation to the recorded share under the supply aggregate lock.
    pub async fn verify_tranche_tx(
        conn: &mut PgConnection,
        malo_id: &MaloId,
        tenant: &str,
        process: Option<uuid::Uuid>,
        supplier: Option<&str>,
        tranche: Option<(&str, Decimal)>,
    ) -> Result<bool, MdmError> {
        lock_supply(conn, malo_id, tenant).await?;
        if let Some((id, share)) = tranche {
            return sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM lf_zuordnung WHERE tenant = $1 AND process_id = $2
                    AND malo_id = $3 AND lf_mp_id = $4 AND tranche_id = $5 AND prozent = $6)",
            )
            .bind(tenant)
            .bind(process)
            .bind(malo_id.as_ref())
            .bind(supplier)
            .bind(id)
            .bind(share)
            .fetch_one(conn)
            .await
            .map_err(internal);
        }
        // A 55078 without Tranche facts can settle only a whole-MaLo application (ZW0).
        sqlx::query_scalar(
            "SELECT NOT EXISTS(SELECT 1 FROM lf_zuordnung WHERE tenant = $1 AND process_id = $2
                 AND (tranche_id IS NOT NULL OR prozent <> 100))
             AND (NOT EXISTS(SELECT 1 FROM anmeldung_receipt WHERE tenant = $1 AND process_id = $2)
                  OR EXISTS(SELECT 1 FROM lf_zuordnung WHERE tenant = $1 AND process_id = $2
                      AND malo_id = $3 AND lf_mp_id = $4 AND tranche_id IS NULL AND prozent = 100))",
        )
        .bind(tenant)
        .bind(process)
        .bind(malo_id.as_ref())
        .bind(supplier)
        .fetch_one(conn)
        .await
        .map_err(internal)
    }

    /// Confirm the originating Anmeldung and displace the active share of its own Tranche.
    pub async fn confirm_supply_tx(
        conn: &mut PgConnection,
        malo_id: &MaloId,
        tenant: &str,
        lf_mp_id: Option<&str>,
        process_id: Option<uuid::Uuid>,
        lfa_lieferende: Option<Date>,
        displacements: &[DisplacedSupplier],
    ) -> Result<bool, MdmError> {
        let Some(id) = pending_assignment(conn, malo_id, tenant, lf_mp_id, process_id).await?
        else {
            return Ok(false);
        };
        for displaced in displacements {
            let start = Date::parse(
                &displaced.start,
                time::macros::format_description!("[year]-[month]-[day]"),
            )
            .map_err(|error| MdmError::Unprocessable {
                reason: error.to_string(),
            })?;
            let location = displaced.location.as_str();
            let removed = sqlx::query(
                "DELETE FROM lf_zuordnung a USING lf_zuordnung n
                 WHERE n.id = $1 AND n.tenant = $2 AND (a.tenant,a.malo_id) = (n.tenant,n.malo_id)
                   AND a.status <> 'Angekuendigt' AND a.lf_mp_id = $3 AND a.zuordnungsbeginn = $4
                   AND a.zuordnungsbeginn > n.zuordnungsbeginn
                   AND (n.zuordnungsende IS NULL OR a.zuordnungsbeginn <= n.zuordnungsende)
                   AND a.tranche_id IS NOT DISTINCT FROM $5::text
                   AND (n.tranche_id IS NULL OR n.tranche_id = a.tranche_id)
                   AND coalesce(a.tranche_id, a.malo_id) = $6
                   AND ($7::uuid IS NULL OR a.process_id = $7)",
            )
            .bind(id)
            .bind(tenant)
            .bind(displaced.supplier.as_str())
            .bind(start)
            .bind(displaced.tranche.then_some(location))
            .bind(location)
            .bind(displaced.original_application)
            .execute(&mut *conn)
            .await
            .map_err(internal)?;
            if removed.rows_affected() != 1 {
                return Err(MdmError::Unprocessable {
                    reason: "a displaced LFZ assignment differs from the original confirmation"
                        .into(),
                });
            }
        }
        confirm_interval(conn, tenant, id, lfa_lieferende).await?;
        resync_lieferstatus(&mut *conn, malo_id, tenant).await?;
        touch(&mut *conn, malo_id, tenant, process_id).await?;
        append_history_snapshot(conn, malo_id, tenant).await?;
        Ok(true)
    }

    /// End a running assignment — `lf_mp_id = None` ends every one of them,
    /// which is what an untranchierte Marktlokation's Abmeldung means.
    ///
    /// Announced assignments are preserved, so a pending supplier switch
    /// survives the outgoing supplier's departure. `lieferende` defaults to
    /// today (Berlin civil date) when the process carries no date.
    ///
    /// Returns `false` when the call changes nothing — no running assignment
    /// ended and the same Lieferende is already recorded. A deployment that is
    /// NB and LF at once delivers the confirmation twice, once from each side's
    /// process, and the second must not announce the § 38 gap again.
    pub async fn end_supply_tx(
        conn: &mut PgConnection,
        malo_id: &MaloId,
        tenant: &str,
        lf_mp_id: Option<&str>,
        nb_mp_id: &str,
        lieferende: Option<Date>,
        process_id: Option<uuid::Uuid>,
    ) -> Result<bool, MdmError> {
        let lieferende = lieferende.unwrap_or_else(crate::handlers::malo::today_berlin);
        ensure_root(&mut *conn, malo_id, tenant, nb_mp_id).await?;
        let recorded: Option<Date> = sqlx::query_scalar(
            "SELECT lieferende FROM versorgungsstatus WHERE malo_id = $1 AND tenant = $2",
        )
        .bind(malo_id.as_ref())
        .bind(tenant)
        .fetch_one(&mut *conn)
        .await
        .map_err(internal)?;
        lock_supply(conn, malo_id, tenant).await?;
        let ended = sqlx::query(
            "UPDATE lf_zuordnung SET status = 'Abgeloest', zuordnungsende = $4, updated_at = now()
             WHERE malo_id = $1 AND tenant = $2 AND status <> 'Angekuendigt'
               AND ($3::text IS NULL OR lf_mp_id = $3)
               AND (zuordnungsbeginn IS NULL OR zuordnungsbeginn <= $4)
               AND (zuordnungsende IS NULL OR zuordnungsende > $4 OR
                    (status = 'Aktiv' AND zuordnungsende = $4))",
        )
        .bind(malo_id.as_ref())
        .bind(tenant)
        .bind(lf_mp_id)
        .bind(lieferende)
        .execute(&mut *conn)
        .await
        .map_err(super::write_error)?;
        if ended.rows_affected() == 0 && recorded == Some(lieferende) {
            return Ok(false);
        }

        resync_lieferstatus(&mut *conn, malo_id, tenant).await?;
        sqlx::query(
            r#"UPDATE versorgungsstatus
               SET lieferende = $3, nb_mp_id = $4, last_process_id = $5,
                   updated_at = now(), version = version + 1
               WHERE malo_id = $1 AND tenant = $2"#,
        )
        .bind(malo_id.as_ref())
        .bind(tenant)
        .bind(lieferende)
        .bind(nb_mp_id)
        .bind(process_id)
        .execute(&mut *conn)
        .await
        .map_err(internal)?;

        append_history_snapshot(conn, malo_id, tenant).await?;
        Ok(true)
    }

    /// The E/G becomes the sole supplier of record.
    ///
    /// Every announced assignment is preserved — its confirmation is what ends
    /// the fallback supply.
    #[expect(
        clippy::too_many_arguments,
        reason = "each argument is a separate input of this operation; a parameter struct would exist for this one call"
    )]
    pub async fn begin_eog_supply_tx(
        conn: &mut PgConnection,
        malo_id: &MaloId,
        tenant: &str,
        gv_mp_id: &str,
        nb_mp_id: &str,
        eog_status: LieferStatus,
        eog_seit: Option<Date>,
        process_id: Option<uuid::Uuid>,
    ) -> Result<bool, MdmError> {
        if !matches!(
            eog_status,
            LieferStatus::Ersatzversorgung | LieferStatus::Grundversorgung
        ) {
            return Err(MdmError::Unprocessable {
                reason: "begin_eog_supply requires Ersatzversorgung or Grundversorgung".into(),
            });
        }
        // The CHECK constraint requires eog_seit while the fallback runs;
        // default a missing start date to today in German local time — the
        // §38 Abs. 4 clock runs on the Berlin civil calendar.
        let eog_seit = eog_seit.unwrap_or_else(crate::handlers::malo::today_berlin);

        ensure_root(&mut *conn, malo_id, tenant, nb_mp_id).await?;
        lock_supply(conn, malo_id, tenant).await?;
        let id: i64 = sqlx::query_scalar(
            "INSERT INTO lf_zuordnung (malo_id, tenant, lf_mp_id, status, zuordnungsbeginn, process_id)
             VALUES ($1, $2, $3, 'Angekuendigt', $4, $5) RETURNING id",
        )
        .bind(malo_id.as_ref())
        .bind(tenant)
        .bind(gv_mp_id)
        .bind(eog_seit)
        .bind(process_id)
        .fetch_one(&mut *conn)
        .await
        .map_err(super::write_error)?;
        confirm_interval(conn, tenant, id, None).await?;

        sqlx::query(
            r#"UPDATE versorgungsstatus
               SET lieferstatus = $3, nb_mp_id = $4, eog_seit = $5,
                   last_process_id = $6, updated_at = now(), version = version + 1
               WHERE malo_id = $1 AND tenant = $2"#,
        )
        .bind(malo_id.as_ref())
        .bind(tenant)
        .bind(eog_status.to_string())
        .bind(nb_mp_id)
        .bind(eog_seit)
        .bind(process_id)
        .execute(&mut *conn)
        .await
        .map_err(internal)?;

        append_history_snapshot(conn, malo_id, tenant).await?;
        Ok(true)
    }

    /// Withdraw the single pending assignment of the refused Anmeldung.
    pub async fn clear_lf_next_tx(
        conn: &mut PgConnection,
        malo_id: &MaloId,
        tenant: &str,
        lf_mp_id: Option<&str>,
        process_id: Option<uuid::Uuid>,
    ) -> Result<bool, MdmError> {
        let Some(id) = pending_assignment(conn, malo_id, tenant, lf_mp_id, process_id).await?
        else {
            return Ok(false);
        };
        sqlx::query("DELETE FROM lf_zuordnung WHERE malo_id = $1 AND tenant = $2 AND id = $3")
            .bind(malo_id.as_ref())
            .bind(tenant)
            .bind(id)
            .execute(&mut *conn)
            .await
            .map_err(super::write_error)?;
        touch(&mut *conn, malo_id, tenant, process_id).await?;
        append_history_snapshot(conn, malo_id, tenant).await?;
        Ok(true)
    }
}

/// Replace the whole assignment list of one Marktlokation.
async fn replace_zuordnungen(
    conn: &mut PgConnection,
    malo_id: &MaloId,
    tenant: &str,
    zuordnungen: &[LfZuordnung],
) -> Result<(), MdmError> {
    sqlx::query("DELETE FROM lf_zuordnung WHERE malo_id = $1 AND tenant = $2")
        .bind(malo_id.as_ref())
        .bind(tenant)
        .execute(&mut *conn)
        .await
        .map_err(super::write_error)?;
    for z in zuordnungen {
        sqlx::query(
            r#"INSERT INTO lf_zuordnung
               (malo_id, tenant, lf_mp_id, prozent, tranche_id, status,
                zuordnungsbeginn, zuordnungsende, process_id, updated_at)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, now())"#,
        )
        .bind(malo_id.as_ref())
        .bind(tenant)
        .bind(&z.lf_mp_id)
        .bind(z.prozent)
        .bind(z.tranche_id.as_deref())
        .bind(z.status.as_str())
        .bind(z.zuordnungsbeginn)
        .bind(z.zuordnungsende)
        .bind(z.process_id)
        .execute(&mut *conn)
        .await
        .map_err(super::write_error)?;
    }
    Ok(())
}

impl PgVersorgungsStatusRepository {
    /// Insert (version 1) or update a `VersorgungsStatus` record.
    ///
    /// `if_version` is the caller's expected current version.
    /// Pass `None` on first insert.  Returns the new version.
    ///
    /// Returns `MdmError::Conflict` when `if_version` does not match the
    /// stored version (optimistic locking violation).
    ///
    /// Every successful write appends one row to `versorgungsstatus_history`.
    pub async fn upsert(
        &self,
        rec: VersorgungsStatusRecord,
        if_version: Option<i64>,
    ) -> Result<i64, MdmError> {
        let mut tx = self.pool.begin().await.map_err(internal)?;
        let new_version = Self::upsert_tx(&mut tx, &rec, if_version).await?;
        tx.commit().await.map_err(internal)?;
        Ok(new_version)
    }

    /// Return the current `VersorgungsStatus` for a MaLo, or `None` if unknown.
    pub async fn find(
        &self,
        malo_id: &MaloId,
        tenant: &str,
    ) -> Result<Option<VersorgungsStatusRecord>, MdmError> {
        let opt = sqlx::query(mako_service::sql::dynamic(format!(
            "SELECT v.*, {ZUORDNUNGEN_JSON}, {UNMEASURED_APPLICATIONS_JSON} FROM versorgungsstatus v
             WHERE v.malo_id = $1 AND v.tenant = $2"
        )))
        .bind(malo_id.as_ref())
        .bind(tenant)
        .fetch_optional(&self.pool)
        .await
        .map_err(internal)?;

        opt.as_ref().map(map_row).transpose().map_err(internal)
    }

    /// Return the supply state as it was on the given calendar date (German local
    /// time, i.e. CET/CEST).
    ///
    /// Uses the `versorgungsstatus_history` table. Returns `None` when no
    /// history exists on or before `at`.
    ///
    /// The SQL equivalent:
    /// ```sql
    /// SELECT * FROM versorgungsstatus_history
    /// WHERE malo_id = $1 AND tenant = $2
    ///   AND (valid_from AT TIME ZONE 'Europe/Berlin')::date <= $at
    /// ORDER BY valid_from DESC LIMIT 1
    /// ```
    pub async fn find_at(
        &self,
        malo_id: &MaloId,
        tenant: &str,
        at: Date,
    ) -> Result<Option<VersorgungsStatusRecord>, MdmError> {
        // Find the most recent history entry whose `valid_from`, expressed in
        // German local time (CET/CEST via 'Europe/Berlin'), falls on or before `at`.
        let opt = sqlx::query(
            r#"SELECT *
               FROM versorgungsstatus_history
               WHERE malo_id = $1 AND tenant = $2
                 AND (valid_from AT TIME ZONE 'Europe/Berlin')::date <= $3
               ORDER BY valid_from DESC
               LIMIT 1"#,
        )
        .bind(malo_id.as_ref())
        .bind(tenant)
        .bind(at)
        .fetch_optional(&self.pool)
        .await
        .map_err(internal)?;

        opt.as_ref()
            .map(map_history_row_as_current)
            .transpose()
            .map_err(internal)
    }

    /// Return the full supply-state change history for a MaLo, newest first.
    ///
    /// Backed by the `versorgungsstatus_history` table.
    pub async fn find_history(
        &self,
        malo_id: &MaloId,
        tenant: &str,
        page: u32,
        size: u32,
    ) -> Result<PageResult<VersorgungsStatusHistoryRecord>, MdmError> {
        let size = size.min(500);
        let limit = i64::from(size);
        let offset = i64::from(page) * limit;

        let total: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM versorgungsstatus_history WHERE malo_id = $1 AND tenant = $2",
        )
        .bind(malo_id.as_ref())
        .bind(tenant)
        .fetch_one(&self.pool)
        .await
        .map_err(internal)?;

        let rows = sqlx::query(
            r#"SELECT *
               FROM versorgungsstatus_history
               WHERE malo_id = $1 AND tenant = $2
               ORDER BY valid_from DESC
               LIMIT $3 OFFSET $4"#,
        )
        .bind(malo_id.as_ref())
        .bind(tenant)
        .bind(limit)
        .bind(offset)
        .fetch_all(&self.pool)
        .await
        .map_err(internal)?;

        let items = rows
            .iter()
            .map(map_history_row)
            .collect::<Result<Vec<_>, _>>()
            .map_err(internal)?;

        Ok(PageResult {
            items,
            total: total as u64,
            page,
            size,
        })
    }

    /// Return all records for a tenant (used for bulk replay / re-projection).
    pub async fn list_by_tenant(
        &self,
        tenant: &str,
        page: u32,
        size: u32,
    ) -> Result<PageResult<VersorgungsStatusRecord>, MdmError> {
        let size = size.min(500);
        let limit = i64::from(size);
        let offset = i64::from(page) * limit;
        let total: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM versorgungsstatus WHERE tenant = $1")
                .bind(tenant)
                .fetch_one(&self.pool)
                .await
                .map_err(internal)?;

        let rows = sqlx::query(mako_service::sql::dynamic(format!(
            "SELECT v.*, {ZUORDNUNGEN_JSON}, {UNMEASURED_APPLICATIONS_JSON} FROM versorgungsstatus v
             WHERE v.tenant = $1 ORDER BY v.malo_id LIMIT $2 OFFSET $3"
        )))
        .bind(tenant)
        .bind(limit)
        .bind(offset)
        .fetch_all(&self.pool)
        .await
        .map_err(internal)?;

        let items = rows
            .iter()
            .map(map_row)
            .collect::<Result<Vec<_>, _>>()
            .map_err(internal)?;

        Ok(PageResult {
            items,
            total: total as u64,
            page,
            size,
        })
    }

    /// Record an announced incoming Lieferant (partial update).
    ///
    /// Called when a UTILMD 55001 / 55077 / 44001 (`de.mako.engine.process.initiated`,
    /// NB side) is received. Adds one [`ZuordnungsStatus::Angekuendigt`](mako_markt::repository::ZuordnungsStatus::Angekuendigt)
    /// assignment without touching `lieferstatus` or any running one.
    ///
    /// `prozent` is the share the Anmeldung registers — `Decimal::ONE_HUNDRED`
    /// for an untranchierte Marktlokation, the percentage of a Tranche
    /// for a partial assignment. `tranche_id` names the Tranche
    /// (`SG5 LOC+Z21`) when there is one.
    ///
    /// Re-announcing the same `(lf_mp_id, tranche_id, process_id)` updates that assignment
    /// in place, so an at-least-once redelivery is idempotent.
    ///
    /// Inserts a new row as `Unbeliefert` if none exists yet for this MaLo.
    /// Appends to `versorgungsstatus_history` on every successful write.
    #[expect(
        clippy::too_many_arguments,
        reason = "one assignment carries its full identity"
    )]
    pub async fn announce_lf_next(
        &self,
        malo_id: &MaloId,
        tenant: &str,
        lf_mp_id_next: &str,
        lf_next_lieferbeginn: Option<Date>,
        prozent: Decimal,
        tranche_id: Option<&str>,
        nb_mp_id: &str,
        process_id: Option<uuid::Uuid>,
    ) -> Result<(), MdmError> {
        let mut tx = self.pool.begin().await.map_err(internal)?;
        Self::announce_lf_next_tx(
            &mut tx,
            malo_id,
            tenant,
            lf_mp_id_next,
            lf_next_lieferbeginn,
            None,
            prozent,
            tranche_id,
            nb_mp_id,
            process_id,
        )
        .await?;
        tx.commit().await.map_err(internal)
    }

    /// Confirm one pending assignment in the originating process.
    pub async fn confirm_supply(
        &self,
        malo_id: &MaloId,
        tenant: &str,
        lf_mp_id: Option<&str>,
        process_id: Option<uuid::Uuid>,
    ) -> Result<(), MdmError> {
        let mut tx = self.pool.begin().await.map_err(internal)?;
        Self::confirm_supply_tx(&mut tx, malo_id, tenant, lf_mp_id, process_id, None, &[]).await?;
        tx.commit().await.map_err(internal)
    }

    /// End a running assignment, preserving every pending announcement.
    ///
    /// Called when a Lieferende (`de.mako.engine.process.completed`) is
    /// processed. Removes the running assignments named by `lf_mp_id` — or
    /// **all** of them when it is `None`, which is what an untranchierte
    /// Marktlokation's Abmeldung means — and leaves the announced ones intact
    /// so a pending supplier switch is not lost.
    ///
    /// `lieferstatus` becomes `Unbeliefert` only once no running assignment is
    /// left: on a tranchierte Marktlokation one LFA leaving does not make the
    /// Marktlokation unsupplied, and treating it as if it did would trigger a
    /// §38 EnWG Ersatzversorgung for a Marktlokation that still has suppliers.
    ///
    /// The NB is responsible for activating Ersatz/Grundversorgung (§38 EnWG)
    /// when `lieferstatus` becomes `Unbeliefert` and nothing is announced.
    /// Appends to `versorgungsstatus_history` on every successful write.
    pub async fn end_supply(
        &self,
        malo_id: &MaloId,
        tenant: &str,
        lf_mp_id: Option<&str>,
        nb_mp_id: &str,
        process_id: Option<uuid::Uuid>,
    ) -> Result<(), MdmError> {
        let mut tx = self.pool.begin().await.map_err(internal)?;
        Self::end_supply_tx(
            &mut tx, malo_id, tenant, lf_mp_id, nb_mp_id, None, process_id,
        )
        .await?;
        tx.commit().await.map_err(internal)
    }

    /// Record the start of the statutory fallback supply (§38/§36 EnWG).
    ///
    /// Called when the EoG Zuordnung completes (UTILMD 55013/44013
    /// `de.mako.engine.process.completed`): the Grundversorger becomes the supplier
    /// of record. Atomically sets
    /// - `lieferstatus = Ersatzversorgung` or `Grundversorgung`
    ///   (`eog_status` must be one of the two; any other value is an error),
    /// - the running assignment replaced by a single 100 % `gv_mp_id` one
    ///   beginning at `eog_seit`,
    /// - `eog_seit = start of the fallback supply` (anchors the §38 Abs. 4
    ///   3-month maximum for `Ersatzversorgung`),
    ///
    /// while preserving every announced assignment — a pending regular supplier
    /// switch ends the fallback supply on confirmation.
    /// Appends to `versorgungsstatus_history` on every successful write.
    #[expect(
        clippy::too_many_arguments,
        reason = "regulatory transition carries its full context"
    )]
    pub async fn begin_eog_supply(
        &self,
        malo_id: &MaloId,
        tenant: &str,
        gv_mp_id: &str,
        nb_mp_id: &str,
        eog_status: LieferStatus,
        eog_seit: Option<Date>,
        process_id: Option<uuid::Uuid>,
    ) -> Result<(), MdmError> {
        let mut tx = self.pool.begin().await.map_err(internal)?;
        Self::begin_eog_supply_tx(
            &mut tx, malo_id, tenant, gv_mp_id, nb_mp_id, eog_status, eog_seit, process_id,
        )
        .await?;
        tx.commit().await.map_err(internal)
    }

    /// Withdraw one pending assignment in the originating process.
    pub async fn clear_lf_next(
        &self,
        malo_id: &MaloId,
        tenant: &str,
        lf_mp_id: Option<&str>,
        process_id: Option<uuid::Uuid>,
    ) -> Result<(), MdmError> {
        let mut tx = self.pool.begin().await.map_err(internal)?;
        Self::clear_lf_next_tx(&mut tx, malo_id, tenant, lf_mp_id, process_id).await?;
        tx.commit().await.map_err(internal)
    }
}
