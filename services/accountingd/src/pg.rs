//! PostgreSQL persistence for `accountingd`.

use anyhow::Context as _;
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Row};
use time::{Date, OffsetDateTime};
use uuid::Uuid;

use crate::ledger::{PgLedger, PostEntry};

/// The booking draft for one money movement.
///
/// The one place the positional booking arguments become a [`PostEntry`];
/// [`post_entry`] books it at once, a caller with business rows stages it in
/// their transaction through [`crate::booking::stage`].
#[expect(
    clippy::too_many_arguments,
    reason = "each argument is a separate input of this operation; a parameter struct would exist for this one call"
)]
#[must_use]
pub fn draft(
    malo_id: &str,
    mp_id: &str,
    entry_type: &str,
    amount_ct: i64,
    idempotency: &str,
    correlation: Option<&str>,
    reference: Option<&str>,
    booking_date: Date,
    value_date: Date,
    description: Option<&str>,
    actor: Option<&str>,
) -> PostEntry {
    let mut req = PostEntry::new(
        malo_id,
        mp_id,
        entry_type,
        amount_ct,
        idempotency,
        booking_date,
    )
    .with_value_date(value_date);
    if let Some(desc) = description {
        req = req.with_description(desc);
    }
    if let Some(corr) = correlation {
        req = req.with_correlation(corr);
    }
    if let Some(reference) = reference {
        req = req.with_document(reference);
    }
    if let Some(actor) = actor {
        req = req.with_actor(actor);
    }
    req
}

/// Book a money movement that has no business row of its own to commit with:
/// stage its draft, record it, settle the caches ([`crate::booking::post`]).
///
/// Idempotent by `idempotency` — a CloudEvent id, a bank transaction id, or a
/// deterministic key (`ABSCHLAG-{malo}-{YYYY}-{MM}`, `mahngebuehr:{case_id}:{stufe}`).
/// A replay returns the original entry id. A draft the ledger refuses is parked
/// and answered as a refusal.
#[expect(
    clippy::too_many_arguments,
    reason = "each argument is a separate input of this operation; a parameter struct would exist for this one call"
)]
pub async fn post_entry(
    ledger: &PgLedger,
    pool: &PgPool,
    tenant: &str,
    malo_id: &str,
    mp_id: &str,
    entry_type: &str,
    amount_ct: i64,
    idempotency: &str,
    correlation: Option<&str>,
    reference: Option<&str>,
    booking_date: Date,
    value_date: Date,
    description: Option<&str>,
    actor: Option<&str>,
) -> anyhow::Result<Uuid> {
    let req = draft(
        malo_id,
        mp_id,
        entry_type,
        amount_ct,
        idempotency,
        correlation,
        reference,
        booking_date,
        value_date,
        description,
        actor,
    );
    Ok(crate::booking::post_booked(ledger, pool, tenant, &req).await?)
}

// ── Account ───────────────────────────────────────────────────────────────────

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct AccountRow {
    pub account_id: Uuid,
    pub malo_id: String,
    /// The own MP-ID the account is kept under — the Lieferant's for a
    /// customer, `[eeg] nb_mp_id` for an EEG plant.
    pub mp_id: String,
    pub tenant: String,
    pub kunden_nr: Option<String>,
    pub iban: Option<String>,
    pub mandatsref: Option<String>,
    pub abschlag_ct: i64,
    /// The USt rate this account's Abschlagsforderungen are raised at, as a
    /// fraction (`0.19` = 19 %). Copied onto each demand — see
    /// [`raise_abschlagsforderung`].
    pub abschlag_ust_satz: rust_decimal::Decimal,
    pub billing_day: i16,
    pub balance_ct: i64,
    /// § 13 BGB — `Some(false)` arms the § 288 Abs. 5 BGB Pauschale; `None`
    /// is not recorded.
    pub verbraucher: Option<bool>,
    /// `PstlAdr` parts — see [`AccountRow::postal_address`].
    pub addr_town: Option<String>,
    pub addr_country: Option<String>,
    pub addr_street: Option<String>,
    pub addr_building_number: Option<String>,
    pub addr_post_code: Option<String>,
    pub addr_country_subdivision: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}

impl AccountRow {
    /// This counterparty's postal address.
    ///
    /// `Cdtr/PstlAdr` when accountingd pays the account (EEG Vergütung, a
    /// Jahresabschluss-Erstattung), and the fallback for `Dbtr/PstlAdr` when a
    /// mandate carries none. An empty set of parts emits no `PstlAdr`.
    #[must_use]
    pub fn postal_address(&self) -> crate::sepa::AddressParts {
        crate::sepa::AddressParts {
            town: self.addr_town.clone(),
            country: self.addr_country.clone(),
            street: self.addr_street.clone(),
            building_number: self.addr_building_number.clone(),
            post_code: self.addr_post_code.clone(),
            country_subdivision: self.addr_country_subdivision.clone(),
        }
    }
}

/// The account for `(malo_id, mp_id, tenant)`, created if it does not exist.
///
/// `mp_id` is the own Marktrolle's MP-ID the account is kept under: the
/// Lieferant's for a customer, the Netzbetreiber's for an EEG Anlagenbetreiber.
///
/// Takes an executor so a caller writing the account and what depends on it can
/// commit them together.
///
/// # Errors
///
/// Propagates storage errors.
pub async fn upsert_account(
    executor: impl sqlx::PgExecutor<'_>,
    malo_id: &str,
    mp_id: &str,
    tenant: &str,
) -> anyhow::Result<Uuid> {
    Ok(upsert_account_state(executor, malo_id, mp_id, tenant)
        .await?
        .0)
}

/// The upsert locks the account until commit, so dependent writes cannot race erasure.
pub(crate) async fn upsert_account_state(
    executor: impl sqlx::PgExecutor<'_>,
    malo_id: &str,
    mp_id: &str,
    tenant: &str,
) -> anyhow::Result<(Uuid, bool)> {
    let row = sqlx::query(
        // ON CONFLICT names the UNIQUE (malo_id, mp_id, tenant) constraint exactly;
        // a column list without `tenant` matches no constraint and is refused.
        r"INSERT INTO accounts (malo_id, mp_id, tenant)
          VALUES ($1, $2, $3)
          ON CONFLICT (malo_id, mp_id, tenant) DO UPDATE SET updated_at = now()
          RETURNING account_id, anonymized_at IS NOT NULL AS erased",
    )
    .bind(malo_id)
    .bind(mp_id)
    .bind(tenant)
    .fetch_one(executor)
    .await
    .context("upsert_account")?;
    Ok((row.try_get("account_id")?, row.try_get("erased")?))
}

/// Fetch an account by (malo_id, mp_id, tenant) — full tenant isolation.
///
/// Returns `None` when no account exists for this triple.
pub async fn fetch_account(
    pool: &PgPool,
    malo_id: &str,
    mp_id: &str,
    tenant: &str,
) -> anyhow::Result<Option<AccountRow>> {
    sqlx::query_as::<_, AccountRow>(
        "SELECT * FROM accounts WHERE malo_id = $1 AND mp_id = $2 AND tenant = $3 LIMIT 1",
    )
    .bind(malo_id)
    .bind(mp_id)
    .bind(tenant)
    .fetch_optional(pool)
    .await
    .context("fetch_account")
}

/// Fetch an account by UUID, scoped to `tenant` for cross-tenant isolation.
///
/// Always include `tenant` — `account_id` is a UUID v4 and guessable in multi-tenant
/// deployments where the UUID space is known to an attacker.
pub async fn fetch_account_by_id(
    pool: &PgPool,
    account_id: Uuid,
    tenant: &str,
) -> anyhow::Result<Option<AccountRow>> {
    sqlx::query_as::<_, AccountRow>("SELECT * FROM accounts WHERE account_id = $1 AND tenant = $2")
        .bind(account_id)
        .bind(tenant)
        .fetch_optional(pool)
        .await
        .context("fetch_account_by_id")
}

/// Record the account's BO4E Sparte, learned from a billing CloudEvent.
///
/// Written only when it is not already known or when it changed: a
/// Sparte-switch is real (a customer taking gas as well), but rewriting the
/// column on every invoice would churn `updated_at` for nothing.
pub async fn set_account_sparte(
    executor: impl sqlx::PgExecutor<'_>,
    account_id: Uuid,
    tenant: &str,
    sparte: &str,
) -> anyhow::Result<()> {
    sqlx::query(
        "UPDATE accounts SET sparte = $3, updated_at = now() \
         WHERE account_id = $1 AND tenant = $2 AND sparte IS DISTINCT FROM $3",
    )
    .bind(account_id)
    .bind(tenant)
    .bind(sparte)
    .execute(executor)
    .await
    .context("set_account_sparte")?;
    Ok(())
}

/// Link an account to its business partner (vertragd `kunden_nr`).
pub async fn set_account_kunden_nr(
    pool: &PgPool,
    malo_id: &str,
    mp_id: &str,
    tenant: &str,
    kunden_nr: &str,
) -> anyhow::Result<u64> {
    let r = sqlx::query(
        "UPDATE accounts SET kunden_nr = $1, updated_at = now() \
         WHERE malo_id = $2 AND mp_id = $3 AND tenant = $4 AND anonymized_at IS NULL",
    )
    .bind(kunden_nr)
    .bind(malo_id)
    .bind(mp_id)
    .bind(tenant)
    .execute(pool)
    .await
    .context("set_account_kunden_nr")?;
    Ok(r.rows_affected())
}

/// All accounts belonging to one business partner (cross-MaLo).
pub async fn list_accounts_by_bp(
    pool: &PgPool,
    tenant: &str,
    kunden_nr: &str,
) -> anyhow::Result<Vec<AccountRow>> {
    sqlx::query_as::<_, AccountRow>(
        "SELECT * FROM accounts WHERE tenant = $1 AND kunden_nr = $2 ORDER BY malo_id",
    )
    .bind(tenant)
    .bind(kunden_nr)
    .fetch_all(pool)
    .await
    .context("list_accounts_by_bp")
}

/// Consolidated balance across all of a business partner's accounts (ct).
pub async fn bp_consolidated_balance(
    pool: &PgPool,
    tenant: &str,
    kunden_nr: &str,
) -> anyhow::Result<i64> {
    let total: Option<i64> = sqlx::query_scalar(
        "SELECT SUM(balance_ct)::bigint FROM accounts WHERE tenant = $1 AND kunden_nr = $2",
    )
    .bind(tenant)
    .bind(kunden_nr)
    .fetch_one(pool)
    .await
    .context("bp_consolidated_balance")?;
    Ok(total.unwrap_or(0))
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateAccountRequest {
    pub iban: Option<String>,
    pub mandatsref: Option<String>,
    pub abschlag_ct: Option<i64>,
    pub billing_day: Option<i16>,
    /// Postal address (`PstlAdr`). Each part is `COALESCE`d, so an omitted part
    /// leaves the stored value alone — the same shape as every other field here.
    #[serde(default)]
    pub address: crate::sepa::AddressParts,
}

/// `PUT /api/v1/accounts/{malo_id}/verbraucher` — the § 13 BGB status as the
/// vertragd contract records it. `null` is „not recorded" and clears a status
/// an earlier contract on the MaLo set; the field is required, so an empty body
/// cannot be read as either.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SetVerbraucherRequest {
    #[serde(deserialize_with = "present")]
    pub verbraucher: Option<Option<bool>>,
}

/// A field that is present — `null` included — deserializes to `Some`; a
/// missing one is refused by `SetVerbraucherRequest` having no default.
fn present<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Option<bool>>, D::Error> {
    Option::<bool>::deserialize(d).map(Some)
}

/// Write the account's § 13 BGB status — the one writer is vertragd's
/// contract command (Cedar `sync-verbraucher`), so the § 288 BGB rate and the
/// Abs. 5 Pauschale read the contract's fact and nothing else.
///
/// # Errors
///
/// Returns an error when the statement matches no row.
pub async fn set_verbraucher(
    executor: impl sqlx::PgExecutor<'_>,
    malo_id: &str,
    mp_id: &str,
    tenant: &str,
    verbraucher: Option<bool>,
) -> anyhow::Result<()> {
    let rows = sqlx::query(
        "UPDATE accounts SET verbraucher = $4, updated_at = now()
          WHERE malo_id = $1 AND mp_id = $2 AND tenant = $3",
    )
    .bind(malo_id)
    .bind(mp_id)
    .bind(tenant)
    .bind(verbraucher)
    .execute(executor)
    .await
    .context("set_verbraucher")?
    .rows_affected();
    if rows == 0 {
        anyhow::bail!("account not found: malo_id={malo_id} mp_id={mp_id} tenant={tenant}");
    }
    Ok(())
}

/// The lookup hash written alongside a new `accounts.iban`. `None` when the
/// request carries no IBAN, so the `COALESCE` leaves the stored hash alone.
fn account_iban_hash(iban: Option<&str>, iban_key: Option<&[u8; 32]>) -> Option<String> {
    iban.map(|iban| crate::ledger::iban_hash(iban_key, iban))
}

/// Update the payment and address details of one account.
///
/// `(malo_id, mp_id)` is **not** a key. `accounts` is keyed on `account_id`
/// and carries only non-unique indexes over those two columns, so the pair
/// matches a row in every tenant holding that Marktlokation. The tenant
/// predicate is what makes this statement address one account, and what it
/// writes is the IBAN, the Mandatsreferenz and the Abschlag — a redirected
/// direct debit is the failure mode.
///
/// A tenant-scoped read by the caller beforehand is not a substitute: the read
/// proves the row exists in this tenant, not that it is the only row the
/// `UPDATE` reaches. This is the single entry point for that reason — an
/// untenanted twin is indistinguishable from it at the call site.
///
/// # Errors
///
/// Returns an error when the statement matches no row, so a caller cannot read
/// „nothing happened" as success.
pub async fn update_account_tenanted(
    executor: impl sqlx::PgExecutor<'_>,
    malo_id: &str,
    mp_id: &str,
    tenant: &str,
    iban_key: Option<&[u8; 32]>,
    req: UpdateAccountRequest,
) -> anyhow::Result<()> {
    let iban_hash = account_iban_hash(req.iban.as_deref(), iban_key);
    let rows_affected = sqlx::query(
        r"UPDATE accounts SET
              iban        = COALESCE($4, iban),
              iban_hash   = COALESCE($8, iban_hash),
              mandatsref  = COALESCE($5, mandatsref),
              abschlag_ct = COALESCE($6, abschlag_ct),
              billing_day = COALESCE($7, billing_day),
              addr_town            = COALESCE($9,  addr_town),
              addr_country         = COALESCE($10, addr_country),
              addr_street          = COALESCE($11, addr_street),
              addr_building_number = COALESCE($12, addr_building_number),
              addr_post_code       = COALESCE($13, addr_post_code),
              addr_country_subdivision = COALESCE($14, addr_country_subdivision),
              updated_at  = now()
          WHERE malo_id = $1 AND mp_id = $2 AND tenant = $3 AND anonymized_at IS NULL",
    )
    .bind(malo_id)
    .bind(mp_id)
    .bind(tenant)
    .bind(req.iban)
    .bind(req.mandatsref)
    .bind(req.abschlag_ct)
    .bind(req.billing_day)
    .bind(iban_hash)
    .bind(req.address.town)
    .bind(req.address.country)
    .bind(req.address.street)
    .bind(req.address.building_number)
    .bind(req.address.post_code)
    .bind(req.address.country_subdivision)
    .execute(executor)
    .await
    .context("update_account_tenanted")?
    .rows_affected();

    if rows_affected == 0 {
        anyhow::bail!("account not found: malo_id={malo_id} mp_id={mp_id} tenant={tenant}");
    }
    Ok(())
}

/// Check whether a Jahresabschluss has already been posted for this MaLo in this year.
/// Returns `Some(zahlbetrag_ct)` when already settled, `None` when not yet processed.
pub async fn jahresabschluss_already_settled(
    pool: &PgPool,
    tenant: &str,
    malo_id: &str,
    billing_year: i16,
) -> anyhow::Result<Option<i64>> {
    sqlx::query_scalar::<_, i64>(
        "SELECT zahlbetrag_ct FROM jahresabschluss_runs \
         WHERE tenant = $1 AND malo_id = $2 AND billing_year = $3 LIMIT 1",
    )
    .bind(tenant)
    .bind(malo_id)
    .bind(billing_year)
    .fetch_optional(pool)
    .await
    .context("jahresabschluss_already_settled")
}

/// Record a completed Jahresabschluss for idempotency.
#[expect(
    clippy::too_many_arguments,
    reason = "each argument is a separate input of this operation; a parameter struct would exist for this one call"
)]
pub async fn record_jahresabschluss(
    executor: impl sqlx::PgExecutor<'_>,
    tenant: &str,
    malo_id: &str,
    billing_year: i16,
    annual_bill_ct: i64,
    sum_abschlage_ct: i64,
    zahlbetrag_ct: i64,
    ledger_entry_id: Option<Uuid>,
    refund_pain001_xml: Option<&str>,
) -> anyhow::Result<Option<Uuid>> {
    sqlx::query_scalar(
        "INSERT INTO jahresabschluss_runs
             (tenant, malo_id, billing_year, annual_bill_ct, sum_abschlage_ct, zahlbetrag_ct, ledger_entry_id, refund_pain001_xml)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
         ON CONFLICT (tenant, malo_id, billing_year) DO NOTHING RETURNING id",
    )
    .bind(tenant)
    .bind(malo_id)
    .bind(billing_year)
    .bind(annual_bill_ct)
    .bind(sum_abschlage_ct)
    .bind(zahlbetrag_ct)
    .bind(ledger_entry_id)
    .bind(refund_pain001_xml)
    .fetch_optional(executor)
    .await
    .context("record_jahresabschluss")
}

/// A pain.008 for this collection date has already gone to the bank.
///
/// Returned by [`persist_sepa_collection`] rather than swallowed, so a caller
/// that would have gone on to dispatch stops instead of treating a stale run as
/// its own.
#[derive(Debug, Clone, Copy, thiserror::Error)]
#[error(
    "SEPA collection run {run_id} for {collection_date} has already been dispatched; \
     its stored pain.008 and entries are the record of what the bank received and \
     must not be rebuilt"
)]
pub struct SepaRunAlreadyDispatched {
    /// The run that is already out.
    pub run_id: Uuid,
    /// Its collection date.
    pub collection_date: time::Date,
}

/// Persist a SEPA pain.008 batch — the run row **and** what it collected.
///
/// Inserts into `sepa_collection_runs` and one `sepa_collection_entries` row per
/// mandate, in one transaction. A run that is still `PENDING` for the same
/// `(tenant, collection_date)` is regenerated in place, so a rebuilt batch
/// cannot leave a stale entry claiming to have been collected. Returns the
/// run's ID.
///
/// The entry rows are what later attributes a bank reply: a pain.002 rejection
/// names an `EndToEndId`, a camt booking names a `PmtInfId` in its `Btch` block,
/// and a pain.007 reversal must restate the original amount and mandate exactly
/// as submitted.
///
/// # A dispatched run is frozen
///
/// Once `dispatch_status = 'DISPATCHED'` the pain.008 has left for the bank, and
/// the stored XML and entries are the only record of what was submitted. Letting
/// a later rebuild overwrite them makes the rows disagree with the file the bank
/// holds — a mandate added or an Abschlag changed since then, and the rejection
/// that comes back names an `EndToEndId` no row carries any more, so a
/// receivable stays open with nothing pointing at it.
///
/// [`LOCK_SEPA_N5`] keeps two replicas from racing here in the first place; this
/// is the guard that survives a lost lock or a same-day restart, and it refuses
/// rather than silently no-ops so the caller does not treat a stale run as
/// freshly built.
///
/// # Errors
///
/// [`SepaRunAlreadyDispatched`] when a run for `(tenant, collection_date)` has
/// already gone out, plus the usual storage errors.
pub async fn persist_sepa_collection(
    pool: &PgPool,
    tenant: &str,
    collection_date: time::Date,
    run: &crate::sepa::Pain008Run,
) -> anyhow::Result<Uuid> {
    let mut tx = pool
        .begin()
        .await
        .context("persist_sepa_collection: begin")?;
    // `FOR UPDATE`: the check and the write have to be one decision, or two
    // builders both read `PENDING` and both proceed.
    let existing: Option<(Uuid, String)> = sqlx::query_as(
        "SELECT run_id, dispatch_status FROM sepa_collection_runs
         WHERE tenant = $1 AND collection_date = $2 FOR UPDATE",
    )
    .bind(tenant)
    .bind(collection_date)
    .fetch_optional(&mut *tx)
    .await
    .context("persist_sepa_collection: lock existing run")?;
    if let Some((run_id, status)) = &existing
        && status == "DISPATCHED"
    {
        return Err(SepaRunAlreadyDispatched {
            run_id: *run_id,
            collection_date,
        }
        .into());
    }
    let row = sqlx::query(
        r"INSERT INTO sepa_collection_runs
              (tenant, collection_date, msg_id, pain008_xml, total_ct, mandate_count)
          VALUES ($1, $2, $3, $4, $5, $6)
          ON CONFLICT (tenant, collection_date) DO UPDATE
          SET msg_id         = EXCLUDED.msg_id,
              pain008_xml    = EXCLUDED.pain008_xml,
              total_ct       = EXCLUDED.total_ct,
              mandate_count  = EXCLUDED.mandate_count
          RETURNING run_id",
    )
    .bind(tenant)
    .bind(collection_date)
    .bind(&run.msg_id)
    .bind(&run.xml)
    .bind(run.total_ct)
    .bind(i32::try_from(run.entry_count).unwrap_or(i32::MAX))
    .fetch_one(&mut *tx)
    .await
    .context("persist_sepa_collection")?;
    let run_id: Uuid = row.try_get("run_id")?;

    sqlx::query("DELETE FROM sepa_collection_entries WHERE run_id = $1")
        .bind(run_id)
        .execute(&mut *tx)
        .await
        .context("persist_sepa_collection: clear entries")?;

    for entry in &run.entries {
        let inserted = sqlx::query(
            r"INSERT INTO sepa_collection_entries
                  (run_id, tenant, mandate_id, account_id, mandatsref, end_to_end_id,
                   payment_info_id, sequence_type, scheme, amount_ct)
              SELECT $1, $2, sm.mandate_id, sm.account_id, $4, $5, $6, $7,
                     sm.scheme, $8
              FROM sepa_mandates sm
              WHERE sm.mandate_id = $3",
        )
        .bind(run_id)
        .bind(tenant)
        .bind(entry.mandate_id)
        .bind(&entry.mandatsref)
        .bind(&entry.mandatsref) // EndToEndId == Mandatsreferenz
        .bind(&entry.payment_info_id)
        .bind(&entry.sequence_type)
        .bind(entry.amount_ct)
        .execute(&mut *tx)
        .await
        .context("persist_sepa_collection: entry")?
        .rows_affected();
        // The mandate was read moments ago to build the file, so this only
        // happens if it was deleted in between. Say so rather than leaving a
        // collection in the XML with no row to attribute a bank reply to.
        if inserted == 0 {
            tracing::warn!(
                mandate_id = %entry.mandate_id,
                mandatsref = %entry.mandatsref,
                "accountingd: collected mandate vanished between build and persist — \
                 its bank replies will be unattributable"
            );
        }
    }

    // EPC dormancy: the 36-month clock resets on **presentation**, so it is
    // stamped here — when the collection is written into the run — and not when
    // the bank confirms settlement. A mandate whose only recent collection was
    // rejected is still live, and stamping on settlement would retire it early.
    let presented: Vec<Uuid> = run.entries.iter().map(|e| e.mandate_id).collect();
    mark_mandates_presented(&mut *tx, tenant, &presented).await?;

    tx.commit()
        .await
        .context("persist_sepa_collection: commit")?;
    Ok(run_id)
}

/// One collected mandate, joined with everything a pain.007 reversal restates.
///
/// The IBAN, account holder and signature date come from `sepa_mandates` rather
/// than being duplicated on the entry row, so GDPR Art. 17 erasure keeps working
/// from one place — and a reversal for an erased mandate is correctly
/// impossible rather than built from a stale copy.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct CollectionEntryRow {
    pub entry_id: Uuid,
    pub run_id: Uuid,
    pub tenant: String,
    pub mandate_id: Option<Uuid>,
    pub account_id: Option<Uuid>,
    pub mandatsref: String,
    pub end_to_end_id: String,
    pub payment_info_id: String,
    pub sequence_type: String,
    /// `CORE` or `B2B`, as submitted. A pain.007 restates the original exactly,
    /// so it reads this rather than the mandate's current scheme.
    pub scheme: String,
    pub amount_ct: i64,
    pub status: String,
    pub status_reason: Option<String>,
    /// From `sepa_collection_runs`.
    pub msg_id: String,
    pub collection_date: Date,
    /// From `sepa_mandates` — `None` once the mandate row is gone.
    pub debtor_iban: Option<String>,
    pub debtor_bic: Option<String>,
    pub debtor_name: Option<String>,
    pub mandate_signed_at: Option<Date>,
    pub malo_id: Option<String>,
    pub mp_id: Option<String>,
}

const COLLECTION_ENTRY_SELECT: &str = r"
    SELECT ce.entry_id, ce.run_id, ce.tenant, ce.mandate_id, ce.account_id,
           ce.mandatsref, ce.end_to_end_id, ce.payment_info_id, ce.sequence_type,
           ce.scheme, ce.amount_ct, ce.status, ce.status_reason,
           r.msg_id, r.collection_date,
           sm.iban          AS debtor_iban,
           sm.bic           AS debtor_bic,
           sm.kontoinhaber  AS debtor_name,
           sm.signed_at     AS mandate_signed_at,
           a.malo_id, a.mp_id
    FROM sepa_collection_entries ce
    JOIN sepa_collection_runs r ON r.run_id = ce.run_id
    LEFT JOIN sepa_mandates sm  ON sm.mandate_id = ce.mandate_id
    LEFT JOIN accounts a        ON a.account_id = ce.account_id
";

/// Fetch one collected entry by its id.
pub async fn fetch_collection_entry(
    pool: &PgPool,
    entry_id: Uuid,
    tenant: &str,
) -> anyhow::Result<Option<CollectionEntryRow>> {
    sqlx::query_as::<_, CollectionEntryRow>(mako_service::sql::dynamic(format!(
        "{COLLECTION_ENTRY_SELECT} WHERE ce.entry_id = $1 AND ce.tenant = $2"
    )))
    .bind(entry_id)
    .bind(tenant)
    .fetch_optional(pool)
    .await
    .context("fetch_collection_entry")
}

/// Find the collected entry a bank reply refers to by its `EndToEndId`.
///
/// Newest first: the same Mandatsreferenz is reused every month, so a reply has
/// to attach to the most recent collection that carried it.
pub async fn find_collection_entry_by_e2e(
    pool: &PgPool,
    tenant: &str,
    end_to_end_id: &str,
) -> anyhow::Result<Option<CollectionEntryRow>> {
    sqlx::query_as::<_, CollectionEntryRow>(mako_service::sql::dynamic(format!(
        "{COLLECTION_ENTRY_SELECT} WHERE ce.tenant = $1 AND ce.end_to_end_id = $2 \
         ORDER BY r.collection_date DESC LIMIT 1"
    )))
    .bind(tenant)
    .bind(end_to_end_id)
    .fetch_optional(pool)
    .await
    .context("find_collection_entry_by_e2e")
}

// ── Resolving an incoming payment to a customer account ──────────────────────

/// The account an incoming bank transaction belongs to, and how it was found.
#[derive(Debug, Clone, Serialize)]
pub struct AccountMatch {
    pub account_id: Uuid,
    pub malo_id: String,
    pub mp_id: String,
    /// Which rung of the ladder matched — carried onto the CloudEvent so a
    /// reconciliation agent can tell a bank-asserted match from an inferred one.
    pub matched_by: &'static str,
}

/// Everything a bank transaction offers for identifying its payer.
#[derive(Debug, Clone, Copy, Default)]
pub struct PaymentClues<'a> {
    /// The counterparty IBAN the bank reported, already hashed.
    pub iban_hash: Option<&'a str>,
    /// `EndToEndId` — for a collection accountingd sent, this is the
    /// Mandatsreferenz coming straight back.
    pub end_to_end_id: Option<&'a str>,
    /// Verwendungszweck / `AddtlTxInf` — free text a human typed.
    pub remittance: Option<&'a str>,
}

