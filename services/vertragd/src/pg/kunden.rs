//! Kunden, portal identities, and the projections other services read.

use anyhow::Result;
use mako_markt::bo4e::Bo4e;
use rubo4e::current::Geschaeftspartner;
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Row as _};
use uuid::Uuid;

use super::{KundeRow, KundenIdentitaetRow};

// ── Input types ───────────────────────────────────────────────────────────────

/// Create or replace a Kunde (legal entity).
///
/// `oidc_sub` / `email` — when supplied, the first KundenIdentitaet is created
/// alongside. For B2B customers with several portal users, POST
/// `/kunden/{id}/identitaeten` per user afterwards.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateKundeInput {
    pub kunden_nr: Option<String>,
    /// Primary portal user OIDC sub — creates a KundenIdentitaet automatically.
    pub oidc_sub: Option<String>,
    pub email: Option<String>,
    pub kundentyp: String, // B2C | B2B_SLP | B2B_RLM | B2B_HV
    /// § 3 Nr. 57 EnWG. Defaults to `kundentyp == "B2C"` when omitted — but a
    /// commercial customer consuming ≤ 10 000 kWh a year is one too, and the
    /// operator says so here rather than having it guessed from the segment.
    pub haushaltskunde: Option<bool>,
    /// The customer as a BO4E `Geschaeftspartner` — name, address, VAT-ID and
    /// contact methods, the § 14 Abs. 4 Nr. 1 UStG Leistungsempfänger every
    /// invoice must name.
    ///
    /// Crosses [the BO4E gate](mako_markt::bo4e::decode) during
    /// deserialization; what is stored is the gate's canonical round-trip,
    /// never the request body.
    pub geschaeftspartner: Option<Bo4e<Geschaeftspartner>>,
    pub organisations_id: Option<String>,
    pub umsatzsteuer_id: Option<String>,
    pub zahlungsziel_tage: Option<i32>,
    pub sepa_erlaubt: Option<bool>,
    pub erp_customer_id: Option<String>,
    /// The customer claims electricity reseller treatment for electricity supplies.
    pub stromwiederverkaeufer: Option<bool>,
    pub electricity_reseller_evidence: Option<Vec<mako_markt::domain::ElectricityResellerEvidence>>,
    /// The Zustimmung to an electronic format that is not § 14 Abs. 1 Satz 6
    /// UStG: § 27 Abs. 38 Nr. 1 and 2 UStG admit one only „vorbehaltlich der
    /// Zustimmung des Empfängers". Absent = not recorded, which refuses that
    /// grace.
    pub zustimmung_sonstige_erechnung: Option<bool>,
    /// The agreement on an EDI format (§ 14 Abs. 1 Satz 6 Nr. 2 UStG,
    /// § 27 Abs. 38 Nr. 3 UStG). Absent = not recorded.
    pub edi_zustimmung: Option<bool>,
    /// Whether the agreed EDI format allows „die richtige und vollständige
    /// Extraktion der … erforderlichen Angaben" into an EN 16931 format
    /// (§ 14 Abs. 1 Satz 6 Nr. 2 UStG). Absent = not recorded.
    pub edi_extrahierbar: Option<bool>,
    pub notizen: Option<String>,
}

/// Partial update of a Kunde. Absent fields keep their stored value.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateKundeInput {
    pub kunden_nr: Option<String>,
    /// See [`CreateKundeInput::geschaeftspartner`] — gated the same way.
    ///
    /// **Replaces** the stored document. The column is written whole, not
    /// field by field, so a request carrying only a new telephone number
    /// leaves the customer with only a telephone number: read
    /// `GET /api/v1/kunden/{id}` first and send it back changed.
    pub geschaeftspartner: Option<Bo4e<Geschaeftspartner>>,
    pub organisations_id: Option<String>,
    pub umsatzsteuer_id: Option<String>,
    pub zahlungsziel_tage: Option<i32>,
    pub sepa_erlaubt: Option<bool>,
    /// § 3 Nr. 57 EnWG — a customer's consumption changes, and with it the
    /// notice periods that apply, so this must be correctable after creation.
    pub haushaltskunde: Option<bool>,
    /// Whether electricity supplies to this customer request reverse charge.
    pub stromwiederverkaeufer: Option<bool>,
    pub electricity_reseller_evidence: Option<Vec<mako_markt::domain::ElectricityResellerEvidence>>,
    /// See [`CreateKundeInput::zustimmung_sonstige_erechnung`]; absent keeps
    /// the stored value.
    pub zustimmung_sonstige_erechnung: Option<bool>,
    /// See [`CreateKundeInput::edi_zustimmung`]; absent keeps the stored value.
    pub edi_zustimmung: Option<bool>,
    /// See [`CreateKundeInput::edi_extrahierbar`]; absent keeps the stored value.
    pub edi_extrahierbar: Option<bool>,
    pub notizen: Option<String>,
}

/// Add or update a portal user identity for a Kunde.
/// Idempotent on `oidc_sub`: re-POST updates standort_filter.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpsertIdentitaetInput {
    pub oidc_sub: String,
    pub email: Option<String>,
    pub display_name: Option<String>,
    pub standort_filter: Option<String>,
}

/// Lightweight Kunde row for the operator list view (no JSONB blobs).
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct KundeListRow {
    pub id: Uuid,
    pub tenant: String,
    pub kunden_nr: Option<String>,
    pub kundentyp: String,
    pub haushaltskunde: bool,
    pub organisations_id: Option<String>,
    pub erp_customer_id: Option<String>,
    pub zahlungsziel_tage: i32,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: time::OffsetDateTime,
}

/// The canonical BO4E JSON of an optional gated document — what gets stored.
///
/// Never `serde_json::to_value(..).unwrap_or_default()`: that yields JSON
/// `null`, which PostgreSQL accepts into a `JSONB NOT NULL` column, so a
/// customer would be stored with a literal `null` where the Geschäftspartner
/// belongs and the write would report success.
fn canonical<T>(value: Option<&Bo4e<T>>) -> Result<Option<serde_json::Value>>
where
    T: mako_markt::bo4e::Bo4eTyped + Serialize,
{
    value
        .map(Bo4e::canonical_json)
        .transpose()
        .map_err(Into::into)
}

// ── Kunde CRUD ────────────────────────────────────────────────────────────────

