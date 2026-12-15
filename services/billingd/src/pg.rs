//! PostgreSQL persistence for `billingd`.
#![expect(
    clippy::too_many_arguments,
    reason = "a pedantic style lint this crate does not adopt"
)]

use anyhow::Context as _;
use billing::Rounding::HalfAwayFromZero;
use rust_decimal::Decimal;
use serde::Serialize;
use sqlx::{PgPool, Row};
use time::{Date, OffsetDateTime};
use uuid::Uuid;

fn serialize_rated_charges<S: serde::Serializer>(
    lines: &[serde_json::Value],
    serializer: S,
) -> Result<S::Ok, S::Error> {
    crate::rating::delivery_lines(lines).serialize(serializer)
}

/// Stored billing record returned by GET endpoints.
#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct BillingRecordRow {
    #[serde(serialize_with = "serialize_rated_charges")]
    pub rated_charges: sqlx::types::Json<Vec<serde_json::Value>>,
    #[serde(skip)]
    pub(crate) rating_basis:
        Option<sqlx::types::Json<std::collections::BTreeMap<String, crate::rating::ChargeBasis>>>,
    pub id: Uuid,
    pub malo_id: String,
    pub lf_mp_id: String,
    pub product_code: String,
    pub category: String,
    /// § 14 Abs. 4 Nr. 4 UStG — the einmalige invoice number, unique per tenant.
    pub rechnungsnummer: String,
    pub period_from: Date,
    pub period_to: Date,
    pub rechnung_json: serde_json::Value,
    pub bo4e_version: String,
    /// EN 16931 semantic invoice model (serde), rendered to XRechnung/CII/UBL.
    /// `None` when the model has not been attached yet, or when
    /// [`Self::en16931_blocked`] says one cannot exist.
    pub en16931_json: Option<serde_json::Value>,
    /// Why this record has no EN 16931 model, when the reason is the invoice
    /// itself rather than a missing step. `None` on every ordinary record.
    pub en16931_blocked: Option<String>,
    /// `RECHNUNG` or `GEBUEHRENBESCHEID` ([`crate::gebuehrenbescheid`]).
    pub dokumentart: String,
    /// The view outputd's `GEBUEHRENBESCHEID` kind renders; a Bescheid's only.
    pub bescheid_json: Option<serde_json::Value>,
    /// Whether the Leistungsempfänger is a Unternehmer receiving for his
    /// Unternehmen (§ 14 Abs. 2 Satz 2 Nr. 1 UStG), as the contract said when
    /// the invoice was billed. `None` = not recorded.
    pub empfaenger_unternehmer: Option<bool>,
    /// The Rechnungsaussteller's USt-IdNr. this record was issued under.
    pub aussteller_ust_id: Option<String>,
    /// The Rechnungsaussteller's Steuernummer this record was issued under.
    pub aussteller_steuernummer: Option<String>,
    pub total_netto_eur: Decimal,
    pub total_brutto_eur: Decimal,
    pub outcome: String,
    #[serde(with = "time::serde::rfc3339::option")]
    pub dispatched_at: Option<OffsetDateTime>,
    /// TRUE = Stornorechnung / Korrekturrechnung.
    pub is_correction: bool,
    /// The original record this one corrects.
    pub original_record_id: Option<Uuid>,
    /// The issued invoice this replacement supersedes.
    pub replaces_record_id: Option<Uuid>,
    /// Human-readable correction reason.
    pub correction_reason: Option<String>,
    /// The consolidated document (SAMMEL) this record is grouped under.
    pub sammelrechnung_id: Option<Uuid>,
    /// Deterministic risk score 0–100 (release gate). NULL = not yet scored.
    pub risk_score: Option<i16>,
    /// AUTO_RELEASED | SAMPLE | REVIEW | HELD.
    pub risk_band: Option<String>,
    /// Coded findings explaining the score (XAI by construction).
    pub risk_findings: Option<serde_json::Value>,
    /// The outputd template hash that rendered this invoice's PDF, pinned
    /// on first render and never changed afterwards. `None` until the document
    /// has been rendered at all.
    pub template_hash: Option<String>,
    /// Analyst who released a HELD record.
    pub released_by: Option<String>,
    #[serde(with = "time::serde::rfc3339::option")]
    pub released_at: Option<OffsetDateTime>,
    /// § 40c Abs. 2 EnWG: the last day the invoice may reach the customer.
    /// `None` on a document the paragraph does not govern.
    pub due_on: Option<Date>,
    /// SHA-256 over the RFC 8785 canonical form of `rechnung_json` at issue.
    pub seal_sha256: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
}

/// A document about to be written to `billing_records`.
///
/// One struct instead of eleven positional arguments: every invoice-producing
/// path (calculate, Tarifwechsel, GGV, Sammelrechnung, VPP, the §40b sweep)
/// fills the same fields, and a struct literal names them at the call site.
#[derive(Debug, Clone, Copy)]
pub struct NewBillingRecord<'a> {
    pub rated_charges: &'a [serde_json::Value],
    pub tenant: &'a str,
    pub malo_id: &'a str,
    pub lf_mp_id: &'a str,
    pub product_code: &'a str,
    pub category: &'a str,
    /// § 14 Abs. 4 Nr. 4 UStG — must be einmalig within the tenant.
    pub rechnungsnummer: &'a str,
    pub period_from: Date,
    pub period_to: Date,
    pub rechnung_json: &'a serde_json::Value,
    pub total_netto_eur: Decimal,
    pub total_brutto_eur: Decimal,
    /// The document's Strom- and Energiesteuer lines
    /// ([`crate::steuerzeilen::aus_rechnung`]), written by the statement that
    /// writes the record. A consolidated document carries none — its lines
    /// are its children's. [`insert_correction_record`] does not read them: a
    /// Storno's lines are its original's, negated.
    pub steuerzeilen: &'a [crate::steuerzeilen::Steuerzeile],
    /// § 40c Abs. 2 EnWG due date ([`mako_fristen::vorlauf::abrechnung_faellig`]);
    /// `None` on a document the paragraph does not govern.
    pub due_on: Option<Date>,
}

/// Why a record could not be written.
///
/// The two refusals a caller can act on are named, so the HTTP layer answers
/// `409` with the record that already occupies the slot instead of a `500` with
/// a database string. Everything else is genuinely unexpected.
#[derive(Debug, thiserror::Error)]
pub enum InsertError {
    /// The period already carries an issued document. Correct it and re-bill —
    /// a re-run may replace a withheld record, never something the customer
    /// received.
    #[error(
        "MaLo {malo_id} product {product_code} already carries an issued document for \
         {period_from}..{period_to}; storno it (POST /api/v1/billing/{{id}}/correction) \
         and re-bill the released period"
    )]
    PeriodAlreadyIssued {
        malo_id: String,
        lf_mp_id: String,
        product_code: String,
        period_from: Date,
        period_to: Date,
    },
    /// Another live original of the MaLo, Lieferant and product already bills
    /// some of these days.
    #[error(
        "MaLo {malo_id} product {product_code}: {period_from}..{period_to} overlaps a period \
         another live invoice already bills; storno that one first"
    )]
    PeriodOverlaps {
        malo_id: String,
        product_code: String,
        period_from: Date,
        period_to: Date,
    },
    /// § 14 Abs. 4 Nr. 4 UStG: this tenant already issued that number.
    #[error("Rechnungsnummer {0} is already used by another document of this tenant")]
    DuplicateRechnungsnummer(String),
    #[error("the original invoice already has a correction")]
    AlreadyCorrected,
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

/// Allocate the next § 14 Abs. 4 Nr. 4 UStG Rechnungsnummer of a series.
///
/// `series` is the document class — `RE` ordinary invoice, `SR` consolidated
/// document, `ST` Storno/Korrektur, `VG` § 41e Gutschrift — and the counter runs
/// per tenant and calendar year, so the number reads `RE-2026-000123`.
///
/// A number derived from the billed facts (`BILL-{malo}-{product}-{period_from}`)
/// would be neither fortlaufend nor re-issuable: re-billing a cancelled period
/// reproduces the cancelled original's own string, `br_unique_rechnungsnummer`
/// refuses it, and the Storno-und-Neuberechnung flow the correction endpoint
/// recommends cannot be performed at all.
///
/// The upsert takes a row lock, so two concurrent runs of the same tenant
/// serialise here and no number is ever issued twice. A number is allocated
/// before the engine runs, so a refused calculation leaves a gap — legal, and
/// the cost of having the number available as BT-1 while the document is built.
///
/// # Errors
///
/// Only if the counter cannot be read or written.
pub async fn allocate_rechnungsnummer(
    executor: impl sqlx::PgExecutor<'_>,
    tenant: &str,
    series: &str,
    year: i32,
) -> anyhow::Result<String> {
    let value: i64 = sqlx::query_scalar(
        r"INSERT INTO invoice_number_series AS s (tenant, series, year, last_value)
          VALUES ($1, $2, $3, 1)
          ON CONFLICT (tenant, series, year)
              DO UPDATE SET last_value = s.last_value + 1, updated_at = now()
          RETURNING last_value",
    )
    .bind(tenant)
    .bind(series)
    .bind(i16::try_from(year).context("year out of range")?)
    .fetch_one(executor)
    .await
    .context("allocate_rechnungsnummer")?;
    Ok(format!("{series}-{year}-{value:06}"))
}

