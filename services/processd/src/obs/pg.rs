//! The process read model in PostgreSQL: [`PgProcessProjectionRepository`].

use sqlx::PgPool;
use time::{Date, OffsetDateTime};
use uuid::Uuid;

use crate::obs::{
    domain::{DeadlineRisk, KpiReport, ObsQuery, ProcessProjection, ProcessState},
    error::ObsError,
};

/// Terminal `state` literals as they appear in SQL. Pinned to
/// [`ProcessState::is_terminal`] by `terminal_state_sql_matches_domain`.
pub const TERMINAL_STATE_SQL: &str = "'completed','rejected','failed','cancelled'";

/// The columns every projection read selects, in the order `row_to_projection`
/// expects them. One constant so a column added to the table cannot reach one
/// query and miss three.
const PROJECTION_COLUMNS: &str = "process_id, pid, family, workflow_name, state, malo_id, \
     partner_mp_id, mdm_role, answer_context, market_reference, eingriff, deadline_at, deadline_source, deadline_risk, started_at, \
     last_event_at, erc_code, answered_at, antwort_code, antwort_codeliste, initiator_is_affiliate, tenant";

/// The single-row read, scoped to the tenant that owns the row.
///
/// `process_id` is a UUID a caller puts in the path: without the `tenant`
/// predicate the route answers with any tenant's process to anyone the
/// deployment authenticates. The Cedar check upstream compares the *caller*
/// against the deployment's tenant and can say nothing about the row.
const GET_SQL: &str = "WHERE process_id = $1 AND tenant = $2";

