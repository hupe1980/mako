//! MaBiS Summenzeitreihen — the Netzbetreiber's filing with the BIKO.
//!
//! The Netzbetreiber owes the BIKO one **BK-SZR (Kategorie A)** per
//! Bilanzierungsgebiet, Bilanzkreis and Zeitreihentyp and month (BK6-24-174
//! Anlage 3 Tabelle 1, S. 8), as MSCONS PID 13003. The BIKO forwards it to the
//! BKV (Kap. 10.9.2 Nr. 3, S. 134–135); the BG-SZR is the ÜNB's. A run:
//!
//! 1. Reads the MaLos of the period from `edmd` (`GET /api/v1/billing-periods`)
//!    and their Bilanzierungen from `marktd` (`GET /api/v1/bilanzierungen`)
//! 2. Assigns every day of every MaLo to its series ([`zuordnung`]); a MaLo
//!    the ÜNB aggregates is left out and counted
//! 3. Sums each MaLo's quarter-hours (`GET /api/v1/energy/{malo_id}`) with
//!    `mako-mabis::SummenzeitreiheBuilder`; one on a normiertes Profil
//!    contributes its agreed quantity times the profile ([`normprofil`],
//!    Kap. 6.1.1) and is not read. A quarter-hour without a true value or
//!    Ersatzwert is a zero (Kap. 3.8.1), counted and listed with the run
//! 4. Files each series under the MaBiS-Zählpunkt activated for it, via
//!    makod's `mabis.summenzeitreihe.uebermitteln`
//! 5. Tracks the outcome in PostgreSQL (`submission_runs`, `submission_series`)
//!
//! It is mounted only when `netzbilanzd.toml` carries a `[mabis]` section
//! ([`config::MabisConfig`]).
//!
//! ## Not filed
//!
//! The Differenz- and the Verlustzeitreihe (DBA, VZR) belong to the BK-SZR
//! (Kategorie A) as well (Tabelle 1, S. 8). mako has no settlement-grade
//! source for either, so a run files neither and its view says so
//! ([`server::NICHT_ENTHALTEN`]).
//!
//! ## Schedule (Kap. 3.10, Tabelle 2, S. 22; Werktage after month end)
//!
//! One scheduled submission per Bilanzierungsmonat: the background scheduler
//! files from `run_hour_utc` (default 05:00 UTC) on the configured Werktag after
//! period end (`erstaufschlag_werktag`, default 12 — the last Werktag of the
//! Erstaufschlag window) until that window closes, up to [`VERSUCHE`] times an
//! hour apart. The window a run lands in decides its Datenstatus:
//!
//! | Window | Werktage after period end | Datenstatus of a new version |
//! |---|---|---|
//! | Erstaufschlag (BKA) | 1.–12. WT | Abrechnungsdaten directly |
//! | Clearing (BKA) | 13.–30. WT | Prüfdaten, promoted by positive Prüfmitteilung |
//! | Clearing (KBKA) | 31. WT – end of the 7th month | Prüfdaten |
//!
//! ## Configuration (`[mabis]` in `netzbilanzd.toml`)
//!
//! ```toml
//! edmd_url     = "http://edmd:8380"   # required when [mabis] is present
//! edmd_api_key = "env:NETZBILANZD_EDMD_API_KEY"
//!
//! [mabis]
//! sender_mp_id   = "9900357000004"     # Netzbetreiber, NAD+MS
//! receiver_mp_id = "9900077000006"     # BIKO, NAD+MR
//!
//! [mabis.schedule]
//! erstaufschlag_werktag = 12  # Werktag after the Bilanzierungsmonat (default: 12)
//! run_hour_utc          = 5   # 05:00 UTC = 06:00 CET / 07:00 CEST
//! ```

pub mod config;
pub mod normprofil;
pub mod pg;
pub mod server;
pub mod sync_engine;
pub mod zuordnung;

use std::sync::Arc;

use tokio_util::sync::CancellationToken;

use self::config::Settings;
use self::sync_engine::SyncEngine;

/// Unsuccessful attempts at a month after which the scheduler leaves it to an
/// operator.
pub const VERSUCHE: i64 = 3;

