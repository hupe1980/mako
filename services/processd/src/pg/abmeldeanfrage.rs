//! The NB Anmeldung decisions waiting on an LFA's answer to a 55010.
//!
//! GPKE Teil 2 Kap. 2.1.2 SD Lieferbeginn Nr. 1 **Prüfschritt 4** makes the NB's
//! answer two-phase whenever the Marktlokation is already assigned at the
//! Zuordnungsbeginn: ask the incumbent LFA to release it (Nr. 3), then decide
//! (Nr. 5/6) once the LFA answers or its 09:00 window lapses. `E_0623`
//! Prüfschritte 20–50 read that answer, so phase one cannot produce a
//! Bestätigung and phase two needs everything phase one knew.
//!
//! What is stored is the **replayable `AnmeldungAnfrage`**, not a set of derived
//! columns: phase two runs the same pure evaluation with one more fact, and a
//! second copy of the Anwendungsfall in SQL is a copy that drifts.

use time::OffsetDateTime;
use uuid::Uuid;

/// One `abmeldeanfragen` row as the driver returns it, before it is named.
///
/// Spelled out because both queries select the same eight columns and a tuple
/// of that width is unreadable at the call site.
type PendingRow = (
    String,
    String,
    Vec<String>,
    i32,
    serde_json::Value,
    serde_json::Value,
    serde_json::Value,
    OffsetDateTime,
);

/// The same eight columns with the primary key in front, for the listing query.
type KeyedPendingRow = (
    Uuid,
    String,
    String,
    Vec<String>,
    i32,
    serde_json::Value,
    serde_json::Value,
    serde_json::Value,
    OffsetDateTime,
);

/// What recording a waiting Anmeldung found.
///
/// The row is written **before** the 55010 goes out — an LFA answering within
/// milliseconds must find something to resume — so the two failure orders are
/// not symmetric, and a redelivery has to tell them apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Waiting {
    /// Nothing was waiting; the Anfrage has to be sent.
    Recorded,
    /// A row was already there and its Anfrage never reached `makod`. Nothing
    /// registered the LFA's 09:00 window, so nothing will ever resolve this
    /// Anmeldung: the redelivery has to send the Anfrage after all.
    Unsent,
    /// A row was already there and its Anfrage is out (or the decision has
    /// since been resolved). The redelivery is a duplicate and ends here — a
    /// second 55010 would ask the LFA twice.
    AlreadySent,
}

/// A waiting Anmeldung and the Anfrage that is holding it.
#[derive(Debug, Clone)]
pub struct AbmeldeanfrageRecord {
    /// The Anmeldung's `process_id` — the key the answer names.
    pub anmeldung_process_id: Uuid,
    /// Marktlokations-ID, or the MaLo-ID of the Tranche.
    pub malo_id: String,
    /// The LFN whose Anmeldung is waiting.
    pub lfn_mp_id: String,
    /// Every LFA the Anfrage went to.
    pub lfa_mp_ids: Vec<String>,
    /// The inbound Anmeldung PID (55001 / 55077 / 44001).
    pub pid: i32,
    /// The serialised `mako_pruefung::AnmeldungAnfrage`.
    pub anfrage: serde_json::Value,
    /// The serialised Meldepflicht context — what phase two needs to tell the
    /// LFA its Zuordnung ends (55037 / 44037) once the Anmeldung is confirmed.
    /// Not derivable from `anfrage`, which names no incumbent.
    pub meldung: serde_json::Value,
    /// One answer per LFA, keyed by MP-ID. Empty until the first arrives; an
    /// MP-ID missing when the row resolves answered with silence.
    pub antworten: serde_json::Value,
    /// When the Anmeldung arrived — the anchor of its **own** 11:00 window,
    /// which is not the Anfrage's 09:00 one.
    pub received_at: OffsetDateTime,
    /// Tenant.
    pub tenant: String,
}

/// PostgreSQL-backed store for waiting Anmeldung decisions.
#[derive(Clone)]
pub struct PgAbmeldeanfrageRepository {
    pool: sqlx::PgPool,
}

impl PgAbmeldeanfrageRepository {
    /// Wrap a connection pool.
    #[must_use]
    pub const fn new(pool: sqlx::PgPool) -> Self {
        Self { pool }
    }