/// Upsert with a terminal-state guard.
///
/// The projection is fed by an at-least-once fan-out, so events arrive
/// redelivered and out of order. Three rules keep the row honest:
///
/// - once `state` is terminal it never moves back: a redelivered
///   `aperak.accepted` after `process.completed` would otherwise flip the row to
///   `running` and put a finished process back into the overdue sweep;
/// - `pid` / `family` / `started_at` / `deadline_at` are repaired when a later
///   event carries real values and the stored row still holds the defaults a
///   non-`initiated` first event left behind (pid 0, no deadline) — otherwise
///   that process stays outside every deadline sweep and per-PID KPI forever;
/// - `deadline_source` travels with `deadline_at`, always, so a stored instant
///   can never lose the Festlegung it came from;
/// - `completed_at` is the time the terminal event carries, never the time it
///   was written, so a rebuild from the replay log reproduces the cycle time;
/// - `antwort_code` and `antwort_codeliste` move as one pair, taken from the
///   event that carries a code: a later event without one (a redelivered
///   APERAK) keeps the answer, and a code never stands beside another
///   answer's list.
const UPSERT_SQL: &str = r"INSERT INTO process_projections
      (process_id, pid, family, workflow_name, state, malo_id, partner_mp_id,
       mdm_role, deadline_at, deadline_source, deadline_risk, started_at, last_event_at,
       erc_code, antwort_code, antwort_codeliste, initiator_is_affiliate, tenant,
       eingriff, answer_context, answered_at, market_reference, completed_at, updated_at)
  VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19,$20,
          $21, $22,
          CASE WHEN $5 IN ('completed','rejected','failed','cancelled') THEN $13 ELSE NULL END,
          now())
  ON CONFLICT (process_id) DO UPDATE SET
      state                  = CASE
                                   WHEN process_projections.state IN ('completed','rejected','failed','cancelled')
                                   THEN process_projections.state
                                   WHEN EXCLUDED.state NOT IN ('completed','rejected','failed','cancelled') AND EXCLUDED.last_event_at < process_projections.last_event_at
                                   THEN process_projections.state
                                   ELSE EXCLUDED.state
                               END,
      deadline_risk          = CASE WHEN EXCLUDED.deadline_at IS NULL AND process_projections.deadline_at IS NOT NULL
                                    THEN process_projections.deadline_risk ELSE EXCLUDED.deadline_risk END,
      market_reference       = COALESCE(process_projections.market_reference, EXCLUDED.market_reference),
      answer_context         = COALESCE(NULLIF(process_projections.answer_context, 'unresolved'),
                                        EXCLUDED.answer_context),
      last_event_at          = GREATEST(EXCLUDED.last_event_at, process_projections.last_event_at),
      erc_code               = COALESCE(EXCLUDED.erc_code, process_projections.erc_code),
      answered_at            = CASE WHEN EXCLUDED.antwort_code IS NULL THEN process_projections.answered_at
                                    WHEN EXCLUDED.antwort_code = process_projections.antwort_code
                                     AND EXCLUDED.antwort_codeliste IS NOT DISTINCT FROM process_projections.antwort_codeliste
                                    THEN LEAST(EXCLUDED.answered_at, process_projections.answered_at)
                                    ELSE EXCLUDED.answered_at END,
      antwort_code           = CASE WHEN EXCLUDED.antwort_code IS NOT NULL
                                    THEN EXCLUDED.antwort_code
                                    ELSE process_projections.antwort_code END,
      antwort_codeliste      = CASE WHEN EXCLUDED.antwort_code IS NOT NULL
                                    THEN EXCLUDED.antwort_codeliste
                                    ELSE process_projections.antwort_codeliste END,
      malo_id                = COALESCE(EXCLUDED.malo_id, process_projections.malo_id),
      partner_mp_id          = CASE WHEN NULLIF(process_projections.answer_context, 'unresolved') IS NOT NULL
                                    THEN COALESCE(process_projections.partner_mp_id, EXCLUDED.partner_mp_id)
                                    ELSE COALESCE(EXCLUDED.partner_mp_id, process_projections.partner_mp_id) END,
      mdm_role               = CASE WHEN NULLIF(process_projections.answer_context, 'unresolved') IS NOT NULL
                                    THEN process_projections.mdm_role
                                    ELSE COALESCE(EXCLUDED.mdm_role, process_projections.mdm_role) END,
      -- The most human actor wins and is never lowered (EINGRIFF_RANG order).
      eingriff               = CASE
                                   WHEN array_position(ARRAY['system','freigabe','freigabe-geaendert','person'], EXCLUDED.eingriff)
                                        > COALESCE(array_position(ARRAY['system','freigabe','freigabe-geaendert','person'], process_projections.eingriff), 0)
                                   THEN EXCLUDED.eingriff
                                   ELSE process_projections.eingriff
                               END,
      initiator_is_affiliate = EXCLUDED.initiator_is_affiliate OR process_projections.initiator_is_affiliate,
      workflow_name  = CASE WHEN EXCLUDED.workflow_name <> ''
                            THEN EXCLUDED.workflow_name
                            ELSE process_projections.workflow_name END,
      -- Repair the columns a non-initiated first event could not fill.
      pid            = CASE WHEN process_projections.pid = 0 THEN EXCLUDED.pid
                            ELSE process_projections.pid END,
      family         = CASE WHEN process_projections.family IN ('', 'unknown')
                            THEN EXCLUDED.family
                            ELSE process_projections.family END,
      started_at     = LEAST(EXCLUDED.started_at, process_projections.started_at),
      deadline_at    = COALESCE(process_projections.deadline_at, EXCLUDED.deadline_at),
      -- The citation follows whichever instant survived, never the other one.
      deadline_source = CASE WHEN process_projections.deadline_at IS NULL
                             THEN EXCLUDED.deadline_source
                             ELSE process_projections.deadline_source END,
      -- The terminal event's own time, set once and never overwritten: a
      -- replay of the event log then reproduces it, which now() would not.
      completed_at   = CASE
                           WHEN EXCLUDED.state IN ('completed','rejected','failed','cancelled')
                                AND process_projections.completed_at IS NULL
                           THEN EXCLUDED.last_event_at
                           ELSE process_projections.completed_at
                       END,
      updated_at     = now()
  WHERE process_projections.tenant = EXCLUDED.tenant
    AND (process_projections.market_reference IS NULL OR EXCLUDED.market_reference IS NULL
         OR process_projections.market_reference = EXCLUDED.market_reference)
    AND (NULLIF(process_projections.answer_context, 'unresolved') IS NULL
         OR NULLIF(EXCLUDED.answer_context, 'unresolved') IS NULL
         OR process_projections.answer_context = EXCLUDED.answer_context)";

/// KPIs for one PID over a calendar period, bucketed by `started_at`.
///
/// **Two measures of the Antwortfrist.** `total_antwortfrist_abgelaufen` counts
/// rows whose workflow reported the lapse; `total_frist_breached` counts rows
/// whose answer — or, where none is recorded, whose end — came after
/// `deadline_at`. A process that owes more than the answer (the NB still carries
/// out a confirmed Sperrauftrag) is not late for running on. Neither counts an
/// APERAK delivery window, which never reaches this read model.
const KPI_SQL: &str = r"SELECT
      COUNT(*)                                            AS total_initiated,
      COUNT(*) FILTER (WHERE state = 'completed')         AS total_completed,
      COUNT(*) FILTER (WHERE state = 'rejected')          AS total_rejected,
      COUNT(*) FILTER (WHERE state = 'failed')            AS total_failed,
      COUNT(*) FILTER (WHERE state = 'cancelled')         AS total_cancelled,
      COUNT(*) FILTER (WHERE state = 'antwortfrist_abgelaufen')    AS total_antwortfrist_abgelaufen,
      COUNT(*) FILTER (WHERE deadline_at IS NOT NULL)     AS total_with_frist,
      COUNT(*) FILTER (
          WHERE deadline_at IS NOT NULL
            AND deadline_at < COALESCE(answered_at, completed_at, now())
      )                                                   AS total_frist_breached,
      AVG(EXTRACT(EPOCH FROM (completed_at - started_at)) / 3600.0)
          FILTER (WHERE completed_at IS NOT NULL)         AS avg_cycle_time_hours,
      PERCENTILE_CONT(0.95) WITHIN GROUP (
          ORDER BY EXTRACT(EPOCH FROM (completed_at - started_at)) / 3600.0
      ) FILTER (WHERE completed_at IS NOT NULL)           AS p95_cycle_time_hours
  FROM process_projections
  WHERE pid = $1
    AND (started_at AT TIME ZONE 'Europe/Berlin')::date >= $2
    AND (started_at AT TIME ZONE 'Europe/Berlin')::date <= $3
    AND tenant = $4";

