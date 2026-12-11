use serde::Deserialize;

use crate::{Error, Message, Parties, partner_code, utc, valid_context};

/// The market area manager's list of balancing groups for a hydrogen grid operator.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct BalancingGroupList {
    /// Document identity and creation time.
    pub message: Message,
    /// Declared sender and recipient.
    pub parties: Parties,
    /// Groups in the sender's reporting order.
    pub balancing_group_list: Vec<GroupEntry>,
}

/// Group assignment with its own validity period.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct GroupEntry {
    /// Balancing group identifier.
    pub internal_account: String,
    /// Assigned network cluster.
    pub cluster_id: String,
    /// UTC start of group validity.
    pub from: String,
    /// UTC end of group validity.
    pub to: String,
    /// Partner responsible for this group.
    pub market_partner: OperatingPartner,
}

/// Responsible partner and its independently reported dates.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct OperatingPartner {
    /// Thirteen-digit hydrogen market partner code.
    pub market_partner_code: String,
    /// Reported partner name.
    pub market_partner_name: String,
    /// UTC start of partner validity.
    pub market_partner_from: String,
    /// UTC end of partner validity.
    pub market_partner_to: String,
}

fn valid_period(from: &str, to: &str) -> bool {
    utc(from)
        .zip(utc(to))
        .is_some_and(|(start, end)| start <= end)
}

impl BalancingGroupList {
    pub(crate) fn validate(&self) -> Result<(), Error> {
        if self.balancing_group_list.is_empty()
            || !valid_context(&self.message, &self.parties, "HydrogenGridOperator")
        {
            return Err(Error::InvalidGroupList);
        }
        for (index, group) in self.balancing_group_list.iter().enumerate() {
            let partner = &group.market_partner;
            let fields = [
                (
                    "internalAccount",
                    (1..=64).contains(&group.internal_account.chars().count()),
                ),
                (
                    "clusterId",
                    (1..=64).contains(&group.cluster_id.chars().count()),
                ),
                ("from/to", valid_period(&group.from, &group.to)),
                (
                    "marketPartnerCode",
                    partner_code(&partner.market_partner_code),
                ),
                (
                    "marketPartnerName",
                    (1..=64).contains(&partner.market_partner_name.chars().count()),
                ),
                (
                    "marketPartnerFrom/marketPartnerTo",
                    valid_period(&partner.market_partner_from, &partner.market_partner_to),
                ),
            ];
            if let Some((field, _)) = fields.into_iter().find(|(_, valid)| !valid) {
                return Err(Error::InvalidGroupEntry { index, field });
            }
        }
        Ok(())
    }
}