    /// Record that an Anmeldung is waiting on the LFA, and say what was found.
    ///
    /// `ON CONFLICT DO NOTHING` on the primary key: the event fan-out is
    /// at-least-once, and a redelivered Anmeldung must not ask the LFA twice.
    /// But „a row exists" is not the same as „the Anfrage went out": the row is
    /// written first, deliberately, so an answer arriving in milliseconds finds
    /// something to resume. A dispatch that then fails leaves a row nothing will
    /// ever resolve — no 55010, so no 09:00 window, so no lapse — and the
    /// Anmeldung silently misses its own 11:00 Frist.
    ///
    /// [`Waiting`] separates the two, and only [`Waiting::AlreadySent`] ends the
    /// handling. Stamp a successful dispatch with
    /// [`mark_anfrage_sent`](Self::mark_anfrage_sent).
    ///
    /// # Errors
    ///
    /// Propagates any `sqlx` failure.
    pub async fn record(&self, rec: &AbmeldeanfrageRecord) -> Result<Waiting, sqlx::Error> {
        let res = sqlx::query(
            "INSERT INTO abmeldeanfragen \
             (anmeldung_process_id, tenant, malo_id, lfn_mp_id, lfa_mp_ids, pid, anfrage, meldung, received_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9) \
             ON CONFLICT (anmeldung_process_id, tenant) DO NOTHING",
        )
        .bind(rec.anmeldung_process_id)
        .bind(&rec.tenant)
        .bind(&rec.malo_id)
        .bind(&rec.lfn_mp_id)
        .bind(&rec.lfa_mp_ids)
        .bind(rec.pid)
        .bind(&rec.anfrage)
        .bind(&rec.meldung)
        .bind(rec.received_at)
        .execute(&self.pool)
        .await?;
        if res.rows_affected() > 0 {
            return Ok(Waiting::Recorded);
        }
        // A row was already there. Whether the redelivery has work to do turns
        // on whether its Anfrage ever reached `makod`. A row that has since been
        // resolved answers `None` and is `AlreadySent`: the decision is made.
        let sent: Option<(Option<OffsetDateTime>,)> = sqlx::query_as(
            "SELECT anfrage_gesendet_at FROM abmeldeanfragen \
                 WHERE anmeldung_process_id = $1 AND tenant = $2 AND resolved_at IS NULL",
        )
        .bind(rec.anmeldung_process_id)
        .bind(&rec.tenant)
        .fetch_optional(&self.pool)
        .await?;
        Ok(match sent {
            Some((None,)) => Waiting::Unsent,
            _ => Waiting::AlreadySent,
        })
    }

    /// Stamp the moment the 55010 reached `makod`.
    ///
    /// Called once every Anfrage of the Vorgang has been accepted — with several
    /// LFA at Geschäftsvorfall 3, a partial dispatch is an unsent Anfrage, and
    /// re-sending the accepted ones replays their idempotency key rather than
    /// asking twice.
    ///
    /// # Errors
    ///
    /// Propagates any `sqlx` failure.
    pub async fn mark_anfrage_sent(
        &self,
        anmeldung_process_id: Uuid,
        tenant: &str,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            "UPDATE abmeldeanfragen SET anfrage_gesendet_at = now() \
                 WHERE anmeldung_process_id = $1 AND tenant = $2 \
                   AND anfrage_gesendet_at IS NULL",
        )
        .bind(anmeldung_process_id)
        .bind(tenant)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Bind the accepted 55010 command to the original Anmeldung and both parties.
    pub async fn record_inquiry(
        &self,
        parent: Uuid,
        child: Uuid,
        tenant: &str,
        supplier: &str,
        grid: &str,
    ) -> Result<(), sqlx::Error> {
        let written = sqlx::query("INSERT INTO switch_inquiries (tenant,process_id,application_id,supplier,grid_operator) VALUES ($1,$2,$3,$4,$5)
            ON CONFLICT (tenant,process_id) DO UPDATE SET process_id = excluded.process_id
            WHERE switch_inquiries.application_id = excluded.application_id AND switch_inquiries.supplier = excluded.supplier AND switch_inquiries.grid_operator = excluded.grid_operator")
            .bind(tenant).bind(child).bind(parent).bind(supplier).bind(grid).execute(&self.pool).await?;
        if written.rows_affected() != 1 {
            return Err(sqlx::Error::Protocol(
                "conflicting NB inquiry identity".into(),
            ));
        }
        Ok(())
    }

    /// Take the waiting decision for `anmeldung_process_id`, marking it resolved.
    ///
    /// One statement, not a read followed by an update: the LFA's answer and the
    /// 09:00 lapse race by design, and both resume the same decision.
    /// `WHERE resolved_at IS NULL` makes the loser of that race see `None` and
    /// do nothing, so the Anmeldung is answered exactly once.
    ///
    /// # Errors
    ///
    /// Propagates any `sqlx` failure.
    pub async fn take(
        &self,
        anmeldung_process_id: Uuid,
        tenant: &str,
    ) -> Result<Option<AbmeldeanfrageRecord>, sqlx::Error> {
        let row: Option<PendingRow> = sqlx::query_as(
            "UPDATE abmeldeanfragen SET resolved_at = now(), pending_resolution = NULL \
                 WHERE anmeldung_process_id = $1 AND tenant = $2 AND resolved_at IS NULL \
                 RETURNING malo_id, lfn_mp_id, lfa_mp_ids, pid, anfrage, meldung, \
                           antworten, received_at",
        )
        .bind(anmeldung_process_id)
        .bind(tenant)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(Self::name_row(anmeldung_process_id, tenant)))
    }

