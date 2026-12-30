//! PostgreSQL storage: [`PgBilanzierungRepository`] — the first-class,
//! temporal BO4E `Bilanzierung` resource (BO #3).

use mako_markt::{
    error::MdmError,
    repository::{Bezugsmenge, BilanzierungRecord, BilanzierungszuordnungRecord},
};
use sqlx::{PgPool, Row, postgres::PgRow};
use time::OffsetDateTime;

#[derive(Clone, Debug)]
pub struct PgBilanzierungRepository {
    pool: PgPool,
}

impl PgBilanzierungRepository {
    #[must_use]
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

fn map_row(row: &PgRow) -> Result<BilanzierungRecord, sqlx::Error> {
    Ok(BilanzierungRecord {
        malo_id: row.try_get("malo_id")?,
        bilanzierungsbeginn: row.try_get("bilanzierungsbeginn")?,
        bilanzierungsende: row.try_get("bilanzierungsende")?,
        bilanzkreis: row.try_get("bilanzkreis")?,
        aggregationsverantwortung: row.try_get("aggregationsverantwortung")?,
        abwicklungsmodell: row.try_get("abwicklungsmodell")?,
        aggregationszustaendigkeit: row.try_get("aggregationszustaendigkeit")?,
        prognosegrundlage: row.try_get("prognosegrundlage")?,
        fallgruppenzuordnung: row.try_get("fallgruppenzuordnung")?,
        data: row.try_get("data")?,
        bo4e_version: row.try_get("bo4e_version")?,
        tenant: row.try_get("tenant")?,
        updated_at: row.try_get("updated_at")?,
    })
}

const SELECT_COLS: &str = "tenant, malo_id, bilanzierungsbeginn, bilanzierungsende, \
     bilanzkreis, aggregationsverantwortung, abwicklungsmodell, aggregationszustaendigkeit, \
     prognosegrundlage, fallgruppenzuordnung, data, bo4e_version, updated_at";

impl PgBilanzierungRepository {
    /// Insert or update the Bilanzierung effective `bilanzierungsbeginn`; the
    /// natural key is `(tenant, malo_id, bilanzierungsbeginn)`.
    pub async fn upsert(&self, rec: &BilanzierungRecord) -> Result<(), MdmError> {
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| MdmError::Internal(e.to_string()))?;

        // The BO4E string has no Sparte. Keep the MaLo stable through the write.
        if let Some(group) = &rec.bilanzkreis {
            let sector: Option<String> =
                sqlx::query_scalar("SELECT sparte FROM malo WHERE malo_id = $1 FOR UPDATE")
                    .bind(&rec.malo_id)
                    .fetch_optional(&mut *tx)
                    .await
                    .map_err(|e| MdmError::Internal(e.to_string()))?;
            match sector.as_deref() {
                Some("STROM") => {
                    rubo4e::identifiers::BilanzkreisId::new(group).map_err(|e| {
                        MdmError::Unprocessable {
                            reason: format!("invalid Strom Bilanzkreis: {e}"),
                        }
                    })?;
                }
                Some("GAS") if !group.trim().is_empty() => {}
                Some("GAS") => {
                    return Err(MdmError::Unprocessable {
                        reason: "empty Gas Bilanzkreis".into(),
                    });
                }
                _ => {
                    return Err(MdmError::Unprocessable {
                        reason: "a Bilanzkreis requires a Marktlokation with a known Sparte".into(),
                    });
                }
            }
        }

