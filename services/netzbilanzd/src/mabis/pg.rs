//! PostgreSQL persistence for the MaBiS submission runs.

use mako_mabis::{BilanzierungsgebietId, BilanzkreisId, MaloZeitreihentyp, SzrKombination};
use rust_decimal::Decimal;
use sqlx::{PgConnection, PgPool};
use time::{Date, OffsetDateTime};
use uuid::Uuid;

/// Record returned from DB for a submission run.
#[derive(Debug, sqlx::FromRow)]
pub struct SubmissionRunRow {
    pub id: Uuid,
    pub period_from: Date,
    pub period_to: Date,
    /// Ascending version within the period, shared by the run's series.
    pub version: OffsetDateTime,
    /// `BKA` or `KBKA`.
    pub abrechnungslauf: String,
    /// `ERSTAUFSCHLAG` or `CLEARING`.
    pub phase: String,
    /// The run this one corrects, if any.
    pub corrects_run_id: Option<Uuid>,
    /// The series of `corrects_run_id` this run files again; set exactly when
    /// that is.
    pub corrects_series: Option<Vec<Uuid>>,
    pub sender_mp_id: String,
    pub receiver_mp_id: String,
    pub malo_count: i32,
    /// MaLos left out because the ÜNB aggregates them.
    pub uenb_malo_count: i32,
    /// MaLos left out because their Aggregationsverantwortung rests.
    pub ruhend_malo_count: i32,
    /// MaLos left out because they lie in another Netzbetreiber's grid.
    pub fremdnetz_malo_count: i32,
    /// Quarter-hours filed as zero for want of a true value or Ersatzwert.
    pub nullwert_count: i32,
    pub interval_count: i32,
    pub total_kwh: Option<String>,
    pub has_substituted: bool,
    pub status: String,
    pub triggered_at: OffsetDateTime,
    pub submitted_at: Option<OffsetDateTime>,
    pub acked_at: Option<OffsetDateTime>,
    pub message_ref: Option<String>,
    pub process_id: Option<Uuid>,
    pub error_msg: Option<String>,
    pub attempt_count: i32,
    pub tenant: String,
}

/// Parameters for creating a new submission run.
pub struct InsertRunParams<'a> {
    pub period_from: Date,
    pub period_to: Date,
    /// Ascending version (Kap. 3.8.2), truncated to whole seconds by the caller so
    /// that it survives the second-precision wire format unchanged.
    pub version: OffsetDateTime,
    /// Which settlement run the submission belongs to.
    pub abrechnungslauf: Abrechnungslauf,
    /// Phase the submission is made in, which decides the Datenstatus the BIKO
    /// will assign.
    pub phase: SubmissionPhase,
    /// The run being corrected and its series that are filed again.
    pub corrects: Option<(Uuid, &'a [Uuid])>,
    pub sender_mp_id: &'a str,
    pub receiver_mp_id: &'a str,
    pub tenant: &'a str,
}

/// Settlement run a submission belongs to (BK6-24-174 Anlage 3 Kap. 3.10).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Abrechnungslauf {
    /// Ordinary Bilanzkreisabrechnung.
    Bka,
    /// Korrekturbilanzkreisabrechnung, which runs after the BKA closes.
    Kbka,
}

impl Abrechnungslauf {
    /// Wire/DB spelling.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Bka => "BKA",
            Self::Kbka => "KBKA",
        }
    }
}

/// Phase of the settlement calendar a submission falls in (Kap. 3.10, Tabelle 2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubmissionPhase {
    /// Erstaufschlag — a new version is assigned `Abrechnungsdaten` directly.
    Erstaufschlag,
    /// Clearingphase — a new version is `Prüfdaten` until a positive
    /// Prüfmitteilung promotes it.
    Clearing,
}

impl SubmissionPhase {
    /// Wire/DB spelling.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Erstaufschlag => "ERSTAUFSCHLAG",
            Self::Clearing => "CLEARING",
        }
    }
}

/// Create a new submission run in `pending` status.
///
/// # Errors
///
/// Propagates database errors.
pub async fn insert_run(pool: &PgPool, p: InsertRunParams<'_>) -> Result<Uuid, sqlx::Error> {
    // `version` is supplied rather than defaulted, because it must be truncated
    // to whole seconds: MSCONS SG6 DTM+293 carries no more, and a stored value
    // with microseconds can never be matched again when the BIKO echoes it back.
    // A resubmission for the same period takes a new version rather than
    // replacing the old row.
    sqlx::query_scalar::<_, Uuid>(
        "INSERT INTO submission_runs
         (period_from, period_to, version, abrechnungslauf, phase,
          corrects_run_id, corrects_series, sender_mp_id, receiver_mp_id, tenant)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)
         RETURNING id",
    )
    .bind(p.period_from)
    .bind(p.period_to)
    .bind(p.version)
    .bind(p.abrechnungslauf.as_str())
    .bind(p.phase.as_str())
    .bind(p.corrects.map(|(run, _)| run))
    .bind(p.corrects.map(|(_, series)| series))
    .bind(p.sender_mp_id)
    .bind(p.receiver_mp_id)
    .bind(p.tenant)
    .fetch_one(pool)
    .await
}