/// Insert an original document, replacing a draft for the same period.
///
/// `br_unique_original` is a *partial* index, so the `ON CONFLICT` must name
/// all six of its columns — `tenant` included — and repeat its predicate;
/// PostgreSQL cannot infer a partial index from a column list alone.
///
/// A re-run may replace a **withheld** record, never one that has been issued:
/// once `outcome` leaves `'generated'` the stored Rechnung is what the
/// counterparty received, and rewriting it breaks the § 147 AO audit trail.
/// Such a period is corrected through [`insert_correction_record`] instead.
///
/// Replacing a draft **clears every derived column** — the EN 16931 model, the
/// risk band and its findings, any release stamp — so a stale `HELD` band
/// cannot outlive the invoice it was scored against. The callers re-derive them
/// in this same transaction when they have a value.
///
/// # Errors
///
/// [`InsertError::PeriodAlreadyIssued`] when the guard refused the overwrite —
/// naming the document that holds the period — or
/// [`InsertError::DuplicateRechnungsnummer`] when the number collides with
/// another document of the same tenant (§ 14 Abs. 4 Nr. 4 UStG).
pub async fn insert_billing_record(
    executor: impl sqlx::PgExecutor<'_>,
    rec: &NewBillingRecord<'_>,
) -> Result<Uuid, InsertError> {
    let z = SteuerzeilenSpalten::from(rec.steuerzeilen);
    let row = sqlx::query(
        r"WITH rec AS (
          INSERT INTO billing_records
              (tenant, malo_id, lf_mp_id, product_code, category, rechnungsnummer,
               period_from, period_to, rechnung_json, total_netto_eur, total_brutto_eur,
               due_on, rated_charges)
          VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $19, $20)
          ON CONFLICT (malo_id, lf_mp_id, period_from, period_to, product_code, tenant)
              WHERE is_correction = false
                AND sammelrechnung_id IS NULL
                AND outcome <> 'cancelled'
                AND category <> 'VPP'
              DO UPDATE
          SET rechnungsnummer = EXCLUDED.rechnungsnummer,
              due_on          = EXCLUDED.due_on,
              rated_charges   = EXCLUDED.rated_charges,
              category        = EXCLUDED.category,
              rechnung_json   = EXCLUDED.rechnung_json,
              total_netto_eur = EXCLUDED.total_netto_eur,
              total_brutto_eur= EXCLUDED.total_brutto_eur,
              -- Every derived column describes the calculation being replaced,
              -- and none is re-derived unconditionally — `assess_risk` returns
              -- None whenever the gate is off or its history query fails. The
              -- callers re-attach these in this same transaction when they have
              -- a value; NULL is the honest state until they do.
              en16931_json    = NULL,
              en16931_blocked = NULL,
              dokumentart     = 'RECHNUNG',
              bescheid_json   = NULL,
              risk_score      = NULL,
              risk_band       = NULL,
              risk_findings   = NULL,
              released_by     = NULL,
              released_at     = NULL,
              updated_at      = now()
          WHERE billing_records.outcome = 'generated'
          RETURNING id),
          -- A replaced draft's lines describe the calculation being replaced.
          -- Sibling statements share one snapshot, so this sees only those.
          dropped AS (
            DELETE FROM steuerzeilen WHERE billing_record_id IN (SELECT id FROM rec)),
          lines AS (
            INSERT INTO steuerzeilen
                (billing_record_id, nr, tenant, steuer, art, rechtsgrundlage, menge, einheit,
                 satz_ct, betrag_eur, period_from, period_to)
            SELECT rec.id, z.nr, $1, z.steuer, z.art, z.rechtsgrundlage, z.menge, z.einheit,
                   z.satz_ct, z.betrag_eur, $7, $8
            FROM rec,
                 unnest($12::text[], $13::text[], $14::text[], $15::numeric[], $16::text[],
                        $17::numeric[], $18::numeric[]) WITH ORDINALITY
                   AS z(steuer, art, rechtsgrundlage, menge, einheit, satz_ct, betrag_eur, nr))
          SELECT id FROM rec",
    )
    .bind(rec.tenant)
    .bind(rec.malo_id)
    .bind(rec.lf_mp_id)
    .bind(rec.product_code)
    .bind(rec.category)
    .bind(rec.rechnungsnummer)
    .bind(rec.period_from)
    .bind(rec.period_to)
    .bind(rec.rechnung_json)
    .bind(rec.total_netto_eur)
    .bind(rec.total_brutto_eur)
    .bind(&z.steuer)
    .bind(&z.art)
    .bind(&z.rechtsgrundlage)
    .bind(&z.menge)
    .bind(&z.einheit)
    .bind(&z.satz_ct)
    .bind(&z.betrag_eur)
    .bind(rec.due_on)
    .bind(sqlx::types::Json(rec.rated_charges))
    .fetch_optional(executor)
    .await
    .map_err(|e| {
        match e
            .as_database_error()
            .and_then(sqlx::error::DatabaseError::constraint)
        {
            Some("br_unique_rechnungsnummer") => {
                InsertError::DuplicateRechnungsnummer(rec.rechnungsnummer.to_owned())
            }
            Some("br_no_overlapping_original") => InsertError::PeriodOverlaps {
                malo_id: rec.malo_id.to_owned(),
                product_code: rec.product_code.to_owned(),
                period_from: rec.period_from,
                period_to: rec.period_to,
            },
            _ => InsertError::Other(anyhow::Error::new(e).context("insert_billing_record")),
        }
    })?;

    match row {
        Some(row) => Ok(row
            .try_get("id")
            .map_err(|e| InsertError::Other(anyhow::Error::new(e)))?),
        // The guard refused the overwrite: the period already left the house.
        None => Err(InsertError::PeriodAlreadyIssued {
            lf_mp_id: rec.lf_mp_id.to_owned(),
            malo_id: rec.malo_id.to_owned(),
            product_code: rec.product_code.to_owned(),
            period_from: rec.period_from,
            period_to: rec.period_to,
        }),
    }
}

/// [`crate::steuerzeilen::Steuerzeile`]s as the column arrays one `unnest`
/// inserts.
struct SteuerzeilenSpalten {
    steuer: Vec<&'static str>,
    art: Vec<&'static str>,
    rechtsgrundlage: Vec<String>,
    menge: Vec<Decimal>,
    einheit: Vec<String>,
    satz_ct: Vec<Decimal>,
    betrag_eur: Vec<Decimal>,
}

impl From<&[crate::steuerzeilen::Steuerzeile]> for SteuerzeilenSpalten {
    fn from(zeilen: &[crate::steuerzeilen::Steuerzeile]) -> Self {
        Self {
            steuer: zeilen.iter().map(|z| z.steuer.as_str()).collect(),
            art: zeilen.iter().map(|z| z.art.as_str()).collect(),
            rechtsgrundlage: zeilen.iter().map(|z| z.rechtsgrundlage.clone()).collect(),
            menge: zeilen.iter().map(|z| z.menge).collect(),
            einheit: zeilen.iter().map(|z| z.einheit.clone()).collect(),
            satz_ct: zeilen.iter().map(|z| z.satz_ct).collect(),
            betrag_eur: zeilen.iter().map(|z| z.betrag_eur).collect(),
        }
    }
}

/// A stored tax line, as a declaration reads it.
#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct SteuerzeileRow {
    pub billing_record_id: Uuid,
    pub steuer: String,
    pub art: String,
    pub rechtsgrundlage: String,
    pub menge: Decimal,
    pub einheit: String,
    pub satz_ct: Decimal,
    pub betrag_eur: Decimal,
    pub period_from: Date,
    pub period_to: Date,
}

/// The tax lines stored for one record, tenant-scoped.
///
/// # Errors
///
/// A failed query.
pub async fn steuerzeilen_of(
    pool: &PgPool,
    tenant: &str,
    record_id: Uuid,
) -> anyhow::Result<Vec<SteuerzeileRow>> {
    sqlx::query_as::<_, SteuerzeileRow>(
        r"SELECT billing_record_id, steuer, art, rechtsgrundlage, menge, einheit,
                 satz_ct, betrag_eur, period_from, period_to
          FROM steuerzeilen
          WHERE tenant = $1 AND billing_record_id = $2
          ORDER BY nr",
    )
    .bind(tenant)
    .bind(record_id)
    .fetch_all(pool)
    .await
    .context("steuerzeilen_of")
}

