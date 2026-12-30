//! Summenzeitreihe aggregation — the Netzbetreiber's BK-SZR (Kategorie A).
//!
//! The Netzbetreiber sums the energy of the Marktlokationen under its own
//! Aggregationsverantwortung into one **Bilanzkreissummenzeitreihe** per
//! Bilanzierungsgebiet, Bilanzkreis and Zeitreihentyp and month (BK6-24-174
//! Anlage 3 Tabelle 1, S. 8) and sends it to the BIKO, who forwards it to the
//! BKV (Kap. 10.9.2 Nr. 1 and 3, S. 134–135). The BG-SZR exists only as
//! Kategorie B and C, the ÜNB's.
//!
//! The wire format is MSCONS Prüfidentifikator 13003 (MSCONS AHB 3.2
//! Kap. 8.3.1); its serialisation lives in `edi-energy`. The message carries
//! neither Bilanzierungsgebiet nor Bilanzkreis nor Zeitreihentyp: `SG6 LOC+172`
//! names the MaBiS-Zählpunkt, and the Zählpunkt activated for the combination
//! is what tells the BIKO which series it is.
//!
//! ## Slot resolution
//!
//! MaBiS settles on a quarter-hourly grid. The builder rejects an interval of
//! any other length: a coarser bucket has the right total and the wrong shape,
//! which the BIKO cannot see.
//!
//! ## A gap is refused, an unassigned slot is zero
//!
//! A quarter-hour a Marktlokation belongs to the series and has no value for is
//! refused ([`MaloSeriesError::Missing`]). A quarter-hour in which no
//! Marktlokation belongs to it is a true zero: a series covers its whole month,
//! „ggf. auch mit Nullwerten aufgefüllte" (Kap. 3.8.1, S. 19).

use metering::prelude::Timestamp;
use rust_decimal::Decimal;
use time::{Duration, OffsetDateTime};

use crate::zeitreihentyp::MaloZeitreihentyp;

fn as_time(ts: Timestamp) -> OffsetDateTime {
    OffsetDateTime::from_unix_timestamp_nanos(ts.as_nanosecond())
        .expect("metering timestamp fits OffsetDateTime")
}

fn as_metering(dt: OffsetDateTime) -> Result<Timestamp, MonthlyTotalsError> {
    Timestamp::from_nanosecond(dt.unix_timestamp_nanos())
        .map_err(|_| MonthlyTotalsError::Timestamp(dt))
}

/// The quarter-hourly slot length MaBiS settles electricity on.
pub const MABIS_SLOT: Duration = Duration::minutes(15);

/// Re-export the topology ID types (defined in `crate::ids`).
pub use crate::ids::BilanzierungsgebietId;
pub use crate::ids::BilanzkreisId;
pub use crate::ids::MabisZaehlpunktId;

// ── Interval aggregation ──────────────────────────────────────────────────────

/// A single aggregated interval in a Summenzeitreihe.
///
/// The sum over every Marktlokation that belongs to the series in this slot.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SumInterval {
    /// Interval start (UTC).
    #[serde(with = "time::serde::rfc3339")]
    pub from: OffsetDateTime,
    /// Interval end (UTC).
    #[serde(with = "time::serde::rfc3339")]
    pub to: OffsetDateTime,
    /// Aggregated energy in kWh (sum of all contributing MaLo values).
    pub quantity_kwh: Decimal,
    /// Number of MaLos contributing to this interval.
    pub malo_count: u32,
    /// Number of MaLos with non-measured (estimated/substituted) values.
    pub substituted_count: u32,
}

// ── Summenzeitreihe ───────────────────────────────────────────────────────────

/// What one BK-SZR is formed for (BK6-24-174 Anlage 3 Tabelle 1, S. 8).
///
/// There is one series per combination that at least one Marktlokation carries
/// (Kap. 3.9, S. 21), and one MaBiS-Zählpunkt per combination (Kap. 3.6, S. 16).
#[derive(
    Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub struct SzrKombination {
    /// Bilanzierungsgebiet, a Y-type EIC.
    pub bilanzierungsgebiet_id: BilanzierungsgebietId,
    /// Bilanzkreis.
    pub bilanzkreis_id: BilanzkreisId,
    /// Zeitreihentyp.
    pub zeitreihentyp: MaloZeitreihentyp,
}

