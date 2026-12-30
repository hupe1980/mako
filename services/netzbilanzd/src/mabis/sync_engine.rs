//! Core aggregation + submission engine of the `mabis` module.
//!
//! One run forms and files the BK-SZR (Kategorie A) of a Bilanzierungsmonat:
//! 1. Read the MaLos (`edmd`), their Bilanzierungen and the activated
//!    MaBiS-Zählpunkte (`marktd`)
//! 2. Assign every day of every MaLo to its series ([`super::zuordnung`])
//! 3. Sum the quarter-hours, or the normiertes Profil times the agreed quantity,
//!    with `mako-mabis::SummenzeitreiheBuilder`
//! 4. Submit each series as MSCONS 13003 via the makod command API
//! 5. Persist run and series status to PostgreSQL

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result};
use mako_engine::types::Pruefidentifikator;
use mako_mabis::{
    BilanzierungsgebietId, Bilanzierungsmonat, BilanzkreisId, Energierichtung, Familie, Kategorie,
    MabisZaehlpunktId, MaloZeitreihentyp, Phase, Summenzeitreihe, SummenzeitreiheBuilder,
    SzrKombination, Zeitreihe,
};
use mako_markt::repository::BilanzierungszuordnungRecord;
use rust_decimal::{Decimal, RoundingStrategy};
use time::{Date, Duration, OffsetDateTime};
use tracing::{error, info, warn};
use uuid::Uuid;

use super::config::Settings;
use super::normprofil::{self, Normprofil};
use super::pg;
use super::pg::{Abrechnungslauf, SubmissionPhase};
use super::zuordnung::{MaloZuordnung, zuordnen};
use mako_service::http::Upstream;

/// How many months of quarter-hours are read from `edmd` at once.
///
/// One read per MaLo in sequence takes hours for a grid area of tens of
/// thousands, past the submission window; every one at once is a month of
/// readings per MaLo in memory and on `edmd`'s store.
const EDMD_CONCURRENCY: usize = 16;

/// Prüfidentifikator for "Übertragung Summenzeitreihe" (MSCONS AHB 3.2 Kap. 8.3.1).
pub const MSCONS_SUMMENZEITREIHE_PID: Pruefidentifikator = Pruefidentifikator::const_new(13003);

/// The BK-SZR (Kategorie A): the series the Netzbetreiber owes the BIKO
/// (BK6-24-174 Anlage 3 Tabelle 1, S. 8).
fn bk_szr_a() -> Zeitreihe {
    Zeitreihe::new(Familie::BkSzr, Some(Kategorie::A)).expect("Tabelle 1 defines the BK-SZR A")
}

/// The `mabis.summenzeitreihe.uebermitteln` command that files `summenzeitreihe`
/// with makod as MSCONS 13003.
///
/// The Prüfidentifikator travels on the payload rather than being left for the
/// renderer to infer from the command name: the two sides agree on these keys
/// by convention, and a filer that cannot state what it filed cannot be audited
/// against the AHB it filed under.
///
/// EDIFACT wants its own date formats: the Bilanzierungsmonat is `CCYYMM`
/// (DTM+492, format 610), the Versionsangabe `CCYYMMDDHHMMSSZZZ` (DTM+293,
/// format 304), and each slot bound `CCYYMMDDHHMMZZZ` (format 303).
fn summenzeitreihe_command(szr: &Summenzeitreihe) -> serde_json::Value {
    serde_json::json!({
        "command": mako_markt::commands::MABIS_SUMMENZEITREIHE_UEBERMITTELN,
        "marktrolle": "NB",
        "payload": {
            "pruefidentifikator": MSCONS_SUMMENZEITREIHE_PID.as_u32(),
            "mabis_zp_id": szr.mabis_zp_id,
            "bilanzierungsgebiet_id": szr.kombination.bilanzierungsgebiet_id.as_ref(),
            "obis_code": szr.kombination.zeitreihentyp.obis_kennzahl(),
            "series": mako_mabis::cav_aus_zeitreihe(bk_szr_a(), None),
            "balancing_period": fmt_edifact_month(szr.period_from),
            "version": fmt_edifact_version(szr.version),
            "sender_mp_id": szr.sender_mp_id,
            "receiver_mp_id": szr.receiver_mp_id,
            "intervals": szr.intervals.iter().map(|iv| serde_json::json!({
                "from": fmt_edifact_instant(iv.from),
                "to": fmt_edifact_instant(iv.to),
                "quantity_kwh": iv.quantity_kwh.to_string(),
            })).collect::<Vec<_>>(),
        }
    })
}

/// Bilanzierungsmonat as EDIFACT format 610 (`CCYYMM`).
///
/// Read on the Berlin calendar: a month begins at 22:00 or 23:00 UTC of the
/// day before, so the UTC month of its first instant is the previous one.
fn fmt_edifact_month(period_from: OffsetDateTime) -> String {
    let d = mako_fristen::berlin_date(period_from);
    format!("{:04}{:02}", d.year(), u8::from(d.month()))
}

/// Versionsangabe as EDIFACT format 304 (`CCYYMMDDHHMMSSZZZ`).
///
/// The offset is written explicitly because the version orders submissions; a
/// value whose zone is implied cannot be compared across a DST boundary.
fn fmt_edifact_version(t: OffsetDateTime) -> String {
    let t = t.to_offset(time::UtcOffset::UTC);
    format!(
        "{:04}{:02}{:02}{:02}{:02}{:02}+00",
        t.year(),
        u8::from(t.month()),
        t.day(),
        t.hour(),
        t.minute(),
        t.second()
    )
}

/// The settlement window `[from, to)` for a Bilanzierungsmonat, as UTC instants.
///
/// `period_to` is the **inclusive** last day of the month, so the exclusive end
/// is the following Berlin midnight. The grid MaBiS settles on is the German
/// calendar day, which [`mako_fristen::berlin_midnight`] tiles across both DST
/// transitions; a window of UTC midnights is an hour out of phase with it and
/// four slots short or long in the two months that change offset.
#[must_use]
pub fn aggregation_window(period_from: Date, period_to: Date) -> (OffsetDateTime, OffsetDateTime) {
    let end = period_to.next_day().unwrap_or(period_to);
    (
        mako_fristen::berlin_midnight(period_from),
        mako_fristen::berlin_midnight(end),
    )
}

/// Idempotency key for one Summenzeitreihe submission.
///
/// `makod` requires the header on every command and rejects the request with
/// 422 `missing_idempotency_key` otherwise. It never compares the key, but a
/// retry must still present the same one: the key ties the attempts of one
/// submission together in makod's log, and the identity of a submission is
/// exactly (run, Bilanzierungsgebiet, Bilanzkreis, Zeitreihentyp, Version).
#[must_use]
pub fn idempotency_key(run_id: Uuid, k: &SzrKombination, version: OffsetDateTime) -> String {
    format!(
        "mabis-szr-{run_id}-{}-{}-{}-{}",
        k.bilanzierungsgebiet_id,
        k.bilanzkreis_id,
        k.zeitreihentyp,
        fmt_edifact_version(version)
    )
}

/// Truncate a version timestamp to whole seconds.
///
/// The wire value (MSCONS SG6 DTM+293, format 304) carries seconds and no more,
/// so a stored version with sub-second precision can never be matched again when
/// the BIKO echoes it back in a Datenstatus or Prüfmitteilung.
#[must_use]
pub fn truncate_to_seconds(t: OffsetDateTime) -> OffsetDateTime {
    t.replace_nanosecond(0).unwrap_or(t)
}

/// Interval bound as EDIFACT format 303 (`CCYYMMDDHHMMZZZ`).
fn fmt_edifact_instant(t: OffsetDateTime) -> String {
    let t = t.to_offset(time::UtcOffset::UTC);
    format!(
        "{:04}{:02}{:02}{:02}{:02}+00",
        t.year(),
        u8::from(t.month()),
        t.day(),
        t.hour(),
        t.minute()
    )
}

/// The submission window a BK-SZR for `period_from..=period_to` falls in when
/// it is filed on `today` (BK6-24-174 Anlage 3 Kap. 3.10, Tabelle 2).
///
/// The Datenstatus the BIKO will assign follows from it, so it comes from the
/// calendar rather than from the caller.
///
/// # Errors
///
/// The period is not one calendar month, or no version for it can change a
/// settlement on `today`.
pub fn einreichfenster(
    period_from: Date,
    period_to: Date,
    today: Date,
) -> Result<(Abrechnungslauf, SubmissionPhase), String> {
    let monat = Bilanzierungsmonat::enthaltend(period_from);
    if period_from.day() != 1 || period_to != monat.monatsende() {
        return Err(format!(
            "{period_from} to {period_to} is not one calendar month: a BK-SZR covers a whole \
             Bilanzierungsmonat (BK6-24-174 Anlage 3 Tabelle 1)"
        ));
    }
    match monat.phase(bk_szr_a(), today) {
        Phase::Erstaufschlag => Ok((Abrechnungslauf::Bka, SubmissionPhase::Erstaufschlag)),
        Phase::Clearing => Ok((Abrechnungslauf::Bka, SubmissionPhase::Clearing)),
        Phase::Kbka => Ok((Abrechnungslauf::Kbka, SubmissionPhase::Clearing)),
        Phase::Vorlaufend => Err(format!(
            "the Bilanzierungsmonat ending {period_to} is not over"
        )),
        Phase::ZwischenLaeufen | Phase::Geschlossen => Err(format!(
            "no version for the Bilanzierungsmonat ending {period_to} can change a settlement any \
             more: the KBKA clearing window has closed (BK6-24-174 Anlage 3 Kap. 3.10)"
        )),
    }
}

/// What a correction files again.
#[derive(Debug, Clone)]
pub struct Korrektur {
    /// The run being corrected.
    pub run_id: Uuid,
    /// The series of it that are filed again, by `submission_series.id`. No
    /// other series of the month is touched.
    pub series: Vec<Uuid>,
}

/// One series and how many MaLos went into it.
struct KombinationSeries {
    series: Summenzeitreihe,
    malo_count: usize,
}