/// What a run's aggregation came to.
#[derive(Debug, Clone, Copy, Default)]
pub struct RunFigures {
    /// MaLos summed into the run's series.
    pub malo_count: i32,
    /// MaLos left out because the ÜNB aggregates them.
    pub uenb_malo_count: i32,
    /// MaLos left out because their Aggregationsverantwortung rests.
    pub ruhend_malo_count: i32,
    /// MaLos left out because they lie in another Netzbetreiber's grid.
    pub fremdnetz_malo_count: i32,
    /// Quarter-hours filed as zero for want of a true value or Ersatzwert.
    pub nullwert_count: i32,
    /// Quarter-hours over all series.
    pub interval_count: i32,
    /// Energy over all series.
    pub total_kwh: Decimal,
    /// `true` when a series holds a non-measured value.
    pub has_substituted: bool,
}

/// Record a run's aggregation result.
///
/// The status stays where it is: nothing has gone to the BIKO yet, and a run
/// that read `submitted` here would stay so through a crash or an error before
/// the filing — with no MSCONS sent and no retry, because only a `failed` run
/// is retried. The status moves with the filing's outcome alone
/// ([`mark_acked`] or [`mark_failed`]).
///
/// # Errors
///
/// Propagates database errors.
pub async fn update_run_aggregated(
    pool: &PgPool,
    id: Uuid,
    f: RunFigures,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE submission_runs
            SET malo_count = $2, uenb_malo_count = $3, ruhend_malo_count = $4,
                interval_count = $5, total_kwh = $6, has_substituted = $7,
                fremdnetz_malo_count = $8, nullwert_count = $9
          WHERE id = $1",
    )
    .bind(id)
    .bind(f.malo_count)
    .bind(f.uenb_malo_count)
    .bind(f.ruhend_malo_count)
    .bind(f.interval_count)
    .bind(f.total_kwh.to_string())
    .bind(f.has_substituted)
    .bind(f.fremdnetz_malo_count)
    .bind(f.nullwert_count)
    .execute(pool)
    .await?;
    Ok(())
}

/// Mark a run acknowledged once every series it owed has reached the BIKO.
///
/// `message_ref` and `process_id` are the **first** series'; the full picture is
/// [`list_series`].
///
/// `None` is the run that filed nothing: every series of the month was already
/// with the BIKO, or the ÜNB aggregates every MaLo. It is still `acked` — the
/// month is complete — but it has no reference of its own, and copying an
/// earlier run's in would point an auditor at a message this run never sent.
///
/// # Errors
///
/// Propagates database errors.
pub async fn mark_acked(
    pool: &PgPool,
    id: Uuid,
    message_ref: Option<&str>,
    process_id: Option<Uuid>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE submission_runs
            SET status = 'acked', acked_at = now(), submitted_at = now(),
                message_ref = $2, process_id = $3
          WHERE id = $1",
    )
    .bind(id)
    .bind(message_ref)
    .bind(process_id)
    .execute(pool)
    .await?;
    Ok(())
}

/// Mark a run failed inside the caller's transaction, returning the new
/// `attempt_count` so the failure event can carry it: which unsuccessful attempt
/// at this month, or at this correction, the run is.
///
/// Takes a connection rather than the pool because the failure row and the
/// `de.mako.mabis.submission.failed` outbox record must commit together: a failure
/// nothing announces reads as a submission still pending, and an announcement
/// of a failure that was never recorded is noise an operator cannot act on.
///
/// # Errors
///
/// Propagates database errors.
pub async fn mark_failed(
    conn: &mut PgConnection,
    id: Uuid,
    error_msg: &str,
) -> Result<i32, sqlx::Error> {
    sqlx::query_scalar(
        "UPDATE submission_runs r
            SET status = 'failed', error_msg = $2,
                attempt_count = (
                    SELECT count(*)::int FROM submission_runs v
                     WHERE v.tenant = r.tenant
                       AND v.period_from = r.period_from AND v.period_to = r.period_to
                       AND v.corrects_run_id IS NOT DISTINCT FROM r.corrects_run_id
                       AND v.status <> 'acked' AND v.triggered_at <= r.triggered_at)
          WHERE id = $1
          RETURNING attempt_count",
    )
    .bind(id)
    .bind(error_msg)
    .fetch_one(conn)
    .await
}

