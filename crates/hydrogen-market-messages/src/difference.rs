use bigdecimal::BigDecimal;

use crate::{Data, Error, Period, utc};

// Bound scale alignment before subtraction, including when a short token carries a large exponent.
fn quantity(period: &Period) -> Result<BigDecimal, Error> {
    let literal = &period.quantity;
    if literal.len() > 128
        || literal.split_once(['e', 'E']).is_some_and(|(_, exponent)| {
            !exponent
                .parse::<i32>()
                .is_ok_and(|e| e.unsigned_abs() <= 128)
        })
    {
        return Err(Error::QuantityOutOfRange);
    }
    literal.parse().map_err(|_| Error::InvalidProfile)
}

pub(super) fn validate(data: &Data) -> Result<(), Error> {
    let figures = &data.balancing_figures;
    if figures.len() != 3 {
        return Err(Error::InvalidProfile);
    }
    let series = |kind| {
        figures
            .iter()
            .find(|f| f.quantity_type == kind)
            .map(|f| &f.values)
            .ok_or(Error::InvalidProfile)
    };
    let closed = series("BGBalance")?;
    let post = series("BGBalancePostmonthly")?;
    let difference = series("BGBalanceDifference")?;
    if closed.is_empty() || post.len() != closed.len() || difference.len() != closed.len() {
        return Err(Error::InvalidProfile);
    }
    let mut previous_end = None;
    for ((a, b), c) in closed.iter().zip(post).zip(difference) {
        let start = utc(&a.period_start).ok_or(Error::InvalidProfile)?;
        let end = utc(&a.period_end).ok_or(Error::InvalidProfile)?;
        // THE BKM guide v0.9 § 9.2.1.6, pp. 54–55: the quantities refer to the same hour.
        if start.unix_timestamp().rem_euclid(3600) != 0
            || end - start != time::Duration::HOUR
            || previous_end.is_some_and(|prev| start < prev)
            || [b, c]
                .iter()
                .any(|p| p.period_start != a.period_start || p.period_end != a.period_end)
            || a.quality != "closed"
            || !matches!(b.quality.as_str(), "preliminary" | "final")
            || c.quality != b.quality
            || [a, b, c].iter().any(|p| p.helper_causer.is_some())
        {
            return Err(Error::InvalidProfile);
        }
        if quantity(b)? - quantity(a)? != quantity(c)? {
            return Err(Error::DifferenceMismatch(a.period_start.clone()));
        }
        previous_end = Some(end);
    }
    Ok(())
}
