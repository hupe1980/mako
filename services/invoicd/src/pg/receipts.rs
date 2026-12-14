//! INVOIC receipt persistence — the `invoic_receipts` table.
//!
//! Every INVOIC `invoicd` handles is written here **before** the REMADV/COMDIS
//! answer is dispatched to `makod`. A received INVOIC is a received invoice — a
//! Buchungsbeleg — so § 147 Abs. 3 AO / § 14b UStG require 8-year retention,
//! complete and unaltered (GoBD).
//!
//! # Idempotency
//!
//! Each `(tenant, process_id)` has one original receipt instant. Redelivery
//! resumes an interrupted check. Once handled, only a held-invoice recheck
//! or a new COMDIS round can update its verdict.

use sqlx::PgPool;
use time::OffsetDateTime;
use uuid::Uuid;

/// The BO4E schema version a `Rechnung` was read under.
///
/// Server-derived provenance, taken from the type that parsed it rather than
/// written as a literal: a hard-coded release string in four call sites keeps
/// claiming the old version for a whole release after `rubo4e` moves on, and
/// the column is what a later reader uses to decide how to interpret the JSONB.
#[must_use]
pub fn bo4e_version(rechnung: &rubo4e::current::Rechnung) -> &'static str {
    use rubo4e::Bo4eTyped as _;
    rechnung.schema_version()
}

/// A row in `invoic_receipts`.
#[derive(Debug)]
pub struct ReceiptRow {
    /// Market answer persisted with its findings before the first dispatch attempt.
    pub answer: Option<serde_json::Value>,
    /// Workflow process ID from the CloudEvent `subject`.
    pub process_id: Uuid,
    /// Original INVOIC document number (BGM DE1004) sent with the process ID.
    pub invoice_ref: String,
    /// Invoice number, when the document states one.
    pub rechnungsnummer: Option<String>,
    /// BDEW Prüfidentifikator.
    pub pid: i16,
    /// MP-ID of the invoice issuer.
    pub sender_mp_id: String,
    /// GLN of the receiver.
    pub receiver_gln: String,
    /// MaLo-ID extracted at ingest — indexed, so payment-status queries need no
    /// JSONB scan.
    pub malo_id: Option<String>,
    /// The BO4E Rechnung exactly as received.
    pub rechnung: serde_json::Value,
    /// Schema version the Rechnung was read under — see [`bo4e_version`].
    pub bo4e_version: String,
    /// Plausibility outcome; must satisfy the `outcome` CHECK.
    pub outcome: String,
    /// Serialised plausibility findings.
    pub findings: serde_json::Value,
    /// Zahlungsziel from INVOIC `SG8 DTM+265` (MIG Nr. 00033), whose DE 2379
    /// admits only `303`. The INVOIC MIG publishes no qualifier 92 — that is
    /// UTILMD's Vertragsbeginn, a different message.
    pub pay_by: Option<OffsetDateTime>,
    pub received_at: OffsetDateTime,
    pub checked_at: OffsetDateTime,
    /// Set once the answer command has been accepted by `makod`.
    pub dispatched_at: Option<OffsetDateTime>,
    pub tenant: String,
    /// `SG1 RFF+ACE` — the order the invoice answers.
    pub bestellung_ref: Option<String>,
    /// `IMD+7081` — the Use-Case of a shared PID.
    pub rechnungstyp: Option<String>,
    /// The Prüfschritte left open, when the walk ended open.
    pub offen: serde_json::Value,
}

/// The receipt upsert, named so the conflict key is assertable without a
/// database — `invoic_receipts_tenant_process` is the index it relies on.
const UPSERT_SQL: &str = r"INSERT INTO invoic_receipts
            (process_id, invoice_ref, rechnungsnummer, pid, sender_mp_id,
             receiver_gln, malo_id, rechnung, bo4e_version, outcome, findings,
             pay_by, received_at, checked_at, dispatched_at, tenant,
             bestellung_ref, rechnungstyp, offen, initial_event_handled, antwort)
          VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19,$10 = 'Offen',$21)
          ON CONFLICT (tenant, process_id) DO UPDATE SET
            initial_event_handled = invoic_receipts.initial_event_handled OR EXCLUDED.initial_event_handled,
            antwort         = EXCLUDED.antwort,
            outcome         = EXCLUDED.outcome,
            offen           = EXCLUDED.offen,
            bestellung_ref  = COALESCE(EXCLUDED.bestellung_ref, invoic_receipts.bestellung_ref),
            rechnungstyp    = COALESCE(EXCLUDED.rechnungstyp, invoic_receipts.rechnungstyp),
            findings        = EXCLUDED.findings,
            pay_by          = EXCLUDED.pay_by,
            checked_at      = EXCLUDED.checked_at,
            bo4e_version    = EXCLUDED.bo4e_version,
            -- COALESCE, not EXCLUDED: a redelivery whose payload has lost the
            -- MaLo must not erase the one already recorded.
            malo_id         = COALESCE(EXCLUDED.malo_id, invoic_receipts.malo_id),
            rechnungsnummer = COALESCE(EXCLUDED.rechnungsnummer, invoic_receipts.rechnungsnummer)
          WHERE (invoic_receipts.received_at, invoic_receipts.invoice_ref, invoic_receipts.pid,
                 invoic_receipts.sender_mp_id, invoic_receipts.receiver_gln, invoic_receipts.rechnung)
                IS NOT DISTINCT FROM (EXCLUDED.received_at, EXCLUDED.invoice_ref, EXCLUDED.pid,
                   EXCLUDED.sender_mp_id, EXCLUDED.receiver_gln, EXCLUDED.rechnung)
            AND invoic_receipts.dispatched_at IS NULL
            AND (invoic_receipts.antwort IS NULL OR
                 (invoic_receipts.antwort = EXCLUDED.antwort AND invoic_receipts.outcome = EXCLUDED.outcome
                  AND invoic_receipts.findings = EXCLUDED.findings))
            AND (invoic_receipts.runde = $20 OR NOT invoic_receipts.initial_event_handled)";

