#![forbid(unsafe_code)]
#![doc = include_str!("../README.md")]
mod difference;
mod group_list;
pub use group_list::{BalancingGroupList, GroupEntry, OperatingPartner};

use serde::Deserialize;
use std::collections::HashSet;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

/// Failure to read a hydrogen market message.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The JSON does not match the message structure.
    #[error("invalid hydrogen market JSON: {0}")]
    Json(#[from] serde_json::Error),
    /// A reported value or interval violates the supported profile.
    #[error("invalid BALANCING v0.9 profile")]
    InvalidProfile,
    /// The wire header names an unsupported family, subtype or version.
    #[error("unsupported message profile {family}/{subtype}/{version}")]
    UnsupportedProfile {
        /// Reported message family.
        family: String,
        /// Reported message subtype.
        subtype: String,
        /// Reported wire version.
        version: String,
    },
    /// The reporting hour's post-monthly balance minus its closed balance disagrees with the reported difference.
    #[error("inconsistent post-monthly difference for the hour starting {0}")]
    DifferenceMismatch(String),
    /// A post-monthly numeric token exceeds the supported arithmetic limits.
    #[error("post-monthly quantity exceeds the supported length or exponent")]
    QuantityOutOfRange,
    /// The list has no entries or its header and participants do not match the group-list profile.
    #[error("invalid BALANCINGGROUPLIST v0.9 header, parties or empty list")]
    InvalidGroupList,
    /// A named field in a group-list entry violates the profile.
    #[error("invalid balancingGroupList[{index}] field {field}")]
    InvalidGroupEntry {
        /// Zero-based index of the group entry.
        index: usize,
        /// Invalid field or validity interval.
        field: &'static str,
    },
    /// The sender designates a zero cumulative balance as Causer.
    #[error("a zero cumulative balance requires Helper")]
    ZeroCumulativeCauser,
}

/// BALANCING v0.9 data with quantities retained as decimal text.
#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "review", derive(serde::Serialize, utoipa::ToSchema))]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Balance {
    /// Document header.
    pub message: Message,
    /// Sender and recipient.
    pub parties: Parties,
    /// Reported balance data.
    pub balancing_data: Data,
}

/// Versioned market document header.
#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "review", derive(serde::Serialize, utoipa::ToSchema))]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Message {
    #[serde(rename = "type")]
    /// Message family.
    pub kind: String,
    /// Message subtype.
    pub sub_type: String,
    /// Message format version.
    pub version: String,
    /// Source document number.
    pub document_number: String,
    #[cfg_attr(feature = "review", schema(format = DateTime))]
    /// UTC creation timestamp.
    pub creation_date_time: String,
}

/// Declared participants in the exchange.
#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "review", derive(serde::Serialize, utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct Parties {
    /// Declaring participant.
    pub sender: Party,
    /// Addressed participant.
    pub recipient: Party,
}

/// Participant code and market role.
#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "review", derive(serde::Serialize, utoipa::ToSchema))]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Party {
    /// Hydrogen market participant code.
    pub partner_code: String,
    /// Role in the hydrogen market.
    pub partner_role: String,
}

/// Quantities for one balancing group and data timestamp.
#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "review", derive(serde::Serialize, utoipa::ToSchema))]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Data {
    /// Network cluster.
    pub cluster_id: String,
    /// Balancing group account.
    pub internal_account: String,
    /// Reported quantity unit.
    pub unit: String,
    #[cfg_attr(feature = "review", schema(format = DateTime))]
    /// UTC data timestamp.
    pub as_of_date: String,
    /// Reported quantity series.
    pub balancing_figures: Vec<Figure>,
}

/// Reported series of a single quantity type.
#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "review", derive(serde::Serialize, utoipa::ToSchema))]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Figure {
    /// Market quantity type.
    pub quantity_type: String,
    /// Periods in reporting order.
    pub values: Vec<Period>,
}