/// Resolve an incoming payment to the account that owes the money.
///
/// Matching on the counterparty IBAN alone is the single biggest reconciliation
/// gap in a retail ledger: a customer paying from a spouse's account, an
/// employer's, or a second account they never told anyone about produces a
/// transaction with an IBAN nobody has on file. It books nowhere, and the
/// receivable stays open against a customer who has already paid.
///
/// The ladder runs strongest-first, and every rung below the first is an
/// *inference* — `matched_by` records which one, so a reconciliation agent can
/// treat them differently:
///
/// | Rung | Evidence | Why it is trusted this much |
/// |---|---|---|
/// | `iban` | the bank says whose account it is | the payment instrument itself |
/// | `end_to_end_id` | a reference accountingd generated and the bank echoed | machine-to-machine, no human typing |
/// | `remittance_token` | an exact Mandatsreferenz or MaLo-ID inside the free text | a human copied it correctly |
///
/// The free-text rung is deliberately **exact-token**, never substring: the
/// remittance is split on non-alphanumeric boundaries and the whole tokens are
/// looked up against the unique indexes. A `LIKE '%…%'` scan would match a
/// Mandatsreferenz that merely happens to be a prefix of another, and would
/// book a stranger's payment onto a customer's account.
///
/// # An ambiguous rung is skipped, not guessed
///
/// Every rung refuses when it names more than one account, and the ladder moves
/// on to the next. None of the three lookup keys is unique per account: one
/// household pays for its Strom and its Gas Marktlokation from a single IBAN, a
/// landlord pays for every unit from one, and an `EndToEndId` is unique only
/// per Einzugslauf. Taking the first row of such a match books the money onto
/// whichever account the query happened to return — and the receivable it was
/// meant for stays open, which is the failure this ladder exists to prevent.
/// Falling through is usually enough: the Verwendungszweck carries the
/// Mandatsreferenz or the MaLo-ID that separates the two.
pub async fn resolve_account_for_payment(
    pool: &PgPool,
    tenant: &str,
    clues: PaymentClues<'_>,
) -> anyhow::Result<Option<AccountMatch>> {
    // ── 1. The counterparty IBAN, as the bank reported it ────────────────────
    //
    // `acct_iban_hash` is not unique, and deliberately so: the same payer funds
    // every Marktlokation they hold. Two rows mean the bank has told us who
    // paid and not what for.
    if let Some(hash) = clues.iban_hash {
        let rows = sqlx::query_as::<_, (Uuid, String, String)>(
            "SELECT account_id, malo_id, mp_id FROM accounts \
             WHERE iban_hash = $1 AND tenant = $2 LIMIT 2",
        )
        .bind(hash)
        .bind(tenant)
        .fetch_all(pool)
        .await
        .context("resolve_account_for_payment: iban")?;
        if let Some(matched) = unique_match(rows, "iban", "the counterparty IBAN") {
            return Ok(Some(matched));
        }
    }

    // ── 2. The EndToEndId accountingd itself generated ───────────────────────
    //
    // A returned collection carries the Mandatsreferenz back verbatim, so this
    // is exact — and it is the rung that catches a Rückläufer debited from an
    // account whose IBAN has since changed.
    if let Some(e2e) = clues.end_to_end_id.filter(|s| !s.trim().is_empty()) {
        // `sce_e2e` is unique per `(tenant, end_to_end_id, run_id)`, so the same
        // reference can sit in two Einzugsläufe, and the `OR` additionally
        // admits a mandate whose Mandatsreferenz is that string. Either way,
        // two accounts is not an answer.
        let rows = sqlx::query_as::<_, (Uuid, String, String)>(
            r"SELECT DISTINCT a.account_id, a.malo_id, a.mp_id
              FROM accounts a
              WHERE a.tenant = $1 AND a.anonymized_at IS NULL
                AND (a.account_id IN (SELECT account_id FROM sepa_collection_entries
                                      WHERE tenant = $1 AND end_to_end_id = $2)
                  OR a.account_id IN (SELECT account_id FROM sepa_mandates
                                      WHERE tenant = $1 AND mandatsref = $2))
              LIMIT 2",
        )
        .bind(tenant)
        .bind(e2e.trim())
        .fetch_all(pool)
        .await
        .context("resolve_account_for_payment: end_to_end_id")?;
        if let Some(matched) = unique_match(rows, "end_to_end_id", "the EndToEndId") {
            return Ok(Some(matched));
        }
    }

    // ── 3. An exact identifier a human typed into the Verwendungszweck ───────
    let Some(text) = clues.remittance.filter(|s| !s.trim().is_empty()) else {
        return Ok(None);
    };
    let tokens = remittance_tokens(text);
    if tokens.is_empty() {
        return Ok(None);
    }
    let row = sqlx::query_as::<_, (Uuid, String, String)>(
        r"SELECT DISTINCT a.account_id, a.malo_id, a.mp_id
          FROM accounts a
          WHERE a.tenant = $1 AND a.anonymized_at IS NULL
            AND (a.malo_id = ANY($2)
              OR a.account_id IN (SELECT account_id FROM sepa_mandates
                                  WHERE tenant = $1 AND mandatsref_norm = ANY($2)))
          LIMIT 2",
    )
    .bind(tenant)
    .bind(&tokens)
    .fetch_all(pool)
    .await
    .context("resolve_account_for_payment: remittance")?;

    // Two accounts matching means the text named two customers — a batch
    // reference, or a token that is an identifier for one and noise for
    // another. Booking either would be a guess.
    Ok(unique_match(
        row,
        "remittance_token",
        "the Verwendungszweck",
    ))
}

/// The one account in `rows`, or `None` when the rung named none or several.
///
/// Several is the case worth naming: the rung matched, and its evidence does not
/// identify a single receivable. It is logged rather than booked, because the
/// ladder's next rung — or an operator — can still resolve it, and a payment
/// booked onto the wrong account of the right customer leaves a real receivable
/// open while showing a credit somewhere else.
fn unique_match(
    rows: Vec<(Uuid, String, String)>,
    matched_by: &'static str,
    evidence: &str,
) -> Option<AccountMatch> {
    match rows.len() {
        1 => {
            let (account_id, malo_id, mp_id) = rows.into_iter().next()?;
            Some(AccountMatch {
                account_id,
                malo_id,
                mp_id,
                matched_by,
            })
        }
        0 => None,
        n => {
            tracing::warn!(
                rung = matched_by,
                candidates = n,
                "accountingd: {evidence} names more than one account — not guessing, \
                 falling through to the next rung"
            );
            None
        }
    }
}

/// The number of adjacent words a single identifier may have been broken into.
///
/// `MND-000123` splits into two, `RF18 5390 0754 7034` into four. Beyond that a
/// run is a sentence, not an identifier, and every extra length multiplies the
/// candidate list for nothing.
const MAX_TOKEN_RUN: usize = 4;

/// The minimum length a candidate must have to be worth looking up.
///
/// Below four characters a token carries no identifying power and only widens
/// the lookup — `MND`, `Abs`, `07` match nothing anyone meant.
const MIN_TOKEN_LEN: usize = 4;

/// Split a Verwendungszweck into every whole identifier it could contain.
///
/// A customer keys an identifier back in however their bank's form lets them:
/// `MND-000123`, `MND 000123`, `mnd000123`. Splitting on non-alphanumerics alone
/// would produce `MND` and `000123` and match neither, so every **contiguous
/// run** of up to four words is also joined and offered as a
/// candidate. That is what makes `MND 000123` in the free text find the mandate
/// stored as `MND-000123`, whose `mandatsref_norm` is `MND000123`.
///
/// The candidates are matched by **equality** against the normalised columns,
/// never by `LIKE '%…%'`: a substring scan would match a Mandatsreferenz that
/// merely happens to be a prefix of another and book a stranger's payment onto
/// a customer's account.
#[must_use]
pub fn remittance_tokens(text: &str) -> Vec<String> {
    let words: Vec<String> = text
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|t| !t.is_empty())
        .map(str::to_ascii_uppercase)
        .collect();

    let mut out = Vec::new();
    for start in 0..words.len() {
        let mut joined = String::new();
        for word in words.iter().skip(start).take(MAX_TOKEN_RUN) {
            joined.push_str(word);
            if joined.len() >= MIN_TOKEN_LEN {
                out.push(joined.clone());
            }
        }
    }
    out.sort_unstable();
    out.dedup();
    out
}

/// One collected mandate, flattened for a listing.
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct CollectionEntrySummary {
    pub entry_id: Uuid,
    pub malo_id: Option<String>,
    pub mandatsref: String,
    pub end_to_end_id: String,
    pub payment_info_id: String,
    pub sequence_type: String,
    /// `CORE` or `B2B`, as submitted. A pain.007 restates the original exactly,
    /// so it reads this rather than the mandate's current scheme.
    pub scheme: String,
    pub amount_ct: i64,
    pub status: String,
    pub status_reason: Option<String>,
    pub collection_date: Date,
}

/// Collections across all runs, newest first, optionally filtered.
pub async fn list_collection_entries(
    pool: &PgPool,
    tenant: &str,
    status: Option<&str>,
    malo_id: Option<&str>,
    limit: i64,
) -> anyhow::Result<Vec<CollectionEntrySummary>> {
    sqlx::query_as::<_, CollectionEntrySummary>(
        r"SELECT ce.entry_id, a.malo_id, ce.mandatsref, ce.end_to_end_id,
                 ce.payment_info_id, ce.sequence_type, ce.scheme, ce.amount_ct,
                 ce.status, ce.status_reason, r.collection_date
          FROM sepa_collection_entries ce
          JOIN sepa_collection_runs r ON r.run_id = ce.run_id
          LEFT JOIN accounts a ON a.account_id = ce.account_id
          WHERE ce.tenant = $1
            AND ($2::text IS NULL OR ce.status = $2)
            AND ($3::text IS NULL OR a.malo_id = $3)
          ORDER BY r.collection_date DESC, ce.mandatsref
          LIMIT $4",
    )
    .bind(tenant)
    .bind(status)
    .bind(malo_id)
    .bind(limit)
    .fetch_all(pool)
    .await
    .context("list_collection_entries")
}

/// The collection states a given target may be reached from.
///
/// The old implementation hard-coded `status = 'SUBMITTED'` for every target,
/// which made two of the five documented states unreachable: a camt.054
/// Rückläufer is by definition an R-transaction *after settlement*, and a
/// pain.007 reverses a collection the bank has already booked — both act on a
/// `SETTLED` row, which the fixed guard never matched. The update then affected
/// nothing and said so only through a `bool` all three callers dropped, so the
/// reversal was recorded and announced while the collection it reversed stayed
/// `SETTLED`.
///
/// The guard itself is still needed — a late or replayed bank reply must not
/// walk a terminal state backwards — so it becomes a transition table instead
/// of a constant.
fn allowed_sources(target: &str) -> &'static [&'static str] {
    match target {
        // The bank refused the file: it never left, so only an in-flight
        // collection can become one.
        "REJECTED" => &["SUBMITTED"],
        // Settlement is the first reply to an in-flight collection.
        "SETTLED" => &["SUBMITTED"],
        // R-transactions land either way round: a Rückläufer usually follows a
        // settlement, but a camt can also arrive before any pain.002 did.
        "RETURNED" | "REVERSED" => &["SUBMITTED", "SETTLED"],
        // Unknown target: match nothing rather than move the row somewhere the
        // CHECK constraint would have to catch.
        _ => &[],
    }
}

/// Move one collection entry to `status`, if that transition is legal.
///
/// Returns `false` when the entry is already in a state `status` cannot be
/// reached from — a replayed pain.002, a Rückläufer for a collection that was
/// rejected outright, a second reversal. **Callers must act on `false`**: it is
/// not an error, but it does mean the thing they are about to record or
/// announce did not happen to this row.
pub async fn set_collection_entry_status(
    executor: impl sqlx::PgExecutor<'_>,
    entry_id: Uuid,
    status: &str,
    reason: Option<&str>,
) -> anyhow::Result<bool> {
    let sources = allowed_sources(status);
    if sources.is_empty() {
        anyhow::bail!("no legal transition to collection status {status:?}");
    }
    let r = sqlx::query(
        "UPDATE sepa_collection_entries
         SET status = $2, status_reason = $3, status_at = now()
         WHERE entry_id = $1 AND status = ANY($4)",
    )
    .bind(entry_id)
    .bind(status)
    .bind(reason)
    .bind(sources)
    .execute(executor)
    .await
    .context("set_collection_entry_status")?;
    Ok(r.rows_affected() > 0)
}

/// Mark every still-open collection of one submitted message as rejected.
///
/// A pain.002 can bounce a whole file with no per-transaction detail — a schema
/// fault, a creditor identity the bank refuses, a collection date it will not
/// accept. Without this every one of those collections sits at `SUBMITTED`
/// forever, waiting for money that is never coming. `msg_id` is the
/// `GrpHdr/MsgId` accountingd sent, which the report quotes as `OrgnlMsgId`.
///
/// Returns how many entries moved.
pub async fn reject_submitted_entries_of_run(
    pool: &PgPool,
    tenant: &str,
    msg_id: &str,
    reason: &str,
) -> anyhow::Result<usize> {
    let r = sqlx::query(
        "UPDATE sepa_collection_entries ce
         SET status = 'REJECTED', status_reason = $3, status_at = now()
         FROM sepa_collection_runs r
         WHERE r.run_id = ce.run_id
           AND ce.tenant = $1 AND r.msg_id = $2
           AND ce.status = 'SUBMITTED'",
    )
    .bind(tenant)
    .bind(msg_id)
    .bind(reason)
    .execute(pool)
    .await
    .context("reject_submitted_entries_of_run")?;
    Ok(usize::try_from(r.rows_affected()).unwrap_or(usize::MAX))
}

/// The same, for one `PmtInf` group the bank rejected without itemising it.
pub async fn reject_submitted_entries_of_group(
    pool: &PgPool,
    tenant: &str,
    payment_info_id: &str,
    reason: &str,
) -> anyhow::Result<usize> {
    let r = sqlx::query(
        "UPDATE sepa_collection_entries
         SET status = 'REJECTED', status_reason = $3, status_at = now()
         WHERE tenant = $1 AND payment_info_id = $2 AND status = 'SUBMITTED'",
    )
    .bind(tenant)
    .bind(payment_info_id)
    .bind(reason)
    .execute(pool)
    .await
    .context("reject_submitted_entries_of_group")?;
    Ok(usize::try_from(r.rows_affected()).unwrap_or(usize::MAX))
}

/// Record a generated pain.007 reversal.
#[expect(
    clippy::too_many_arguments,
    reason = "each argument is a separate input of this operation; a parameter struct would exist for this one call"
)]
pub async fn record_sepa_reversal(
    executor: impl sqlx::PgExecutor<'_>,
    tenant: &str,
    entry: &CollectionEntryRow,
    reversal: &crate::sepa::Pain007Reversal,
    reversed_amount_ct: i64,
    reason_code: &str,
    ledger_entry_id: Option<Uuid>,
    created_by: Option<&str>,
) -> anyhow::Result<Uuid> {
    let row = sqlx::query(
        r"INSERT INTO sepa_reversals
              (tenant, collection_entry_id, msg_id, original_msg_id,
               original_payment_info_id, original_end_to_end_id,
               original_amount_ct, reversed_amount_ct, reason_code,
               pain007_xml, ledger_entry_id, created_by)
          VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12)
          RETURNING reversal_id",
    )
    .bind(tenant)
    .bind(entry.entry_id)
    .bind(&reversal.msg_id)
    .bind(&entry.msg_id)
    .bind(&entry.payment_info_id)
    .bind(&entry.end_to_end_id)
    .bind(entry.amount_ct)
    .bind(reversed_amount_ct)
    .bind(reason_code)
    .bind(&reversal.xml)
    .bind(ledger_entry_id)
    .bind(created_by)
    .fetch_one(executor)
    .await
    .context("record_sepa_reversal")?;
    Ok(row.try_get("reversal_id")?)
}

/// One submitted pain.008 run, by id.
///
/// # Errors
///
/// Propagates the query failure.
pub async fn fetch_sepa_run(
    executor: impl sqlx::PgExecutor<'_>,
    run_id: Uuid,
    tenant: &str,
) -> anyhow::Result<Option<SepaRunRow>> {
    let row = sqlx::query(
        "SELECT run_id, msg_id, collection_date, dispatch_status, total_ct, mandate_count
           FROM sepa_collection_runs
          WHERE run_id = $1 AND tenant = $2",
    )
    .bind(run_id)
    .bind(tenant)
    .fetch_optional(executor)
    .await
    .context("fetch_sepa_run")?;
    row.map(|r| {
        Ok(SepaRunRow {
            run_id: r.try_get("run_id")?,
            msg_id: r.try_get("msg_id")?,
            collection_date: r.try_get("collection_date")?,
            dispatch_status: r.try_get("dispatch_status")?,
            total_ct: r.try_get("total_ct")?,
            mandate_count: r.try_get("mandate_count")?,
        })
    })
    .transpose()
}

/// One row of `sepa_collection_runs`.
#[derive(Debug, Clone, serde::Serialize)]
pub struct SepaRunRow {
    pub run_id: Uuid,
    /// `GrpHdr/MsgId` of the submitted pain.008 — what a camt.055 names as the
    /// original and a pain.002 quotes in `OrgnlMsgId`.
    pub msg_id: String,
    pub collection_date: Date,
    pub dispatch_status: String,
    pub total_ct: i64,
    pub mandate_count: i32,
}

/// One row of `sepa_recalls`, as an operator reads it back.
#[derive(Debug, Clone, serde::Serialize)]
pub struct RecallRow {
    pub recall_id: Uuid,
    pub run_id: Uuid,
    pub assignment_id: String,
    pub scope: String,
    pub reason_code: String,
    pub entry_count: i32,
    pub total_ct: Option<i64>,
    pub status: String,
    pub status_reason: Option<String>,
    #[serde(with = "time::serde::rfc3339::option")]
    pub resolved_at: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
}

/// The collection entries a recall names, for `RecallScope::Entries`.
#[derive(Debug, Clone)]
pub struct RecallTarget {
    pub entry_id: Uuid,
    pub end_to_end_id: String,
    pub payment_info_id: String,
    pub amount_ct: i64,
    pub status: String,
}

/// Every entry of a run that a recall could still stop.
///
/// Only `SUBMITTED` entries: a settled one is a pain.007's business and a
/// rejected one never moved money, so recalling either asks the bank to stop
/// something that is not in flight.
///
/// # Errors
///
/// Propagates the query failure.
pub async fn recallable_entries(
    executor: impl sqlx::PgExecutor<'_>,
    tenant: &str,
    run_id: Uuid,
) -> anyhow::Result<Vec<RecallTarget>> {
    let rows = sqlx::query(
        "SELECT entry_id, end_to_end_id, payment_info_id, amount_ct, status
           FROM sepa_collection_entries
          WHERE tenant = $1 AND run_id = $2
          ORDER BY payment_info_id, end_to_end_id",
    )
    .bind(tenant)
    .bind(run_id)
    .fetch_all(executor)
    .await
    .context("recallable_entries")?;
    rows.into_iter()
        .map(|r| {
            Ok(RecallTarget {
                entry_id: r.try_get("entry_id")?,
                end_to_end_id: r.try_get("end_to_end_id")?,
                payment_info_id: r.try_get("payment_info_id")?,
                amount_ct: r.try_get("amount_ct")?,
                status: r.try_get("status")?,
            })
        })
        .collect()
}

/// Record a camt.055 against the run it recalls.
///
/// # Errors
///
/// The unique index on `(tenant, assignment_id)` makes a replayed request a
/// conflict rather than a second case.
pub async fn record_sepa_recall(
    executor: impl sqlx::PgExecutor<'_>,
    tenant: &str,
    run_id: Uuid,
    recall: &crate::sepa::Camt055Recall,
    reason_code: &str,
    created_by: Option<&str>,
) -> anyhow::Result<Uuid> {
    let row = sqlx::query(
        r"INSERT INTO sepa_recalls
              (tenant, run_id, assignment_id, scope, reason_code,
               camt055_xml, entry_count, total_ct, created_by)
          VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9)
          RETURNING recall_id",
    )
    .bind(tenant)
    .bind(run_id)
    .bind(&recall.assignment_id)
    .bind(recall.scope)
    .bind(reason_code)
    .bind(&recall.xml)
    .bind(i32::try_from(recall.entry_count).unwrap_or(i32::MAX))
    .bind(recall.total_ct)
    .bind(created_by)
    .fetch_one(executor)
    .await
    .context("record_sepa_recall")?;
    Ok(row.try_get("recall_id")?)
}

/// Apply a camt.029 to the recall it resolves.
///
/// Returns the recall as it now stands, or `None` when no open recall carries
/// that `Assgnmt/Id` — an answer to a case this tenant never opened is not
/// something to guess at.
///
/// # Errors
///
/// Propagates the query failure.
pub async fn resolve_sepa_recall(
    executor: impl sqlx::PgExecutor<'_>,
    tenant: &str,
    assignment_id: &str,
    status: &str,
    status_reason: Option<&str>,
    camt029_xml: &str,
) -> anyhow::Result<Option<RecallRow>> {
    let row = sqlx::query(
        r"UPDATE sepa_recalls
             SET status        = $3,
                 status_reason = $4,
                 camt029_xml   = $5,
                 resolved_at   = now()
           WHERE tenant = $1 AND assignment_id = $2
          RETURNING recall_id, run_id, assignment_id, scope, reason_code,
                    entry_count, total_ct, status, status_reason, resolved_at, created_at",
    )
    .bind(tenant)
    .bind(assignment_id)
    .bind(status)
    .bind(status_reason)
    .bind(camt029_xml)
    .fetch_optional(executor)
    .await
    .context("resolve_sepa_recall")?;
    row.map(|r| {
        Ok(RecallRow {
            recall_id: r.try_get("recall_id")?,
            run_id: r.try_get("run_id")?,
            assignment_id: r.try_get("assignment_id")?,
            scope: r.try_get("scope")?,
            reason_code: r.try_get("reason_code")?,
            entry_count: r.try_get("entry_count")?,
            total_ct: r.try_get("total_ct")?,
            status: r.try_get("status")?,
            status_reason: r.try_get("status_reason")?,
            resolved_at: r.try_get("resolved_at")?,
            created_at: r.try_get("created_at")?,
        })
    })
    .transpose()
}

/// Close the collections an accepted recall stopped.
///
/// `RECALLED` and not `REJECTED`: a pain.002 rejection is the bank refusing the
/// collection, a recall is the creditor withdrawing it, and the two are settled
/// differently — only the second is the creditor's own act.
///
/// # Errors
///
/// Propagates the query failure.
pub async fn mark_entries_recalled(
    executor: impl sqlx::PgExecutor<'_>,
    tenant: &str,
    run_id: Uuid,
    end_to_end_ids: Option<&[String]>,
    reason: &str,
) -> anyhow::Result<u64> {
    let r = sqlx::query(
        r"UPDATE sepa_collection_entries
             SET status = 'RECALLED', status_reason = $4, status_at = now()
           WHERE tenant = $1 AND run_id = $2 AND status = 'SUBMITTED'
             AND ($3::text[] IS NULL OR end_to_end_id = ANY($3))",
    )
    .bind(tenant)
    .bind(run_id)
    .bind(end_to_end_ids)
    .bind(reason)
    .execute(executor)
    .await
    .context("mark_entries_recalled")?;
    Ok(r.rows_affected())
}

/// Atomically claim a SEPA collection run for dispatch.
///
/// Returns `true` only for the caller that flips the run from a non-dispatched
/// state to `DISPATCHED`; a second replica or a same-day restart gets `false`
/// and must NOT re-POST the pain.008 (which would double-collect at the bank).
pub async fn mark_sepa_collection_dispatched(
    executor: impl sqlx::PgExecutor<'_>,
    run_id: Uuid,
) -> anyhow::Result<bool> {
    let r = sqlx::query(
        "UPDATE sepa_collection_runs
         SET dispatch_status = 'DISPATCHED', dispatched_at = now()
         WHERE run_id = $1 AND dispatch_status != 'DISPATCHED'",
    )
    .bind(run_id)
    .execute(executor)
    .await
    .context("mark_sepa_collection_dispatched")?;
    Ok(r.rows_affected() > 0)
}

/// Append an entry to the account master-data audit log (§238 HGB traceability).
#[expect(
    clippy::too_many_arguments,
    reason = "each argument is a separate input of this operation; a parameter struct would exist for this one call"
)]
pub async fn log_account_audit(
    pool: &PgPool,
    account_id: Uuid,
    tenant: &str,
    malo_id: &str,
    operator_sub: Option<&str>,
    action: &str,
    old_values: Option<serde_json::Value>,
    new_values: Option<serde_json::Value>,
) -> anyhow::Result<()> {
    sqlx::query(
        "INSERT INTO account_audit_log
             (account_id, tenant, malo_id, operator_sub, action, old_values, new_values)
         VALUES ($1, $2, $3, $4, $5, $6, $7)",
    )
    .bind(account_id)
    .bind(tenant)
    .bind(malo_id)
    .bind(operator_sub)
    .bind(action)
    .bind(old_values)
    .bind(new_values)
    .execute(pool)
    .await
    .context("log_account_audit")?;
    Ok(())
}

/// Whether `account_id` is an **EEG plant account**: one an EEG settlement
/// receipt (`eeg_belege`) was booked to.
///
/// Read off the receipt chain rather than stored beside the account, so no
/// flag can disagree with the receipts. Such an account is the plant
/// operator's, credited for its feed-in; what the operator owes back of an
/// overpayment is a claim in the EEG chain (`GET /api/v1/eeg/rueckforderungen`),
/// never supply debt — no dunning case is opened on it, and with none the
/// §§ 41f/41g sequence never reaches it.
///
/// # Errors
///
/// Propagates database errors.
pub async fn is_eeg_anlagenkonto(
    exec: impl sqlx::PgExecutor<'_>,
    tenant: &str,
    account_id: Uuid,
) -> anyhow::Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM eeg_belege WHERE tenant = $1 AND account_id = $2)",
    )
    .bind(tenant)
    .bind(account_id)
    .fetch_one(exec)
    .await
    .context("is_eeg_anlagenkonto")
}

/// The accounts owing at least `min_balance_ct` — the Offene Posten.
///
/// An **EEG plant account** — one an EEG settlement receipt was booked to
/// ([`is_eeg_anlagenkonto`]) — is never listed: what a plant operator owes back
/// of an overpaid Vergütung or Marktprämie is no payment obligation from a
/// supply contract, and this list is what dunning works from. Such a claim is
/// served by `GET /api/v1/eeg/rueckforderungen`.
pub async fn list_overdue_accounts(
    pool: &PgPool,
    tenant: &str,
    min_balance_ct: i64,
    limit: i64,
) -> anyhow::Result<Vec<AccountRow>> {
    sqlx::query_as::<_, AccountRow>(
        r"SELECT a.* FROM accounts a
          WHERE a.tenant = $1 AND a.balance_ct >= $2
            AND NOT EXISTS (SELECT 1 FROM eeg_belege b
                            WHERE b.tenant = a.tenant AND b.account_id = a.account_id)
          ORDER BY a.balance_ct DESC
          LIMIT $3",
    )
    .bind(tenant)
    .bind(min_balance_ct)
    .bind(limit)
    .fetch_all(pool)
    .await
    .context("list_overdue_accounts")
}

// ── Vorauszahlung (BO4E typed advance-payment schedule) ───────────────────────

/// Store a canonical `rubo4e::current::Vorauszahlung` COM JSON for a MaLo account.
///
/// Also updates `abschlag_ct` from `vorauszahlung["betrag"]["wert"]` (EUR → ct)
/// so that the existing Abschlagslauf scheduler continues to work unchanged.
pub async fn upsert_vorauszahlung(
    pool: &PgPool,
    malo_id: &str,
    mp_id: &str,
    tenant: &str,
    vzahlung: serde_json::Value,
    abschlag_ct_override: Option<i64>,
) -> anyhow::Result<()> {
    let updated = sqlx::query(
        r"UPDATE accounts
          SET vorauszahlung = $4,
              abschlag_ct   = COALESCE($5, abschlag_ct),
              updated_at    = now()
          WHERE malo_id = $1 AND mp_id = $2 AND tenant = $3 AND anonymized_at IS NULL",
    )
    .bind(malo_id)
    .bind(mp_id)
    .bind(tenant)
    .bind(&vzahlung)
    .bind(abschlag_ct_override)
    .execute(pool)
    .await
    .context("upsert_vorauszahlung")?;
    anyhow::ensure!(updated.rows_affected() == 1, "no active account");
    Ok(())
}

/// Fetch the stored `Vorauszahlung` COM JSON for a MaLo account.
///
/// Returns `None` if no account exists or no `Vorauszahlung` has been stored.
/// Falls back to synthesising one from `abschlag_ct` when the column is NULL.
pub async fn fetch_vorauszahlung(
    pool: &PgPool,
    malo_id: &str,
    mp_id: &str,
    tenant: &str,
) -> anyhow::Result<Option<(serde_json::Value, i64)>> {
    let row = sqlx::query(
        r"SELECT vorauszahlung, abschlag_ct FROM accounts
          WHERE malo_id = $1 AND mp_id = $2 AND tenant = $3",
    )
    .bind(malo_id)
    .bind(mp_id)
    .bind(tenant)
    .fetch_optional(pool)
    .await
    .context("fetch_vorauszahlung")?;

    let Some(r) = row else { return Ok(None) };
    let abschlag_ct: i64 = r.try_get("abschlag_ct").unwrap_or(0);
    let vzahlung: Option<serde_json::Value> = r.try_get("vorauszahlung").unwrap_or(None);
    Ok(Some((
        vzahlung.unwrap_or(serde_json::Value::Null),
        abschlag_ct,
    )))
}