/// Create a Kunde, or update the one already carrying `erp_customer_id`.
///
/// # Errors
///
/// Propagates storage errors.
pub async fn upsert_kunde<'c>(
    pool: impl sqlx::Acquire<'c, Database = sqlx::Postgres>,
    tenant: &str,
    input: &CreateKundeInput,
    limit: u32,
) -> Result<PortalWrite> {
    let mut tx = pool.begin().await?;
    let id = Uuid::new_v4();
    let haushaltskunde = input.haushaltskunde.unwrap_or(input.kundentyp == "B2C");
    // RETURNING id so an ON CONFLICT resolves to the *existing* row's id, not
    // the freshly generated UUID that was never inserted. The WHERE clause
    // matches the partial unique index `kunden_erp_unique`.
    let row = sqlx::query(
        "INSERT INTO kunden
         (id,tenant,kunden_nr,kundentyp,haushaltskunde,geschaeftspartner,
          organisations_id,umsatzsteuer_id,zahlungsziel_tage,sepa_erlaubt,erp_customer_id,
          stromwiederverkaeufer,notizen,
          zustimmung_sonstige_erechnung,edi_zustimmung,edi_extrahierbar,electricity_reseller_evidence)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,COALESCE($12,false),$13,$14,$15,$16,COALESCE($17,'[]'::jsonb))
         ON CONFLICT (tenant, erp_customer_id) WHERE erp_customer_id IS NOT NULL DO UPDATE
           SET kunden_nr             = COALESCE(EXCLUDED.kunden_nr, kunden.kunden_nr),
               kundentyp             = EXCLUDED.kundentyp,
               haushaltskunde        = EXCLUDED.haushaltskunde,
               geschaeftspartner     = COALESCE(EXCLUDED.geschaeftspartner, kunden.geschaeftspartner),
               organisations_id      = COALESCE(EXCLUDED.organisations_id, kunden.organisations_id),
               umsatzsteuer_id       = COALESCE(EXCLUDED.umsatzsteuer_id, kunden.umsatzsteuer_id),
               zahlungsziel_tage     = EXCLUDED.zahlungsziel_tage,
               sepa_erlaubt          = EXCLUDED.sepa_erlaubt,
               stromwiederverkaeufer = COALESCE($12, kunden.stromwiederverkaeufer),
               electricity_reseller_evidence = COALESCE($17, kunden.electricity_reseller_evidence),
               notizen               = COALESCE(EXCLUDED.notizen, kunden.notizen),
               zustimmung_sonstige_erechnung =
                   COALESCE(EXCLUDED.zustimmung_sonstige_erechnung, kunden.zustimmung_sonstige_erechnung),
               edi_zustimmung        = COALESCE(EXCLUDED.edi_zustimmung, kunden.edi_zustimmung),
               edi_extrahierbar      = COALESCE(EXCLUDED.edi_extrahierbar, kunden.edi_extrahierbar),
               updated_at            = now()
         RETURNING id",
    )
    .bind(id)
    .bind(tenant)
    .bind(&input.kunden_nr)
    .bind(&input.kundentyp)
    .bind(haushaltskunde)
    .bind(canonical(input.geschaeftspartner.as_ref())?)
    .bind(&input.organisations_id)
    .bind(&input.umsatzsteuer_id)
    .bind(input.zahlungsziel_tage.unwrap_or(14))
    .bind(input.sepa_erlaubt.unwrap_or(true))
    .bind(&input.erp_customer_id)
    .bind(input.stromwiederverkaeufer)
    .bind(&input.notizen)
    .bind(input.zustimmung_sonstige_erechnung)
    .bind(input.edi_zustimmung)
    .bind(input.edi_extrahierbar)
    .bind(input.electricity_reseller_evidence.as_ref().map(sqlx::types::Json))
    .fetch_one(&mut *tx)
    .await?;
    let actual_id: Uuid = row.try_get("id")?;

    // The primary identity belongs to the same unit of work: a Kunde that
    // exists without the login it was created with is a customer who cannot
    // reach the portal and an operator with no error to act on.
    if let Some(ref sub) = input.oidc_sub {
        let identity = UpsertIdentitaetInput {
            oidc_sub: sub.clone(),
            email: input.email.clone(),
            display_name: None,
            standort_filter: None,
        };
        let outcome =
            upsert_identitaet_tx(&mut tx, actual_id, tenant, &identity, limit, true).await?;
        if !matches!(outcome, PortalWrite::Saved(_)) {
            return Ok(outcome);
        }
    }
    tx.commit().await?;
    Ok(PortalWrite::Saved(actual_id))
}

/// Apply a partial update. `NULL` fields are left untouched.
///
/// # Errors
///
/// Propagates storage errors.
pub async fn update_kunde(
    pool: &PgPool,
    id: Uuid,
    tenant: &str,
    input: &UpdateKundeInput,
) -> Result<bool> {
    let n = sqlx::query(
        "UPDATE kunden SET
         kunden_nr             = COALESCE($3, kunden_nr),
         geschaeftspartner     = COALESCE($4, geschaeftspartner),
         organisations_id      = COALESCE($5, organisations_id),
         umsatzsteuer_id       = COALESCE($6, umsatzsteuer_id),
         zahlungsziel_tage     = COALESCE($7, zahlungsziel_tage),
         sepa_erlaubt          = COALESCE($8, sepa_erlaubt),
         haushaltskunde        = COALESCE($9, haushaltskunde),
         stromwiederverkaeufer = COALESCE($10, stromwiederverkaeufer),
         electricity_reseller_evidence = COALESCE($15, electricity_reseller_evidence),
         notizen               = COALESCE($11, notizen),
         zustimmung_sonstige_erechnung = COALESCE($12, zustimmung_sonstige_erechnung),
         edi_zustimmung        = COALESCE($13, edi_zustimmung),
         edi_extrahierbar      = COALESCE($14, edi_extrahierbar),
         updated_at            = now()
         WHERE id=$1 AND tenant=$2 AND erased_at IS NULL",
    )
    .bind(id)
    .bind(tenant)
    .bind(&input.kunden_nr)
    .bind(canonical(input.geschaeftspartner.as_ref())?)
    .bind(&input.organisations_id)
    .bind(&input.umsatzsteuer_id)
    .bind(input.zahlungsziel_tage)
    .bind(input.sepa_erlaubt)
    .bind(input.haushaltskunde)
    .bind(input.stromwiederverkaeufer)
    .bind(&input.notizen)
    .bind(input.zustimmung_sonstige_erechnung)
    .bind(input.edi_zustimmung)
    .bind(input.edi_extrahierbar)
    .bind(
        input
            .electricity_reseller_evidence
            .as_ref()
            .map(sqlx::types::Json),
    )
    .execute(pool)
    .await?
    .rows_affected();
    Ok(n > 0)
}

/// # Errors
///
/// Propagates storage errors.
pub async fn fetch_kunde(
    pool: impl sqlx::PgExecutor<'_>,
    id: Uuid,
    tenant: &str,
) -> Result<Option<KundeRow>> {
    Ok(
        sqlx::query_as("SELECT * FROM kunden WHERE id=$1 AND tenant=$2")
            .bind(id)
            .bind(tenant)
            .fetch_optional(pool)
            .await?,
    )
}

