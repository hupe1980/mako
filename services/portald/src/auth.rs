//! Customer authorization for `portald`.
//!
//! # One gate, applied everywhere
//!
//! `portald` serves one customer's consumption, invoices, ledger and contract.
//! Which customer is decided by [`authorize`], and by nothing else: it is the
//! single place that turns an inbound `Authorization: Bearer` header plus a
//! `malo_id` path parameter into a [`PortalAuthCtx`]. Every route takes that
//! context as a *value*, so a route that forgets to authorise does not compile
//! — it has no `customer_id` to work with.
//!
//! `tests/it/authorization_guard.rs` drives every route the router exposes against
//! a `vertragd` that refuses everything, so a route that skips the gate fails
//! the build rather than serving one customer's ledger to another.
//!
//! # `vertragd` decides, `portald` relays
//!
//! `vertragd` owns the OIDC verifier, the customer record and the customer↔MaLo
//! mapping. This module forwards the customer's token unchanged and relays the
//! verdict. The service credential rides as `X-Api-Key`: sending it as a second
//! `Authorization` header makes which identity `vertragd` sees depend on header
//! ordering, and the identity it must see is the customer's — `authenticate`
//! answers „does the subject of this token own this MaLo?“, which can only be
//! asked of a proven subject.
//!
//! Forwarding a customer token is safe because `vertragd` *authorizes* it:
//! `services/vertragd/policies/vertragd.cedar` admits a principal carrying no
//! `mako_roles` to two customer-scoped actions only, and every other route
//! demands an operator role. The token portald relays therefore cannot reach
//! another customer's record. That rests on a deployment invariant stated in
//! vertragd's policy header: **the portal IdP realm must not issue
//! `mako_roles`.**
//!
//! The `X-Api-Key` is inert on the `authenticate` route; it is sent so the call
//! looks like portald's other `vertragd` calls to a gateway. Those go through
//! `clients.vertragd` with the service credential, whose `mako_roles` must
//! include one of `LF`/`MSB`/`ESA`/`ADMIN`.
//!
//! # A Marktlokation outlives its customers
//!
//! edmd, billingd, accountingd and outputd key their data by `malo_id`, and the
//! same Marktlokation served a predecessor. The context therefore carries the
//! customer's own supply periods, and [`crate::reads`] — the only code that
//! asks those services — takes the context instead of a `malo_id`.

use axum::http::{HeaderMap, StatusCode, header};
use mako_service::{ApiError, ApiResult};
use secrecy::ExposeSecret as _;
use serde::Deserialize;
use time::Date;
use uuid::Uuid;

use crate::{clients::PortalClients, config::PortaldConfig};

/// One period in which the customer is supplied at the Marktlokation.
#[derive(Debug, Clone, Deserialize)]
pub struct Supply {
    pub vertrag_id: Uuid,
    pub komponente_id: Uuid,
    pub vertrags_nr: String,
    pub sparte: String,
    pub lieferbeginn: Date,
    /// The last supplied day; `None` while no end is known.
    pub lieferende: Option<Date>,
}

/// Days of one uninterrupted own supply, all inclusive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Window {
    /// The supply's first day.
    pub supply_from: Date,
    pub from: Date,
    pub to: Date,
}

/// A customer proven to own the requested Marktlokation.
///
/// Constructed only by [`authorize`]. Handlers receive it by value, so the type
/// is the proof: no context, no customer-scoped work.
#[derive(Debug, Clone, Deserialize)]
pub struct PortalAuthCtx {
    /// `vertragd`'s customer identifier — the key for contract lookups.
    pub customer_id: Uuid,
    #[serde(default)]
    pub kunden_nr: Option<String>,
    /// `B2C` or `B2B`, as classified by `vertragd`.
    pub kundentyp: String,
    /// The Marktlokation this context authorises, as `vertragd` echoes it.
    pub malo_id: String,
    /// The customer's supply periods there, oldest first, ended ones included.
    pub supplies: Vec<Supply>,
    /// Nobody else was ever supplied there: what is keyed by `malo_id` is theirs.
    pub sole_occupant: bool,
}

impl PortalAuthCtx {
    /// The supply running today, else the next one, else the last.
    ///
    /// # Errors
    ///
    /// `404` when the customer has no supply there.
    pub fn contract(&self) -> ApiResult<&Supply> {
        let today = mako_fristen::heute();
        self.supplies
            .iter()
            .find(|s| s.lieferende.is_none_or(|end| end >= today))
            .or(self.supplies.last())
            .ok_or(ApiError::NotFound)
    }