    /// Record one LFA's answer and resolve the row **only once every LFA has
    /// answered** — or immediately when `fristablauf`, where the ones that have
    /// not are silence.
    ///
    /// A Geschäftsvorfall 3 asks every Tranchen-LFA and `E_0623` Prüfschritte
    /// 510/520 count over all their answers, so resolving on the first arrival
    /// would decide a tranchierte Marktlokation on one share of it. The
    /// ordinary single-LFA case is the same rule over a one-element array and
    /// still resolves on the first answer.
    ///
    /// The resolving reply can resume phase two until its command or approval
    /// is acknowledged. Other replies leave the frozen resolution alone.
    ///
    /// # Errors
    ///
    /// Propagates any `sqlx` failure.
    pub async fn record_antwort(
        &self,
        anmeldung_process_id: Uuid,
        tenant: &str,
        lfa_mp_id: &str,
        antwort: &serde_json::Value,
        fristablauf: bool,
    ) -> Result<Option<AbmeldeanfrageRecord>, sqlx::Error> {
        // One statement: merge the answer in, and resolve in the same update
        // when that completes the set. Splitting it would let two answers
        // arriving together each see one outstanding and resolve neither.
        let row: Option<PendingRow> = sqlx::query_as(
            "UPDATE abmeldeanfragen AS a \
                 SET antworten  = a.antworten || jsonb_build_object($3::text, $4::jsonb), \
                     pending_resolution = jsonb_build_array($3::text, $4::jsonb, $5::boolean), \
                     resolved_at = COALESCE(a.resolved_at, CASE \
                         WHEN $5 THEN now() \
                         WHEN NOT EXISTS ( \
                             SELECT 1 FROM unnest(a.lfa_mp_ids) AS lfa \
                             WHERE lfa <> $3::text \
                               AND NOT (a.antworten ? lfa) \
                         ) THEN now() \
                         ELSE NULL END) \
                 WHERE a.anmeldung_process_id = $1 AND a.tenant = $2 AND $3::text = ANY(a.lfa_mp_ids) \
                   AND ((a.resolved_at IS NULL AND NOT (a.antworten ? $3::text)) \
                        OR (a.resolved_at IS NOT NULL AND a.pending_resolution = jsonb_build_array($3::text, $4::jsonb, $5::boolean))) \
                 RETURNING malo_id, lfn_mp_id, lfa_mp_ids, pid, anfrage, meldung, \
                           antworten, received_at",
        )
        .bind(anmeldung_process_id)
        .bind(tenant)
        .bind(lfa_mp_id)
        .bind(antwort)
        .bind(fristablauf)
        .fetch_optional(&self.pool)
        .await?;
        // The update always returns the row it touched; only a row it also
        // resolved is one this call may decide on.
        let resolved = row.filter(|r| {
            fristablauf
                || r.2
                    .iter()
                    .all(|lfa| lfa == lfa_mp_id || r.6.get(lfa).is_some())
        });
        Ok(resolved.map(Self::name_row(anmeldung_process_id, tenant)))
    }

