//! Business time used to poll deadlines and schedule deliveries.

use time::OffsetDateTime;
use tokio::sync::watch;

/// A real clock or a view of the host's simulated time.
#[derive(Clone, Debug, Default)]
pub enum BusinessClock {
    /// Read UTC at the decision boundary.
    #[default]
    Real,
    /// Use the latest instant published by the host.
    Simulated(watch::Receiver<OffsetDateTime>),
}

impl BusinessClock {
    /// The instant for the next business decision.
    #[must_use]
    pub fn now(&self) -> OffsetDateTime {
        match self {
            Self::Real => OffsetDateTime::now_utc(),
            Self::Simulated(time) => *time.borrow(),
        }
    }
}