    /// The contracts whose supply has begun.
    pub fn begun(&self) -> impl Iterator<Item = &Supply> {
        let today = mako_fristen::heute();
        self.supplies
            .iter()
            .filter(move |s| s.lieferbeginn <= today)
    }

    /// `from..=to` narrowed to one uninterrupted own supply up to today — the
    /// most recent that touches it.
    ///
    /// # Errors
    ///
    /// `409 supply_not_started` before the first Lieferbeginn,
    /// `404 no_supply_in_period` when the customer was not supplied then.
    pub fn window(&self, from: Option<Date>, to: Option<Date>) -> ApiResult<Window> {
        let today = mako_fristen::heute();
        let mut own: Vec<(Date, Date)> = Vec::new();
        for s in self.begun() {
            let end = s.lieferende.unwrap_or(today).min(today);
            match own.last_mut() {
                Some((_, last)) if last.next_day().is_none_or(|next| s.lieferbeginn <= next) => {
                    *last = end.max(*last);
                }
                _ => own.push((s.lieferbeginn, end)),
            }
        }
        if own.is_empty() {
            return Err(not_started());
        }
        own.into_iter()
            .rev()
            .map(|(start, end)| Window {
                supply_from: start,
                from: from.map_or(start, |d| d.max(start)),
                to: to.map_or(end, |d| d.min(end)),
            })
            .find(|w| w.from <= w.to)
            .ok_or_else(|| {
                ApiError::not_found("the customer was not supplied in this period")
                    .with_code("no_supply_in_period")
            })
    }

    /// The first day of the supply running today.
    ///
    /// # Errors
    ///
    /// `409 supply_not_started` or `409 supply_ended`.
    pub fn current(&self) -> ApiResult<Date> {
        let today = mako_fristen::heute();
        if self.begun().next().is_none() {
            return Err(not_started());
        }
        self.window(Some(today), Some(today))
            .map(|w| w.supply_from)
            .map_err(|_| {
                ApiError::conflict("the customer's supply here has ended").with_code("supply_ended")
            })
    }
}

fn not_started() -> ApiError {
    ApiError::conflict("the supply has not started").with_code("supply_not_started")
}

/// Authorize the caller for `malo_id`, or produce the HTTP error to return.
///
/// # Errors
///
/// - `401` — no `Authorization` header, an unverifiable token, or no customer
///   profile behind it.
/// - `400` — `malo_id` is not a MaLo-ID.
/// - `403` — a valid customer who does not own this Marktlokation.
/// - `503` — `vertragd` unreachable or erroring. Never "allow": an
///   authorization service that cannot answer is not an answer of yes.
pub async fn authorize(
    cfg: &PortaldConfig,
    clients: &PortalClients,
    headers: &HeaderMap,
    malo_id: &str,
) -> ApiResult<PortalAuthCtx> {
    // The path parameter ends up in upstream paths; only a MaLo-ID gets there.
    if malo_id.len() != 11 || !malo_id.bytes().all(|b| b.is_ascii_digit()) {
        return Err(ApiError::bad_request("malo_id is not an 11-digit MaLo-ID"));
    }
    let Some(vertragd_url) = cfg.vertragd_url.as_deref() else {
        // Reachable only with `allow_insecure_no_auth`; startup refuses
        // otherwise (see `Portald::validate`). Logged per request rather than once,
        // because the interesting fact is *which* data went out unauthorised.
        tracing::warn!(
            malo_id,
            "portald: allow_insecure_no_auth — serving customer data without ownership check"
        );
        return Ok(PortalAuthCtx {
            customer_id: Uuid::nil(),
            kunden_nr: None,
            kundentyp: "B2C".to_owned(),
            malo_id: malo_id.to_owned(),
            supplies: vec![Supply {
                vertrag_id: Uuid::nil(),
                komponente_id: Uuid::nil(),
                vertrags_nr: String::new(),
                sparte: "STROM".to_owned(),
                lieferbeginn: Date::MIN,
                lieferende: None,
            }],
            sole_occupant: true,
        });
    };

    // A repeated `Authorization` header is refused rather than read first-wins:
    // vertragd authenticates the token this reads, and an intermediary picking
    // the other occurrence would authorize a different customer.
    let header = mako_service::headers::single_str(headers, header::AUTHORIZATION.as_str())
        .map_err(|_| ApiError::Unauthorized)?;
    let Some(token) = header else {
        return Err(ApiError::Unauthorized);
    };

    let mut req = clients
        .auth_client
        .get(format!(
            "{}/api/v1/kunden/authenticate",
            vertragd_url.trim_end_matches('/')
        ))
        .query(&[("malo_id", malo_id)])
        .header(header::AUTHORIZATION, token);
    if let Some(key) = &cfg.vertragd_api_key {
        // `X-Api-Key`, never `bearer_auth`: that appends a second
        // `Authorization` header and leaves the identity vertragd reads up to
        // header ordering.
        req = req.header("X-Api-Key", key.expose_secret());
    }

    let resp = match req.send().await {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!(malo_id, error = %e, "portald: vertragd unreachable");
            return Err(unavailable(e));
        }
    };

    match resp.status() {
        s if s.is_success() => {
            // A success that does not say who the customer is and when they were
            // supplied is a contract violation, not a customer to serve.
            let ctx: PortalAuthCtx = resp.json().await.map_err(|e| {
                tracing::warn!(
                    malo_id,
                    "portald: vertragd's verdict is incomplete — refusing"
                );
                unavailable(e)
            })?;
            if ctx.malo_id != malo_id {
                return Err(unavailable(anyhow::anyhow!(
                    "vertragd answered for another Marktlokation"
                )));
            }
            Ok(ctx)
        }
        // No customer profile behind the token is as unauthenticated as no token.
        StatusCode::UNAUTHORIZED | StatusCode::NOT_FOUND => Err(ApiError::Unauthorized),
        StatusCode::FORBIDDEN => {
            tracing::warn!(malo_id, "portald: customer not authorized for this MaLo");
            Err(ApiError::forbidden(
                "not authorized to access this delivery point",
            ))
        }
        s => {
            tracing::warn!(malo_id, status = %s, "portald: vertragd auth check failed");
            Err(unavailable(anyhow::anyhow!("vertragd answered {s}")))
        }
    }
}

