//! PostgreSQL storage: [`PgNeLoRepository`].

use mako_markt::{
    domain::Sparte,
    error::MdmError,
    repository::{NeLoRecord, PageResult},
};
use sqlx::{PgPool, Row, postgres::PgRow};
use std::str::FromStr as _;

/// The most rows one page carries.
const MAX_PAGE: u32 = 500;

/// A Marktlokation of the NB's grid that no Netzlokation is assigned to.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, utoipa::ToSchema)]
pub struct MaloOhneNelo {
    pub malo_id: String,
    /// The NB-internal grid area of the Marktlokation, when recorded.
    pub netzgebiet: Option<String>,
}

/// PostgreSQL-backed NeLo repository.
///
/// One row per `(nelo_id, tenant)`.
/// Writes use optimistic concurrency via `if_match` (ETag version).
#[derive(Clone, Debug)]
pub struct PgNeLoRepository {
    pool: PgPool,
}

impl PgNeLoRepository {
    #[must_use]
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

fn map_row(row: &PgRow) -> Result<NeLoRecord, sqlx::Error> {
    let sparte_str: String = row.try_get("sparte")?;
    let sparte = Sparte::from_str(&sparte_str).map_err(|e| sqlx::Error::ColumnDecode {
        index: "sparte".into(),
        source: Box::new(std::io::Error::other(e)),
    })?;
    Ok(NeLoRecord {
        nelo_id: row.try_get("nelo_id")?,
        tenant: row.try_get("tenant")?,
        name: row.try_get("name")?,
        sparte,
        netzebene: row.try_get("netzebene")?,
        nb_mp_id: row.try_get("nb_mp_id")?,
        steuerkanal: row.try_get("steuerkanal").unwrap_or(None),
        eigenschaft_msb_lokation: row.try_get("eigenschaft_msb_lokation").unwrap_or(None),
        grundzustaendiger_msb_codenr: row.try_get("grundzustaendiger_msb_codenr").unwrap_or(None),
        data: row.try_get("data")?,
        version: row.try_get("version")?,
        updated_at: row.try_get("updated_at")?,
    })
}

impl PgNeLoRepository {
    /// Insert or update a NeLo record.
    ///
    /// `if_match` = `None` for unconditional upsert (first write).
    /// Returns the new version number.
    pub async fn upsert(&self, rec: NeLoRecord, if_match: Option<i64>) -> Result<i64, MdmError> {
        // The typed columns come from the record, which the handler derived
        // from the validated `Netzlokation` — one derivation, so a column
        // cannot disagree with the document it shadows.
        let steuerkanal = rec.steuerkanal;
        let eigenschaft_msb = rec.eigenschaft_msb_lokation.clone();
        let grundzustaendiger_msb = rec.grundzustaendiger_msb_codenr.clone();

        let rows_affected: u64 = if let Some(expected) = if_match {
            // Conditional update — only succeeds when version matches.
            sqlx::query(
                r"UPDATE nelo
                   SET name                       = $3,
                       sparte                     = $4,
                       netzebene                  = $5,
                       nb_mp_id                   = $6,
                       steuerkanal                = $7,
                       eigenschaft_msb_lokation   = $8,
                       grundzustaendiger_msb_codenr = $9,
                       data                       = $10,
                       version                    = version + 1,
                       updated_at                 = now()
                   WHERE nelo_id = $1 AND tenant = $2 AND version = $11",
            )
            .bind(&rec.nelo_id)
            .bind(&rec.tenant)
            .bind(&rec.name)
            .bind(rec.sparte.to_string())
            .bind(&rec.netzebene)
            .bind(&rec.nb_mp_id)
            .bind(steuerkanal)
            .bind(&eigenschaft_msb)
            .bind(&grundzustaendiger_msb)
            .bind(&rec.data)
            .bind(expected)
            .execute(&self.pool)
            .await
            .map_err(|e| MdmError::Internal(e.to_string()))?
            .rows_affected()
        } else {
            // Blind upsert — insert or update unconditionally.
            sqlx::query(
                r"INSERT INTO nelo
                   (nelo_id, tenant, name, sparte, netzebene, nb_mp_id,
                    steuerkanal, eigenschaft_msb_lokation, grundzustaendiger_msb_codenr,
                    data, version, updated_at)
                   VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, 1, now())
                   ON CONFLICT (nelo_id, tenant) DO UPDATE
                   SET name                         = EXCLUDED.name,
                       sparte                       = EXCLUDED.sparte,
                       netzebene                    = EXCLUDED.netzebene,
                       nb_mp_id                     = EXCLUDED.nb_mp_id,
                       steuerkanal                  = EXCLUDED.steuerkanal,
                       eigenschaft_msb_lokation     = EXCLUDED.eigenschaft_msb_lokation,
                       grundzustaendiger_msb_codenr = EXCLUDED.grundzustaendiger_msb_codenr,
                       data                         = EXCLUDED.data,
                       version                      = nelo.version + 1,
                       updated_at                   = now()",
            )
            .bind(&rec.nelo_id)
            .bind(&rec.tenant)
            .bind(&rec.name)
            .bind(rec.sparte.to_string())
            .bind(&rec.netzebene)
            .bind(&rec.nb_mp_id)
            .bind(steuerkanal)
            .bind(&eigenschaft_msb)
            .bind(&grundzustaendiger_msb)
            .bind(&rec.data)
            .execute(&self.pool)
            .await
            .map_err(|e| MdmError::Internal(e.to_string()))?
            .rows_affected()
        };

