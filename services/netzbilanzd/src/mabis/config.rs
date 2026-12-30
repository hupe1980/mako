//! The `[mabis]` section of `netzbilanzd.toml`.
//!
//! The module files under the host's tenant and through the host's `edmd`,
//! `marktd` and `makod` upstreams; this section adds only what a MaBiS filing
//! needs and the billing surface does not: who files, who receives, and when.
//! Which series are filed follows from `marktd`'s master data.

use mako_mabis::fristen::BK_SZR_ERSTAUFSCHLAG_WERKTAGE;
use serde::Deserialize;

/// `[mabis]` — present when this Netzbetreiber files Summenzeitreihen.
///
/// Absent, the MaBiS routes are not mounted and no scheduler runs: a Gas-only
/// Netzbetreiber bills from this daemon and files no MSCONS 13003.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MabisConfig {
    /// MP-ID of the filing Netzbetreiber. Used in MSCONS `NAD+MS`.
    pub sender_mp_id: String,
    /// MP-ID of the BIKO, who forwards each BK-SZR to the BKV (BK6-24-174
    /// Anlage 3 Kap. 10.9.2 Nr. 3). Used in MSCONS `NAD+MR`.
    pub receiver_mp_id: String,
    /// When the scheduled submission runs.
    #[serde(default)]
    pub schedule: ScheduleConfig,
}

/// `[mabis.schedule]`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScheduleConfig {
    /// Werktag after the Bilanzierungsmonat on which to submit, 1–12.
    ///
    /// BK6-24-174 Anlage 3 Kap. 3.10, Tabelle 2: the Erstaufschlag window for a
    /// BK-SZR is the 1.–12. Werktag. Submitting on the last of them, the
    /// default, maximises the input data while the BIKO still assigns
    /// `Abrechnungsdaten` directly; a version sent later starts as `Prüfdaten`.
    #[serde(default = "default_erstaufschlag_werktag")]
    pub erstaufschlag_werktag: u32,
    /// UTC hour (0–23) to run submissions. Default: 5 (= 06:00 CET).
    #[serde(default = "default_run_hour")]
    pub run_hour_utc: u8,
}

fn default_erstaufschlag_werktag() -> u32 {
    BK_SZR_ERSTAUFSCHLAG_WERKTAGE
}
fn default_run_hour() -> u8 {
    5
}

impl Default for ScheduleConfig {
    fn default() -> Self {
        Self {
            erstaufschlag_werktag: default_erstaufschlag_werktag(),
            run_hour_utc: default_run_hour(),
        }
    }
}

impl MabisConfig {
    /// Every finding about a section whose schedule never files, or files after
    /// the Erstaufschlag has closed.
    #[must_use]
    pub fn validate(&self) -> Vec<mako_service::Befund> {
        use mako_service::findings::{Befund, Bereich};
        let mut out = Vec::new();
        let werktag = self.schedule.erstaufschlag_werktag;
        if !(1..=BK_SZR_ERSTAUFSCHLAG_WERKTAGE).contains(&werktag) {
            out.push(
                Befund::blockiert(
                    "mabis.schedule.erstaufschlag_werktag",
                    format!(
                        "erstaufschlag_werktag = {werktag} lies outside the Erstaufschlag of a \
                         BK-SZR, the 1. to {BK_SZR_ERSTAUFSCHLAG_WERKTAGE}. Werktag after the \
                         Bilanzierungsmonat (BK6-24-174 Anlage 3 Kap. 3.10): a version filed \
                         later is Prüfdaten and settles only after a positive Prüfmitteilung"
                    ),
                )
                .bereich(Bereich::Bilanzierung),
            );
        }
        if self.schedule.run_hour_utc > 23 {
            out.push(
                Befund::blockiert(
                    "mabis.schedule.run_hour_utc",
                    format!(
                        "run_hour_utc = {} is not an hour of the day, so no scheduled \
                         submission would ever run",
                        self.schedule.run_hour_utc
                    ),
                )
                .bereich(Bereich::Bilanzierung),
            );
        }
        out
    }
}

/// What the module runs on: the host's tenant and the `[mabis]` section.
#[derive(Debug, Clone)]
pub struct Settings {
    /// Tenant identifier — data-isolation key written to every database row.
    /// Typically the operator's BDEW- or DVGW-Codenummer, but any stable unique
    /// string is valid.
    pub tenant: String,
    /// The `[mabis]` section.
    pub mabis: MabisConfig,
}