/// `503` naming `vertragd`: an authorization service that cannot answer is
/// not an answer of yes. `cause` is logged beside the `error_id`.
fn unavailable(cause: impl Into<anyhow::Error>) -> ApiError {
    ApiError::upstream_unreachable("vertragd", cause)
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::Duration;

    fn supply(from: i64, to: Option<i64>) -> Supply {
        let day = |n: i64| mako_fristen::heute() + Duration::days(n);
        Supply {
            vertrag_id: Uuid::new_v4(),
            komponente_id: Uuid::new_v4(),
            vertrags_nr: format!("VV{from}"),
            sparte: "STROM".to_owned(),
            lieferbeginn: day(from),
            lieferende: to.map(day),
        }
    }

    fn ctx(supplies: Vec<Supply>) -> PortalAuthCtx {
        PortalAuthCtx {
            customer_id: Uuid::nil(),
            kunden_nr: None,
            kundentyp: "B2C".to_owned(),
            malo_id: "51238696012".to_owned(),
            supplies,
            sole_occupant: false,
        }
    }

    fn code<T: std::fmt::Debug>(r: ApiResult<T>) -> String {
        r.expect_err("refused").code().unwrap_or("-").to_owned()
    }

    #[test]
    fn a_window_never_leaves_the_customers_own_supply() {
        let day = |n: i64| mako_fristen::heute() + Duration::days(n);
        let own = ctx(vec![supply(-30, None)]);
        let w = own.window(Some(day(-400)), Some(day(400))).unwrap();
        assert_eq!((w.from, w.to), (day(-30), day(0)));
        assert_eq!(
            code(own.window(Some(day(-400)), Some(day(-31)))),
            "no_supply_in_period"
        );

        // Two contracts without a gap are one supply; a gap is somebody else's.
        let renewed = ctx(vec![supply(-90, Some(-31)), supply(-30, None)]);
        assert_eq!(renewed.window(None, None).unwrap().from, day(-90));
        let returned = ctx(vec![supply(-90, Some(-60)), supply(-30, None)]);
        assert_eq!(returned.window(None, None).unwrap().from, day(-30));
        let earlier = returned.window(None, Some(day(-40))).unwrap();
        assert_eq!((earlier.from, earlier.to), (day(-90), day(-60)));
    }

    #[test]
    fn before_lieferbeginn_there_is_a_contract_and_no_window() {
        let next = ctx(vec![supply(10, None)]);
        assert_eq!(next.contract().unwrap().vertrags_nr, "VV10");
        assert_eq!(code(next.window(None, None)), "supply_not_started");
        assert_eq!(code(next.current()), "supply_not_started");
        let between = ctx(vec![supply(-90, Some(-60)), supply(10, None)]);
        assert_eq!(between.contract().unwrap().vertrags_nr, "VV10");
        assert_eq!(code(between.current()), "supply_ended");
    }
}