/// The pause between two scheduled attempts: long enough for a peer to be back,
/// short enough for all of them to fit in the window's last day.
const VERSUCHSABSTAND: time::Duration = time::Duration::hours(1);

/// Whether the scheduler owes the month ending `monatsende` a filing at `now`:
/// from `run_hour` UTC on the configured Werktag to the end of the
/// Erstaufschlag. An instance that was down at the hour catches up; one first
/// started after the window files nothing on its own.
fn erstaufschlag_faellig(
    now: time::OffsetDateTime,
    monatsende: time::Date,
    werktag: u32,
    run_hour: u8,
) -> bool {
    let monat = mako_mabis::Bilanzierungsmonat::new(monatsende);
    let ab =
        monat.werktag(werktag).midnight().assume_utc() + time::Duration::hours(run_hour.into());
    now >= ab
        && mako_fristen::berlin_date(now)
            <= monat.werktag(mako_mabis::fristen::BK_SZR_ERSTAUFSCHLAG_WERKTAGE)
}

/// When the scheduler may try the month next; `None` once it is filed or its
/// attempts are used up.
fn naechster_versuch(stand: &pg::Monatsstand) -> Option<time::OffsetDateTime> {
    (!stand.eingereicht && stand.versuche < VERSUCHE).then(|| {
        stand
            .letzter_versuch
            .map_or(time::OffsetDateTime::UNIX_EPOCH, |t| t + VERSUCHSABSTAND)
    })
}

/// A month whose Erstaufschlag closed without a filing. The scheduler leaves
/// it: a version filed now starts as Prüfdaten and needs a positive
/// Prüfmitteilung, which is an operator's to pursue.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct UeberfaelligerMonat {
    /// First day of the Bilanzierungsmonat.
    pub period_from: time::Date,
    /// Its last day.
    pub period_to: time::Date,
    /// Unsuccessful runs of the month.
    pub versuche: i64,
}

/// The months a filing is overdue for at `heute` and still settles: the last
/// one, whether or not a run was ever started, and any earlier one a run failed.
///
/// # Errors
///
/// Propagates database errors.
pub async fn ueberfaellige_monate(
    pool: &sqlx::PgPool,
    tenant: &str,
    heute: time::Date,
) -> Result<Vec<UeberfaelligerMonat>, sqlx::Error> {
    let mut monate = pg::monate_ohne_einreichung(pool, tenant).await?;
    let letzter = sync_engine::previous_month_period(heute);
    if !monate.contains(&letzter) {
        monate.push(letzter);
    }
    let mut out = Vec::new();
    for (period_from, period_to) in monate {
        if !matches!(
            sync_engine::einreichfenster(period_from, period_to, heute),
            Ok((_, pg::SubmissionPhase::Clearing))
        ) {
            continue;
        }
        let stand = pg::monatsstand(pool, tenant, period_from, period_to).await?;
        if !stand.eingereicht {
            out.push(UeberfaelligerMonat {
                period_from,
                period_to,
                versuche: stand.versuche,
            });
        }
    }
    Ok(out)
}

/// `GET /netzbilanzd/metrics` on the operations listener: the overdue months.
///
/// A failed read answers 500, so a scrape shows the gap instead of a zero that
/// reads as „nothing is overdue“.
pub fn operations(pool: sqlx::PgPool, tenant: String) -> axum::Router {
    axum::Router::new().route(
        "/netzbilanzd/metrics",
        axum::routing::get(move || {
            let (pool, tenant) = (pool.clone(), tenant.clone());
            async move {
                let monate = ueberfaellige_monate(&pool, &tenant, mako_fristen::heute())
                    .await
                    .map_err(|e| mako_service::ApiError::Internal(e.into()))?;
                Ok::<_, mako_service::ApiError>(format!(
                    "# HELP netzbilanzd_mabis_months_overdue Bilanzierungsmonate past their \
                     Erstaufschlag without a filing\n\
                     # TYPE netzbilanzd_mabis_months_overdue gauge\n\
                     netzbilanzd_mabis_months_overdue {}\n",
                    monate.len()
                ))
            }
        }),
    )
}