#[derive(sqlx::FromRow)]
pub struct PortalCustomer {
    #[sqlx(flatten)]
    pub kunde: KundeRow,
    pub identity_id: Uuid,
    pub standort_filter: Option<String>,
    pub active_malo_ids: Vec<String>,
    pub contract_count: i64,
}

/// Read the active login and its allowed sites in one snapshot.
pub async fn fetch_kunde_by_sub(
    pool: &PgPool,
    oidc_sub: &str,
    tenant: &str,
) -> Result<Option<PortalCustomer>> {
    Ok(sqlx::query_as(
        "SELECT k.*, i.id AS identity_id, i.standort_filter,
                (SELECT count(*) FROM versorgungsvertraege v
                 WHERE v.customer_id=k.id AND v.tenant=k.tenant
                   AND (i.standort_filter IS NULL OR v.standort_bezeichnung=i.standort_filter)
                ) AS contract_count,
                ARRAY(SELECT DISTINCT c.malo_id FROM versorgungsvertraege v
                      JOIN vertragskomponenten c ON c.vertrag_id=v.id AND c.tenant=v.tenant
                      WHERE v.customer_id=k.id AND v.tenant=k.tenant
                        AND (i.standort_filter IS NULL OR v.standort_bezeichnung=i.standort_filter)
                        AND c.status IN ('AKTIV','BESTAETIGT') AND c.malo_id IS NOT NULL
                      ORDER BY c.malo_id) AS active_malo_ids
         FROM kunden k
         JOIN kunden_identitaeten i ON i.customer_id=k.id AND i.tenant=k.tenant
         WHERE i.oidc_sub=$1 AND i.tenant=$2 AND i.aktiv",
    )
    .bind(oidc_sub)
    .bind(tenant)
    .fetch_optional(pool)
    .await?)
}

/// One period in which a customer is supplied at a Marktlokation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, sqlx::FromRow)]
pub struct Supply {
    pub vertrag_id: Uuid,
    pub komponente_id: Uuid,
    pub vertrags_nr: String,
    pub sparte: String,
    pub lieferbeginn: time::Date,
    /// The last supplied day; `None` while no end is known.
    pub lieferende: Option<time::Date>,
}

/// A customer's own share of a Marktlokation's history.
#[derive(Debug)]
pub struct Occupancy {
    /// Oldest first.
    pub supplies: Vec<Supply>,
    /// No other customer of the tenant was ever contracted there.
    pub sole_occupant: bool,
}

/// The supply periods of `customer_id` at `malo_id` within the login's sites.
///
/// # Errors
///
/// Propagates storage errors.
pub async fn fetch_occupancy(
    pool: &PgPool,
    tenant: &str,
    customer_id: Uuid,
    malo_id: &str,
    standort_filter: Option<&str>,
) -> Result<Occupancy> {
    let supplies = sqlx::query_as(
        "SELECT v.id AS vertrag_id, c.id AS komponente_id, v.vertrags_nr, c.sparte,
                c.lieferbeginn, c.lieferende
           FROM vertragskomponenten c
           JOIN versorgungsvertraege v ON v.id=c.vertrag_id AND v.tenant=c.tenant
          WHERE c.tenant=$1 AND v.customer_id=$2 AND c.malo_id=$3
            AND ($4::TEXT IS NULL OR v.standort_bezeichnung=$4)
            AND c.status IN ('AKTIV','BESTAETIGT','BEENDET')
          ORDER BY c.lieferbeginn, c.id",
    )
    .bind(tenant)
    .bind(customer_id)
    .bind(malo_id)
    .bind(standort_filter)
    .fetch_all(pool)
    .await?;
    let sole_occupant = sqlx::query_scalar(
        "SELECT NOT EXISTS (
           SELECT 1 FROM vertragskomponenten c
             JOIN versorgungsvertraege v ON v.id=c.vertrag_id AND v.tenant=c.tenant
            WHERE c.tenant=$1 AND v.customer_id<>$2 AND c.malo_id=$3
              AND c.status IN ('AKTIV','BESTAETIGT','BEENDET'))",
    )
    .bind(tenant)
    .bind(customer_id)
    .bind(malo_id)
    .fetch_one(pool)
    .await?;
    Ok(Occupancy {
        supplies,
        sole_occupant,
    })
}

/// List Kunden for the operator view.
///
/// # Errors
///
/// Propagates storage errors.
pub async fn list_kunden(
    pool: &PgPool,
    tenant: &str,
    kundentyp: Option<&str>,
    limit: i64,
) -> Result<Vec<KundeListRow>> {
    Ok(sqlx::query_as::<_, KundeListRow>(
        r"SELECT id, tenant, kunden_nr, kundentyp, haushaltskunde, organisations_id,
                 erp_customer_id, zahlungsziel_tage, created_at
          FROM kunden
          WHERE tenant = $1
            AND ($2::TEXT IS NULL OR kundentyp = $2)
          ORDER BY created_at DESC
          LIMIT $3",
    )
    .bind(tenant)
    .bind(kundentyp)
    .bind(limit)
    .fetch_all(pool)
    .await?)
}

/// One customer the operator's search found.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema, sqlx::FromRow)]
pub struct KundeTreffer {
    /// The Kunde's id.
    pub id: String,
    /// The Kundennummer, if one was assigned.
    pub kunden_nr: Option<String>,
    /// `B2C`, `B2B_SLP`, `B2B_RLM` or `B2B_HV`.
    pub kundentyp: String,
    /// The name a person recognises: „Vorname Nachname" of the BO4E `Person`
    /// or `Geschaeftspartner`, else the Geschäftspartner's `name1`.
    pub name: Option<String>,
    /// How many Lieferstellen (Vertragskomponenten with a MaLo) the Kunde has.
    pub lieferstellen: i64,
}

/// The `LIKE` pattern for „a word of `suchtext` starts with what was typed":
/// lowercased like the column, and `\`, `%` and `_` matched literally, so
/// typing `%` finds a name containing one and never every customer.
fn like_word_prefix(typed: &str) -> String {
    let mut pattern = String::with_capacity(typed.len() + 3);
    pattern.push_str("% ");
    for c in typed.to_lowercase().chars() {
        if matches!(c, '\\' | '%' | '_') {
            pattern.push('\\');
        }
        pattern.push(c);
    }
    pattern.push('%');
    pattern
}

