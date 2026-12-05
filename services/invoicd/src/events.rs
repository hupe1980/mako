//! Native event records emitted by this service.

use mako_service::EventPayload;
use schemars::JsonSchema;
use serde::Serialize;

#[derive(Serialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct PaymentOverdue {
    #[schemars(extend("format" = "uuid"))]
    pub receipt_id: String,
    #[schemars(extend("format" = "uuid"))]
    pub process_id: String,
    pub pid: i16,
    pub sender_mp_id: String,
    #[schemars(extend("format" = "date-time"))]
    pub pay_by: String,
    pub tenant: String,
}

impl EventPayload for PaymentOverdue {
    const TYPE: &'static str = mako_events::invoic::PAYMENT_OVERDUE;
}

#[derive(Serialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
struct Receipt<'a> {
    #[schemars(extend("format" = "uuid"))]
    process_id: String,
    pid: u32,
    sender_mp_id: &'a str,
    outcome: &'a str,
    #[schemars(extend("format" = "date"))]
    pay_by: Option<String>,
    findings_count: usize,
    dispatched: bool,
}

#[derive(Serialize, JsonSchema)]
#[serde(transparent)]
struct ReceiptSettled<'a>(Receipt<'a>);

impl EventPayload for ReceiptSettled<'_> {
    const TYPE: &'static str = mako_events::invoic::RECEIPT_SETTLED;
}

#[derive(Serialize, JsonSchema)]
#[serde(transparent)]
struct ReceiptDisputed<'a>(Receipt<'a>);

impl EventPayload for ReceiptDisputed<'_> {
    const TYPE: &'static str = mako_events::invoic::RECEIPT_DISPUTED;
}

pub(crate) fn receipt_event(
    tenant: &str,
    ctx: &crate::handler::PaymentEventCtx<'_>,
) -> Result<mako_service::CloudEvent, serde_json::Error> {
    let source = mako_service::source("invoicd", tenant);
    let subject = ctx.process_id.to_string();
    let data = Receipt {
        process_id: subject.clone(),
        pid: ctx.pid,
        sender_mp_id: ctx.sender_mp_id,
        outcome: ctx.outcome,
        pay_by: ctx.pay_by.map(|date| date.to_string()),
        findings_count: ctx.findings_count,
        dispatched: ctx.dispatched,
    };
    if ctx.outcome == "Dispute" {
        mako_service::CloudEvent::typed(source, subject, &ReceiptDisputed(data))
    } else {
        mako_service::CloudEvent::typed(source, subject, &ReceiptSettled(data))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn the_committed_event_schemas_are_current() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("events");
        let schemas = [
            mako_service::cloudevent::event_schema::<PaymentOverdue>(),
            mako_service::cloudevent::event_schema::<ReceiptSettled>(),
            mako_service::cloudevent::event_schema::<ReceiptDisputed>(),
        ];
        mako_service::cloudevent::compare_event_schemas(&dir, &schemas).unwrap();
    }
}