impl std::fmt::Display for SzrKombination {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Bilanzierungsgebiet {}, Bilanzkreis {}, Zeitreihentyp {}",
            self.bilanzierungsgebiet_id, self.bilanzkreis_id, self.zeitreihentyp
        )
    }
}

/// An aggregated time series for one [`SzrKombination`] over a settlement period.
///
/// Built by the NB from individual MaLo Lastgänge and submitted to the BIKO as
/// an MSCONS 13003 message for balance group settlement.
///
/// ## Settlement period
///
/// The standard MaBiS billing month runs from the 1st to the last day of the
/// calendar month. Preliminary and final versions are distinguished by `version`.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Summenzeitreihe {
    /// What the series is formed for.
    pub kombination: SzrKombination,
    /// The MaBiS-Zählpunkt the series is submitted under — MSCONS SG6
    /// `LOC+172` (Meldepunkt), a 33-character Zählpunktbezeichnung.
    ///
    /// The one activated for [`kombination`](Self::kombination): the message
    /// carries no other hint at which series it is.
    pub mabis_zp_id: MabisZaehlpunktId,
    /// Start of the settlement period (UTC).
    #[serde(with = "time::serde::rfc3339")]
    pub period_from: OffsetDateTime,
    /// End of the settlement period (UTC).
    #[serde(with = "time::serde::rfc3339")]
    pub period_to: OffsetDateTime,
    /// Ascending version within (MaBiS-Zählpunkt, Bilanzierungsmonat).
    ///
    /// BK6-24-174 Anlage 3 Kap. 3.8.2: "Die Version einer Summenzeitreihe ist
    /// jeweils aufsteigend zu vergeben." It is a timestamp rather than a
    /// lifecycle state — MSCONS carries it as SG6 DTM+293
    /// (Fertigstellungsdatum/-zeit) — so a correction is the same series resent
    /// under a higher version.
    #[serde(with = "time::serde::rfc3339")]
    pub version: OffsetDateTime,
    /// The aggregated intervals, ordered by `from`.
    pub intervals: Vec<SumInterval>,
    /// Sender MP-ID (NB BDEW code).
    pub sender_mp_id: String,
    /// Receiver MP-ID (BIKO BDEW code).
    pub receiver_mp_id: String,
    /// Length of one settlement slot, in minutes.
    pub slot_length_minutes: i64,
}

impl Summenzeitreihe {
    /// Total energy in kWh across all intervals.
    #[must_use]
    pub fn total_kwh(&self) -> Decimal {
        self.intervals.iter().map(|i| i.quantity_kwh).sum()
    }

    /// Number of time slots in the series.
    #[must_use]
    pub fn interval_count(&self) -> usize {
        self.intervals.len()
    }

    /// `true` when any interval contains substituted (non-measured) values.
    #[must_use]
    pub fn has_substituted_values(&self) -> bool {
        self.intervals.iter().any(|i| i.substituted_count > 0)
    }

    /// Number of slots a gap-free series would hold for this settlement period.
    #[must_use]
    pub fn expected_slot_count(&self) -> usize {
        let secs = (self.period_to - self.period_from).whole_seconds();
        let slot = (self.slot_length_minutes * 60).max(1);
        usize::try_from(secs / slot).unwrap_or(0)
    }

    /// Slots the settlement period covers for which no MaLo reported a value.
    ///
    /// MaBiS settles against a gap-free grid, so a non-zero count means the BIKO
    /// would receive a series that silently omits energy rather than one that
    /// reports zero for those slots.
    #[must_use]
    pub fn missing_slot_count(&self) -> usize {
        self.expected_slot_count()
            .saturating_sub(self.intervals.len())
    }

    /// `true` when every slot in the settlement period carries a value.
    #[must_use]
    pub fn is_complete(&self) -> bool {
        self.missing_slot_count() == 0
    }

