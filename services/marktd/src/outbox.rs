//! Durable enqueue of marktd's events — *persist-before-fan-out*.
//!
//! Every domain event marktd produces is written to the service's
//! `event_outbox` in the transaction of the business write that caused it, and
//! `mako_service::subscriptions` fans it out to every matching endpoint — the
//! config-owned in-cluster receivers (`[[subscriptions.endpoints]]`) and the
//! endpoints integrators register — and serves it on `GET /api/v1/events`.
//!
//! The ordering key is the Marktlokation, else the Messlokation: deliveries of
//! one key reach an endpoint in commit order, because the order of a MaLo's
//! changes carries meaning; other keys never wait. The `marktsparte` and
//! `marktrole` extensions travel on the envelope, so an endpoint narrows on
//! them with its `extensions` filter.

use crate::events::{MarketExtensions, MarktEvent};

/// Persist the event in the transaction that applies its business change.
pub async fn enqueue(conn: &mut sqlx::PgConnection, ev: &MarktEvent) -> Result<(), sqlx::Error> {
    mako_service::outbox::enqueue_ordered(conn, ev, ordering_key(&ev.extensions)).await
}

fn ordering_key(extensions: &MarketExtensions) -> Option<&str> {
    extensions
        .marktmaloid
        .as_deref()
        .or(extensions.marktmeloid.as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn order_by_malo_then_melo() {
        let mut ext = MarketExtensions::default();
        assert_eq!(ordering_key(&ext), None);
        ext.marktmeloid = Some("melo".into());
        assert_eq!(ordering_key(&ext), Some("melo"));
        ext.marktmaloid = Some("51238696012".into());
        assert_eq!(ordering_key(&ext), Some("51238696012"));
    }
}