/// What a run's aggregation came to.
struct Aggregat {
    series: Vec<KombinationSeries>,
    malo_count: usize,
    uenb_malo_count: usize,
    ruhend_malo_count: usize,
    fremdnetz_malo_count: usize,
    nullwert_count: usize,
}

/// The Marktlokationen balanced on one profile in one series for one span.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Profilgruppe {
    kombination: SzrKombination,
    profil: String,
    von: OffsetDateTime,
    bis: OffsetDateTime,
}

impl Aggregat {
    fn figures(&self) -> pg::RunFigures {
        let count = |n: usize| i32::try_from(n).unwrap_or(i32::MAX);
        pg::RunFigures {
            malo_count: count(self.malo_count),
            uenb_malo_count: count(self.uenb_malo_count),
            ruhend_malo_count: count(self.ruhend_malo_count),
            fremdnetz_malo_count: count(self.fremdnetz_malo_count),
            nullwert_count: count(self.nullwert_count),
            interval_count: count(self.series.iter().map(|s| s.series.interval_count()).sum()),
            total_kwh: self.series.iter().map(|s| s.series.total_kwh()).sum(),
            has_substituted: self
                .series
                .iter()
                .any(|s| s.series.has_substituted_values()),
        }
    }
}

/// Which series of the aggregate a submission pass sends.
enum Auswahl {
    /// Every one the BIKO does not already hold.
    Ohne(BTreeSet<SzrKombination>),
    /// Exactly these, each answering the filed series beside it.
    Korrektur(BTreeMap<SzrKombination, Uuid>),
}

/// What a submission pass put on the wire.
enum Filed {
    /// At least one series went out. Carries the first one's reference, which
    /// is what the run row records.
    Submitted {
        message_ref: String,
        process_id: Option<Uuid>,
    },
    /// Nothing was owed: the BIKO already holds every series of the month, or
    /// the ÜNB aggregates every MaLo. A completed run, not an empty submission.
    Nothing,
}

/// What a MaLo metered in the period, by direction.
struct Messwerte {
    entnahme: Vec<metering::MeterInterval>,
    einspeisung: Vec<metering::MeterInterval>,
}

impl Messwerte {
    fn richtung(&self, r: Energierichtung) -> &[metering::MeterInterval] {
        match r {
            Energierichtung::Entnahme => &self.entnahme,
            Energierichtung::Einspeisung => &self.einspeisung,
        }
    }
}

fn instant(ts: metering::prelude::Timestamp) -> OffsetDateTime {
    OffsetDateTime::from_unix_timestamp_nanos(ts.as_nanosecond())
        .expect("metering timestamp fits OffsetDateTime")
}

/// The intervals that begin inside `[von, bis)`.
fn im_span(
    intervals: &[metering::MeterInterval],
    von: OffsetDateTime,
    bis: OffsetDateTime,
) -> impl Iterator<Item = &metering::MeterInterval> {
    intervals
        .iter()
        .filter(move |iv| (von..bis).contains(&instant(iv.from())))
}

/// What a metered MaLo contributed: which quarter-hours were summed, which
/// carried an Ersatzwert and which were filed as zero.
fn messwert_beitrag(
    malo_id: &str,
    anteil: &super::zuordnung::Anteil,
    intervals: &[metering::MeterInterval],
    nullwerte: usize,
) -> pg::MaloBeitrag {
    let (mut interval_count, mut substituted_count, mut total_kwh) = (0, 0, Decimal::ZERO);
    for iv in
        im_span(intervals, anteil.von, anteil.bis).filter(|iv| mako_mabis::summierbar(iv.quality()))
    {
        interval_count += 1;
        total_kwh += iv.value();
        substituted_count += i32::from(matches!(
            iv.quality(),
            metering::QualityFlag::Substituted | metering::QualityFlag::Corrected
        ));
    }
    pg::MaloBeitrag {
        malo_id: malo_id.to_owned(),
        kombination: anteil.kombination.clone(),
        von: anteil.von,
        bis: anteil.bis,
        interval_count,
        total_kwh,
        substituted_count,
        nullwert_count: i32::try_from(nullwerte).unwrap_or(i32::MAX),
        profil: None,
    }
}

// ── SyncEngine ────────────────────────────────────────────────────────────────

/// MaLos per page of the discovery — the most `edmd` answers at once.
const DISCOVERY_PAGE: usize = 5_000;

/// Core aggregation and submission engine.
pub struct SyncEngine {
    pool: sqlx::PgPool,
    edmd: Upstream,
    marktd: Upstream,
    makod: Upstream,
    cfg: std::sync::Arc<Settings>,
}

impl SyncEngine {
    /// Create a new engine over the host's upstreams.
    ///
    /// A Lastgang fetch reads a month of quarter-hourly values, so the caller
    /// gives `edmd` a longer request timeout than the shared default; the
    /// master-data and command calls keep it. All three carry the no-redirect
    /// SSRF guard of `mako_service::http`.
    #[must_use]
    pub fn new(
        pool: sqlx::PgPool,
        cfg: std::sync::Arc<Settings>,
        edmd: Upstream,
        marktd: Upstream,
        makod: Upstream,
    ) -> Self {
        Self {
            edmd,
            marktd,
            makod,
            pool,
            cfg,
        }
    }

    /// Form and file the BK-SZR of a Bilanzierungsmonat.
    ///
    /// Returns the run ID of the created submission record.
    ///
    /// # Errors
    ///
    /// Why the run did not file every series it owed. A run that got as far as
    /// a record carries the same reason in its `error_msg`.
    pub async fn run_aggregation(
        &self,
        sperre: pg::Monatssperre,
        korrektur: Option<Korrektur>,
        as_of: Option<OffsetDateTime>,
    ) -> Result<Uuid> {
        let result = self.lauf(sperre.period(), korrektur, as_of).await;
        sperre.freigeben().await;
        result
    }

    /// The run itself, under the month's lock.
    async fn lauf(
        &self,
        (period_from, period_to): (Date, Date),
        korrektur: Option<Korrektur>,
        as_of: Option<OffsetDateTime>,
    ) -> Result<Uuid> {
        for tot in pg::abgebrochene_laeufe(&self.pool, &self.cfg.tenant, (period_from, period_to))
            .await
            .context("read the month's runs without an outcome")?
        {
            self.mark_failed_and_emit(
                tot.id,
                period_from,
                period_to,
                &tot.abrechnungslauf,
                &tot.phase,
                "netzbilanzd stopped before this run had an outcome; a series it had sent \
                 without recording the answer goes out again under a higher version",
            )
            .await;
        }
        let cfg = &self.cfg;
        // The Bilanzierungsmonat is civil, so the phase runs off the Berlin date
        // — a UTC date is a day behind for the first hour of every local day.
        let (abrechnungslauf, phase) =
            einreichfenster(period_from, period_to, mako_fristen::heute())
                .map_err(anyhow::Error::msg)?;

        // The version is ascending per Kap. 3.8.2 and truncated to whole seconds,
        // because that is all the wire carries. A resubmission for the same
        // period is a new version rather than a replacement of the previous row.
        let version = truncate_to_seconds(OffsetDateTime::now_utc());
        // committed apart: the run row the work reports on, `pending` until the
        // filing has an outcome.
        let run_id = pg::insert_run(
            &self.pool,
            pg::InsertRunParams {
                period_from,
                period_to,
                version,
                abrechnungslauf,
                phase,
                corrects: korrektur.as_ref().map(|k| (k.run_id, k.series.as_slice())),
                sender_mp_id: &cfg.mabis.sender_mp_id,
                receiver_mp_id: &cfg.mabis.receiver_mp_id,
                tenant: &cfg.tenant,
            },
        )
        .await
        .context("failed to create submission_run record")?;

        info!(
            run_id = %run_id,
            period_from = %period_from,
            period_to = %period_to,
            abrechnungslauf = abrechnungslauf.as_str(),
            phase = phase.as_str(),
            "netzbilanzd mabis: starting Summenzeitreihe aggregation run"
        );

        match self
            .form_and_file(run_id, period_from, period_to, version, korrektur, as_of)
            .await
        {
            Ok(()) => Ok(run_id),
            Err(e) => {
                warn!(run_id = %run_id, error = %format!("{e:#}"), "netzbilanzd mabis: run failed");
                self.mark_failed_and_emit(
                    run_id,
                    period_from,
                    period_to,
                    abrechnungslauf.as_str(),
                    phase.as_str(),
                    &format!("{e:#}"),
                )
                .await;
                Err(e)
            }
        }
    }

    /// Everything between the run row and its outcome.
    async fn form_and_file(
        &self,
        run_id: Uuid,
        period_from: Date,
        period_to: Date,
        version: OffsetDateTime,
        korrektur: Option<Korrektur>,
        as_of: Option<OffsetDateTime>,
    ) -> Result<()> {
        // Read before the aggregation, and a failure is not an empty skip list:
        // „I cannot find out what has been filed" and „nothing has been filed"
        // lead to opposite actions. The month can be retried, an over-filed
        // month cannot be withdrawn.
        let auswahl = match &korrektur {
            Some(k) => {
                let ziele = pg::series_kombinationen(&self.pool, k.run_id, &k.series)
                    .await
                    .context("read the series to correct")?;
                anyhow::ensure!(
                    !ziele.is_empty() && ziele.len() == k.series.len(),
                    "{} of the {} series to correct are filed series of run {}",
                    ziele.len(),
                    k.series.len(),
                    k.run_id
                );
                Auswahl::Korrektur(ziele.into_iter().map(|(id, k)| (k, id)).collect())
            }
            None => Auswahl::Ohne(
                pg::acked_for_period(&self.pool, &self.cfg.tenant, period_from, period_to)
                    .await
                    .context(
                        "cannot read which series the BIKO already holds for this period — \
                         refusing to file, because a Summenzeitreihe cannot be withdrawn",
                    )?
                    .into_iter()
                    .collect(),
            ),
        };

        let aggregat = self
            .aggregate(run_id, period_from, period_to, version, as_of, &auswahl)
            .await?;
        let figures = aggregat.figures();
        // committed apart: the aggregation figures; the status stays `pending`
        // until the filing has an outcome.
        pg::update_run_aggregated(&self.pool, run_id, figures)
            .await
            .context("failed to update submission_run")?;

        let filed = self
            .submit_all_to_makod(&aggregat.series, run_id, &auswahl)
            .await?;
        // Nothing of this run's went out, so it has no reference to record: the
        // filings that settle the month are the earlier runs' series.
        let (message_ref, process_id) = match &filed {
            Filed::Submitted {
                message_ref,
                process_id,
            } => (Some(message_ref.as_str()), *process_id),
            Filed::Nothing => (None, None),
        };
        // committed apart: the filing went out and each series is recorded in
        // `submission_series`; an acked run announces nothing.
        pg::mark_acked(&self.pool, run_id, message_ref, process_id)
            .await
            .context("failed to mark run as acked")?;
        info!(
            run_id = %run_id,
            message_ref,
            total_kwh = %figures.total_kwh,
            malo_count = figures.malo_count,
            uenb_malo_count = figures.uenb_malo_count,
            ruhend_malo_count = figures.ruhend_malo_count,
            fremdnetz_malo_count = figures.fremdnetz_malo_count,
            nullwert_count = figures.nullwert_count,
            "netzbilanzd mabis: Bilanzierungsmonat filed, without the Differenz- and \
             Verlustzeitreihe, which mako has no source for"
        );
        Ok(())
    }

