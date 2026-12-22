//! Native event records emitted by this service.

use mako_service::EventPayload;
use schemars::JsonSchema;
use serde::Serialize;

#[derive(Serialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct DunningIssued {
    pub malo_id: String,
    pub lf_mp_id: String,
    pub mahnstufe: i16,
    pub amount_due_ct: i64,
    pub amount_eur: String,
    #[schemars(extend("format" = "date"))]
    pub due_date: String,
    #[schemars(extend("format" = "uuid"))]
    pub case_id: String,
}

impl EventPayload for DunningIssued {
    const TYPE: &'static str = mako_events::accounting::MAHNUNG_ISSUED;
}

#[derive(Serialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct InterestCharged {
    pub malo_id: String,
    pub lf_mp_id: String,
    pub principal_ct: i64,
    pub interest_ct: i64,
    pub interest_eur: String,
    pub rate_pct: String,
    #[schemars(extend("format" = "date"))]
    pub period_from: String,
    #[schemars(extend("format" = "date"))]
    pub period_to: String,
    pub rechtsgrundlage: String,
    pub invoice_reference: Option<String>,
}

impl EventPayload for InterestCharged {
    const TYPE: &'static str = mako_events::accounting::INTEREST_CHARGED;
}

#[derive(Serialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct AgreementBreached {
    pub malo_id: String,
    pub lf_mp_id: String,
    #[schemars(extend("format" = "uuid"))]
    pub lock_id: String,
    pub rechtsgrundlage: String,
    pub folge: String,
}

impl EventPayload for AgreementBreached {
    const TYPE: &'static str = mako_events::accounting::ABWENDUNG_GEBROCHEN;
}

#[derive(Serialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct RefundDue {
    pub malo_id: String,
    pub year: i32,
    pub refund_ct: i64,
    pub document_path: String,
}

impl EventPayload for RefundDue {
    const TYPE: &'static str = mako_events::accounting::ERSTATTUNG_FAELLIG;
}

#[derive(Serialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct YearClosed {
    pub malo_id: String,
    pub lf_mp_id: String,
    pub year: i32,
    pub action: String,
    pub settlement_ct: i64,
    pub settlement_eur: String,
    pub rechnung_sum_ct: i64,
    pub abschlag_net_ct: i64,
    pub zahlung_net_ct: i64,
    pub verzugsschaden_ct: i64,
    pub sonstige_ct: i64,
    pub new_monthly_abschlag_ct: i64,
    pub refund_issued: bool,
}

impl EventPayload for YearClosed {
    const TYPE: &'static str = mako_events::accounting::JAHRESABSCHLUSS_ABGESCHLOSSEN;
}

#[derive(Serialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct PayeeVerificationMismatch {
    #[schemars(extend("format" = "uuid"))]
    pub payout_id: String,
    pub malo_id: String,
    pub end_to_end_ref: String,
    pub amount_ct: i64,
    pub vop_outcome: Option<String>,
    pub vop_name: Option<String>,
    pub reason_code: Option<String>,
}

impl EventPayload for PayeeVerificationMismatch {
    const TYPE: &'static str = mako_events::accounting::PAYEE_VERIFICATION_MISMATCH;
}

#[derive(Serialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct CollectionRejected {
    pub malo_id: String,
    pub lf_mp_id: Option<String>,
    pub mandate_id: Option<String>,
    pub mandatsref: String,
    pub end_to_end_id: String,
    pub payment_info_id: String,
    pub amount_ct: i64,
    #[schemars(extend("format" = "date"))]
    pub collection_date: String,
    pub reason_code: Option<String>,
    pub additional_info: Option<String>,
}

impl EventPayload for CollectionRejected {
    const TYPE: &'static str = mako_events::accounting::SEPA_COLLECTION_REJECTED;
}

#[derive(Serialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct ReversalIssued {
    #[schemars(extend("format" = "uuid"))]
    pub reversal_id: String,
    pub malo_id: String,
    pub lf_mp_id: Option<String>,
    pub mandatsref: String,
    pub original_msg_id: String,
    pub original_end_to_end_id: String,
    pub original_amount_ct: i64,
    pub reversed_amount_ct: i64,
    pub reason_code: String,
    pub ledger_id: Option<String>,
}

impl EventPayload for ReversalIssued {
    const TYPE: &'static str = mako_events::accounting::SEPA_REVERSAL_ISSUED;
}

#[derive(Serialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct RecallRequested {
    #[schemars(extend("format" = "uuid"))]
    pub recall_id: String,
    #[schemars(extend("format" = "uuid"))]
    pub run_id: String,
    pub assignment_id: String,
    pub original_msg_id: String,
    pub scope: String,
    pub reason_code: String,
    pub entry_count: usize,
    pub total_ct: Option<i64>,
    pub end_to_end_ids: Option<Vec<String>>,
}