/// Start the scheduler — one scheduled submission per Bilanzierungsmonat.
///
/// BK6-24-174 Anlage 3 Kap. 3.10, Tabelle 2: the Erstaufschlag window for a BK-SZR
/// runs to the 12. Werktag after the Bilanzierungsmonat. Submitting on that last
/// Werktag gives the aggregate the most complete input while the BIKO still
/// assigns 'Abrechnungsdaten' automatically — a later version starts as
/// 'Prüfdaten' and needs a positive Prüfmitteilung to settle.
pub fn spawn_scheduler(
    engine: Arc<SyncEngine>,
    settings: Arc<Settings>,
    pool: sqlx::PgPool,
    shutdown: CancellationToken,
) {
    tokio::spawn(async move {
        let submit_wt = settings.mabis.schedule.erstaufschlag_werktag;
        let run_hour = settings.mabis.schedule.run_hour_utc;

        loop {
            tokio::select! {
                () = shutdown.cancelled() => break,
                () = tokio::time::sleep(tokio::time::Duration::from_secs(300)) => {}
            }
            let now = time::OffsetDateTime::now_utc();
            let (from, to) = sync_engine::previous_month_period(mako_fristen::berlin_date(now));
            if !erstaufschlag_faellig(now, to, submit_wt, run_hour) {
                continue;
            }
            let naechster = match pg::monatsstand(&pool, &settings.tenant, from, to).await {
                Ok(stand) => naechster_versuch(&stand),
                Err(e) => {
                    tracing::warn!(
                        error = %e,
                        "netzbilanzd mabis: cannot read the month's runs — skipping this tick \
                         rather than risking a duplicate filing"
                    );
                    continue;
                }
            };
            if naechster.is_none_or(|ab| now < ab) {
                continue;
            }
            let sperre = match pg::Monatssperre::nehmen(&pool, &settings.tenant, from, to).await {
                Ok(Some(sperre)) => sperre,
                Ok(None) => continue,
                Err(e) => {
                    tracing::warn!(error = %e, "netzbilanzd mabis: cannot take the month");
                    continue;
                }
            };

            match engine.run_aggregation(sperre, None, None).await {
                Ok(id) => tracing::info!(
                    run_id = %id, werktag = submit_wt,
                    "netzbilanzd mabis: scheduled Summenzeitreihe submission completed"
                ),
                Err(e) => tracing::warn!(
                    error = %e,
                    "netzbilanzd mabis: scheduled Summenzeitreihe submission failed"
                ),
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use time::macros::{date, datetime};

    use super::*;

    /// November 2026 ends on a Monday; its 10. Werktag is 14.12., its 12. is
    /// 16.12.
    #[test]
    fn the_month_is_due_from_the_hour_to_the_end_of_the_erstaufschlag() {
        let faellig = |now| erstaufschlag_faellig(now, date!(2026 - 11 - 30), 10, 5);
        assert!(!faellig(datetime!(2026-12-14 04:59 UTC)));
        // Already the 14th in Berlin, and past five by the clock.
        assert!(!faellig(datetime!(2026-12-13 23:30 UTC)));
        assert!(faellig(datetime!(2026-12-14 05:00 UTC)));
        assert!(faellig(datetime!(2026-12-15 01:00 UTC)), "it catches up");
        assert!(faellig(datetime!(2026-12-16 22:59 UTC)));
        assert!(
            !faellig(datetime!(2026-12-16 23:00 UTC)),
            "the 17th in Berlin"
        );
    }

    #[test]
    fn a_failing_month_is_tried_three_times_an_hour_apart() {
        let t = datetime!(2026-12-16 05:00 UTC);
        let stand = |eingereicht, versuche| pg::Monatsstand {
            eingereicht,
            versuche,
            letzter_versuch: (versuche > 0).then_some(t),
        };
        assert!(naechster_versuch(&stand(false, 0)).is_some_and(|ab| ab <= t));
        assert_eq!(
            naechster_versuch(&stand(false, 2)),
            Some(t + time::Duration::hours(1))
        );
        assert_eq!(naechster_versuch(&stand(false, 3)), None);
        assert_eq!(naechster_versuch(&stand(true, 1)), None);
    }
}