/// The live original occupying a period, if there is one.
///
/// Used only on the [`InsertError::PeriodAlreadyIssued`] path, to answer the
/// `409` with the document that holds the slot — a retrying caller reconciles
/// against a record id instead of guessing what blocked it.
pub async fn find_live_original(
    executor: impl sqlx::PgExecutor<'_>,
    tenant: &str,
    malo_id: &str,
    lf_mp_id: &str,
    product_code: &str,
    period_from: Date,
    period_to: Date,
) -> Option<(Uuid, String, String)> {
    sqlx::query_as::<_, (Uuid, String, String)>(
        r"SELECT id, rechnungsnummer, outcome FROM billing_records
          WHERE tenant = $1 AND malo_id = $2 AND lf_mp_id = $3 AND product_code = $4
            AND period_from = $5 AND period_to = $6
            AND is_correction = false
            AND category <> 'VPP' AND sammelrechnung_id IS NULL
            AND outcome <> 'cancelled'
          LIMIT 1",
    )
    .bind(tenant)
    .bind(malo_id)
    .bind(lf_mp_id)
    .bind(product_code)
    .bind(period_from)
    .bind(period_to)
    .fetch_optional(executor)
    .await
    .ok()
    .flatten()
}

pub async fn fetch_billing_record(
    pool: &PgPool,
    tenant: &str,
    id: Uuid,
) -> anyhow::Result<Option<BillingRecordRow>> {
    // Tenant is part of a record's identity — a UUID known to one tenant must
    // never resolve another tenant's invoice (cross-tenant disclosure).
    sqlx::query_as::<_, BillingRecordRow>(
        "SELECT * FROM billing_records WHERE id = $1 AND tenant = $2",
    )
    .bind(id)
    .bind(tenant)
    .fetch_optional(pool)
    .await
    .context("fetch_billing_record")
}

/// What a record listing selects. Every set field narrows; `None` does not filter.
///
/// The category and correction filters live here rather than in the callers,
/// because a filter that runs **after** the limit is not a filter: fetch
/// `limit` rows and keep the VPP ones, and a MaLo with fifty ordinary invoices
/// and three Stornos answers "no corrections" at `limit = 50` — an audit tool
/// (§ 147 AO) reporting that a correction chain does not exist when it does.
#[derive(Debug, Default, Clone, Copy)]
pub struct RecordFilter<'a> {
    pub malo_id: Option<&'a str>,
    pub lf_mp_id: Option<&'a str>,
    pub outcome: Option<&'a str>,
    /// One `billing_records.category` — `VPP`, `SAMMEL`, `STROM`, …
    pub category: Option<&'a str>,
    /// `Some(true)` = only Storno/Korrektur rows, `Some(false)` = only originals.
    pub is_correction: Option<bool>,
    pub limit: i64,
}

pub async fn list_billing_records(
    pool: &PgPool,
    tenant: &str,
    f: &RecordFilter<'_>,
) -> anyhow::Result<Vec<BillingRecordRow>> {
    sqlx::query_as::<_, BillingRecordRow>(
        r"SELECT * FROM billing_records
          WHERE tenant = $1
            AND ($2::text IS NULL OR malo_id = $2)
            AND ($3::text IS NULL OR lf_mp_id = $3)
            AND ($4::text IS NULL OR outcome = $4)
            AND ($5::text IS NULL OR category = $5)
            AND ($6::bool IS NULL OR is_correction = $6)
          ORDER BY created_at DESC
          LIMIT $7",
    )
    .bind(tenant)
    .bind(f.malo_id)
    .bind(f.lf_mp_id)
    .bind(f.outcome)
    .bind(f.category)
    .bind(f.is_correction)
    .bind(f.limit)
    .fetch_all(pool)
    .await
    .context("list_billing_records")
}

/// Freeze the issued line identities under the draft's row lock. A retry returns no lines.
pub async fn mark_dispatched_tx(
    tx: &mut sqlx::PgConnection,
    id: Uuid,
) -> crate::error::BillingResult<Option<Vec<serde_json::Value>>> {
    let draft: Option<(String, sqlx::types::Json<Vec<serde_json::Value>>)> =
        sqlx::query_as("SELECT tenant, rated_charges FROM billing_records WHERE id = $1 AND outcome = 'generated' FOR UPDATE")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?;
    let Some((tenant, sqlx::types::Json(mut charges))) = draft else {
        return Ok(None);
    };
    // Check under the draft lock before reissue can replace a stale digest.
    for charge in &charges {
        crate::rating::verified_evidence(charge)?;
    }
    let refs: Vec<_> = charges
        .iter()
        .filter(|line| line.get("corrects").is_none())
        .filter_map(|line| line["client_reference"].as_str())
        .collect();
    if !refs.is_empty() {
        // A subscriber has already consumed the original reference and its reversal.
        let cancelled: Vec<String> = sqlx::query_scalar(
            "SELECT c.client_reference FROM billing_charge_references c
             JOIN billing_records b ON b.id = c.record_id
             WHERE c.tenant = $1 AND c.client_reference = ANY($2) AND b.outcome = 'cancelled'",
        )
        .bind(&tenant)
        .bind(refs)
        .fetch_all(&mut *tx)
        .await?;
        let cancelled: std::collections::HashSet<_> = cancelled.into_iter().collect();
        for line in &mut charges {
            if let Some(reference) = line["client_reference"].as_str()
                && cancelled.contains(reference)
            {
                crate::rating::reissue(line, id)?;
            }
        }
    }
    if !charges.is_empty() {
        let inserted = sqlx::query(
            "WITH lines AS (
                 SELECT * FROM jsonb_to_recordset($3) AS c(client_reference text, corrects text)
             )
             INSERT INTO billing_charge_references (tenant, record_id, client_reference, corrects)
             SELECT $1, $2, client_reference, corrects FROM lines
             WHERE NOT EXISTS (
                 SELECT 1 FROM lines l WHERE l.corrects IS NOT NULL AND NOT EXISTS (
                     SELECT 1 FROM billing_charge_references original
                     WHERE original.tenant = $1 AND original.client_reference = l.corrects
                       AND original.corrects IS NULL))
             ORDER BY client_reference",
        )
        .bind(&tenant)
        .bind(id)
        .bind(sqlx::types::Json(&charges))
        .execute(&mut *tx)
        .await?;
        if inserted.rows_affected() == 0 {
            return Err(crate::error::BillingError::unprocessable(
                "RATED_ORIGINAL_INVALID",
                "A correction must reference an original charge issued in this tenant.",
            ));
        }
    }
    sqlx::query(
        "UPDATE billing_records SET rated_charges = $2, outcome = 'dispatched',
                 dispatched_at = now(), updated_at = now() WHERE id = $1",
    )
    .bind(id)
    .bind(sqlx::types::Json(&charges))
    .execute(tx)
    .await?;
    Ok(Some(charges))
}

/// Attach the EN 16931 semantic model to a record in the caller's transaction.
///
/// Written alongside the BO4E `rechnung_json` at bill time; it is the source the
/// XRechnung/CII/UBL renderers read, so the e-invoicing syntaxes never round-trip
/// through BO4E.
pub async fn attach_en16931(
    executor: impl sqlx::PgExecutor<'_>,
    id: Uuid,
    model: &serde_json::Value,
) -> anyhow::Result<()> {
    sqlx::query(
        "UPDATE billing_records \
         SET en16931_json = $2, en16931_blocked = NULL, updated_at = now() \
         WHERE id = $1",
    )
    .bind(id)
    .bind(model)
    .execute(executor)
    .await
    .context("attach_en16931")?;
    Ok(())
}

/// Record the Rechnungsaussteller's tax identity (§ 14 Abs. 4 Nr. 2 UStG) the
/// invoice was issued under — the key its § 27 Abs. 38 Nr. 2 UStG
/// Gesamtumsatz is selected by.
pub async fn attach_aussteller(
    executor: impl sqlx::PgExecutor<'_>,
    id: Uuid,
    ust_id: Option<&str>,
    steuernummer: Option<&str>,
) -> anyhow::Result<()> {
    sqlx::query(
        "UPDATE billing_records SET aussteller_ust_id = $2, aussteller_steuernummer = $3, \
         updated_at = now() WHERE id = $1",
    )
    .bind(id)
    .bind(ust_id)
    .bind(steuernummer)
    .execute(executor)
    .await
    .context("attach_aussteller")?;
    Ok(())
}

/// Record whether the invoice's Leistungsempfänger is a Unternehmer receiving
/// for his Unternehmen (§ 14 Abs. 2 Satz 2 Nr. 1 UStG).
pub async fn attach_empfaenger_unternehmer(
    executor: impl sqlx::PgExecutor<'_>,
    id: Uuid,
    unternehmer: Option<bool>,
) -> anyhow::Result<()> {
    sqlx::query(
        "UPDATE billing_records SET empfaenger_unternehmer = $2, updated_at = now() WHERE id = $1",
    )
    .bind(id)
    .bind(unternehmer)
    .execute(executor)
    .await
    .context("attach_empfaenger_unternehmer")?;
    Ok(())
}

