//! Operator delivery of the journal's sealed decision.

use std::sync::Arc;

use agentplane::{
    core::StoreError,
    journal::{JournalStore, Record, RecordKind},
    push::{Projection, PushMessage, PushNamespace, RunCompleted},
};

#[derive(serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct DecisionMade {
    run: agentplane::core::RunId,
    case: Option<agentplane::core::CaseId>,
    outcome: String,
    chain_head: agentplane::core::Digest,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    exhaustion: Option<agentplane::core::BudgetExceeded>,
    #[serde(skip_serializing_if = "Option::is_none")]
    live_spend: Option<DecisionSpend>,
}

#[derive(serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct DecisionSpend {
    #[serde(skip_serializing_if = "Option::is_none")]
    tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    minor_units: Option<u64>,
}

impl mako_service::EventPayload for DecisionMade {
    const TYPE: &'static str = mako_events::agent::DECISION_MADE;
}

/// Project the seal with the identity of the agent declared at admission.
#[derive(Debug)]
pub struct DecisionProjection {
    event: RunCompleted,
    journal: Arc<dyn JournalStore>,
}

impl DecisionProjection {
    /// Use the same tenant journal as the decision delivery worker.
    #[must_use]
    pub fn new(tenant: &str, journal: Arc<dyn JournalStore>) -> Self {
        Self {
            event: RunCompleted::new(mako_service::source("agentd", tenant))
                .event_type(mako_events::agent::DECISION_MADE)
                .for_tenant(tenant),
            journal,
        }
    }
}

#[async_trait::async_trait]
impl Projection for DecisionProjection {
    async fn messages(&self, record: &Record) -> Result<Vec<PushMessage>, StoreError> {
        let mut messages = self.event.messages(record).await?;
        if messages.is_empty() {
            return Ok(messages);
        }

        let first = self.journal.read_page(record.body.run, 0, 1).await?;
        let identity = first.first().and_then(|r| match r.kind() {
            RecordKind::RunAdmitted { governed_by, .. } => governed_by.as_deref(),
            _ => None,
        });
        let run = record.body.run.to_string();
        let policy = mako_events::data_handling(mako_events::agent::DECISION_MADE)
            .expect("catalogued decision type");
        for msg in &mut messages {
            let ce = &mut msg.payload;
            let data: DecisionMade = serde_json::from_value(ce["data"].take())
                .map_err(|error| StoreError::Backend(error.to_string()))?;
            ce["data"] = serde_json::to_value(data)
                .map_err(|error| StoreError::Backend(error.to_string()))?;
            ce["dataschema"] =
                mako_service::cloudevent::schema_url(mako_events::agent::DECISION_MADE).into();
            ce["partitionkey"] = run.clone().into();
            ce["correlationid"] = record
                .body
                .case
                .map_or_else(|| run.clone(), |id| id.to_string())
                .into();
            ce["dataclassification"] = policy.classification().into();
            if let Some(category) = policy.personal_category() {
                ce["dataregulation"] = "GDPR".into();
                ce["datacategory"] = category.into();
            }
            if let Some(identity) = identity {
                ce["authtype"] = "service_account".into();
                ce["authid"] = identity.name.clone().into();
            }
        }
        Ok(messages)
    }

    fn namespace(&self) -> PushNamespace {
        self.event.namespace()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_committed_event_schemas_are_current() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("events");
        let schema = mako_service::cloudevent::event_schema::<super::DecisionMade>();
        mako_service::cloudevent::compare_event_schemas(&dir, &[schema]).unwrap();
    }
}