// ── Ledger entries ────────────────────────────────────────────────────────────

// Every money movement flows through `post_entry` above → the doubleentry
// ledger: balanced, immutable, provable and idempotent, with the balance cache
// set absolutely from the ledger.

/// One movement on a customer's Kontokorrent, for display — derived from the
/// doubleentry statement (the authoritative log), newest first.
#[derive(Debug, Serialize)]
pub struct LedgerLine {
    /// The doubleentry entry id.
    pub entry_id: Uuid,
    /// The Buchungsart (doubleentry `kind`), e.g. `RECHNUNG`, `ZAHLUNG`.
    pub entry_type: Option<String>,
    /// The Beleg the booking cites — a Rechnungsnummer, a bank reference.
    pub beleg: Option<String>,
    /// `"D"` (debit — increases the receivable) or `"C"` (credit).
    pub side: &'static str,
    /// The movement in minor units (always positive; `side` carries the sign).
    pub amount_ct: i64,
    /// Signed contribution to the balance (debit +, credit −).
    pub signed_ct: i64,
    /// The running balance (signed net) after this movement, in minor units.
    pub running_ct: i64,
    pub booking_date: Date,
}

/// A window onto the Kontokorrent: the movements, plus the balance they start
/// from.
///
/// A list of movements without its opening balance is not an account statement —
/// it cannot be added up to anything, and a customer reading a March
/// Kontoauszug that starts at zero is being told their February balance was
/// nil. `opening_ct + Σ signed_ct` is the last line's `running_ct`, which is
/// the arithmetic the page has to survive.
#[derive(Debug, Serialize)]
pub struct LedgerWindow {
    /// The signed balance the account carried into this window, in minor units.
    ///
    /// Two things folded together: what was booked before the query's period,
    /// and what the `limit` cut off the front of it.
    pub opening_ct: i64,
    /// The movements, newest first.
    pub lines: Vec<LedgerLine>,
}

/// The customer's Kontokorrent movements over `query`, newest first, with the
/// balance the window opens at.
///
/// `limit` caps the *tail* — the newest `limit` movements — and whatever it
/// drops is folded into `opening_ct` rather than lost, so a truncated page
/// still adds up.
pub async fn list_ledger(
    ledger: &PgLedger,
    pool: &PgPool,
    tenant: &str,
    mp_id: &str,
    malo_id: &str,
    query: &doubleentry::BalanceQuery,
    limit: i64,
) -> anyhow::Result<LedgerWindow> {
    use doubleentry::Side;
    let Some(statement) = ledger.statement(mp_id, malo_id, query).await? else {
        return Ok(LedgerWindow {
            opening_ct: 0,
            lines: Vec::new(),
        });
    };
    let cap = usize::try_from(limit.max(1)).unwrap_or(usize::MAX);
    let ct = |a: crate::ledger::Eur| i64::try_from(a.to_minor()).unwrap_or(0);
    let skip = statement.lines.len().saturating_sub(cap);
    // What the cap drops from the front is folded into the opening balance, so
    // a truncated page still adds up.
    let opening_ct = match skip.checked_sub(1) {
        Some(last_dropped) => ct(statement.lines[last_dropped].running.net()),
        None => ct(statement.opening.net()),
    };
    let tail = &statement.lines[skip..];
    let ids: Vec<Uuid> = tail
        .iter()
        .map(|l| crate::ledger::entry_uuid(l.entry))
        .collect();
    let described = crate::booking::describe(pool, tenant, &ids).await?;
    let mut lines: Vec<LedgerLine> = tail
        .iter()
        .map(|line| {
            let entry_id = crate::ledger::entry_uuid(line.entry);
            let (side, signed): (&'static str, i64) = match line.side {
                Side::Debit => ("D", ct(line.amount)),
                Side::Credit => ("C", -ct(line.amount)),
            };
            LedgerLine {
                entry_id,
                entry_type: described.get(&entry_id).map(|(art, _)| art.clone()),
                beleg: described
                    .get(&entry_id)
                    .and_then(|(_, beleg)| beleg.clone()),
                side,
                amount_ct: ct(line.amount),
                signed_ct: signed,
                running_ct: ct(line.running.net()),
                booking_date: line.booking_date,
            }
        })
        .collect();
    lines.reverse(); // newest first
    Ok(LedgerWindow { opening_ct, lines })
}

// ── SEPA mandates ─────────────────────────────────────────────────────────────

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct SepaMandateRow {
    pub mandate_id: Uuid,
    pub account_id: Uuid,
    pub tenant: String,
    pub iban: String,
    pub bic: Option<String>,
    pub kontoinhaber: Option<String>,
    pub mandatsref: String,
    pub sequence_type: String,
    /// `CORE` or `B2B`. Two different schemes, two different rulebooks: a CORE
    /// debtor has an unconditional 8-week refund right, a B2B debtor has none
    /// and their bank must hold the mandate. Collecting a B2B mandate as CORE
    /// hands the debtor a right their mandate does not carry.
    pub scheme: String,
    pub signed_at: Date,
    pub revoked_at: Option<Date>,
    /// EPC dormancy clock — see [`MANDATE_DORMANCY_MONTHS`].
    #[serde(with = "time::serde::rfc3339::option")]
    pub last_presented_at: Option<OffsetDateTime>,
    /// The account's BO4E Sparte, joined in — drives the ISO 20022 `Purp/Cd`
    /// on the collection. `None` for an account that has never been billed.
    pub sparte: Option<String>,
    /// `Dbtr/PstlAdr` parts — see [`SepaMandateRow::debtor_address`].
    pub debtor_town: Option<String>,
    pub debtor_country: Option<String>,
    pub debtor_street: Option<String>,
    pub debtor_building_number: Option<String>,
    pub debtor_post_code: Option<String>,
    pub debtor_country_subdivision: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}

impl SepaMandateRow {
    /// The debtor's postal address, as the pain.008 builder wants it.
    ///
    /// An empty set of parts emits no `PstlAdr` at all.
    #[must_use]
    pub fn debtor_address(&self) -> crate::sepa::AddressParts {
        crate::sepa::AddressParts {
            town: self.debtor_town.clone(),
            country: self.debtor_country.clone(),
            street: self.debtor_street.clone(),
            building_number: self.debtor_building_number.clone(),
            post_code: self.debtor_post_code.clone(),
            country_subdivision: self.debtor_country_subdivision.clone(),
        }
    }
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateMandateRequest {
    pub malo_id: String,
    pub lf_mp_id: String,
    pub iban: String,
    pub bic: Option<String>,
    pub kontoinhaber: Option<String>,
    pub mandatsref: String,
    /// `FRST` on a new mandate, then `RCUR` once one collection has cleared.
    ///
    /// Defaulted because the sequence is this service's to track across the
    /// mandate's life rather than a caller's input — `portald` omits it, so a
    /// required field would answer every customer-facing mandate registration
    /// with 422.
    #[serde(default = "default_sequence_type")]
    pub sequence_type: String,
    /// `CORE` (default) or `B2B`.
    ///
    /// Not a formatting detail. A CORE debtor has an unconditional 8-week refund
    /// right; a B2B debtor has none, and their bank must hold the mandate before
    /// a collection will clear. Collecting a B2B mandate under CORE — which is
    /// what happened while this was unmodelled and every group was hard-coded to
    /// CORE — grants the debtor a right their mandate does not carry.
    #[serde(default = "default_scheme")]
    pub scheme: String,
    pub signed_at: String,
    /// Debtor postal address (`Dbtr/PstlAdr`). Optional; once any part is set,
    /// `town` + `country` are required.
    #[serde(default)]
    pub debtor_address: crate::sepa::AddressParts,
}

fn default_scheme() -> String {
    "CORE".to_owned()
}

/// A mandate that has never been collected is `FRST`; `create_mandate` is the
/// only place a mandate is born, so this is the only correct starting value.
fn default_sequence_type() -> String {
    "FRST".to_owned()
}

pub async fn create_mandate(
    pool: &PgPool,
    tenant: &str,
    iban_key: Option<&[u8; 32]>,
    req: CreateMandateRequest,
) -> anyhow::Result<Uuid> {
    use time::format_description::well_known::Iso8601;
    let signed_at = Date::parse(&req.signed_at, &Iso8601::DEFAULT).context("parse signed_at")?;

    // The mandate and the account columns CAMT.054 matches on are one write.
    // Committed separately, a failure after the mandate row leaves a mandate
    // whose account carries no `iban_hash`, and an incoming payment for it goes
    // unmatched — the mandate looks present and the money does not arrive at it.
    let mut tx = pool.begin().await.context("begin create_mandate")?;

    // Look up account.
    let (account_id, erased) =
        upsert_account_state(&mut *tx, &req.malo_id, &req.lf_mp_id, tenant).await?;
    anyhow::ensure!(!erased, "account already anonymized");

    let row = sqlx::query(
        // ON CONFLICT on (tenant, mandatsref): unique per tenant, so two tenants
        // may use the same Mandatsreferenz without colliding.
        r"INSERT INTO sepa_mandates
              (account_id, tenant, iban, bic, kontoinhaber, mandatsref, sequence_type, scheme, signed_at,
               debtor_town, debtor_country, debtor_street, debtor_building_number,
               debtor_post_code, debtor_country_subdivision)
          VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15)
          ON CONFLICT (tenant, mandatsref) DO UPDATE
          SET iban = EXCLUDED.iban, bic = EXCLUDED.bic,
              kontoinhaber = EXCLUDED.kontoinhaber,
              sequence_type = EXCLUDED.sequence_type,
              scheme = EXCLUDED.scheme,
              signed_at = EXCLUDED.signed_at,
              debtor_town = EXCLUDED.debtor_town,
              debtor_country = EXCLUDED.debtor_country,
              debtor_street = EXCLUDED.debtor_street,
              debtor_building_number = EXCLUDED.debtor_building_number,
              debtor_post_code = EXCLUDED.debtor_post_code,
              debtor_country_subdivision = EXCLUDED.debtor_country_subdivision,
              updated_at = now()
          WHERE sepa_mandates.account_id = EXCLUDED.account_id
          RETURNING mandate_id",
    )
    .bind(account_id)
    .bind(tenant)
    .bind(&req.iban)
    .bind(&req.bic)
    .bind(&req.kontoinhaber)
    .bind(&req.mandatsref)
    .bind(&req.sequence_type)
    .bind(req.scheme.to_uppercase())
    .bind(signed_at)
    .bind(&req.debtor_address.town)
    .bind(&req.debtor_address.country)
    .bind(&req.debtor_address.street)
    .bind(&req.debtor_address.building_number)
    .bind(&req.debtor_address.post_code)
    .bind(&req.debtor_address.country_subdivision)
    .fetch_optional(&mut *tx)
    .await
    .context("create_mandate")?
    .context("mandate reference belongs to a different account")?;

    // Link iban + mandatsref to account for fast lookup. `iban_hash` is the key
    // CAMT.054 matching resolves the account by, so it must be written here too.
    sqlx::query(
        "UPDATE accounts SET iban = $4, iban_hash = $5, mandatsref = $6, updated_at = now()
         WHERE malo_id = $1 AND mp_id = $2 AND tenant = $3",
    )
    .bind(&req.malo_id)
    .bind(&req.lf_mp_id)
    .bind(tenant)
    .bind(&req.iban)
    .bind(crate::ledger::iban_hash(iban_key, &req.iban))
    .bind(&req.mandatsref)
    .execute(&mut *tx)
    .await
    .context("link mandate to account")?;

    let mandate_id: Uuid = row.try_get("mandate_id")?;
    tx.commit().await.context("commit create_mandate")?;
    Ok(mandate_id)
}

/// Mark a FRST mandate as successfully collected and transition it to RCUR.
///
/// Per SEPA SDD Core Rulebook: after the first successful direct debit collection
/// the mandate sequence type must change from FRST to RCUR for subsequent batches.
/// Called wherever a collection reaches `SETTLED` — a pain.002 acceptance or a
/// matching camt booking — which are the two things that make a first
/// collection *successful*. A rejection or a Rückläufer must not move it: the
/// next attempt is still the first one.
///
/// The `WHERE` clause carries the idempotency, so a replayed settlement is a
/// no-op rather than a second transition, and takes an executor so the caller
/// can keep it in the same transaction as the status change it follows.
pub async fn transition_mandate_to_rcur(
    pool: impl sqlx::PgExecutor<'_>,
    mandate_id: Uuid,
    tenant: &str,
) -> anyhow::Result<()> {
    sqlx::query(
        "UPDATE sepa_mandates
         SET sequence_type = 'RCUR',
             first_collected_at = COALESCE(first_collected_at, now()),
             updated_at = now()
         WHERE mandate_id = $1 AND tenant = $2 AND sequence_type = 'FRST' AND revoked_at IS NULL",
    )
    .bind(mandate_id)
    .bind(tenant)
    .execute(pool)
    .await
    .context("transition_mandate_to_rcur")?;
    Ok(())
}

pub async fn fetch_mandate(
    pool: &PgPool,
    mandate_id: Uuid,
    tenant: &str,
) -> anyhow::Result<Option<SepaMandateRow>> {
    sqlx::query_as::<_, SepaMandateRow>(
        "SELECT sm.*, a.sparte FROM sepa_mandates sm \
         JOIN accounts a ON a.account_id = sm.account_id \
         WHERE sm.mandate_id = $1 AND sm.tenant = $2",
    )
    .bind(mandate_id)
    .bind(tenant)
    .fetch_optional(pool)
    .await
    .context("fetch_mandate")
}

pub async fn list_active_mandates(
    pool: &PgPool,
    tenant: &str,
    limit: i64,
) -> anyhow::Result<Vec<SepaMandateRow>> {
    sqlx::query_as::<_, SepaMandateRow>(
        r"SELECT sm.*, a.sparte FROM sepa_mandates sm
          JOIN accounts a ON a.account_id = sm.account_id
          WHERE sm.revoked_at IS NULL AND a.tenant = $1
            -- EPC SDD Core Rulebook: a mandate unused for 36 consecutive months
            -- is dormant and may not be collected on. `last_presented_at IS NULL`
            -- is a mandate never yet used, which is not dormant — it is FRST.
            AND (sm.last_presented_at IS NULL
                 OR sm.last_presented_at > now() - INTERVAL '36 months')
          ORDER BY sm.updated_at DESC
          LIMIT $2",
    )
    .bind(tenant)
    .bind(limit)
    .fetch_all(pool)
    .await
    .context("list_active_mandates")
}

/// How long an unused SEPA mandate stays collectable (EPC SDD Core Rulebook).
pub const MANDATE_DORMANCY_MONTHS: i64 = 36;

/// Stamp the mandates a collection run just presented.
///
/// **Presentation, not settlement.** The rulebook resets the 36-month dormancy
/// clock on every presentation, including collections that are later rejected or
/// refunded — so a mandate whose only recent collection bounced is still live,
/// and stamping on settlement would retire it early.
///
/// # Errors
///
/// Propagates database errors.
pub async fn mark_mandates_presented(
    exec: impl sqlx::PgExecutor<'_>,
    tenant: &str,
    mandate_ids: &[Uuid],
) -> anyhow::Result<u64> {
    if mandate_ids.is_empty() {
        return Ok(0);
    }
    Ok(sqlx::query(
        "UPDATE sepa_mandates SET last_presented_at = now(), updated_at = now() \
         WHERE tenant = $1 AND mandate_id = ANY($2)",
    )
    .bind(tenant)
    .bind(mandate_ids)
    .execute(exec)
    .await
    .context("mark_mandates_presented")?
    .rows_affected())
}

/// Mandates at or approaching the 36-month dormancy limit.
///
/// `within_days` looks ahead: a mandate that will go dormant next month is worth
/// knowing about while the customer can still be asked for a new one. A mandate
/// past the limit is already uncollectable and must be cancelled — the banks do
/// not enforce this, so the first symptom of ignoring it is a rejected batch.
///
/// # Errors
///
/// Propagates database errors.
pub async fn list_dormant_mandates(
    pool: &PgPool,
    tenant: &str,
    within_days: i64,
) -> anyhow::Result<Vec<SepaMandateRow>> {
    sqlx::query_as::<_, SepaMandateRow>(
        r"SELECT sm.*, a.sparte FROM sepa_mandates sm
          JOIN accounts a ON a.account_id = sm.account_id
          WHERE sm.revoked_at IS NULL AND a.tenant = $1
            AND sm.last_presented_at IS NOT NULL
            AND sm.last_presented_at
                <= now() - make_interval(months => 36) + make_interval(days => $2::int)
          ORDER BY sm.last_presented_at",
    )
    .bind(tenant)
    .bind(within_days)
    .fetch_all(pool)
    .await
    .context("list_dormant_mandates")
}

// ── Dunning cases ─────────────────────────────────────────────────────────────

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct DunningCaseRow {
    pub id: Uuid,
    pub account_id: Uuid,
    pub tenant: String,
    pub stufe: i16,
    pub amount_due_ct: i64,
    #[serde(with = "time::serde::rfc3339")]
    pub issued_at: OffsetDateTime,
    pub due_date: Date,
    #[serde(with = "time::serde::rfc3339::option")]
    pub resolved_at: Option<OffsetDateTime>,
    pub sperrauftrag_ce_id: Option<String>,
    pub pending_evidence: Option<String>,
}

/// Open a dunning case at `stufe` on `account_id`.
///
/// Refuses an EEG plant account ([`is_eeg_anlagenkonto`]) in the same
/// statement that writes the case, so no caller can open one there: every
/// Mahnstufe 3 case feeds the §§ 41f/41g interruption of supply.
///
/// # Errors
///
/// An EEG plant account, or a database error.
pub async fn create_dunning_case(
    exec: impl sqlx::PgExecutor<'_>,
    account_id: Uuid,
    tenant: &str,
    stufe: i16,
    amount_due_ct: i64,
    due_date: Date,
) -> anyhow::Result<Uuid> {
    let row = sqlx::query(
        r"INSERT INTO dunning_cases (account_id, tenant, stufe, amount_due_ct, due_date)
          SELECT $1, $2, $3, $4, $5
           WHERE NOT EXISTS (SELECT 1 FROM eeg_belege b
                              WHERE b.tenant = $2 AND b.account_id = $1)
          RETURNING id",
    )
    .bind(account_id)
    .bind(tenant)
    .bind(stufe)
    .bind(amount_due_ct)
    .bind(due_date)
    .fetch_optional(exec)
    .await
    .context("create_dunning_case")?;
    let Some(row) = row else {
        anyhow::bail!(
            "account {account_id} is an EEG plant account; what its operator owes back is not dunned"
        );
    };
    Ok(row.try_get("id")?)
}

pub async fn resolve_dunning_case(
    executor: impl sqlx::PgExecutor<'_>,
    id: Uuid,
    tenant: &str,
) -> anyhow::Result<u64> {
    let r = sqlx::query(
        "UPDATE dunning_cases SET resolved_at = now() \
         WHERE id = $1 AND tenant = $2 AND resolved_at IS NULL",
    )
    .bind(id)
    .bind(tenant)
    .execute(executor)
    .await
    .context("resolve_dunning_case")?;
    Ok(r.rows_affected())
}

pub async fn list_open_dunning(
    pool: &PgPool,
    tenant: &str,
    limit: i64,
    reviewers: &[String],
) -> anyhow::Result<Vec<DunningCaseRow>> {
    let sql = format!(
        r"SELECT dc.*,
            CASE
                WHEN dc.entsperrauftrag_ce_id IS NOT NULL OR dc.suspension_not_executed_at IS NOT NULL THEN NULL
                WHEN dc.restoration_request IS NOT NULL THEN 'restoration_order_receipt'
                WHEN dc.execution_confirmed_at IS NOT NULL THEN 'restoration_instruction'
                WHEN dc.stand_down_at IS NOT NULL THEN 'addressed_suspension_outcome'
                WHEN dc.suspension_request IS NOT NULL AND dc.sperrauftrag_ce_id IS NULL THEN 'suspension_order_receipt'
                WHEN dc.sperrankuendigung_at IS NOT NULL AND announcement.delivered_at IS NULL THEN 'postal_announcement_delivery_receipt'
                WHEN dc.sperrauftrag_ce_id IS NULL AND announcement.delivered_at IS NOT NULL
                  AND NOT {CURRENT_APPROVAL} THEN 'suspension_approval'
                WHEN dc.sperrandrohung_at IS NOT NULL AND warning.delivered_at IS NULL THEN 'warning_delivery_receipt'
            END AS pending_evidence
          FROM dunning_cases dc JOIN accounts a ON a.tenant=dc.tenant AND a.account_id=dc.account_id
          LEFT JOIN dunning_notices warning ON warning.tenant=dc.tenant AND warning.case_id=dc.id AND warning.kind='warning' AND warning.queued_at=dc.sperrandrohung_at
          LEFT JOIN dunning_notices announcement ON announcement.tenant=dc.tenant AND announcement.case_id=dc.id AND announcement.kind='announcement' AND announcement.queued_at=dc.sperrankuendigung_at
          WHERE dc.tenant=$1 AND dc.resolved_at IS NULL
          ORDER BY dc.issued_at DESC
          LIMIT $2",
    );
    sqlx::query_as::<_, DunningCaseRow>(mako_service::sql::dynamic(sql))
        .bind(tenant)
        .bind(limit)
        .bind(reviewers)
        .fetch_all(pool)
        .await
        .context("list_open_dunning")
}

/// Returns all accounts that have an active SEPA mandate and a positive abschlag_ct.
/// Used by `run_sepa_collection` MCP tool to build the pain.008 XML.
pub async fn list_accounts_with_mandates(
    pool: &PgPool,
    tenant: &str,
) -> anyhow::Result<Vec<(SepaMandateRow, AccountRow)>> {
    // sqlx::FromRow cannot be used here because of the aliased columns;
    // use query_as with individual type mappings instead.
    let rows = sqlx::query(
        r"SELECT sm.mandate_id,
                 sm.account_id  AS sm_account_id,
                 sm.tenant      AS sm_tenant,
                 sm.iban, sm.bic, sm.kontoinhaber,
                 sm.mandatsref, sm.sequence_type, sm.scheme,
                 sm.signed_at, sm.revoked_at, sm.last_presented_at,
                 sm.debtor_town, sm.debtor_country, sm.debtor_street,
                 sm.debtor_building_number, sm.debtor_post_code,
                 sm.debtor_country_subdivision,
                 sm.updated_at  AS sm_updated_at,
                 a.sparte,
                 a.account_id, a.malo_id, a.mp_id, a.tenant,
                 a.kunden_nr,
                 a.iban         AS a_iban,
                 a.mandatsref   AS a_mandatsref,
                 a.abschlag_ct, a.abschlag_ust_satz, a.billing_day, a.balance_ct,
                 a.addr_town, a.addr_country, a.addr_street,
                 a.addr_building_number, a.addr_post_code,
                 a.addr_country_subdivision, a.verbraucher,
                 a.updated_at
          FROM sepa_mandates sm
          JOIN accounts a ON a.account_id = sm.account_id
          WHERE sm.revoked_at IS NULL
            AND a.tenant = $1
            AND a.abschlag_ct > 0
          ORDER BY a.malo_id",
    )
    .bind(tenant)
    .fetch_all(pool)
    .await
    .context("list_accounts_with_mandates")?;

    let mut out = Vec::with_capacity(rows.len());
    for r in rows {
        let mandate = SepaMandateRow {
            mandate_id: r.try_get("mandate_id")?,
            account_id: r.try_get("sm_account_id")?,
            tenant: r.try_get("sm_tenant")?,
            iban: r.try_get("iban")?,
            bic: r.try_get("bic")?,
            kontoinhaber: r.try_get("kontoinhaber")?,
            mandatsref: r.try_get("mandatsref")?,
            sequence_type: r.try_get("sequence_type")?,
            scheme: r.try_get("scheme")?,
            signed_at: r.try_get("signed_at")?,
            revoked_at: r.try_get("revoked_at")?,
            last_presented_at: r.try_get("last_presented_at")?,
            sparte: r.try_get("sparte")?,
            debtor_town: r.try_get("debtor_town")?,
            debtor_country: r.try_get("debtor_country")?,
            debtor_street: r.try_get("debtor_street")?,
            debtor_building_number: r.try_get("debtor_building_number")?,
            debtor_post_code: r.try_get("debtor_post_code")?,
            debtor_country_subdivision: r.try_get("debtor_country_subdivision")?,
            updated_at: r.try_get("sm_updated_at")?,
        };
        let account = AccountRow {
            account_id: r.try_get("account_id")?,
            malo_id: r.try_get("malo_id")?,
            mp_id: r.try_get("mp_id")?,
            tenant: r.try_get("tenant")?,
            kunden_nr: r.try_get("kunden_nr").ok(),
            iban: r.try_get("a_iban")?,
            mandatsref: r.try_get("a_mandatsref")?,
            abschlag_ct: r.try_get("abschlag_ct")?,
            abschlag_ust_satz: r.try_get("abschlag_ust_satz")?,
            billing_day: r.try_get("billing_day")?,
            balance_ct: r.try_get("balance_ct")?,
            verbraucher: r.try_get("verbraucher")?,
            addr_town: r.try_get("addr_town")?,
            addr_country: r.try_get("addr_country")?,
            addr_street: r.try_get("addr_street")?,
            addr_building_number: r.try_get("addr_building_number")?,
            addr_post_code: r.try_get("addr_post_code")?,
            addr_country_subdivision: r.try_get("addr_country_subdivision")?,
            updated_at: r.try_get("updated_at")?,
        };
        out.push((mandate, account));
    }
    Ok(out)
}

/// Find all accounts where `billing_day` matches `day_of_month` and `abschlag_ct > 0`.
/// Used by `run_abschlag_cycle` to process monthly advance payments.
pub async fn find_accounts_due(
    pool: &PgPool,
    tenant: &str,
    day_of_month: i16,
) -> anyhow::Result<Vec<AccountRow>> {
    sqlx::query_as::<_, AccountRow>(
        // `SELECT *`, like every other `AccountRow` query: the derived `FromRow`
        // reads every field of the struct, so an enumerated list that omits one
        // is a `ColumnNotFound` at decode time rather than a compile error —
        // and this query feeds the monthly Abschlagslauf.
        r"SELECT * FROM accounts
          WHERE tenant = $1
            AND billing_day = $2
            AND abschlag_ct > 0",
    )
    .bind(tenant)
    .bind(day_of_month)
    .fetch_all(pool)
    .await
    .context("find_accounts_due")
}