/// Insert or refresh a receipt, keyed on `(tenant, process_id)`.
///
/// # Errors
///
/// Returns `sqlx::Error` on database failure. The caller must **not** dispatch
/// the market answer when this fails: an answered invoice missing from the
/// audit trail is the failure this table exists to prevent.
pub async fn upsert_receipt(pool: &PgPool, row: &ReceiptRow) -> Result<(), sqlx::Error> {
    match record_check(pool, row, Some(1)).await? {
        CheckWrite::Recorded => Ok(()),
        CheckWrite::Handled | CheckWrite::ConflictingOccurrence => Err(sqlx::Error::Protocol(
            "receipt differs from the original invoice occurrence".into(),
        )),
    }
}

pub(crate) enum CheckWrite {
    Recorded,
    Handled,
    ConflictingOccurrence,
}

/// Recheck a matching original occurrence while its invoice is open.
pub(crate) async fn record_check(
    pool: &PgPool,
    row: &ReceiptRow,
    recheck_round: Option<i16>,
) -> Result<CheckWrite, sqlx::Error> {
    let written = sqlx::query(UPSERT_SQL)
        .bind(row.process_id)
        .bind(&row.invoice_ref)
        .bind(row.rechnungsnummer.as_deref())
        .bind(row.pid)
        .bind(&row.sender_mp_id)
        .bind(&row.receiver_gln)
        .bind(row.malo_id.as_deref())
        .bind(&row.rechnung)
        .bind(&row.bo4e_version)
        .bind(&row.outcome)
        .bind(&row.findings)
        .bind(row.pay_by)
        .bind(row.received_at)
        .bind(row.checked_at)
        .bind(row.dispatched_at)
        .bind(&row.tenant)
        .bind(row.bestellung_ref.as_deref())
        .bind(row.rechnungstyp.as_deref())
        .bind(&row.offen)
        .bind(recheck_round)
        .bind(row.answer.as_ref())
        .execute(pool)
        .await?;
    if written.rows_affected() == 1 {
        return Ok(CheckWrite::Recorded);
    }
    let same: bool = sqlx::query_scalar(
        "SELECT (received_at, invoice_ref, pid, sender_mp_id, receiver_gln, rechnung)
              IS NOT DISTINCT FROM ($3, $4, $5, $6, $7, $8)
           FROM invoic_receipts WHERE tenant = $1 AND process_id = $2",
    )
    .bind(&row.tenant)
    .bind(row.process_id)
    .bind(row.received_at)
    .bind(&row.invoice_ref)
    .bind(row.pid)
    .bind(&row.sender_mp_id)
    .bind(&row.receiver_gln)
    .bind(&row.rechnung)
    .fetch_one(pool)
    .await?;
    Ok(if same {
        CheckWrite::Handled
    } else {
        CheckWrite::ConflictingOccurrence
    })
}