/// Customers with a word of the name or the Kundennummer starting with
/// `typed`, or who hold a Lieferstelle with exactly that MaLo-ID — at most
/// `limit`, by name.
///
/// # Errors
///
/// Propagates storage errors.
pub async fn search_kunden(
    pool: &PgPool,
    tenant: &str,
    typed: &str,
    limit: i64,
) -> Result<Vec<KundeTreffer>> {
    // Two indexed branches — a word of the name or the Kundennummer
    // (`kunden_suche`, trigram) and an exact MaLo (`komp_malo`) — and the
    // Lieferstellen counted for the page only, never for every match.
    Ok(sqlx::query_as::<_, KundeTreffer>(
        r"WITH treffer AS (
            SELECT k.id FROM kunden k
             WHERE k.tenant = $1 AND k.suchtext LIKE $2 ESCAPE '\'
            UNION
            SELECT v.customer_id FROM vertragskomponenten c
              JOIN versorgungsvertraege v ON v.id = c.vertrag_id
             WHERE c.tenant = $1 AND v.tenant = $1 AND c.malo_id = $3
          ),
          seite AS (
            SELECT k.id, k.kunden_nr, k.kundentyp,
                   COALESCE(
                     NULLIF(TRIM(CONCAT_WS(' ',
                       COALESCE(k.person->>'vorname', k.geschaeftspartner->>'vorname'),
                       COALESCE(k.person->>'nachname', k.geschaeftspartner->>'nachname'))), ''),
                     k.geschaeftspartner->>'name1') AS name
              FROM kunden k JOIN treffer t ON t.id = k.id
             WHERE k.tenant = $1
             ORDER BY name NULLS LAST, k.kunden_nr, k.id
             LIMIT $4
          )
          SELECT s.id::TEXT AS id, s.kunden_nr, s.kundentyp, s.name,
                 (SELECT COUNT(*) FROM versorgungsvertraege v
                    JOIN vertragskomponenten c ON c.vertrag_id = v.id
                   WHERE v.customer_id = s.id AND v.tenant = $1 AND c.malo_id IS NOT NULL)
                   AS lieferstellen
            FROM seite s
           ORDER BY s.name NULLS LAST, s.kunden_nr, s.id",
    )
    .bind(tenant)
    .bind(like_word_prefix(typed))
    .bind(typed)
    .bind(limit)
    .fetch_all(pool)
    .await?)
}

/// A customer as an operator sees one: who it is and where it is supplied —
/// no payment data, no portal identities, no JSON blobs.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct KundeView {
    /// The Kunde's id.
    pub id: String,
    /// The Kundennummer, if one was assigned.
    pub kunden_nr: Option<String>,
    /// `B2C`, `B2B_SLP`, `B2B_RLM` or `B2B_HV`.
    pub kundentyp: String,
    /// § 3 Nr. 57 EnWG Haushaltskunde — it decides the customer's Fristen.
    pub haushaltskunde: bool,
    /// „Vorname Nachname" of the BO4E `Person` or `Geschaeftspartner`, else its `name1`.
    pub name: Option<String>,
    /// Lieferstellen — Vertragskomponenten with a MaLo — newest first, at most
    /// [`LIEFERSTELLEN_SEITE`].
    pub lieferstellen: Vec<Lieferstelle>,
    /// How many Lieferstellen the customer has, however many are listed.
    pub lieferstellen_gesamt: i64,
}

/// The most Lieferstellen one customer view lists — the page a caller can
/// look up in one further call (processd takes 200 MaLos at a time).
pub const LIEFERSTELLEN_SEITE: i64 = 200;

#[derive(sqlx::FromRow)]
struct LieferstelleRow {
    #[sqlx(flatten)]
    stelle: Lieferstelle,
    gesamt: i64,
}

/// One Lieferstelle of a customer and the state of its supply.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema, sqlx::FromRow)]
pub struct Lieferstelle {
    /// The Marktlokation.
    pub malo_id: String,
    /// `STROM`, `GAS`, …
    pub sparte: String,
    /// The Versorgungsvertrag's number.
    pub vertrags_nr: String,
    /// The contract's Standort, as the customer named it.
    pub standort: Option<String>,
    /// First day of supply.
    #[schemars(extend("format" = "date"))]
    pub lieferbeginn: String,
    /// Last day of supply, when one is set.
    #[schemars(extend("format" = "date"))]
    pub lieferende: Option<String>,
    /// The Vertragskomponente's state: `ANGELEGT`, `ANGEMELDET`, `BESTAETIGT`,
    /// `AKTIV`, `BEENDET`, `ABGELEHNT` or `STORNIERT`.
    pub status: String,
}

/// The operator's view of one customer, or `None` when the tenant has no such
/// Kunde. Both reads fail as errors: a failed Lieferstellen read is never „no
/// Lieferstellen".
///
/// # Errors
///
/// Propagates storage errors.
pub async fn fetch_kunde_view(pool: &PgPool, id: Uuid, tenant: &str) -> Result<Option<KundeView>> {
    let Some(row) = sqlx::query(
        r"SELECT id::TEXT AS id, kunden_nr, kundentyp, haushaltskunde,
                 COALESCE(
                   NULLIF(TRIM(CONCAT_WS(' ',
                     COALESCE(person->>'vorname', geschaeftspartner->>'vorname'),
                     COALESCE(person->>'nachname', geschaeftspartner->>'nachname'))), ''),
                   geschaeftspartner->>'name1') AS name
          FROM kunden WHERE id = $1 AND tenant = $2",
    )
    .bind(id)
    .bind(tenant)
    .fetch_optional(pool)
    .await?
    else {
        return Ok(None);
    };
    let rows = sqlx::query_as::<_, LieferstelleRow>(
        r"SELECT c.malo_id, c.sparte, v.vertrags_nr, v.standort_bezeichnung AS standort,
                 c.lieferbeginn::TEXT AS lieferbeginn, c.lieferende::TEXT AS lieferende,
                 c.status, COUNT(*) OVER () AS gesamt
          FROM vertragskomponenten c
          JOIN versorgungsvertraege v ON v.id = c.vertrag_id
          WHERE v.customer_id = $1 AND v.tenant = $2 AND c.malo_id IS NOT NULL
          ORDER BY c.lieferbeginn DESC, c.malo_id
          LIMIT $3",
    )
    .bind(id)
    .bind(tenant)
    .bind(LIEFERSTELLEN_SEITE)
    .fetch_all(pool)
    .await?;
    let lieferstellen_gesamt = rows.first().map_or(0, |r| r.gesamt);
    let lieferstellen = rows.into_iter().map(|r| r.stelle).collect();
    Ok(Some(KundeView {
        id: row.try_get("id")?,
        kunden_nr: row.try_get("kunden_nr")?,
        kundentyp: row.try_get("kundentyp")?,
        haushaltskunde: row.try_get("haushaltskunde")?,
        name: row.try_get("name")?,
        lieferstellen,
        lieferstellen_gesamt,
    }))
}

// ── Person / Zahlungsinformation sub-objects ─────────────────────────────────

