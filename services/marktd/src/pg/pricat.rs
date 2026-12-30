//! PostgreSQL storage: [`PgPriCatRepository`].
//!
//! Backed by the `pricat_versions` table (see `migrations/0001_initial.sql`).

use mako_markt::{
    error::MdmError,
    repository::{PreisblattSource, PriCatVersion},
};
use sqlx::{PgPool, Row, postgres::PgRow};
use time::Date;

/// PostgreSQL-backed PRICAT version history.
#[derive(Clone, Debug)]
pub struct PgPriCatRepository {
    pool: PgPool,
}

impl PgPriCatRepository {
    #[must_use]
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// Snapshot a PRICAT version on the caller's transaction, so the price sheet
    /// write, this snapshot and the `pricat.published` outbox row commit together.
    #[expect(
        clippy::too_many_arguments,
        reason = "each argument is a separate input of this operation; a parameter struct would exist for this one call"
    )]
    pub async fn upsert_version_tx(
        conn: &mut sqlx::PgConnection,
        nb_mp_id: &str,
        tenant: &str,
        valid_from: Date,
        valid_to: Option<Date>,
        data: &serde_json::Value,
        bo4e_version: &str,
        source: PreisblattSource,
    ) -> Result<uuid::Uuid, MdmError> {
        let row: (uuid::Uuid,) = sqlx::query_as(
            r#"INSERT INTO pricat_versions
                   (nb_mp_id, tenant, valid_from, valid_to, data, bo4e_version, source)
               VALUES ($1, $2, $3, $4, $5, $6, $7)
               ON CONFLICT (nb_mp_id, tenant, valid_from) DO UPDATE
               SET valid_to     = EXCLUDED.valid_to,
                   data         = EXCLUDED.data,
                   bo4e_version = EXCLUDED.bo4e_version,
                   source       = EXCLUDED.source,
                   updated_at   = now()
               RETURNING id"#,
        )
        .bind(nb_mp_id)
        .bind(tenant)
        .bind(valid_from)
        .bind(valid_to)
        .bind(data)
        .bind(bo4e_version)
        .bind(source.to_string())
        .fetch_one(conn)
        .await
        .map_err(|e| MdmError::Internal(e.to_string()))?;

        Ok(row.0)
    }

    /// Return all PRICAT versions for the given NB GLN, newest first.
    pub async fn list_versions(
        &self,
        nb_mp_id: &str,
        tenant: &str,
    ) -> Result<Vec<PriCatVersion>, MdmError> {
        let rows = sqlx::query(
            r#"SELECT id, nb_mp_id, tenant, valid_from, valid_to, data, bo4e_version,
                      source, created_at, updated_at
               FROM pricat_versions
               WHERE nb_mp_id = $1 AND tenant = $2
               ORDER BY valid_from DESC"#,
        )
        .bind(nb_mp_id)
        .bind(tenant)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| MdmError::Internal(e.to_string()))?;

        Ok(rows.iter().map(row_to_version).collect())
    }
}

// ── row helpers ──────────────────────────────────────────────────────────────

fn row_to_version(r: &PgRow) -> PriCatVersion {
    let source_str: String = r.try_get("source").unwrap_or_else(|_| "api".to_owned());
    let source = source_str
        .parse::<PreisblattSource>()
        .unwrap_or(PreisblattSource::Api);

    PriCatVersion {
        id: r.get("id"),
        nb_mp_id: r.get("nb_mp_id"),
        tenant: r.get("tenant"),
        valid_from: r.get("valid_from"),
        valid_to: r.try_get("valid_to").ok().flatten(),
        data: r.get("data"),
        bo4e_version: r
            .try_get("bo4e_version")
            .unwrap_or_else(|_| mako_markt::bo4e::schema_version()),
        source,
        created_at: r.get("created_at"),
        updated_at: r.get("updated_at"),
    }
}
