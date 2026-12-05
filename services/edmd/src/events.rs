//! Native event records emitted by this service.

use mako_service::EventPayload;
use schemars::JsonSchema;
use serde::Serialize;

#[derive(Serialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct ConfirmationOverdue {
    pub tenant: String,
    pub newly_overdue: u64,
    pub deadline_weeks: i64,
    pub rechtsgrundlage: String,
    pub hinweis: String,
}

impl EventPayload for ConfirmationOverdue {
    const TYPE: &'static str = mako_events::messwert::READING_CONFIRMATION_OVERDUE;
}

#[derive(Serialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct DeliveryOverdue {
    pub malo_id: String,
    pub state: String,
    pub last_interval_end: Option<String>,
    pub hours_silent: i64,
    pub coverage_pct: f64,
    pub interval_count: i64,
    pub window_from: String,
    pub legal_basis: String,
    pub recommended_action: String,
}

impl EventPayload for DeliveryOverdue {
    const TYPE: &'static str = mako_events::messwert::READING_DELIVERY_OVERDUE;
}

#[derive(Serialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct DeliveryResumed {
    pub malo_id: String,
    pub was_state: String,
    pub overdue_since: String,
    pub resumed_at: String,
}

impl EventPayload for DeliveryResumed {
    const TYPE: &'static str = mako_events::messwert::READING_DELIVERY_RESUMED;
}

#[derive(Serialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct EsaDeliveryOverdue {
    pub malo_id: String,
    pub obis_code: String,
    pub bestellung_ref: String,
    pub last_interval_end: Option<String>,
    pub hours_silent: i64,
    pub interval_count: i64,
    pub window_from: String,
    pub legal_basis: String,
    pub recommended_action: String,
}

impl EventPayload for EsaDeliveryOverdue {
    const TYPE: &'static str = mako_events::messwert::ESA_TYP2_DELIVERY_OVERDUE;
}

#[derive(Serialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct EsaDeliveryResumed {
    pub malo_id: String,
    pub obis_code: String,
    pub bestellung_ref: String,
    pub was_state: String,
    pub overdue_since: String,
    pub resumed_at: String,
}

impl EventPayload for EsaDeliveryResumed {
    const TYPE: &'static str = mako_events::messwert::ESA_TYP2_DELIVERY_RESUMED;
}

#[derive(Serialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct ClsIssue {
    pub malo_id: String,
    pub device_id: String,
    pub issue_type: String,
    pub severity: String,
    pub cert_serial: Option<String>,
    pub cert_type: Option<String>,
    pub days_to_expiry: Option<i32>,
    pub channel_id: Option<String>,
    pub description: String,
}

impl EventPayload for ClsIssue {
    const TYPE: &'static str = mako_events::messwert::CLS_COMPLIANCE_ISSUE;
}

#[derive(Serialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct ClsResolved {
    pub malo_id: String,
    pub device_id: String,
    pub issue_type: String,
    pub cert_serial: String,
    pub channel_id: String,
    pub resolved_at: String,
}

impl EventPayload for ClsResolved {
    const TYPE: &'static str = mako_events::messwert::CLS_COMPLIANCE_RESOLVED;
}

#[derive(Serialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct CertExpiry {
    pub malo_id: String,
    pub device_id: String,
    pub msb_mp_id: String,
    pub cert_serial: String,
    pub cert_type: String,
    #[schemars(extend("format" = "date"))]
    pub valid_to: String,
    pub days_to_expiry: i32,
    pub threshold_days: i32,
    pub severity: String,
}

impl EventPayload for CertExpiry {
    const TYPE: &'static str = mako_events::messwert::SMGW_CERT_EXPIRY_WARNING;
}

#[derive(Serialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct ReadingStored {
    pub malo_id: String,
    pub session_id: String,
    pub sparte: String,
    pub obis_code: Option<String>,
    #[schemars(extend("format" = "date"))]
    pub period_from: String,
    #[schemars(extend("format" = "date"))]
    pub period_to: String,
    pub intervals_stored: usize,
    pub source: String,
}

impl EventPayload for ReadingStored {
    const TYPE: &'static str = mako_events::messwert::READING_DIRECT_STORED;
}