    /// Sum the series into Europe/Berlin calendar months with
    /// [`metering::series::resample::resample`].
    ///
    /// Reporting only — the filed message carries the quarter-hourly slots. A
    /// month missing any quarter-hour is left out of the result rather than
    /// reported short, so a partial month is visible as an absent bucket and
    /// never as a total that understates the month.
    ///
    /// # Errors
    ///
    /// [`MonthlyTotalsError`] when an interval is empty or reversed, the
    /// intervals do not form a quarter-hourly series on the Berlin day, or a
    /// monthly total overflows.
    pub fn monthly_totals(&self) -> Result<metering::Series, MonthlyTotalsError> {
        use metering::{DayBoundary, MeterInterval, QualityFlag, Resolution, Series};
        let intervals = self
            .intervals
            .iter()
            .map(|iv| {
                let quality = if iv.substituted_count > 0 {
                    QualityFlag::Substituted
                } else {
                    QualityFlag::Measured
                };
                Ok(MeterInterval::new(
                    as_metering(iv.from)?,
                    as_metering(iv.to)?,
                    iv.quantity_kwh,
                    quality,
                )?)
            })
            .collect::<Result<Vec<_>, MonthlyTotalsError>>()?;
        let series = Series::new(Resolution::QUARTER_HOUR, DayBoundary::Strom, intervals)?;
        Ok(metering::series::resample::resample(
            &series,
            Resolution::Month,
        )?)
    }
}

/// Why [`Summenzeitreihe::monthly_totals`] could not sum the series.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum MonthlyTotalsError {
    /// The boundary falls outside the metering calendar.
    #[error("instant {0} is outside the metering calendar")]
    Timestamp(OffsetDateTime),
    /// An interval is empty or reversed.
    #[error(transparent)]
    Interval(#[from] metering::series::interval::IntervalError),
    /// The intervals are not a quarter-hourly series on the Berlin day.
    #[error(transparent)]
    Series(#[from] metering::series::SeriesError),
    /// A monthly total overflows.
    #[error(transparent)]
    Resample(#[from] metering::series::resample::ResampleError),
}

// ── Builder ───────────────────────────────────────────────────────────────────

/// Builds a [`Summenzeitreihe`] by aggregating per-MaLo interval data.
///
/// Call [`add_malo`](Self::add_malo) once per Marktlokation and span it belongs
/// to the combination, then [`build`](Self::build).
#[derive(Debug, Clone)]
pub struct SummenzeitreiheBuilder {
    kombination: SzrKombination,
    mabis_zp_id: MabisZaehlpunktId,
    period_from: OffsetDateTime,
    period_to: OffsetDateTime,
    version: OffsetDateTime,
    sender_mp_id: String,
    receiver_mp_id: String,
    /// The slot length every contributed interval must match.
    slot_length: Duration,
    /// Per slot of the period: sum in kWh, MaLos, MaLos with a non-measured value.
    slots: Vec<(Decimal, u32, u32)>,
}

/// An interval whose length does not match the builder's settlement grid.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(
    "interval {from}..{to} spans {actual_minutes} min, but MaBiS settles on a {expected_minutes} min grid"
)]
pub struct SlotResolutionError {
    /// Start of the rejected interval.
    pub from: OffsetDateTime,
    /// End of the rejected interval.
    pub to: OffsetDateTime,
    /// Length the interval actually spans, in minutes.
    pub actual_minutes: i64,
    /// Length the builder requires, in minutes.
    pub expected_minutes: i64,
}

/// Why a Marktlokation's values cannot enter a series.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum MaloSeriesError {
    /// An interval of another length than the grid's.
    #[error(transparent)]
    Resolution(#[from] SlotResolutionError),
    /// An interval that does not start on a slot of the period.
    #[error("interval at {0} does not start on a slot of the settlement grid")]
    OffGrid(OffsetDateTime),
    /// Two values for one slot: summing both files the energy twice.
    #[error("two values for the slot at {0}")]
    Duplicate(OffsetDateTime),
    /// „Eine Summenzeitreihe darf keine negativen Werte enthalten" (BK6-24-174
    /// Anlage 3 Kap. 3.8.1).
    #[error("negative value {kwh} kWh at {at}")]
    Negative {
        /// Start of the slot.
        at: OffsetDateTime,
        /// The offending value.
        kwh: Decimal,
    },
    /// Slots of the span without a value.
    #[error("{missing} of {expected} quarter-hours from {from} to {to} carry no value")]
    Missing {
        /// Start of the span.
        from: OffsetDateTime,
        /// End of the span, exclusive.
        to: OffsetDateTime,
        /// Slots without a value.
        missing: usize,
        /// Slots the span holds.
        expected: usize,
    },
}