    /// Form the month's series, **one per Bilanzierungsgebiet, Bilanzkreis and
    /// Zeitreihentyp**; for a correction only the ones it files.
    ///
    /// A MaLo whose series is not known, whose profile is missing or whose
    /// readings are defective fails the run by name: a Summenzeitreihe missing a
    /// MaLo's energy is indistinguishable from a correct one once the BIKO has
    /// acked it. Quarter-hours without a usable value are filed as zero, as
    /// Kap. 3.8.1 orders, and counted per MaLo.
    async fn aggregate(
        &self,
        run_id: Uuid,
        period_from: Date,
        period_to: Date,
        version: OffsetDateTime,
        as_of: Option<OffsetDateTime>,
        auswahl: &Auswahl,
    ) -> Result<Aggregat> {
        let (from_ts, to_ts) = aggregation_window(period_from, period_to);

        // MaLos with readings, and MaLos with a Bilanzierung: one without the
        // other is a defect the run names.
        let mut bilanzierungen = self.bilanzierungen(from_ts, to_ts).await?;
        for malo_id in self.discover_malos(period_from, period_to).await? {
            bilanzierungen.entry(malo_id).or_default();
        }
        anyhow::ensure!(
            !bilanzierungen.is_empty(),
            "no MaLos discovered for the period — nothing to submit"
        );
        let malos = bilanzierungen.len();

        let mut defekte: Vec<String> = Vec::new();
        let mut zugeordnet: Vec<(String, MaloZuordnung)> = Vec::with_capacity(malos);
        let mut fremdnetz_malo_count = 0;
        for (malo_id, rows) in bilanzierungen {
            let nb = match rows.first() {
                Some(row) => row.nb_mp_id.clone(),
                None => self.netzbetreiber(&malo_id).await?,
            };
            // A tenant that also supplies holds readings of other grids, whose
            // Netzbetreiber files them.
            if nb.is_some_and(|nb| nb != self.cfg.mabis.sender_mp_id) {
                fremdnetz_malo_count += 1;
                continue;
            }
            if rows.is_empty() {
                defekte.push(format!("{malo_id}: marktd holds no Bilanzierung for it"));
                continue;
            }
            match zuordnen(&rows, from_ts, to_ts) {
                Ok(z) => zugeordnet.push((malo_id, z)),
                Err(e) => defekte.push(format!("{malo_id}: {e}")),
            }
        }
        let uenb_malo_count = zugeordnet.iter().filter(|(_, z)| z.uenb).count();
        let ruhend_malo_count = zugeordnet.iter().filter(|(_, z)| z.ruhend).count();

        let zaehlpunkte = self.mabis_zaehlpunkte(period_from).await?;
        let gefragt = |k: &SzrKombination| match auswahl {
            Auswahl::Ohne(_) => true,
            Auswahl::Korrektur(ziele) => ziele.contains_key(k),
        };
        // An active Zählpunkt is owed a series even when no MaLo sums into it,
        // „ggf. auch mit Nullwerten aufgefüllte" (Kap. 3.8.1, S. 19).
        let mut kombinationen: BTreeSet<SzrKombination> = zaehlpunkte.keys().cloned().collect();
        kombinationen.extend(
            zugeordnet
                .iter()
                .flat_map(|(_, z)| z.anteile.iter().map(|a| a.kombination.clone())),
        );
        kombinationen.retain(|k| gefragt(k));
        if let Auswahl::Korrektur(ziele) = auswahl {
            for k in ziele.keys().filter(|k| !kombinationen.contains(*k)) {
                defekte.push(format!(
                    "{k}: to be corrected, but neither a MaLo nor an active MaBiS-Zählpunkt \
                     belongs to it any more"
                ));
            }
        }

        let mut reihen: BTreeMap<SzrKombination, (SummenzeitreiheBuilder, BTreeSet<String>)> =
            BTreeMap::new();
        for k in kombinationen {
            // The Zählpunkt is all the message says about the series, so a
            // missing one is refused, never borrowed from another combination.
            let Some(zp) = zaehlpunkte.get(&k) else {
                defekte.push(format!(
                    "{k}: no MaBiS-Zählpunkt is active — record its activation via PUT \
                     /api/v1/bilanzierungsgebiete/{}/mabis-zp on marktd",
                    k.bilanzierungsgebiet_id
                ));
                continue;
            };
            let builder = SummenzeitreiheBuilder::new(
                k.clone(),
                zp.clone(),
                from_ts,
                to_ts,
                version,
                self.cfg.mabis.sender_mp_id.clone(),
                self.cfg.mabis.receiver_mp_id.clone(),
                mako_mabis::MABIS_SLOT,
            );
            reihen.insert(k, (builder, BTreeSet::new()));
        }

        // Only what decides this run is read: a correction of one series does
        // not wait for the month's readings of every other.
        zugeordnet.retain(|(_, z)| {
            !z.ohne_bilanzierung.is_empty() || z.anteile.iter().any(|a| gefragt(&a.kombination))
        });
        let mut beitraege: Vec<pg::MaloBeitrag> = Vec::new();
        self.profile_einrechnen(
            &zugeordnet,
            period_from,
            &mut reihen,
            &mut beitraege,
            &mut defekte,
        )
        .await?;
        for chunk in zugeordnet.chunks(EDMD_CONCURRENCY) {
            let gelesen = futures::future::join_all(
                chunk
                    .iter()
                    .map(|(malo_id, z)| self.messwerte(malo_id, z, from_ts, to_ts, as_of)),
            )
            .await;
            for ((malo_id, z), werte) in chunk.iter().zip(gelesen) {
                let werte = match werte {
                    Ok(w) => w,
                    Err(e) => {
                        defekte.push(format!("{malo_id}: fetch failed: {e:#}"));
                        continue;
                    }
                };
                for &(von, bis) in &z.ohne_bilanzierung {
                    let kwh: Decimal = [&werte.entnahme, &werte.einspeisung]
                        .into_iter()
                        .flat_map(|w| im_span(w, von, bis))
                        .map(|iv| iv.value().abs())
                        .sum();
                    if !kwh.is_zero() {
                        defekte.push(format!(
                            "{malo_id}: {kwh} kWh metered between {von} and {bis}, where marktd \
                             holds no Bilanzierung"
                        ));
                    }
                }
                for anteil in z.anteile.iter().filter(|a| a.profil.is_none()) {
                    let Some((builder, beitragende)) = reihen.get_mut(&anteil.kombination) else {
                        continue;
                    };
                    let intervals =
                        werte.richtung(anteil.kombination.zeitreihentyp.energierichtung());
                    match builder.add_malo(intervals, anteil.von, anteil.bis) {
                        Ok(nullwerte) => {
                            beitragende.insert(malo_id.clone());
                            beitraege.push(messwert_beitrag(malo_id, anteil, intervals, nullwerte));
                        }
                        Err(e) => defekte.push(format!("{malo_id}: {e}")),
                    }
                }
            }
        }

        if !defekte.is_empty() {
            anyhow::bail!(
                "{} defects over {malos} MaLos, so a Summenzeitreihe would be missing or \
                 misassign energy: {}",
                defekte.len(),
                defekte.join("; ")
            );
        }

        // Non-fatal — the MaLos are in the series — but not silent: this is the
        // audit trail behind a binding filing.
        if let Err(e) = pg::insert_malo_log(&self.pool, run_id, &beitraege).await {
            error!(
                run_id = %run_id, error = %e,
                "netzbilanzd mabis: MaLo contributions not logged — they are summed into the \
                 series but missing from the run's audit trail"
            );
        }
        let nullwert_count = beitraege
            .iter()
            .map(|b| usize::try_from(b.nullwert_count).unwrap_or(0))
            .sum();

        let malo_count = reihen
            .values()
            .flat_map(|(_, m)| m)
            .collect::<BTreeSet<_>>()
            .len();
        Ok(Aggregat {
            series: reihen
                .into_values()
                .map(|(builder, m)| KombinationSeries {
                    series: builder.build(),
                    malo_count: m.len(),
                })
                .collect(),
            malo_count,
            uenb_malo_count,
            ruhend_malo_count,
            fremdnetz_malo_count,
            nullwert_count,
        })
    }