/// Ended processes of one PID by their most human actor, bucketed by the
/// Berlin day the process **ended** — not by `started_at`: the share is about
/// how processes were finished, and an open one has no class yet.
const EINGRIFF_SQL: &str = r"SELECT
      COUNT(*) FILTER (WHERE eingriff = 'system')             AS ohne_eingriff,
      COUNT(*) FILTER (WHERE eingriff = 'freigabe')           AS freigabe_unveraendert,
      COUNT(*) FILTER (WHERE eingriff = 'freigabe-geaendert') AS freigabe_geaendert,
      COUNT(*) FILTER (WHERE eingriff = 'person')             AS person
  FROM process_projections
  WHERE pid = $1
    AND state IN ('completed','rejected','failed','cancelled')
    AND completed_at IS NOT NULL
    AND (completed_at AT TIME ZONE 'Europe/Berlin')::date >= $2
    AND (completed_at AT TIME ZONE 'Europe/Berlin')::date <= $3
    AND tenant = $4";

/// Per-PID parity counts for one **calendar year**, bucketed by `started_at`.
///
/// **The bucket is `started_at`, not `updated_at`.** Grouping by `updated_at`
/// moved rows between report years as later events touched them, so re-running
/// last year's filing produced different numbers — the one property an annual
/// regulatory filing must not have. A process that started on 30 December and
/// completed in January belongs to the year it started, in every re-run.
///
/// The `state` literals are the ones `ProcessState::as_str` writes — lowercase.
/// They were `'Completed'` / `'Rejected'` here, which matches nothing, so every
/// PID reported perfect parity and unequal treatment was invisible in the
/// artefact the filing rests on. `report_state_literals_match_projection` pins
/// them.
const GLEICHBEHANDLUNG_SQL: &str = r"SELECT
      pid::int,
      initiator_is_affiliate,
      COUNT(*)                                      AS total,
      COUNT(*) FILTER (WHERE state = 'completed')   AS completed,
      COUNT(*) FILTER (WHERE state = 'rejected')    AS rejected,
      COUNT(*) FILTER (
          WHERE deadline_at IS NOT NULL
            AND deadline_at < COALESCE(answered_at, completed_at, now())
      )                                             AS frist_breached
  FROM process_projections
  WHERE EXTRACT(YEAR FROM started_at AT TIME ZONE 'Europe/Berlin')::int = $1
    AND tenant = $2
  GROUP BY pid, initiator_is_affiliate
  ORDER BY pid, initiator_is_affiliate";

/// The answer of [`PgProcessProjectionRepository::count_open_processes`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenCount {
    /// Open processes the filter keeps.
    pub offen: i64,
    /// Of those, the ones whose Frist falls in the window.
    pub faellig: i64,
    /// The earliest such Frist.
    pub frueheste: Option<OffsetDateTime>,
}

/// Where a page of [`PgProcessProjectionRepository::open_processes`] ends: the
/// last row's Frist (`None` sorts last) and its id as the tiebreak.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenCursor {
    pub frist: Option<OffsetDateTime>,
    pub process_id: Uuid,
}

/// The store of [`ProcessProjection`] rows.
#[derive(Clone, Debug)]
pub struct PgProcessProjectionRepository {
    pool: PgPool,
}

impl PgProcessProjectionRepository {
    #[must_use]
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// Return a reference to the underlying pool (used by readiness probe).
    #[must_use]
    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// Per-PID, per-side counts for the § 7a Abs. 5 EnWG Gleichbehandlungsbericht
    /// of calendar `year`: `(pid, initiator_is_affiliate, total, completed,
    /// rejected, frist_breached)`.
    ///
    /// # Errors
    ///
    /// [`ObsError::Internal`] when `tenant` is empty, [`ObsError::Database`] on
    /// a read failure.
    pub async fn gleichbehandlung_counts(
        &self,
        year: i32,
        tenant: &str,
    ) -> Result<Vec<(i32, bool, i64, i64, i64, i64)>, ObsError> {
        sqlx::query_as::<_, (i32, bool, i64, i64, i64, i64)>(GLEICHBEHANDLUNG_SQL)
            .bind(year)
            .bind(require_tenant(tenant)?)
            .fetch_all(&self.pool)
            .await
            .map_err(|e| ObsError::Database(e.to_string()))
    }

