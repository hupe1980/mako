//! Operator delivery of the journal's sealed decision.

use std::sync::Arc;

use agentplane::{
    core::StoreError,
    journal::{JournalStore, Record, RecordKind},
    push::{Projection, PushMessage, PushNamespace, RunCompleted},
};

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