/// What one MaLo contributed to one series, for one span.
#[derive(Debug)]
pub struct MaloBeitrag {
    pub malo_id: String,
    pub kombination: SzrKombination,
    pub von: OffsetDateTime,
    pub bis: OffsetDateTime,
    pub interval_count: i32,
    pub total_kwh: Decimal,
    /// Ersatzwerte and corrected values among them.
    pub substituted_count: i32,
    /// Quarter-hours filed as zero (Kap. 3.8.1).
    pub nullwert_count: i32,
    /// The normiertes Profil the energy was formed from.
    pub profil: Option<String>,
}

/// Log what every MaLo contributed to a run.
///
/// # Errors
///
/// Propagates database errors.
pub async fn insert_malo_log(
    pool: &PgPool,
    run_id: Uuid,
    beitraege: &[MaloBeitrag],
) -> Result<(), sqlx::Error> {
    // One statement per block: a grid area has tens of thousands of MaLos, and
    // a round trip for each outlasts the forming of the series.
    for block in beitraege.chunks(5_000) {
        fn spalte<T>(block: &[MaloBeitrag], f: impl Fn(&MaloBeitrag) -> T) -> Vec<T> {
            block.iter().map(f).collect()
        }
        sqlx::query(
            "INSERT INTO submission_malo_log
             (run_id, malo_id, bilanzierungsgebiet_id, bilanzkreis_id, zeitreihentyp,
              span_from, span_to, interval_count, total_kwh, substituted_count,
              nullwert_count, profil)
             SELECT $1, * FROM unnest(
                 $2::text[], $3::text[], $4::text[], $5::text[], $6::timestamptz[],
                 $7::timestamptz[], $8::int[], $9::text[], $10::int[], $11::int[], $12::text[])",
        )
        .bind(run_id)
        .bind(spalte(block, |b| b.malo_id.clone()))
        .bind(spalte(block, |b| {
            b.kombination.bilanzierungsgebiet_id.to_string()
        }))
        .bind(spalte(block, |b| b.kombination.bilanzkreis_id.to_string()))
        .bind(spalte(block, |b| b.kombination.zeitreihentyp.to_string()))
        .bind(spalte(block, |b| b.von))
        .bind(spalte(block, |b| b.bis))
        .bind(spalte(block, |b| b.interval_count))
        .bind(spalte(block, |b| b.total_kwh.to_string()))
        .bind(spalte(block, |b| b.substituted_count))
        .bind(spalte(block, |b| b.nullwert_count))
        .bind(spalte(block, |b| b.profil.clone()))
        .execute(pool)
        .await?;
    }
    Ok(())
}

/// The MaLos of a run with quarter-hours filed as zero, the most first, at most
/// `limit`: the readings to chase before the clearing window closes.
///
/// # Errors
///
/// Propagates database errors.
pub async fn malos_mit_nullwerten(
    pool: &PgPool,
    run_id: Uuid,
    limit: i64,
) -> Result<Vec<(String, i64)>, sqlx::Error> {
    sqlx::query_as(
        "SELECT malo_id, sum(nullwert_count) AS n FROM submission_malo_log
          WHERE run_id = $1 AND nullwert_count > 0
          GROUP BY malo_id ORDER BY n DESC, malo_id LIMIT $2",
    )
    .bind(run_id)
    .bind(limit)
    .fetch_all(pool)
    .await
}

/// List recent submission runs (latest first).
///
/// # Errors
///
/// Propagates database errors.
pub async fn list_runs(
    pool: &PgPool,
    tenant: &str,
    limit: i64,
) -> Result<Vec<SubmissionRunRow>, sqlx::Error> {
    sqlx::query_as::<_, SubmissionRunRow>(
        "SELECT * FROM submission_runs WHERE tenant = $1 ORDER BY triggered_at DESC LIMIT $2",
    )
    .bind(tenant)
    .bind(limit)
    .fetch_all(pool)
    .await
}

/// List failed runs, newest first — the MCP surface's triage view.
///
/// # Errors
///
/// Propagates database errors.
pub async fn list_failed_runs(
    pool: &PgPool,
    tenant: &str,
    limit: i64,
) -> Result<Vec<SubmissionRunRow>, sqlx::Error> {
    sqlx::query_as::<_, SubmissionRunRow>(
        "SELECT * FROM submission_runs
          WHERE tenant = $1 AND status = 'failed'
          ORDER BY triggered_at DESC LIMIT $2",
    )
    .bind(tenant)
    .bind(limit)
    .fetch_all(pool)
    .await
}

