//! Address of a market transaction, independent of its transport deliveries.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The document, transaction and addressed parties of the original message.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MarketReference {
    /// BGM document number.
    pub document: String,
    /// Transaction number from CNI or IDE.
    pub transaction: String,
    /// Party sending the original.
    pub sender: MarketParty,
    /// Party the original addresses.
    pub receiver: MarketParty,
    /// Direction of the original from this deployment.
    pub direction: Direction,
    /// Prüfidentifikator when the message carries one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pruefidentifikator: Option<String>,
}

/// A participant addressed in one market role.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MarketParty {
    /// MP-ID on the original message.
    pub id: String,
    /// Market role on the original message.
    pub role: String,
}

/// Direction from the perspective of the local party.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Direction {
    /// Received by this deployment.
    Inbound,
    /// Sent by this deployment.
    Outbound,
}

impl MarketReference {
    /// Syntax shared by market messages and the commands that answer them.
    #[must_use]
    pub fn is_valid(&self) -> bool {
        let text =
            |value: &str, max: usize| !value.trim().is_empty() && value.chars().count() <= max;
        let party = |p: &MarketParty| {
            p.id.len() == 13
                && p.id.bytes().all(|b| b.is_ascii_digit())
                && text(&p.role, 8)
                && p.role.chars().count() >= 2
        };
        text(&self.document, 35)
            && text(&self.transaction, 35)
            && party(&self.sender)
            && party(&self.receiver)
            && self
                .pruefidentifikator
                .as_ref()
                .is_none_or(|p| p.len() == 5 && p.bytes().all(|b| b.is_ascii_digit()))
    }
    /// The correlation index key for this transaction and its location.
    #[must_use]
    pub fn key(&self, melo: &str) -> String {
        use sha2::{Digest as _, Sha256};
        let mut hash = Sha256::new();
        for part in [
            melo,
            match self.direction {
                Direction::Inbound => "inbound",
                Direction::Outbound => "outbound",
            },
            self.pruefidentifikator.as_deref().unwrap_or(""),
            &self.sender.id,
            &self.sender.role,
            &self.receiver.id,
            &self.receiver.role,
            &self.document,
            &self.transaction,
        ] {
            hash.update((part.len() as u64).to_be_bytes());
            hash.update(part.as_bytes());
        }
        format!("market-reference:{}", hex::encode(hash.finalize()))
    }
}