impl EventPayload for RecallRequested {
    const TYPE: &'static str = mako_events::accounting::SEPA_RECALL_REQUESTED;
}

#[derive(Serialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct RecallResolved {
    #[schemars(extend("format" = "uuid"))]
    pub recall_id: String,
    #[schemars(extend("format" = "uuid"))]
    pub run_id: String,
    pub assignment_id: String,
    pub status: String,
    pub outcome: Option<String>,
    pub collections_closed: u64,
}

impl EventPayload for RecallResolved {
    const TYPE: &'static str = mako_events::accounting::SEPA_RECALL_RESOLVED;
}

#[derive(Serialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct AdvancePosted {
    pub malo_id: String,
    pub lf_mp_id: String,
    pub amount_ct: i64,
    pub amount_eur: String,
    pub ust_satz: String,
    #[schemars(extend("format" = "date"))]
    pub faellig_am: String,
    pub period_month: String,
    pub reference: String,
}

impl EventPayload for AdvancePosted {
    const TYPE: &'static str = mako_events::accounting::ABSCHLAG_POSTED;
}

#[derive(Serialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct CollectionDue<'a> {
    #[schemars(extend("format" = "date"))]
    pub due_date: String,
    pub groups: &'a [crate::sepa::Pain008GroupInfo],
    pub account_count: usize,
    pub total_ct: i64,
    pub document_path: String,
}

impl EventPayload for CollectionDue<'_> {
    const TYPE: &'static str = mako_events::accounting::PAYMENT_DUE;
}

#[derive(Serialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct ExpectedCosts {
    pub unterbrechung: i64,
    pub wiederherstellung: i64,
}

#[derive(Serialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct ContactMethod {
    pub form: String,
    pub kontakt: String,
}

#[derive(Serialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct SuspensionWarning {
    #[schemars(extend("format" = "uuid"))]
    pub case_id: String,
    #[schemars(extend("format" = "uuid"))]
    pub notice_id: String,
    pub malo_id: String,
    pub lf_mp_id: String,
    pub amount_due_ct: i64,
    pub rechtsgrundlage: String,
    pub ankuendigung_frist_wochen: u8,
    pub mitteilung_unverhaeltnismaessigkeit: ContactMethod,
    pub grund: String,
    pub voraussichtliche_kosten_ct: ExpectedCosts,
    pub vermeidungsmoeglichkeiten: Vec<String>,
    pub abwendungsvereinbarung_verlangbar: bool,
}

impl EventPayload for SuspensionWarning {
    const TYPE: &'static str = mako_events::accounting::SPERRANDROHUNG;
}

#[derive(Serialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct SuspensionAnnounced {
    #[schemars(extend("format" = "uuid"))]
    pub case_id: String,
    #[schemars(extend("format" = "uuid"))]
    pub notice_id: String,
    pub malo_id: String,
    pub lf_mp_id: String,
    pub amount_due_ct: i64,
    pub rechtsgrundlage: String,
    #[schemars(extend("format" = "date"))]
    pub geplantes_sperrdatum: String,
    pub zustellung: String,
    pub grund: String,
    pub voraussichtliche_kosten_ct: ExpectedCosts,
    /// § 41g Abs. 1 S. 2 EnWG: the letter carries the offer of an
    /// Abwendungsvereinbarung on these terms.
    pub abwendungsvereinbarung: InstallmentTerms,
}

impl EventPayload for SuspensionAnnounced {
    const TYPE: &'static str = mako_events::accounting::SPERRANKUENDIGUNG;
}

#[derive(Serialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct SuspensionOrdered {
    pub malo_id: String,
    pub lf_mp_id: String,
    pub amount_due_ct: i64,
    pub amount_eur: String,
    pub rechtsgrundlage: String,
    pub pid: u32,
    #[schemars(extend("format" = "uuid"))]
    pub process_id: String,
}

impl EventPayload for SuspensionOrdered {
    const TYPE: &'static str = mako_events::accounting::SPERRAUFTRAG;
}

#[derive(Serialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct RestorationOrdered {
    pub malo_id: String,
    pub lf_mp_id: String,
    pub rechtsgrundlage: String,
    pub pid: u32,
    #[schemars(extend("format" = "uuid"))]
    pub process_id: String,
}

impl EventPayload for RestorationOrdered {
    const TYPE: &'static str = mako_events::accounting::ENTSPERRAUFTRAG;
}

#[derive(Serialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct InstallmentTerms {
    pub zinsfrei: bool,
    pub min_laufzeit_monate: u8,
    pub max_laufzeit_monate: u8,
    pub weiterversorgung: bool,
}