/// Store a canonical BO4E `Person` for a Kunde. `false` for an unknown or erased Kunde.
///
/// # Errors
///
/// Propagates storage errors.
pub async fn upsert_person(
    pool: &PgPool,
    customer_id: Uuid,
    tenant: &str,
    person: serde_json::Value,
) -> Result<bool> {
    let n = sqlx::query("UPDATE kunden SET person=$3, updated_at=now() WHERE id=$1 AND tenant=$2 AND erased_at IS NULL")
        .bind(customer_id)
        .bind(tenant)
        .bind(&person)
        .execute(pool)
        .await?
        .rows_affected();
    Ok(n > 0)
}

/// # Errors
///
/// Propagates storage errors.
pub async fn fetch_person(
    pool: &PgPool,
    customer_id: Uuid,
    tenant: &str,
) -> Result<Option<serde_json::Value>> {
    Ok(sqlx::query_scalar::<_, Option<serde_json::Value>>(
        "SELECT person FROM kunden WHERE id=$1 AND tenant=$2",
    )
    .bind(customer_id)
    .bind(tenant)
    .fetch_optional(pool)
    .await?
    .flatten())
}

/// Store a canonical BO4E `Zahlungsinformation`. `false` for an unknown or erased Kunde.
///
/// # Errors
///
/// Propagates storage errors.
pub async fn upsert_zahlungsinformation(
    pool: &PgPool,
    customer_id: Uuid,
    tenant: &str,
    zahlungsinformation: &serde_json::Value,
) -> Result<bool> {
    let n = sqlx::query(
        "UPDATE kunden SET zahlungsinformation=$3, updated_at=now() WHERE id=$1 AND tenant=$2 AND erased_at IS NULL",
    )
    .bind(customer_id)
    .bind(tenant)
    .bind(zahlungsinformation)
    .execute(pool)
    .await?
    .rows_affected();
    Ok(n > 0)
}

/// # Errors
///
/// Propagates storage errors.
pub async fn fetch_zahlungsinformation(
    pool: &PgPool,
    customer_id: Uuid,
    tenant: &str,
) -> Result<Option<serde_json::Value>> {
    Ok(sqlx::query_scalar::<_, Option<serde_json::Value>>(
        "SELECT zahlungsinformation FROM kunden WHERE id=$1 AND tenant=$2",
    )
    .bind(customer_id)
    .bind(tenant)
    .fetch_optional(pool)
    .await?
    .flatten())
}

// ── Portal identities ─────────────────────────────────────────────────────────

/// Outcome of an atomic customer or portal identity write.
#[derive(Debug, PartialEq, Eq)]
pub enum PortalWrite {
    Saved(Uuid),
    CustomerNotFound,
    InvalidSubject,
    SubjectTaken,
    LimitReached,
}

/// A subject belongs to exactly one customer within its tenant.
pub async fn upsert_identitaet(
    pool: &PgPool,
    customer_id: Uuid,
    tenant: &str,
    input: &UpsertIdentitaetInput,
    limit: u32,
) -> Result<PortalWrite> {
    let mut tx = pool.begin().await?;
    // Serialize the seat count with all other additions and erasure for this customer.
    if sqlx::query_scalar::<_, Uuid>(
        "SELECT id FROM kunden WHERE tenant=$1 AND id=$2 AND erased_at IS NULL FOR UPDATE",
    )
    .bind(tenant)
    .bind(customer_id)
    .fetch_optional(&mut *tx)
    .await?
    .is_none()
    {
        return Ok(PortalWrite::CustomerNotFound);
    }
    let outcome = upsert_identitaet_tx(&mut tx, customer_id, tenant, input, limit, false).await?;
    tx.commit().await?;
    Ok(outcome)
}

async fn upsert_identitaet_tx(
    conn: &mut sqlx::PgConnection,
    customer_id: Uuid,
    tenant: &str,
    input: &UpsertIdentitaetInput,
    limit: u32,
    primary: bool,
) -> Result<PortalWrite> {
    if input.oidc_sub.trim().is_empty() {
        return Ok(PortalWrite::InvalidSubject);
    }
    let others: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM kunden_identitaeten
         WHERE customer_id = $1 AND tenant = $2 AND aktiv AND oidc_sub <> $3",
    )
    .bind(customer_id)
    .bind(tenant)
    .bind(&input.oidc_sub)
    .fetch_one(&mut *conn)
    .await?;
    if others >= i64::from(limit) {
        return Ok(PortalWrite::LimitReached);
    }
    let id = Uuid::new_v4();
    let row = sqlx::query(
        "INSERT INTO kunden_identitaeten
         (id, customer_id, tenant, oidc_sub, email, display_name, standort_filter)
         VALUES ($1,$2,$3,$4,$5,$6,$7)
         ON CONFLICT (tenant, oidc_sub) DO UPDATE
           SET email           = COALESCE(EXCLUDED.email, kunden_identitaeten.email),
               display_name    = COALESCE(EXCLUDED.display_name, kunden_identitaeten.display_name),
               standort_filter = CASE WHEN $8 THEN kunden_identitaeten.standort_filter ELSE EXCLUDED.standort_filter END,
               aktiv           = true,
               updated_at      = now()
         WHERE kunden_identitaeten.customer_id = EXCLUDED.customer_id
         RETURNING id",
    )
    .bind(id)
    .bind(customer_id)
    .bind(tenant)
    .bind(&input.oidc_sub)
    .bind(&input.email)
    .bind(&input.display_name)
    .bind(&input.standort_filter)
    .bind(primary)
    .fetch_optional(&mut *conn)
    .await?;
    match row {
        Some(row) => Ok(PortalWrite::Saved(row.try_get("id")?)),
        None => Ok(PortalWrite::SubjectTaken),
    }
}

/// # Errors
///
/// Propagates storage errors.
pub async fn list_identitaeten(
    pool: &PgPool,
    customer_id: Uuid,
    tenant: &str,
) -> Result<Vec<KundenIdentitaetRow>> {
    Ok(sqlx::query_as(
        "SELECT * FROM kunden_identitaeten
         WHERE customer_id=$1 AND tenant=$2 AND aktiv=true ORDER BY created_at",
    )
    .bind(customer_id)
    .bind(tenant)
    .fetch_all(pool)
    .await?)
}

/// Resolve an OIDC sub to its identity row (standort scope).
///
/// # Errors
///
/// Propagates storage errors.
pub async fn fetch_identitaet_by_sub(
    pool: &PgPool,
    oidc_sub: &str,
    tenant: &str,
) -> Result<Option<KundenIdentitaetRow>> {
    Ok(sqlx::query_as(
        "SELECT * FROM kunden_identitaeten WHERE oidc_sub=$1 AND tenant=$2 AND aktiv=true",
    )
    .bind(oidc_sub)
    .bind(tenant)
    .fetch_optional(pool)
    .await?)
}

