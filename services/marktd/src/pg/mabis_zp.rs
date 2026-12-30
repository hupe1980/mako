//! PostgreSQL storage: [`PgMabisZpRepository`].

use mako_markt::{error::MdmError, repository::MabisZpRecord};
use sqlx::{PgPool, Row, postgres::PgRow};
use time::Date;

#[derive(Clone, Debug)]
pub struct PgMabisZpRepository {
    pool: PgPool,
}

fn map_row(row: &PgRow) -> Result<MabisZpRecord, sqlx::Error> {
    Ok(MabisZpRecord {
        bilanzierungsgebiet: row.try_get("bilanzierungsgebiet")?,
        bilanzkreis: row.try_get("bilanzkreis")?,
        zeitreihentyp: row.try_get("zeitreihentyp")?,
        mabis_zp_id: row.try_get("mabis_zp_id")?,
        aktiviert_ab: row.try_get("aktiviert_ab")?,
        deaktiviert_ab: row.try_get("deaktiviert_ab")?,
        source: row.try_get("source")?,
        tenant: row.try_get("tenant")?,
    })
}

impl PgMabisZpRepository {
    #[must_use]
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// Insert or replace the activation that starts on `aktiviert_ab` for the
    /// record's combination.
    ///
    /// # Errors
    ///
    /// [`MdmError::Unprocessable`] when the entry breaks a constraint: a window
    /// that overlaps another, a Zählpunkt that stands for another combination.
    pub async fn upsert(&self, rec: &MabisZpRecord) -> Result<(), MdmError> {
        sqlx::query(
            r#"
            INSERT INTO mabis_zaehlpunkte
                (tenant, bilanzierungsgebiet, bilanzkreis, zeitreihentyp, mabis_zp_id,
                 aktiviert_ab, deaktiviert_ab, source, updated_at)
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, now())
            ON CONFLICT (tenant, bilanzierungsgebiet, bilanzkreis, zeitreihentyp, aktiviert_ab)
            DO UPDATE SET
                mabis_zp_id    = EXCLUDED.mabis_zp_id,
                deaktiviert_ab = EXCLUDED.deaktiviert_ab,
                source         = EXCLUDED.source,
                updated_at     = now()
            "#,
        )
        .bind(&rec.tenant)
        .bind(&rec.bilanzierungsgebiet)
        .bind(&rec.bilanzkreis)
        .bind(&rec.zeitreihentyp)
        .bind(&rec.mabis_zp_id)
        .bind(rec.aktiviert_ab)
        .bind(rec.deaktiviert_ab)
        .bind(&rec.source)
        .execute(&self.pool)
        .await
        .map_err(|e| {
            let foreign = e.as_database_error().and_then(|db| db.constraint())
                == Some("mabis_zp_one_combination");
            if foreign {
                MdmError::Unprocessable {
                    reason: format!(
                        "MaBiS-Zählpunkt {} already stands for another combination of \
                         Bilanzierungsgebiet, Bilanzkreis and Zeitreihentyp",
                        rec.mabis_zp_id
                    ),
                }
            } else {
                super::write_error(e)
            }
        })?;
        Ok(())
    }

    /// The tenant's activations, or only those in force on `stichtag`, by
    /// combination.
    ///
    /// # Errors
    ///
    /// Propagates database errors.
    pub async fn list(
        &self,
        tenant: &str,
        stichtag: Option<Date>,
    ) -> Result<Vec<MabisZpRecord>, MdmError> {
        let rows = sqlx::query(
            r#"
            SELECT tenant, bilanzierungsgebiet, bilanzkreis, zeitreihentyp, mabis_zp_id,
                   aktiviert_ab, deaktiviert_ab, source
            FROM mabis_zaehlpunkte
            WHERE tenant = $1
              AND ($2::date IS NULL
                   OR daterange(aktiviert_ab, deaktiviert_ab, '[)') @> $2::date)
            ORDER BY bilanzierungsgebiet, bilanzkreis, zeitreihentyp, aktiviert_ab
            "#,
        )
        .bind(tenant)
        .bind(stichtag)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| MdmError::Internal(e.to_string()))?;

        rows.iter()
            .map(map_row)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| MdmError::Internal(e.to_string()))
    }
}
