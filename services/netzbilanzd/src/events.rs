//! Native event records emitted by this service.

use mako_service::EventPayload;
use schemars::JsonSchema;
use serde::Serialize;

#[derive(Serialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct CorrectionOpened {
    #[schemars(extend("format" = "uuid"))]
    pub pruefmitteilung_id: String,
    /// The run that filed the refused series; a correction names it.
    #[schemars(extend("format" = "uuid"))]
    pub run_id: String,
    #[schemars(extend("format" = "uuid"))]
    pub series_id: String,
    pub mabis_zp_id: String,
    pub bilanzierungsgebiet_id: String,
    pub bilanzkreis_id: String,
    pub zeitreihentyp: String,
    #[schemars(extend("format" = "date"))]
    pub period_from: String,
    #[schemars(extend("format" = "date"))]
    pub period_to: String,
    #[schemars(extend("format" = "date-time"))]
    pub version: String,
    pub sender_mp_id: String,
    pub pid: i32,
    pub begruendung: Option<String>,
}

impl EventPayload for CorrectionOpened {
    const TYPE: &'static str = mako_events::mabis::KORREKTURBEDARF_OPENED;
}

#[derive(Serialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct SubmissionFailed {
    #[schemars(extend("format" = "uuid"))]
    pub run_id: String,
    #[schemars(extend("format" = "date"))]
    pub period_from: String,
    #[schemars(extend("format" = "date"))]
    pub period_to: String,
    pub abrechnungslauf: String,
    pub phase: String,
    pub attempt_count: i32,
    pub error: String,
}

impl EventPayload for SubmissionFailed {
    const TYPE: &'static str = mako_events::mabis::SUBMISSION_FAILED;
}

#[derive(Serialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct CostSheetComputed {
    #[schemars(extend("format" = "uuid"))]
    pub record_id: String,
    pub activation_id: String,
    pub tr_id: String,
    pub malo_id: String,
    pub period_year: i16,
    pub period_month: i16,
    pub dispatch_kwh: String,
    pub einsatzkosten_eur: String,
    pub dispatch_source: String,
    pub coverage_pct: Option<String>,
}

impl EventPayload for CostSheetComputed {
    const TYPE: &'static str = mako_events::netzbilanz::KOSTENBLATT_COMPUTED;
}

#[derive(Serialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
#[serde(untagged)]
pub(crate) enum Drafted<'a> {
    Original {
        #[schemars(extend("format" = "uuid"))]
        draft_id: String,
        tenant: &'a str,
        malo_id: &'a str,
        rechnungsnummer: &'a str,
        pid: u32,
        check_outcome: &'a str,
        brutto_eur: String,
        zu_zahlen_eur: String,
    },
    Adjustment {
        #[schemars(extend("format" = "uuid"))]
        draft_id: String,
        tenant: &'a str,
        rechnungsart: Adjustment,
        #[schemars(extend("format" = "uuid"))]
        original_draft_id: String,
        rechnungsnummer: &'a str,
    },
}

#[derive(Serialize, JsonSchema)]
pub(crate) enum Adjustment {
    #[serde(rename = "STORNORECHNUNG")]
    Cancellation,
    #[serde(rename = "KORREKTURRECHNUNG")]
    Correction,
}

#[derive(Serialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct OverdueDraft {
    #[schemars(extend("format" = "uuid"))]
    pub draft_id: String,
    pub malo_id: String,
    pub rechnungsnummer: String,
    pub check_outcome: String,
    #[schemars(extend("format" = "date"))]
    pub due_date: String,
    pub zu_zahlen_eur: String,
}

#[derive(Serialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct Dispatched<'a> {
    #[schemars(extend("format" = "uuid"))]
    pub draft_id: String,
    pub tenant: &'a str,
    pub dispatch_ref: &'a str,
    pub rechnungsnummer: &'a str,
}

#[derive(Serialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct Paid<'a> {
    #[schemars(extend("format" = "uuid"))]
    pub draft_id: String,
    pub tenant: &'a str,
    pub remadv_ref: &'a str,
}

#[derive(Serialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct Disputed<'a> {
    #[schemars(extend("format" = "uuid"))]
    pub draft_id: String,
    pub tenant: &'a str,
    pub erc_code: &'a str,
    pub reason: &'a str,
}

#[derive(Serialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct DispatchOverdue<'a> {
    pub tenant: &'a str,
    pub stale_hours: i64,
    pub undispatched_count: usize,
    pub drafts: Vec<OverdueDraft>,
    pub action: &'a str,
}

#[derive(Serialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct CostSheetDeadline<'a> {
    pub tenant: &'a str,
    pub period_year: i32,
    pub period_month: u8,
    pub pending_count: usize,
    pub days_until_deadline: u8,
    #[schemars(extend("format" = "date"))]
    pub deadline: String,
    pub action: String,
}

impl EventPayload for Drafted<'_> {
    const TYPE: &'static str = mako_events::netzbilanz::INVOIC_DRAFTED;
}

impl EventPayload for Dispatched<'_> {
    const TYPE: &'static str = mako_events::netzbilanz::INVOIC_DISPATCHED;
}

impl EventPayload for Paid<'_> {
    const TYPE: &'static str = mako_events::netzbilanz::INVOIC_PAID;
}

impl EventPayload for Disputed<'_> {
    const TYPE: &'static str = mako_events::netzbilanz::INVOIC_DISPUTED;
}

impl EventPayload for DispatchOverdue<'_> {
    const TYPE: &'static str = mako_events::netzbilanz::INVOIC_DISPATCH_OVERDUE;
}

impl EventPayload for CostSheetDeadline<'_> {
    const TYPE: &'static str = mako_events::netzbilanz::KOSTENBLATT_DEADLINE_APPROACHING;
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn the_committed_event_schemas_are_current() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("events");
        let schemas = [
            mako_service::cloudevent::event_schema::<Drafted>(),
            mako_service::cloudevent::event_schema::<Dispatched>(),
            mako_service::cloudevent::event_schema::<Paid>(),
            mako_service::cloudevent::event_schema::<Disputed>(),
            mako_service::cloudevent::event_schema::<DispatchOverdue>(),
            mako_service::cloudevent::event_schema::<CostSheetDeadline>(),
            mako_service::cloudevent::event_schema::<CorrectionOpened>(),
            mako_service::cloudevent::event_schema::<SubmissionFailed>(),
            mako_service::cloudevent::event_schema::<CostSheetComputed>(),
        ];
        mako_service::cloudevent::compare_event_schemas(&dir, &schemas).unwrap();
    }
}