/// **Prüfschritt 50** — has this Rechnungssteller used this Rechnungsnummer
/// before?
///
/// Every invoice tree in `mako_pruefung::rechnung` asks it (`A05`), and it is
/// answerable from this service's own receipt store: § 14 Abs. 4 Nr. 4 UStG
/// makes the Rechnungsnummer einmalig **per Rechnungssteller**, so the pair
/// (`sender_mp_id`, `rechnungsnummer`) is the key.
///
/// `process_id` is the invoice being checked and is **excluded**: a redelivery
/// of the same process must not refuse itself. Duplicate detection across
/// processes is what the Prüfschritt is for.
///
/// Returns `Ok(false)` when nothing matches. A query error propagates — a
/// transport failure is not evidence of absence, and answering `A05` on a
/// database blip refuses a correct invoice.
pub async fn rechnungsnummer_bereits_verwendet(
    pool: &PgPool,
    tenant: &str,
    sender_mp_id: &str,
    rechnungsnummer: &str,
    process_id: Uuid,
) -> Result<bool, sqlx::Error> {
    // No cancellation filter: `outcome` has no stornierte state, and a Storno
    // arrives as its own receipt rather than mutating the original's. So a
    // number whose invoice was later cancelled still counts as used, which is
    // the § 14 Abs. 4 Nr. 4 UStG reading anyway: the Rechnungsnummer is
    // einmalig vergeben, not einmalig *wirksam*.
    let found: Option<(bool,)> = sqlx::query_as(
        r"SELECT true
            FROM invoic_receipts
           WHERE tenant          = $1
             AND sender_mp_id    = $2
             AND rechnungsnummer = $3
             AND process_id     <> $4
           LIMIT 1",
    )
    .bind(tenant)
    .bind(sender_mp_id)
    .bind(rechnungsnummer)
    .bind(process_id)
    .fetch_optional(pool)
    .await?;
    Ok(found.is_some())
}

/// Matches one original between both parties, excluding the cancellation itself.
pub async fn receipt_outcome(
    pool: &PgPool,
    tenant: &str,
    sender_mp_id: &str,
    receiver_gln: &str,
    rechnungsnummer: &str,
    cancellation_process: Uuid,
) -> Result<mako_pruefung::rechnung::OriginalInvoice, sqlx::Error> {
    use mako_pruefung::rechnung::{OriginalInvoice, UrsprungsAntwort};
    let answers: Vec<Option<bool>> = sqlx::query_scalar(
        "SELECT CASE WHEN dispatched_at IS NOT NULL THEN outcome IN ('Ok', 'Warn', 'AcceptedPartial')
                     WHEN erste_runde_dispatched_at IS NOT NULL THEN false END
           FROM invoic_receipts
          WHERE tenant = $1 AND sender_mp_id = $2 AND receiver_gln = $3 AND rechnungsnummer = $4
            AND process_id <> $5 LIMIT 2",
    )
    .bind(tenant)
    .bind(sender_mp_id)
    .bind(receiver_gln)
    .bind(rechnungsnummer)
    .bind(cancellation_process)
    .fetch_all(pool)
    .await?;
    Ok(match answers.as_slice() {
        [] => OriginalInvoice::Missing,
        [answer] => OriginalInvoice::Matched(match answer {
            Some(true) => UrsprungsAntwort::Zugestimmt,
            Some(false) => UrsprungsAntwort::Abgelehnt,
            None => UrsprungsAntwort::Unbeantwortet,
        }),
        _ => OriginalInvoice::Ambiguous,
    })
}

/// Conclude a checked receipt: stamp `dispatched_at` when the market answer
/// went out, and enqueue the receipt's CloudEvent, in one transaction.
///
/// The `de.mako.invoic.receipt.*` event states whether the answer went out, so it
/// cannot commit with the receipt itself; it commits with the stamp that
/// records the answer, and `mako_service::subscriptions` delivers it to every
/// matching webhook endpoint with retry. A failure before this commit leaves the inbound event unanswered, and
/// makod redelivers it.
///
/// # Errors
///
/// Returns `sqlx::Error` when the update, the enqueue or the commit fails.
pub async fn conclude(
    pool: &PgPool,
    tenant: &str,
    process_id: Uuid,
    round: i16,
    dispatched_at: Option<OffsetDateTime>,
    event: &mako_service::CloudEvent,
) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin().await?;
    let (receipt, sent): (Uuid, bool) = sqlx::query_as(
        "UPDATE invoic_receipts SET initial_event_handled = true,
                dispatched_at = COALESCE(dispatched_at, $3)
          WHERE tenant = $1 AND process_id = $2 AND runde = $4 RETURNING id, dispatched_at IS NOT NULL",
    )
    .bind(tenant)
    .bind(process_id)
    .bind(dispatched_at)
    .bind(round)
    .fetch_one(&mut *tx)
    .await?;
    if sent && dispatched_at.is_none() {
        return tx.commit().await;
    }
    let occurrence = format!("{round}/{}/{}", event.ce_type, dispatched_at.is_some());
    let event = event
        .clone()
        .with_id(Uuid::new_v5(&receipt, occurrence.as_bytes()).to_string());
    mako_service::outbox::enqueue(&mut tx, &event).await?;
    tx.commit().await
}