    /// Add the energy of every MaLo balanced on a normiertes Profil.
    ///
    /// The MaLos of one profile, series and span share their curve, so their
    /// quantities are summed first and the curve is scaled once: a grid area of
    /// a hundred thousand Haushalte costs as much as one.
    async fn profile_einrechnen(
        &self,
        zugeordnet: &[(String, MaloZuordnung)],
        erster: Date,
        reihen: &mut BTreeMap<SzrKombination, (SummenzeitreiheBuilder, BTreeSet<String>)>,
        beitraege: &mut Vec<pg::MaloBeitrag>,
        defekte: &mut Vec<String>,
    ) -> Result<()> {
        let anteile = || {
            zugeordnet.iter().flat_map(|(malo_id, z)| {
                z.anteile
                    .iter()
                    .filter_map(move |a| Some((malo_id, a, a.profil.as_ref()?)))
            })
        };
        let mut nutzer: BTreeMap<String, BTreeSet<&String>> = BTreeMap::new();
        for (malo_id, _, p) in anteile().filter(|(_, a, _)| reihen.contains_key(&a.kombination)) {
            nutzer
                .entry(p.bezeichnung.clone())
                .or_default()
                .insert(malo_id);
        }
        let profile = normprofil::laden(
            &self.pool,
            &self.cfg.tenant,
            &nutzer.keys().cloned().collect::<Vec<_>>(),
            erster,
        )
        .await
        .context("read the normierte Profile of the month")?;
        // A missing profile concerns every MaLo on it and is named once.
        for (name, malos) in &nutzer {
            match profile.get(name) {
                None => defekte.push(format!(
                    "profile {name}: no values for the month of {erster}, and {} MaLo(s) are \
                     balanced on it, {} among them — store them via PUT \
                     /api/v1/mabis/profile/{name}",
                    malos.len(),
                    malos.first().map_or("", |m| m.as_str()),
                )),
                Some(Normprofil {
                    divisor: Err(e), ..
                }) => defekte.push(format!("profile {name}: {e}")),
                Some(_) => {}
            }
        }

        let mut gruppen: BTreeMap<Profilgruppe, Vec<(String, Decimal)>> = BTreeMap::new();
        for (malo_id, a, bezug) in anteile() {
            let Some(profil) = profile
                .get(&bezug.bezeichnung)
                .filter(|_| reihen.contains_key(&a.kombination))
            else {
                continue;
            };
            let zrt = a.kombination.zeitreihentyp;
            if profil.zeitreihentyp != zrt {
                defekte.push(format!(
                    "{malo_id}: balanced as {zrt}, but profile {} is one of Zeitreihentyp {}",
                    bezug.bezeichnung, profil.zeitreihentyp
                ));
                continue;
            }
            match bezug.menge(profil.normierung) {
                Ok(menge) => gruppen
                    .entry(Profilgruppe {
                        kombination: a.kombination.clone(),
                        profil: bezug.bezeichnung.clone(),
                        von: a.von,
                        bis: a.bis,
                    })
                    .or_default()
                    .push((malo_id.clone(), menge)),
                Err(e) => defekte.push(format!("{malo_id}: {e}")),
            }
        }

        for (g, malos) in gruppen {
            let (Some(profil), Some((builder, beitragende))) =
                (profile.get(&g.profil), reihen.get_mut(&g.kombination))
            else {
                continue;
            };
            let Ok(divisor) = profil.divisor else {
                continue;
            };
            let summe: Decimal = malos.iter().map(|(_, menge)| menge).sum();
            let count = u32::try_from(malos.len()).unwrap_or(u32::MAX);
            let kurve =
                match builder.add_profile(&profil.werte, summe / divisor, count, g.von, g.bis) {
                    Ok(kurve) => kurve,
                    Err(e) => {
                        defekte.push(format!("profile {}: {e}", g.profil));
                        continue;
                    }
                };
            let slots = (g.bis - g.von).whole_minutes() / 15;
            for (malo_id, menge) in malos {
                beitragende.insert(malo_id.clone());
                beitraege.push(pg::MaloBeitrag {
                    malo_id,
                    kombination: g.kombination.clone(),
                    von: g.von,
                    bis: g.bis,
                    interval_count: i32::try_from(slots).unwrap_or(i32::MAX),
                    total_kwh: (menge * kurve / divisor)
                        .round_dp_with_strategy(3, RoundingStrategy::MidpointAwayFromZero),
                    substituted_count: 0,
                    nullwert_count: 0,
                    profil: Some(g.profil.clone()),
                });
            }
        }
        Ok(())
    }

    /// The Netzbetreiber marktd's grid record names for a MaLo that has
    /// readings and no Bilanzierung.
    async fn netzbetreiber(&self, malo_id: &str) -> Result<Option<String>> {
        let grid: Option<serde_json::Value> = self
            .marktd
            .json(self.marktd.get(&format!("/api/v1/malos/{malo_id}/grid")))
            .await
            .with_context(|| format!("marktd grid record of {malo_id}"))?;
        Ok(grid.and_then(|g| g["nb_mp_id"].as_str().map(str::to_owned)))
    }

    /// Every Strom Bilanzierung in force during the period, by MaLo, read from
    /// marktd page by page.
    async fn bilanzierungen(
        &self,
        von: OffsetDateTime,
        bis: OffsetDateTime,
    ) -> Result<BTreeMap<String, Vec<BilanzierungszuordnungRecord>>> {
        use time::format_description::well_known::Rfc3339;
        let mut out: BTreeMap<String, Vec<BilanzierungszuordnungRecord>> = BTreeMap::new();
        let mut nach: Option<String> = None;
        loop {
            let mut query = vec![
                ("von", von.format(&Rfc3339)?),
                ("bis", bis.format(&Rfc3339)?),
            ];
            query.extend(nach.clone().map(|n| ("nach", n)));
            let mut page: serde_json::Value = self
                .marktd
                .json(self.marktd.get("/api/v1/bilanzierungen").query(&query))
                .await
                .context("marktd Bilanzierungen of the period")?
                .context("marktd serves no Bilanzierungen")?;
            // A list that does not say whether it goes on reads as complete.
            let weiter = page
                .get("weiter")
                .context("marktd's Bilanzierungen do not say whether they are complete (`weiter`)")?
                .as_str()
                .map(str::to_owned);
            let rows: Vec<BilanzierungszuordnungRecord> =
                serde_json::from_value(page["bilanzierungen"].take())
                    .context("marktd's Bilanzierungen are not readable")?;
            for row in rows {
                out.entry(row.malo_id.clone()).or_default().push(row);
            }
            match weiter {
                None => return Ok(out),
                Some(next) if nach.as_ref().is_some_and(|n| next <= *n) => {
                    anyhow::bail!("marktd's Bilanzierungen do not advance past {next}")
                }
                Some(next) => nach = Some(next),
            }
        }
    }

    /// The MaBiS-Zählpunkt active for each combination in the month beginning
    /// `erster`.
    ///
    /// Read once: a Zählpunkt is activated and deactivated only at the start of
    /// a month (Kap. 3.7, S. 17), so the first day speaks for all of it.
    async fn mabis_zaehlpunkte(
        &self,
        erster: Date,
    ) -> Result<BTreeMap<SzrKombination, MabisZaehlpunktId>> {
        #[derive(serde::Deserialize)]
        struct Eintrag {
            bilanzierungsgebiet: String,
            bilanzkreis: String,
            zeitreihentyp: String,
            mabis_zp_id: String,
        }
        let rows: Vec<Eintrag> = self
            .marktd
            .json(
                self.marktd
                    .get("/api/v1/mabis-zp")
                    .query(&[("stichtag", erster.to_string())]),
            )
            .await
            .context("marktd MaBiS-Zählpunkte")?
            .context("marktd serves no MaBiS-Zählpunkte")?;
        let mut out = BTreeMap::new();
        let mut vergeben = BTreeSet::new();
        for r in rows {
            // marktd refuses a malformed entry on write; the submission is the
            // step that cannot be undone, so it does not take that on trust.
            let kombination = SzrKombination {
                bilanzierungsgebiet_id: BilanzierungsgebietId::new(&r.bilanzierungsgebiet)
                    .with_context(|| format!("MaBiS-Zählpunkt {}", r.mabis_zp_id))?,
                bilanzkreis_id: BilanzkreisId::new(&r.bilanzkreis)
                    .with_context(|| format!("MaBiS-Zählpunkt {}", r.mabis_zp_id))?,
                zeitreihentyp: MaloZeitreihentyp::from_code(&r.zeitreihentyp).with_context(
                    || format!("MaBiS-Zählpunkt {}: {}", r.mabis_zp_id, r.zeitreihentyp),
                )?,
            };
            let zp = MabisZaehlpunktId::new(&r.mabis_zp_id)
                .with_context(|| format!("marktd's MaBiS-Zählpunkt for {kombination}"))?;
            anyhow::ensure!(
                vergeben.insert(zp.as_str().to_owned()),
                "marktd lists MaBiS-Zählpunkt {} for two combinations",
                r.mabis_zp_id
            );
            if let Some(doppelt) = out.insert(kombination.clone(), zp) {
                anyhow::bail!(
                    "marktd lists a second active MaBiS-Zählpunkt for {kombination}: {}",
                    doppelt.as_str()
                );
            }
        }
        Ok(out)
    }