/// Get submission run by ID.
///
/// # Errors
///
/// Propagates database errors.
pub async fn get_run(
    pool: &PgPool,
    id: Uuid,
    tenant: &str,
) -> Result<Option<SubmissionRunRow>, sqlx::Error> {
    sqlx::query_as::<_, SubmissionRunRow>(
        "SELECT * FROM submission_runs WHERE id = $1 AND tenant = $2",
    )
    .bind(id)
    .bind(tenant)
    .fetch_optional(pool)
    .await
}

/// The one run a tenant has under way for a Bilanzierungsmonat.
///
/// Two runs at once read the same „already filed" list and file the same
/// binding series twice. The lock lives on its own database session, so a
/// process that dies mid-run gives the month back with its connection.
#[derive(Debug)]
pub struct Monatssperre {
    conn: PgConnection,
    period_from: Date,
    period_to: Date,
}

impl Monatssperre {
    /// Take the month, or `None` when another run holds it.
    ///
    /// # Errors
    ///
    /// Propagates database errors.
    pub async fn nehmen(
        pool: &PgPool,
        tenant: &str,
        period_from: Date,
        period_to: Date,
    ) -> Result<Option<Self>, sqlx::Error> {
        let mut conn = pool.acquire().await?.detach();
        let frei: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock(hashtextextended($1, 0))")
            .bind(format!(
                "netzbilanzd/mabis/{tenant}/{period_from}/{period_to}"
            ))
            .fetch_one(&mut conn)
            .await?;
        Ok(frei.then_some(Self {
            conn,
            period_from,
            period_to,
        }))
    }

    /// The month held.
    #[must_use]
    pub fn period(&self) -> (Date, Date) {
        (self.period_from, self.period_to)
    }

    /// Give the month back. Dropping does so too, once the server notices the
    /// closed connection.
    pub async fn freigeben(self) {
        if let Err(e) = sqlx::Connection::close(self.conn).await {
            tracing::debug!(error = %e, "netzbilanzd mabis: closing the month's lock session");
        }
    }
}

/// What a month's first filing has come to. A run under way counts as one
/// without an outcome; only the holder of the [`Monatssperre`] knows better.
#[derive(Debug, Clone, Copy, PartialEq, Eq, sqlx::FromRow)]
pub struct Monatsstand {
    /// A run filed every series it owed.
    pub eingereicht: bool,
    /// First filings, and their retries, without success.
    pub versuche: i64,
    /// When the last of them started.
    pub letzter_versuch: Option<OffsetDateTime>,
}

/// Read [`Monatsstand`]. Corrections are left out of the attempts: they answer
/// a Prüfmitteilung and are an operator's.
///
/// # Errors
///
/// Propagates database errors.
pub async fn monatsstand(
    pool: &PgPool,
    tenant: &str,
    period_from: Date,
    period_to: Date,
) -> Result<Monatsstand, sqlx::Error> {
    sqlx::query_as(
        "SELECT COALESCE(bool_or(status = 'acked'), false) AS eingereicht,
                count(*) FILTER (WHERE status <> 'acked' AND corrects_run_id IS NULL) AS versuche,
                max(triggered_at) FILTER (WHERE status <> 'acked' AND corrects_run_id IS NULL)
                    AS letzter_versuch
           FROM submission_runs
          WHERE tenant = $1 AND period_from = $2 AND period_to = $3",
    )
    .bind(tenant)
    .bind(period_from)
    .bind(period_to)
    .fetch_one(pool)
    .await
}

/// The months with a run and none that filed them, oldest first.
///
/// # Errors
///
/// Propagates database errors.
pub async fn monate_ohne_einreichung(
    pool: &PgPool,
    tenant: &str,
) -> Result<Vec<(Date, Date)>, sqlx::Error> {
    sqlx::query_as(
        "SELECT period_from, period_to FROM submission_runs WHERE tenant = $1
          GROUP BY 1, 2 HAVING NOT bool_or(status = 'acked') ORDER BY 1",
    )
    .bind(tenant)
    .fetch_all(pool)
    .await
}

/// A run without an outcome whose process is gone.
#[derive(Debug, sqlx::FromRow)]
pub struct AbgebrochenerLauf {
    pub id: Uuid,
    pub abrechnungslauf: String,
    pub phase: String,
}

