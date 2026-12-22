//! The retention sweep: deletes the order correspondence past its § 147 AO
//! period, once a day.
//!
//! An online order that never became a contract leaves three records — the
//! Bestellnachweis, the order, and a Widerruf of it — each received
//! correspondence (§ 147 Abs. 1 Nr. 2 AO), kept six years from the end of the
//! year it arrived (Abs. 3 Satz 1, Abs. 4), plus the operator's
//! `[policy] aufbewahrung_zusatz_jahre.<table>`. The chain is deleted from its
//! end: a Widerruf first, then an order no Widerruf cites, then a
//! Bestellnachweis no order and no contract cites — so it lives as long as its
//! latest piece.
//!
//! Not swept, because their class rests on a fact the row does not show: the
//! contracts (the period runs from an end that a running contract does not
//! have), and every Bestellnachweis, order and Widerruf a contract cites, which
//! follow the contract. An order still `EINGEGANGEN` is open business.
//!
//! Each table is one transaction that sets `mako.aufbewahrung_sweep`, the one
//! door `nur_anfuegen_bis_ablauf()` opens in the append-only tables.

use std::sync::Arc;

use mako_fristen::aufbewahrung::{self, Klasse};
use mako_service::policy::ZusatzJahre;
use sqlx::PgPool;
use time::{Date, OffsetDateTime};
use tokio_util::sync::CancellationToken;

use crate::config::VertragdConfig;

/// Every table the sweep deletes from, with its § 147 Abs. 3 AO class.
pub const AUFBEWAHRUNG: &[(&str, Klasse)] = &[
    ("widerrufe", Klasse::Geschaeftsbrief),
    ("bestellungen", Klasse::Geschaeftsbrief),
    ("bestellnachweise", Klasse::Geschaeftsbrief),
];

/// The table names of [`AUFBEWAHRUNG`].
#[must_use]
pub fn tabellen() -> Vec<&'static str> {
    AUFBEWAHRUNG.iter().map(|(t, _)| *t).collect()
}

/// Rows deleted per table, in sweep order.
pub type Geloescht = Vec<(&'static str, u64)>;

/// The instant before which a row of `tabelle` started is past its period on
/// `heute`.
fn grenze(tabelle: &str, klasse: Klasse, zusatz: &ZusatzJahre, heute: Date) -> OffsetDateTime {
    let extra = zusatz.get(tabelle).copied().unwrap_or(0);
    mako_fristen::berlin_midnight(aufbewahrung::behalten_ab(heute, klasse, extra))
}

/// One sweep over `tenant`'s rows on `heute`.
///
/// # Errors
///
/// The first database failure; the tables swept before it stay swept.
pub async fn sweep(
    pool: &PgPool,
    tenant: &str,
    zusatz: &ZusatzJahre,
    heute: Date,
) -> sqlx::Result<Geloescht> {
    let mut out = Vec::new();
    for (tabelle, klasse) in AUFBEWAHRUNG {
        let sql = match *tabelle {
            "widerrufe" => {
                "DELETE FROM widerrufe
                  WHERE tenant = $1 AND vertrag_id IS NULL AND eingegangen_am < $2"
            }
            "bestellungen" => {
                "DELETE FROM bestellungen b
                  WHERE b.tenant = $1 AND b.vertrag_id IS NULL
                    AND b.status IN ('ABGELEHNT', 'WIDERRUFEN') AND b.created_at < $2
                    AND NOT EXISTS (SELECT 1 FROM widerrufe w
                                     WHERE w.tenant = b.tenant AND w.bestellung_id = b.id)"
            }
            "bestellnachweise" => {
                "DELETE FROM bestellnachweise n
                  WHERE n.tenant = $1 AND n.eingegangen_am < $2
                    AND NOT EXISTS (SELECT 1 FROM bestellungen b
                                     WHERE b.tenant = n.tenant AND b.bestellnachweis_id = n.id)
                    AND NOT EXISTS (SELECT 1 FROM versorgungsvertraege v
                                     WHERE v.tenant = n.tenant AND v.bestellnachweis_id = n.id)"
            }
            other => unreachable!("AUFBEWAHRUNG names {other} without a statement"),
        };
        let mut tx = pool.begin().await?;
        sqlx::query("SELECT set_config('mako.aufbewahrung_sweep', 'an', true)")
            .execute(&mut *tx)
            .await?;
        let n = sqlx::query(sql)
            .bind(tenant)
            .bind(grenze(tabelle, *klasse, zusatz, heute))
            .execute(&mut *tx)
            .await?
            .rows_affected();
        tx.commit().await?;
        out.push((*tabelle, n));
    }
    Ok(out)
}

/// Run [`sweep`] daily until `shutdown`.
pub fn spawn(pool: PgPool, cfg: Arc<VertragdConfig>, shutdown: CancellationToken) {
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
                Ok(geloescht) => {
                    for (tabelle, n) in geloescht.into_iter().filter(|(_, n)| *n > 0) {
                        tracing::info!(tabelle, geloescht = n, "vertragd: retention sweep");
                    }
                }
                Err(e) => tracing::error!(error = %e, "vertragd: retention sweep failed"),
            }
            tokio::select! {
                () = shutdown.cancelled() => return,
                () = tokio::time::sleep(crate::workers::DAILY) => {}
            }
        }
    });
}