    /// Every Strom MaLo with readings in the window, read from edmd page by page.
    ///
    /// MaBiS settles electricity: gas balances through GaBi Gas, on the 06:00
    /// Gastag and against a Marktgebiet. `edmd` serves both commodities, and a
    /// gas MaLo in the Summenzeitreihe is energy that is not the BIKO's to
    /// settle, in a filing it cannot tell from a correct one.
    async fn discover_malos(&self, from: Date, to: Date) -> Result<Vec<String>> {
        let mut malo_ids: Vec<String> = Vec::new();
        let mut nach: Option<String> = None;
        loop {
            let mut query = vec![
                ("from", from.to_string()),
                ("to", to.to_string()),
                ("tenant", self.cfg.tenant.clone()),
                ("sparte", "STROM".to_owned()),
                ("limit", DISCOVERY_PAGE.to_string()),
            ];
            query.extend(nach.clone().map(|n| ("nach", n)));
            let data: serde_json::Value = self
                .edmd
                .json(self.edmd.get("/api/v1/billing-periods").query(&query))
                .await
                .context("edmd MaLo discovery")?
                .context("edmd has no billing periods for the tenant in this period")?;
            // A list that does not say whether it goes on reads as „that is all
            // of them", and a Summenzeitreihe filed from it is short by every
            // MaLo it left out — a figure the BIKO accepts and nobody detects.
            let (Some(periods), Some(weiter)) =
                (data["billing_periods"].as_array(), data.get("weiter"))
            else {
                anyhow::bail!(
                    "edmd billing-periods response carries no `billing_periods` or does not say \
                     whether it is complete (`weiter`); got keys: {:?}",
                    data.as_object().map(|o| o.keys().collect::<Vec<_>>())
                );
            };
            for p in periods {
                let malo_id = p["malo_id"]
                    .as_str()
                    .context("edmd listed a billing period without its malo_id")?;
                if p["sparte"]
                    .as_str()
                    .is_none_or(|s| !s.eq_ignore_ascii_case("STROM"))
                {
                    anyhow::bail!(
                        "edmd answered a discovery of Strom with MaLo {malo_id} of Sparte {} — \
                         refusing to file its energy with the BIKO",
                        p["sparte"]
                    );
                }
                malo_ids.push(malo_id.to_owned());
            }
            match weiter.as_str() {
                None => break,
                // The list is in `malo_id` order, so a cursor that does not
                // advance would read the same page forever.
                Some(next) if nach.as_deref().is_some_and(|n| next <= n) => {
                    anyhow::bail!("edmd's MaLo discovery does not advance past {next}")
                }
                Some(next) => nach = Some(next.to_owned()),
            }
        }
        malo_ids.sort_unstable();
        malo_ids.dedup();
        Ok(malo_ids)
    }

    /// Read a decimal that edmd may serialise as either a JSON string or number.
    fn parse_decimal(v: &serde_json::Value) -> Option<Decimal> {
        match v {
            serde_json::Value::String(s) => s.parse().ok(),
            serde_json::Value::Number(n) => n.to_string().parse().ok(),
            _ => None,
        }
    }

    // `/energy` carries RFC 3339 instants and the stored `QualityFlag`
    // vocabulary directly, so this side needs neither a BO4E `Zeitraum`
    // re-assembler nor a lossy inverse of edmd's own `Messwertstatus` mapping.

    /// The readings `z` needs: the direction of each of its series, and both
    /// where a span has no Bilanzierung.
    async fn messwerte(
        &self,
        malo_id: &str,
        z: &MaloZuordnung,
        von: OffsetDateTime,
        bis: OffsetDateTime,
        as_of: Option<OffsetDateTime>,
    ) -> Result<Messwerte> {
        let lesen = |r: Energierichtung| async move {
            if z.ohne_bilanzierung.is_empty()
                && z.anteile.iter().all(|a| {
                    a.profil.is_some() || a.kombination.zeitreihentyp.energierichtung() != r
                })
            {
                return Ok(Vec::new());
            }
            self.fetch_energy(malo_id, r, von, bis, as_of).await
        };
        Ok(Messwerte {
            entnahme: lesen(Energierichtung::Entnahme).await?,
            einspeisung: lesen(Energierichtung::Einspeisung).await?,
        })
    }

    /// Fetch a MaLo's quarter-hourly series in one direction from edmd.
    ///
    /// Reads `GET /api/v1/energy/{malo_id}` — edmd's canonical register
    /// projection, one entry per metered slot. MaBiS settles on that grid, so
    /// the resampled endpoints are not interchangeable here: a coarser bucket
    /// preserves the period total but destroys the shape the BIKO settles
    /// against.
    ///
    /// # Why not `/api/v1/lastgang`
    ///
    /// That endpoint returns one BO4E object **per OBIS register**, which is the
    /// right shape for a BO4E export and the wrong input for a settlement
    /// figure: folding it back into one series *is* the projection. An
    /// `ObisCode::is_import` filter, the obvious way to do it, admits the total
    /// register `1-0:1.8.0` **and** the `1-0:1.8.1`/`1-0:1.8.2` that decompose
    /// it — the consumption enters the Summenzeitreihe twice, in a filing the
    /// BIKO cannot withdraw — plus `1-0:1.6.0`, a Jahreshöchstleistung in kW,
    /// and the Fehlerregister `…63`.
    ///
    /// Empty when the MaLo has no reading in the direction; the builder counts
    /// the gap, because it knows the days the MaLo owes.
    async fn fetch_energy(
        &self,
        malo_id: &str,
        richtung: Energierichtung,
        from: OffsetDateTime,
        to: OffsetDateTime,
        as_of: Option<OffsetDateTime>,
    ) -> Result<Vec<metering::MeterInterval>> {
        use time::format_description::well_known::Rfc3339;
        let mut query = vec![
            ("from", from.format(&Rfc3339)?),
            ("to", to.format(&Rfc3339)?),
            (
                "direction",
                match richtung {
                    Energierichtung::Entnahme => "BEZUG",
                    Energierichtung::Einspeisung => "EINSPEISUNG",
                }
                .to_owned(),
            ),
        ];
        // `as_of` reconstructs the data as it stood when an earlier version was
        // filed. A correction under the KBKA has to be able to say what changed
        // since the version the BIKO settled, which requires the earlier state
        // and not just the current one.
        if let Some(ts) = as_of {
            query.push(("as_of", ts.format(&Rfc3339)?));
        }

        let path = format!("/api/v1/energy/{malo_id}");
        let data: Option<serde_json::Value> = self
            .edmd
            .json(self.edmd.get(&path).query(&query))
            .await
            .with_context(|| format!("edmd energy series for {malo_id}"))?;
        data.map_or_else(
            || Ok(Vec::new()),
            |d| Self::parse_energy_series(malo_id, &d),
        )
    }

    /// Turn edmd's projected energy series into typed intervals.
    ///
    /// No register logic here, deliberately: the response is already one series
    /// in one direction, and re-deriving anything from it counts energy twice.
    fn parse_energy_series(
        malo_id: &str,
        data: &serde_json::Value,
    ) -> Result<Vec<metering::MeterInterval>> {
        use time::format_description::well_known::Rfc3339;

        let entries = data["intervals"]
            .as_array()
            .with_context(|| format!("edmd /energy/{malo_id} carried no `intervals` array"))?;

        let mut intervals: Vec<metering::MeterInterval> = Vec::with_capacity(entries.len());
        for iv in entries {
            let instant = |field: &str| -> Result<metering::prelude::Timestamp> {
                let raw = iv[field]
                    .as_str()
                    .with_context(|| format!("edmd /energy/{malo_id} missing interval {field}"))?;
                let at = OffsetDateTime::parse(raw, &Rfc3339)
                    .with_context(|| format!("edmd /energy/{malo_id} invalid interval {field}"))?;
                metering::prelude::Timestamp::from_nanosecond(at.unix_timestamp_nanos())
                    .context("interval outside metering calendar")
            };
            let from = instant("start")?;
            let to = instant("end")?;
            let value = Self::parse_decimal(&iv["kwh"])
                .with_context(|| format!("edmd /energy/{malo_id} invalid interval kWh"))?;
            let quality = iv["quality"]
                .as_str()
                .and_then(|q| q.parse().ok())
                .unwrap_or(metering::QualityFlag::Unknown);
            // An empty or reversed span is a defective series, not a slot to
            // skip: dropping it would short the territory by its energy.
            intervals.push(
                metering::MeterInterval::new(from, to, value, quality).with_context(|| {
                    format!("edmd /energy/{malo_id} carried a defective interval")
                })?,
            );
        }
        intervals.sort_by_key(metering::MeterInterval::from);
        Ok(intervals)
    }

    /// File one MSCONS 13003 per series, recording each.
    ///
    /// A Summenzeitreihe the BIKO has acked **cannot be withdrawn**. When one
    /// of a run's series fails, the others are already filed, so "the run
    /// failed" is only half true, and acting on it as though nothing went out
    /// files them a second time. Each series therefore gets a
    /// `submission_series` row saying `acked` or `failed` with its reference or
    /// its reason, and `auswahl` keeps what is already filed off the wire. The
    /// run still fails as a whole: a month settled short is not a success.
    async fn submit_all_to_makod(
        &self,
        series: &[KombinationSeries],
        run_id: Uuid,
        auswahl: &Auswahl,
    ) -> Result<Filed> {
        let mut first: Option<(String, Option<Uuid>)> = None;
        let mut failures: Vec<String> = Vec::new();

        for reihe in series {
            let szr = &reihe.series;
            let k = &szr.kombination;
            let corrects = match auswahl {
                Auswahl::Ohne(filed) if filed.contains(k) => {
                    info!(run_id = %run_id, kombination = %k,
                        "netzbilanzd mabis: series already with the BIKO — not re-filed");
                    continue;
                }
                Auswahl::Ohne(_) => None,
                Auswahl::Korrektur(ziele) => match ziele.get(k) {
                    Some(id) => Some(*id),
                    None => continue,
                },
            };

            let count = |n: usize| i32::try_from(n).unwrap_or(i32::MAX);
            // committed apart: the row the submission reports its outcome on.
            let series_id = pg::insert_series(
                &self.pool,
                pg::InsertSeriesParams {
                    run_id,
                    kombination: k,
                    mabis_zp_id: szr.mabis_zp_id.as_str(),
                    malo_count: count(reihe.malo_count),
                    interval_count: count(szr.interval_count()),
                    total_kwh: szr.total_kwh(),
                },
            )
            .await
            .with_context(|| format!("record the series for {k}"))?;

            match self.submit_to_makod(szr, run_id).await {
                Ok((message_ref, process_id)) => {
                    let closed = pg::mark_series_acked(
                        &self.pool,
                        series_id,
                        &message_ref,
                        process_id,
                        corrects,
                    )
                    .await
                    .with_context(|| format!("record the ack for {k}"))?;
                    info!(
                        run_id = %run_id, kombination = %k, message_ref,
                        korrekturbedarf_closed = closed,
                        "netzbilanzd mabis: Summenzeitreihe filed"
                    );
                    if first.is_none() {
                        first = Some((message_ref, process_id));
                    }
                }
                Err(e) => {
                    // Recorded, then the loop continues: the remaining series
                    // are independent filings, and stopping here would leave
                    // them unfiled *and* unexplained. That rules out
                    // propagating a failure of the *record* too.
                    let msg = format!("{e:#}");
                    warn!(run_id = %run_id, kombination = %k, error = %msg,
                        "netzbilanzd mabis: series not filed");
                    let mut note = format!("{k}: {msg}");
                    if let Err(record_err) =
                        pg::mark_series_failed(&self.pool, series_id, &msg).await
                    {
                        // The row keeps reading 'pending', and nothing sweeps
                        // it: a retry is a new run with new rows. The run-level
                        // failure is the one record that still lands, so the
                        // reason is carried into it, and the log names the row.
                        error!(
                            run_id = %run_id, kombination = %k, series_id = %series_id,
                            error = %record_err, submission_error = %msg,
                            "netzbilanzd mabis: could not mark the series failed — its \
                             submission_series row still reads 'pending' and misreports a failed \
                             filing as one still in flight"
                        );
                        note.push_str(&format!(
                            " (submission_series {series_id} still reads 'pending': {record_err})"
                        ));
                    }
                    failures.push(note);
                }
            }
        }

        if !failures.is_empty() {
            anyhow::bail!(
                "{} series were not filed — the month is settled short. Series already acked are \
                 recorded in submission_series and are NOT re-filed by a retry: {}",
                failures.len(),
                failures.join("; ")
            );
        }
        Ok(match first {
            Some((message_ref, process_id)) => Filed::Submitted {
                message_ref,
                process_id,
            },
            None => Filed::Nothing,
        })
    }