/// The month's runs still `pending`. Under its [`Monatssperre`] nobody works on
/// them any more.
///
/// # Errors
///
/// Propagates database errors.
pub async fn abgebrochene_laeufe(
    pool: &PgPool,
    tenant: &str,
    (period_from, period_to): (Date, Date),
) -> Result<Vec<AbgebrochenerLauf>, sqlx::Error> {
    sqlx::query_as(
        "SELECT id, abrechnungslauf, phase FROM submission_runs
          WHERE tenant = $1 AND period_from = $2 AND period_to = $3 AND status = 'pending'
          ORDER BY triggered_at",
    )
    .bind(tenant)
    .bind(period_from)
    .bind(period_to)
    .fetch_all(pool)
    .await
}

// ── The filed series ──────────────────────────────────────────────────────────

/// One MSCONS 13003 within a run.
#[derive(Debug, sqlx::FromRow)]
pub struct SeriesRow {
    pub id: Uuid,
    pub bilanzierungsgebiet_id: String,
    pub bilanzkreis_id: String,
    pub zeitreihentyp: String,
    pub mabis_zp_id: String,
    pub malo_count: i32,
    pub interval_count: i32,
    pub total_kwh: Option<String>,
    /// `pending` · `acked` · `failed`.
    pub status: String,
    pub message_ref: Option<String>,
    pub process_id: Option<Uuid>,
    pub error_msg: Option<String>,
    pub submitted_at: Option<OffsetDateTime>,
    /// Assigned by the BIKO; `None` until an IFTSTA Datenstatus arrives.
    pub datenstatus: Option<String>,
    pub datenstatus_at: Option<OffsetDateTime>,
}

/// The three identifiers as [`SzrKombination`] parses them.
type KombinationColumns = (String, String, String);

fn kombination(columns: KombinationColumns) -> Result<SzrKombination, sqlx::Error> {
    let (gebiet, kreis, zrt) = columns;
    let decode = |e: String| sqlx::Error::Decode(e.into());
    Ok(SzrKombination {
        bilanzierungsgebiet_id: BilanzierungsgebietId::new(&gebiet).map_err(|e| {
            decode(format!(
                "submission_series Bilanzierungsgebiet {gebiet}: {e}"
            ))
        })?,
        bilanzkreis_id: BilanzkreisId::new(&kreis)
            .map_err(|e| decode(format!("submission_series Bilanzkreis {kreis}: {e}")))?,
        zeitreihentyp: MaloZeitreihentyp::from_code(&zrt)
            .ok_or_else(|| decode(format!("submission_series Zeitreihentyp {zrt}")))?,
    })
}

/// A series about to be submitted.
pub struct InsertSeriesParams<'a> {
    pub run_id: Uuid,
    pub kombination: &'a SzrKombination,
    pub mabis_zp_id: &'a str,
    pub malo_count: i32,
    pub interval_count: i32,
    pub total_kwh: Decimal,
}

/// Record a series before it is submitted.
///
/// # Errors
///
/// Propagates database errors.
pub async fn insert_series(pool: &PgPool, p: InsertSeriesParams<'_>) -> Result<Uuid, sqlx::Error> {
    sqlx::query_scalar(
        "INSERT INTO submission_series
         (run_id, bilanzierungsgebiet_id, bilanzkreis_id, zeitreihentyp, mabis_zp_id,
          abrechnungslauf, malo_count, interval_count, total_kwh)
         SELECT id, $2, $3, $4, $5, abrechnungslauf, $6, $7, $8
           FROM submission_runs WHERE id = $1
         RETURNING id",
    )
    .bind(p.run_id)
    .bind(p.kombination.bilanzierungsgebiet_id.as_ref())
    .bind(p.kombination.bilanzkreis_id.as_ref())
    .bind(p.kombination.zeitreihentyp.as_str())
    .bind(p.mabis_zp_id)
    .bind(p.malo_count)
    .bind(p.interval_count)
    .bind(p.total_kwh.to_string())
    .fetch_one(pool)
    .await
}

/// Record that a series' MSCONS reached the BIKO and, when it corrects
/// `corrects`, close the Korrekturbedarf that series was open for.
///
/// One transaction: the corrected series is the answer to the negative
/// Prüfmitteilung (Kap. 10.10.2), so a filed answer beside an obligation that
/// still reads open has an operator file it a second time.
///
/// Returns the number of Prüfmitteilungen closed.
///
/// # Errors
///
/// Propagates database errors.
pub async fn mark_series_acked(
    pool: &PgPool,
    series_id: Uuid,
    message_ref: &str,
    process_id: Option<Uuid>,
    corrects: Option<Uuid>,
) -> Result<u64, sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query(
        "UPDATE submission_series
            SET status = 'acked', message_ref = $2, process_id = $3, submitted_at = now()
          WHERE id = $1",
    )
    .bind(series_id)
    .bind(message_ref)
    .bind(process_id)
    .execute(&mut *tx)
    .await?;
    let closed = sqlx::query(
        "UPDATE pruefmitteilung
            SET corrected_by_series_id = $2
          WHERE series_id = $1 AND NOT positiv AND corrected_by_series_id IS NULL",
    )
    .bind(corrects)
    .bind(series_id)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    tx.commit().await?;
    Ok(closed)
}