/// Make a record a Gebührenbescheid, in the caller's transaction: its view,
/// and no EN 16931 model — a Bescheid is no invoice.
pub async fn attach_gebuehrenbescheid(
    executor: impl sqlx::PgExecutor<'_>,
    id: Uuid,
    view: &serde_json::Value,
) -> anyhow::Result<()> {
    sqlx::query(
        "UPDATE billing_records \
         SET dokumentart = 'GEBUEHRENBESCHEID', bescheid_json = $2, en16931_json = NULL, \
             en16931_blocked = $3, updated_at = now() \
         WHERE id = $1",
    )
    .bind(id)
    .bind(view)
    .bind(
        "a Gebührenbescheid over a public-law Gebühr is no invoice and has no EN 16931 \
         representation; it renders as outputd's GEBUEHRENBESCHEID",
    )
    .execute(executor)
    .await
    .context("attach_gebuehrenbescheid")?;
    Ok(())
}

/// Record *why* this invoice has no EN 16931 model.
///
/// The counterpart to [`attach_en16931`] for an invoice the standard cannot
/// represent. Storing the reason is what lets the render endpoints answer
/// "this document has no valid e-invoice, because …" rather than "re-run the
/// calculation" — advice that would produce the same refusal.
pub async fn attach_en16931_blocked(
    executor: impl sqlx::PgExecutor<'_>,
    id: Uuid,
    reason: &str,
) -> anyhow::Result<()> {
    sqlx::query(
        "UPDATE billing_records \
         SET en16931_json = NULL, en16931_blocked = $2, updated_at = now() \
         WHERE id = $1",
    )
    .bind(id)
    .bind(reason)
    .execute(executor)
    .await
    .context("attach_en16931_blocked")?;
    Ok(())
}

/// Pin the template that rendered an *issued* document — once.
///
/// `COALESCE(template_hash, $2)` is half the point: the first render fixes how
/// the invoice looks, and every later render must reproduce that document
/// rather than restyle it with whatever layout is current. Rolling out a new
/// template changes what new invoices look like and nothing about one already
/// sent, which is what § 147 AO reproducibility means in practice.
///
/// `outcome <> 'generated'` is the other half. A record still in `generated` is
/// a **draft**: nobody has received it, so there is nothing to reproduce, and
/// pinning one would trap an operator's own preview — publish, look at it, fix a
/// typo, roll out the correction, and the invoice they were looking at is stuck
/// on the version with the typo, permanently, because the store never deletes.
/// A draft therefore renders with the current layout every time and pins
/// nothing; the first render *after* dispatch is the one that fixes it.
///
/// Returns the pinned hash — the one just written, or the one already there.
/// `None` means nothing is pinned, which for a draft is the normal answer.
pub async fn pin_template(pool: &PgPool, id: Uuid, hash: &str) -> anyhow::Result<Option<String>> {
    sqlx::query_scalar::<_, Option<String>>(
        r"UPDATE billing_records
             SET template_hash = COALESCE(template_hash, $2), updated_at = now()
           WHERE id = $1 AND outcome <> 'generated'
       RETURNING template_hash",
    )
    .bind(id)
    .bind(hash)
    .fetch_optional(pool)
    .await
    .context("pin_template")
    .map(Option::flatten)
}

// ── Korrekturrechnung + Sammelrechnung ────────────────────────────────────────

/// Insert a Stornorechnung / Korrekturrechnung and cancel the original.
///
/// The original row is **never** rewritten (§ 147 AO Unveränderbarkeit) — only
/// its `outcome` advances to `cancelled`, which drops the period out of
/// `br_unique_original` so the corrected amounts can be re-billed as a fresh
/// original — the Storno-und-Neuberechnung flow German accounting expects, and
/// the flow the correction endpoint's own response body recommends.
///
/// `rec.rechnung_json` must already carry `istOriginal: false`,
/// `originalRechnungsnummer` and negated amounts.
pub async fn insert_correction_record(
    executor: &mut sqlx::PgConnection,
    rec: &NewBillingRecord<'_>,
    original_record_id: Uuid,
    correction_reason: Option<&str>,
) -> Result<Uuid, InsertError> {
    let row = sqlx::query(
        r"INSERT INTO billing_records
              (tenant, malo_id, lf_mp_id, product_code, category, rechnungsnummer,
               period_from, period_to, rechnung_json, total_netto_eur, total_brutto_eur,
               is_correction, original_record_id, correction_reason, rated_charges)
          VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, TRUE, $12, $13, $14)
          RETURNING id",
    )
    .bind(rec.tenant)
    .bind(rec.malo_id)
    .bind(rec.lf_mp_id)
    .bind(rec.product_code)
    .bind(rec.category)
    .bind(rec.rechnungsnummer)
    .bind(rec.period_from)
    .bind(rec.period_to)
    .bind(rec.rechnung_json)
    .bind(rec.total_netto_eur)
    .bind(rec.total_brutto_eur)
    .bind(original_record_id)
    .bind(correction_reason)
    .bind(sqlx::types::Json(rec.rated_charges))
    .fetch_one(&mut *executor)
    .await
    .map_err(|e| {
        match e
            .as_database_error()
            .and_then(sqlx::error::DatabaseError::constraint)
        {
            Some("br_corrections") => InsertError::AlreadyCorrected,
            Some("br_unique_rechnungsnummer") => {
                InsertError::DuplicateRechnungsnummer(rec.rechnungsnummer.to_owned())
            }
            _ => InsertError::Other(anyhow::Error::new(e).context("insert_correction_record")),
        }
    })?;

    let correction_id: Uuid = row
        .try_get("id")
        .map_err(|e| InsertError::Other(anyhow::Error::new(e)))?;

    // The Storno's tax lines are its original's, negated: what the original
    // declared taxed, the Storno takes back, line by line and ground by ground.
    sqlx::query(
        r"INSERT INTO steuerzeilen
              (billing_record_id, nr, tenant, steuer, art, rechtsgrundlage, menge, einheit,
               satz_ct, betrag_eur, period_from, period_to)
          SELECT $1, nr, tenant, steuer, art, rechtsgrundlage, -menge, einheit,
                 satz_ct, -betrag_eur, period_from, period_to
          FROM steuerzeilen
          WHERE billing_record_id = $2 AND tenant = $3",
    )
    .bind(correction_id)
    .bind(original_record_id)
    .bind(rec.tenant)
    .execute(&mut *executor)
    .await
    .map_err(|e| {
        InsertError::Other(anyhow::Error::new(e).context("negate the original's tax lines"))
    })?;

    sqlx::query(
        "UPDATE billing_records SET outcome = 'cancelled', updated_at = now() \
         WHERE id = $1 AND tenant = $2",
    )
    .bind(original_record_id)
    .bind(rec.tenant)
    .execute(&mut *executor)
    .await
    .map_err(|e| InsertError::Other(anyhow::Error::new(e).context("cancel corrected original")))?;

    Ok(correction_id)
}

/// Insert a consolidated document (`category = SAMMEL`) for a Rahmenvertrag or
/// a § 42b GGV community.
///
/// Goes through the same upsert as every other original, so re-running a bundle
/// for a period replaces its draft instead of raising a unique violation.
/// `subject_id` (the Rahmenvertrag or GGV id) stands in the `malo_id` column —
/// a bundle bills a contract holder, not a Marktlokation.
pub async fn insert_sammelrechnung_record(
    executor: impl sqlx::PgExecutor<'_>,
    tenant: &str,
    subject_id: &str,
    lf_mp_id: &str,
    rechnungsnummer: &str,
    period_from: Date,
    period_to: Date,
    rechnung_json: &serde_json::Value,
    rated_charges: &[serde_json::Value],
    total_netto_eur: Decimal,
    total_brutto_eur: Decimal,
) -> Result<Uuid, InsertError> {
    let product_code = format!("SAMMEL-{subject_id}");
    insert_billing_record(
        executor,
        &NewBillingRecord {
            rated_charges,
            tenant,
            malo_id: subject_id,
            lf_mp_id,
            product_code: &product_code,
            category: "SAMMEL",
            rechnungsnummer,
            period_from,
            period_to,
            rechnung_json,
            total_netto_eur,
            total_brutto_eur,
            steuerzeilen: &[],
            due_on: None,
        },
    )
    .await
}

/// Tag the per-MaLo children of a consolidated document, in one statement.
pub async fn link_to_sammelrechnung(
    executor: impl sqlx::PgExecutor<'_>,
    record_ids: &[Uuid],
    sammelrechnung_id: Uuid,
) -> anyhow::Result<()> {
    if record_ids.is_empty() {
        return Ok(());
    }
    sqlx::query(
        "UPDATE billing_records SET sammelrechnung_id = $2, updated_at = now() \
         WHERE id = ANY($1)",
    )
    .bind(record_ids)
    .bind(sammelrechnung_id)
    .execute(executor)
    .await
    .context("link_to_sammelrechnung")?;
    Ok(())
}