/// Reported interval and exact quantity in kWh.
#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "review", derive(serde::Serialize, utoipa::ToSchema))]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Period {
    #[cfg_attr(feature = "review", schema(format = DateTime))]
    /// UTC interval start.
    pub period_start: String,
    #[cfg_attr(feature = "review", schema(format = DateTime))]
    /// UTC interval end.
    pub period_end: String,
    #[serde(deserialize_with = "quantity")]
    /// Exact JSON number token.
    pub quantity: String,
    /// Reported data quality.
    pub quality: String,
    #[serde(
        skip_serializing_if = "Option::is_none",
        default,
        deserialize_with = "designation"
    )]
    /// Reported designation of the cumulative balance.
    pub helper_causer: Option<String>,
}

fn designation<'de, D: serde::Deserializer<'de>>(de: D) -> Result<Option<String>, D::Error> {
    String::deserialize(de).map(Some)
}

fn quantity<'de, D: serde::Deserializer<'de>>(de: D) -> Result<String, D::Error> {
    let literal = Box::<serde_json::value::RawValue>::deserialize(de)?;
    let raw = literal.get();
    // RawValue retains the original JSON token, including fractional digits beyond f64 precision.
    if !matches!(raw.as_bytes().first(), Some(b'-' | b'0'..=b'9')) {
        return Err(serde::de::Error::custom("quantity must be a JSON number"));
    }
    Ok(raw.to_owned())
}

fn utc(value: &str) -> Option<OffsetDateTime> {
    if value.len() != 20 || !value.ends_with('Z') || value.as_bytes()[10] != b'T' {
        return None;
    }
    OffsetDateTime::parse(value, &Rfc3339).ok()
}

// THE BKM guide v0.9 § 9.2.1, pp. 54–55: the current hour has quarter-hour
// balances; the forecast for a following hour can cover a whole clock hour.
fn balance_interval(start: OffsetDateTime, end: OffsetDateTime, quality: &str) -> bool {
    let seconds = (end - start).whole_seconds();
    (start.unix_timestamp().rem_euclid(900) == 0 && seconds == 900)
        || (quality == "prognosis"
            && start.unix_timestamp().rem_euclid(3600) == 0
            && seconds == 3600)
}

/// Whether a code contains the thirteen digits of a hydrogen market participant ID.
#[must_use]
pub fn partner_code(code: &str) -> bool {
    code.len() == 13 && code.bytes().all(|b| b.is_ascii_digit())
}

/// A validated hydrogen market document tagged with its wire profile.
#[derive(Debug)]
pub enum MarketMessage {
    /// Continuous balancing data reported to the balancing group.
    ContinuousBalancing(Balance),
    /// Post-monthly and closed balances with their reported hourly differences.
    DifferenceQuantities(Balance),
    /// Group assignments reported to a hydrogen grid operator.
    BalancingGroupList(BalancingGroupList),
}