/// Record that a series' MSCONS did not go out.
///
/// # Errors
///
/// Propagates database errors.
pub async fn mark_series_failed(
    pool: &PgPool,
    series_id: Uuid,
    error_msg: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE submission_series SET status = 'failed', error_msg = $2 WHERE id = $1")
        .bind(series_id)
        .bind(error_msg)
        .execute(pool)
        .await?;
    Ok(())
}

/// Every series of a run, by Bilanzierungsgebiet, Bilanzkreis and Zeitreihentyp.
///
/// # Errors
///
/// Propagates database errors.
pub async fn list_series(pool: &PgPool, run_id: Uuid) -> Result<Vec<SeriesRow>, sqlx::Error> {
    sqlx::query_as::<_, SeriesRow>(
        "SELECT id, bilanzierungsgebiet_id, bilanzkreis_id, zeitreihentyp, mabis_zp_id,
                malo_count, interval_count, total_kwh, status, message_ref, process_id,
                error_msg, submitted_at, datenstatus, datenstatus_at
           FROM submission_series WHERE run_id = $1
          ORDER BY bilanzierungsgebiet_id, bilanzkreis_id, zeitreihentyp",
    )
    .bind(run_id)
    .fetch_all(pool)
    .await
}

/// The series of a first filing the BIKO already holds for a
/// Bilanzierungsmonat, over all its runs.
///
/// Keyed on the period, not the run: a retry is a new run without
/// `submission_series` rows of its own, so a run-keyed list is empty and every
/// retry files the acked series a second time — binding, not withdrawable.
///
/// Corrections are left out of the list: what one files is decided by
/// [`open_targets`].
///
/// # Errors
///
/// Propagates database errors. The caller must **not** treat a failure as an
/// empty skip list: "I could not find out what was filed" and "nothing was
/// filed" lead to opposite actions.
pub async fn acked_for_period(
    pool: &PgPool,
    tenant: &str,
    period_from: Date,
    period_to: Date,
) -> Result<Vec<SzrKombination>, sqlx::Error> {
    let rows: Vec<KombinationColumns> = sqlx::query_as(
        "SELECT DISTINCT s.bilanzierungsgebiet_id, s.bilanzkreis_id, s.zeitreihentyp
           FROM submission_series s
           JOIN submission_runs r ON r.id = s.run_id
          WHERE r.tenant = $1 AND r.period_from = $2 AND r.period_to = $3
            AND r.corrects_run_id IS NULL
            AND s.status = 'acked'
          ORDER BY 1, 2, 3",
    )
    .bind(tenant)
    .bind(period_from)
    .bind(period_to)
    .fetch_all(pool)
    .await?;
    rows.into_iter().map(kombination).collect()
}

/// The acked series of `run_id` a correction may name, out of `series`.
///
/// # Errors
///
/// Propagates database errors.
pub async fn series_kombinationen(
    pool: &PgPool,
    run_id: Uuid,
    series: &[Uuid],
) -> Result<Vec<(Uuid, SzrKombination)>, sqlx::Error> {
    let rows: Vec<(Uuid, String, String, String)> = sqlx::query_as(
        "SELECT id, bilanzierungsgebiet_id, bilanzkreis_id, zeitreihentyp
           FROM submission_series
          WHERE run_id = $1 AND id = ANY($2) AND status = 'acked'
          ORDER BY 2, 3, 4",
    )
    .bind(run_id)
    .bind(series)
    .fetch_all(pool)
    .await?;
    rows.into_iter()
        .map(|(id, bg, bk, zrt)| Ok((id, kombination((bg, bk, zrt))?)))
        .collect()
}

/// The series of `run_id` with a negative Prüfmitteilung no correction answers.
///
/// # Errors
///
/// Propagates database errors.
pub async fn series_mit_korrekturbedarf(
    pool: &PgPool,
    run_id: Uuid,
) -> Result<Vec<Uuid>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT DISTINCT s.id
           FROM submission_series s
           JOIN pruefmitteilung p ON p.series_id = s.id
          WHERE s.run_id = $1 AND NOT p.positiv AND p.corrected_by_series_id IS NULL
          ORDER BY 1",
    )
    .bind(run_id)
    .fetch_all(pool)
    .await
}