// ── Billing Anomaly Detection (B6 / L1) ──────────────────────────────────────

/// Rolling 3-month baseline and deviation for a MaLo's billing amounts.
///
/// Used by the `billing-anomaly-agent` in `agentd` to detect invoices that
/// deviate >20 % from the rolling baseline. Surfaced by the `check_billing_anomaly`
/// MCP tool.
#[derive(Debug, serde::Serialize)]
pub struct BillingAnomalyReport {
    pub malo_id: String,
    pub lf_mp_id: String,
    /// Latest non-correction billing record id.
    pub latest_record_id: Option<Uuid>,
    /// Latest total_brutto_eur.
    pub latest_brutto_eur: Option<Decimal>,
    /// Rolling average of the prior N records (up to 3).
    pub rolling_avg_brutto_eur: Option<Decimal>,
    /// Deviation as percentage: `(latest - avg) / avg * 100`.
    /// Positive = over-billing; negative = under-billing.
    pub deviation_pct: Option<Decimal>,
    /// `true` when `|deviation_pct| > threshold_pct`.
    pub is_anomaly: bool,
    /// Number of historical records used for the average (0 = insufficient baseline).
    pub sample_count: i64,
    /// Anomaly threshold used (default 20.0 %).
    pub threshold_pct: Decimal,
}

/// Compute the rolling billing anomaly score for a MaLo.
///
/// Compares the most recent original (non-correction) record against the rolling
/// average of the 3 preceding records.  Returns a report with `is_anomaly = false`
/// and `sample_count = 0` when there are fewer than 2 historical records.
pub async fn check_billing_anomaly(
    pool: &PgPool,
    tenant: &str,
    malo_id: &str,
    lf_mp_id: &str,
    threshold_pct: Option<Decimal>,
) -> anyhow::Result<BillingAnomalyReport> {
    use rust_decimal::dec;
    let threshold = threshold_pct.unwrap_or(dec!(20));

    // The same population the risk baseline and the summary use: live
    // originals and consolidated documents, never the per-MaLo children of a
    // bundle alongside the bundle itself, and never a reversed document. This
    // query counted both halves of a Sammelrechnung and kept cancelled
    // invoices in the baseline, so the "rolling average" it compared against
    // was not the one the risk gate had scored.
    //
    // Ordered by `period_to`, not `created_at`: a back-dated catch-up run
    // inserts an *older* period last, and "latest invoice" means the latest
    // period billed, not the row most recently written.
    let rows = sqlx::query(
        r"SELECT id, total_brutto_eur
          FROM billing_records
          WHERE tenant = $3
            AND malo_id = $1
            AND lf_mp_id = $2
            AND is_correction = FALSE
            AND sammelrechnung_id IS NULL
            AND outcome <> 'cancelled'
            AND total_brutto_eur > 0
          ORDER BY period_to DESC
          LIMIT 4",
    )
    .bind(malo_id)
    .bind(lf_mp_id)
    .bind(tenant)
    .fetch_all(pool)
    .await
    .context("check_billing_anomaly")?;

    if rows.is_empty() {
        return Ok(BillingAnomalyReport {
            malo_id: malo_id.to_owned(),
            lf_mp_id: lf_mp_id.to_owned(),
            latest_record_id: None,
            latest_brutto_eur: None,
            rolling_avg_brutto_eur: None,
            deviation_pct: None,
            is_anomaly: false,
            sample_count: 0,
            threshold_pct: threshold,
        });
    }

    let latest_id: Uuid = rows[0].try_get("id")?;
    let latest: Decimal = rows[0].try_get("total_brutto_eur")?;

    let prior: Vec<Decimal> = rows[1..]
        .iter()
        .filter_map(|r| r.try_get::<Decimal, _>("total_brutto_eur").ok())
        .collect();

    if prior.is_empty() {
        return Ok(BillingAnomalyReport {
            malo_id: malo_id.to_owned(),
            lf_mp_id: lf_mp_id.to_owned(),
            latest_record_id: Some(latest_id),
            latest_brutto_eur: Some(latest),
            rolling_avg_brutto_eur: None,
            deviation_pct: None,
            is_anomaly: false,
            sample_count: 0,
            threshold_pct: threshold,
        });
    }

    let sum: Decimal = prior.iter().copied().sum();
    let count = Decimal::from(prior.len() as u64);
    let avg = sum / count;
    let deviation_pct = if avg > Decimal::ZERO {
        ((latest - avg) / avg) * dec!(100)
    } else {
        Decimal::ZERO
    };
    let is_anomaly = deviation_pct.abs() > threshold;

    Ok(BillingAnomalyReport {
        malo_id: malo_id.to_owned(),
        lf_mp_id: lf_mp_id.to_owned(),
        latest_record_id: Some(latest_id),
        latest_brutto_eur: Some(latest),
        rolling_avg_brutto_eur: Some(HalfAwayFromZero.round(avg, 2)),
        deviation_pct: Some(HalfAwayFromZero.round(deviation_pct, 2)),
        is_anomaly,
        sample_count: prior.len() as i64,
        threshold_pct: threshold,
    })
}

/// Aggregate billing statistics for a MaLo or an LF, computed in the database.
///
/// Folding a capped page of rows in Rust got three things wrong at once: it
/// averaged per *record* while calling the result a monthly average, it stopped
/// at 100 rows without saying so, and it counted the per-MaLo children of a
/// Sammelrechnung alongside the bundle that already contains them.
///
/// `sammelrechnung_id IS NULL` is the non-double-counted set — standalone
/// invoices plus consolidated documents, never both halves of the same money —
/// and it is the same predicate the risk baseline uses.
pub async fn billing_summary(
    pool: &PgPool,
    tenant: &str,
    malo_id: Option<&str>,
    lf_mp_id: Option<&str>,
) -> anyhow::Result<serde_json::Value> {
    let row = sqlx::query(
        r"SELECT count(*)                                   AS records,
                 coalesce(sum(total_brutto_eur), 0)         AS total_brutto,
                 coalesce(sum(total_netto_eur), 0)          AS total_netto,
                 min(period_from)                           AS first_period,
                 max(period_to)                             AS last_period,
                 coalesce(sum(period_to - period_from + 1), 0) AS billed_days
          FROM billing_records
          WHERE tenant = $1
            AND ($2::text IS NULL OR malo_id = $2)
            AND ($3::text IS NULL OR lf_mp_id = $3)
            AND is_correction = false
            AND sammelrechnung_id IS NULL
            AND outcome <> 'cancelled'",
    )
    .bind(tenant)
    .bind(malo_id)
    .bind(lf_mp_id)
    .fetch_one(pool)
    .await
    .context("billing_summary totals")?;

    let records: i64 = row.try_get("records")?;
    // The stored columns are NUMERIC(16,5) — the scale the engine needs for
    // unit prices. A summary reports money, so it reports cents.
    let total_brutto: Decimal =
        HalfAwayFromZero.round(row.try_get::<Decimal, _>("total_brutto")?, 2);
    let total_netto: Decimal = HalfAwayFromZero.round(row.try_get::<Decimal, _>("total_netto")?, 2);
    let billed_days: i64 = row.try_get("billed_days")?;

    // Per *month of supply*, not per record: a portfolio of annual invoices and
    // one of monthly invoices are not comparable per document, and the label
    // said "monthly" either way.
    const DAYS_PER_MONTH: i64 = 30;
    let avg_monthly = (billed_days > 0).then(|| {
        HalfAwayFromZero.round(
            total_brutto / Decimal::from(billed_days) * Decimal::from(DAYS_PER_MONTH),
            2,
        )
    });

    let cats = sqlx::query(
        r"SELECT category,
                 count(*)                           AS records,
                 coalesce(sum(total_brutto_eur), 0) AS total_brutto
          FROM billing_records
          WHERE tenant = $1
            AND ($2::text IS NULL OR malo_id = $2)
            AND ($3::text IS NULL OR lf_mp_id = $3)
            AND is_correction = false
            AND sammelrechnung_id IS NULL
            AND outcome <> 'cancelled'
          GROUP BY category
          ORDER BY sum(total_brutto_eur) DESC NULLS LAST",
    )
    .bind(tenant)
    .bind(malo_id)
    .bind(lf_mp_id)
    .fetch_all(pool)
    .await
    .context("billing_summary by category")?;

    let by_category: Vec<serde_json::Value> = cats
        .iter()
        .map(|r| {
            Ok::<_, sqlx::Error>(serde_json::json!({
                "category": r.try_get::<String, _>("category")?,
                "records": r.try_get::<i64, _>("records")?,
                "total_brutto_eur": HalfAwayFromZero.round(r.try_get::<Decimal, _>("total_brutto")?, 2).to_string(),
            }))
        })
        .collect::<Result<_, _>>()?;

    // Corrections are excluded from the totals above — a Storno and its original
    // net to zero and would flatter or distort every figure — but their number
    // is itself the interesting signal.
    let corrections: i64 = sqlx::query_scalar(
        r"SELECT count(*) FROM billing_records
          WHERE tenant = $1
            AND ($2::text IS NULL OR malo_id = $2)
            AND ($3::text IS NULL OR lf_mp_id = $3)
            AND is_correction = true",
    )
    .bind(tenant)
    .bind(malo_id)
    .bind(lf_mp_id)
    .fetch_one(pool)
    .await
    .context("billing_summary corrections")?;

    Ok(serde_json::json!({
        "malo_id": malo_id,
        "lf_mp_id": lf_mp_id,
        "records": records,
        "corrections": corrections,
        "total_netto_eur": total_netto.to_string(),
        "total_brutto_eur": total_brutto.to_string(),
        "billed_days": billed_days,
        "avg_brutto_eur_per_30d": avg_monthly.map(|d| d.to_string()),
        "first_period_from": row.try_get::<Option<Date>, _>("first_period")?.map(|d| d.to_string()),
        "last_period_to": row.try_get::<Option<Date>, _>("last_period")?.map(|d| d.to_string()),
        "by_category": by_category,
        "basis": "originals and consolidated documents only — Storno rows and the per-MaLo \
                  children of a Sammelrechnung are excluded so nothing is counted twice",
    }))
}

