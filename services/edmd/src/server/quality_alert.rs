//! One place that raises `de.mako.messwert.reading.quality.warning`.
//!
//! # Why this is shared rather than per-handler
//!
//! A batch can fail two independent ways: the **quality grade** of the session
//! is C/F, and the **validation pass** annotates individual intervals
//! (`NEGATIVE`, `CAPACITY`, `NON_BILLABLE`).
//! Either must raise the event, on every ingest door — otherwise a `FAULTY`
//! reading with an unremarkable statistical profile, or any reading arriving
//! over IoT push, bulk import or Kafka, is annotated in `quality_warnings` and
//! then goes quiet.
//!
//! Quiet is the problem. The event is what starts `agentd`'s `meter-data-agent`
//! (grade-F investigation) and `replacement-value-agent` (§ 60 Abs. 1 MsbG
//! Ersatzwertbildung). A billing-blocking interval nobody is told about sits in
//! the store until a settlement run trips over it — by which point the
//! measurement window that could have been re-read has closed.
//!
//! So the trigger lives here, is the union of both signals, and every ingest
//! door calls it with the same [`QualityAlert`].

use crate::domain::validation::BatchValidation;
use time::OffsetDateTime;

/// What an ingest door reports about one stored batch.
pub(crate) struct QualityAlert<'a> {
    pub malo_id: &'a str,
    /// Which ingest door this batch came through — `rlm-direct-push`,
    /// `iot-push`, `bulk-import`, `kafka-ingest`, `mscons`. Carried on the event
    /// so a recipient can tell a head-end system's feed from an operator upload
    /// without correlating back to edmd.
    pub door: &'a str,
    pub correlation_id: &'a str,
    pub causation_id: &'a str,
    pub sparte: Option<&'a str>,
    pub period_from: Option<OffsetDateTime>,
    pub period_to: Option<OffsetDateTime>,
    /// Validation outcome for the batch.
    pub validation: &'a BatchValidation,
    /// The session's quality summary, where the door computes one.
    pub hampel: Option<serde_json::Value>,
}

impl QualityAlert<'_> {
    /// Whether either signal fired. Doors use this for their own `202` vs `201`
    /// decision, so the status code and the event can never disagree.
    pub(crate) fn is_warning(&self) -> bool {
        !self.validation.is_clean()
            || self
                .hampel
                .as_ref()
                .and_then(|h| h["has_warnings"].as_bool())
                .unwrap_or(false)
    }
}

/// Raise the warning if either signal fired; do nothing otherwise.
///
/// The event is enqueued whether or not a webhook is configured: a § 60 Abs. 1
/// MsbG quality finding is a record before it is a notification, and gating the
/// emission on the delivery target means a webhook added later cannot recover
/// the findings made before it. `event_outbox` holds them either way.
///
/// An enqueue failure is logged, not propagated: the readings are already
/// stored, and turning a successful ingest into an error the sender retries
/// would hide the store rather than recover the notice.
pub(crate) async fn raise_quality_warning(
    pool: &sqlx::PgPool,
    tenant: &str,
    alert: &QualityAlert<'_>,
) {
    if let Some(ce) = alert.event(tenant) {
        crate::outbox::emit(pool, &ce).await;
    }
}

impl QualityAlert<'_> {
    pub(crate) fn event(&self, tenant: &str) -> Option<mako_service::CloudEvent> {
        if !self.is_warning() {
            return None;
        }

        let ce = mako_service::CloudEvent::new(
            mako_service::source("edmd", tenant),
            mako_events::messwert::READING_QUALITY_WARNING,
            self.malo_id,
            serde_json::json!({
                "malo_id": self.malo_id,
                "ingest_door": self.door,
                "sparte": self.sparte,
                "period_from": self.period_from.map(|t| mako_fristen::berlin_date(t).to_string()),
                "period_to": self.period_to.map(|t| mako_fristen::berlin_date(t - time::Duration::NANOSECOND).to_string()),
                "quality": self.hampel,
                "validation": {
                    "issue_count": self.validation.issue_count,
                    "billing_block_count": self.validation.billing_block_count,
                    "rules": self.validation.rules,
                },
                "legal_basis": "§ 60 Abs. 1 MsbG (Aufbereitung: Plausibilisierung und Ersatzwertbildung)",
                "recommended_action":
                    "Investigate with agentd meter-data-agent or edmd MCP get_timeseries \
                     before the next billing run; § 60 Abs. 1 Ersatzwertbildung via \
                     trigger_substitution where no measurement can be recovered",
            }),
        )
        .extension("tenantid", tenant.to_owned())
        .extension("correlationid", self.correlation_id.to_owned())
        .extension("causationid", self.causation_id.to_owned());

        Some(ce)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn validation(issues: usize, blocks: usize) -> BatchValidation {
        BatchValidation {
            issue_count: issues,
            billing_block_count: blocks,
            rules: if issues == 0 {
                Vec::new()
            } else {
                vec!["NON_BILLABLE".to_owned()]
            },
            skipped_rules: Vec::new(),
        }
    }

    fn alert<'a>(v: &'a BatchValidation, hampel: Option<serde_json::Value>) -> QualityAlert<'a> {
        QualityAlert {
            malo_id: "51238696012",
            door: "test",
            correlation_id: "c",
            causation_id: "s",
            sparte: Some("STROM"),
            period_from: None,
            period_to: None,
            validation: v,
            hampel,
        }
    }

    #[test]
    fn a_warning_uses_the_berlin_days_covered_by_the_half_open_window() {
        use time::macros::datetime;
        let v = validation(1, 1);
        let mut warning = alert(&v, None);
        warning.period_from = Some(datetime!(2026-10-24 22:00 UTC));
        warning.period_to = Some(datetime!(2026-10-25 23:00 UTC));
        let ce = warning.event("tenant").unwrap();
        assert_eq!(ce.data["period_from"], "2026-10-25");
        assert_eq!(ce.data["period_to"], "2026-10-25");
    }

    #[test]
    fn a_clean_batch_with_a_clean_score_raises_nothing() {
        let v = validation(0, 0);
        assert!(!alert(&v, Some(serde_json::json!({ "has_warnings": false }))).is_warning());
        assert!(!alert(&v, None).is_warning());
    }

    /// The defect this module exists to close: `NON_BILLABLE` fires on a batch
    /// whose statistical profile is unremarkable, so the grade says nothing.
    #[test]
    fn a_validation_finding_alone_raises_the_warning() {
        let v = validation(1, 1);
        assert!(
            alert(&v, Some(serde_json::json!({ "has_warnings": false }))).is_warning(),
            "a non-billable interval must raise the warning even when the Hampel \
             scorer sees nothing unusual"
        );
    }

    #[test]
    fn a_hampel_finding_alone_still_raises_the_warning() {
        let v = validation(0, 0);
        assert!(alert(&v, Some(serde_json::json!({ "has_warnings": true }))).is_warning());
    }
}