/// Deactivate a portal identity by OIDC sub. `false` when none was active.
///
/// # Errors
///
/// Propagates storage errors.
pub async fn deactivate_identitaet_by_sub(
    pool: &PgPool,
    customer_id: Uuid,
    tenant: &str,
    oidc_sub: &str,
) -> Result<bool> {
    let n = sqlx::query(
        "UPDATE kunden_identitaeten
         SET aktiv = false, updated_at = now()
         WHERE customer_id = $1 AND tenant = $2 AND oidc_sub = $3 AND aktiv = true",
    )
    .bind(customer_id)
    .bind(tenant)
    .bind(oidc_sub)
    .execute(pool)
    .await?
    .rows_affected();
    Ok(n > 0)
}

/// Stamp `letzter_login` after a successful portal authorization.
///
/// # Errors
///
/// Propagates storage errors.
pub async fn update_letzter_login(pool: &PgPool, identity_id: Uuid, tenant: &str) -> Result<()> {
    sqlx::query(
        "UPDATE kunden_identitaeten SET letzter_login = now(), updated_at = now()
         WHERE id = $1 AND tenant = $2 AND aktiv = true",
    )
    .bind(identity_id)
    .bind(tenant)
    .execute(pool)
    .await?;
    Ok(())
}

// ── GGV-Betreiber (§ 42b EnWG) ────────────────────────────────────────────────

/// Point `(tenant, ggv_id)` at the Kunde who operates the community.
///
/// `false` when the Kunde does not exist for this tenant — checked explicitly
/// rather than left to the foreign key, so the handler can answer 404 with the
/// actual problem instead of relaying a constraint violation as a 500.
///
/// # Errors
///
/// Propagates storage errors.
pub async fn upsert_ggv_betreiber(
    pool: &PgPool,
    tenant: &str,
    ggv_id: &str,
    customer_id: Uuid,
) -> Result<bool> {
    let result = sqlx::query(
        "INSERT INTO ggv_betreiber (tenant, ggv_id, customer_id)
         SELECT tenant, $2, id FROM kunden WHERE tenant=$1 AND id=$3 AND erased_at IS NULL
         FOR UPDATE
         ON CONFLICT (tenant, ggv_id) DO UPDATE
           SET customer_id = EXCLUDED.customer_id, updated_at = now()",
    )
    .bind(tenant)
    .bind(ggv_id)
    .bind(customer_id)
    .execute(pool)
    .await?;
    Ok(result.rows_affected() == 1)
}

// ── Rechnungsempfänger (BG-7 buyer) ───────────────────────────────────────────

/// The BG-7 BUYER terms an EN 16931 invoice needs.
///
/// `billingd` bills a MaLo and has no customer master of its own, so without
/// this it synthesises a buyer from the MaLo-ID alone — which costs four fatal
/// XRechnung findings (BR-DE-8 city, BR-DE-9 post code, BR-DE-15 buyer
/// reference, PEPPOL-EN16931-R010 electronic address). The Kunde behind the
/// contract carries the real terms; this is the projection of it that billing
/// is allowed to see.
///
/// Deliberately *not* the whole [`KundeRow`]: an invoice needs a name, a postal
/// address and a VAT-ID, and nothing about payment details or portal identities.
#[derive(Debug, Clone, Serialize)]
pub struct RechnungsempfaengerRow {
    /// BT-44 buyer name.
    pub name: Option<String>,
    /// BT-50 address line (Straße + Hausnummer).
    pub line1: Option<String>,
    /// BT-53 post code.
    pub post_code: Option<String>,
    /// BT-52 city.
    pub city: Option<String>,
    /// BT-55 country code; BO4E `landescode`, defaulted to `DE` by the caller.
    pub country: Option<String>,
    /// BT-48 buyer VAT identifier — B2B only, `NULL` for a household.
    pub vat_id: Option<String>,
    /// § 13b Abs. 2 Nr. 5 lit. b UStG — the buyer is a Stromwiederverkäufer;
    /// Billing checks both parties’ dated evidence before applying reverse charge.
    pub stromwiederverkaeufer: bool,
    pub electricity_reseller_evidence:
        sqlx::types::Json<Vec<mako_markt::domain::ElectricityResellerEvidence>>,
    /// The customer's e-mail — the bevorzugter `E_MAIL` Kontaktweg, else the
    /// first. No EN 16931 BT carries it; it is here because the party an
    /// invoice is addressed to is the party it is sent to, and resolving those
    /// separately lets a document reach somebody else.
    pub email: Option<String>,
    /// Whether the Rechnungsempfänger is a Unternehmer receiving for his
    /// Unternehmen (§ 14 Abs. 2 Satz 2 Nr. 1 UStG), from **this party's**
    /// `kundentyp`: `B2C` is not, every `B2B_*` segment is. The contract's own
    /// `kundentyp` describes the supply, and a Rechnungsempfänger who is not
    /// the contract's customer would be classified by the wrong party.
    pub unternehmer: bool,
    /// See [`CreateKundeInput::zustimmung_sonstige_erechnung`]; `None` = not
    /// recorded.
    pub zustimmung_sonstige_erechnung: Option<bool>,
    /// See [`CreateKundeInput::edi_zustimmung`]; `None` = not recorded.
    pub edi_zustimmung: Option<bool>,
    /// See [`CreateKundeInput::edi_extrahierbar`]; `None` = not recorded.
    pub edi_extrahierbar: Option<bool>,
}

/// The `kunden` columns the projection carries beside the BO4E document.
#[derive(Debug, Clone, sqlx::FromRow)]
struct BuyerCols {
    geschaeftspartner: Option<serde_json::Value>,
    umsatzsteuer_id: Option<String>,
    stromwiederverkaeufer: bool,
    electricity_reseller_evidence:
        sqlx::types::Json<Vec<mako_markt::domain::ElectricityResellerEvidence>>,
    kundentyp: String,
    zustimmung_sonstige_erechnung: Option<bool>,
    edi_zustimmung: Option<bool>,
    edi_extrahierbar: Option<bool>,
}

/// The `SELECT` list every projection reads `kunden ku` through.
const BUYER_COLS: &str = "ku.geschaeftspartner, ku.umsatzsteuer_id, ku.stromwiederverkaeufer, ku.electricity_reseller_evidence, \
     ku.kundentyp, ku.zustimmung_sonstige_erechnung, ku.edi_zustimmung, ku.edi_extrahierbar";

/// Whether a `kundentyp` is a Unternehmer segment. The `kunden` CHECK admits
/// `B2C` and three `B2B_*` values, so every stored row has an answer.
fn unternehmer_aus_kundentyp(kundentyp: &str) -> bool {
    kundentyp != "B2C"
}