    async fn submit_to_makod(
        &self,
        szr: &Summenzeitreihe,
        run_id: Uuid,
    ) -> Result<(String, Option<Uuid>)> {
        let request = self
            .makod
            .post("/api/v1/commands")
            .header(
                "Idempotency-Key",
                idempotency_key(run_id, &szr.kombination, szr.version),
            )
            .json(&summenzeitreihe_command(szr));
        let result: serde_json::Value = self
            .makod
            .json(request)
            .await
            .context("makod command submission")?
            .context("makod accepted the command without a response body")?;
        accepted_reference(&result)
    }

    /// Mark a run failed and announce it, in one transaction.
    ///
    /// The failure row and the `de.mako.mabis.submission.failed` outbox record
    /// commit together (persist-before-dispatch): a failure nothing announces
    /// reads as a submission still pending. Write errors are logged rather than
    /// dropped: a run left in `pending` says nothing about why the submission
    /// never went out.
    async fn mark_failed_and_emit(
        &self,
        run_id: Uuid,
        period_from: Date,
        period_to: Date,
        abrechnungslauf: &str,
        phase: &str,
        error_msg: &str,
    ) {
        let result = async {
            let mut tx = self.pool.begin().await?;
            let attempt_count = pg::mark_failed(&mut tx, run_id, error_msg).await?;
            let ce = mako_service::CloudEvent::typed(
                mako_service::source("netzbilanzd", &self.cfg.tenant),
                run_id.to_string(),
                &crate::events::SubmissionFailed {
                    run_id: run_id.to_string(),
                    period_from: period_from.to_string(),
                    period_to: period_to.to_string(),
                    abrechnungslauf: abrechnungslauf.to_owned(),
                    phase: phase.to_owned(),
                    attempt_count,
                    error: error_msg.to_string(),
                },
            )
            .map_err(|e| sqlx::Error::Encode(Box::new(e)))?;
            mako_service::outbox::enqueue(&mut tx, &ce).await?;
            tx.commit().await
        }
        .await;
        if let Err(e) = result {
            warn!(
                run_id = %run_id, error = %e,
                "netzbilanzd mabis: could not record the run failure — the run stays in 'pending' \
                 and no de.mako.mabis.submission.failed event was enqueued"
            );
        }
    }
}

// ── Schedule helpers ──────────────────────────────────────────────────────────

/// Determine the billing period for the previous calendar month.
///
/// Called on the `erstaufschlag_werktag` Werktag after the Bilanzierungsmonat.
/// Returns `(period_from, period_to)` where `period_to` is the last day of
/// the previous month and `period_from` is the first day.
#[must_use]
pub fn previous_month_period(today: Date) -> (Date, Date) {
    let (year, month) = if today.month() == time::Month::January {
        (today.year() - 1, time::Month::December)
    } else {
        (today.year(), today.month().previous())
    };
    let first = Date::from_calendar_date(year, month, 1).expect("valid calendar date");
    let last = {
        let next_month_first = if month == time::Month::December {
            Date::from_calendar_date(year + 1, time::Month::January, 1)
        } else {
            Date::from_calendar_date(year, month.next(), 1)
        }
        .expect("valid calendar date");
        next_month_first - Duration::days(1)
    };
    (first, last)
}

