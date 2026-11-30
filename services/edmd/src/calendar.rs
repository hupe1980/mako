//! Nanosecond-preserving conversions between the service and metering calendars.

use metering::prelude::{SignedDuration, Timestamp};
use time::OffsetDateTime;

pub(crate) fn as_timestamp(at: OffsetDateTime) -> Result<Timestamp, metering::jiff::Error> {
    Timestamp::from_nanosecond(at.unix_timestamp_nanos())
}

pub(crate) fn as_time(at: Timestamp) -> OffsetDateTime {
    OffsetDateTime::from_unix_timestamp_nanos(at.as_nanosecond())
        .expect("a metering timestamp lies inside the UTC calendar")
}

pub(crate) fn meter_duration(duration: time::Duration) -> SignedDuration {
    SignedDuration::new(duration.whole_seconds(), duration.subsec_nanoseconds())
}

pub(crate) fn meter_date(day: time::Date) -> Option<metering::prelude::Date> {
    metering::prelude::Date::new(
        i16::try_from(day.year()).ok()?,
        day.month() as i8,
        day.day() as i8,
    )
    .ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use metering::prelude::Timestamp;
    use time::macros::datetime;

    #[test]
    fn calendar_bounds_and_both_autumn_hours_round_trip() {
        for ts in [Timestamp::MIN, Timestamp::MAX] {
            assert_eq!(as_timestamp(as_time(ts)).unwrap(), ts);
        }
        for at in [
            datetime!(2026-10-25 2:15:00.123456789 +02:00),
            datetime!(2026-10-25 2:15:00.123456789 +01:00),
        ] {
            assert_eq!(as_time(as_timestamp(at).unwrap()), at);
        }
        assert!(as_timestamp(datetime!(9999-12-31 23:59:59 UTC)).is_err());
    }
}