/// Read the BG-7 terms out of a BO4E `Geschaeftspartner`.
///
/// Typed, not key-probed: the column is JSONB and BO4E-shaped, so it is read
/// through `rubo4e` and the reader cannot drift from the schema. BO4E models an
/// organisation and a natural person in one object — `organisationsname` for
/// the first, `vorname`/`nachname` for the second, and no `name1` at all.
///
/// A payload that does not deserialise yields empty terms rather than an error:
/// the column is operator-populated and nullable, and a malformed one must not
/// fail the contract lookup § 40 Abs. 1 EnWG needs — the invoice then carries
/// the synthesised buyer and says so.
fn buyer_from_geschaeftspartner(cols: BuyerCols) -> RechnungsempfaengerRow {
    use rubo4e::current::Geschaeftspartner;

    let BuyerCols {
        geschaeftspartner: gp,
        umsatzsteuer_id: vat_id,
        stromwiederverkaeufer,
        electricity_reseller_evidence,
        kundentyp,
        zustimmung_sonstige_erechnung,
        edi_zustimmung,
        edi_extrahierbar,
    } = cols;
    let unternehmer = unternehmer_aus_kundentyp(&kundentyp);

    // Fully typed, including the contact methods.
    //
    // `Kontaktweg.kontaktwert` is a `String` per the schema, so the whole
    // `Geschaeftspartner` — name, address, VAT-ID and contact methods — reads as
    // one typed object and the e-mail comes off it directly.
    let Some(gp) = gp.and_then(|v| serde_json::from_value::<Geschaeftspartner>(v).ok()) else {
        return RechnungsempfaengerRow {
            name: None,
            line1: None,
            post_code: None,
            city: None,
            country: None,
            vat_id,
            stromwiederverkaeufer,
            electricity_reseller_evidence,
            email: None,
            unternehmer,
            zustimmung_sonstige_erechnung,
            edi_zustimmung,
            edi_extrahierbar,
        };
    };
    let email = email_from_kontaktwege(gp.kontaktwege.as_deref());

    // Organisation or natural person — BO4E models both in one object.
    let person = |gp: &Geschaeftspartner| match (gp.vorname.as_deref(), gp.nachname.as_deref()) {
        (Some(v), Some(n)) => Some(format!("{v} {n}")),
        (None, Some(n)) => Some(n.to_owned()),
        (Some(v), None) => Some(v.to_owned()),
        (None, None) => None,
    };
    let name = gp
        .organisationsname
        .clone()
        .filter(|n| !n.trim().is_empty())
        .or_else(|| person(&gp));

    let adresse = gp.adresse.as_ref();
    let line1 = match (
        adresse.and_then(|a| a.strasse.clone()),
        adresse.and_then(|a| a.hausnummer.clone()),
    ) {
        (Some(st), Some(nr)) => Some(format!("{st} {nr}")),
        (Some(st), None) => Some(st),
        (None, nr) => nr,
    };

    RechnungsempfaengerRow {
        name,
        line1,
        post_code: adresse.and_then(|a| a.postleitzahl.clone()),
        city: adresse.and_then(|a| a.ort.clone()),
        country: adresse.and_then(|a| a.landescode.map(|c| c.to_string())),
        vat_id: vat_id.or_else(|| gp.umsatzsteuer_id.clone()),
        stromwiederverkaeufer,
        electricity_reseller_evidence,
        email,
        unternehmer,
        zustimmung_sonstige_erechnung,
        edi_zustimmung,
        edi_extrahierbar,
    }
}

/// The customer's e-mail out of a BO4E `kontaktwege` list: the bevorzugter
/// `E_MAIL` entry, else the first `E_MAIL`.
///
/// `kontaktwert` is a `String`, so the whole read is typed.
pub(crate) fn email_from_kontaktwege(
    kontaktwege: Option<&[rubo4e::current::Kontaktweg]>,
) -> Option<String> {
    use rubo4e::current::Kontaktart;

    let entries = kontaktwege?;
    let is_mail = |k: &&rubo4e::current::Kontaktweg| k.kontaktart == Some(Kontaktart::EMail);
    let value = |k: &rubo4e::current::Kontaktweg| {
        k.kontaktwert
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    entries
        .iter()
        .find(|k| is_mail(k) && k.ist_bevorzugter_kontaktweg == Some(true))
        .and_then(value)
        .or_else(|| entries.iter().find(is_mail).and_then(value))
}

/// Project the buyer from the customer on the selected supply contract.
#[must_use]
pub fn rechnungsempfaenger_of(k: super::KundeRow) -> RechnungsempfaengerRow {
    buyer_from_geschaeftspartner(BuyerCols {
        geschaeftspartner: k.geschaeftspartner,
        umsatzsteuer_id: k.umsatzsteuer_id,
        stromwiederverkaeufer: k.stromwiederverkaeufer,
        electricity_reseller_evidence: k.electricity_reseller_evidence.clone(),
        kundentyp: k.kundentyp,
        zustimmung_sonstige_erechnung: k.zustimmung_sonstige_erechnung,
        edi_zustimmung: k.edi_zustimmung,
        edi_extrahierbar: k.edi_extrahierbar,
    })
}

/// The BG-7 buyer behind `malo_id`, or `None` when no contract/Kunde is on file.
///
/// # Errors
///
/// Propagates storage errors.
pub async fn fetch_rechnungsempfaenger_by_malo(
    pool: &PgPool,
    malo_id: &str,
    tenant: &str,
) -> Result<Option<RechnungsempfaengerRow>> {
    // The same predicate the price feed uses. See
    // [`crate::pg::vertraege::KOMPONENTE_BILLABLE`]: a period that can be billed
    // has a party it is billed to, so the two questions must be answered off one
    // status list. Two lists put a priced period and no Leistungsempfänger on
    // the same invoice.
    let row: Option<BuyerCols> = sqlx::query_as(mako_service::sql::dynamic(format!(
        "SELECT {BUYER_COLS}
           FROM versorgungsvertraege v
           JOIN vertragskomponenten k ON k.vertrag_id = v.id
           JOIN kunden ku            ON ku.id = v.customer_id
          WHERE k.malo_id=$1 AND v.tenant=$2
            AND v.status IN {vertrag}
            AND k.status IN {komponente}
          ORDER BY v.vertragsbeginn DESC LIMIT 1",
        vertrag = super::vertraege::VERTRAG_BILLABLE,
        komponente = super::vertraege::KOMPONENTE_BILLABLE,
    )))
    .bind(malo_id)
    .bind(tenant)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(buyer_from_geschaeftspartner))
}

/// The BG-7 buyer behind a Rahmenvertrag — the holder a Sammelrechnung bills.
///
/// A Sammelrechnung bundles many supply sites onto one document addressed to the
/// **framework-contract holder**, not to any one site's customer, so the
/// per-MaLo projection would name the wrong party.
///
/// # Errors
///
/// Propagates storage errors.
pub async fn fetch_rechnungsempfaenger_by_rahmenvertrag(
    pool: &PgPool,
    rahmenvertrag_id: Uuid,
    tenant: &str,
) -> Result<Option<RechnungsempfaengerRow>> {
    let row: Option<BuyerCols> = sqlx::query_as(mako_service::sql::dynamic(format!(
        "SELECT {BUYER_COLS}
           FROM rahmenvertraege r
           JOIN kunden ku ON ku.id = r.customer_id
          WHERE r.id=$1 AND r.tenant=$2",
    )))
    .bind(rahmenvertrag_id)
    .bind(tenant)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(buyer_from_geschaeftspartner))
}