    /// Freeze both automatic handoffs before acknowledging the resolving reply.
    #[must_use = "persist both handoffs before acknowledging the resolving event"]
    pub async fn schedule_notice(
        &self,
        id: Uuid,
        tenant: &str,
        confirmation: &serde_json::Value,
        notice: &serde_json::Value,
    ) -> Result<(), sqlx::Error> {
        sqlx::query("UPDATE abmeldeanfragen SET confirmation_payload = $3, notice_payload = $4, notice_retry_at = now(), pending_resolution = NULL
                     WHERE anmeldung_process_id = $1 AND tenant = $2 AND resolved_at IS NOT NULL AND pending_resolution IS NOT NULL")
            .bind(id).bind(tenant).bind(confirmation).bind(notice).execute(&self.pool).await?;
        Ok(())
    }

    /// Lease the oldest due notice; a lost acknowledgement replays the same command key.
    #[must_use = "process the leased automatic handoff"]
    pub async fn claim_notice(
        &self,
        tenant: &str,
    ) -> Result<Option<(Uuid, Option<serde_json::Value>, serde_json::Value)>, sqlx::Error> {
        sqlx::query_as("UPDATE abmeldeanfragen AS a SET notice_retry_at = now() + interval '60 seconds'
                        WHERE a.tenant = $1 AND a.anmeldung_process_id = (
                            SELECT anmeldung_process_id FROM abmeldeanfragen
                            WHERE tenant = $1 AND notice_payload IS NOT NULL AND notice_retry_at <= now()
                            ORDER BY notice_retry_at, anmeldung_process_id LIMIT 1 FOR UPDATE SKIP LOCKED
                        ) RETURNING a.anmeldung_process_id, a.confirmation_payload, a.notice_payload")
            .bind(tenant).fetch_optional(&self.pool).await
    }

    /// Save the applicant handoff before trying the notice to the incumbent.
    #[must_use = "persist the confirmation before delivering the notice"]
    pub async fn acknowledge_confirmation(
        &self,
        id: Uuid,
        tenant: &str,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            "UPDATE abmeldeanfragen SET confirmation_payload = NULL
                     WHERE anmeldung_process_id = $1 AND tenant = $2",
        )
        .bind(id)
        .bind(tenant)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// An exact command acknowledgement discharges the automatic handoff.
    #[must_use = "retire the acknowledged notice"]
    pub async fn acknowledge_notice(&self, id: Uuid, tenant: &str) -> Result<(), sqlx::Error> {
        sqlx::query(
            "UPDATE abmeldeanfragen SET notice_payload = NULL, notice_retry_at = NULL
                     WHERE anmeldung_process_id = $1 AND tenant = $2",
        )
        .bind(id)
        .bind(tenant)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Acknowledge phase two after the command or operator decision is durable.
    pub async fn acknowledge_resolution(&self, id: Uuid, tenant: &str) -> Result<(), sqlx::Error> {
        sqlx::query("UPDATE abmeldeanfragen SET pending_resolution = NULL WHERE anmeldung_process_id = $1 AND tenant = $2 AND resolved_at IS NOT NULL")
            .bind(id).bind(tenant).execute(&self.pool).await?;
        Ok(())
    }

    /// Name the eight positional columns both queries select.
    fn name_row(
        anmeldung_process_id: Uuid,
        tenant: &str,
    ) -> impl FnOnce(PendingRow) -> AbmeldeanfrageRecord + use<'_> {
        move |(malo_id, lfn_mp_id, lfa_mp_ids, pid, anfrage, meldung, antworten, received_at)| {
            AbmeldeanfrageRecord {
                anmeldung_process_id,
                malo_id,
                lfn_mp_id,
                lfa_mp_ids,
                pid,
                anfrage,
                meldung,
                antworten,
                received_at,
                tenant: tenant.to_owned(),
            }
        }
    }

    /// Every Anmeldung still waiting on an LFA, newest first.
    ///
    /// The operator view: a row here past its 11:00 window is an Anmeldung the
    /// NB has not answered, and the reason is a counterparty that has neither
    /// answered nor timed out — which the scheduler should have resolved.
    ///
    /// # Errors
    ///
    /// Propagates any `sqlx` failure.
    pub async fn list_pending(
        &self,
        tenant: &str,
        limit: i64,
    ) -> Result<Vec<AbmeldeanfrageRecord>, sqlx::Error> {
        let rows: Vec<KeyedPendingRow> = sqlx::query_as(
            "SELECT anmeldung_process_id, malo_id, lfn_mp_id, lfa_mp_ids, pid, anfrage, \
                 meldung, antworten, received_at FROM abmeldeanfragen \
                 WHERE tenant = $1 AND resolved_at IS NULL \
                 ORDER BY received_at DESC LIMIT $2",
        )
        .bind(tenant)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(
                |(
                    id,
                    malo_id,
                    lfn_mp_id,
                    lfa_mp_ids,
                    pid,
                    anfrage,
                    meldung,
                    antworten,
                    received_at,
                )| {
                    AbmeldeanfrageRecord {
                        anmeldung_process_id: id,
                        malo_id,
                        lfn_mp_id,
                        lfa_mp_ids,
                        pid,
                        anfrage,
                        meldung,
                        antworten,
                        received_at,
                        tenant: tenant.to_owned(),
                    }
                },
            )
            .collect())
    }
}