impl SummenzeitreiheBuilder {
    /// Create a new builder for one combination and settlement period.
    #[must_use]
    #[expect(
        clippy::too_many_arguments,
        reason = "each argument is a separate input of this operation; a parameter struct would exist for this one call"
    )]
    pub fn new(
        kombination: SzrKombination,
        mabis_zp_id: MabisZaehlpunktId,
        period_from: OffsetDateTime,
        period_to: OffsetDateTime,
        version: OffsetDateTime,
        sender_mp_id: impl Into<String>,
        receiver_mp_id: impl Into<String>,
        slot_length: Duration,
    ) -> Self {
        let count = slot_count(period_from, period_to, slot_length);
        Self {
            kombination,
            mabis_zp_id,
            period_from,
            period_to,
            version,
            sender_mp_id: sender_mp_id.into(),
            receiver_mp_id: receiver_mp_id.into(),
            slot_length,
            slots: vec![(Decimal::ZERO, 0, 0); count],
        }
    }

    /// Add one MaLo's values for the span `[from, to)` it belongs to the
    /// combination.
    ///
    /// Intervals outside the span are ignored, so the caller passes the whole
    /// month and names the days. `Substituted`, `Estimated`, `Preliminary` and
    /// `Faulty` values count toward `substituted_count`.
    ///
    /// # Errors
    ///
    /// [`MaloSeriesError`] when the span is not covered by exactly one
    /// non-negative value per slot. The builder is then unchanged.
    pub fn add_malo(
        &mut self,
        intervals: &[metering::MeterInterval],
        from: OffsetDateTime,
        to: OffsetDateTime,
    ) -> Result<(), MaloSeriesError> {
        let from = from.max(self.period_from);
        let to = to.min(self.period_to);
        let expected = slot_count(from, to, self.slot_length);
        let mut own: Vec<Option<(Decimal, bool)>> = vec![None; self.slots.len()];
        let mut filled = 0;
        for iv in intervals {
            let (start, end) = (as_time(iv.from()), as_time(iv.to()));
            if start >= to || end <= from {
                continue;
            }
            let actual = end - start;
            if actual != self.slot_length {
                return Err(SlotResolutionError {
                    from: start,
                    to: end,
                    actual_minutes: actual.whole_minutes(),
                    expected_minutes: self.slot_length.whole_minutes(),
                }
                .into());
            }
            let offset = start - self.period_from;
            let index = usize::try_from(offset.whole_seconds() / self.slot_length.whole_seconds())
                .ok()
                .filter(|_| {
                    start >= from
                        && end <= to
                        && offset.whole_nanoseconds() % self.slot_length.whole_nanoseconds() == 0
                })
                .ok_or(MaloSeriesError::OffGrid(start))?;
            if iv.value().is_sign_negative() && !iv.value().is_zero() {
                return Err(MaloSeriesError::Negative {
                    at: start,
                    kwh: iv.value(),
                });
            }
            let measured = matches!(
                iv.quality(),
                metering::QualityFlag::Measured | metering::QualityFlag::Calculated
            );
            if own[index].replace((iv.value(), !measured)).is_some() {
                return Err(MaloSeriesError::Duplicate(start));
            }
            filled += 1;
        }
        if filled != expected {
            return Err(MaloSeriesError::Missing {
                from,
                to,
                missing: expected - filled,
                expected,
            });
        }
        for (slot, value) in self.slots.iter_mut().zip(own) {
            if let Some((kwh, substituted)) = value {
                slot.0 += kwh;
                slot.1 += 1;
                slot.2 += u32::from(substituted);
            }
        }
        Ok(())
    }

    /// The [`Summenzeitreihe`] over every slot of the period.
    ///
    /// Each sum is rounded kaufmännisch to three decimals, the most the 13003
    /// column admits (MSCONS AHB 3.2 Kap. 8.3.1, `SG10 QTY` DE 6060 \[906\],
    /// S. 97), so the recorded total is the filed one.
    #[must_use]
    pub fn build(self) -> Summenzeitreihe {
        let mut from = self.period_from;
        let intervals = self
            .slots
            .into_iter()
            .map(|(kwh, malo_count, substituted_count)| {
                let slot = SumInterval {
                    from,
                    to: from + self.slot_length,
                    quantity_kwh: kwh.round_dp_with_strategy(
                        3,
                        rust_decimal::RoundingStrategy::MidpointAwayFromZero,
                    ),
                    malo_count,
                    substituted_count,
                };
                from = slot.to;
                slot
            })
            .collect();

        Summenzeitreihe {
            mabis_zp_id: self.mabis_zp_id,
            kombination: self.kombination,
            period_from: self.period_from,
            period_to: self.period_to,
            version: self.version,
            intervals,
            sender_mp_id: self.sender_mp_id,
            receiver_mp_id: self.receiver_mp_id,
            slot_length_minutes: self.slot_length.whole_minutes(),
        }
    }
}