    /// Read one projection, scoped to the tenant that owns it.
    ///
    /// `tenant` is a predicate, not a label: a process ID is a UUID a caller can
    /// hold without being entitled to the row behind it.
    ///
    /// # Errors
    ///
    /// [`ObsError::Internal`] when `tenant` is empty, [`ObsError::Database`] on
    /// a read failure.
    pub async fn get(
        &self,
        process_id: Uuid,
        tenant: &str,
    ) -> Result<Option<ProcessProjection>, ObsError> {
        let row = sqlx::query(mako_service::sql::dynamic(format!(
            "SELECT {PROJECTION_COLUMNS} FROM process_projections {GET_SQL}"
        )))
        .bind(process_id)
        .bind(require_tenant(tenant)?)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| ObsError::Database(e.to_string()))?;

        row.map(|r| row_to_projection(&r)).transpose()
    }

    /// Upsert one projection. Re-applying the same event is safe; the rules a
    /// late or repeated event follows are `UPSERT_SQL`'s.
    ///
    /// # Errors
    ///
    /// [`ObsError`] when the PID is out of range or the write fails.
    pub async fn upsert(&self, p: &ProcessProjection) -> Result<(), ObsError> {
        let result = sqlx::query(UPSERT_SQL)
            .bind(p.process_id)
            .bind(super::domain::database_pid(p.pid)?)
            .bind(&p.family)
            .bind(&p.workflow_name)
            .bind(p.state.as_str())
            .bind(&p.malo_id)
            .bind(&p.partner_mp_id)
            .bind(&p.mdm_role)
            .bind(p.deadline_at)
            .bind(&p.deadline_source)
            .bind(p.deadline_risk.as_str())
            .bind(p.started_at)
            .bind(p.last_event_at)
            .bind(&p.erc_code)
            .bind(&p.antwort_code)
            .bind(&p.antwort_codeliste)
            .bind(p.initiator_is_affiliate)
            .bind(&p.tenant)
            .bind(
                p.eingriff
                    .map(mako_engine::envelope::Eingriffsklasse::as_str),
            )
            .bind(p.answer_context)
            .bind(p.answered_at)
            .bind(p.market_reference.as_ref().map(sqlx::types::Json))
            .execute(&self.pool)
            .await
            .map_err(|e| ObsError::Database(e.to_string()))?;
        if result.rows_affected() == 0 {
            return Err(ObsError::ConflictingProjection(p.process_id));
        }
        Ok(())
    }

    /// The projections matching the given filters, newest event first.
    ///
    /// # Errors
    ///
    /// [`ObsError`] when the read fails or `tenant` is empty.
    pub async fn query(&self, q: &ObsQuery) -> Result<Vec<ProcessProjection>, ObsError> {
        q.validate()?;
        let tenant = require_tenant(q.tenant.as_deref().unwrap_or_default())?;
        let rows = sqlx::query(mako_service::sql::dynamic(format!(
            "SELECT {PROJECTION_COLUMNS}
              FROM process_projections
              WHERE ($1::text IS NULL OR state = $1)
                AND ($2::int  IS NULL OR pid   = $2)
                AND ($3::text IS NULL OR partner_mp_id = $3)
                AND ($4::text IS NULL OR mdm_role = $4)
                AND ($5::timestamptz IS NULL OR started_at >= $5)
                AND tenant = $6
                AND ($7::text IS NULL OR family = $7)
                AND ($9::text IS NULL OR (market_reference IS NOT NULL AND market_reference->>'document' = $9))
                AND ($10::text IS NULL OR market_reference->>'transaction' = $10)
                AND ($11::text IS NULL OR answer_context = $11)
              ORDER BY last_event_at DESC, process_id
              LIMIT $8"
        )))
        .bind(q.state.map(ProcessState::as_str))
        .bind(q.pid.map(super::domain::database_pid).transpose()?)
        .bind(&q.partner_mp_id)
        .bind(&q.mdm_role)
        .bind(q.since)
        .bind(tenant)
        .bind(&q.family)
        .bind(i64::from(q.limit))
        .bind(&q.document)
        .bind(&q.transaction)
        .bind(q.answer_context)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| ObsError::Database(e.to_string()))?;

        rows.into_iter()
            .map(|row| row_to_projection(&row))
            .collect::<Result<Vec<_>, _>>()
    }

    /// KPIs for one PID over a calendar period, bucketed by `started_at`.
    ///
    /// **Two measures of the Antwortfrist.** `total_antwortfrist_abgelaufen`
    /// counts rows whose workflow reported the lapse; `total_frist_breached`
    /// counts rows that passed `deadline_at` — closed after it, or still open
    /// past it.
    ///
    /// `total_with_frist` is reported beside the rate because it is the
    /// interesting figure: a bucket where few PIDs carry a published window is
    /// mostly *unmeasured*, which a compliance rate near 1.0 would hide.
    ///
    /// # Errors
    ///
    /// [`ObsError`] when the read fails or `tenant` is empty.
    pub async fn kpi_report(
        &self,
        pid: u32,
        from: Date,
        to: Date,
        tenant: &str,
    ) -> Result<KpiReport, ObsError> {
        let row = sqlx::query(KPI_SQL)
            .bind(super::domain::database_pid(pid)?)
            .bind(from)
            .bind(to)
            .bind(require_tenant(tenant)?)
            .fetch_one(&self.pool)
            .await
            .map_err(|e| ObsError::Database(e.to_string()))?;

        use sqlx::Row;
        let count = |name: &str| -> i64 { row.try_get(name).unwrap_or(0) };
        let total = count("total_initiated");
        if total == 0 {
            return Err(ObsError::NoKpiData {
                pid,
                from: from.to_string(),
                to: to.to_string(),
            });
        }
        let with_frist = count("total_with_frist");
        let breached = count("total_frist_breached");
        let eingriff_row = sqlx::query(EINGRIFF_SQL)
            .bind(super::domain::database_pid(pid)?)
            .bind(from)
            .bind(to)
            .bind(require_tenant(tenant)?)
            .fetch_one(&self.pool)
            .await
            .map_err(|e| ObsError::Database(e.to_string()))?;
        let klasse = |name: &str| -> u64 {
            eingriff_row
                .try_get::<i64, _>(name)
                .unwrap_or(0)
                .unsigned_abs()
        };
        let eingriff = crate::obs::domain::EingriffReport::from_counts(
            klasse("ohne_eingriff"),
            klasse("freigabe_unveraendert"),
            klasse("freigabe_geaendert"),
            klasse("person"),
        );

        Ok(KpiReport {
            pid,
            period_from: from,
            period_to: to,
            total_initiated: total.unsigned_abs(),
            total_completed: count("total_completed").unsigned_abs(),
            total_rejected: count("total_rejected").unsigned_abs(),
            total_failed: count("total_failed").unsigned_abs(),
            total_cancelled: count("total_cancelled").unsigned_abs(),
            total_antwortfrist_abgelaufen: count("total_antwortfrist_abgelaufen").unsigned_abs(),
            total_frist_breached: breached.unsigned_abs(),
            total_with_frist: with_frist.unsigned_abs(),
            // No published window in the bucket means no rate — not 100 %.
            frist_compliance_rate: (with_frist > 0)
                .then(|| 1.0 - (breached as f64 / with_frist as f64)),
            // NULL until something in the bucket closes. Carried as `None`, so
            // no surface has to patch a placeholder 0.0 back to null — and none
            // can forget to.
            avg_cycle_time_hours: row.try_get("avg_cycle_time_hours").unwrap_or(None),
            p95_cycle_time_hours: row.try_get("p95_cycle_time_hours").unwrap_or(None),
            eingriff,
        })
    }

    /// All non-terminal processes of the tenant whose `deadline_at` is in the past.
    ///
    /// # Errors
    ///
    /// [`ObsError`] when the read fails or `tenant` is empty.
    pub async fn overdue_processes(
        &self,
        now: OffsetDateTime,
        tenant: &str,
    ) -> Result<Vec<ProcessProjection>, ObsError> {
        let rows = sqlx::query(mako_service::sql::dynamic(format!(
            "SELECT {PROJECTION_COLUMNS}
              FROM process_projections
              WHERE state NOT IN ({TERMINAL_STATE_SQL})
                AND answered_at IS NULL
                AND deadline_at IS NOT NULL
                AND deadline_at < $1
                AND tenant = $2
              ORDER BY deadline_at ASC
              LIMIT $3"
        )))
        .bind(now)
        .bind(require_tenant(tenant)?)
        .bind(OVERDUE_LIMIT)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| ObsError::Database(e.to_string()))?;

        rows.into_iter()
            .map(|row| row_to_projection(&row))
            .collect::<Result<Vec<_>, _>>()
    }

    /// One page of the tenant's open processes with one of `pids` (any when
    /// empty) on one of `malos` (any when empty), the earliest Frist first and
    /// those without one last, strictly after `after` — a keyset page, so a page
    /// costs the same at any depth and a process closing between two pages
    /// shifts none.
    ///
    /// # Errors
    ///
    /// [`ObsError`] when the read fails or `tenant` is empty.
    pub async fn open_processes(
        &self,
        tenant: &str,
        pids: &[u32],
        malos: &[String],
        after: Option<&OpenCursor>,
        limit: i64,
    ) -> Result<Vec<ProcessProjection>, ObsError> {
        let pids: Vec<i32> = pids
            .iter()
            .copied()
            .map(super::domain::database_pid)
            .collect::<Result<_, _>>()?;
        // Every stored Frist is a finite instant. Start before it on the first
        // page, and place an undated cursor after every finite Frist. Keeping
        // both cases on the bound side lets a generic plan seek into the index.
        let rows = sqlx::query(mako_service::sql::dynamic(format!(
            "SELECT {PROJECTION_COLUMNS}
              FROM process_projections
              WHERE tenant = $1
                AND state NOT IN ({TERMINAL_STATE_SQL})
                AND (cardinality($2::int[]) = 0 OR pid = ANY($2))
                AND (cardinality($6::text[]) = 0 OR malo_id = ANY($6))
                AND ({FRIST_ORDER}, process_id) >
                    (COALESCE($3::timestamptz, CASE WHEN $4::uuid IS NULL
                         THEN '-infinity'::timestamptz ELSE 'infinity'::timestamptz END), $4::uuid)
              ORDER BY {FRIST_ORDER}, process_id
              LIMIT $5"
        )))
        .bind(require_tenant(tenant)?)
        .bind(&pids)
        .bind(after.and_then(|cursor| cursor.frist))
        .bind(after.map(|cursor| cursor.process_id))
        .bind(limit)
        .bind(malos)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| ObsError::Database(e.to_string()))?;

        rows.into_iter()
            .map(|row| row_to_projection(&row))
            .collect::<Result<Vec<_>, _>>()
    }
    /// What [`Self::open_processes`]'s filter covers in total, and how many of
    /// those Fristen fall in `[von, bis)`.
    ///
    /// # Errors
    ///
    /// [`ObsError`] when the read fails or `tenant` is empty.
    pub async fn count_open_processes(
        &self,
        tenant: &str,
        pids: &[u32],
        malos: &[String],
        von: OffsetDateTime,
        bis: OffsetDateTime,
    ) -> Result<OpenCount, ObsError> {
        use sqlx::Row;
        let pids: Vec<i32> = pids
            .iter()
            .copied()
            .map(super::domain::database_pid)
            .collect::<Result<_, _>>()?;
        let row = sqlx::query(mako_service::sql::dynamic(format!(
            "SELECT count(*) AS offen,
                    count(*) FILTER (WHERE deadline_at >= $4 AND deadline_at < $5) AS faellig,
                    min(deadline_at) FILTER (WHERE deadline_at >= $4 AND deadline_at < $5)
                        AS frueheste
              FROM process_projections
              WHERE tenant = $1
                AND state NOT IN ({TERMINAL_STATE_SQL})
                AND (cardinality($2::int[]) = 0 OR pid = ANY($2))
                AND (cardinality($3::text[]) = 0 OR malo_id = ANY($3))"
        )))
        .bind(require_tenant(tenant)?)
        .bind(&pids)
        .bind(malos)
        .bind(von)
        .bind(bis)
        .fetch_one(&self.pool)
        .await
        .map_err(|e| ObsError::Database(e.to_string()))?;
        let get = |e: sqlx::Error| ObsError::Database(e.to_string());
        Ok(OpenCount {
            offen: row.try_get("offen").map_err(get)?,
            faellig: row.try_get("faellig").map_err(get)?,
            frueheste: row.try_get("frueheste").map_err(get)?,
        })
    }
}