        sqlx::query(
            r"INSERT INTO bilanzierungen
                  (tenant, malo_id, bilanzierungsbeginn, bilanzierungsende, bilanzkreis,
                   aggregationsverantwortung, abwicklungsmodell, aggregationszustaendigkeit,
                   prognosegrundlage, fallgruppenzuordnung,
                   data, bo4e_version, updated_at)
              VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12, now())
              ON CONFLICT (tenant, malo_id, bilanzierungsbeginn) DO UPDATE
              SET bilanzierungsende         = EXCLUDED.bilanzierungsende,
                  bilanzkreis               = EXCLUDED.bilanzkreis,
                  aggregationsverantwortung = EXCLUDED.aggregationsverantwortung,
                  abwicklungsmodell         = EXCLUDED.abwicklungsmodell,
                  aggregationszustaendigkeit = EXCLUDED.aggregationszustaendigkeit,
                  prognosegrundlage         = EXCLUDED.prognosegrundlage,
                  fallgruppenzuordnung      = EXCLUDED.fallgruppenzuordnung,
                  data                      = EXCLUDED.data,
                  bo4e_version              = EXCLUDED.bo4e_version,
                  updated_at                = now()",
        )
        .bind(&rec.tenant)
        .bind(&rec.malo_id)
        .bind(rec.bilanzierungsbeginn)
        .bind(rec.bilanzierungsende)
        .bind(&rec.bilanzkreis)
        .bind(&rec.aggregationsverantwortung)
        .bind(&rec.abwicklungsmodell)
        .bind(&rec.aggregationszustaendigkeit)
        .bind(&rec.prognosegrundlage)
        .bind(&rec.fallgruppenzuordnung)
        .bind(&rec.data)
        .bind(&rec.bo4e_version)
        .execute(&mut *tx)
        .await
        .map_err(|e| MdmError::Internal(e.to_string()))?;

        // Re-derive the denormalised `malo.fallgruppe` current-value from the
        // record `find_at(now)` resolves — not from the row just written, which
        // may be an older overlapping one that loses the ordering. (BO4E:
        // Fallgruppe is a Bilanzierung field, not a Marktlokation field — the
        // resource is authoritative and the MaLo column is derived from it.)
        // No-op when no Bilanzierung is effective now, or the MaLo row is absent.
        sqlx::query(
            r"UPDATE malo m
              SET fallgruppe = b.fallgruppenzuordnung, updated_at = now()
              FROM (
                  SELECT fallgruppenzuordnung
                  FROM bilanzierungen
                  WHERE tenant = $1 AND malo_id = $2
                    AND bilanzierungsbeginn <= now()
                    AND (bilanzierungsende IS NULL OR bilanzierungsende > now())
                  ORDER BY bilanzierungsbeginn DESC
                  LIMIT 1
              ) b
              WHERE m.malo_id = $2",
        )
        .bind(&rec.tenant)
        .bind(&rec.malo_id)
        .execute(&mut *tx)
        .await
        .map_err(|e| MdmError::Internal(e.to_string()))?;