/// Whole slots of `slot_length` between two instants; `0` for an empty span.
fn slot_count(from: OffsetDateTime, to: OffsetDateTime, slot_length: Duration) -> usize {
    usize::try_from((to - from).whole_seconds() / slot_length.whole_seconds().max(1)).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use metering::{MeterInterval, QualityFlag};
    use rust_decimal::dec;
    use time::macros::datetime;

    const FROM: OffsetDateTime = datetime!(2026-05-31 22:00 UTC);
    const TO: OffsetDateTime = datetime!(2026-06-30 22:00 UTC);

    fn builder() -> SummenzeitreiheBuilder {
        SummenzeitreiheBuilder::new(
            SzrKombination {
                bilanzierungsgebiet_id: BilanzierungsgebietId::new("11YMAKO-TEST-01U")
                    .expect("a Y-type EIC"),
                bilanzkreis_id: BilanzkreisId::new("11XSUEDWESTSTRO8").expect("an EIC"),
                zeitreihentyp: MaloZeitreihentyp::Lgs,
            },
            MabisZaehlpunktId::new("DE0004030099000000000000000012345").unwrap(),
            FROM,
            TO,
            datetime!(2026-07-03 05:00 UTC),
            "9900357000004",
            "9900077000006",
            MABIS_SLOT,
        )
    }

    fn iv(from: OffsetDateTime, kwh: Decimal, quality: QualityFlag) -> MeterInterval {
        MeterInterval::quarter_hour(as_metering(from).unwrap(), kwh, quality)
            .expect("a quarter-hour")
    }

    /// `kwh` in every quarter-hour of `[from, to)`.
    fn flat(from: OffsetDateTime, to: OffsetDateTime, kwh: Decimal) -> Vec<MeterInterval> {
        (0..(to - from).whole_minutes() / 15)
            .map(|i| from + Duration::minutes(15 * i))
            .map(|t| iv(t, kwh, QualityFlag::Measured))
            .collect()
    }

    /// A series covers its whole month, so slots no MaLo belongs to are zero.
    #[test]
    fn a_series_without_a_malo_is_a_full_month_of_zeros() {
        let series = builder().build();
        assert_eq!(series.interval_count(), 30 * 96);
        assert!(series.is_complete());
        assert_eq!(series.total_kwh(), Decimal::ZERO);
    }

    #[test]
    fn two_malos_are_summed_and_a_substituted_value_is_counted() {
        let (a, b) = (FROM, FROM + MABIS_SLOT);
        let mut builder = builder();
        builder
            .add_malo(&[iv(a, dec!(2.5), QualityFlag::Measured)], a, b)
            .unwrap();
        builder
            .add_malo(&[iv(a, dec!(3.0), QualityFlag::Estimated)], a, b)
            .unwrap();
        let series = builder.build();
        assert_eq!(series.intervals[0].quantity_kwh, dec!(5.5));
        assert_eq!(series.intervals[0].malo_count, 2);
        assert_eq!(series.intervals[0].substituted_count, 1);
        assert!(series.has_substituted_values());
    }

    /// Only the span a MaLo belongs to the combination counts: the rest of its
    /// month is another Bilanzkreis's energy.
    #[test]
    fn a_malo_contributes_its_span_and_nothing_else() {
        let change = datetime!(2026-06-14 22:00 UTC);
        let month = flat(FROM, TO, dec!(1));
        let mut builder = builder();
        builder.add_malo(&month, FROM, change).unwrap();
        let series = builder.build();
        assert_eq!(series.total_kwh(), Decimal::from(14 * 96));
        assert!(series.is_complete());
        let first_after = series.intervals.iter().find(|i| i.from == change).unwrap();
        assert_eq!(first_after.quantity_kwh, Decimal::ZERO);
    }

    /// A gap in one MaLo is refused although another MaLo has a value there:
    /// the sum looks complete and is short.
    #[test]
    fn one_malos_gap_is_not_hidden_by_another() {
        let mut builder = builder();
        builder
            .add_malo(&flat(FROM, TO, dec!(1)), FROM, TO)
            .unwrap();
        let mut gappy = flat(FROM, TO, dec!(1));
        gappy.remove(100);
        let err = builder.add_malo(&gappy, FROM, TO).unwrap_err();
        assert!(
            matches!(err, MaloSeriesError::Missing { missing: 1, .. }),
            "{err}"
        );
        assert_eq!(
            builder.build().total_kwh(),
            Decimal::from(30 * 96),
            "a refused MaLo contributes nothing"
        );
    }

    #[test]
    fn a_negative_or_doubled_value_is_refused() {
        let to = FROM + MABIS_SLOT;
        let one = iv(FROM, dec!(1), QualityFlag::Measured);
        let negative = iv(FROM, dec!(-0.001), QualityFlag::Measured);
        assert!(matches!(
            builder().add_malo(&[negative], FROM, to),
            Err(MaloSeriesError::Negative { .. })
        ));
        assert_eq!(
            builder().add_malo(&[one.clone(), one], FROM, to),
            Err(MaloSeriesError::Duplicate(FROM))
        );
    }

    #[test]
    fn a_monthly_bucket_is_rejected_rather_than_settled_as_a_slot() {
        let bucket = MeterInterval::new(
            as_metering(FROM).unwrap(),
            as_metering(TO).unwrap(),
            dec!(1234.5),
            QualityFlag::Measured,
        )
        .expect("a non-empty span");
        let err = builder().add_malo(&[bucket], FROM, TO).unwrap_err();
        let MaloSeriesError::Resolution(err) = err else {
            panic!("{err}");
        };
        assert_eq!(err.expected_minutes, 15);
        assert_eq!(err.actual_minutes, 30 * 24 * 60);
    }

    /// The 13003 column admits three decimals; a longer value is an invalid
    /// message.
    #[test]
    fn each_sum_is_rounded_to_what_the_message_carries() {
        let to = FROM + MABIS_SLOT;
        let mut builder = builder();
        for _ in 0..2 {
            builder
                .add_malo(&[iv(FROM, dec!(0.00025), QualityFlag::Measured)], FROM, to)
                .unwrap();
        }
        assert_eq!(builder.build().intervals[0].quantity_kwh, dec!(0.001));
    }

    #[test]
    fn monthly_totals_sum_a_complete_berlin_month() {
        let mut builder = builder();
        builder
            .add_malo(&flat(FROM, TO, dec!(0.5)), FROM, TO)
            .unwrap();
        let monthly = builder.build().monthly_totals().unwrap();
        assert_eq!(monthly.len(), 1, "one Berlin month, one bucket");
        assert_eq!(monthly.as_slice()[0].value(), dec!(1440.0));
        assert_eq!(as_time(monthly.as_slice()[0].from()), FROM);
    }

    #[test]
    fn a_month_missing_a_slot_is_absent_rather_than_short() {
        let mut series = builder().build();
        series.intervals.pop();
        assert_eq!(series.missing_slot_count(), 1);
        assert!(!series.is_complete());
        assert!(
            series.monthly_totals().unwrap().is_empty(),
            "a partial month must not report a total"
        );
    }
}