/// Find all accounts with an active SEPA mandate whose `billing_day` matches
/// the given day-of-month.
///
/// Used by the N-5 SEPA pre-notification scheduler: call with
/// `day_of_month = (today + 5).day()` to find accounts for which a
/// pre-notification must be sent 5 banking days in advance.
pub async fn find_accounts_due_for_sepa(
    pool: &PgPool,
    tenant: &str,
    billing_day: i16,
) -> anyhow::Result<Vec<(SepaMandateRow, AccountRow)>> {
    let rows = sqlx::query(
        r"SELECT sm.mandate_id,
                 sm.account_id  AS sm_account_id,
                 sm.tenant      AS sm_tenant,
                 sm.iban, sm.bic, sm.kontoinhaber,
                 sm.mandatsref, sm.sequence_type, sm.scheme,
                 sm.signed_at, sm.revoked_at, sm.last_presented_at,
                 sm.debtor_town, sm.debtor_country, sm.debtor_street,
                 sm.debtor_building_number, sm.debtor_post_code,
                 sm.debtor_country_subdivision,
                 sm.updated_at  AS sm_updated_at,
                 a.sparte,
                 a.account_id, a.malo_id, a.mp_id, a.tenant,
                 a.kunden_nr,
                 a.iban         AS a_iban,
                 a.mandatsref   AS a_mandatsref,
                 a.abschlag_ct, a.abschlag_ust_satz, a.billing_day, a.balance_ct,
                 a.addr_town, a.addr_country, a.addr_street,
                 a.addr_building_number, a.addr_post_code,
                 a.addr_country_subdivision, a.verbraucher,
                 a.updated_at
          FROM sepa_mandates sm
          JOIN accounts a ON a.account_id = sm.account_id
          WHERE sm.revoked_at IS NULL
            AND a.tenant = $1
            AND a.billing_day = $2
            AND a.abschlag_ct > 0
          ORDER BY a.malo_id",
    )
    .bind(tenant)
    .bind(billing_day)
    .fetch_all(pool)
    .await
    .context("find_accounts_due_for_sepa")?;

    let mut out = Vec::with_capacity(rows.len());
    for r in rows {
        let mandate = SepaMandateRow {
            mandate_id: r.try_get("mandate_id")?,
            account_id: r.try_get("sm_account_id")?,
            tenant: r.try_get("sm_tenant")?,
            iban: r.try_get("iban")?,
            bic: r.try_get("bic")?,
            kontoinhaber: r.try_get("kontoinhaber")?,
            mandatsref: r.try_get("mandatsref")?,
            sequence_type: r.try_get("sequence_type")?,
            scheme: r.try_get("scheme")?,
            signed_at: r.try_get("signed_at")?,
            revoked_at: r.try_get("revoked_at")?,
            last_presented_at: r.try_get("last_presented_at")?,
            sparte: r.try_get("sparte")?,
            debtor_town: r.try_get("debtor_town")?,
            debtor_country: r.try_get("debtor_country")?,
            debtor_street: r.try_get("debtor_street")?,
            debtor_building_number: r.try_get("debtor_building_number")?,
            debtor_post_code: r.try_get("debtor_post_code")?,
            debtor_country_subdivision: r.try_get("debtor_country_subdivision")?,
            updated_at: r.try_get("sm_updated_at")?,
        };
        let account = AccountRow {
            account_id: r.try_get("account_id")?,
            malo_id: r.try_get("malo_id")?,
            mp_id: r.try_get("mp_id")?,
            tenant: r.try_get("tenant")?,
            kunden_nr: r.try_get("kunden_nr").ok(),
            iban: r.try_get("a_iban")?,
            mandatsref: r.try_get("a_mandatsref")?,
            abschlag_ct: r.try_get("abschlag_ct")?,
            abschlag_ust_satz: r.try_get("abschlag_ust_satz")?,
            billing_day: r.try_get("billing_day")?,
            balance_ct: r.try_get("balance_ct")?,
            verbraucher: r.try_get("verbraucher")?,
            addr_town: r.try_get("addr_town")?,
            addr_country: r.try_get("addr_country")?,
            addr_street: r.try_get("addr_street")?,
            addr_building_number: r.try_get("addr_building_number")?,
            addr_post_code: r.try_get("addr_post_code")?,
            addr_country_subdivision: r.try_get("addr_country_subdivision")?,
            updated_at: r.try_get("updated_at")?,
        };
        out.push((mandate, account));
    }
    Ok(out)
}

/// Compute period-end Abgrenzung (accruals) for § 250 HGB.
///
/// Returns:
/// - `prap_ct`: **Passive Rechnungsabgrenzung** — the credit balance of
///   *Erhaltene Anzahlungen*, i.e. advances demanded and not yet absorbed by a
///   settling invoice. Read from the ledger, not proxied from customer credit
///   balances: a Kontokorrent in credit can equally be a Gutschrift or an
///   overpayment, neither of which is deferred revenue.
/// - `abschlag_total_ct`: the monthly Abschlag commitment across active accounts.
/// - `accounts_with_advance`: how many accounts carry one.
///
/// The ERP books `pRAP = prap_ct` (liability) at the period-end cutoff.
/// Forderungen aus unbillierten Leistungen (aRAP) need edmd Lastgang data and
/// are the ERP billing system's to compute.
///
/// # Errors
///
/// Propagates ledger and database errors.
pub async fn compute_abgrenzung(
    ledger: &PgLedger,
    pool: &PgPool,
    tenant: &str,
) -> anyhow::Result<(i64, i64, i64)> {
    // The Anzahlungen account is a liability: credits exceed debits while
    // advances are outstanding, so its `net_ct` (debits − credits) is negative
    // and the pRAP is its magnitude. A debit balance would mean more was
    // discharged than demanded, which is not a deferral — hence `max(0)`.
    let prap = ledger
        .trial_balance()
        .await?
        .into_iter()
        .find(|line| line.account.ends_with("ErhalteneAnzahlungen"))
        .map_or(0, |line| (-line.net_ct).max(0));

    let row = sqlx::query(
        r"SELECT
            COALESCE(SUM(CASE WHEN abschlag_ct > 0 THEN abschlag_ct ELSE 0 END), 0)::bigint AS abschlag_total_ct,
            COUNT(*) FILTER (WHERE abschlag_ct > 0) AS accounts_with_advance
          FROM accounts
          WHERE tenant = $1",
    )
    .bind(tenant)
    .fetch_one(pool)
    .await
    .context("compute_abgrenzung")?;

    let total: i64 = row.try_get("abschlag_total_ct")?;
    let count: i64 = row.try_get("accounts_with_advance")?;
    Ok((prap, total, count))
}

// ── Balance reconciliation ────────────────────────────────────────────────────

/// Result of a balance integrity check for one account.
#[derive(Debug, Serialize)]
pub struct BalanceReconcileResult {
    pub account_id: Uuid,
    pub malo_id: String,
    /// Cached balance from `accounts.balance_ct`.
    pub cached_balance_ct: i64,
    /// Recomputed balance from `SUM(ledger_entries.amount_ct)`.
    pub recomputed_balance_ct: i64,
    /// `true` when cached matches recomputed.
    pub is_consistent: bool,
    /// Difference (cached − recomputed); non-zero indicates cache drift.
    pub drift_ct: i64,
}

/// Check whether `accounts.balance_ct` matches `SUM(ledger_entries.amount_ct)`.
///
/// This function is the  for balance cache drift detection.
///
/// ## Why the cache can drift
///
/// `balance_ct` is updated inside the same transaction as each ledger write
/// (`SELECT FOR UPDATE` + UPDATE). A crash between INSERT and UPDATE would
/// leave the cache stale. Periodic reconciliation detects this silently.
///
/// ## Usage
///
/// ```text
/// POST /api/v1/accounts/{malo_id}/reconcile  — check + optionally repair
/// ```
///
/// Returns the drift_ct. When `repair = true`, resets `balance_ct` to the
/// recomputed value inside a transaction (safe for production).
pub async fn reconcile_balance(
    ledger: &PgLedger,
    pool: &PgPool,
    malo_id: &str,
    mp_id: &str,
    tenant: &str,
    repair: bool,
) -> anyhow::Result<BalanceReconcileResult> {
    // The authoritative balance is the doubleentry Kontokorrent net.
    let recomputed = ledger.balance_ct(mp_id, malo_id).await?;

    let acct = sqlx::query(
        "SELECT account_id, balance_ct FROM accounts \
         WHERE malo_id = $1 AND mp_id = $2 AND tenant = $3",
    )
    .bind(malo_id)
    .bind(mp_id)
    .bind(tenant)
    .fetch_optional(pool)
    .await
    .context("reconcile: fetch account")?;

    let Some(row) = acct else {
        anyhow::bail!("account not found for reconciliation");
    };
    let account_id: Uuid = row.try_get("account_id")?;
    let cached: i64 = row.try_get("balance_ct")?;
    let drift = cached - recomputed;

    if drift != 0 {
        tracing::warn!(
            account_id = %account_id,
            malo_id,
            cached_ct = cached,
            recomputed_ct = recomputed,
            drift_ct = drift,
            "accountingd: balance cache drift vs. doubleentry ledger detected"
        );

        if repair {
            sqlx::query(
                "UPDATE accounts SET balance_ct = $2, updated_at = now() \
                 WHERE account_id = $1 AND tenant = $3",
            )
            .bind(account_id)
            .bind(recomputed)
            .bind(tenant)
            .execute(pool)
            .await
            .context("reconcile: repair balance")?;
            tracing::info!(account_id = %account_id, "accountingd: balance cache repaired from ledger");
        }
    }

    Ok(BalanceReconcileResult {
        account_id,
        malo_id: malo_id.to_owned(),
        cached_balance_ct: cached,
        recomputed_balance_ct: recomputed,
        is_consistent: drift == 0,
        drift_ct: drift,
    })
}

// ── Open-item management ────────────────────────────────────────────────

/// The customer's authoritative **Offene Posten** — open debit items (invoices,
/// fees) with a positive residual after recorded FIFO clearings (§ 252 HGB
/// per-receivable tracking). Clearings are recorded on every post, so this
/// reflects what has actually been paid, not a gross list.
pub async fn list_open_items(
    ledger: &PgLedger,
    mp_id: &str,
    malo_id: &str,
) -> anyhow::Result<Vec<crate::ledger::OpenReceivable>> {
    Ok(ledger.open_receivables(mp_id, malo_id).await?)
}

// ── GDPR Art. 17 anonymization ─────────────────────────────────────────

/// Result of a GDPR anonymization operation.
#[derive(Debug, Serialize)]
pub struct AnonymizeResult {
    pub account_id: Uuid,
    pub malo_id: String,
    /// Fields that were anonymized.
    pub anonymized_fields: Vec<String>,
    /// Timestamp of anonymization.
    #[serde(with = "time::serde::rfc3339")]
    pub anonymized_at: OffsetDateTime,
}

/// Remove live account and payment links while preserving ledger and payout evidence.
pub async fn anonymize_account(
    pool: &PgPool,
    account_id: Uuid,
    tenant: &str,
    requested_by: &str,
    legal_basis: &str,
) -> anyhow::Result<AnonymizeResult> {
    let mut tx = pool.begin().await.context("anonymize: begin tx")?;
    let acct = sqlx::query(
        "SELECT account_id, malo_id, anonymized_at \
         FROM accounts WHERE account_id = $1 AND tenant = $2 FOR UPDATE",
    )
    .bind(account_id)
    .bind(tenant)
    .fetch_optional(&mut *tx)
    .await
    .context("anonymize: fetch account")?;

    let Some(row) = acct else {
        anyhow::bail!("account not found");
    };
    let malo_id: String = row.try_get("malo_id")?;
    let already: Option<OffsetDateTime> = row.try_get("anonymized_at")?;
    if already.is_some() {
        anyhow::bail!("account already anonymized");
    }

    let anonymized_at = OffsetDateTime::now_utc();
    // A postal address is personal data in its own right — mako stores one
    // for `PstlAdr`, so erasure has to reach it. The address *snapshots*
    // on `eeg_payout_orders` are deliberately left alone: they are part of a
    // Buchungsbeleg and carry the statutory retention the ledger entries do.
    let anonymized_fields = serde_json::json!([
        "accounts.iban",
        "accounts.iban_hash",
        "accounts.iban_encrypted",
        "accounts.kunden_nr",
        "accounts.mandatsref",
        "accounts.zahlungsinformation",
        "accounts.vorauszahlung",
        "accounts.addr_*",
        "sepa_mandates.iban",
        "sepa_mandates.kontoinhaber",
        "sepa_mandates.bic",
        "sepa_mandates.debtor_*",
        "eeg_belege.bank_iban",
        "eeg_belege.zahlungsempfaenger",
        "eeg_belege.creditor_*"
    ]);

    sqlx::query(
        "UPDATE accounts
         SET iban               = NULL,
             iban_hash          = NULL,
             iban_encrypted     = false,
             kunden_nr          = NULL,
             mandatsref         = NULL,
             zahlungsinformation = NULL,
             vorauszahlung      = NULL,
             addr_town          = NULL,
             addr_country       = NULL,
             addr_street        = NULL,
             addr_building_number = NULL,
             addr_post_code     = NULL,
             addr_country_subdivision = NULL,
             anonymized_at      = $3,
             updated_at         = $3
         WHERE account_id = $1 AND tenant = $2",
    )
    .bind(account_id)
    .bind(tenant)
    .bind(anonymized_at)
    .execute(&mut *tx)
    .await
    .context("anonymize: update accounts")?;

    // 2. Anonymize all SEPA mandates for this account.
    sqlx::query(
        "UPDATE sepa_mandates
         SET iban          = 'ANONYMIZED',
             kontoinhaber  = 'ANONYMIZED',
             bic           = NULL,
             revoked_at    = COALESCE(revoked_at, heute()),
             debtor_town   = NULL,
             debtor_country = NULL,
             debtor_street = NULL,
             debtor_building_number = NULL,
             debtor_post_code = NULL,
             debtor_country_subdivision = NULL,
             updated_at    = $2
         WHERE account_id = $1 AND tenant = $3",
    )
    .bind(account_id)
    .bind(anonymized_at)
    .bind(tenant)
    .execute(&mut *tx)
    .await
    .context("anonymize: update sepa_mandates")?;

    // The payout order holds the booking evidence. Receipts only need the settlement data.
    sqlx::query(
        "UPDATE eeg_belege
            SET bank_iban = NULL, zahlungsempfaenger = NULL,
                creditor_town = NULL, creditor_country = NULL, creditor_street = NULL,
                creditor_building_number = NULL, creditor_post_code = NULL,
                creditor_country_subdivision = NULL
         WHERE account_id = $1 AND tenant = $2",
    )
    .bind(account_id)
    .bind(tenant)
    .execute(&mut *tx)
    .await
    .context("anonymize: update eeg_belege")?;

    // 4. Write immutable audit log (GDPR Art. 5(2) accountability).
    sqlx::query(
        "INSERT INTO anonymization_log
             (account_id, tenant, malo_id, requested_by, legal_basis, anonymized_fields, anonymized_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7)",
    )
    .bind(account_id)
    .bind(tenant)
    .bind(&malo_id)
    .bind(requested_by)
    .bind(legal_basis)
    .bind(&anonymized_fields)
    .bind(anonymized_at)
    .execute(&mut *tx)
    .await
    .context("anonymize: write audit log")?;

    tx.commit().await.context("anonymize: commit")?;

    tracing::info!(
        account_id = %account_id,
        "accountingd: GDPR Art.17 anonymization applied"
    );

    let fields: Vec<String> = serde_json::from_value(anonymized_fields).unwrap_or_default();

    Ok(AnonymizeResult {
        account_id,
        malo_id,
        anonymized_fields: fields,
        anonymized_at,
    })
}

// ── Automatic Mahnwesen (dunning rule engine) ──────────────────────────

/// Result of one automatic dunning run.
#[derive(Debug, Serialize)]
pub struct AutoDunningResult {
    /// Number of new Mahnstufe 1 cases created.
    pub mahnstufe1_created: u32,
    /// Number of cases escalated (1→2 or 2→3).
    pub escalated: u32,
    /// Whether a Sperrauftrag was triggered for any Mahnstufe 3 case.
    pub sperrauftrag_triggered: u32,
}

/// Run the automatic Mahnwesen escalation engine for one tenant.
///
/// ## Rules, in order
///
/// | Step | Condition | Action |
/// |---|---|---|
/// | 0a | every account with an open case | re-derive `verzug_ct` from the ledger |
/// | 0b | `verzug_ct <= 0` | close the case and clear its §§41f/41g phase marks |
/// | 1 | `verzug_ct > 0`, oldest RECHNUNG older than `grace_days`, no open case | open Mahnstufe 1 |
/// | 2 | open Mahnstufe 1, `due_date < today`, `verzug_ct > 0` | escalate to Mahnstufe 2 |
/// | 3 | open Mahnstufe 2, `due_date < today`, `verzug_ct > 0` | escalate to Mahnstufe 3 |
///
/// **Opening and closing read the same figure.** `verzug_ct` is the open supply
/// debt; `balance_ct` is the net of everything, Mahngebühren and Verzugszinsen
/// included. Gating the opening on `balance_ct` while closing on `verzug_ct`
/// makes the two disagree for exactly the customer who has paid: the fee the
/// last Mahnung charged keeps `balance_ct` positive, so a case closes and
/// reopens on every run. The amount each Mahnung *demands* is still
/// `balance_ct` — the customer owes the fees — but whether anyone may be
/// dunned at all is the supply debt's question.
///
/// Reaching Mahnstufe 3 does **not** order a disconnection. The §§41f/41g
/// sequence runs separately ([`crate::sperr::run_sperr_sequence`]) and applies
/// its own Abs. 3 gates to `verzug_ct` at every phase.
///
/// Each escalation demands what is open *now* (`balance_ct`), not the previous
/// case's frozen `amount_due_ct`.
///
/// ## Idempotency
///
/// `auto_dunning_runs (tenant, run_date)` is UNIQUE, so a crash and restart on
/// the same day makes the second run a no-op.
///
/// ## Fees
///
/// A new Mahnstufe posts its `dunning_fee_stufe{1,2,3}_ct` as a `MAHNGEBUEHR`
/// entry when > 0, keyed per **(case, Stufe)**: one fee per Stufe of one
/// default, whatever a re-run or a later sweep does. Fees are Verzugsschaden
/// and stay out of `verzug_ct`, which is why they cannot themselves keep the
/// chain alive.
// The single-runner advisory lock lives in `mako-service` because `vertragd`
// needs the same thing, and two copies drift into two key spaces with no shared
// rule for allocating them.
pub use mako_service::worker_lock::{release_worker_lock, try_worker_lock};

/// Advisory-lock keys (stable, distinct per worker).
pub const LOCK_ABSCHLAG: i64 = 0x_acc0_0001;
pub const LOCK_SEPA_N5: i64 = 0x_acc0_0002;
pub const LOCK_DUNNING: i64 = 0x_acc0_0003;

/// Live financial metrics for the Prometheus `/metrics` endpoint.
#[derive(Debug, Default)]
pub struct FinancialMetrics {
    pub accounts_total: i64,
    pub open_receivables_ct: i64,
    pub credit_balances_ct: i64,
    pub dunning_stufe1: i64,
    pub dunning_stufe2: i64,
    pub dunning_stufe3: i64,
    pub sepa_runs_pending: i64,
    pub sperrung_pending: i64,
    /// Collections submitted to the bank with no reply yet — no pain.002, no
    /// camt booking. A number that only grows means bank replies are not
    /// arriving at all, which looks identical to "everything settled" from the
    /// ledger alone.
    pub sepa_collections_open: i64,
    /// Collections the bank refused (pain.002 `RJCT`). The money never moved,
    /// so each one is a receivable still open against a mandate that needs
    /// attention.
    pub sepa_collections_rejected: i64,
    /// Settled collections the debtor took back (camt R-transaction). Each
    /// carries an R-transaction fee and re-opens the receivable.
    pub sepa_collections_returned: i64,
    /// Amount, in ct, sitting in `SUBMITTED` — the money in flight.
    pub sepa_collections_open_ct: i64,
}

pub async fn financial_metrics(pool: &PgPool, tenant: &str) -> anyhow::Result<FinancialMetrics> {
    let row = sqlx::query(
        r"SELECT
            (SELECT COUNT(*) FROM accounts WHERE tenant = $1)::bigint AS accounts_total,
            (SELECT COALESCE(SUM(balance_ct), 0) FROM accounts WHERE tenant = $1 AND balance_ct > 0)::bigint AS open_receivables_ct,
            (SELECT COALESCE(-SUM(balance_ct), 0) FROM accounts WHERE tenant = $1 AND balance_ct < 0)::bigint AS credit_balances_ct,
            (SELECT COUNT(*) FROM dunning_cases WHERE tenant = $1 AND stufe = 1 AND resolved_at IS NULL)::bigint AS d1,
            (SELECT COUNT(*) FROM dunning_cases WHERE tenant = $1 AND stufe = 2 AND resolved_at IS NULL)::bigint AS d2,
            (SELECT COUNT(*) FROM dunning_cases WHERE tenant = $1 AND stufe = 3 AND resolved_at IS NULL)::bigint AS d3,
            (SELECT COUNT(*) FROM sepa_collection_runs WHERE tenant = $1 AND dispatch_status = 'PENDING')::bigint AS sepa_pending,
            (SELECT COUNT(*) FROM dunning_cases WHERE tenant = $1 AND stufe = 3 AND resolved_at IS NULL AND sperrauftrag_ce_id IS NOT NULL)::bigint AS sperrung_pending,
            (SELECT COUNT(*) FROM sepa_collection_entries WHERE tenant = $1 AND status = 'SUBMITTED')::bigint AS coll_open,
            (SELECT COUNT(*) FROM sepa_collection_entries WHERE tenant = $1 AND status = 'REJECTED')::bigint AS coll_rejected,
            (SELECT COUNT(*) FROM sepa_collection_entries WHERE tenant = $1 AND status = 'RETURNED')::bigint AS coll_returned,
            (SELECT COALESCE(SUM(amount_ct), 0) FROM sepa_collection_entries WHERE tenant = $1 AND status = 'SUBMITTED')::bigint AS coll_open_ct",
    )
    .bind(tenant)
    .fetch_one(pool)
    .await
    .context("financial_metrics")?;
    Ok(FinancialMetrics {
        accounts_total: row.get("accounts_total"),
        open_receivables_ct: row.get("open_receivables_ct"),
        credit_balances_ct: row.get("credit_balances_ct"),
        dunning_stufe1: row.get("d1"),
        dunning_stufe2: row.get("d2"),
        dunning_stufe3: row.get("d3"),
        sepa_runs_pending: row.get("sepa_pending"),
        sperrung_pending: row.get("sperrung_pending"),
        sepa_collections_open: row.get("coll_open"),
        sepa_collections_rejected: row.get("coll_rejected"),
        sepa_collections_returned: row.get("coll_returned"),
        sepa_collections_open_ct: row.get("coll_open_ct"),
    })
}

/// Rows returned by every §§41f/41g phase query: `(case_id, malo_id, mp_id, amount_ct)`.
type SperrCandidate = (Uuid, String, String, i64);

fn to_sperr_candidates(rows: Vec<sqlx::postgres::PgRow>) -> Vec<SperrCandidate> {
    rows.into_iter()
        .map(|r| {
            (
                r.get::<Uuid, _>("id"),
                r.get::<String, _>("malo_id"),
                r.get::<String, _>("mp_id"),
                r.get::<i64, _>("amount_due_ct"),
            )
        })
        .collect()
}

/// **Phase 1 (§41f Abs. 1 EnWG) — Sperrandrohung candidates.**
///
/// Mahnstufe-3, unresolved, not yet threatened, not halted by an
/// Abwendungsvereinbarung (§41g Abs. 1) or an Unverhältnismäßigkeit/
/// Schutzbedürftigkeit flag (§41f Abs. 1 Satz 2 / Abs. 2), and past **both**
/// §41f Abs. 3 thresholds:
///
/// - **Satz 2** — an absolute floor of `threshold_ct` (≥ 100 EUR).
/// - **Satz 1** — a consumption-relative gate: arrears ≥ **2×** the agreed
///   monthly Abschlag (`accounts.abschlag_ct`); *wenn keine Abschläge vereinbart
///   sind* (i.e. `abschlag_ct = 0`), ≥ **⅙** of the most recent expected annual
///   bill (`jahresabschluss_runs.annual_bill_ct`).
///
/// When neither an Abschlag nor a prior Jahresrechnung is on record the Satz-1
/// gate cannot be established, the `CASE` yields `NULL`, and the case is
/// **conservatively excluded** — mako never disconnects without a provable
/// consumption basis. Populate `abschlag_ct` (or run a Jahresabschluss) to arm
/// the sequence for such an account.
pub async fn list_androhung_candidates(
    pool: &PgPool,
    tenant: &str,
    threshold_ct: i64,
) -> anyhow::Result<Vec<SperrCandidate>> {
    phase_candidates(pool, tenant, threshold_ct, PHASE_1_ANDROHUNG, &[]).await
}

/// The § 41f Abs. 3 gates and the § 41g halt, as one SQL fragment shared by every
/// phase.
///
/// Every phase applies the *same* test: the gates are preconditions for the
/// interruption, not for opening the sequence, so a case that stops qualifying
/// stops advancing. The four weeks and eight Werktage between the phases are
/// exactly the windows the notices give the customer to pay.
///
/// * `a.verzug_ct >= $2` — **Abs. 3 S. 2**, the 100 EUR floor.
/// * `a.verzug_ct >= (2 × Abschlag | ⅙ Jahresrechnung)` — **Abs. 3 S. 1**, the
///   consumption relation. `NULL` when neither is on record, and `>= NULL` is
///   `NULL`, so the case drops out: the statute makes the relation a
///   precondition, not a default.
/// * `NOT EXISTS (an active dunning lock)` — **§ 41g Abs. 1 S. 10**,
///   **§ 41f Abs. 1 S. 2** and **Abs. 2**, whichever applies.
/// * `NOT EXISTS (an ACTIVE payment plan)` — a customer paying under an
///   instalment agreement is not escalated toward disconnection. A plan stops
///   shielding the account when it is `DEFAULTED`, `CANCELLED` or `COMPLETED`.
///
/// `verzug_ct` is the ledger-derived cache: open debit residuals, less
/// Verzugsschaden, less the Abs. 3 S. 3–5 objections. See [`refresh_verzug`].
const ABS3_GATES: &str = r"
            AND a.verzug_ct >= $2
            AND a.verzug_ct >= (
                  CASE
                    WHEN a.abschlag_ct > 0 THEN 2::numeric * a.abschlag_ct
                    ELSE (SELECT jr.annual_bill_ct::numeric / 6
                          FROM jahresabschluss_runs jr
                          WHERE jr.tenant = a.tenant AND jr.malo_id = a.malo_id
                          ORDER BY jr.billing_year DESC
                          LIMIT 1)
                  END)
            AND NOT EXISTS (
                  SELECT 1 FROM dunning_locks dl
                  WHERE dl.account_id = a.account_id
                    AND dl.aufgehoben_at IS NULL
                    AND dl.valid_from <= heute()
                    AND (dl.valid_to IS NULL OR dl.valid_to >= heute()))
            AND NOT EXISTS (
                  SELECT 1 FROM payment_plans pp
                  WHERE pp.account_id = a.account_id
                    AND pp.tenant = a.tenant
                    AND pp.status = 'ACTIVE')";

/// Phase 1 — no Androhung has gone out yet.
const PHASE_1_ANDROHUNG: &str = "AND dc.sperrandrohung_at IS NULL";

/// Phase 2 — the Androhung's 4-Wochen-Frist has elapsed and no Ankündigung has
/// gone out. `$3` is the Frist in calendar days.
const PHASE_2_ANKUENDIGUNG: &str = "AND dc.sperrankuendigung_at IS NULL AND dc.stand_down_at IS NULL
    AND EXISTS (SELECT 1 FROM dunning_notices n WHERE n.case_id = dc.id AND n.tenant = dc.tenant
        AND n.kind = 'warning' AND n.queued_at = dc.sperrandrohung_at
        AND (n.delivered_at AT TIME ZONE 'Europe/Berlin') + make_interval(days => $3::bigint::int) <= (now() AT TIME ZONE 'Europe/Berlin'))";

/// Send in time for the NB's own lead time, after the dated announcement reaches the customer.
const PHASE_3_SPERRAUFTRAG: &str = "AND dc.sperrauftrag_ce_id IS NULL AND dc.stand_down_at IS NULL
    AND dc.geplantes_sperrdatum IS NOT NULL
    AND EXISTS (SELECT 1 FROM dunning_notices n WHERE n.case_id = dc.id AND n.tenant = dc.tenant
        AND n.kind = 'announcement' AND n.queued_at = dc.sperrankuendigung_at
        AND n.delivered_at IS NOT NULL AND n.channel = 'post')";

/// Run one phase's candidate query.
///
/// `extra_binds` are appended after `$1` (tenant) and `$2` (floor), so a phase
/// that needs a Frist binds it as `$3`.
async fn phase_candidates(
    pool: &PgPool,
    tenant: &str,
    threshold_ct: i64,
    phase: &str,
    extra_binds: &[i64],
) -> anyhow::Result<Vec<SperrCandidate>> {
    let sql = format!(
        r"SELECT dc.id, a.malo_id, a.mp_id, a.verzug_ct AS amount_due_ct
          FROM dunning_cases dc
          JOIN accounts a ON a.account_id = dc.account_id AND a.tenant=dc.tenant
          WHERE dc.tenant = $1
            AND dc.stufe = 3
            AND dc.resolved_at IS NULL
            -- An EEG plant account owes no supply debt to interrupt supply over.
            AND NOT EXISTS (SELECT 1 FROM eeg_belege b
                            WHERE b.tenant = a.tenant AND b.account_id = a.account_id)
            {phase}
            {ABS3_GATES}
          ORDER BY dc.issued_at"
    );
    let mut q = sqlx::query(mako_service::sql::dynamic(sql))
        .bind(tenant)
        .bind(threshold_ct);
    for b in extra_binds {
        q = q.bind(*b);
    }
    let rows = q
        .fetch_all(pool)
        .await
        .with_context(|| format!("phase_candidates: {phase}"))?;
    Ok(to_sperr_candidates(rows))
}

