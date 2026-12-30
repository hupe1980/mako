//! The typed Sperr-/Entsperrauftrag domain — enums instead of loose strings.
//!
//! Every value here is one the ORDERS or IFTSTA AHB defines, and carries the
//! EDIFACT code it maps to. Typed rather than `String` + a database `CHECK`, so
//! a bad value is a 400 at the boundary instead of an SQL error in the response
//! body.

use serde::{Deserialize, Serialize};

/// It picks the Entscheidungsbäume and the makod process: GPKE Teil 2 Kap. 3.5
/// (BK6-24-174 Anlage 1b) or BDEW-AWH Sperrprozesse Gas V1.0 Kap. 3.2–3.4.
pub use crate::feld::model::Sparte;

/// What the Netzbetreiber was asked to do — BGM 1001 on the ORDERS.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    sqlx::Type,
    schemars::JsonSchema,
    utoipa::ToSchema,
)]
#[sqlx(type_name = "TEXT", rename_all = "lowercase")]
#[serde(rename_all = "lowercase")]
pub enum OrderType {
    /// `BGM+Z51` — Sperrung. Arrives as ORDERS **17115** (Sperrauftrag).
    Sperrung,
    /// `BGM+Z52` — Entsperrung. Arrives as ORDERS **17117** (Entsperrauftrag).
    Entsperrung,
}

impl OrderType {
    /// The ORDERS Prüfidentifikator this order type arrives on.
    #[must_use]
    pub const fn pid(self) -> u32 {
        match self {
            Self::Sperrung => 17115,
            Self::Entsperrung => 17117,
        }
    }

    /// Derive the order type from an inbound ORDERS Prüfidentifikator.
    ///
    /// 17116 (Anfrage Sperrung, NB→MSB) is deliberately not mapped: it is the
    /// NB asking the Messstellenbetreiber whether the meter is reachable, not an
    /// order for this queue to execute.
    #[must_use]
    pub const fn from_pid(pid: u32) -> Option<Self> {
        match pid {
            17115 => Some(Self::Sperrung),
            17117 => Some(Self::Entsperrung),
            _ => None,
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Sperrung => "sperrung",
            Self::Entsperrung => "entsperrung",
        }
    }
}

impl Sparte {
    /// The Sparte as the engine names it.
    #[must_use]
    pub const fn engine(self) -> mako_engine::types::Sparte {
        match self {
            Self::Strom => mako_engine::types::Sparte::Strom,
            Self::Gas => mako_engine::types::Sparte::Gas,
        }
    }
}

/// Where the order stands in this service.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    sqlx::Type,
    schemars::JsonSchema,
    utoipa::ToSchema,
)]
#[sqlx(type_name = "TEXT", rename_all = "lowercase")]
#[serde(rename_all = "lowercase")]
pub enum OrderStatus {
    /// Open: waiting for its answer, or for the field team.
    Pending,
    /// Refused with ORDRSP 19117. It never became field work.
    Rejected,
    /// Carried out — IFTSTA `DE4405 = Z14 erfolgreich`.
    Executed,
    /// Not carried out — IFTSTA `DE4405 = Z13 gescheitert`, or `Z32` where the
    /// MSB's answer ruled it out.
    Failed,
    /// Withdrawn before execution. No IFTSTA: nothing happened to report.
    Cancelled,
}

impl OrderStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Rejected => "rejected",
            Self::Executed => "executed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }
}

impl std::str::FromStr for OrderStatus {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "pending" => Ok(Self::Pending),
            "rejected" => Ok(Self::Rejected),
            "executed" => Ok(Self::Executed),
            "failed" => Ok(Self::Failed),
            "cancelled" => Ok(Self::Cancelled),
            other => Err(format!(
                "unknown status {other:?} — expected pending, rejected, executed, failed or cancelled"
            )),
        }
    }
}