// ── VPP dispatch idempotency ─────────────────────────────────────────────────
//
// The §41e Aggregatorvertrag itself lives in `vertragd`; billingd keeps only
// the guard that stops a redelivered dispatch from being billed twice.

/// Check if a `tx_id` has already been processed (idempotency guard).
pub async fn is_vpp_dispatch_processed(
    pool: &PgPool,
    tx_id: &str,
    tenant: &str,
) -> anyhow::Result<bool> {
    let row = sqlx::query("SELECT 1 FROM vpp_dispatch_ledger WHERE tx_id = $1 AND tenant = $2")
        .bind(tx_id)
        .bind(tenant)
        .fetch_optional(pool)
        .await
        .context("is_vpp_dispatch_processed")?;
    Ok(row.is_some())
}

/// Which of these dispatch transactions this tenant has already settled.
///
/// The manual settlement endpoint takes a list of dispatch events, and the
/// webhook settles the same events one at a time. Without this the two paths
/// could not see each other: a period back-filled by hand after the webhook had
/// already auto-billed some of its dispatches paid the provider twice for the
/// same flexibility, and nothing in the store said so — `vpp_dispatch_ledger`
/// existed but only one of the two writers consulted it.
pub async fn settled_vpp_dispatches(
    pool: &PgPool,
    tenant: &str,
    tx_ids: &[String],
) -> anyhow::Result<std::collections::HashSet<String>> {
    if tx_ids.is_empty() {
        return Ok(std::collections::HashSet::new());
    }
    let rows: Vec<String> = sqlx::query_scalar(
        "SELECT tx_id FROM vpp_dispatch_ledger WHERE tenant = $1 AND tx_id = ANY($2) AND NOT pending_manual",
    )
    .bind(tenant)
    .bind(tx_ids)
    .fetch_all(pool)
    .await
    .context("settled_vpp_dispatches")?;
    Ok(rows.into_iter().collect())
}

/// How billing handles a confirmed dispatch.
pub enum DispatchReceipt {
    Excluded,
    AwaitingManualSettlement,
    Settled(Uuid),
}

/// Record a receipt. A settlement may commit only if it acquires the dispatch.
#[must_use = "a settlement may commit only after a successful claim"]
pub async fn record_vpp_dispatch(
    executor: impl sqlx::PgExecutor<'_>,
    tx_id: &str,
    tenant: &str,
    receipt: DispatchReceipt,
) -> anyhow::Result<bool> {
    let (record_id, pending_manual) = match receipt {
        DispatchReceipt::Excluded => (None, false),
        DispatchReceipt::AwaitingManualSettlement => (None, true),
        DispatchReceipt::Settled(id) => (Some(id), false),
    };
    let result = sqlx::query(
        r"INSERT INTO vpp_dispatch_ledger AS ledger (tx_id, tenant, record_id, pending_manual)
          VALUES ($1, $2, $3, $4)
          ON CONFLICT (tx_id, tenant) DO UPDATE
          SET record_id = EXCLUDED.record_id, pending_manual = FALSE
          WHERE ledger.pending_manual AND EXCLUDED.record_id IS NOT NULL",
    )
    .bind(tx_id)
    .bind(tenant)
    .bind(record_id)
    .bind(pending_manual)
    .execute(executor)
    .await
    .context("record_vpp_dispatch")?;
    Ok(result.rows_affected() == 1)
}

// ── §40b EnWG billing-run + Abrechnungsinformation logs ───────────────────────

/// Accumulate a daily billing-run sweep into the month's `billing_run_log`
/// row (§40b EnWG audit): first sweep of the month inserts, later sweeps add
/// their counts. `failed` sticks once set — a month with any failed sweep
/// needs operator attention even if a later sweep succeeded.
///
/// `skipped` counts periods the sweep deliberately did not bill (an annual
/// settlement it cannot supply the Abschläge for). Counting those as errors
/// marked every month `failed` for any operator with annual contracts and the
/// default `jahresrechnung = false` — the audit signal drowned in its own noise.
pub async fn record_billing_run(
    pool: impl sqlx::PgExecutor<'_>,
    tenant: &str,
    lf_mp_id: &str,
    year: i16,
    month: i16,
    records: i32,
    skipped: i32,
    errors: i32,
) -> anyhow::Result<()> {
    sqlx::query(
        r"INSERT INTO billing_run_log
              (tenant, lf_mp_id, billing_year, billing_month,
               records_count, skipped_count, errors_count, status)
          VALUES ($1, $2, $3, $4, $5, $6, $7,
                  CASE WHEN $7 > 0 THEN 'failed' ELSE 'completed' END)
          ON CONFLICT (tenant, lf_mp_id, billing_year, billing_month) DO UPDATE
          SET records_count = billing_run_log.records_count + EXCLUDED.records_count,
              skipped_count = billing_run_log.skipped_count + EXCLUDED.skipped_count,
              errors_count  = billing_run_log.errors_count  + EXCLUDED.errors_count,
              status        = CASE
                                  WHEN billing_run_log.status = 'failed'
                                       OR EXCLUDED.errors_count > 0 THEN 'failed'
                                  ELSE 'completed'
                              END,
              run_at        = now()",
    )
    .bind(tenant)
    .bind(lf_mp_id)
    .bind(year)
    .bind(month)
    .bind(records)
    .bind(skipped)
    .bind(errors)
    .execute(pool)
    .await
    .context("record_billing_run")?;
    Ok(())
}

/// Whether this issuer already holds or has issued a supply invoice for the period.
///
/// The billing-run worker's per-invoice idempotency. A **cancelled** original
/// does not count: a Storno releases the period precisely so it can be billed
/// again, and treating the reversed row as coverage would leave the customer
/// with no invoice at all for that window.
pub async fn billing_record_exists_for_period(
    pool: &PgPool,
    tenant: &str,
    malo_id: &str,
    lf_mp_id: &str,
    period_from: Date,
    period_to: Date,
) -> anyhow::Result<bool> {
    let row = sqlx::query(
        "SELECT 1 FROM billing_supply_originals
         WHERE tenant = $1 AND malo_id = $2 AND lf_mp_id = $3
           AND period_from = $4 AND period_to = $5
           AND outcome <> 'cancelled'
         LIMIT 1",
    )
    .bind(tenant)
    .bind(malo_id)
    .bind(lf_mp_id)
    .bind(period_from)
    .bind(period_to)
    .fetch_optional(pool)
    .await
    .context("billing_record_exists_for_period")?;
    Ok(row.is_some())
}

/// The original invoice a verify token belongs to, unless the token was revoked.
///
/// # Errors
///
/// A failed query.
pub async fn fetch_by_verify_token(
    pool: &PgPool,
    tenant: &str,
    token_sha256: &str,
) -> anyhow::Result<Option<BillingRecordRow>> {
    sqlx::query_as::<_, BillingRecordRow>(
        "SELECT * FROM billing_records
          WHERE tenant = $1 AND verify_token_sha256 = $2
            AND verify_revoked_at IS NULL AND is_correction = false",
    )
    .bind(tenant)
    .bind(token_sha256)
    .fetch_optional(pool)
    .await
    .context("fetch_by_verify_token")
}