/// Record that the Sperrandrohung was issued (opens the 4-Wochen-Frist).
///
/// Takes an executor so the caller can commit it in the **same transaction** as
/// the `de.mako.accounting.sperrandrohung` outbox row — the Androhung is a legal act
/// (a letter the ERP must send), so state and dispatch must be atomic.
pub async fn mark_sperrandrohung(
    exec: impl sqlx::PgExecutor<'_>,
    case_id: Uuid,
    tenant: &str,
) -> anyhow::Result<Option<Uuid>> {
    sqlx::query_scalar(
        "WITH issued AS (
            UPDATE dunning_cases SET sperrandrohung_at = now()
            WHERE id=$1 AND tenant=$2 AND resolved_at IS NULL AND sperrandrohung_at IS NULL
            RETURNING id, tenant, sperrandrohung_at
         ) INSERT INTO dunning_notices(case_id, tenant, kind, queued_at)
           SELECT id, tenant, 'warning', sperrandrohung_at FROM issued RETURNING notice_id",
    )
    .bind(case_id)
    .bind(tenant)
    .fetch_optional(exec)
    .await
    .context("queue disconnection warning")
}

/// **Phase 2 (§41f Abs. 5 EnWG) — Sperrankündigung candidates.**
///
/// The 4-Wochen Androhung Frist (`androhung_frist_days`) has elapsed, the case is
/// still unresolved and un-halted, and no Ankündigung has been sent yet.
pub async fn list_ankuendigung_candidates(
    pool: &PgPool,
    tenant: &str,
    androhung_frist_days: i64,
    threshold_ct: i64,
) -> anyhow::Result<Vec<SperrCandidate>> {
    phase_candidates(
        pool,
        tenant,
        threshold_ct,
        PHASE_2_ANKUENDIGUNG,
        &[androhung_frist_days],
    )
    .await
}

/// Record the Sperrankündigung and the concrete planned disconnection date
/// (`geplantes_sperrdatum` = today + 8 Werktage, computed by the caller). The
/// letter carries the § 41g Abs. 1 S. 2 offer, so it is recorded with it.
///
/// Takes an executor so the caller can commit it in the **same transaction** as
/// the `de.mako.accounting.sperrankuendigung` outbox row (persist-before-dispatch).
pub async fn mark_sperrankuendigung(
    exec: impl sqlx::PgExecutor<'_>,
    case_id: Uuid,
    tenant: &str,
    planned: time::Date,
) -> anyhow::Result<Option<Uuid>> {
    sqlx::query_scalar(
        "WITH issued AS (
            UPDATE dunning_cases SET sperrankuendigung_at=now(), geplantes_sperrdatum=$3,
                abwendung_angeboten_at=COALESCE(abwendung_angeboten_at, now())
            WHERE id=$1 AND tenant=$2 AND resolved_at IS NULL AND sperrankuendigung_at IS NULL
            RETURNING id, tenant, sperrankuendigung_at
         ) INSERT INTO dunning_notices(case_id, tenant, kind, queued_at)
           SELECT id, tenant, 'announcement', sperrankuendigung_at FROM issued RETURNING notice_id",
    )
    .bind(case_id)
    .bind(tenant)
    .bind(planned)
    .fetch_optional(exec)
    .await
    .context("queue dated disconnection announcement")
}

/// Accept repeat evidence only when the timestamp, channel and receipt agree.
pub async fn record_notice_delivery(
    pool: &PgPool,
    tenant: &str,
    case_id: Uuid,
    notice: Uuid,
    delivered: time::OffsetDateTime,
    channel: &str,
    receipt: &str,
) -> anyhow::Result<bool> {
    let count = sqlx::query(
        "UPDATE dunning_notices SET delivered_at=$4, channel=$5, receipt=$6
        WHERE tenant=$1 AND case_id=$2 AND notice_id=$3 AND queued_at <= $4 AND $4 <= now()
          AND (kind <> 'announcement' OR $5='post')
          AND (receipt IS NULL OR (delivered_at=$4 AND channel=$5 AND receipt=$6))",
    )
    .bind(tenant)
    .bind(case_id)
    .bind(notice)
    .bind(delivered)
    .bind(channel)
    .bind(receipt)
    .execute(pool)
    .await;
    match count {
        Ok(result) => Ok(result.rows_affected() == 1),
        Err(sqlx::Error::Database(e)) if e.is_unique_violation() => Ok(false),
        Err(e) => Err(e.into()),
    }
}

/// A delivered postal announcement identifies the earliest physical interruption.
pub async fn list_sperrauftrag_candidates(
    pool: &PgPool,
    tenant: &str,
    threshold_ct: i64,
) -> anyhow::Result<Vec<SperrCandidate>> {
    phase_candidates(pool, tenant, threshold_ct, PHASE_3_SPERRAUFTRAG, &[]).await
}

// The operator view and both dispatch locks must agree on exactly what was approved.
const CURRENT_APPROVAL: &str = "EXISTS (
    SELECT 1 FROM suspension_approvals r
    WHERE r.tenant=dc.tenant AND r.case_id=dc.id AND r.notice_id=announcement.notice_id
      AND r.malo_id=a.malo_id AND r.lf_mp_id=a.mp_id AND r.amount_due_ct=a.verzug_ct
      AND r.planned=dc.geplantes_sperrdatum AND r.reviewer=ANY($3))";

#[derive(sqlx::FromRow)]
pub(crate) struct SuspensionReview {
    pub geplantes_sperrdatum: time::Date,
    pub delivered_at: time::OffsetDateTime,
    pub verzug_ct: i64,
    pub suspension_request: Option<serde_json::Value>,
    pub notice_id: Uuid,
    pub malo_id: String,
    pub mp_id: String,
    pub approved: bool,
}

/// Recheck the live supply debt and the current postal receipt under the dispatch lock.
pub(crate) async fn lock_suspension(
    conn: &mut sqlx::PgConnection,
    tenant: &str,
    threshold: i64,
    case: Uuid,
    reviewers: &[String],
) -> anyhow::Result<Option<SuspensionReview>> {
    let sql = format!("SELECT dc.geplantes_sperrdatum,announcement.delivered_at,a.verzug_ct,dc.suspension_request,
        announcement.notice_id,a.malo_id,a.mp_id,{CURRENT_APPROVAL} AS approved
        FROM dunning_cases dc JOIN accounts a ON a.account_id=dc.account_id AND a.tenant=dc.tenant
        JOIN dunning_notices announcement ON announcement.case_id=dc.id AND announcement.tenant=dc.tenant AND announcement.kind='announcement'
            AND announcement.queued_at=dc.sperrankuendigung_at AND announcement.channel='post' AND announcement.delivered_at IS NOT NULL
        WHERE dc.tenant=$1 AND dc.id=$4 AND dc.resolved_at IS NULL AND dc.stufe=3
            AND dc.stand_down_at IS NULL AND dc.sperrauftrag_ce_id IS NULL AND dc.geplantes_sperrdatum IS NOT NULL
            AND NOT EXISTS (SELECT 1 FROM dunning_cases other WHERE other.tenant=dc.tenant AND other.account_id=dc.account_id
                AND other.id<>dc.id AND (other.suspension_request IS NOT NULL OR other.sperrauftrag_ce_id IS NOT NULL)
                AND other.suspension_not_executed_at IS NULL AND other.entsperrauftrag_ce_id IS NULL)
            AND NOT EXISTS (SELECT 1 FROM eeg_belege b WHERE b.tenant=a.tenant AND b.account_id=a.account_id)
            {ABS3_GATES} FOR UPDATE OF dc,a");
    Ok(sqlx::query_as(mako_service::sql::dynamic(sql))
        .bind(tenant)
        .bind(threshold)
        .bind(reviewers)
        .bind(case)
        .fetch_optional(conn)
        .await?)
}

/// An order or uncertain dispatch whose current grounds no longer justify interruption.
pub async fn list_entsperrauftrag_candidates(
    pool: &PgPool,
    tenant: &str,
    threshold: i64,
) -> anyhow::Result<Vec<SperrCandidate>> {
    let sql = format!("SELECT dc.id, a.malo_id, a.mp_id, 0::BIGINT AS amount_due_ct
          FROM dunning_cases dc JOIN accounts a ON a.account_id=dc.account_id AND a.tenant=dc.tenant
          WHERE dc.tenant=$1 AND (dc.sperrauftrag_ce_id IS NOT NULL OR dc.suspension_request IS NOT NULL)
            AND dc.entsperrauftrag_ce_id IS NULL AND dc.suspension_not_executed_at IS NULL
            AND (dc.stand_down_at IS NOT NULL OR NOT EXISTS (
                 SELECT 1 WHERE dc.resolved_at IS NULL {ABS3_GATES}))");
    let rows = sqlx::query(mako_service::sql::dynamic(sql))
        .bind(tenant)
        .bind(threshold)
        .fetch_all(pool)
        .await?;
    Ok(to_sperr_candidates(rows))
}

/// Record the dispatched ORDERS 17117 Entsperrauftrag against the case.
///
/// # Errors
///
/// Propagates database errors.
pub async fn mark_entsperrauftrag_dispatched(
    exec: impl sqlx::PgExecutor<'_>,
    case_id: Uuid,
    tenant: &str,
    reference: &str,
) -> anyhow::Result<()> {
    sqlx::query(
        "UPDATE dunning_cases SET entsperrauftrag_ce_id = $1 \
         WHERE id = $2 AND tenant = $3 AND entsperrauftrag_ce_id IS NULL",
    )
    .bind(reference)
    .bind(case_id)
    .bind(tenant)
    .execute(exec)
    .await
    .context("mark_entsperrauftrag_dispatched")?;
    Ok(())
}

/// § 41g Abs. 1 S. 2 EnWG — record that the Abwendungsvereinbarung offer went out.
///
/// The Grundversorger owes the offer within one week of a demand made after the
/// Androhung, and in any case no later than the Ankündigung, which carries it
/// ([`mark_sperrankuendigung`]). This records an earlier one, travelling on
/// `de.mako.accounting.abwendung.angeboten`.
///
/// Returns `false` when the case does not exist or an offer was already recorded.
///
/// # Errors
///
/// Propagates database errors.
pub async fn mark_abwendung_angeboten(
    exec: impl sqlx::PgExecutor<'_>,
    case_id: Uuid,
    tenant: &str,
) -> anyhow::Result<bool> {
    let r = sqlx::query(
        "UPDATE dunning_cases SET abwendung_angeboten_at = now() \
         WHERE id = $1 AND tenant = $2 AND resolved_at IS NULL \
           AND abwendung_angeboten_at IS NULL",
    )
    .bind(case_id)
    .bind(tenant)
    .execute(exec)
    .await
    .context("mark_abwendung_angeboten")?;
    Ok(r.rows_affected() > 0)
}

// ── Mahnsperren (dunning locks) ───────────────────────────────────────────────

/// A reason to stop dunning an account.
///
/// Every halt carries a ground, a citation, a validity period and a lifting
/// reason — none of them optional. A halt that cannot be lifted makes an account
/// permanently undunnable, and § 41f Abs. 2 in particular describes a
/// circumstance that is *auf Verlangen glaubhaft zu machen*, so reviewable.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize, utoipa::ToSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum LockGrund {
    /// § 41g Abs. 1 S. 10 — an Abwendungsvereinbarung accepted in Textform
    /// before the disconnection was carried out. Bars it outright.
    Abwendungsvereinbarung,
    /// § 41f Abs. 2 — konkrete Gefahr für Leib oder Leben.
    Schutzbeduerftigkeit,
    /// § 41f Abs. 1 S. 2 — the customer showed *hinreichende Aussicht* to pay.
    Zahlungsaussicht,
    /// § 87 InsO — the debtor is in Insolvenz; the claim is pursued in the
    /// Insolvenzverfahren, so automatic dunning opens and escalates no
    /// Mahnstufe on the account.
    Insolvenz,
    /// An operator decision. Requires a note.
    Operator,
}

impl LockGrund {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Abwendungsvereinbarung => "abwendungsvereinbarung",
            Self::Schutzbeduerftigkeit => "schutzbeduerftigkeit",
            Self::Zahlungsaussicht => "zahlungsaussicht",
            Self::Insolvenz => "insolvenz",
            Self::Operator => "operator",
        }
    }

    /// The citation the lock rests on, when the caller states none.
    #[must_use]
    pub const fn default_rechtsgrundlage(self) -> &'static str {
        match self {
            Self::Abwendungsvereinbarung => "\u{a7}41g Abs. 1 S. 10 EnWG",
            Self::Schutzbeduerftigkeit => "\u{a7}41f Abs. 2 EnWG",
            Self::Zahlungsaussicht => "\u{a7}41f Abs. 1 S. 2 EnWG",
            Self::Insolvenz => "\u{a7}87 InsO",
            Self::Operator => "Ermessensentscheidung des Betreibers",
        }
    }
}

/// A dunning lock as stored.
#[derive(Debug, serde::Serialize, sqlx::FromRow)]
pub struct DunningLockRow {
    pub lock_id: Uuid,
    pub account_id: Uuid,
    pub grund: String,
    pub rechtsgrundlage: String,
    pub note: Option<String>,
    pub valid_from: Date,
    pub valid_to: Option<Date>,
    #[serde(with = "time::serde::rfc3339::option")]
    pub aufgehoben_at: Option<OffsetDateTime>,
    pub aufhebung_grund: Option<String>,
    pub created_by: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
}

/// Filters a payout listing accepts. Every field narrows; `None` is „no filter".
#[derive(Debug, Clone, Default)]
pub struct EegPayoutFilter<'a> {
    pub malo_id: Option<&'a str>,
    pub tr_id: Option<&'a str>,
    pub year: Option<i16>,
    pub month: Option<i16>,
    pub payment_type: Option<&'a str>,
    /// `Some(None)` selects the orders not yet submitted (`pain002_status IS
    /// NULL`); `Some(Some(code))` one reported state.
    pub status: Option<Option<&'a str>>,
}

/// EEG payout orders for `tenant`, newest first, capped at `limit`.
///
/// Each filter is bound at the column's own type. `billing_year` and
/// `billing_month` are `SMALLINT`: a value that reaches the server as text makes
/// the predicate `smallint = text`, an operator Postgres does not have, and the
/// whole statement fails rather than the one filter.
///
/// # Errors
///
/// Propagates storage errors.
pub async fn list_eeg_payouts(
    pool: &PgPool,
    tenant: &str,
    filter: &EegPayoutFilter<'_>,
    limit: i64,
) -> anyhow::Result<Vec<sqlx::postgres::PgRow>> {
    let mut qb = sqlx::QueryBuilder::<sqlx::Postgres>::new(
        "SELECT payout_id, malo_id, tr_id, billing_year, billing_month, \
                amount_ct, creditor_iban, creditor_name, payment_type, \
                end_to_end_ref, pain002_status, pain002_reason, \
                submitted_at, settled_at, source_ce_id, created_at \
         FROM eeg_payout_orders \
         WHERE tenant = ",
    );
    qb.push_bind(tenant);
    if let Some(malo) = filter.malo_id {
        qb.push(" AND malo_id = ").push_bind(malo);
    }
    if let Some(tr) = filter.tr_id {
        qb.push(" AND tr_id = ").push_bind(tr);
    }
    if let Some(y) = filter.year {
        qb.push(" AND billing_year = ").push_bind(y);
    }
    if let Some(m) = filter.month {
        qb.push(" AND billing_month = ").push_bind(m);
    }
    if let Some(pt) = filter.payment_type {
        qb.push(" AND payment_type = ").push_bind(pt);
    }
    match filter.status {
        Some(None) => {
            qb.push(" AND pain002_status IS NULL");
        }
        Some(Some(code)) => {
            qb.push(" AND pain002_status = ").push_bind(code);
        }
        None => {}
    }
    qb.push(" ORDER BY created_at DESC LIMIT ").push_bind(limit);
    qb.build().fetch_all(pool).await.context("list_eeg_payouts")
}

/// Place a dunning lock on the account owning `case_id`.
///
/// Account-scoped: disconnection is per supply point, and auto-dunning opens a
/// fresh case per Mahnstufe.
///
/// `valid_to = None` is an open-ended lock. Permitted (a Schutzbedürftigkeit may
/// have no foreseeable end) but surfaced by [`list_locks_due_review`], so it is a
/// decision under review rather than one forgotten.
///
/// `valid_from = None` means today. Both ends are settable because the evidence a
/// lock rests on has its own dates: a medical certificate covering January to
/// March is recorded as it reads, not as of the day someone typed it in.
///
/// Returns the new lock id, or `None` when the case does not exist.
///
/// # Errors
///
/// Propagates database errors.
#[expect(
    clippy::too_many_arguments,
    reason = "each argument is a separate input of this operation; a parameter struct would exist for this one call"
)]
pub async fn place_dunning_lock(
    exec: impl sqlx::PgExecutor<'_>,
    case_id: Uuid,
    tenant: &str,
    grund: LockGrund,
    rechtsgrundlage: Option<&str>,
    note: Option<&str>,
    valid_from: Option<Date>,
    valid_to: Option<Date>,
    created_by: Option<&str>,
) -> anyhow::Result<Option<Uuid>> {
    let row = sqlx::query(
        r"INSERT INTO dunning_locks
              (tenant, account_id, grund, rechtsgrundlage, note,
               valid_from, valid_to, created_by)
          SELECT $1, dc.account_id, $3, $4, $5,
                 COALESCE($6, heute()), $7, $8
          FROM dunning_cases dc
          WHERE dc.id = $2 AND dc.tenant = $1
          RETURNING lock_id",
    )
    .bind(tenant)
    .bind(case_id)
    .bind(grund.as_str())
    .bind(rechtsgrundlage.unwrap_or_else(|| grund.default_rechtsgrundlage()))
    .bind(note)
    .bind(valid_from)
    .bind(valid_to)
    .bind(created_by)
    .fetch_optional(exec)
    .await
    .context("place_dunning_lock")?;
    match row {
        Some(r) => Ok(Some(r.try_get("lock_id")?)),
        None => Ok(None),
    }
}

/// Place a dunning lock on an account directly, for a ground that does not
/// wait for a dunning case — an Insolvenz is known before any Mahnung.
///
/// Returns the new lock id, or `None` when the account does not exist.
///
/// # Errors
///
/// Propagates database errors, among them `dl_no_overlap` when the account
/// already carries a live lock on this ground for part of the term.
#[expect(
    clippy::too_many_arguments,
    reason = "each argument is a separate input of this operation; a parameter struct would exist for this one call"
)]
pub async fn place_account_lock(
    exec: impl sqlx::PgExecutor<'_>,
    account_id: Uuid,
    tenant: &str,
    grund: LockGrund,
    rechtsgrundlage: Option<&str>,
    note: Option<&str>,
    valid_from: Option<Date>,
    valid_to: Option<Date>,
    created_by: Option<&str>,
) -> anyhow::Result<Option<Uuid>> {
    sqlx::query_scalar(
        r"INSERT INTO dunning_locks
              (tenant, account_id, grund, rechtsgrundlage, note,
               valid_from, valid_to, created_by)
          SELECT $1, a.account_id, $3, $4, $5, COALESCE($6, heute()), $7, $8
          FROM accounts a
          WHERE a.account_id = $2 AND a.tenant = $1
          RETURNING lock_id",
    )
    .bind(tenant)
    .bind(account_id)
    .bind(grund.as_str())
    .bind(rechtsgrundlage.unwrap_or_else(|| grund.default_rechtsgrundlage()))
    .bind(note)
    .bind(valid_from)
    .bind(valid_to)
    .bind(created_by)
    .fetch_optional(exec)
    .await
    .context("place_account_lock")
}

/// Lift a lock, recording why.
///
/// Lifting for `vereinbarung_gebrochen` is **§ 41g Abs. 1 S. 11**: the supplier
/// may resume, but must re-observe § 41f Abs. 1 S. 2 and Abs. 5, so the caller
/// also clears the Ankündigung state — see [`clear_ankuendigung`]. Lifting for
/// any other reason leaves the announcement standing, because nothing about it
/// became untrue.
///
/// Returns the `account_id` the lock sat on, or `None` when it was already
/// lifted or does not exist.
///
/// # Errors
///
/// Propagates database errors.
pub async fn lift_dunning_lock(
    exec: impl sqlx::PgExecutor<'_>,
    lock_id: Uuid,
    tenant: &str,
    aufhebung_grund: &str,
) -> anyhow::Result<Option<Uuid>> {
    let row = sqlx::query(
        "UPDATE dunning_locks \
         SET aufgehoben_at = now(), aufhebung_grund = $3 \
         WHERE lock_id = $1 AND tenant = $2 AND aufgehoben_at IS NULL \
         RETURNING account_id",
    )
    .bind(lock_id)
    .bind(tenant)
    .bind(aufhebung_grund)
    .fetch_optional(exec)
    .await
    .context("lift_dunning_lock")?;
    match row {
        Some(r) => Ok(Some(r.try_get("account_id")?)),
        None => Ok(None),
    }
}

/// Clear the Ankündigung state on every open case of an account.
///
/// § 41f Abs. 5 requires the announcement to be **8 Werktage im Voraus**. One
/// made before an Abwendungsvereinbarung was accepted has been overtaken by
/// events, so resuming needs a fresh one.
///
/// # Errors
///
/// Propagates database errors.
pub async fn clear_ankuendigung(
    exec: impl sqlx::PgExecutor<'_>,
    account_id: Uuid,
    tenant: &str,
) -> anyhow::Result<u64> {
    Ok(sqlx::query(
        "UPDATE dunning_cases \
         SET stand_down_at=CASE WHEN suspension_request IS NOT NULL OR sperrauftrag_ce_id IS NOT NULL THEN COALESCE(stand_down_at,now()) ELSE stand_down_at END, sperrankuendigung_at = NULL, geplantes_sperrdatum = NULL \
         WHERE account_id = $1 AND tenant = $2 AND resolved_at IS NULL",
    )
    .bind(account_id)
    .bind(tenant)
    .execute(exec)
    .await
    .context("clear_ankuendigung")?
    .rows_affected())
}

/// Every lock on the account owning `case_id`, newest first.
///
/// # Errors
///
/// Propagates database errors.
pub async fn list_dunning_locks(
    pool: &PgPool,
    case_id: Uuid,
    tenant: &str,
) -> anyhow::Result<Vec<DunningLockRow>> {
    sqlx::query_as::<_, DunningLockRow>(
        r"SELECT lock_id, account_id, grund, rechtsgrundlage, note, valid_from,
                 valid_to, aufgehoben_at, aufhebung_grund, created_by, created_at
          FROM dunning_locks
          WHERE tenant = $1
            AND account_id = (SELECT account_id FROM dunning_cases
                              WHERE id = $2 AND tenant = $1)
          ORDER BY created_at DESC",
    )
    .bind(tenant)
    .bind(case_id)
    .fetch_all(pool)
    .await
    .context("list_dunning_locks")
}

/// Open-ended locks older than `older_than_days` that nobody has revisited.
///
/// § 41f Abs. 2 contemplates circumstances with no foreseeable end and equally
/// makes them reviewable, so an open-ended lock is allowed but listed.
///
/// # Errors
///
/// Propagates database errors.
pub async fn list_locks_due_review(
    pool: &PgPool,
    tenant: &str,
    older_than_days: i64,
) -> anyhow::Result<Vec<DunningLockRow>> {
    sqlx::query_as::<_, DunningLockRow>(
        r"SELECT lock_id, account_id, grund, rechtsgrundlage, note, valid_from,
                 valid_to, aufgehoben_at, aufhebung_grund, created_by, created_at
          FROM dunning_locks
          WHERE tenant = $1
            AND aufgehoben_at IS NULL
            AND valid_to IS NULL
            AND valid_from <= heute() - make_interval(days => $2::int)
          ORDER BY valid_from",
    )
    .bind(tenant)
    .bind(older_than_days)
    .fetch_all(pool)
    .await
    .context("list_locks_due_review")
}

// ── Forderungseinwände (§ 41f Abs. 3 S. 3–5) ──────────────────────────────────

/// An amount that must stay out of the § 41f Abs. 3 Verzug calculation.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize, utoipa::ToSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum EinwandArt {
    /// S. 3 — form- und fristgerecht, schlüssig bestritten, and not titled.
    ForderungBestritten,
    /// S. 4 — a disputed price increase.
    PreiserhoehungBestritten,
    /// S. 5 — the claim is before a § 111b EnWG Schlichtungsverfahren.
    Schlichtung,
    /// S. 3 — instalments under an agreement that are not yet due.
    RatenzahlungNichtFaellig,
}

impl EinwandArt {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ForderungBestritten => "forderung_bestritten",
            Self::PreiserhoehungBestritten => "preiserhoehung_bestritten",
            Self::Schlichtung => "schlichtung",
            Self::RatenzahlungNichtFaellig => "ratenzahlung_nicht_faellig",
        }
    }
}

/// A recorded objection.
#[derive(Debug, serde::Serialize, sqlx::FromRow)]
pub struct EinwandRow {
    pub einwand_id: Uuid,
    pub account_id: Uuid,
    pub ledger_entry_id: Option<Uuid>,
    pub art: String,
    pub betrag_ct: i64,
    pub erhoben_am: Date,
    pub note: Option<String>,
    #[serde(with = "time::serde::rfc3339::option")]
    pub erledigt_at: Option<OffsetDateTime>,
    pub erledigung: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
}

/// Record an objection against part of an account's receivable.
///
/// The amount leaves the § 41f Abs. 3 Verzug from now on. Whether the objection
/// *qualifies* — form- und fristgerecht, schlüssig, not titled — is a judgement
/// the statute leaves to the supplier; recording it is the act.
///
/// # Errors
///
/// Propagates database errors.
#[expect(
    clippy::too_many_arguments,
    reason = "each argument is a separate input of this operation; a parameter struct would exist for this one call"
)]
pub async fn record_einwand(
    exec: impl sqlx::PgExecutor<'_>,
    tenant: &str,
    account_id: Uuid,
    art: EinwandArt,
    betrag_ct: i64,
    ledger_entry_id: Option<Uuid>,
    note: Option<&str>,
    created_by: Option<&str>,
) -> anyhow::Result<Uuid> {
    let row = sqlx::query(
        r"INSERT INTO forderungs_einwaende
              (tenant, account_id, art, betrag_ct, ledger_entry_id, note, created_by)
          VALUES ($1, $2, $3, $4, $5, $6, $7)
          RETURNING einwand_id",
    )
    .bind(tenant)
    .bind(account_id)
    .bind(art.as_str())
    .bind(betrag_ct)
    .bind(ledger_entry_id)
    .bind(note)
    .bind(created_by)
    .fetch_one(exec)
    .await
    .context("record_einwand")?;
    Ok(row.try_get("einwand_id")?)
}

/// Close an objection. The amount re-enters the Verzug from this point.
///
/// Returns the `account_id`, so the caller can refresh its Verzug cache: an
/// objection lapsing changes the arrears with no posting behind it.
///
/// # Errors
///
/// Propagates database errors.
pub async fn close_einwand(
    exec: impl sqlx::PgExecutor<'_>,
    einwand_id: Uuid,
    tenant: &str,
    erledigung: &str,
) -> anyhow::Result<Option<Uuid>> {
    let row = sqlx::query(
        "UPDATE forderungs_einwaende \
         SET erledigt_at = now(), erledigung = $3 \
         WHERE einwand_id = $1 AND tenant = $2 AND erledigt_at IS NULL \
         RETURNING account_id",
    )
    .bind(einwand_id)
    .bind(tenant)
    .bind(erledigung)
    .fetch_optional(exec)
    .await
    .context("close_einwand")?;
    match row {
        Some(r) => Ok(Some(r.try_get("account_id")?)),
        None => Ok(None),
    }
}

/// Every objection on an account, newest first.
///
/// # Errors
///
/// Propagates database errors.
pub async fn list_einwaende(
    pool: &PgPool,
    account_id: Uuid,
    tenant: &str,
) -> anyhow::Result<Vec<EinwandRow>> {
    sqlx::query_as::<_, EinwandRow>(
        r"SELECT einwand_id, account_id, ledger_entry_id, art, betrag_ct, erhoben_am,
                 note, erledigt_at, erledigung, created_at
          FROM forderungs_einwaende
          WHERE tenant = $1 AND account_id = $2
          ORDER BY created_at DESC",
    )
    .bind(tenant)
    .bind(account_id)
    .fetch_all(pool)
    .await
    .context("list_einwaende")
}

/// The `(account_id, malo_id, mp_id)` of the account a dunning case belongs to.
///
/// The §§41f/41g endpoints act on a case id but announce on the supply point and
/// refresh its Verzug cache, so they need all three.
///
/// # Errors
///
/// Propagates database errors.
pub async fn dunning_case_account(
    pool: &PgPool,
    case_id: Uuid,
    tenant: &str,
) -> anyhow::Result<Option<(Uuid, String, String)>> {
    let row = sqlx::query(
        r"SELECT a.account_id, a.malo_id, a.mp_id
          FROM dunning_cases dc
          JOIN accounts a ON a.account_id = dc.account_id
          WHERE dc.id = $1 AND dc.tenant = $2",
    )
    .bind(case_id)
    .bind(tenant)
    .fetch_optional(pool)
    .await
    .context("dunning_case_account")?;
    match row {
        Some(r) => Ok(Some((
            r.try_get("account_id")?,
            r.try_get("malo_id")?,
            r.try_get("mp_id")?,
        ))),
        None => Ok(None),
    }
}

