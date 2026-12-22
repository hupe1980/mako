//! The retention sweep: deletes issued documents past their § 147 AO period,
//! once a day, with their delivery evidence.
//!
//! A document's class follows its `kind`. An invoice copy is kept eight years
//! (§ 14b Abs. 1 UStG, § 147 Abs. 1 Nr. 4, Abs. 3 AO), and so are a
//! Gebührenbescheid and a Mahnung, each the Beleg of what it charges; every
//! other letter is a sent Geschäftsbrief, six years (Abs. 1 Nr. 3). Both run
//! from the end of the year of issue (Abs. 4), plus the operator's
//! `[policy] aufbewahrung_zusatz_jahre.documents`. `document_deliveries`
//! follows its document (`ON DELETE CASCADE`).
//!
//! Not swept: `document_templates` and `document_template_current`. A template
//! lives as long as the longest document citing it, and an issuing service's
//! own pin on the hash sits in its database, where no row here can see it.
//!
//! The sweep's transaction sets `mako.aufbewahrung_sweep`, the one door
//! `documents_nur_bis_ablauf()` opens.

use std::sync::Arc;

use mako_fristen::aufbewahrung::{self, Klasse};
use mako_service::policy::ZusatzJahre;
use sqlx::PgPool;
use time::Date;
use tokio_util::sync::CancellationToken;

use crate::config::OutputdConfig;

/// Every table the sweep deletes from, with the longest § 147 Abs. 3 AO class
/// among its rows.
pub const AUFBEWAHRUNG: &[(&str, Klasse)] = &[("documents", Klasse::Buchungsbeleg)];

/// The kinds kept as a Buchungsbeleg; every other kind is a Geschäftsbrief.
pub const BELEG_KINDS: &[&str] = &["INVOICE", "GEBUEHRENBESCHEID", "MAHNUNG"];

/// The class of a document of `kind`.
#[must_use]
pub fn klasse(kind: &str) -> Klasse {
    if BELEG_KINDS.contains(&kind) {
        Klasse::Buchungsbeleg
    } else {
        Klasse::Geschaeftsbrief
    }
}

/// The table names of [`AUFBEWAHRUNG`].
#[must_use]
pub fn tabellen() -> Vec<&'static str> {
    AUFBEWAHRUNG.iter().map(|(t, _)| *t).collect()
}

/// One sweep over `tenant`'s documents on `heute`; the number deleted.
///
/// # Errors
///
/// A database failure; nothing is deleted then.
pub async fn sweep(
    pool: &PgPool,
    tenant: &str,
    zusatz: &ZusatzJahre,
    heute: Date,
) -> sqlx::Result<u64> {
    let extra = zusatz.get("documents").copied().unwrap_or(0);
    let grenze = |k| mako_fristen::berlin_midnight(aufbewahrung::behalten_ab(heute, k, extra));
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT set_config('mako.aufbewahrung_sweep', 'an', true)")
        .execute(&mut *tx)
        .await?;
    let n = sqlx::query(
        "DELETE FROM documents
          WHERE tenant = $1
            AND issued_at < CASE WHEN kind = ANY($2) THEN $3 ELSE $4 END",
    )
    .bind(tenant)
    .bind(BELEG_KINDS)
    .bind(grenze(Klasse::Buchungsbeleg))
    .bind(grenze(Klasse::Geschaeftsbrief))
    .execute(&mut *tx)
    .await?
    .rows_affected();
    tx.commit().await?;
    Ok(n)
}

/// Run [`sweep`] daily until `shutdown`. 23 hours, so a delayed run drifts
/// earlier instead of skipping a day.
pub fn spawn(pool: PgPool, cfg: Arc<OutputdConfig>, shutdown: CancellationToken) {
    tokio::spawn(async move {
        tokio::select! {
            () = shutdown.cancelled() => return,
            () = tokio::time::sleep(std::time::Duration::from_secs(60)) => {}
        }
        loop {
            match sweep(
                &pool,
                &cfg.tenant,
                &cfg.policy.aufbewahrung_zusatz_jahre,
                mako_fristen::heute(),
            )
            .await
            {
                Ok(0) => {}
                Ok(n) => tracing::info!(geloescht = n, "outputd: retention sweep"),
                Err(e) => tracing::error!(error = %e, "outputd: retention sweep failed"),
            }
            tokio::select! {
                () = shutdown.cancelled() => return,
                () = tokio::time::sleep(std::time::Duration::from_secs(23 * 3600)) => {}
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every kind the schema admits has a class, and the eight-year kinds are
    /// the ones the `documents_nur_bis_ablauf()` trigger names.
    #[test]
    fn every_kind_has_its_class_and_the_trigger_names_the_same_belege() {
        let schema = include_str!("../migrations/0001_schema.sql");
        assert!(
            schema
                .contains("OLD.kind IN ('INVOICE', 'GEBUEHRENBESCHEID', 'MAHNUNG') THEN 8 ELSE 6"),
            "the trigger's eight-year kinds differ from BELEG_KINDS"
        );
        assert_eq!(klasse("INVOICE"), Klasse::Buchungsbeleg);
        assert_eq!(klasse("MAHNUNG"), Klasse::Buchungsbeleg);
        assert_eq!(klasse("PREISANPASSUNG"), Klasse::Geschaeftsbrief);
    }
}