// ── Identifier integrity ──────────────────────────────────────────────────────
// The identifier confusion this module exists to prevent is
// **unrepresentable**, not merely checked.
//
// MSCONS SG6 carries three `LOC` qualifiers as free text — `172` the
// Meldepunkt, `107` the Bilanzierungsgebiet, `237` the Bilanzkreis — so a
// message that files the territory EIC as the Meldepunkt parses, validates and
// is accepted by the BIKO, which then settles against the wrong point.
//
// There is no runtime `validate_identifiers()` check for it. With the territory
// typed as a 16-character Y-type EIC and the Meldepunkt as a 33-character
// Zählpunktbezeichnung, the two cannot hold the same value, so such a check
// could never fire — and a control that cannot fire is worse than none, because
// review reads it as protection. The types are the protection;
// `identifier_tests` pins that.

#[cfg(test)]
mod identifier_tests {
    use super::*;

    const ZP: &str = "DE0004030099000000000000000012345";

    /// See the note on `tests::bg`: a fixture that is not an EIC is not a
    /// territory, so the helper refuses rather than papering over it.
    fn bg(code: &str) -> BilanzierungsgebietId {
        BilanzierungsgebietId::new(code).expect("a valid Y-type Bilanzierungsgebiet EIC")
    }

    fn series(mabis_zp_id: MabisZaehlpunktId, gebiet: &str) -> Summenzeitreihe {
        SummenzeitreiheBuilder::new(
            SzrKombination {
                bilanzierungsgebiet_id: bg(gebiet),
                bilanzkreis_id: BilanzkreisId::new("11XSUEDWESTSTRO8").expect("an EIC"),
                zeitreihentyp: MaloZeitreihentyp::Lgs,
            },
            mabis_zp_id,
            OffsetDateTime::UNIX_EPOCH,
            OffsetDateTime::UNIX_EPOCH + Duration::days(1),
            OffsetDateTime::UNIX_EPOCH,
            "9900000000001",
            "9900000000002",
            Duration::minutes(15),
        )
        .build()
    }