/// Record the dispatched ORDERS 17115 Sperrauftrag (idempotency: won't re-order).
pub async fn mark_sperrauftrag_dispatched(
    exec: impl sqlx::PgExecutor<'_>,
    case_id: Uuid,
    tenant: &str,
    reference: &str,
) -> anyhow::Result<()> {
    sqlx::query(
        "UPDATE dunning_cases SET sperrauftrag_ce_id = $1 \
         WHERE id = $2 AND tenant = $3",
    )
    .bind(reference)
    .bind(case_id)
    .bind(tenant)
    .execute(exec)
    .await
    .context("mark_sperrauftrag_dispatched")?;
    Ok(())
}

/// Escalate: resolve the open case `resolves` and open the next Mahnstufe, in
/// one transaction.
///
/// The dunning run selects open cases only, so an old case resolved on its own
/// while the next one fails to open is never escalated again.
#[expect(
    clippy::too_many_arguments,
    reason = "each argument is a separate input of this operation; a parameter struct would exist for this one call"
)]
pub async fn escalate_dunning_case_announced(
    pool: &PgPool,
    resolves: Uuid,
    tenant: &str,
    account_id: Uuid,
    malo_id: &str,
    mp_id: &str,
    stufe: i16,
    amount_due_ct: i64,
    due_date: Date,
    fee: Option<MahnFee<'_>>,
) -> anyhow::Result<Uuid> {
    open_dunning_case_announced(
        pool,
        Some(resolves),
        tenant,
        account_id,
        malo_id,
        mp_id,
        stufe,
        amount_due_ct,
        due_date,
        fee,
    )
    .await
}

/// Open a Mahnstufe case and announce it as `de.mako.accounting.mahnung.issued`.
///
/// The event was declared in the catalog and documented as emitted, and
/// `agentd`'s payment-reconciliation agent triggers on it — but nothing ever
/// produced it. (`MAHNUNG_ISSUED` appeared in this file only as a *correlation
/// string* on the Mahngebühr ledger entry, which is not an emission.)
///
/// Case insert, the Mahngebühr's booking draft and the outbox enqueue share
/// one transaction: the outbox is persist-before-dispatch, so a crash between
/// them would open a dunning case nobody downstream ever hears about — and a
/// Mahnung states its fee, so a case without its booking is a letter demanding
/// money no receivable carries.
#[expect(
    clippy::too_many_arguments,
    reason = "each argument is a separate input of this operation; a parameter struct would exist for this one call"
)]
pub async fn create_dunning_case_announced(
    pool: &PgPool,
    tenant: &str,
    account_id: Uuid,
    malo_id: &str,
    mp_id: &str,
    stufe: i16,
    amount_due_ct: i64,
    due_date: Date,
    fee: Option<MahnFee<'_>>,
) -> anyhow::Result<Uuid> {
    open_dunning_case_announced(
        pool,
        None,
        tenant,
        account_id,
        malo_id,
        mp_id,
        stufe,
        amount_due_ct,
        due_date,
        fee,
    )
    .await
}

/// [`create_dunning_case_announced`], resolving `resolves` in the same
/// transaction when it names the case this one escalates.
#[expect(
    clippy::too_many_arguments,
    reason = "each argument is a separate input of this operation; a parameter struct would exist for this one call"
)]
async fn open_dunning_case_announced(
    pool: &PgPool,
    resolves: Option<Uuid>,
    tenant: &str,
    account_id: Uuid,
    malo_id: &str,
    mp_id: &str,
    stufe: i16,
    amount_due_ct: i64,
    due_date: Date,
    fee: Option<MahnFee<'_>>,
) -> anyhow::Result<Uuid> {
    let mut tx = pool.begin().await?;
    if let Some(old) = resolves {
        resolve_dunning_case(&mut *tx, old, tenant).await?;
    }
    let case_id =
        create_dunning_case(&mut *tx, account_id, tenant, stufe, amount_due_ct, due_date).await?;
    let fee_draft = match &fee {
        Some(f) if f.fee_ct > 0 => {
            let d = draft(
                malo_id,
                mp_id,
                "MAHNGEBUEHR",
                f.fee_ct,
                &format!("mahngebuehr:{case_id}:{stufe}"),
                Some(mako_events::accounting::MAHNUNG_ISSUED),
                Some(&case_id.to_string()),
                f.on,
                f.on,
                Some(&format!("Mahngebühr Mahnstufe {stufe}")),
                None,
            );
            crate::booking::stage(&mut tx, f.ledger, tenant, &d).await?;
            Some(d)
        }
        _ => None,
    };
    // § 288 Abs. 5 BGB — after the fee, so its Satz-3 Anrechnung counts it.
    let pauschalen = match &fee {
        Some(f) => {
            stage_verzugspauschale(
                &mut tx, f.ledger, tenant, account_id, malo_id, mp_id, case_id, f.on,
            )
            .await?
        }
        None => Vec::new(),
    };

    let ce = mako_service::CloudEvent::typed(
        mako_service::source("accountingd", tenant),
        malo_id,
        &crate::events::DunningIssued {
            malo_id: malo_id.to_string(),
            lf_mp_id: mp_id.to_string(),
            mahnstufe: stufe,
            amount_due_ct,
            amount_eur: crate::handlers::format_ct_as_eur(amount_due_ct),
            due_date: due_date.to_string(),
            case_id: case_id.to_string(),
        },
    )?;
    mako_service::outbox::enqueue(&mut tx, &ce).await?;
    tx.commit().await?;
    if let (Some(f), Some(d)) = (&fee, fee_draft)
        && let Err(e) = crate::booking::book(f.ledger, pool, tenant, &d.idempotency).await
    {
        tracing::warn!(case_id = %case_id, error = %e, "accountingd: Mahngebühr booking deferred to recovery");
    }
    if let Some(f) = &fee {
        for key in &pauschalen {
            if let Err(e) = crate::booking::book(f.ledger, pool, tenant, key).await {
                tracing::warn!(case_id = %case_id, %key, error = %e, "accountingd: Pauschale booking deferred to recovery");
            }
        }
    }
    Ok(case_id)
}

/// The Mahngebühr a dunning case charges, booked in the case's transaction.
pub struct MahnFee<'a> {
    /// The ledger the fee books into.
    pub ledger: &'a PgLedger,
    /// The fee in minor units; zero books nothing.
    pub fee_ct: i64,
    /// The booking date.
    pub on: Date,
}

/// Buchungsarten that are **Verzugsschaden**, not the supply debt itself.
///
/// § 41f Abs. 3 EnWG measures the Zahlungsverzug against the *payment obligation
/// from the supply contract*. Mahngebühren and Verzugszinsen arise **because** of
/// the default; counting them toward the threshold that authorises a
/// disconnection lets the dunning process manufacture its own justification — a
/// customer 8 EUR short of the 100 EUR floor crosses it on the third Mahngebühr.
/// Both are listed. They book to different GL accounts (§ 275 HGB separates
/// Zinserträge from sonstige betriebliche Erträge) but share this character.
///
/// The § 288 Abs. 5 BGB Pauschale is Verzugsschaden too: it is owed „bei
/// Verzug des Schuldners", so it stays out of the § 41f Abs. 3 arrears and out
/// of the consumption figure an Abschlag is reset from.
pub const VERZUGSSCHADEN_KINDS: &[&str] = &["MAHNGEBUEHR", "VERZUGSZINSEN", "VERZUGSPAUSCHALE"];

/// § 288 Abs. 5 S. 1 BGB — „eine Pauschale in Höhe von 40 Euro".
pub const VERZUGSPAUSCHALE_CT: i64 = 4_000;

/// The Entgeltforderungen § 288 Abs. 5 BGB attaches the Pauschale to: an
/// invoice, and — by Satz 2 — „eine Abschlagszahlung oder sonstige
/// Ratenzahlung".
const ENTGELTFORDERUNGEN: &[&str] = &["RECHNUNG", "ABSCHLAG"];

/// Stage the § 288 Abs. 5 BGB Pauschale for a non-Verbraucher account, in the
/// dunning step's transaction; returns the drafts to book after the commit.
///
/// * **Satz 1** — one Pauschale of [`VERZUGSPAUSCHALE_CT`] per open
///   Entgeltforderung, keyed on the receivable's entry, so a second Mahnung
///   for the same claim books none. Only when `accounts.verbraucher` is
///   `false`: a Verbraucher owes none, and an unrecorded status claims none.
/// * **Satz 3** — „Die Pauschale nach Satz 1 ist auf einen geschuldeten
///   Schadensersatz anzurechnen, soweit der Schaden in Kosten der
///   Rechtsverfolgung begründet ist." The Mahngebühren are that Schaden. Over
///   the current Verzug — everything booked since the oldest open
///   Entgeltforderung — the Anrechnung is `min(Pauschalen, Mahngebühren)`,
///   booked as a negative `VERZUGSPAUSCHALE` for whatever earlier steps have
///   not yet credited. The customer is charged `max(Pauschalen,
///   Mahngebühren)`, never both in full, and the Pauschale never goes negative.
///
/// Reads the staged and booked drafts of this transaction, so the Mahngebühr
/// the step itself just staged is counted.
///
/// # Errors
///
/// Propagates database, ledger and staging errors; the caller's transaction
/// rolls back whole.
#[expect(
    clippy::too_many_arguments,
    reason = "each argument is a separate input of this operation; a parameter struct would exist for this one call"
)]
pub async fn stage_verzugspauschale(
    conn: &mut sqlx::PgConnection,
    ledger: &PgLedger,
    tenant: &str,
    account_id: Uuid,
    malo_id: &str,
    mp_id: &str,
    case_id: Uuid,
    on: Date,
) -> anyhow::Result<Vec<String>> {
    let verbraucher: Option<bool> = sqlx::query_scalar(
        "SELECT verbraucher FROM accounts WHERE account_id = $1 AND tenant = $2",
    )
    .bind(account_id)
    .bind(tenant)
    .fetch_optional(&mut *conn)
    .await
    .context("stage_verzugspauschale: account")?
    .flatten();
    if verbraucher != Some(false) {
        return Ok(Vec::new());
    }
    let claims: Vec<_> = ledger
        .open_receivables(mp_id, malo_id)
        .await?
        .into_iter()
        .filter(|r| {
            r.outstanding_ct > 0
                && r.entry_type
                    .as_deref()
                    .is_some_and(|k| ENTGELTFORDERUNGEN.contains(&k))
        })
        .collect();
    let Some(seit) = claims.iter().map(|r| r.booking_date).min() else {
        return Ok(Vec::new());
    };

    let mut keys = Vec::new();
    for claim in &claims {
        let key = format!("verzugspauschale:{}", claim.entry_id);
        let staged: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM booking_drafts WHERE tenant = $1 AND key = $2)",
        )
        .bind(tenant)
        .bind(&key)
        .fetch_one(&mut *conn)
        .await
        .context("stage_verzugspauschale: claimed")?;
        if staged {
            continue;
        }
        let beleg = claim
            .document
            .clone()
            .unwrap_or_else(|| claim.entry_id.to_string());
        let d = draft(
            malo_id,
            mp_id,
            "VERZUGSPAUSCHALE",
            VERZUGSPAUSCHALE_CT,
            &key,
            None,
            Some(&beleg),
            on,
            on,
            Some(&format!("Pauschale § 288 Abs. 5 BGB zu {beleg}")),
            None,
        );
        crate::booking::stage(conn, ledger, tenant, &d).await?;
        keys.push(key);
    }

    // Satz 3 over the current Verzug: what this account has been charged as
    // Pauschale and as Mahngebühr since the oldest open claim, and what has
    // already been credited.
    let rows = sqlx::query(
        r"SELECT key, entwurf FROM booking_drafts
          WHERE tenant = $1 AND status IN ('offen', 'gebucht')
            AND entwurf->>'malo_id' = $2 AND entwurf->>'mp_id' = $3
            AND entwurf->>'entry_type' IN ('VERZUGSPAUSCHALE', 'MAHNGEBUEHR')",
    )
    .bind(tenant)
    .bind(malo_id)
    .bind(mp_id)
    .fetch_all(&mut *conn)
    .await
    .context("stage_verzugspauschale: Verzugsschaden")?;
    let (mut pauschalen, mut gebuehren, mut angerechnet) = (0i64, 0i64, 0i64);
    for r in rows {
        let d: PostEntry = serde_json::from_value(r.try_get("entwurf")?)
            .context("stage_verzugspauschale: decode draft")?;
        if d.booking_date < seit {
            continue;
        }
        match (d.entry_type.as_str(), d.amount_ct > 0) {
            ("MAHNGEBUEHR", _) => gebuehren += d.amount_ct,
            ("VERZUGSPAUSCHALE", true) => pauschalen += d.amount_ct,
            ("VERZUGSPAUSCHALE", false) => angerechnet -= d.amount_ct,
            _ => {}
        }
    }
    let anrechnung = pauschalen.min(gebuehren) - angerechnet;
    if anrechnung > 0 {
        let key = format!("verzugspauschale-anrechnung:{case_id}");
        let d = draft(
            malo_id,
            mp_id,
            "VERZUGSPAUSCHALE",
            -anrechnung,
            &key,
            None,
            Some(&case_id.to_string()),
            on,
            on,
            Some("Anrechnung der Mahngebühren auf die Pauschale (§ 288 Abs. 5 S. 3 BGB)"),
            None,
        );
        crate::booking::stage(conn, ledger, tenant, &d).await?;
        keys.push(key);
    }
    Ok(keys)
}

/// The **§ 41f Abs. 3 Zahlungsverzug** for one account, read from the ledger.
///
/// Open *supply* debt: the debit residuals left after FIFO clearing, less the
/// Verzugsschaden kinds, less any open `forderungs_einwaende`. Three
/// deliberate departures from `accounts.balance_ct`:
///
/// * **residuals, not the net** — an unallocated credit must not net an unpaid
///   invoice out of sight;
/// * **no Verzugsschaden** — see [`VERZUGSSCHADEN_KINDS`];
/// * **less the § 41f Abs. 3 S. 3–5 objections** — a formally disputed claim,
///   a disputed price increase, a claim before a § 111b Schlichtung, and
///   instalments not yet due all stay out of the calculation.
///
/// Deriving this walks the account's whole posting history, so callers read
/// `accounts.verzug_ct` instead; this is what refreshes it. Never negative: an
/// objection larger than the open debt means nothing is owed, not that the
/// customer is in credit.
///
/// # Errors
///
/// Propagates database and ledger errors.
pub async fn compute_verzug_ct(
    ledger: &PgLedger,
    pool: &PgPool,
    tenant: &str,
    malo_id: &str,
    mp_id: &str,
) -> anyhow::Result<i64> {
    let offen: i64 = ledger
        .open_receivables(mp_id, malo_id)
        .await?
        .iter()
        .filter(|r| {
            r.entry_type
                .as_deref()
                .is_none_or(|k| !VERZUGSSCHADEN_KINDS.contains(&k))
        })
        .map(|r| r.outstanding_ct)
        .sum();

    let einwaende: i64 = sqlx::query_scalar(
        r"SELECT COALESCE(SUM(e.betrag_ct), 0)::BIGINT
          FROM forderungs_einwaende e
          JOIN accounts a ON a.account_id = e.account_id
          WHERE e.tenant = $1 AND a.malo_id = $2 AND a.mp_id = $3
            AND e.erledigt_at IS NULL",
    )
    .bind(tenant)
    .bind(malo_id)
    .bind(mp_id)
    .fetch_one(pool)
    .await
    .context("compute_verzug_ct: open objections")?;

    Ok((offen - einwaende).max(0))
}

/// Recompute `accounts.verzug_ct` from the ledger and store it.
///
/// Set absolutely, never incremented — like `balance_ct`, and for the same
/// reason: a cache that is added to can drift, and this one decides whether a
/// household is disconnected.
///
/// Call after anything that changes what is open: a posting, a manual clearing,
/// a clearing reset, or an objection being raised or resolved.
///
/// # Errors
///
/// Propagates database and ledger errors.
pub async fn refresh_verzug(
    ledger: &PgLedger,
    pool: &PgPool,
    tenant: &str,
    malo_id: &str,
    mp_id: &str,
) -> anyhow::Result<i64> {
    let verzug = compute_verzug_ct(ledger, pool, tenant, malo_id, mp_id).await?;
    sqlx::query(
        "UPDATE accounts SET verzug_ct = $1, updated_at = now() \
         WHERE malo_id = $2 AND mp_id = $3 AND tenant = $4",
    )
    .bind(verzug)
    .bind(malo_id)
    .bind(mp_id)
    .bind(tenant)
    .execute(pool)
    .await
    .context("refresh_verzug")?;
    Ok(verzug)
}

/// Re-clear and recompute the Verzug for every account carrying an open dunning
/// case.
///
/// The daily worker's safety net, and it has to cover both halves. Most
/// refreshes ride the posting that caused them, but an objection lapsing and an
/// instalment falling due both move the Verzug with no posting behind them —
/// and the FIFO clearing that a posting carries is deliberately *best effort*
/// ([`post_entry`] logs and continues rather than failing the money post), so a
/// transient failure there leaves a paid invoice sitting at its gross residual.
///
/// The Verzug is computed **from those residuals**. Refreshing the cache without
/// re-running the clearing would therefore re-derive the same wrong arrears
/// every day, escalate a paid-up customer through the Mahnstufen and hand the
/// §§ 41f/41g sequence a debt that does not exist. Both run here, clearing
/// first.
///
/// # Errors
///
/// Propagates database and ledger errors.
pub async fn refresh_verzug_for_open_cases(
    ledger: &PgLedger,
    pool: &PgPool,
    tenant: &str,
) -> anyhow::Result<u64> {
    let rows = sqlx::query(
        r"SELECT DISTINCT a.malo_id, a.mp_id
          FROM dunning_cases dc
          JOIN accounts a ON a.account_id = dc.account_id
          WHERE dc.tenant = $1 AND dc.resolved_at IS NULL",
    )
    .bind(tenant)
    .fetch_all(pool)
    .await
    .context("refresh_verzug_for_open_cases")?;

    let today = mako_fristen::heute();
    let mut n = 0u64;
    for r in rows {
        let malo_id: String = r.try_get("malo_id")?;
        let mp_id: String = r.try_get("mp_id")?;
        // Idempotent: `apply_fifo_clearing` returns `None` when nothing is left
        // to match, so a re-run on an already-cleared account is a no-op.
        if let Err(e) = ledger.apply_fifo_clearing(&mp_id, &malo_id, today).await {
            tracing::warn!(malo = %malo_id, error = %e, "FIFO re-clearing failed");
        }
        if let Err(e) = refresh_verzug(ledger, pool, tenant, &malo_id, &mp_id).await {
            tracing::warn!(malo = %malo_id, error = %e, "Verzug refresh failed");
        } else {
            n += 1;
        }
    }
    Ok(n)
}

/// Close every open dunning case whose account no longer owes anything.
///
/// Runs before every escalation step, so a settled case cannot be escalated,
/// collect another Mahngebühr, or feed the §§ 41f/41g sequence.
///
/// Settled means `verzug_ct <= 0`: the supply debt is gone. An unpaid Mahngebühr
/// keeps the receivable open but is not a ground to disconnect anyone, so it must
/// not keep the § 41f sequence alive either.
///
/// Closing a case clears its phase marks: a later default is a *new* default and
/// must start again at the Androhung with its own 4-Wochen-Frist.
///
/// Returns the number of cases closed.
///
/// # Errors
///
/// Propagates database errors.
pub async fn settle_paid_dunning_cases(pool: &PgPool, tenant: &str) -> anyhow::Result<u64> {
    let n = sqlx::query(
        r"UPDATE dunning_cases dc
          SET resolved_at = now(),
              sperrandrohung_at = NULL, sperrankuendigung_at = NULL,
              geplantes_sperrdatum = NULL
          FROM accounts a
          WHERE a.account_id = dc.account_id
            AND dc.tenant = $1
            AND dc.resolved_at IS NULL
            AND a.verzug_ct <= 0",
    )
    .bind(tenant)
    .execute(pool)
    .await
    .context("settle_paid_dunning_cases")?
    .rows_affected();
    if n > 0 {
        tracing::info!(
            closed = n,
            "accountingd: dunning cases settled — receivable paid"
        );
    }
    Ok(n)
}

/// What holds automatic dunning back: no Mahnstufe is opened or escalated, and
/// no Mahngebühr charged, on an account with
///
/// * a live `dunning_locks` row of any ground — the table's own definition is a
///   reason to stop dunning the account; for `insolvenz` § 87 InsO leaves the
///   claim to the Insolvenzverfahren;
/// * an `ACTIVE` payment plan — a Ratenzahlungsvereinbarung defers the claims
///   it covers.
///
/// A lifted or lapsed lock and a plan that is no longer `ACTIVE` re-open
/// dunning on the next run.
const MAHNSPERRE: &str = r"AND NOT EXISTS (
                SELECT 1 FROM dunning_locks il
                WHERE il.account_id = a.account_id
                  AND il.tenant = a.tenant
                  AND il.aufgehoben_at IS NULL
                  AND il.valid_from <= heute()
                  AND (il.valid_to IS NULL OR il.valid_to >= heute()))
            AND NOT EXISTS (
                SELECT 1 FROM payment_plans ip
                WHERE ip.account_id = a.account_id
                  AND ip.tenant = a.tenant
                  AND ip.status = 'ACTIVE')";

/// What each Mahnstufe charges and how long it gives the customer to pay,
/// index 0 = Mahnstufe 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mahnstufen {
    /// The Mahngebühr in ct; zero books nothing.
    pub gebuehr_ct: [i64; 3],
    /// The Zahlungsfrist the Mahnung states, in calendar days from its issue.
    /// The operator's decision — read from configuration, never defaulted.
    pub zahlungsfrist_tage: [u16; 3],
}

impl Mahnstufen {
    /// The due date a Mahnung of `stufe` (1–3) issued on `today` states.
    #[must_use]
    pub fn faellig(&self, stufe: usize, today: Date) -> Date {
        today + time::Duration::days(i64::from(self.zahlungsfrist_tage[stufe - 1]))
    }
}

/// The daily dunning run: re-derive the Verzug, close what is paid, open
/// Mahnstufe 1 for newly overdue accounts and escalate 1 → 2 → 3, each Mahnung
/// carrying the Gebühr and Zahlungsfrist `stufen` configures for its Stufe.
///
/// # Errors
///
/// Propagates database and ledger errors.
pub async fn run_auto_dunning(
    ledger: &PgLedger,
    pool: &PgPool,
    tenant: &str,
    grace_days: i64,
    stufen: &Mahnstufen,
) -> anyhow::Result<AutoDunningResult> {
    let [fee_stufe1_ct, fee_stufe2_ct, fee_stufe3_ct] = stufen.gebuehr_ct;
    let today = mako_fristen::heute();

    // Idempotency check — skip if already ran today.
    let already: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM auto_dunning_runs WHERE tenant = $1 AND run_date = $2)",
    )
    .bind(tenant)
    .bind(today)
    .fetch_one(pool)
    .await
    .context("auto_dunning: idempotency check")?;

    if already {
        tracing::debug!(%tenant, %today, "accountingd: auto-dunning already ran today — skipping");
        return Ok(AutoDunningResult {
            mahnstufe1_created: 0,
            escalated: 0,
            sperrauftrag_triggered: 0,
        });
    }

    // ── Step 0a: re-derive the Verzug ────────────────────────────────────────
    // An objection lapsing and an instalment falling due both move the arrears
    // with no posting behind them.
    let refreshed = refresh_verzug_for_open_cases(ledger, pool, tenant)
        .await
        .context("auto_dunning: refresh Verzug")?;
    tracing::debug!(refreshed, "accountingd: Verzug caches re-derived");

    // ── Step 0b: close what has been paid ────────────────────────────────────
    // Runs *before* every escalation step. A case whose receivable is settled
    // must not be escalated, must not collect another Mahngebühr, and must not
    // feed the §§41f/41g disconnection sequence.
    let settled = settle_paid_dunning_cases(pool, tenant)
        .await
        .context("auto_dunning: settle paid cases")?;
    if settled > 0 {
        tracing::info!(settled, "accountingd: auto-dunning closed settled cases");
    }

    let mut mahnstufe1_created: u32 = 0;
    let mut escalated: u32 = 0;
    let mut sperrauftrag_triggered: u32 = 0;
    let cutoff = today - time::Duration::days(grace_days);

    // ── Step 1: Create Mahnstufe 1 for newly overdue accounts ─────────────────
    //
    // Qualifying accounts:
    //   - verzug_ct > 0 — open supply debt, the same figure step 0b closes on
    //   - Not an EEG plant account (`is_eeg_anlagenkonto`) — a Rückforderung is
    //     no supply debt; every step below and every §§ 41f/41g phase skips it
    //   - No active (unresolved) Mahnstufe 1 dunning case
    //   - Oldest RECHNUNG debit is older than grace_days (billing date ≤ cutoff)
    //   - Not anonymized
    // Pre-filter cheaply in SQL on the Verzug cache + no-open-case; the "debt
    // aged past grace" signal comes from the ledger (a charge booked on/before
    // cutoff), checked per candidate below. `post_entry` refreshes `verzug_ct`
    // after every posting, so the cache is current for any account a payment
    // has touched.
    let prefiltered: Vec<(Uuid, String, String, i64)> =
        sqlx::query(mako_service::sql::dynamic(format!(
            r"SELECT a.account_id, a.malo_id, a.mp_id, a.balance_ct
          FROM accounts a
          WHERE a.tenant = $1
            AND a.verzug_ct > 0
            AND a.anonymized_at IS NULL
            AND NOT EXISTS (SELECT 1 FROM eeg_belege b
                            WHERE b.tenant = a.tenant AND b.account_id = a.account_id)
            {MAHNSPERRE}
            AND NOT EXISTS (
                SELECT 1 FROM dunning_cases dc
                WHERE dc.account_id = a.account_id
                  AND dc.resolved_at IS NULL
            )",
        )))
        .bind(tenant)
        .fetch_all(pool)
        .await
        .context("auto_dunning: find Mahnstufe1 candidates")?
        .into_iter()
        .map(|r| {
            (
                r.try_get::<Uuid, _>("account_id").unwrap_or(Uuid::nil()),
                r.try_get::<String, _>("malo_id").unwrap_or_default(),
                r.try_get::<String, _>("mp_id").unwrap_or_default(),
                r.try_get::<i64, _>("balance_ct").unwrap_or(0),
            )
        })
        .collect();

    let mut candidates: Vec<(Uuid, String, String, i64)> = Vec::new();
    for cand in prefiltered {
        if ledger
            .has_debit_on_or_before(&cand.2, &cand.1, cutoff)
            .await
            .unwrap_or(false)
        {
            candidates.push(cand);
        }
    }

    let stufe1_due_date = stufen.faellig(1, today);

    for (account_id, malo_id, mp_id, balance_ct) in &candidates {
        create_dunning_case_announced(
            pool,
            tenant,
            *account_id,
            malo_id,
            mp_id,
            1,
            *balance_ct,
            stufe1_due_date,
            Some(MahnFee {
                ledger,
                fee_ct: fee_stufe1_ct,
                on: today,
            }),
        )
        .await
        .context("auto_dunning: create Mahnstufe1")?;

        mahnstufe1_created += 1;
        tracing::info!(
            account_id = %account_id,
            balance_ct,
            "accountingd: auto-dunning created Mahnstufe 1"
        );
    }

    // ── Step 2: Escalate Mahnstufe 1 → 2 ─────────────────────────────────────
    // `a.balance_ct`, not `dc.amount_due_ct`: a Mahnung demands what is open
    // **now**, so a partial payment between two Stufen has to reduce it.
    let overdue_stufe1: Vec<(Uuid, Uuid, String, String, i64)> =
        sqlx::query(mako_service::sql::dynamic(format!(
            r"SELECT dc.id, dc.account_id, a.malo_id, a.mp_id, a.balance_ct AS amount_due_ct
          FROM dunning_cases dc
          JOIN accounts a ON a.account_id = dc.account_id
          WHERE dc.tenant = $1
            AND dc.stufe = 1
            AND dc.resolved_at IS NULL
            AND dc.due_date < $2
            -- Escalate only accounts that still owe supply debt — the same
            -- figure step 0b closes a case on. `due_date` alone would walk a
            -- paid-up customer to Mahnstufe 3, and `balance_ct` would keep the
            -- chain alive on the Mahngebühr the previous Stufe just charged.
            AND a.verzug_ct > 0
            AND NOT EXISTS (SELECT 1 FROM eeg_belege b
                            WHERE b.tenant = a.tenant AND b.account_id = a.account_id)
            {MAHNSPERRE}",
        )))
        .bind(tenant)
        .bind(today)
        .fetch_all(pool)
        .await
        .context("auto_dunning: find overdue Mahnstufe1")?
        .into_iter()
        .map(|r| {
            (
                r.try_get::<Uuid, _>("id").unwrap_or(Uuid::nil()),
                r.try_get::<Uuid, _>("account_id").unwrap_or(Uuid::nil()),
                r.try_get::<String, _>("malo_id").unwrap_or_default(),
                r.try_get::<String, _>("mp_id").unwrap_or_default(),
                r.try_get::<i64, _>("amount_due_ct").unwrap_or(0),
            )
        })
        .collect();

    let stufe2_due_date = stufen.faellig(2, today);

    for (old_case_id, account_id, malo_id, mp_id, amount_due_ct) in &overdue_stufe1 {
        // The old Mahnstufe is resolved in the transaction that opens the
        // next one.
        escalate_dunning_case_announced(
            pool,
            *old_case_id,
            tenant,
            *account_id,
            malo_id,
            mp_id,
            2,
            *amount_due_ct,
            stufe2_due_date,
            Some(MahnFee {
                ledger,
                fee_ct: fee_stufe2_ct,
                on: today,
            }),
        )
        .await
        .context("auto_dunning: create Mahnstufe2")?;

        escalated += 1;
        tracing::info!(account_id = %account_id, "accountingd: auto-dunning escalated to Mahnstufe 2");
    }

    // ── Step 3: Escalate Mahnstufe 2 → 3 + Sperrauftrag ─────────────────────
    // `a.balance_ct`, not `dc.amount_due_ct`: a Mahnung demands what is open
    // **now**, so a partial payment between two Stufen has to reduce it.
    let overdue_stufe2: Vec<(Uuid, Uuid, String, String, i64)> =
        sqlx::query(mako_service::sql::dynamic(format!(
            r"SELECT dc.id, dc.account_id, a.malo_id, a.mp_id, a.balance_ct AS amount_due_ct
          FROM dunning_cases dc
          JOIN accounts a ON a.account_id = dc.account_id
          WHERE dc.tenant = $1
            AND dc.stufe = 2
            AND dc.resolved_at IS NULL
            AND dc.due_date < $2
            -- Escalate only accounts that still owe supply debt — the same
            -- figure step 0b closes a case on. `due_date` alone would walk a
            -- paid-up customer to Mahnstufe 3, and `balance_ct` would keep the
            -- chain alive on the Mahngebühr the previous Stufe just charged.
            AND a.verzug_ct > 0
            AND NOT EXISTS (SELECT 1 FROM eeg_belege b
                            WHERE b.tenant = a.tenant AND b.account_id = a.account_id)
            {MAHNSPERRE}",
        )))
        .bind(tenant)
        .bind(today)
        .fetch_all(pool)
        .await
        .context("auto_dunning: find overdue Mahnstufe2")?
        .into_iter()
        .map(|r| {
            (
                r.try_get::<Uuid, _>("id").unwrap_or(Uuid::nil()),
                r.try_get::<Uuid, _>("account_id").unwrap_or(Uuid::nil()),
                r.try_get::<String, _>("malo_id").unwrap_or_default(),
                r.try_get::<String, _>("mp_id").unwrap_or_default(),
                r.try_get::<i64, _>("amount_due_ct").unwrap_or(0),
            )
        })
        .collect();

    let stufe3_due_date = stufen.faellig(3, today);

    for (old_case_id, account_id, malo_id, mp_id, amount_due_ct) in &overdue_stufe2 {
        // The old Mahnstufe is resolved in the transaction that opens the
        // next one.
        escalate_dunning_case_announced(
            pool,
            *old_case_id,
            tenant,
            *account_id,
            malo_id,
            mp_id,
            3,
            *amount_due_ct,
            stufe3_due_date,
            Some(MahnFee {
                ledger,
                fee_ct: fee_stufe3_ct,
                on: today,
            }),
        )
        .await
        .context("auto_dunning: create Mahnstufe3")?;

        escalated += 1;
        sperrauftrag_triggered += 1;
        tracing::warn!(account_id = %account_id, "accountingd: auto-dunning escalated to Mahnstufe 3 — Sperrauftrag triggered");
    }

    // Record this run (idempotency guard + audit trail).
    sqlx::query(
        "INSERT INTO auto_dunning_runs
             (tenant, run_date, accounts_checked, dunning_created, dunning_escalated)
         VALUES ($1, $2, $3, $4, $5)
         ON CONFLICT (tenant, run_date) DO NOTHING",
    )
    .bind(tenant)
    .bind(today)
    .bind(candidates.len() as i32 + overdue_stufe1.len() as i32 + overdue_stufe2.len() as i32)
    .bind(mahnstufe1_created as i32)
    .bind(escalated as i32)
    .execute(pool)
    .await
    .context("auto_dunning: record run")?;

    Ok(AutoDunningResult {
        mahnstufe1_created,
        escalated,
        sperrauftrag_triggered,
    })
}