/// What the failed correction `run` still owes: its `corrects_series` less the
/// ones filed since — by the run itself or by a retry of it.
///
/// # Errors
///
/// Propagates database errors.
pub async fn open_targets(pool: &PgPool, run: &SubmissionRunRow) -> Result<Vec<Uuid>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT z.id
           FROM submission_series z
          WHERE z.id = ANY($1)
            AND NOT EXISTS (
                SELECT 1
                  FROM submission_series s
                  JOIN submission_runs r ON r.id = s.run_id
                 WHERE r.corrects_run_id = $2 AND r.version >= $3
                   AND s.status = 'acked'
                   AND s.bilanzierungsgebiet_id = z.bilanzierungsgebiet_id
                   AND s.bilanzkreis_id = z.bilanzkreis_id
                   AND s.zeitreihentyp = z.zeitreihentyp
            )
          ORDER BY 1",
    )
    .bind(run.corrects_series.as_deref().unwrap_or_default())
    .bind(run.corrects_run_id)
    .bind(run.version)
    .fetch_all(pool)
    .await
}

// ── Inbound BIKO responses ────────────────────────────────────────────────────

/// Datenstatus values the BIKO may assign (BK6-24-174 Anlage 3 Kap. 3.8.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Datenstatus {
    /// Received but not yet accepted for settlement.
    Pruefdaten,
    /// Accepted for the ordinary BKA.
    Abrechnungsdaten,
    /// Accepted for the Korrekturbilanzkreisabrechnung.
    AbrechnungsdatenKbka,
    /// Settled in the BKA.
    AbgerechneteDaten,
    /// Settled in the KBKA.
    AbgerechneteDatenKbka,
}

impl Datenstatus {
    /// Every value, for the guard over the SQL `CHECK`.
    pub const ALL: [Self; 5] = [
        Self::Pruefdaten,
        Self::Abrechnungsdaten,
        Self::AbrechnungsdatenKbka,
        Self::AbgerechneteDaten,
        Self::AbgerechneteDatenKbka,
    ];

    /// DB spelling.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pruefdaten => "PRUEFDATEN",
            Self::Abrechnungsdaten => "ABRECHNUNGSDATEN",
            Self::AbrechnungsdatenKbka => "ABRECHNUNGSDATEN_KBKA",
            Self::AbgerechneteDaten => "ABGERECHNETE_DATEN",
            Self::AbgerechneteDatenKbka => "ABGERECHNETE_DATEN_KBKA",
        }
    }

    /// Parse the value carried in IFTSTA SG7 STS+Z04.
    #[must_use]
    pub fn from_wire(s: &str) -> Option<Self> {
        match s.trim().to_uppercase().replace([' ', '-'], "_").as_str() {
            "PRUEFDATEN" | "PRÜFDATEN" => Some(Self::Pruefdaten),
            "ABRECHNUNGSDATEN" => Some(Self::Abrechnungsdaten),
            "ABRECHNUNGSDATEN_KBKA" => Some(Self::AbrechnungsdatenKbka),
            "ABGERECHNETE_DATEN" => Some(Self::AbgerechneteDaten),
            "ABGERECHNETE_DATEN_KBKA" => Some(Self::AbgerechneteDatenKbka),
            _ => None,
        }
    }

    /// Whether the BIKO assigns this status in `lauf`: the KBKA ones belong to
    /// the KBKA and nowhere else, `Prüfdaten` to both.
    #[must_use]
    pub fn gehoert_zu(self, lauf: &str) -> bool {
        match self {
            Self::Pruefdaten => true,
            Self::Abrechnungsdaten | Self::AbgerechneteDaten => lauf == "BKA",
            Self::AbrechnungsdatenKbka | Self::AbgerechneteDatenKbka => lauf == "KBKA",
        }
    }

    /// `true` when a version carrying this status is used for settlement.
    ///
    /// Kap. 3.8.3: settlement takes the highest version with `Abrechnungsdaten` or
    /// `Abrechnungsdaten KBKA`.
    #[must_use]
    pub fn settles(self) -> bool {
        matches!(self, Self::Abrechnungsdaten | Self::AbrechnungsdatenKbka)
    }
}

/// How the BIKO names a filed series: Zählpunkt, Bilanzierungsmonat, version
/// (Kap. 3.8.2).
#[derive(Debug, Clone, Copy)]
pub struct SeriesRef<'a> {
    pub mabis_zp_id: &'a str,
    pub period_from: Date,
    pub period_to: Date,
    pub version: OffsetDateTime,
}