/// What `makod`'s `202` says was filed: the message reference and the process.
fn accepted_reference(body: &serde_json::Value) -> Result<(String, Option<Uuid>)> {
    // No placeholder: a series is recorded as acked only under the reference
    // makod filed it as, because that is what the BIKO's answer will name.
    let Some(message_ref) = body["message_ref"].as_str().filter(|r| !r.is_empty()) else {
        anyhow::bail!(
            "makod accepted the Summenzeitreihe without naming the message reference it \
             filed — the series cannot be recorded as acked: {body}"
        );
    };
    let message_ref = message_ref.to_owned();
    let process_id = body["process_id"]
        .as_str()
        .and_then(|s| Uuid::parse_str(s).ok());
    Ok((message_ref, process_id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::date;

    /// A `202` that names no message reference is not an acknowledgement of a
    /// filing: recording a placeholder satisfies „an acked series names what
    /// was filed" with a name that names nothing.
    #[test]
    fn an_ack_without_a_message_reference_is_refused() {
        let body = serde_json::json!({
            "status": "accepted",
            "process_id": "3181967a-02d1-4d0e-9105-0cc46f3b25c9",
        });
        assert!(accepted_reference(&body).is_err());

        let body = serde_json::json!({
            "status": "accepted",
            "process_id": "3181967a-02d1-4d0e-9105-0cc46f3b25c9",
            "message_ref": "3181967a02d14d",
        });
        let (message_ref, process_id) = accepted_reference(&body).expect("names what was filed");
        assert_eq!(message_ref, "3181967a02d14d");
        assert!(process_id.is_some());
    }

    const GEBIET: &str = "11YR00000000000U";
    const KREIS: &str = "11XSUEDWESTSTRO8";
    const ZAEHLPUNKT: &str = "DE0001112223334445556667778889990";

    fn kombination() -> SzrKombination {
        SzrKombination {
            bilanzierungsgebiet_id: BilanzierungsgebietId::new(GEBIET).expect("a Y-type EIC"),
            bilanzkreis_id: BilanzkreisId::new(KREIS).expect("an EIC"),
            zeitreihentyp: MaloZeitreihentyp::Lgs,
        }
    }

    /// Serve `app` on a free port and answer its base URL.
    async fn serve(app: axum::Router) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        format!("http://{addr}")
    }

    /// An `edmd` stand-in serving `n` Strom MaLos through
    /// `GET /api/v1/billing-periods`, a page of `limit` at a time.
    async fn edmd_with(n: usize) -> String {
        use axum::{Json, extract::Query, routing::get};
        use std::collections::HashMap;
        serve(axum::Router::new().route(
            "/api/v1/billing-periods",
            get(move |Query(q): Query<HashMap<String, String>>| async move {
                assert_eq!(q["sparte"], "STROM");
                let limit: usize = q["limit"].parse().unwrap();
                let first = q.get("nach").map_or(0, |m| {
                    m.trim_start_matches('M').parse::<usize>().unwrap() + 1
                });
                let last = n.min(first + limit);
                let rows: Vec<_> = (first..last)
                    .map(
                        |i| serde_json::json!({ "malo_id": format!("M{i:05}"), "sparte": "STROM" }),
                    )
                    .collect();
                Json(serde_json::json!({
                    "billing_periods": rows,
                    "weiter": (last < n).then(|| format!("M{:05}", last - 1)),
                }))
            }),
        ))
        .await
    }

    fn engine(edmd_url: String) -> SyncEngine {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://unused@127.0.0.1:9/none")
            .expect("lazy pool");
        let settings = Settings {
            tenant: "t".to_owned(),
            mabis: serde_json::from_value(serde_json::json!({
                "sender_mp_id": "9900000000001",
                "receiver_mp_id": "9900000000002"
            }))
            .expect("config"),
        };
        let client = mako_service::http::default_client();
        let up = |name: &'static str, url: &str| {
            Upstream::new(
                name,
                url,
                Some(secrecy::SecretString::from("k".to_owned())),
                client.clone(),
            )
        };
        SyncEngine::new(
            pool,
            std::sync::Arc::new(settings),
            up("edmd", &edmd_url),
            up("marktd", "http://127.0.0.1:9"),
            up("makod", "http://127.0.0.1:9"),
        )
    }

    /// A grid area larger than one page is discovered in full: a list cut at
    /// a page reads as „that is all of them", and the Summenzeitreihe filed from
    /// it is short by every further MaLo — accepted by the BIKO, detected by
    /// nobody.
    #[tokio::test]
    async fn a_grid_area_larger_than_a_page_is_discovered_in_full() {
        let e = engine(edmd_with(2 * DISCOVERY_PAGE + 1).await);
        let malos = e
            .discover_malos(date!(2026 - 01 - 01), date!(2026 - 01 - 31))
            .await
            .expect("discovers");
        assert_eq!(malos.len(), 2 * DISCOVERY_PAGE + 1);
    }

    /// An answer that does not say whether it is complete, one whose cursor
    /// stands still and one that lists a gas MaLo are refused, never filed.
    #[tokio::test]
    async fn a_discovery_that_cannot_be_trusted_is_refused() {
        use axum::{Json, routing::get};
        let strom = serde_json::json!([{ "malo_id": "M1", "sparte": "STROM" }]);
        for body in [
            serde_json::json!({ "billing_periods": strom }),
            serde_json::json!({ "billing_periods": strom, "weiter": "M1" }),
            serde_json::json!({
                "billing_periods": [{ "malo_id": "M2", "sparte": "GAS" }], "weiter": null
            }),
        ] {
            let answer = body.clone();
            let url = serve(axum::Router::new().route(
                "/api/v1/billing-periods",
                get(move || async move { Json(answer) }),
            ))
            .await;
            assert!(
                engine(url)
                    .discover_malos(date!(2026 - 01 - 01), date!(2026 - 01 - 31))
                    .await
                    .is_err(),
                "{body}"
            );
        }
    }

    /// The month's series are read side by side, within the bound: in sequence
    /// a large grid area outlasts the submission window, without a bound it
    /// takes `edmd` down. A MaLo whose read fails is named in the refusal.
    #[tokio::test]
    async fn the_series_are_read_side_by_side_within_the_bound() {
        use axum::{Json, extract::Path, http::StatusCode, routing::get};
        use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
        static NOW: AtomicUsize = AtomicUsize::new(0);
        static PEAK: AtomicUsize = AtomicUsize::new(0);
        const N: usize = 40;

        let rows: Vec<_> = (0..N)
            .map(|i| serde_json::json!({ "malo_id": format!("M{i:05}"), "sparte": "STROM" }))
            .collect();
        let edmd = serve(
            axum::Router::new()
                .route(
                    "/api/v1/billing-periods",
                    get(move || async move {
                        Json(serde_json::json!({ "billing_periods": rows, "weiter": null }))
                    }),
                )
                .route(
                    "/api/v1/energy/{malo}",
                    get(|Path(malo_id): Path<String>| async move {
                        PEAK.fetch_max(NOW.fetch_add(1, SeqCst) + 1, SeqCst);
                        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                        NOW.fetch_sub(1, SeqCst);
                        (StatusCode::UNPROCESSABLE_ENTITY, malo_id)
                    }),
                ),
        )
        .await;
        let bilanzierungen: Vec<_> = (0..N)
            .map(|i| {
                serde_json::json!({
                    "malo_id": format!("M{i:05}"),
                    "bilanzierungsgebiet": GEBIET, "bilanzkreis": KREIS, "zeitreihentyp": "LGS",
                    "bilanzierungsbeginn": "2025-01-01T00:00:00Z", "bilanzierungsende": null,
                    "aggregationszustaendigkeit": "VERTEILNETZBETREIBER",
                })
            })
            .collect();
        let marktd = serve(
            axum::Router::new()
                .route(
                    "/api/v1/bilanzierungen",
                    get(move || async move {
                        Json(serde_json::json!({
                            "bilanzierungen": bilanzierungen, "weiter": null,
                        }))
                    }),
                )
                .route(
                    "/api/v1/mabis-zp",
                    get(|| async {
                        Json(serde_json::json!([{
                            "bilanzierungsgebiet": GEBIET, "bilanzkreis": KREIS,
                            "zeitreihentyp": "LGS", "mabis_zp_id": ZAEHLPUNKT,
                        }]))
                    }),
                ),
        )
        .await;
        let mut e = engine(edmd);
        e.marktd = Upstream::new(
            "marktd",
            &marktd,
            Some(secrecy::SecretString::from("k".to_owned())),
            mako_service::http::default_client(),
        );
        let refusal = e
            .aggregate(
                Uuid::nil(),
                date!(2026 - 01 - 01),
                date!(2026 - 01 - 31),
                time::macros::datetime!(2026-02-05 12:00 UTC),
                None,
                &Auswahl::Ohne(BTreeSet::new()),
            )
            .await
            .err()
            .expect("no series was read")
            .to_string();
        let peak = PEAK.load(SeqCst);
        assert!((2..=EDMD_CONCURRENCY).contains(&peak), "{peak} at once");
        for i in 0..N {
            assert!(refusal.contains(&format!("M{i:05}")), "{refusal}");
        }
    }

    /// The body this filer posts passes makod's own door for
    /// `mabis.summenzeitreihe.uebermitteln` — the `SG9 PIA` OBIS-Kennzahl
    /// among what it requires, without which no 13003 renders.
    #[tokio::test]
    async fn the_filed_body_passes_makods_door() {
        use std::sync::Arc;

        use mako_engine::ids::TenantId;
        use mako_engine::store_slatedb::SlateDbStore;
        use makod::commands_api::{CommandsApiState, DispatchOutcome, dispatch_command};

        const NB: &str = "9900000000001";
        let store = Arc::new(
            SlateDbStore::open_in_memory()
                .await
                .expect("in-memory store"),
        );
        let state = CommandsApiState {
            tenant_id: TenantId::from_tenant("nb-test"),
            tenant: "nb-test".to_owned(),
            parties: Arc::new(
                makod::party_registry::MpIdRegistry::from_config(&[makod::config::PartyConfig {
                    mp_id: NB.to_owned(),
                    roles: vec!["NB".to_owned()],
                    primary: true,
                    agency: None,
                    as4: None,
                }])
                .expect("one NB party"),
            ),
            configured_marktrollen: vec!["NB".to_owned()],
            max_body_bytes: 1_048_576,
            snapshot_interval: 100,
            cedar: Arc::new(
                makod::cedar_authz::CedarAuthorizer::unauthenticated().expect("infallible"),
            ),
            snapshot_store: store.as_snapshot_store(),
            malo_cache: Arc::new(makod::malo_cache::SlateDbMaloCache::new(
                (*store).clone(),
                TenantId::from_tenant(NB),
            )),
            maloid_result_cache: makod::malo_cache::MaloIdentResultCache::new((*store).clone()),
            store: Arc::clone(&store),
            marktd_client: None,
        };
        let from = time::macros::datetime!(2025-12-31 23:00 UTC);
        let series = Summenzeitreihe {
            kombination: kombination(),
            mabis_zp_id: MabisZaehlpunktId::new(ZAEHLPUNKT).expect("a Zählpunktbezeichnung"),
            period_from: from,
            period_to: from + Duration::minutes(15),
            version: time::macros::datetime!(2026-02-05 12:00 UTC),
            intervals: vec![mako_mabis::SumInterval {
                from,
                to: from + Duration::minutes(15),
                quantity_kwh: Decimal::new(15, 1),
                malo_count: 1,
                substituted_count: 0,
            }],
            sender_mp_id: NB.to_owned(),
            receiver_mp_id: "9900000000002".to_owned(),
            slot_length_minutes: 15,
        };
        let command = summenzeitreihe_command(&series);
        assert_eq!(command["marktrolle"], "NB");
        assert_eq!(
            command["payload"]["series"], "Z97",
            "BK-SZR (Kategorie A), the only Bilanzkreis series the NB issues"
        );
        assert_eq!(command["payload"]["obis_code"], "1-1:1.29.0");
        assert_eq!(command["payload"]["balancing_period"], "202601");
        let outcome = dispatch_command(
            &state,
            mako_engine::envelope::Akteur::System,
            command["command"].as_str().expect("a command name"),
            &command["payload"],
        )
        .await
        .expect("makod accepts the filed body");
        assert!(matches!(outcome, DispatchOutcome::Spawned { .. }));
    }

    /// The Erstaufschlag of a BK-SZR runs to the 12. Werktag (Kap. 3.10
    /// Tabelle 2). Read with the BG-SZR's 10, a version filed on the 11. or 12.
    /// is recorded as Clearing and waited on for a Prüfmitteilung it does not
    /// need.
    #[test]
    fn the_twelfth_werktag_is_still_erstaufschlag_and_the_thirteenth_is_not() {
        let (von, bis) = (date!(2026 - 06 - 01), date!(2026 - 06 - 30));
        let monat = Bilanzierungsmonat::new(bis);
        let am = |werktag| einreichfenster(von, bis, monat.werktag(werktag)).expect("open");
        for wt in [1, 10, 11, 12] {
            assert_eq!(
                am(wt),
                (Abrechnungslauf::Bka, SubmissionPhase::Erstaufschlag),
                "{wt}. WT"
            );
        }
        for wt in [13, 30] {
            assert_eq!(
                am(wt),
                (Abrechnungslauf::Bka, SubmissionPhase::Clearing),
                "{wt}. WT"
            );
        }
        assert_eq!(am(31), (Abrechnungslauf::Kbka, SubmissionPhase::Clearing));
    }

    /// A period that is no Bilanzierungsmonat, one that is not over and one the
    /// KBKA has closed are refused before anything is aggregated.
    #[test]
    fn a_month_that_takes_no_version_is_refused() {
        let (von, bis) = (date!(2026 - 06 - 01), date!(2026 - 06 - 30));
        assert!(einreichfenster(von, bis, bis).is_err(), "not over");
        assert!(einreichfenster(von, bis, date!(2027 - 01 - 31)).is_ok());
        assert!(einreichfenster(von, bis, date!(2027 - 02 - 01)).is_err());
        let heute = date!(2026 - 08 - 05);
        assert!(einreichfenster(von, date!(2026 - 06 - 15), heute).is_err());
        assert!(einreichfenster(von, date!(2026 - 07 - 31), heute).is_err());
    }

    #[test]
    fn the_filed_pruefidentifikator_is_the_summenzeitreihe_one() {
        assert_eq!(MSCONS_SUMMENZEITREIHE_PID.as_u32(), 13_003);
    }

    #[test]
    fn previous_month_january() {
        let today = date!(2026 - 01 - 03);
        let (from, to) = previous_month_period(today);
        assert_eq!(from, date!(2025 - 12 - 01));
        assert_eq!(to, date!(2025 - 12 - 31));
    }

    #[test]
    fn previous_month_june() {
        let today = date!(2026 - 06 - 08);
        let (from, to) = previous_month_period(today);
        assert_eq!(from, date!(2026 - 05 - 01));
        assert_eq!(to, date!(2026 - 05 - 31));
    }

    #[test]
    fn previous_month_march_end() {
        let today = date!(2026 - 04 - 03);
        let (from, to) = previous_month_period(today);
        assert_eq!(from, date!(2026 - 03 - 01));
        assert_eq!(to, date!(2026 - 03 - 31));
    }

    #[test]
    fn previous_month_feb_non_leap() {
        let today = date!(2026 - 03 - 03);
        let (from, to) = previous_month_period(today);
        assert_eq!(from, date!(2026 - 02 - 01));
        assert_eq!(to, date!(2026 - 02 - 28));
    }

    #[test]
    fn previous_month_feb_leap() {
        let today = date!(2024 - 03 - 08);
        let (from, to) = previous_month_period(today);
        assert_eq!(from, date!(2024 - 02 - 01));
        assert_eq!(to, date!(2024 - 02 - 29));
    }
}