// ── SKR double-entry mapping now lives in the doubleentry ledger ──────────────
//
// The SKR 03/04 journal mapping (JournalMapping / journal_mapping) and the
// `journal_lines` shadow inserter are gone. accountingd's chart of accounts and
// the entry_type→postings mapping live in `ledger.rs` (Chart::contra); doubleentry
// posts the balanced entry and enforces Soll=Haben in-engine and in its schema.

// ── Aging analysis ────────────────────────────────────────────────────────────

/// Aging bucket for open receivables.
#[derive(Debug, Serialize)]
pub struct AgingBucket {
    pub bucket: &'static str, // "0-30d", "31-60d", "61-90d", ">90d"
    pub account_count: i64,
    pub total_ct: i64,
    pub total_eur: String,
}

/// Aging analysis: group overdue account balances by days-overdue bucket.
///
/// Uses `accounts.balance_ct` (cached) as the outstanding amount per MaLo.
/// Overdue date is approximated from the oldest unresolved `dunning_cases.issued_at`
/// when present, or the account `updated_at` otherwise.
///
/// Returns four buckets: 0–30 days, 31–60 days, 61–90 days, >90 days.
pub async fn list_aging_buckets(pool: &PgPool, tenant: &str) -> anyhow::Result<Vec<AgingBucket>> {
    let rows = sqlx::query(
        r"SELECT
            CASE
                WHEN age_days <= 30  THEN '0-30d'
                WHEN age_days <= 60  THEN '31-60d'
                WHEN age_days <= 90  THEN '61-90d'
                ELSE '>90d'
            END AS bucket,
            COUNT(*)                 AS account_count,
            COALESCE(SUM(balance_ct), 0)::bigint AS total_ct
          FROM (
              SELECT a.balance_ct,
                     EXTRACT(DAY FROM (now() - COALESCE(
                         (SELECT MIN(dc.issued_at) FROM dunning_cases dc
                          WHERE dc.account_id = a.account_id AND dc.resolved_at IS NULL),
                         a.updated_at
                     )))::INT AS age_days
              FROM accounts a
              WHERE a.tenant = $1 AND a.balance_ct > 0
          ) sub
          GROUP BY bucket
          ORDER BY MIN(age_days)",
    )
    .bind(tenant)
    .fetch_all(pool)
    .await
    .context("list_aging_buckets")?;

    let mut buckets = Vec::with_capacity(4);
    // Ensure all four buckets are present even if empty
    for (label, min_days, max_days) in &[
        ("0-30d", 0i32, 30i32),
        ("31-60d", 31, 60),
        ("61-90d", 61, 90),
        (">90d", 91, i32::MAX),
    ] {
        let (account_count, total_ct) = rows
            .iter()
            .find(|r| {
                r.try_get::<&str, _>("bucket")
                    .map(|b| b == *label)
                    .unwrap_or(false)
            })
            .map(|r| {
                (
                    r.try_get::<i64, _>("account_count").unwrap_or(0),
                    r.try_get::<i64, _>("total_ct").unwrap_or(0),
                )
            })
            .unwrap_or((0, 0));
        let _ = (min_days, max_days); // used only for ordering above
        buckets.push(AgingBucket {
            bucket: label,
            account_count,
            total_ct,
            total_eur: crate::handlers::format_ct_as_eur(total_ct),
        });
    }
    Ok(buckets)
}

// ── Interest charges (Verzugszinsen §288 BGB) ─────────────────────────────────

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct InterestChargeRow {
    pub id: Uuid,
    pub account_id: Uuid,
    pub tenant: String,
    pub invoice_reference: Option<String>,
    pub principal_ct: i64,
    pub interest_ct: i64,
    pub rate_pct: rust_decimal::Decimal,
    pub ecb_base_rate_pct: rust_decimal::Decimal,
    pub period_from: time::Date,
    pub period_to: time::Date,
    pub legal_basis: String,
    pub ledger_entry_id: Option<Uuid>,
    /// One entry per § 247 BGB rate in force during the period.
    pub rate_segments: serde_json::Value,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
}

/// Fetch the Basiszinssatz (§247 BGB) in force on a date, from `ecb_base_rates`.
///
/// Returns the rate valid on the given `reference_date` (or today if None).
///
/// # Errors
///
/// Fails when no announced rate covers the date. The Basiszinssatz is a figure
/// the Deutsche Bundesbank announces — it cannot be estimated, and §288 BGB
/// interest computed on a guessed one is money charged to a customer on a basis
/// that does not exist. Refusing leaves the receivable unchanged; seed the
/// announced rate and the charge succeeds.
pub async fn fetch_ecb_base_rate(
    pool: &PgPool,
    reference_date: Option<time::Date>,
) -> anyhow::Result<rust_decimal::Decimal> {
    let date = reference_date.unwrap_or_else(mako_fristen::heute);
    let row = sqlx::query(
        "SELECT rate_pct FROM ecb_base_rates WHERE valid_from <= $1 ORDER BY valid_from DESC LIMIT 1",
    )
    .bind(date)
    .fetch_optional(pool)
    .await
    .context("fetch_ecb_base_rate")?;

    match row {
        Some(r) => Ok(r.try_get("rate_pct")?),
        None => anyhow::bail!(
            "no Basiszinssatz (\u{a7}247 BGB) announced for {date} in ecb_base_rates \u{2014} \
             \u{a7}288 BGB interest cannot be computed without it. Seed the Deutsche \
             Bundesbank rate for the period."
        ),
    }
}

/// The § 247 BGB Basiszinssatz segments covering the half-open `[from, to)`.
///
/// The Basiszinssatz changes on 1 January and 1 July, so a Verzugszeitraum of
/// any length can span two or more of them. § 288 BGB applies the rate *in
/// force* to the days it was in force; one rate over the whole period is a
/// different number, and the `interest_charges` row would state a `rate_pct`
/// that was not in force for most of the days it charges.
///
/// Returns one `(from, to, rate_pct)` per rate in force, in date order, always
/// covering `[from, to)` exactly.
///
/// # Errors
///
/// Fails when no announced rate covers the start of the period — the same
/// refusal as [`fetch_ecb_base_rate`], for the same reason.
pub async fn fetch_ecb_base_rate_segments(
    pool: &PgPool,
    from: time::Date,
    to: time::Date,
) -> anyhow::Result<Vec<(time::Date, time::Date, rust_decimal::Decimal)>> {
    let opening = fetch_ecb_base_rate(pool, Some(from)).await?;

    // Every announcement that takes effect strictly inside the period splits it.
    let changes: Vec<(time::Date, rust_decimal::Decimal)> = sqlx::query(
        "SELECT valid_from, rate_pct FROM ecb_base_rates \
         WHERE valid_from > $1 AND valid_from < $2 ORDER BY valid_from ASC",
    )
    .bind(from)
    .bind(to)
    .fetch_all(pool)
    .await
    .context("fetch_ecb_base_rate_segments")?
    .into_iter()
    .map(|r| {
        (
            r.try_get::<time::Date, _>("valid_from").unwrap_or(from),
            r.try_get::<rust_decimal::Decimal, _>("rate_pct")
                .unwrap_or(opening),
        )
    })
    .collect();

    let mut segments = Vec::with_capacity(changes.len() + 1);
    let mut cursor = from;
    let mut rate = opening;
    for (change_at, next_rate) in changes {
        if change_at > cursor {
            segments.push((cursor, change_at, rate));
        }
        cursor = change_at;
        rate = next_rate;
    }
    if to > cursor {
        segments.push((cursor, to, rate));
    }
    Ok(segments)
}

/// Create a Verzugszinsen (§ 288 BGB) charge and its linked ledger entry.
///
/// The rate is read from `accounts.verbraucher` (§ 13 BGB), the same fact the
/// § 288 Abs. 5 Pauschale reads, so the two cannot disagree: nine Prozentpunkte
/// über dem Basiszinssatz (Abs. 2) only where the account records „kein
/// Verbraucher", otherwise five (Abs. 1). Abs. 2 applies „bei
/// Rechtsgeschäften, an denen ein Verbraucher nicht beteiligt ist", so an
/// unrecorded status is not charged the higher rate.
///
/// The period is split at every § 247 BGB Stichtag it crosses and each segment
/// is charged at the rate in force for it; the row's `rate_pct` is the
/// resulting effective annual rate and `rate_segments` carries the breakdown a
/// disputing customer would ask for.
#[expect(
    clippy::too_many_arguments,
    reason = "each argument is a separate input of this operation; a parameter struct would exist for this one call"
)]
pub async fn create_interest_charge(
    ledger: &PgLedger,
    pool: &PgPool,
    account_id: Uuid,
    tenant: &str,
    malo_id: &str,
    mp_id: &str,
    invoice_reference: Option<&str>,
    principal_ct: i64,
    period_from: time::Date,
    period_to: time::Date,
) -> anyhow::Result<InterestChargeRow> {
    let days = (period_to - period_from).whole_days();
    if days <= 0 {
        anyhow::bail!("interest period_to must be after period_from");
    }
    let verbraucher: Option<bool> = sqlx::query_scalar(
        "SELECT verbraucher FROM accounts WHERE account_id = $1 AND tenant = $2",
    )
    .bind(account_id)
    .bind(tenant)
    .fetch_optional(pool)
    .await
    .context("create_interest_charge: account")?
    .flatten();
    let abs2 = verbraucher == Some(false);

    let segments = fetch_ecb_base_rate_segments(pool, period_from, period_to).await?;
    let mut interest_ct: i64 = 0;
    let mut breakdown = Vec::with_capacity(segments.len());
    for (seg_from, seg_to, ecb) in &segments {
        let seg_days = (*seg_to - *seg_from).whole_days();
        let (seg_ct, seg_rate) =
            crate::sepa::calculate_interest_ct(principal_ct, *ecb, abs2, seg_days);
        interest_ct += seg_ct;
        breakdown.push(serde_json::json!({
            "from": seg_from.to_string(),
            "to": seg_to.to_string(),
            "days": seg_days,
            // `.normalize()`, because `ecb_base_rates.rate_pct` is
            // `NUMERIC(6,3)` and the column's scale would otherwise leak into
            // the audit trail as „6.270" for a rate published as 6,27 %.
            // Normalising strips trailing zeros without changing the value, so
            // recomputing the interest from the stated rate still agrees —
            // which rounding here would not guarantee.
            "ecb_base_rate_pct": ecb.normalize().to_string(),
            "rate_pct": seg_rate.normalize().to_string(),
            "interest_ct": seg_ct,
        }));
    }
    if interest_ct <= 0 {
        anyhow::bail!("calculated interest is zero — check principal and period");
    }
    let rate_segments = serde_json::Value::Array(breakdown);

    // The rate the row states is the one the whole charge works out to, so a
    // customer recomputing `principal × rate × days / 36500` reaches the booked
    // figure whether or not the period crossed a Stichtag. The per-segment rates
    // stay in `rate_segments`.
    let annual_rate = (rust_decimal::Decimal::from(interest_ct)
        * rust_decimal::Decimal::from(36500)
        / (rust_decimal::Decimal::from(principal_ct) * rust_decimal::Decimal::from(days)))
    .round_dp_with_strategy(3, rust_decimal::RoundingStrategy::MidpointAwayFromZero);
    // The opening rate is the audit anchor: it is the one in force when the
    // Verzug began.
    let ecb_rate = segments
        .first()
        .map_or(rust_decimal::Decimal::ZERO, |(_, _, r)| *r);

    let legal_basis = if abs2 {
        "\u{00a7}288 Abs. 2 BGB"
    } else {
        "\u{00a7}288 Abs. 1 BGB"
    };

    // `VERZUGSZINSEN`, not `MAHNGEBUEHR`: both are Verzugsschaden and stay out of
    // the § 41f Abs. 3 arrears, but § 275 HGB reports Zinsen und ähnliche Erträge
    // separately from sonstige betriebliche Erträge, so they book to different GL
    // accounts. Deterministic idempotency key per malo + period.
    let interest = draft(
        malo_id,
        mp_id,
        "VERZUGSZINSEN",
        interest_ct,
        &format!("interest:{malo_id}:{period_from}:{period_to}"),
        None,
        invoice_reference,
        period_to,
        period_to,
        Some(legal_basis),
        None,
    );

    // The booking draft, the satellite row, the outbox announcement and the
    // idempotency guard all commit together, so a charge never exists without
    // its booking or its announcement.
    let mut tx = pool.begin().await?;
    let ledger_id = crate::booking::stage(&mut tx, ledger, tenant, &interest).await?;
    let row = sqlx::query_as::<_, InterestChargeRow>(
        r"INSERT INTO interest_charges
              (account_id, tenant, invoice_reference, principal_ct, interest_ct, rate_pct,
               ecb_base_rate_pct, period_from, period_to, legal_basis,
               ledger_entry_id, rate_segments)
          VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12)
          ON CONFLICT (tenant, account_id, period_from, period_to) DO NOTHING
          RETURNING *",
    )
    .bind(account_id)
    .bind(tenant)
    .bind(invoice_reference)
    .bind(principal_ct)
    .bind(interest_ct)
    .bind(annual_rate)
    .bind(ecb_rate)
    .bind(period_from)
    .bind(period_to)
    .bind(legal_basis)
    .bind(ledger_id)
    .bind(&rate_segments)
    .fetch_optional(&mut *tx)
    .await
    .context("create_interest_charge: insert")?;

    let Some(row) = row else {
        // Already charged for this period — return the existing row and do not
        // announce again.
        tx.rollback().await.ok();
        return sqlx::query_as::<_, InterestChargeRow>(
            "SELECT * FROM interest_charges \
             WHERE tenant = $1 AND account_id = $2 AND period_from = $3 AND period_to = $4",
        )
        .bind(tenant)
        .bind(account_id)
        .bind(period_from)
        .bind(period_to)
        .fetch_one(pool)
        .await
        .context("create_interest_charge: fetch existing");
    };

    // Verzugszinsen are a charge to the customer, so the ERP has to learn of
    // them to put them on the next statement. `INTEREST_CHARGED` was declared
    // in the catalog and never emitted.
    let ce = mako_service::CloudEvent::typed(
        mako_service::source("accountingd", tenant),
        malo_id,
        &crate::events::InterestCharged {
            malo_id: malo_id.to_string(),
            lf_mp_id: mp_id.to_string(),
            principal_ct,
            interest_ct,
            interest_eur: crate::handlers::format_ct_as_eur(interest_ct),
            rate_pct: annual_rate.normalize().to_string(),
            period_from: period_from.to_string(),
            period_to: period_to.to_string(),
            rechtsgrundlage: legal_basis.to_string(),
            invoice_reference: invoice_reference.map(str::to_owned),
        },
    )?;
    mako_service::outbox::enqueue(&mut tx, &ce).await?;
    tx.commit().await?;
    if let Err(e) = crate::booking::book(ledger, pool, tenant, &interest.idempotency).await {
        tracing::warn!(malo = %malo_id, error = %e, "accountingd: Verzugszinsen booking deferred to recovery");
    }

    Ok(row)
}

/// List interest charges for an account.
pub async fn list_interest_charges(
    pool: &PgPool,
    account_id: Uuid,
    tenant: &str,
    limit: i64,
) -> anyhow::Result<Vec<InterestChargeRow>> {
    sqlx::query_as::<_, InterestChargeRow>(
        "SELECT * FROM interest_charges WHERE account_id = $1 AND tenant = $2 \
         ORDER BY created_at DESC LIMIT $3",
    )
    .bind(account_id)
    .bind(tenant)
    .bind(limit)
    .fetch_all(pool)
    .await
    .context("list_interest_charges")
}

// ── Payment plans (Zahlungsvereinbarung) ──────────────────────────────────────

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct PaymentPlanRow {
    pub plan_id: Uuid,
    pub account_id: Uuid,
    pub tenant: String,
    pub total_ct: i64,
    pub installment_ct: i64,
    pub installment_count: i32,
    pub billing_day: i16,
    pub status: String,
    pub dunning_case_id: Option<Uuid>,
    /// The Abwendungsvereinbarung lock this plan is the Ratenzahlung of.
    pub abwendung_lock_id: Option<Uuid>,
    #[serde(with = "time::serde::rfc3339::option")]
    pub defaulted_at: Option<OffsetDateTime>,
    pub operator_sub: Option<String>,
    pub note: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct PaymentPlanInstallmentRow {
    pub id: Uuid,
    pub plan_id: Uuid,
    pub tenant: String,
    pub installment_no: i32,
    pub due_date: time::Date,
    pub amount_ct: i64,
    pub status: String,
    pub ledger_entry_id: Option<Uuid>,
    #[serde(with = "time::serde::rfc3339::option")]
    pub paid_at: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreatePaymentPlanRequest {
    pub malo_id: String,
    pub lf_mp_id: Option<String>,
    pub total_ct: i64,
    pub installment_ct: i64,
    pub billing_day: i16,
    pub first_due_date: String, // ISO 8601 date
    pub dunning_case_id: Option<Uuid>,
    /// The live `abwendungsvereinbarung` lock on the same account this plan is
    /// the Ratenzahlung of (§ 41g Abs. 1 S. 3 Nr. 1 EnWG). When the plan goes
    /// `DEFAULTED`, the lock is lifted with `vereinbarung_gebrochen`.
    #[serde(default)]
    pub abwendung_lock_id: Option<Uuid>,
    pub note: Option<String>,
    pub operator_sub: Option<String>,
}

/// Create a payment plan and its installment schedule.
///
/// The number of installments is `ceil(total_ct / installment_ct)`, and the
/// final one carries the remainder so the schedule sums back to `total_ct`
/// exactly.
///
/// Installments fall due in successive calendar months from `first_due_date`,
/// keeping that date's day of month. `billing_day` is recorded on the plan for
/// the collection run; it does not move the due dates, because a plan agreed to
/// start on a stated day must not silently start on a different one.
///
/// The plan and its whole schedule are written in **one transaction**: a plan
/// whose installments are missing is a debt with no way to pay it down, and the
/// dunning run reads the two together.
///
/// The account is `req.lf_mp_id`'s, or `default_lf_mp_id`'s when the request
/// names none — the configured Lieferant, never the tenant.
pub async fn create_payment_plan(
    pool: &PgPool,
    tenant: &str,
    default_lf_mp_id: &str,
    req: CreatePaymentPlanRequest,
) -> anyhow::Result<Uuid> {
    use time::format_description::well_known::Iso8601;

    // Checked before any arithmetic: `total_ct + installment_ct - 1` divides by
    // `installment_ct`, so a zero here is a panic and a negative one silently
    // inverts the schedule.
    if req.installment_ct <= 0 {
        anyhow::bail!("installment_ct must be > 0, got {}", req.installment_ct);
    }
    if req.total_ct <= 0 {
        anyhow::bail!("total_ct must be > 0, got {}", req.total_ct);
    }

    let first_due = time::Date::parse(&req.first_due_date, &Iso8601::DEFAULT)
        .context("parse first_due_date")?;

    // ceil(total/installment) without the `total + installment - 1` form,
    // which overflows near `i64::MAX`. Both operands are positive here.
    let installment_count =
        req.total_ct / req.installment_ct + i64::from(req.total_ct % req.installment_ct != 0);
    let installment_count = i32::try_from(installment_count)
        .context("installment_count does not fit in i32 — check total_ct/installment_ct")?;

    let last_offset = u32::try_from(installment_count - 1)?;
    mako_fristen::add_months(first_due, last_offset)
        .context("last installment exceeds the supported date range")?;

    let mut tx = pool.begin().await.context("create_payment_plan: begin")?;
    let mp_id = req.lf_mp_id.as_deref().unwrap_or(default_lf_mp_id);
    let account_id = upsert_account(&mut *tx, &req.malo_id, mp_id, tenant).await?;

    // The link is what lets a missed instalment break the agreement by itself,
    // so it must name the agreement this account actually holds.
    if let Some(lock_id) = req.abwendung_lock_id {
        let live: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM dunning_locks WHERE lock_id = $1 AND tenant = $2 \
             AND account_id = $3 AND grund = 'abwendungsvereinbarung' AND aufgehoben_at IS NULL)",
        )
        .bind(lock_id)
        .bind(tenant)
        .bind(account_id)
        .fetch_one(&mut *tx)
        .await
        .context("create_payment_plan: abwendung lock")?;
        if !live {
            anyhow::bail!(
                "abwendung_lock_id {lock_id} is not a live Abwendungsvereinbarung lock on this account"
            );
        }
    }

    let plan_id: Uuid = sqlx::query_scalar(
        r"INSERT INTO payment_plans
              (account_id, tenant, total_ct, installment_ct, installment_count,
               billing_day, dunning_case_id, operator_sub, note, abwendung_lock_id)
          VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)
          RETURNING plan_id",
    )
    .bind(account_id)
    .bind(tenant)
    .bind(req.total_ct)
    .bind(req.installment_ct)
    .bind(installment_count)
    .bind(req.billing_day)
    .bind(req.dunning_case_id)
    .bind(req.operator_sub.as_deref())
    .bind(req.note.as_deref())
    .bind(req.abwendung_lock_id)
    .fetch_one(&mut *tx)
    .await
    .context("create_payment_plan")?;

    let mut remaining = req.total_ct;
    for n in 0..installment_count {
        let due_date = mako_fristen::add_months(first_due, n as u32)
            .context("installment exceeds the supported date range")?;

        let amount = if n == installment_count - 1 {
            remaining // last installment covers any rounding remainder
        } else {
            req.installment_ct.min(remaining)
        };
        remaining -= amount;
        if amount <= 0 {
            break;
        }

        sqlx::query(
            "INSERT INTO payment_plan_installments \
             (plan_id, tenant, installment_no, due_date, amount_ct) VALUES ($1,$2,$3,$4,$5)",
        )
        .bind(plan_id)
        .bind(tenant)
        .bind(n + 1)
        .bind(due_date)
        .bind(amount)
        .execute(&mut *tx)
        .await
        .context("create_payment_plan: installment")?;
    }

    tx.commit().await.context("create_payment_plan: commit")?;

    Ok(plan_id)
}

/// List active payment plans for an account.
pub async fn list_payment_plans(
    pool: &PgPool,
    account_id: Uuid,
    tenant: &str,
) -> anyhow::Result<Vec<PaymentPlanRow>> {
    sqlx::query_as::<_, PaymentPlanRow>(
        "SELECT * FROM payment_plans WHERE account_id = $1 AND tenant = $2 ORDER BY created_at DESC",
    )
    .bind(account_id)
    .bind(tenant)
    .fetch_all(pool)
    .await
    .context("list_payment_plans")
}

/// Get a single payment plan with all its installments.
pub async fn get_payment_plan_with_installments(
    pool: &PgPool,
    plan_id: Uuid,
    tenant: &str,
) -> anyhow::Result<Option<(PaymentPlanRow, Vec<PaymentPlanInstallmentRow>)>> {
    let plan = sqlx::query_as::<_, PaymentPlanRow>(
        "SELECT * FROM payment_plans WHERE plan_id = $1 AND tenant = $2",
    )
    .bind(plan_id)
    .bind(tenant)
    .fetch_optional(pool)
    .await
    .context("get_payment_plan")?;

    let Some(plan) = plan else { return Ok(None) };

    let installments = sqlx::query_as::<_, PaymentPlanInstallmentRow>(
        "SELECT * FROM payment_plan_installments WHERE plan_id = $1 ORDER BY installment_no",
    )
    .bind(plan_id)
    .fetch_all(pool)
    .await
    .context("get_payment_plan: installments")?;

    Ok(Some((plan, installments)))
}