/// Revoke a record's verify token. `false` when the record has none, or is
/// not this tenant's.
///
/// # Errors
///
/// A failed query.
pub async fn revoke_verify_token(
    pool: &PgPool,
    tenant: &str,
    id: Uuid,
    revoked_by: &str,
) -> anyhow::Result<bool> {
    let done = sqlx::query(
        "UPDATE billing_records
            SET verify_revoked_by = COALESCE(verify_revoked_by, $3),
                verify_revoked_at = COALESCE(verify_revoked_at, now()),
                updated_at = now()
          WHERE id = $1 AND tenant = $2 AND verify_token_sha256 IS NOT NULL",
    )
    .bind(id)
    .bind(tenant)
    .bind(revoked_by)
    .execute(pool)
    .await
    .context("revoke_verify_token")?;
    Ok(done.rows_affected() == 1)
}

/// The last day billed by a live invoice for this MaLo and Lieferant.
///
/// What a Schlussrechnung starts after: the days before it are billed, so an
/// Abschlussrechnung covers only the rest of the supply. A cancelled original
/// and a Storno do not count — a Storno releases the period to be billed again.
///
/// # Errors
///
/// A failed query.
pub async fn latest_billed_to(
    pool: &PgPool,
    tenant: &str,
    malo_id: &str,
    lf_mp_id: &str,
) -> anyhow::Result<Option<Date>> {
    sqlx::query_scalar(
        "SELECT max(period_to) FROM billing_supply_originals
         WHERE tenant = $1 AND malo_id = $2 AND lf_mp_id = $3
           AND outcome <> 'cancelled'",
    )
    .bind(tenant)
    .bind(malo_id)
    .bind(lf_mp_id)
    .fetch_one(pool)
    .await
    .context("latest_billed_to")
}

/// A period the run attempted and did not bill (§ 40c Abs. 2 EnWG watch).
#[derive(Debug, Clone, Copy)]
pub struct NewUnbilledPeriod<'a> {
    pub tenant: &'a str,
    pub malo_id: &'a str,
    pub lf_mp_id: &'a str,
    pub period_from: Date,
    pub period_to: Date,
    /// The period ends with the supply and is owed an Abschlussrechnung.
    pub final_invoice: bool,
    /// The refusal's stable code.
    pub reason_code: &'a str,
    pub due_on: Date,
}

/// Record (or refresh) a period the run could not bill.
///
/// A retry refreshes the refusal and its attempt count. The live supply invoice
/// determines whether the period appears open in the watch.
/// # Errors
///
/// A failed query.
pub async fn record_unbilled_period(
    executor: impl sqlx::PgExecutor<'_>,
    p: &NewUnbilledPeriod<'_>,
) -> anyhow::Result<()> {
    sqlx::query(
        r"INSERT INTO unbilled_periods
              (tenant, malo_id, lf_mp_id, period_from, period_to, final_invoice,
               reason_code, due_on)
          VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
          ON CONFLICT (tenant, lf_mp_id, malo_id, period_from, period_to) DO UPDATE
          SET final_invoice = EXCLUDED.final_invoice,
              reason_code   = EXCLUDED.reason_code,
              due_on        = EXCLUDED.due_on,
              attempts      = unbilled_periods.attempts + 1,
              last_seen_at  = now()",
    )
    .bind(p.tenant)
    .bind(p.malo_id)
    .bind(p.lf_mp_id)
    .bind(p.period_from)
    .bind(p.period_to)
    .bind(p.final_invoice)
    .bind(p.reason_code)
    .bind(p.due_on)
    .execute(executor)
    .await
    .context("record_unbilled_period")?;
    Ok(())
}

/// Drop up to 500 settled watch rows aged at least twelve weeks after issuance.
#[must_use = "the sweep must observe a cleanup failure"]
pub async fn purge_settled_unbilled(
    executor: impl sqlx::PgExecutor<'_>,
    tenant: &str,
) -> anyhow::Result<u64> {
    // Lock the actual invoice and attempt. A concurrent Storno either keeps
    // this run off its row or recreates the refusal after this delete commits.
    let removed = sqlx::query(
        r"WITH expired AS (
              SELECT p.ctid
                FROM unbilled_period_status s
                JOIN unbilled_periods p USING (tenant, lf_mp_id, malo_id, period_from, period_to)
                JOIN billing_records i ON i.tenant = s.tenant AND i.id = s.settled_by
               WHERE s.tenant = $1 AND i.outcome <> 'cancelled'
                 AND i.dispatched_at <= now() - 84 * interval '24 hours'
               ORDER BY i.dispatched_at, i.id
               LIMIT 500 FOR UPDATE OF i, p SKIP LOCKED)
          DELETE FROM unbilled_periods p USING expired e
           WHERE p.tenant = $1 AND p.ctid = e.ctid",
    )
    .bind(tenant)
    .execute(executor)
    .await
    .context("purge settled billing watch")?;
    Ok(removed.rows_affected())
}

/// One recorded unbilled period, as the Desk's Heute and the MCP tool read it.
#[derive(Debug, Clone, Serialize, sqlx::FromRow, schemars::JsonSchema, utoipa::ToSchema)]
pub struct UnbilledPeriodRow {
    pub malo_id: String,
    pub lf_mp_id: String,
    #[schemars(with = "String", extend("format" = "date"))]
    pub period_from: Date,
    #[schemars(with = "String", extend("format" = "date"))]
    pub period_to: Date,
    /// The period ends with the supply and is owed an Abschlussrechnung.
    pub final_invoice: bool,
    /// Stable refusal code — word it from the catalogue, never show it raw.
    pub reason_code: String,
    /// § 40c Abs. 2 EnWG: the last day the invoice may reach the customer.
    #[schemars(with = "String", extend("format" = "date"))]
    pub due_on: Date,
    /// Days from today (Europe/Berlin) to `due_on`; negative once overdue.
    pub days_left: i32,
    pub attempts: i32,
    /// The invoice that discharged the period; `None` while it is open.
    #[schemars(with = "Option<String>", extend("format" = "uuid"))]
    pub settled_by: Option<Uuid>,
}

/// The recorded unbilled periods of a tenant, the earliest due first.
///
/// `open_only` leaves out the ones an invoice has discharged.
///
/// # Errors
///
/// A failed query.
pub async fn list_unbilled_periods(
    pool: impl sqlx::PgExecutor<'_>,
    tenant: &str,
    open_only: bool,
    limit: i64,
) -> anyhow::Result<Vec<UnbilledPeriodRow>> {
    sqlx::query_as(
        r"SELECT malo_id, lf_mp_id, period_from, period_to, final_invoice, reason_code,
                 due_on, (due_on - heute())::int AS days_left, attempts, settled_by
            FROM unbilled_period_status
           WHERE tenant = $1 AND (NOT $2 OR settled_by IS NULL)
           ORDER BY due_on, malo_id, period_from, lf_mp_id, period_to
           LIMIT $3",
    )
    .bind(tenant)
    .bind(open_only)
    .bind(limit)
    .fetch_all(pool)
    .await
    .context("list_unbilled_periods")
}

/// One Lieferant's § 40c Abs. 2 EnWG standing — the Überblick tile.
#[derive(Debug, Clone, Serialize, sqlx::FromRow, schemars::JsonSchema, utoipa::ToSchema)]
pub struct DeadlineSummaryRow {
    pub lf_mp_id: String,
    /// Open unbilled periods still inside their deadline.
    pub owed: i64,
    /// Invoices issued on or before their `due_on` (Berlin date of issue).
    pub issued_on_time: i64,
    /// Invoices issued after their `due_on`.
    pub issued_late: i64,
    /// Open unbilled periods past their deadline.
    pub overdue: i64,
}

/// Per Lieferant: invoices owed, issued on time, issued late and overdue.
///
/// Only invoices that carry a `due_on` count — a document § 40c does not
/// govern has no deadline to be on time for.
///
/// # Errors
///
/// A failed query.
pub async fn deadline_summary(
    pool: impl sqlx::PgExecutor<'_>,
    tenant: &str,
) -> anyhow::Result<Vec<DeadlineSummaryRow>> {
    sqlx::query_as(
        r"WITH issued AS (
              SELECT lf_mp_id,
                     count(*) FILTER (
                         WHERE (dispatched_at AT TIME ZONE 'Europe/Berlin')::date <= due_on)
                         AS on_time,
                     count(*) FILTER (
                         WHERE (dispatched_at AT TIME ZONE 'Europe/Berlin')::date > due_on)
                         AS late
                FROM billing_supply_originals
               WHERE tenant = $1 AND dispatched_at IS NOT NULL
                 AND outcome <> 'cancelled'
               GROUP BY lf_mp_id),
          open AS (
              SELECT lf_mp_id,
                     count(*) FILTER (WHERE due_on >= heute()) AS owed,
                     count(*) FILTER (WHERE due_on < heute()) AS overdue
                FROM unbilled_period_status
               WHERE tenant = $1 AND settled_by IS NULL
               GROUP BY lf_mp_id)
          SELECT COALESCE(i.lf_mp_id, o.lf_mp_id) AS lf_mp_id,
                 COALESCE(o.owed, 0) AS owed,
                 COALESCE(i.on_time, 0) AS issued_on_time,
                 COALESCE(i.late, 0) AS issued_late,
                 COALESCE(o.overdue, 0) AS overdue
            FROM issued i FULL JOIN open o ON o.lf_mp_id = i.lf_mp_id
           ORDER BY 1",
    )
    .bind(tenant)
    .fetch_all(pool)
    .await
    .context("deadline_summary")
}

