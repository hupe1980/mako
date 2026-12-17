//! Address of a market transaction, independent of its transport deliveries.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The document, transaction and addressed parties of the original message.
#[derive(
    Clone,
    Debug,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Serialize,
    Deserialize,
    JsonSchema,
    utoipa::ToSchema,
)]
#[serde(deny_unknown_fields)]
#[schemars(extend("if" = serde_json::json!({"required":["pruefidentifikator"],"properties":{"pruefidentifikator":{"pattern":"^(15|17|19|35)[0-9]{3}$"}}}), "else" = serde_json::json!({"required":["transaction"]})))]
pub struct MarketReference {
    /// BGM document number.
    #[schemars(length(min = 1, max = 35))]
    pub document: String,
    /// Original CNI or IDE, omitted for REQOTE, QUOTES, ORDERS and ORDRSP.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present_text"
    )]
    #[schemars(with = "String", length(min = 1, max = 35))]
    pub transaction: Option<String>,
    /// Party sending the original.
    pub sender: MarketParty,
    /// Party the original addresses.
    pub receiver: MarketParty,
    /// Direction of the original from this deployment.
    pub direction: Direction,
    /// Prüfidentifikator when the message carries one.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present_text"
    )]
    #[schemars(with = "String", regex(pattern = "^[0-9]{5}$"))]
    pub pruefidentifikator: Option<String>,
}

fn present_text<'de, D: serde::Deserializer<'de>>(value: D) -> Result<Option<String>, D::Error> {
    String::deserialize(value).map(Some)
}

/// A participant addressed in one market role.
#[derive(
    Clone,
    Debug,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Serialize,
    Deserialize,
    JsonSchema,
    utoipa::ToSchema,
)]
#[serde(deny_unknown_fields)]
pub struct MarketParty {
    /// MP-ID on the original message.
    #[schemars(regex(pattern = "^[0-9]{13}$"))]
    pub id: String,
    /// Market role on the original message.
    #[schemars(length(min = 2, max = 8))]
    pub role: String,
}

/// Direction from the perspective of the local party.
#[derive(
    Clone,
    Debug,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Serialize,
    Deserialize,
    JsonSchema,
    utoipa::ToSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum Direction {
    /// Received by this deployment.
    Inbound,
    /// Sent by this deployment.
    Outbound,
}

/// Identify one business document by its PID, NAD parties and BGM number.
#[must_use]
pub fn document_key(pid: u32, sender: &str, receiver: &str, document: &str) -> String {
    format!(
        "edifact-document:{}",
        serde_json::json!([pid, sender, receiver, document])
    )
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
            && match &self.transaction {
                Some(transaction) => text(transaction, 35),
                None => self
                    .pruefidentifikator
                    .as_deref()
                    .is_some_and(|pid| matches!(pid.get(..2), Some("15" | "17" | "19" | "35"))),
            }
            && party(&self.sender)
            && party(&self.receiver)
            && self
                .pruefidentifikator
                .as_ref()
                .is_none_or(|p| p.len() == 5 && p.bytes().all(|b| b.is_ascii_digit()))
    }
    /// The correlation key of a transaction within its location scope.
    #[must_use]
    pub fn key(&self, location: &str) -> String {
        use sha2::{Digest as _, Sha256};
        let mut hash = Sha256::new();
        for part in [
            location,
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
            self.transaction.as_deref().unwrap_or(""),
        ] {
            hash.update((part.len() as u64).to_be_bytes());
            hash.update(part.as_bytes());
        }
        format!("market-reference:{}", hex::encode(hash.finalize()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_a_document_addressed_pid_can_omit_the_transaction() {
        let schema = serde_json::to_value(schemars::schema_for!(MarketReference)).unwrap();
        assert!(
            !schema["required"]
                .as_array()
                .unwrap()
                .iter()
                .any(|key| key == "transaction")
        );
        assert_eq!(schema["properties"]["transaction"]["type"], "string");
        assert_eq!(
            schema["if"]["properties"]["pruefidentifikator"]["pattern"],
            "^(15|17|19|35)[0-9]{3}$"
        );
        assert_eq!(schema["else"]["required"][0], "transaction");
        let mut value = serde_json::json!({"document":"A", "direction":"inbound",
            "sender":{"id":"9900357000004","role":"NB"}, "receiver":{"id":"9900357000028","role":"MSB"}});
        for (pid, valid) in [
            ("15004", true),
            ("35004", true),
            ("17116", true),
            ("19119", true),
            ("21029", false),
            ("17abc", false),
            ("35", false),
            ("15abc", false),
            ("３５００４", false),
        ] {
            value["pruefidentifikator"] = pid.into();
            let address: MarketReference = serde_json::from_value(value.clone()).unwrap();
            assert_eq!(address.is_valid(), valid);
            assert!(
                serde_json::to_value(address)
                    .unwrap()
                    .get("transaction")
                    .is_none()
            );
        }
        value.as_object_mut().unwrap().remove("pruefidentifikator");
        assert!(
            !serde_json::from_value::<MarketReference>(value.clone())
                .unwrap()
                .is_valid()
        );
        value["transaction"] = serde_json::Value::Null;
        assert!(serde_json::from_value::<MarketReference>(value.clone()).is_err());
        value["transaction"] = "1".into();
        assert!(
            serde_json::from_value::<MarketReference>(value)
                .unwrap()
                .is_valid()
        );
    }
}