/// A filed series, as an answer to it is recorded.
#[derive(Debug, sqlx::FromRow)]
pub struct FiledSeries {
    pub id: Uuid,
    pub run_id: Uuid,
    pub bilanzierungsgebiet_id: String,
    pub bilanzkreis_id: String,
    pub zeitreihentyp: String,
    pub abrechnungslauf: String,
}

/// The filed series `r` names, or `None` when this tenant filed none such.
///
/// # Errors
///
/// Propagates database errors.
pub async fn find_series(
    conn: &mut PgConnection,
    tenant: &str,
    r: SeriesRef<'_>,
) -> Result<Option<FiledSeries>, sqlx::Error> {
    sqlx::query_as(
        "SELECT s.id, s.run_id, s.bilanzierungsgebiet_id, s.bilanzkreis_id, s.zeitreihentyp,
                s.abrechnungslauf
           FROM submission_series s
           JOIN submission_runs r ON r.id = s.run_id
          WHERE r.tenant = $1 AND s.mabis_zp_id = $2
            AND r.period_from = $3 AND r.period_to = $4 AND r.version = $5",
    )
    .bind(tenant)
    .bind(r.mabis_zp_id)
    .bind(r.period_from)
    .bind(r.period_to)
    .bind(r.version)
    .fetch_optional(conn)
    .await
}

/// Record the Datenstatus the BIKO assigned to a filed series.
///
/// # Errors
///
/// Propagates database errors.
pub async fn record_datenstatus(
    conn: &mut PgConnection,
    series_id: Uuid,
    status: Datenstatus,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE submission_series SET datenstatus = $2, datenstatus_at = now() WHERE id = $1",
    )
    .bind(series_id)
    .bind(status.as_str())
    .execute(conn)
    .await?;
    Ok(())
}

/// Record a Prüfmitteilung the BIKO forwarded (IFTSTA PID 21003).
///
/// Takes a connection so a negative Prüfmitteilung's record and the
/// `de.mako.mabis.korrekturbedarf.opened` outbox row commit in one transaction.
///
/// # Errors
///
/// Propagates database errors.
pub async fn record_pruefmitteilung(
    conn: &mut PgConnection,
    tenant: &str,
    series_id: Uuid,
    positiv: bool,
    sender_mp_id: &str,
    pid: i32,
    begruendung: Option<&str>,
) -> Result<Uuid, sqlx::Error> {
    sqlx::query_scalar(
        "INSERT INTO pruefmitteilung
             (series_id, positiv, sender_mp_id, pid, begruendung, tenant)
         VALUES ($1, $2, $3, $4, $5, $6)
         RETURNING id",
    )
    .bind(series_id)
    .bind(positiv)
    .bind(sender_mp_id)
    .bind(pid)
    .bind(begruendung)
    .bind(tenant)
    .fetch_one(conn)
    .await
}

/// A negative Prüfmitteilung no corrected series answers yet.
#[derive(Debug, sqlx::FromRow)]
pub struct KorrekturbedarfRow {
    pub pruefmitteilung_id: Uuid,
    pub run_id: Uuid,
    pub series_id: Uuid,
    pub mabis_zp_id: String,
    pub bilanzierungsgebiet_id: String,
    pub bilanzkreis_id: String,
    pub zeitreihentyp: String,
    pub period_from: Date,
    pub period_to: Date,
    pub version: OffsetDateTime,
}

/// Negative Prüfmitteilungen with no correcting submission yet, the earliest
/// received first: open work (Kap. 10.10.2), not a historical record.
///
/// # Errors
///
/// Propagates database errors.
pub async fn open_korrekturbedarf(
    pool: &PgPool,
    tenant: &str,
) -> Result<Vec<KorrekturbedarfRow>, sqlx::Error> {
    sqlx::query_as(
        "SELECT p.id AS pruefmitteilung_id, s.run_id, s.id AS series_id, s.mabis_zp_id,
                s.bilanzierungsgebiet_id, s.bilanzkreis_id, s.zeitreihentyp,
                r.period_from, r.period_to, r.version
           FROM pruefmitteilung p
           JOIN submission_series s ON s.id = p.series_id
           JOIN submission_runs r ON r.id = s.run_id
          WHERE p.tenant = $1 AND NOT p.positiv AND p.corrected_by_series_id IS NULL
          ORDER BY p.received_at ASC",
    )
    .bind(tenant)
    .fetch_all(pool)
    .await
}