pub async fn mark_dispatched(
    executor: impl sqlx::PgExecutor<'_>,
    tenant: &str,
    process_id: Uuid,
    round: i16,
    dispatched_at: OffsetDateTime,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE invoic_receipts SET dispatched_at = COALESCE(dispatched_at, $1) \
         WHERE tenant = $3 AND process_id = $2 AND runde = $4",
    )
    .bind(dispatched_at)
    .bind(process_id)
    .bind(tenant)
    .bind(round)
    .execute(executor)
    .await?;
    Ok(())
}

/// What a re-dispatch needs: the answer's routing key and the outcome that
/// decides which command to send.
#[derive(Debug, sqlx::FromRow)]
pub struct DispatchTarget {
    pub sender_mp_id: String,
    pub pay_by: Option<OffsetDateTime>,
    pub findings_count: i32,
    pub round: i16,
    pub process_id: Uuid,
    pub pid: i16,
    pub outcome: String,
    /// The EDIFACT message reference. `None` means the answer cannot be routed.
    pub invoice_ref: Option<String>,
    pub already_dispatched: bool,
    /// The answer payload recorded before the first attempt.
    pub antwort: Option<serde_json::Value>,
}

/// Read what is needed to re-dispatch a receipt's answer.
///
/// # Errors
///
/// Returns `sqlx::Error` on database failure.
pub async fn dispatch_target(
    pool: &PgPool,
    id: Uuid,
    tenant: &str,
) -> Result<Option<DispatchTarget>, sqlx::Error> {
    sqlx::query_as(
        "SELECT process_id, pid, outcome, invoice_ref, sender_mp_id, pay_by, jsonb_array_length(findings) AS findings_count, dispatched_at IS NOT NULL AS already_dispatched,
                antwort, runde AS round FROM invoic_receipts WHERE id=$1 AND tenant=$2",
    )
    .bind(id)
    .bind(tenant)
    .fetch_optional(pool)
    .await
}

/// Close a dispute after operator negotiation, recording who closed it.
///
/// `resolved_by` is the verified caller: a resolution settles what the
/// Lieferant pays, and the § 147 AO record of it names the person.
///
/// Returns `true` when a row moved; `false` when the receipt was absent or not
/// in `Dispute`.
///
/// # Errors
///
/// Returns `sqlx::Error` on database failure.
pub async fn resolve_dispute(
    pool: &PgPool,
    id: Uuid,
    tenant: &str,
    resolved_by: &str,
    note: Option<&str>,
) -> Result<bool, sqlx::Error> {
    let result = sqlx::query(
        r"UPDATE invoic_receipts
          SET outcome = 'Resolved',
              dispute_resolved_at = now(),
              dispute_resolved_by = $3,
              dispute_resolution_note = $4
          WHERE id = $1 AND tenant = $2 AND outcome = 'Dispute'",
    )
    .bind(id)
    .bind(tenant)
    .bind(resolved_by)
    .bind(note)
    .execute(pool)
    .await?;
    Ok(result.rows_affected() > 0)
}

/// Confirm the ERP has seen the money.
///
/// Returns `true` when a row moved; `false` when the receipt was absent or
/// already confirmed.
///
/// # Errors
///
/// Returns `sqlx::Error` on database failure.
pub async fn confirm_payment(pool: &PgPool, id: Uuid, tenant: &str) -> Result<bool, sqlx::Error> {
    let result = sqlx::query(
        r"UPDATE invoic_receipts SET payment_confirmed_at = now()
          WHERE id = $1 AND tenant = $2 AND payment_confirmed_at IS NULL",
    )
    .bind(id)
    .bind(tenant)
    .execute(pool)
    .await?;
    Ok(result.rows_affected() > 0)
}

#[cfg(test)]
mod tests {
    use super::UPSERT_SQL;

    /// The receipt upsert conflicts on the pair, never on `process_id` alone.
    ///
    /// `process_id` is read from the inbound CloudEvent's `subject` — a value a
    /// sender chooses. Keyed globally, a redelivery from one market partner
    /// rewrites the outcome, the findings and the Zahlungsziel of another
    /// tenant's Buchungsbeleg.
    #[test]
    fn the_receipt_upsert_conflicts_on_tenant_and_process() {
        assert!(
            UPSERT_SQL.contains("ON CONFLICT (tenant, process_id)"),
            "the conflict key must be the pair: {UPSERT_SQL}"
        );
    }

    /// The schema's uniqueness must be the same pair the upsert names, or the
    /// statement fails at runtime for want of a matching unique index.
    #[test]
    fn the_schema_declares_that_pair_unique() {
        let schema = include_str!("../../migrations/0001_schema.sql");
        assert!(
            schema.contains("ON invoic_receipts (tenant, process_id)"),
            "no unique index backs `ON CONFLICT (tenant, process_id)`"
        );
        assert!(
            !schema.contains("process_id              UUID        NOT NULL UNIQUE"),
            "a globally unique process_id lets one tenant's event reach another's receipt"
        );
    }
}