        if rows_affected == 0 {
            Err(MdmError::VersionConflict {
                expected: if_match.map_or("new".into(), |v| v.to_string()),
                actual: "(concurrent update)".into(),
            })
        } else {
            // Return the new version: re-read is the simplest correct path for
            // both branches (the blind upsert may have incremented an existing row).
            let new_version: i64 =
                sqlx::query_scalar("SELECT version FROM nelo WHERE nelo_id = $1 AND tenant = $2")
                    .bind(&rec.nelo_id)
                    .bind(&rec.tenant)
                    .fetch_one(&self.pool)
                    .await
                    .map_err(|e| MdmError::Internal(e.to_string()))?;
            Ok(new_version)
        }
    }

    /// Return a NeLo by `nelo_id`, or `None` if not found.
    pub async fn find(&self, nelo_id: &str, tenant: &str) -> Result<Option<NeLoRecord>, MdmError> {
        let opt = sqlx::query("SELECT * FROM nelo WHERE nelo_id = $1 AND tenant = $2")
            .bind(nelo_id)
            .bind(tenant)
            .fetch_optional(&self.pool)
            .await
            .map_err(|e| MdmError::Internal(e.to_string()))?;

        opt.as_ref()
            .map(map_row)
            .transpose()
            .map_err(|e| MdmError::Internal(e.to_string()))
    }

    /// Apply a UTILMD Stammdatenänderung (`LOC+Z18`) to the typed NeLo columns.
    ///
    /// `COALESCE` per column; the JSONB payload and `version` are untouched.
    /// Returns `true` when a row was updated, `false` when the NeLo is unknown.
    pub async fn patch_stammdaten(
        &self,
        nelo_id: &str,
        tenant: &str,
        patch: &mako_markt::repository::NeloStammdatenPatch,
    ) -> Result<bool, MdmError> {
        let mut conn = self
            .pool
            .acquire()
            .await
            .map_err(|e| MdmError::Internal(e.to_string()))?;
        Self::patch_stammdaten_tx(&mut conn, nelo_id, tenant, patch).await
    }

    /// [`Self::patch_stammdaten`] on the caller's transaction.
    pub async fn patch_stammdaten_tx(
        conn: &mut sqlx::PgConnection,
        nelo_id: &str,
        tenant: &str,
        patch: &mako_markt::repository::NeloStammdatenPatch,
    ) -> Result<bool, MdmError> {
        if patch.is_empty() {
            return Ok(false);
        }
        // COALESCE per column; JSONB payload and version are untouched.
        let affected = sqlx::query(
            r"UPDATE nelo
               SET netzebene   = COALESCE($3, netzebene),
                   steuerkanal = COALESCE($4, steuerkanal),
                   updated_at  = now()
               WHERE nelo_id = $1 AND tenant = $2",
        )
        .bind(nelo_id)
        .bind(tenant)
        .bind(&patch.netzebene)
        .bind(patch.steuerkanal)
        .execute(&mut *conn)
        .await
        .map_err(|e| MdmError::Internal(e.to_string()))?
        .rows_affected();
        Ok(affected > 0)
    }