        tx.commit()
            .await
            .map_err(|e| MdmError::Internal(e.to_string()))?;
        Ok(())
    }

    /// The Bilanzierung effective for `malo_id` at instant `at` (point-in-time):
    /// the newest one whose validity window contains `at`. `None` when none.
    pub async fn find_at(
        &self,
        tenant: &str,
        malo_id: &str,
        at: OffsetDateTime,
    ) -> Result<Option<BilanzierungRecord>, MdmError> {
        let sql = format!(
            "SELECT {SELECT_COLS} FROM bilanzierungen \
             WHERE tenant = $1 AND malo_id = $2 \
               AND bilanzierungsbeginn <= $3 \
               AND (bilanzierungsende IS NULL OR bilanzierungsende > $3) \
             ORDER BY bilanzierungsbeginn DESC LIMIT 1"
        );
        let row = sqlx::query(mako_service::sql::dynamic(sql))
            .bind(tenant)
            .bind(malo_id)
            .bind(at)
            .fetch_optional(&self.pool)
            .await
            .map_err(|e| MdmError::Internal(e.to_string()))?;
        row.as_ref()
            .map(map_row)
            .transpose()
            .map_err(|e| MdmError::Internal(e.to_string()))
    }

    /// Full Bilanzierung history for a MaLo, newest validity-start first.
    pub async fn history(
        &self,
        tenant: &str,
        malo_id: &str,
    ) -> Result<Vec<BilanzierungRecord>, MdmError> {
        let sql = format!(
            "SELECT {SELECT_COLS} FROM bilanzierungen \
             WHERE tenant = $1 AND malo_id = $2 ORDER BY bilanzierungsbeginn DESC"
        );
        let rows = sqlx::query(mako_service::sql::dynamic(sql))
            .bind(tenant)
            .bind(malo_id)
            .fetch_all(&self.pool)
            .await
            .map_err(|e| MdmError::Internal(e.to_string()))?;
        rows.iter()
            .map(map_row)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| MdmError::Internal(e.to_string()))
    }

    /// Every Bilanzierung of a Strom MaLo in force at some instant of
    /// `[von, bis)`, for the first `limit` MaLos after `nach`. A MaLo's rows
    /// are never split across pages.
    ///
    /// # Errors
    ///
    /// Propagates database errors.
    pub async fn zuordnungen(
        &self,
        tenant: &str,
        von: OffsetDateTime,
        bis: OffsetDateTime,
        nach: Option<&str>,
        limit: i64,
    ) -> Result<Vec<BilanzierungszuordnungRecord>, MdmError> {
        let rows = sqlx::query(
            r"WITH im_zeitraum AS (
                  SELECT b.malo_id, m.bilanzierungsgebiet, b.bilanzierungsbeginn,
                         b.bilanzierungsende, b.bilanzkreis,
                         b.data->>'zeitreihentyp' AS zeitreihentyp,
                         b.aggregationszustaendigkeit, g.nb_mp_id, b.data,
                         dense_rank() OVER (ORDER BY b.malo_id) AS rang
                  FROM bilanzierungen b
                  JOIN malo m ON m.malo_id = b.malo_id AND m.sparte = 'STROM'
                  LEFT JOIN malo_grid g ON g.malo_id = b.malo_id AND g.tenant = b.tenant
                  WHERE b.tenant = $1
                    AND b.bilanzierungsbeginn < $3
                    AND (b.bilanzierungsende IS NULL OR b.bilanzierungsende > $2)
                    AND ($4::text IS NULL OR b.malo_id > $4)
              )
              SELECT malo_id, bilanzierungsgebiet, bilanzierungsbeginn, bilanzierungsende,
                     bilanzkreis, zeitreihentyp, aggregationszustaendigkeit, nb_mp_id, data
              FROM im_zeitraum
              WHERE rang <= $5
              ORDER BY malo_id, bilanzierungsbeginn",
        )
        .bind(tenant)
        .bind(von)
        .bind(bis)
        .bind(nach)
        .bind(limit)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| MdmError::Internal(e.to_string()))?;
        rows.iter()
            .map(|row| {
                let bo: rubo4e::current::Bilanzierung =
                    serde_json::from_value(row.try_get("data")?)
                        .map_err(|e| sqlx::Error::Decode(Box::new(e)))?;
                Ok(BilanzierungszuordnungRecord {
                    malo_id: row.try_get("malo_id")?,
                    bilanzierungsgebiet: row.try_get("bilanzierungsgebiet")?,
                    bilanzierungsbeginn: row.try_get("bilanzierungsbeginn")?,
                    bilanzierungsende: row.try_get("bilanzierungsende")?,
                    bilanzkreis: row.try_get("bilanzkreis")?,
                    zeitreihentyp: row.try_get("zeitreihentyp")?,
                    aggregationszustaendigkeit: row.try_get("aggregationszustaendigkeit")?,
                    nb_mp_id: row.try_get("nb_mp_id")?,
                    profile: bo
                        .lastprofil
                        .unwrap_or_default()
                        .into_iter()
                        .filter_map(|p| p.bezeichnung)
                        .collect(),
                    jahresverbrauchsprognose: bo
                        .jahresverbrauchsprognose
                        .as_ref()
                        .and_then(Bezugsmenge::from_bo4e),
                    temperatur_arbeit: bo
                        .temperatur_arbeit
                        .as_ref()
                        .and_then(Bezugsmenge::from_bo4e),
                })
            })
            .collect::<Result<Vec<_>, sqlx::Error>>()
            .map_err(|e| MdmError::Internal(e.to_string()))
    }
}