/// Whether this issuer has queued the month's information for this MaLo.
#[must_use = "a lookup failure must be observed"]
pub async fn abrechnungsinfo_queued(
    pool: &PgPool,
    tenant: &str,
    lf_mp_id: &str,
    malo_id: &str,
    year: i16,
    month: i16,
) -> anyhow::Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM abrechnungsinfo_log
          WHERE tenant = $1 AND lf_mp_id = $2 AND malo_id = $3 AND info_year = $4 AND info_month = $5)",
    )
    .bind(tenant).bind(lf_mp_id).bind(malo_id).bind(year).bind(month)
    .fetch_one(pool).await.context("read issued monthly information")
}

/// Queue the event once per issuer, MaLo and month; a failed enqueue releases the claim.
#[must_use = "the worker must observe a failed enqueue"]
pub async fn enqueue_abrechnungsinfo(
    pool: &PgPool,
    tenant: &str,
    lf_mp_id: &str,
    malo_id: &str,
    year: i16,
    month: i16,
    event: &mako_service::CloudEvent,
) -> anyhow::Result<bool> {
    let mut tx = pool.begin().await?;
    let claimed = sqlx::query(
        "INSERT INTO abrechnungsinfo_log (tenant, lf_mp_id, malo_id, info_year, info_month)
         VALUES ($1, $2, $3, $4, $5)
         ON CONFLICT (tenant, lf_mp_id, malo_id, info_year, info_month) DO NOTHING",
    )
    .bind(tenant)
    .bind(lf_mp_id)
    .bind(malo_id)
    .bind(year)
    .bind(month)
    .execute(&mut *tx)
    .await?
    .rows_affected()
        == 1;
    if claimed {
        mako_service::outbox::enqueue(&mut tx, event).await?;
    }
    tx.commit().await?;
    Ok(claimed)
}

/// History context for the deterministic risk scorer.
pub async fn risk_context(
    pool: &PgPool,
    tenant: &str,
    malo_id: &str,
    period_from: Date,
) -> anyhow::Result<crate::risk::RiskContext> {
    // Baseline: mean gross of the up-to-3 latest previous invoices (≥2 needed).
    let rolling: Option<Decimal> = sqlx::query_scalar(
        r"SELECT CASE WHEN count(*) >= 2 THEN avg(total_brutto_eur) END
          FROM (SELECT total_brutto_eur
                FROM billing_records
                WHERE tenant = $1 AND malo_id = $2
                  AND is_correction = FALSE AND sammelrechnung_id IS NULL
                  AND outcome <> 'cancelled'
                  AND total_brutto_eur > 0
                  AND period_from < $3
                ORDER BY period_to DESC
                LIMIT 3) t",
    )
    .bind(tenant)
    .bind(malo_id)
    .bind(period_from)
    .fetch_one(pool)
    .await
    .context("risk rolling baseline")?;

    // Continuity: the latest previous invoice's period end.
    let prev_period_to: Option<Date> = sqlx::query_scalar(
        r"SELECT max(period_to) FROM billing_records
          WHERE tenant = $1 AND malo_id = $2
            AND is_correction = FALSE AND sammelrechnung_id IS NULL
            AND outcome <> 'cancelled'
            AND period_from < $3",
    )
    .bind(tenant)
    .bind(malo_id)
    .bind(period_from)
    .fetch_one(pool)
    .await
    .context("risk prev period")?;

    // How many of the latest 3 invoices rested on a § 40a Abs. 2 EnWG estimate.
    let recent_estimated_count: i64 = sqlx::query_scalar(
        r#"SELECT count(*) FROM (
              SELECT risk_findings FROM billing_records
              WHERE tenant = $1 AND malo_id = $2
                AND is_correction = FALSE AND sammelrechnung_id IS NULL
                AND outcome <> 'cancelled'
                AND period_from < $3
              ORDER BY period_to DESC LIMIT 3) t
          WHERE t.risk_findings @> '[{"code": "ESTIMATED_READING"}]'"#,
    )
    .bind(tenant)
    .bind(malo_id)
    .bind(period_from)
    .fetch_one(pool)
    .await
    .context("risk estimated count")?;

    Ok(crate::risk::RiskContext {
        rolling_avg_brutto_eur: rolling.map(|d| HalfAwayFromZero.round(d, 2)),
        prev_period_to,
        recent_estimated_count,
    })
}

/// Persist a risk assessment on its record, in the caller's transaction.
///
/// This must commit **with** the record, not after it. A HELD invoice is not
/// dispatched, and `release_held_record` only finds rows whose `risk_band` is
/// `'HELD'` — so a record that was held but whose band failed to persist is
/// invisible to the review queue and unreleasable by the endpoint. It would sit
/// as a permanent draft that no operator could see or act on. Writing it in the
/// same transaction makes "held" and "known to be held" the same fact.
pub async fn set_risk(
    executor: impl sqlx::PgExecutor<'_>,
    record_id: Uuid,
    assessment: &crate::risk::RiskAssessment,
) -> anyhow::Result<()> {
    sqlx::query(
        r"UPDATE billing_records
          SET risk_score = $2, risk_band = $3, risk_findings = $4
          WHERE id = $1",
    )
    .bind(record_id)
    .bind(i16::from(assessment.score))
    .bind(assessment.band.as_str())
    .bind(serde_json::to_value(&assessment.findings)?)
    .execute(executor)
    .await
    .context("set_risk")?;
    Ok(())
}

/// Analyst release of a HELD record: stamps the release and returns the row
/// for dispatch. `None` when the record is not currently HELD.
pub async fn release_held_record(
    executor: impl sqlx::PgExecutor<'_>,
    tenant: &str,
    record_id: Uuid,
    released_by: &str,
) -> anyhow::Result<Option<BillingRecordRow>> {
    let row: Option<BillingRecordRow> = sqlx::query_as(
        r"UPDATE billing_records
          SET released_by = $3, released_at = now()
          WHERE id = $1 AND tenant = $2 AND risk_band = 'HELD' AND released_at IS NULL
          RETURNING *",
    )
    .bind(record_id)
    .bind(tenant)
    .bind(released_by)
    .fetch_optional(executor)
    .await
    .context("release_held_record")?;
    Ok(row)
}

/// An analyst's review of a REVIEW record: the invoice went out when it was
/// banded, so the review records who looked at it and takes it off the work
/// list — it issues, sends and changes nothing else. `None` when the record is
/// not an unreviewed REVIEW record of this tenant.
pub async fn mark_reviewed(
    executor: impl sqlx::PgExecutor<'_>,
    tenant: &str,
    record_id: Uuid,
    reviewed_by: &str,
) -> anyhow::Result<Option<Uuid>> {
    let id: Option<Uuid> = sqlx::query_scalar(
        r"UPDATE billing_records
          SET reviewed_by = $3, reviewed_at = now()
          WHERE id = $1 AND tenant = $2 AND risk_band = 'REVIEW' AND reviewed_at IS NULL
          RETURNING id",
    )
    .bind(record_id)
    .bind(tenant)
    .bind(reviewed_by)
    .fetch_optional(executor)
    .await
    .context("mark_reviewed")?;
    Ok(id)
}

/// The analyst review queue: the undecided REVIEW + HELD records, highest
/// risk first.
pub async fn list_review_queue(
    pool: &PgPool,
    tenant: &str,
    band: Option<&str>,
    limit: i64,
) -> anyhow::Result<Vec<BillingRecordRow>> {
    // The band filter narrows the queue; it never widens it. Asking for
    // AUTO_RELEASED returns nothing, because such a record is by definition not
    // on an analyst's work list. A decided record leaves it: a released HELD
    // and a reviewed REVIEW record would otherwise wait for a decision that
    // was already taken, and a work list that never empties is not read.
    let rows: Vec<BillingRecordRow> = sqlx::query_as(
        r"SELECT * FROM billing_records
          WHERE tenant = $1
            AND risk_band IN ('REVIEW','HELD')
            AND released_at IS NULL
            AND reviewed_at IS NULL
            AND ($2::text IS NULL OR risk_band = $2)
          ORDER BY risk_score DESC NULLS LAST, created_at DESC
          LIMIT $3",
    )
    .bind(tenant)
    .bind(band)
    .bind(limit)
    .fetch_all(pool)
    .await
    .context("list_review_queue")?;
    Ok(rows)
}