    /// A malformed Meldepunkt never reaches this check — it cannot be
    /// constructed. The 16-character territory EIC, the empty string and every
    /// other wrong shape fail at `MabisZaehlpunktId::new`, which `Deserialize`
    /// also runs.
    ///
    /// The refusal is in the constructor rather than in a check over an
    /// assembled Summenzeitreihe, so a bad value has no window in which it is
    /// already inside one.
    #[test]
    fn a_malformed_meldepunkt_cannot_reach_a_summenzeitreihe() {
        assert!(MabisZaehlpunktId::new("11XSWISSGRIDBGX8").is_err());
        assert!(MabisZaehlpunktId::new("").is_err());
    }

    /// The Meldepunkt/Bilanzierungsgebiet swap cannot be built.
    ///
    /// The types are the check, not a runtime comparison: a
    /// Zählpunktbezeichnung is 33 characters and a Bilanzierungsgebiet a
    /// 16-character EIC, so neither parses into the other and the substitution
    /// the BIKO cannot detect is refused before a Summenzeitreihe exists.
    #[test]
    fn the_meldepunkt_territory_swap_is_unrepresentable() {
        // A Meldepunkt offered as a territory: wrong length.
        assert!(BilanzierungsgebietId::new(ZP).is_err());
        // A territory offered as a Meldepunkt: also wrong length.
        assert!(MabisZaehlpunktId::new("11YMAKO-TEST-01U").is_err());
    }

    #[test]
    fn grid_areas_require_y_and_balance_groups_accept_x_or_y() {
        assert!(BilanzierungsgebietId::new("11XSUEDWESTSTRO8").is_err());
        assert!(BilanzkreisId::new("11XSUEDWESTSTRO8").is_ok());
        assert!(BilanzkreisId::new("11YMAKO-TEST-01U").is_ok());
    }

    /// A proper Zählpunktbezeichnung against its own territory builds.
    #[test]
    fn a_well_formed_pair_is_accepted() {
        let s = series(MabisZaehlpunktId::new(ZP).unwrap(), "11YMAKO-TEST-01U");
        assert_eq!(s.mabis_zp_id.as_str(), ZP);
        assert_eq!(
            s.kombination.bilanzierungsgebiet_id.as_ref(),
            "11YMAKO-TEST-01U"
        );
    }
}