#[cfg(test)]
mod edifact_format_tests {
    use super::*;
    use time::macros::datetime;

    /// The three EDIFACT date formats MSCONS 13003 requires are distinct, and
    /// sending one where another is expected is not detectable downstream.
    #[test]
    fn each_edifact_date_uses_its_own_format() {
        let t = datetime!(2026-06-14 05:07:09 UTC);
        assert_eq!(
            fmt_edifact_version(t),
            "20260614050709+00",
            "DTM+293 is CCYYMMDDHHMMSSZZZ"
        );
        assert_eq!(
            fmt_edifact_instant(t),
            "202606140507+00",
            "DTM+163/164 is CCYYMMDDHHMMZZZ — no seconds"
        );
    }

    /// DTM+492 names the month the series is for. The window opens the evening
    /// before in UTC, so the UTC month files every series under the previous
    /// Bilanzierungsmonat — January under December of the year before.
    #[test]
    fn the_bilanzierungsmonat_is_the_berlin_month_of_the_window() {
        use time::macros::date;
        for (von, bis, monat) in [
            (date!(2026 - 01 - 01), date!(2026 - 01 - 31), "202601"),
            (date!(2026 - 07 - 01), date!(2026 - 07 - 31), "202607"),
        ] {
            assert_eq!(fmt_edifact_month(aggregation_window(von, bis).0), monat);
        }
    }

    /// A non-UTC input must be converted, not truncated: the version orders
    /// submissions, so a mis-zoned value can invert two corrections.
    #[test]
    fn a_non_utc_instant_is_converted_before_formatting() {
        let berlin_summer = datetime!(2026-06-14 07:07:09 +02:00);
        assert_eq!(fmt_edifact_version(berlin_summer), "20260614050709+00");
        assert_eq!(fmt_edifact_instant(berlin_summer), "202606140507+00");
    }

    /// The stored version is what the BIKO echoes back in a Datenstatus, and it
    /// is matched by equality. Anything the wire cannot carry must therefore be
    /// gone before the row is written.
    #[test]
    fn the_stored_version_round_trips_through_the_wire_format() {
        let raw = datetime!(2026-06-14 05:07:09.123456 UTC);
        let stored = truncate_to_seconds(raw);

        assert_eq!(stored, datetime!(2026-06-14 05:07:09 UTC));
        assert_eq!(stored.nanosecond(), 0);
        // The wire value is identical either way — which is exactly why an
        // untruncated row could never be found again.
        assert_eq!(fmt_edifact_version(raw), fmt_edifact_version(stored));
    }
}

#[cfg(test)]
mod window_tests {
    use super::*;
    use time::macros::{date, datetime};

    /// Number of MaBiS quarter-hour slots the window spans — the same
    /// derivation `Summenzeitreihe::expected_slot_count` performs.
    fn slots(period_from: Date, period_to: Date) -> i64 {
        let (from, to) = aggregation_window(period_from, period_to);
        (to - from).whole_seconds() / (15 * 60)
    }

    /// `period_to` is the inclusive last day of the month, so the window has to
    /// run to the *following* midnight. Ending at `period_to` itself dropped the
    /// last day of every Bilanzierungsmonat — 96 slots of energy.
    #[test]
    fn a_plain_month_spans_every_slot_including_the_last_day() {
        assert_eq!(slots(date!(2026 - 06 - 01), date!(2026 - 06 - 30)), 30 * 96);
        let (from, to) = aggregation_window(date!(2026 - 06 - 01), date!(2026 - 06 - 30));
        assert_eq!(
            from,
            datetime!(2026-05-31 22:00 UTC),
            "Berlin midnight, CEST"
        );
        assert_eq!(to, datetime!(2026-06-30 22:00 UTC));
    }

    /// The MaBiS grid is a Berlin-local grid. A UTC window keeps every month at
    /// 24 h a day, which is wrong for exactly the two DST months — and the BIKO
    /// cannot tell a short series from a complete one.
    #[test]
    fn the_dst_months_are_short_and_long_by_one_hour() {
        // 2026-03-29: 02:00 → 03:00, so March holds 31 × 96 − 4 slots.
        assert_eq!(slots(date!(2026 - 03 - 01), date!(2026 - 03 - 31)), 2972);
        // 2026-10-25: 03:00 → 02:00, so October holds 31 × 96 + 4 slots.
        assert_eq!(slots(date!(2026 - 10 - 01), date!(2026 - 10 - 31)), 2980);
    }

    /// A January period must start in the previous UTC year (CET is +01).
    #[test]
    fn a_winter_window_starts_the_evening_before() {
        let (from, to) = aggregation_window(date!(2026 - 01 - 01), date!(2026 - 01 - 31));
        assert_eq!(from, datetime!(2025-12-31 23:00 UTC));
        assert_eq!(to, datetime!(2026-01-31 23:00 UTC));
        assert_eq!(slots(date!(2026 - 01 - 01), date!(2026 - 01 - 31)), 31 * 96);
    }
}

#[cfg(test)]
mod lastgang_tests {
    use super::*;

    fn series(intervals: serde_json::Value) -> serde_json::Value {
        serde_json::json!({
            "malo_id": "50123456789",
            "direction": "BEZUG",
            "resolution_min": 15,
            "coverage_pct": 100.0,
            "billable_pct": 100.0,
            "interval_count": 1,
            "intervals": intervals,
        })
    }

    fn slot(start: &str, end: &str, kwh: &str) -> serde_json::Value {
        serde_json::json!({ "start": start, "end": end, "kwh": kwh, "quality": "MEASURED" })
    }

    /// The projected series is taken as given — no register logic here.
    #[test]
    fn the_projected_series_is_parsed_slot_for_slot() {
        let data = series(serde_json::json!([
            slot("2026-06-01T00:00:00Z", "2026-06-01T00:15:00Z", "12.5"),
            slot("2026-06-01T00:15:00Z", "2026-06-01T00:30:00Z", "13.5"),
        ]));
        let intervals = SyncEngine::parse_energy_series("50123456789", &data).expect("parses");
        assert_eq!(intervals.len(), 2);
        assert_eq!(intervals[0].value(), Decimal::new(125, 1));
        assert_eq!(intervals[0].quality(), metering::QualityFlag::Measured);
        assert_eq!(
            intervals[0].to().as_nanosecond(),
            time::macros::datetime!(2026-06-01 00:15:00 UTC).unix_timestamp_nanos(),
            "the interval's own end, not an assumed grid"
        );
    }

    #[test]
    fn a_defective_slot_refuses_the_entire_series() {
        let valid = slot("2026-06-01T00:00:00Z", "2026-06-01T00:15:00Z", "1");
        for field in ["start", "end", "kwh"] {
            let mut defective = valid.clone();
            defective[field] = serde_json::json!("invalid");
            let data = series(serde_json::json!([valid, defective]));
            assert!(
                SyncEngine::parse_energy_series("51238696012", &data).is_err(),
                "{field}"
            );
        }
    }

    /// No readings is an empty series, which the builder refuses for every day
    /// the MaLo owes; an answer without the list is no answer.
    #[test]
    fn an_empty_series_is_empty_and_a_missing_one_is_refused() {
        let empty = series(serde_json::json!([]));
        assert!(
            SyncEngine::parse_energy_series("50123456789", &empty)
                .expect("parses")
                .is_empty()
        );
        let err = SyncEngine::parse_energy_series("50123456789", &serde_json::json!({}))
            .expect_err("refuses");
        assert!(err.to_string().contains("50123456789"), "{err}");
    }
}

#[cfg(test)]
mod idempotency_tests {
    use super::*;
    use time::macros::datetime;

    /// `makod` rejects a command without the header (422
    /// `missing_idempotency_key`), so the key must exist — and a retry must
    /// present the same one, which means it derives only from the submission's
    /// identity and never from the clock.
    #[test]
    fn the_key_is_stable_for_one_submission_and_distinct_across_them() {
        let run = uuid::uuid!("2f1a5b6c-0d3e-4f50-8a91-b2c3d4e5f607");
        let other_run = uuid::uuid!("3f1a5b6c-0d3e-4f50-8a91-b2c3d4e5f607");
        let version = datetime!(2026-07-14 05:07:09 UTC);
        let k = |bg: &str, bk: &str, zeitreihentyp| SzrKombination {
            bilanzierungsgebiet_id: BilanzierungsgebietId::new(bg).expect("a Y-type EIC"),
            bilanzkreis_id: BilanzkreisId::new(bk).expect("an EIC"),
            zeitreihentyp,
        };
        let (bg, bk) = ("11YMAKO-TEST-01U", "11XSUEDWESTSTRO8");
        let lgs = MaloZeitreihentyp::Lgs;

        let key = idempotency_key(run, &k(bg, bk, lgs), version);
        assert_eq!(
            key,
            "mabis-szr-2f1a5b6c-0d3e-4f50-8a91-b2c3d4e5f607-11YMAKO-TEST-01U-\
             11XSUEDWESTSTRO8-LGS-20260714050709+00"
        );

        // Each series files its own MSCONS, and each version is a distinct
        // filing: a key shared by two Bilanzkreise ties two filings into one.
        for other in [
            idempotency_key(run, &k("11YMAKO-QUALIT-5", bk, lgs), version),
            idempotency_key(run, &k(bg, "11YMAKO-QUALIT-5", lgs), version),
            idempotency_key(run, &k(bg, bk, MaloZeitreihentyp::Egs), version),
            idempotency_key(other_run, &k(bg, bk, lgs), version),
            idempotency_key(run, &k(bg, bk, lgs), datetime!(2026-07-14 05:07:10 UTC)),
        ] {
            assert_ne!(key, other);
        }
    }
}