    /// Return all NeLos owned by a Netzbetreiber GLN.
    pub async fn list_by_nb(
        &self,
        nb_mp_id: &str,
        tenant: &str,
        page: u32,
        size: u32,
    ) -> Result<PageResult<NeLoRecord>, MdmError> {
        let limit = i64::from(size.clamp(1, MAX_PAGE));
        let offset = i64::from(page) * limit;
        let total: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM nelo WHERE tenant = $1 AND nb_mp_id = $2")
                .bind(tenant)
                .bind(nb_mp_id)
                .fetch_one(&self.pool)
                .await
                .map_err(|e| MdmError::Internal(e.to_string()))?;

        let rows = sqlx::query(
            r#"SELECT * FROM nelo WHERE tenant = $1 AND nb_mp_id = $2
               ORDER BY nelo_id LIMIT $3 OFFSET $4"#,
        )
        .bind(tenant)
        .bind(nb_mp_id)
        .bind(limit)
        .bind(offset)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| MdmError::Internal(e.to_string()))?;

        let items = rows
            .iter()
            .map(map_row)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| MdmError::Internal(e.to_string()))?;

        Ok(PageResult {
            items,
            total: total as u64,
            page,
            size,
        })
    }

    /// The Strom Marktlokationen in `nb_mp_id`'s grid with no Netzlokation
    /// assigned on `am`, and how many there are.
    pub async fn malos_ohne_nelo(
        &self,
        nb_mp_id: &str,
        tenant: &str,
        am: time::Date,
        page: u32,
        size: u32,
    ) -> Result<PageResult<MaloOhneNelo>, MdmError> {
        let limit = i64::from(size.clamp(1, MAX_PAGE));
        let offset = i64::from(page) * limit;
        // An edge may name the Marktlokation at either end. The count is of the
        // same snapshot as the page, and is there for a page past the end.
        let rows: Vec<(i64, Option<String>, Option<String>)> = sqlx::query_as(
            r"WITH fehlend AS (
                 SELECT g.malo_id, g.netzgebiet FROM malo_grid g
                 WHERE g.tenant = $1 AND g.nb_mp_id = $2 AND g.sparte = 'STROM'
                   AND NOT EXISTS (
                     SELECT 1 FROM lokationszuordnungen z
                     WHERE z.tenant = g.tenant
                       AND ((z.von_id = g.malo_id AND z.nach_typ = 'NELO')
                         OR (z.nach_id = g.malo_id AND z.von_typ = 'NELO'))
                       AND (z.valid_from IS NULL OR z.valid_from <= $3)
                       AND (z.valid_to IS NULL OR z.valid_to > $3)))
               SELECT n.anzahl, s.malo_id, s.netzgebiet
               FROM (SELECT COUNT(*) AS anzahl FROM fehlend) n
               LEFT JOIN (SELECT * FROM fehlend ORDER BY malo_id LIMIT $4 OFFSET $5) s ON true
               ORDER BY s.malo_id",
        )
        .bind(tenant)
        .bind(nb_mp_id)
        .bind(am)
        .bind(limit)
        .bind(offset)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| MdmError::Internal(e.to_string()))?;
        Ok(PageResult {
            total: rows.first().map_or(0, |r| r.0.unsigned_abs()),
            items: rows
                .into_iter()
                .filter_map(|(_, malo_id, netzgebiet)| {
                    Some(MaloOhneNelo {
                        malo_id: malo_id?,
                        netzgebiet,
                    })
                })
                .collect(),
            page,
            size,
        })
    }

    /// Return all NeLos for a tenant (paged).
    pub async fn list_by_tenant(
        &self,
        tenant: &str,
        page: u32,
        size: u32,
    ) -> Result<PageResult<NeLoRecord>, MdmError> {
        let limit = i64::from(size.clamp(1, MAX_PAGE));
        let offset = i64::from(page) * limit;
        let total: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM nelo WHERE tenant = $1")
            .bind(tenant)
            .fetch_one(&self.pool)
            .await
            .map_err(|e| MdmError::Internal(e.to_string()))?;

        let rows =
            sqlx::query("SELECT * FROM nelo WHERE tenant = $1 ORDER BY nelo_id LIMIT $2 OFFSET $3")
                .bind(tenant)
                .bind(limit)
                .bind(offset)
                .fetch_all(&self.pool)
                .await
                .map_err(|e| MdmError::Internal(e.to_string()))?;

        let items = rows
            .iter()
            .map(map_row)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| MdmError::Internal(e.to_string()))?;

        Ok(PageResult {
            items,
            total: total as u64,
            page,
            size,
        })
    }
}