impl MarketMessage {
    /// Select the exact profile named in the document and validate its data.
    #[must_use = "unsupported profiles and invalid data must be handled"]
    pub fn parse(document: &str) -> Result<Self, Error> {
        #[derive(Deserialize)]
        struct Envelope {
            message: Header,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Header {
            #[serde(rename = "type")]
            family: String,
            sub_type: String,
            version: String,
        }
        let header = serde_json::from_str::<Envelope>(document)?.message;
        match (
            header.family.as_str(),
            header.sub_type.as_str(),
            header.version.as_str(),
        ) {
            ("BALANCING", "ContinuousBalancing", "0.9") => {
                Balance::parse(document).map(Self::ContinuousBalancing)
            }
            ("BALANCING", "DifferenceQuantities", "0.9") => {
                let balance: Balance = serde_json::from_str(document)?;
                balance.validate_context()?;
                difference::validate(&balance.balancing_data)?;
                Ok(Self::DifferenceQuantities(balance))
            }
            ("BALANCINGGROUPLIST", "Default", "0.9") => {
                let list: BalancingGroupList = serde_json::from_str(document)?;
                list.validate()?;
                Ok(Self::BalancingGroupList(list))
            }
            _ => Err(Error::UnsupportedProfile {
                family: header.family,
                subtype: header.sub_type,
                version: header.version,
            }),
        }
    }
}

impl Balance {
    /// Parse and validate a ContinuousBalancing v0.9 document.
    #[must_use = "invalid market messages must be handled"]
    pub fn parse(document: &str) -> Result<Self, Error> {
        let balance: Self = serde_json::from_str(document)?;
        if balance.message.kind != "BALANCING"
            || balance.message.sub_type != "ContinuousBalancing"
            || balance.message.version != "0.9"
        {
            return Err(Error::InvalidProfile);
        }
        balance.validate_context()?;
        let data = &balance.balancing_data;
        let mut kinds = HashSet::new();
        for figure in &data.balancing_figures {
            let cumulative = match figure.quantity_type.as_str() {
                "BGBalanceCumulative" | "BGBalanceCumulativeExternal" => true,
                "BGBalance" | "OverallNetworkStatus" => false,
                _ => return Err(Error::InvalidProfile),
            };
            if !kinds.insert(figure.quantity_type.as_str()) || figure.values.is_empty() {
                return Err(Error::InvalidProfile);
            }
            let mut last_end = None;
            for period in &figure.values {
                let start = utc(&period.period_start).ok_or(Error::InvalidProfile)?;
                let end = utc(&period.period_end).ok_or(Error::InvalidProfile)?;
                if start >= end
                    || (figure.quantity_type == "BGBalance"
                        && !balance_interval(start, end, &period.quality))
                    || last_end.is_some_and(|end| {
                        end >= period.period_end.as_str()
                            || (figure.quantity_type == "BGBalance"
                                && end > period.period_start.as_str())
                    })
                    || !matches!(
                        period.quality.as_str(),
                        "preliminary" | "closed" | "prognosis"
                    )
                    || !matches!(
                        (cumulative, period.helper_causer.as_deref()),
                        (true, Some("Helper" | "Causer")) | (false, None)
                    )
                {
                    return Err(Error::InvalidProfile);
                }
                // BALANCING v0.9 § 3, values: a zero cumulative balance is Helper.
                if cumulative && period.helper_causer.as_deref() == Some("Causer") {
                    let nonzero = period
                        .quantity
                        .bytes()
                        .take_while(|b| !matches!(b, b'e' | b'E'))
                        .any(|b| matches!(b, b'1'..=b'9'));
                    if !nonzero {
                        return Err(Error::ZeroCumulativeCauser);
                    }
                }
                last_end = Some(period.period_end.as_str());
            }
        }
        if !kinds.contains("BGBalance") || !kinds.contains("BGBalanceCumulative") {
            return Err(Error::InvalidProfile);
        }
        Ok(balance)
    }

    fn validate_context(&self) -> Result<(), Error> {
        let data = &self.balancing_data;
        if !valid_context(
            &self.message,
            &self.parties,
            "BalancingGroupResponsibleParty",
        ) || utc(&data.as_of_date).is_none()
            || data.unit != "kWh"
            || !(1..=64).contains(&data.cluster_id.chars().count())
            || data.cluster_id.chars().any(char::is_control)
            || data.internal_account.chars().any(char::is_control)
            || data.internal_account.is_empty()
            || data.balancing_figures.is_empty()
        {
            return Err(Error::InvalidProfile);
        }
        Ok(())
    }
}

fn valid_context(message: &Message, parties: &Parties, recipient_role: &str) -> bool {
    (1..=64).contains(&message.document_number.len())
        && message
            .document_number
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        && utc(&message.creation_date_time).is_some()
        && partner_code(&parties.sender.partner_code)
        && partner_code(&parties.recipient.partner_code)
        && parties.sender.partner_role == "HydrogenMarketAreaManager"
        && parties.recipient.partner_role == recipient_role
}