/// The Frist an open process sorts by: none sorts after every instant.
const FRIST_ORDER: &str = "COALESCE(deadline_at, 'infinity'::timestamptz)";

/// Cap on rows one overdue query returns.
///
/// Bounded so a backlog cannot return a million rows into an agent's context or
/// an operator's browser. Callers that need to know whether the cap bit compare
/// the length against this.
pub const OVERDUE_LIMIT: i64 = 500;

/// The tenant every read is scoped by, or a refusal.
///
/// An empty tenant is not "all tenants": it is a deployment that failed to say
/// whose data it serves, and answering it with the whole table is the failure
/// the predicate exists to prevent.
fn require_tenant(tenant: &str) -> Result<&str, ObsError> {
    if tenant.is_empty() {
        return Err(ObsError::Internal(
            "a projection read without a tenant is refused".to_owned(),
        ));
    }
    Ok(tenant)
}

// ── Row mapping ───────────────────────────────────────────────────────────────

fn row_to_projection(row: &sqlx::postgres::PgRow) -> Result<ProcessProjection, ObsError> {
    use sqlx::Row;
    let db = |e: sqlx::Error| ObsError::Database(e.to_string());
    Ok(ProcessProjection {
        process_id: row.try_get("process_id").map_err(db)?,
        pid: row.try_get::<i32, _>("pid").map_err(db)?.unsigned_abs(),
        family: row.try_get("family").map_err(db)?,
        workflow_name: row.try_get("workflow_name").map_err(db)?,
        // An unrecognised literal is not silently `initiated`: that would report
        // a finished process as running. It is a read failure.
        state: ProcessState::from_str_exact(row.try_get::<&str, _>("state").map_err(db)?)
            .ok_or_else(|| {
                ObsError::Database("stored process state is not a known literal".to_owned())
            })?,
        malo_id: row.try_get("malo_id").map_err(db)?,
        partner_mp_id: row.try_get("partner_mp_id").map_err(db)?,
        mdm_role: row.try_get("mdm_role").map_err(db)?,
        answer_context: row.try_get("answer_context").map_err(db)?,
        market_reference: row.try_get::<Option<sqlx::types::Json<mako_service::market_reference::MarketReference>>,_>("market_reference").map_err(db)?.map(|j|j.0),
        // A literal no class spells is a read failure, never `system`.
        eingriff: match row.try_get::<Option<&str>, _>("eingriff").map_err(db)? {
            None => None,
            Some(s) => Some(
                mako_engine::envelope::Eingriffsklasse::parse(s).ok_or_else(|| {
                    ObsError::Database("stored eingriff is not a known class".to_owned())
                })?,
            ),
        },
        deadline_at: row.try_get("deadline_at").map_err(db)?,
        deadline_source: row.try_get("deadline_source").map_err(db)?,
        deadline_risk: DeadlineRisk::from_str_or_unknown(
            row.try_get::<&str, _>("deadline_risk").map_err(db)?,
        ),
        started_at: row.try_get("started_at").map_err(db)?,
        last_event_at: row.try_get("last_event_at").map_err(db)?,
        erc_code: row.try_get("erc_code").map_err(db)?,
        answered_at: row.try_get("answered_at").map_err(db)?,
        antwort_code: row.try_get("antwort_code").map_err(db)?,
        antwort_codeliste: row.try_get("antwort_codeliste").map_err(db)?,
        initiator_is_affiliate: row.try_get("initiator_is_affiliate").unwrap_or(false),
        tenant: row.try_get("tenant").map_err(db)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The Gleichbehandlungsbericht must count the states the projection
    /// actually writes. Casing drift here is silent: every PID reports
    /// completed=0/rejected=0 and therefore perfect parity — in the artefact
    /// the § 7a Abs. 5 filing rests on.
    #[test]
    fn report_state_literals_match_projection() {
        for s in [ProcessState::Completed, ProcessState::Rejected] {
            assert!(
                GLEICHBEHANDLUNG_SQL.contains(&format!("state = '{}'", s.as_str())),
                "the report does not filter on the stored literal for {s:?}"
            );
        }
        assert!(
            !GLEICHBEHANDLUNG_SQL.contains("'Completed'")
                && !GLEICHBEHANDLUNG_SQL.contains("'Rejected'"),
            "the report still carries the PascalCase literals"
        );
    }

    /// An annual filing must reproduce when re-run: a report bucketed by
    /// `updated_at` moves rows between report years every time a later event
    /// touches them. Which Berlin year `started_at` falls in is pinned against
    /// PostgreSQL in `tests/it/worker_integration.rs`.
    #[test]
    fn the_report_year_is_not_read_off_updated_at() {
        assert!(
            !GLEICHBEHANDLUNG_SQL.contains("updated_at"),
            "a filing bucketed on updated_at does not reproduce"
        );
    }

    /// The SQL literals and `ProcessState::is_terminal` must name the same set,
    /// or the upsert guard lets a redelivered event reopen a finished process.
    #[test]
    fn terminal_state_sql_matches_domain() {
        for s in ProcessState::ALL {
            let literal = format!("'{}'", s.as_str());
            assert_eq!(
                TERMINAL_STATE_SQL.contains(&literal),
                s.is_terminal(),
                "{literal} membership in TERMINAL_STATE_SQL disagrees with is_terminal()"
            );
            assert_eq!(
                UPSERT_SQL.contains(&literal),
                s.is_terminal(),
                "{literal} membership in the upsert guard disagrees with is_terminal()"
            );
        }
    }

    /// The KPI query must count the literals the projection actually writes.
    ///
    /// Casing or spelling drift here is silent: a filter on a literal nothing
    /// stores reports zero, which reads as "this never happens".
    #[test]
    fn the_kpi_query_counts_stored_literals() {
        for s in [
            ProcessState::Completed,
            ProcessState::Rejected,
            ProcessState::Failed,
            ProcessState::Cancelled,
            ProcessState::AntwortfristAbgelaufen,
        ] {
            let filter = format!("state = '{}'", s.as_str());
            assert!(
                KPI_SQL.contains(&filter),
                "the KPI report does not count {s:?} under its stored literal"
            );
        }
    }

    /// The KPI bucket is keyed on `started_at`, never `updated_at`.
    ///
    /// A report grouped by `updated_at` moves rows between periods as later
    /// events touch them, so re-running a closed period yields different
    /// numbers — which is the one property a regulatory filing must not have.
    #[test]
    fn the_kpi_bucket_is_keyed_on_started_at() {
        assert!(KPI_SQL.contains("(started_at AT TIME ZONE 'Europe/Berlin')::date >="));
        assert!(
            !KPI_SQL.contains("updated_at"),
            "the KPI bucket must not depend on when a row was last touched"
        );
    }

    /// The workflow's report and the projection's measure stay two columns.
    #[test]
    fn the_kpi_report_keeps_the_reported_lapse_beside_the_measured_breach() {
        assert!(
            KPI_SQL.contains("AS total_antwortfrist_abgelaufen"),
            "the lapse the workflow reported"
        );
        assert!(
            KPI_SQL.contains("AS total_frist_breached") && KPI_SQL.contains("deadline_at <"),
            "the business Antwortfrist, measured against deadline_at"
        );
    }

    /// Every projection read must select every column `row_to_projection`
    /// looks up, or a query added later fails at runtime on a missing column.
    #[test]
    fn the_projection_column_list_covers_every_mapped_field() {
        for column in [
            "process_id",
            "pid",
            "family",
            "workflow_name",
            "state",
            "malo_id",
            "partner_mp_id",
            "mdm_role",
            "answer_context",
            "market_reference",
            "deadline_at",
            "deadline_source",
            "deadline_risk",
            "started_at",
            "last_event_at",
            "erc_code",
            "answered_at",
            "antwort_code",
            "antwort_codeliste",
            "initiator_is_affiliate",
            "tenant",
        ] {
            assert!(
                PROJECTION_COLUMNS.contains(column),
                "`{column}` is mapped but not selected"
            );
        }
    }

    /// A stored instant may never lose its Fundstelle.
    #[test]
    fn the_upsert_carries_the_deadline_source_with_the_deadline() {
        assert!(UPSERT_SQL.contains("deadline_source"));
    }

    /// Every read is scoped by the tenant that owns the row.
    ///
    /// `process_id` and `pid` are caller-supplied; without the predicate the
    /// route hands one tenant's process to another's caller, and the Cedar
    /// check upstream cannot see it because it compares the caller against the
    /// deployment, not against the row.
    #[test]
    fn every_projection_read_is_tenant_scoped() {
        assert!(
            GET_SQL.contains("tenant = $2"),
            "the single-row read must carry the tenant predicate: {GET_SQL}"
        );
        assert!(
            KPI_SQL.contains("AND tenant = $4"),
            "the KPI report must be scoped to one tenant"
        );
        for sql in [GET_SQL, KPI_SQL] {
            assert!(
                !sql.contains("IS NULL OR tenant"),
                "an absent tenant must not widen a read to every tenant: {sql}"
            );
        }
    }

    /// The same predicate, over every statement the projection store sends.
    ///
    /// Holding the two constants above proves only the reads that happen to be
    /// named here. The widening shape is one line and can be written into any
    /// query in the service — including a background sweep, which runs on a
    /// timer with no caller to notice.
    #[test]
    fn no_projection_statement_widens_on_an_absent_tenant() {
        const SOURCES: &[(&str, &str)] = &[
            ("obs/pg.rs", include_str!("pg.rs")),
            ("obs/worker.rs", include_str!("worker.rs")),
            ("obs/rest.rs", include_str!("rest.rs")),
            ("obs/project.rs", include_str!("project.rs")),
            ("obs/rebuild.rs", include_str!("rebuild.rs")),
            ("obs/mcp.rs", include_str!("mcp.rs")),
        ];
        for (name, src) in SOURCES {
            for (i, line) in src.lines().enumerate() {
                // A line that *tests* for the shape is not the shape. Both
                // guards in this module name the marker in a `contains(…)`
                // predicate, and matching those would make this fail on itself.
                if line.contains("contains(") {
                    continue;
                }
                assert!(
                    !line.contains("IS NULL OR tenant"),
                    "{name}:{} widens to every tenant when the tenant is absent: {}",
                    i + 1,
                    line.trim()
                );
            }
        }
    }

    /// A pool that is never connected: these calls are refused before any
    /// statement is sent, so the assertion is about the guard and not about a
    /// database being reachable.
    fn unconnected() -> PgProcessProjectionRepository {
        PgProcessProjectionRepository::new(
            sqlx::postgres::PgPoolOptions::new()
                .connect_lazy("postgres://processd:processd@127.0.0.1:1/processd")
                .expect("a lazy pool needs no server"),
        )
    }

    /// An empty tenant is a deployment that failed to say whose data it serves.
    /// Every read refuses it rather than answering with the whole table.
    #[tokio::test]
    async fn a_read_without_a_tenant_is_refused() {
        let repo = unconnected();
        let id = Uuid::new_v4();

        assert!(matches!(repo.get(id, "").await, Err(ObsError::Internal(_))));
        assert!(matches!(
            repo.query(&ObsQuery::default()).await,
            Err(ObsError::Internal(_))
        ));
        assert!(matches!(
            repo.kpi_report(55001, Date::MIN, Date::MAX, "").await,
            Err(ObsError::Internal(_))
        ));
        assert!(matches!(
            repo.overdue_processes(OffsetDateTime::now_utc(), "").await,
            Err(ObsError::Internal(_))
        ));
    }
}