impl InstallmentTerms {
    /// § 41g Abs. 1 S. 7–9 EnWG: 6–18 months in general, 12–24 above 300 EUR.
    pub(crate) const fn for_arrears(amount_due_ct: i64) -> Self {
        let (min, max) = if amount_due_ct > 30_000 {
            (12, 24)
        } else {
            (6, 18)
        };
        Self {
            zinsfrei: true,
            min_laufzeit_monate: min,
            max_laufzeit_monate: max,
            weiterversorgung: true,
        }
    }
}

#[derive(Serialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct AgreementOffered {
    pub malo_id: String,
    pub lf_mp_id: String,
    #[schemars(extend("format" = "uuid"))]
    pub case_id: String,
    pub amount_due_ct: i64,
    pub rechtsgrundlage: String,
    pub ratenzahlung: InstallmentTerms,
}

impl EventPayload for AgreementOffered {
    const TYPE: &'static str = mako_events::accounting::ABWENDUNG_ANGEBOTEN;
}

#[derive(Serialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct PayoutRejected {
    #[schemars(extend("format" = "uuid"))]
    pub payout_id: String,
    pub malo_id: String,
    pub end_to_end_ref: String,
    pub amount_ct: i64,
    pub payment_type: String,
    pub pain002_status: String,
    pub pain002_reason: Option<String>,
    pub additional_info: Option<String>,
}

impl EventPayload for PayoutRejected {
    const TYPE: &'static str = mako_events::accounting::EEG_PAYOUT_REJECTED;
}

#[derive(Serialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct BankBooking {
    pub malo_id: String,
    pub lf_mp_id: String,
    pub amount_ct: i64,
    pub amount_eur: String,
    pub is_return: bool,
    pub reference: String,
    pub bank_txn_id: String,
    #[schemars(extend("format" = "date"))]
    pub booking_date: String,
    #[schemars(extend("format" = "uuid"))]
    pub ledger_id: String,
    pub matched_by: String,
    pub return_reason: Option<String>,
    pub payment_info_id: Option<String>,
    pub end_to_end_id: Option<String>,
}

#[derive(Serialize, JsonSchema)]
#[serde(transparent)]
struct BankReturn(BankBooking);

impl EventPayload for BankReturn {
    const TYPE: &'static str = mako_events::accounting::BANKRUECKLAST;
}

#[derive(Serialize, JsonSchema)]
#[serde(transparent)]
struct PaymentImported(BankBooking);

impl EventPayload for PaymentImported {
    const TYPE: &'static str = mako_events::accounting::PAYMENT_IMPORTED;
}

impl BankBooking {
    pub(crate) fn into_event(self, tenant: &str) -> serde_json::Result<mako_service::CloudEvent> {
        let source = mako_service::source("accountingd", tenant);
        let subject = self.malo_id.clone();
        if self.is_return {
            mako_service::CloudEvent::typed(source, subject, &BankReturn(self))
        } else {
            mako_service::CloudEvent::typed(source, subject, &PaymentImported(self))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn the_committed_event_schemas_are_current() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("events");
        let schemas = [
            mako_service::cloudevent::event_schema::<AdvancePosted>(),
            mako_service::cloudevent::event_schema::<CollectionDue>(),
            mako_service::cloudevent::event_schema::<SuspensionWarning>(),
            mako_service::cloudevent::event_schema::<SuspensionAnnounced>(),
            mako_service::cloudevent::event_schema::<SuspensionOrdered>(),
            mako_service::cloudevent::event_schema::<RestorationOrdered>(),
            mako_service::cloudevent::event_schema::<AgreementOffered>(),
            mako_service::cloudevent::event_schema::<PayoutRejected>(),
            mako_service::cloudevent::event_schema::<BankReturn>(),
            mako_service::cloudevent::event_schema::<PaymentImported>(),
            mako_service::cloudevent::event_schema::<DunningIssued>(),
            mako_service::cloudevent::event_schema::<InterestCharged>(),
            mako_service::cloudevent::event_schema::<AgreementBreached>(),
            mako_service::cloudevent::event_schema::<RefundDue>(),
            mako_service::cloudevent::event_schema::<YearClosed>(),
            mako_service::cloudevent::event_schema::<PayeeVerificationMismatch>(),
            mako_service::cloudevent::event_schema::<CollectionRejected>(),
            mako_service::cloudevent::event_schema::<ReversalIssued>(),
            mako_service::cloudevent::event_schema::<RecallRequested>(),
            mako_service::cloudevent::event_schema::<RecallResolved>(),
        ];
        mako_service::cloudevent::compare_event_schemas(&dir, &schemas).unwrap();
    }
}