/// Cancel a payment plan (sets status = CANCELLED).
pub async fn cancel_payment_plan(
    pool: &PgPool,
    plan_id: Uuid,
    tenant: &str,
    operator_sub: Option<&str>,
) -> anyhow::Result<()> {
    let affected = sqlx::query(
        "UPDATE payment_plans SET status = 'CANCELLED', updated_at = now(), \
         operator_sub = COALESCE($3, operator_sub) \
         WHERE plan_id = $1 AND tenant = $2 AND status = 'ACTIVE'",
    )
    .bind(plan_id)
    .bind(tenant)
    .bind(operator_sub)
    .execute(pool)
    .await
    .context("cancel_payment_plan")?
    .rows_affected();

    if affected == 0 {
        anyhow::bail!("payment plan not found or not ACTIVE: {plan_id}");
    }
    Ok(())
}

/// Buchungsarten that move cash on the Kontokorrent: a `ZAHLUNG` (negative)
/// pays, a `BANKRUECKLAST` or `SEPA_STORNO` (positive) takes a payment back.
pub const PLAN_CASH_KINDS: &[&str] = &["ZAHLUNG", "BANKRUECKLAST", "SEPA_STORNO"];

/// What one [`run_payment_plans`] pass changed.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct PlanRunSummary {
    /// Instalments newly marked `PAID`.
    pub paid: u64,
    /// Plans with every instalment `PAID` or `WAIVED`, now `COMPLETED`.
    pub completed: u64,
    /// Plans with an instalment past due and unpaid, now `DEFAULTED`.
    pub defaulted: u64,
    /// Of those, plans whose Abwendungsvereinbarung lock was lifted with
    /// `vereinbarung_gebrochen` (§ 41g Abs. 1 S. 11 EnWG).
    pub vereinbarungen_gebrochen: u64,
}

/// Match payments to instalments and default the plans that missed one, for
/// every `ACTIVE` plan of `tenant` — one transaction per plan.
///
/// **Matching.** The cash booked on the plan's account since the day the plan
/// was made ([`PLAN_CASH_KINDS`], read from `booking_drafts`) pays the
/// instalments in schedule order, `WAIVED` ones skipped. It is recomputed
/// absolutely each pass, like every other cache here: an instalment the cash
/// covers is `PAID`, naming the payment that completed it and that payment's
/// booking date; one a Rücklast has uncovered again returns to `PENDING`. The
/// order is the ledger's own: the FIFO Zahlungszuordnung settles the oldest
/// debt — which a plan's arrears are — first.
///
/// **Default.** An instalment still `PENDING` after its due date (against
/// `heute()`) turns `OVERDUE` and the plan `DEFAULTED`, together. When the plan
/// is the Ratenzahlung of an Abwendungsvereinbarung, the same transaction
/// applies § 41g Abs. 1 S. 11 EnWG through [`vereinbarung_gebrochen`]: the lock
/// is lifted and the Ankündigung cleared, so the case returns to a fresh
/// § 41f Abs. 5 Ankündigung with no operator call.
///
/// `COMPLETED`, `CANCELLED` and `DEFAULTED` plans are never touched.
///
/// # Errors
///
/// Propagates database errors; a pass stops at the first failing plan, whose
/// transaction rolls back whole.
pub async fn run_payment_plans(pool: &PgPool, tenant: &str) -> anyhow::Result<PlanRunSummary> {
    let plans: Vec<Uuid> = sqlx::query_scalar(
        "SELECT plan_id FROM payment_plans WHERE tenant = $1 AND status = 'ACTIVE' \
         ORDER BY created_at",
    )
    .bind(tenant)
    .fetch_all(pool)
    .await
    .context("run_payment_plans: list")?;
    let mut summary = PlanRunSummary::default();
    for plan_id in plans {
        let mut tx = pool.begin().await.context("run_payment_plans: begin")?;
        settle_plan(&mut tx, tenant, plan_id, &mut summary).await?;
        tx.commit().await.context("run_payment_plans: commit")?;
    }
    Ok(summary)
}

/// One plan's pass of [`run_payment_plans`], inside the caller's transaction.
async fn settle_plan(
    conn: &mut sqlx::PgConnection,
    tenant: &str,
    plan_id: Uuid,
    summary: &mut PlanRunSummary,
) -> anyhow::Result<()> {
    // Locked, and re-checked ACTIVE: a concurrent cancel wins or waits.
    let Some(plan) = sqlx::query(
        r"SELECT p.account_id, p.abwendung_lock_id, a.malo_id, a.mp_id,
                 (p.created_at AT TIME ZONE 'Europe/Berlin')::date AS beginn
          FROM payment_plans p
          JOIN accounts a ON a.account_id = p.account_id
          WHERE p.plan_id = $1 AND p.tenant = $2 AND p.status = 'ACTIVE'
          FOR UPDATE OF p",
    )
    .bind(plan_id)
    .bind(tenant)
    .fetch_optional(&mut *conn)
    .await
    .context("settle_plan: plan")?
    else {
        return Ok(());
    };
    let account_id: Uuid = plan.try_get("account_id")?;
    let lock_id: Option<Uuid> = plan.try_get("abwendung_lock_id")?;
    let malo_id: String = plan.try_get("malo_id")?;
    let mp_id: String = plan.try_get("mp_id")?;
    let beginn: Date = plan.try_get("beginn")?;

    // The cash, oldest first: (entry, booking date, money in).
    let rows = sqlx::query(
        r"SELECT entry_id, entwurf FROM booking_drafts
          WHERE tenant = $1 AND status = 'gebucht'
            AND entwurf->>'malo_id' = $2 AND entwurf->>'mp_id' = $3
            AND entwurf->>'entry_type' = ANY($4)
          ORDER BY created_at",
    )
    .bind(tenant)
    .bind(&malo_id)
    .bind(&mp_id)
    .bind(PLAN_CASH_KINDS)
    .fetch_all(&mut *conn)
    .await
    .context("settle_plan: cash")?;
    let mut cash: Vec<(Uuid, Date, i64)> = Vec::with_capacity(rows.len());
    for r in rows {
        let draft: PostEntry = serde_json::from_value(r.try_get("entwurf")?)
            .context("settle_plan: decode booking draft")?;
        if draft.booking_date >= beginn {
            cash.push((r.try_get("entry_id")?, draft.booking_date, -draft.amount_ct));
        }
    }
    cash.sort_by_key(|&(_, on, _)| on);

    let instalments = sqlx::query(
        "SELECT id, amount_ct, status, due_date FROM payment_plan_installments \
         WHERE plan_id = $1 AND tenant = $2 AND status <> 'WAIVED' ORDER BY installment_no",
    )
    .bind(plan_id)
    .bind(tenant)
    .fetch_all(&mut *conn)
    .await
    .context("settle_plan: instalments")?;

    let today = mako_fristen::heute();
    let mut owed = 0i64;
    let mut open = 0usize;
    let mut overdue: Vec<Uuid> = Vec::new();
    for i in &instalments {
        let id: Uuid = i.try_get("id")?;
        let status: String = i.try_get("status")?;
        let due: Date = i.try_get("due_date")?;
        owed += i.try_get::<i64, _>("amount_ct")?;
        // The payment whose running total first reaches what is owed through
        // this instalment completed it.
        let mut running = 0i64;
        let completed_by = cash.iter().find(|&&(_, _, amount)| {
            running += amount;
            running >= owed
        });
        // A covering payment that a later Rücklast took back does not count:
        // the instalment is paid only while the net cash covers it.
        let net: i64 = cash.iter().map(|&(_, _, a)| a).sum();
        match completed_by {
            Some(&(entry, on, _)) if net >= owed => {
                if status != "PAID" {
                    sqlx::query(
                        "UPDATE payment_plan_installments SET status = 'PAID', \
                         ledger_entry_id = $2, \
                         paid_at = ($3::date)::timestamp AT TIME ZONE 'Europe/Berlin' \
                         WHERE id = $1",
                    )
                    .bind(id)
                    .bind(entry)
                    .bind(on)
                    .execute(&mut *conn)
                    .await
                    .context("settle_plan: mark paid")?;
                    summary.paid += 1;
                }
            }
            _ => {
                if status == "PAID" {
                    sqlx::query(
                        "UPDATE payment_plan_installments SET status = 'PENDING', \
                         ledger_entry_id = NULL, paid_at = NULL WHERE id = $1",
                    )
                    .bind(id)
                    .execute(&mut *conn)
                    .await
                    .context("settle_plan: uncover")?;
                }
                open += 1;
                if due < today {
                    overdue.push(id);
                }
            }
        }
    }

    if open == 0 {
        sqlx::query(
            "UPDATE payment_plans SET status = 'COMPLETED', updated_at = now() WHERE plan_id = $1",
        )
        .bind(plan_id)
        .execute(&mut *conn)
        .await
        .context("settle_plan: complete")?;
        summary.completed += 1;
        return Ok(());
    }
    if overdue.is_empty() {
        return Ok(());
    }
    sqlx::query("UPDATE payment_plan_installments SET status = 'OVERDUE' WHERE id = ANY($1)")
        .bind(&overdue)
        .execute(&mut *conn)
        .await
        .context("settle_plan: overdue")?;
    sqlx::query(
        "UPDATE payment_plans SET status = 'DEFAULTED', defaulted_at = now(), \
         updated_at = now() WHERE plan_id = $1",
    )
    .bind(plan_id)
    .execute(&mut *conn)
    .await
    .context("settle_plan: default")?;
    summary.defaulted += 1;
    tracing::warn!(%plan_id, %account_id, overdue = overdue.len(), "accountingd: payment plan DEFAULTED");
    if let Some(lock_id) = lock_id
        && vereinbarung_gebrochen(&mut *conn, lock_id, tenant)
            .await?
            .is_some()
    {
        summary.vereinbarungen_gebrochen += 1;
    }
    Ok(())
}

/// § 41g Abs. 1 S. 11 EnWG — the customer did not keep the
/// Abwendungsvereinbarung: lift its lock with `vereinbarung_gebrochen`, clear
/// the Ankündigung on the account's open cases and announce
/// `de.mako.accounting.abwendung.gebrochen`, all in the caller's transaction.
///
/// The supplier may interrupt again, „unter Beachtung des § 41f Absatz 1 Satz 2
/// und Absatz 5" — so the earlier Ankündigung does not carry over and the case
/// returns to a fresh 8-Werktage announcement.
///
/// Returns the account the lock sat on, or `None` when it was already lifted
/// or does not exist.
///
/// # Errors
///
/// Propagates database errors.
pub async fn vereinbarung_gebrochen(
    conn: &mut sqlx::PgConnection,
    lock_id: Uuid,
    tenant: &str,
) -> anyhow::Result<Option<Uuid>> {
    let Some(account_id) =
        lift_dunning_lock(&mut *conn, lock_id, tenant, "vereinbarung_gebrochen").await?
    else {
        return Ok(None);
    };
    clear_ankuendigung(&mut *conn, account_id, tenant).await?;
    let ids: Option<(String, String)> =
        sqlx::query_as("SELECT malo_id, mp_id FROM accounts WHERE account_id = $1 AND tenant = $2")
            .bind(account_id)
            .bind(tenant)
            .fetch_optional(&mut *conn)
            .await
            .context("vereinbarung_gebrochen: account")?;
    if let Some((malo_id, mp_id)) = ids {
        let ce = mako_service::CloudEvent::typed(
            mako_service::source("accountingd", tenant),
            &malo_id,
            &crate::events::AgreementBreached {
                malo_id: malo_id.to_string(),
                lf_mp_id: mp_id.to_string(),
                lock_id: lock_id.to_string(),
                rechtsgrundlage: ("\u{a7}41g Abs. 1 S. 11 EnWG").to_string(),
                folge: ("Unterbrechung wieder zul\u{e4}ssig; \u{a7}41f Abs. 1 S. 2 und \
                          Abs. 5 sind erneut zu beachten (neue Ank\u{fc}ndigung, 8 Werktage)")
                    .to_string(),
            },
        )?;
        mako_service::outbox::enqueue(&mut *conn, &ce).await?;
    }
    Ok(Some(account_id))
}

// ── Bank import deduplication (CAMT.054) ──────────────────────────────────────

/// Check whether a bank transaction has already been imported.
///
/// Returns `true` if `bank_transaction_id` is already in `bank_import_log`.
/// Call this before creating a ZAHLUNG/BANKRUECKLAST ledger entry from CAMT.054.
pub async fn bank_import_already_processed(
    pool: &PgPool,
    tenant: &str,
    bank_transaction_id: &str,
) -> anyhow::Result<bool> {
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM bank_import_log WHERE tenant = $1 AND bank_transaction_id = $2)",
    )
    .bind(tenant)
    .bind(bank_transaction_id)
    .fetch_one(pool)
    .await
    .context("bank_import_already_processed")?;
    Ok(exists)
}

/// One `bank_import_log` row, as a bank import stages it.
pub struct BankImport<'a> {
    /// `NtryRef` / `AcctSvcrRef` / `EndToEndId`, or the fallback hash.
    pub bank_transaction_id: &'a str,
    /// The amount in minor units, unsigned.
    pub amount_ct: i64,
    /// The counterparty IBAN.
    pub iban: Option<&'a str>,
    /// The value date.
    pub value_date: time::Date,
    /// The ledger entry the row books.
    pub ledger_entry_id: Uuid,
    /// `NtryDtls/Btch/PmtInfId`, for a batch.
    pub payment_info_id: Option<&'a str>,
    /// The itemised `EndToEndId`.
    pub end_to_end_id: Option<&'a str>,
}

/// Record a bank transaction import in the deduplication log.
///
/// Uses `ON CONFLICT DO NOTHING` so concurrent calls are safe.
pub async fn record_bank_import(
    exec: impl sqlx::PgExecutor<'_>,
    tenant: &str,
    row: &BankImport<'_>,
) -> anyhow::Result<()> {
    sqlx::query(
        "INSERT INTO bank_import_log \
         (tenant, bank_transaction_id, amount_ct, iban, value_date, ledger_entry_id, \
          payment_info_id, end_to_end_id) \
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8) ON CONFLICT (tenant, bank_transaction_id) DO NOTHING",
    )
    .bind(tenant)
    .bind(row.bank_transaction_id)
    .bind(row.amount_ct)
    .bind(row.iban)
    .bind(row.value_date)
    .bind(row.ledger_entry_id)
    .bind(row.payment_info_id)
    .bind(row.end_to_end_id)
    .execute(exec)
    .await
    .context("record_bank_import")?;
    Ok(())
}

// ── Abschlagsforderungen (§ 40 Abs. 1 EnWG / § 14 Abs. 5 UStG) ────────────────

/// The demand reference for one month's Abschlag, which doubles as the ledger
/// idempotency key — so a re-run of the Abschlagslauf is a no-op on both the
/// register row and the posting.
#[must_use]
pub fn abschlag_reference(malo_id: &str, periode: Date) -> String {
    format!(
        "ABSCHLAG-{malo_id}-{:04}-{:02}",
        periode.year(),
        periode.month() as u8
    )
}

/// One demanded advance, with what the settling invoice needs to deduct it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AbschlagForderung {
    /// The demand reference (`ABSCHLAG-{malo}-{YYYY}-{MM}`).
    pub reference: String,
    /// First day of the month the advance covers.
    pub periode: Date,
    /// When payment was owed.
    pub faellig_am: Date,
    /// Gross amount demanded, in EUR-cent.
    pub betrag_ct: i64,
    /// The USt rate contained in `betrag_ct`, as a fraction.
    pub ust_satz: rust_decimal::Decimal,
    /// Still open after FIFO clearing, in EUR-cent. `0` means **vereinnahmt** —
    /// the only kind § 14 Abs. 5 Satz 2 UStG lets a settlement deduct.
    pub offen_ct: i64,
    /// The Rechnungsnummer of the invoice that already absorbed this advance,
    /// if any. A second settling invoice must not deduct it again.
    pub verrechnet_mit: Option<String>,
}

impl AbschlagForderung {
    /// Whether the advance has actually been received.
    #[must_use]
    pub fn vereinnahmt(&self) -> bool {
        self.offen_ct <= 0
    }

    /// Whether a settling invoice may still deduct it: received and not yet
    /// absorbed by an earlier one.
    #[must_use]
    pub fn deductible(&self) -> bool {
        self.vereinnahmt() && self.verrechnet_mit.is_none()
    }
}

/// Raise one month's Abschlagsforderung: a Kontokorrent **debit** against
/// Erhaltene Anzahlungen, plus its register row.
///
/// The advance is a demand, not a receipt — the money arrives later as a
/// `ZAHLUNG` credit that clears this debit FIFO.
///
/// Idempotent on `ABSCHLAG-{malo}-{YYYY}-{MM}`: the ledger post replays as a
/// no-op and the register insert is `ON CONFLICT DO NOTHING`.
///
/// # Errors
///
/// Propagates ledger and database errors.
pub async fn raise_abschlagsforderung(
    ledger: &PgLedger,
    pool: &PgPool,
    tenant: &str,
    account: &AccountRow,
    periode: Date,
    faellig_am: Date,
    booking_date: Date,
) -> anyhow::Result<(String, Uuid)> {
    anyhow::ensure!(
        account.abschlag_ct > 0,
        "abschlag_ct must be positive to raise a demand"
    );
    let reference = abschlag_reference(&account.malo_id, periode);
    let demand = draft(
        &account.malo_id,
        &account.mp_id,
        "ABSCHLAG",
        // DEBIT: the customer owes the advance until they pay it.
        account.abschlag_ct,
        &reference,
        None,
        Some(&reference),
        booking_date,
        faellig_am,
        Some(&format!(
            "Abschlagsforderung {:04}-{:02}",
            periode.year(),
            periode.month() as u8
        )),
        None,
    );

    // The draft and its register row commit together: a demand on the
    // register is always a demand in the books.
    let mut tx = pool.begin().await.context("begin Abschlagsforderung")?;
    let entry_id = crate::booking::stage(&mut tx, ledger, tenant, &demand).await?;
    sqlx::query(
        r"INSERT INTO abschlag_forderungen
            (tenant, reference, account_id, malo_id, lf_mp_id,
             periode, faellig_am, betrag_ct, ust_satz, entry_id)
          VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
          ON CONFLICT (tenant, reference) DO NOTHING",
    )
    .bind(tenant)
    .bind(&reference)
    .bind(account.account_id)
    .bind(&account.malo_id)
    .bind(&account.mp_id)
    .bind(periode)
    .bind(faellig_am)
    .bind(account.abschlag_ct)
    .bind(account.abschlag_ust_satz)
    .bind(entry_id)
    .execute(&mut *tx)
    .await
    .context("record abschlag_forderungen")?;
    tx.commit().await.context("commit Abschlagsforderung")?;
    crate::booking::book(ledger, pool, tenant, &demand.idempotency).await?;

    Ok((reference, entry_id))
}

/// The advances of one Marktlokation with `periode` in `[from, to]`, oldest
/// first, each with its open residual. [`AbschlagForderung::deductible`] selects
/// the ones § 14 Abs. 5 Satz 2 UStG allows a settlement to deduct.
///
/// # Errors
///
/// Propagates database and ledger errors.
pub async fn list_abschlag_forderungen(
    ledger: &PgLedger,
    pool: &PgPool,
    tenant: &str,
    malo_id: &str,
    lf_mp_id: &str,
    from: Date,
    to: Date,
) -> anyhow::Result<Vec<AbschlagForderung>> {
    let rows = sqlx::query(
        r"SELECT reference, periode, faellig_am, betrag_ct, ust_satz, entry_id, verrechnet_mit
          FROM abschlag_forderungen
          WHERE tenant = $1 AND malo_id = $2 AND lf_mp_id = $3
            AND periode >= $4 AND periode <= $5
          ORDER BY periode, reference",
    )
    .bind(tenant)
    .bind(malo_id)
    .bind(lf_mp_id)
    .bind(from)
    .bind(to)
    .fetch_all(pool)
    .await
    .context("list_abschlag_forderungen")?;

    // One ledger read for the whole set: the open debit residuals of this
    // account, keyed by entry. An advance absent from the map is fully cleared.
    let residuals: std::collections::HashMap<Uuid, i64> = ledger
        .open_receivables(lf_mp_id, malo_id)
        .await?
        .into_iter()
        .map(|r| (r.entry_id, r.outstanding_ct))
        .collect();

    let mut out = Vec::with_capacity(rows.len());
    for r in rows {
        let entry_id: Uuid = r.try_get("entry_id")?;
        out.push(AbschlagForderung {
            reference: r.try_get("reference")?,
            periode: r.try_get("periode")?,
            faellig_am: r.try_get("faellig_am")?,
            betrag_ct: r.try_get("betrag_ct")?,
            ust_satz: r.try_get("ust_satz")?,
            offen_ct: residuals.get(&entry_id).copied().unwrap_or(0),
            verrechnet_mit: r.try_get("verrechnet_mit")?,
        });
    }
    Ok(out)
}

/// Mark advances as absorbed by a settling invoice and book the
/// `ABSCHLAG_VERRECHNUNG` credit that takes them off the Kontokorrent.
///
/// The invoice is booked at its **gross**, because that is what it charges for
/// the supply; the advances it deducts were already debited when demanded, so
/// without this credit the customer would owe the year twice. The contra is
/// Erhaltene Anzahlungen — the advance obligation is discharged by the invoice
/// that bills the supply.
///
/// `deducted_ct` is `gesamtbrutto − zuZahlen`: what the document itself says it
/// deducted, never a figure recomputed here, so the ledger cannot disagree with
/// the paper. Idempotent on `idempotency`.
///
/// # Errors
///
/// Propagates ledger and database errors.
#[expect(
    clippy::too_many_arguments,
    reason = "each argument is a separate input of this operation; a parameter struct would exist for this one call"
)]
pub async fn verrechne_abschlaege(
    ledger: &PgLedger,
    pool: &PgPool,
    tenant: &str,
    malo_id: &str,
    lf_mp_id: &str,
    deducted_ct: i64,
    rechnungsnummer: &str,
    idempotency: &str,
    booking_date: Date,
) -> anyhow::Result<Uuid> {
    anyhow::ensure!(deducted_ct > 0, "nothing deducted");
    // Which advances were received is read before the Verrechnung books: once
    // booked, its credit clears the oldest open debits FIFO and an unpaid
    // advance would read as received.
    let open = list_abschlag_forderungen(
        ledger,
        pool,
        tenant,
        malo_id,
        lf_mp_id,
        Date::from_calendar_date(1970, time::Month::January, 1)?,
        booking_date,
    )
    .await?;
    let verrechnung = draft(
        malo_id,
        lf_mp_id,
        "ABSCHLAG_VERRECHNUNG",
        // CREDIT: the advances are subsumed by the invoice that bills the supply.
        -deducted_ct,
        idempotency,
        Some(idempotency),
        Some(rechnungsnummer),
        booking_date,
        booking_date,
        Some("Verrechnung geleisteter Abschläge"),
        None,
    );

    // The draft and the register stamps commit together. Stamped oldest-first
    // up to the deducted total, so a later invoice cannot deduct the same
    // advance again; only received advances are stamped, and an unpaid one
    // stays open and stays a receivable.
    let mut tx = pool.begin().await.context("begin Verrechnung")?;
    let entry_id = crate::booking::stage(&mut tx, ledger, tenant, &verrechnung).await?;
    let mut remaining = deducted_ct;
    for a in open.into_iter().filter(AbschlagForderung::deductible) {
        if remaining <= 0 {
            break;
        }
        sqlx::query(
            r"UPDATE abschlag_forderungen
                 SET verrechnet_mit = $3, verrechnet_at = now()
               WHERE tenant = $1 AND reference = $2 AND verrechnet_mit IS NULL",
        )
        .bind(tenant)
        .bind(&a.reference)
        .bind(rechnungsnummer)
        .execute(&mut *tx)
        .await
        .context("stamp abschlag_forderungen")?;
        remaining -= a.betrag_ct;
    }
    tx.commit().await.context("commit Verrechnung")?;
    crate::booking::book(ledger, pool, tenant, &verrechnung.idempotency).await?;
    if remaining > 0 {
        // More deducted than the register accounts for. Not a reason to refuse
        // the booking — the document is issued and says what it says — but a
        // reconciliation signal an operator has to see.
        tracing::warn!(
            malo_id,
            rechnungsnummer,
            deducted_ct,
            unaccounted_ct = remaining,
            "accountingd: settling invoice deducted more than the received, unabsorbed \
             advances on record — the difference is booked but attributable to no demand"
        );
    }
    Ok(entry_id)
}

// ── Mahnung documents ─────────────────────────────────────────────────────────

/// Open dunning cases that have not been communicated to the customer.
///
/// The candidate scan for [`crate::mahnung::issue_pending`]; `dokument_id IS
/// NULL` is the whole predicate.
///
/// # Errors
///
/// Propagates database errors.
pub async fn list_undocumented_dunning_cases(
    pool: &PgPool,
    tenant: &str,
    limit: i64,
) -> anyhow::Result<Vec<crate::mahnung::PendingMahnung>> {
    let rows = sqlx::query(
        r"SELECT dc.id, dc.account_id, dc.stufe, dc.due_date, dc.issued_at,
                 dc.sperrandrohung_at, dc.geplantes_sperrdatum,
                 a.malo_id, a.mp_id, a.kunden_nr, a.iban
          FROM dunning_cases dc
          JOIN accounts a ON a.account_id = dc.account_id
          WHERE dc.tenant = $1
            AND dc.resolved_at IS NULL
            AND dc.dokument_id IS NULL
            AND a.anonymized_at IS NULL
          ORDER BY dc.issued_at
          LIMIT $2",
    )
    .bind(tenant)
    .bind(limit)
    .fetch_all(pool)
    .await
    .context("list_undocumented_dunning_cases")?;

    rows.iter()
        .map(|r| {
            Ok(crate::mahnung::PendingMahnung {
                case_id: r.try_get("id")?,
                account_id: r.try_get("account_id")?,
                malo_id: r.try_get("malo_id")?,
                mp_id: r.try_get("mp_id")?,
                kunden_nr: r.try_get("kunden_nr")?,
                stufe: r.try_get("stufe")?,
                due_date: r.try_get("due_date")?,
                issued_at: r.try_get("issued_at")?,
                sperrandrohung_at: r.try_get("sperrandrohung_at")?,
                geplantes_sperrdatum: r.try_get("geplantes_sperrdatum")?,
                iban: r.try_get("iban")?,
            })
        })
        .collect()
}

/// Stamp the document that communicated a dunning case.
///
/// Written after outputd recorded it, so a crash between the two leaves the
/// case undocumented and the sweep retries — safe, because outputd keys the
/// document on the case id and answers the second call with the first.
///
/// # Errors
///
/// Propagates database errors.
pub async fn record_dunning_document(
    pool: &PgPool,
    tenant: &str,
    case_id: Uuid,
    document_id: Uuid,
) -> anyhow::Result<()> {
    sqlx::query(
        r"UPDATE dunning_cases
             SET dokument_id = $3, dokument_issued_at = now()
           WHERE tenant = $1 AND id = $2 AND dokument_id IS NULL",
    )
    .bind(tenant)
    .bind(case_id)
    .bind(document_id)
    .execute(pool)
    .await
    .context("record_dunning_document")?;
    Ok(())
}

// ── Jahresabschluss automation (§ 40b Abs. 1 EnWG) ────────────────────────────

pub const LOCK_JAHRESABSCHLUSS: i64 = 0x_acc0_0004;

/// Accounts whose settlement for `year` has not run yet.
///
/// Keyed on the absence of a `jahresabschluss_runs` row — the same guard the
/// endpoint honours, so the worker and a manual `POST` cannot disagree about
/// what is outstanding. Anonymised accounts are excluded: a GDPR Art. 17
/// erasure destroyed the attribution a settlement would be addressed to.
///
/// # Errors
///
/// Propagates database errors.
pub async fn list_jahresabschluss_candidates(
    pool: &PgPool,
    tenant: &str,
    year: i16,
    limit: i64,
) -> anyhow::Result<Vec<(String, String)>> {
    let rows = sqlx::query(
        r"SELECT a.malo_id, a.mp_id
          FROM accounts a
          WHERE a.tenant = $1
            AND a.anonymized_at IS NULL
            -- An EEG plant account is the Netzbetreiber's: its credit is an
            -- EEG payout owed, never a supply Guthaben to refund.
            AND NOT EXISTS (SELECT 1 FROM eeg_belege b
                             WHERE b.tenant = a.tenant AND b.account_id = a.account_id)
            AND NOT EXISTS (
                SELECT 1 FROM jahresabschluss_runs r
                WHERE r.tenant = a.tenant AND r.malo_id = a.malo_id
                  AND r.billing_year = $2
            )
          ORDER BY a.malo_id
          LIMIT $3",
    )
    .bind(tenant)
    .bind(year)
    .bind(limit)
    .fetch_all(pool)
    .await
    .context("list_jahresabschluss_candidates")?;
    rows.iter()
        .map(|r| Ok((r.try_get("malo_id")?, r.try_get("mp_id")?)))
        .collect()
}