/// What an order waits for next, the most urgent first: a Stornierung holds
/// everything else back, and an unanswered order is no field work.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    sqlx::Type,
    schemars::JsonSchema,
    utoipa::ToSchema,
)]
#[sqlx(type_name = "TEXT", rename_all = "lowercase")]
#[serde(rename_all = "lowercase")]
pub enum Schritt {
    /// The answer to the Lieferant's Stornierung, ORDRSP 19128 / 19129.
    Stornierung,
    /// The answer to the order, ORDRSP 19116 / 19117.
    Antwort,
    /// The visit, and its report.
    Ausfuehrung,
    /// makod to accept the field report, the IFTSTA 21039.
    Bericht,
}

impl Schritt {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Stornierung => "stornierung",
            Self::Antwort => "antwort",
            Self::Ausfuehrung => "ausfuehrung",
            Self::Bericht => "bericht",
        }
    }
}

/// `IMD+7081` on the Entsperrauftrag — whether the reconnection may be carried
/// out outside normal working hours.
///
/// The ORDERS AHB makes this a **Muss** on 17117: § 41f Abs. 7 EnWG requires the
/// restoration to be *unverzüglich*, and out-of-hours execution is what the
/// Lieferant asks for (and pays for) when the customer paid on a Friday evening.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    sqlx::Type,
    schemars::JsonSchema,
    utoipa::ToSchema,
)]
#[sqlx(type_name = "TEXT", rename_all = "snake_case")]
#[serde(rename_all = "snake_case")]
pub enum Arbeitszeit {
    /// `Z53` — innerhalb der Arbeitszeit.
    Innerhalb,
    /// `Z54` — auch außerhalb der Arbeitszeit.
    AuchAusserhalb,
}

impl Arbeitszeit {
    /// The `IMD 7081` code.
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::Innerhalb => "Z53",
            Self::AuchAusserhalb => "Z54",
        }
    }
}

/// Whom an unsuccessful visit is put down to.
///
/// The Lieferant asks why a Sperrung did not happen, and „niemand angetroffen"
/// and „der Monteur kam nicht" are different answers with different costs.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    sqlx::Type,
    schemars::JsonSchema,
    utoipa::ToSchema,
)]
#[sqlx(type_name = "TEXT", rename_all = "snake_case")]
#[serde(rename_all = "snake_case")]
pub enum Responsible {
    /// The Anschlussnutzer: refused access, or prevented the work.
    Customer,
    /// The firm or team sent to do the work: did not come, came unequipped.
    Contractor,
    /// The Netzbetreiber itself: a wrong address, a withdrawn or faulty order.
    Operator,
    /// Nobody: nobody was there, the device could not be reached.
    Nobody,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pid_and_order_type_round_trip() {
        for t in [OrderType::Sperrung, OrderType::Entsperrung] {
            assert_eq!(OrderType::from_pid(t.pid()), Some(t));
        }
    }

    #[test]
    fn anfrage_sperrung_is_not_an_executable_order() {
        // 17116 is the NB asking the MSB whether the meter is reachable. Mapping
        // it into this queue would put a question in front of a field team as
        // though it were a disconnection order.
        assert_eq!(OrderType::from_pid(17116), None);
        assert_eq!(OrderType::from_pid(0), None);
    }

    #[test]
    fn status_parses_from_the_wire_and_rejects_anything_else() {
        assert_eq!(
            "executed".parse::<OrderStatus>().unwrap(),
            OrderStatus::Executed
        );
        // A query string is caller-controlled; an unknown value must be a 400,
        // not a filter that silently matches nothing.
        assert!("EXECUTED".parse::<OrderStatus>().is_err());
        assert!("done".parse::<OrderStatus>().is_err());
    }

    #[test]
    fn arbeitszeit_codes_are_the_imd_7081_values() {
        assert_eq!(Arbeitszeit::Innerhalb.code(), "Z53");
        assert_eq!(Arbeitszeit::AuchAusserhalb.code(), "Z54");
    }
}