/// The BG-7 buyer behind a GGV — the § 42b operator the bundled Sammelrechnung
/// bills.
///
/// Same projection as the Rahmenvertrag holder: the per-Teilnehmer documents
/// resolve their buyers per MaLo, but the bundle addresses the community's
/// operator, who is a Kunde here and nowhere else.
///
/// # Errors
///
/// Propagates storage errors.
pub async fn fetch_rechnungsempfaenger_by_ggv(
    pool: &PgPool,
    ggv_id: &str,
    tenant: &str,
) -> Result<Option<RechnungsempfaengerRow>> {
    let row: Option<BuyerCols> = sqlx::query_as(mako_service::sql::dynamic(format!(
        "SELECT {BUYER_COLS}
           FROM ggv_betreiber g
           JOIN kunden ku ON ku.id = g.customer_id
          WHERE g.ggv_id=$1 AND g.tenant=$2",
    )))
    .bind(ggv_id)
    .bind(tenant)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(buyer_from_geschaeftspartner))
}

#[cfg(test)]
mod buyer_tests {

    #[test]
    fn typed_wildcards_match_literally() {
        assert_eq!(super::like_word_prefix("Muster"), "% muster%");
        assert_eq!(super::like_word_prefix("%"), "% \\%%");
        assert_eq!(super::like_word_prefix("a_b\\c"), "% a\\_b\\\\c%");
    }

    use super::{BuyerCols, buyer_from_geschaeftspartner, email_from_kontaktwege};

    fn cols(gp: serde_json::Value, stromwiederverkaeufer: bool) -> BuyerCols {
        BuyerCols {
            geschaeftspartner: Some(gp),
            umsatzsteuer_id: None,
            stromwiederverkaeufer,
            electricity_reseller_evidence: sqlx::types::Json(Vec::new()),
            kundentyp: "B2C".to_owned(),
            zustimmung_sonstige_erechnung: None,
            edi_zustimmung: None,
            edi_extrahierbar: None,
        }
    }

    /// The projection reads BO4E's own field names. A reader probing for a key
    /// BO4E does not define leaves BT-44 empty on every invoice addressed to a
    /// correctly-formed `Geschaeftspartner`.
    #[test]
    fn an_organisation_is_named_by_its_bo4e_field() {
        let gp = serde_json::json!({
            "_typ": "GESCHAEFTSPARTNER",
            "organisationsname": "Stadtwerke Musterstadt GmbH",
            "adresse": {
                "strasse": "Musterstraße",
                "hausnummer": "1",
                "postleitzahl": "12345",
                "ort": "Musterstadt",
                "landescode": "DE"
            },
            "umsatzsteuerId": "DE123456789"
        });
        let b = buyer_from_geschaeftspartner(cols(gp, false));
        assert_eq!(b.name.as_deref(), Some("Stadtwerke Musterstadt GmbH"));
        assert_eq!(b.line1.as_deref(), Some("Musterstraße 1"));
        assert_eq!(b.post_code.as_deref(), Some("12345"));
        assert_eq!(b.city.as_deref(), Some("Musterstadt"));
        assert_eq!(b.country.as_deref(), Some("DE"));
        assert_eq!(b.vat_id.as_deref(), Some("DE123456789"));
    }

    /// A natural person is named by `vorname`/`nachname`, which is how BO4E
    /// models the other half of one object.
    #[test]
    fn a_household_customer_is_named_by_their_person_fields() {
        let gp = serde_json::json!({
            "_typ": "GESCHAEFTSPARTNER",
            "vorname": "Erika",
            "nachname": "Mustermann"
        });
        let b = buyer_from_geschaeftspartner(cols(gp, false));
        assert_eq!(b.name.as_deref(), Some("Erika Mustermann"));
    }

    /// A contact method must not cost the buyer their name: `rubo4e` types
    /// `kontaktwert` as a `Decimal`, so an object carrying an e-mail address
    /// fails to deserialise whole unless the array is lifted out first.
    #[test]
    fn an_email_contact_does_not_break_the_typed_read() {
        let gp = serde_json::json!({
            "_typ": "GESCHAEFTSPARTNER",
            "organisationsname": "Beispiel AG",
            "kontaktwege": [
                { "_typ": "KONTAKTWEG", "kontaktart": "TELEFON", "kontaktwert": "+49 30 123456" },
                { "_typ": "KONTAKTWEG", "kontaktart": "E_MAIL",
                  "kontaktwert": "rechnung@beispiel.test",
                  "istBevorzugterKontaktweg": true }
            ]
        });
        let b = buyer_from_geschaeftspartner(cols(gp, false));
        assert_eq!(b.name.as_deref(), Some("Beispiel AG"));
        assert_eq!(b.email.as_deref(), Some("rechnung@beispiel.test"));
    }

    /// The bevorzugter address wins; otherwise the first e-mail does.
    ///
    /// Built from the typed `Kontaktweg`.
    #[test]
    fn the_preferred_email_is_the_one_documents_go_to() {
        use rubo4e::current::{Kontaktart, Kontaktweg};

        let way = |art: Kontaktart, wert: &str, bevorzugt: Option<bool>| Kontaktweg {
            kontaktart: Some(art),
            kontaktwert: Some(wert.to_owned()),
            ist_bevorzugter_kontaktweg: bevorzugt,
            ..Default::default()
        };

        let ways = [
            way(Kontaktart::EMail, "info@beispiel.test", None),
            way(Kontaktart::EMail, "buchhaltung@beispiel.test", Some(true)),
        ];
        assert_eq!(
            email_from_kontaktwege(Some(&ways)).as_deref(),
            Some("buchhaltung@beispiel.test")
        );

        let unranked = [
            way(Kontaktart::Telefon, "+49 30 1", None),
            way(Kontaktart::EMail, "info@beispiel.test", None),
        ];
        assert_eq!(
            email_from_kontaktwege(Some(&unranked)).as_deref(),
            Some("info@beispiel.test")
        );
        assert_eq!(email_from_kontaktwege(None), None);
    }

    /// A payload that does not deserialise yields empty terms, never an error:
    /// the contract lookup § 40 Abs. 1 EnWG needs must not fail because the
    /// master data is half-filled.
    #[test]
    fn an_unusable_payload_yields_empty_terms() {
        let b = buyer_from_geschaeftspartner(cols(serde_json::json!(42), true));
        assert!(b.name.is_none() && b.line1.is_none());
        assert!(b.stromwiederverkaeufer, "the columns still travel");
    }
}
