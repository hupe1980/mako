//! Native event records emitted by this service.

use mako_service::EventPayload;
use schemars::JsonSchema;
use serde::Serialize;

#[derive(Serialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct XrechnungReady {
    #[schemars(extend("format" = "uuid"))]
    pub billing_record_id: String,
    pub malo_id: String,
    pub lf_mp_id: String,
    pub portal: String,
    pub reference: Option<String>,
    pub xrechnung_xml: String,
    pub standard: String,
    pub regulatory: String,
}

impl EventPayload for XrechnungReady {
    const TYPE: &'static str = mako_events::billing::XRECHNUNG_B2G_READY;
}

#[derive(Serialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct MonthlyBillingInfo {
    pub malo_id: String,
    pub lf_mp_id: String,
    #[schemars(extend("format" = "date"))]
    pub period_from: String,
    #[schemars(extend("format" = "date"))]
    pub period_to: String,
    pub brutto_eur: String,
    pub netto_eur: String,
    pub rechtsgrundlage: String,
    pub hinweis: String,
}

impl EventPayload for MonthlyBillingInfo {
    const TYPE: &'static str = mako_events::billing::ABRECHNUNGSINFORMATION_MONATLICH;
}

pub(crate) type InvoiceDocument = mako_markt::bo4e::Bo4e<rubo4e::current::Rechnung>;

#[derive(Serialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct InvoiceIssued<'a> {
    #[schemars(extend("format" = "uuid"))]
    pub record_id: String,
    pub malo_id: &'a str,
    pub lf_mp_id: &'a str,
    pub is_correction: bool,
    pub schlussrechnung: bool,
    pub rechnung: InvoiceDocument,
}

impl EventPayload for InvoiceIssued<'_> {
    const TYPE: &'static str = mako_events::billing::RECHNUNG_ERSTELLT;
}

#[derive(Serialize, JsonSchema)]
#[serde(tag = "trigger", rename_all = "lowercase", deny_unknown_fields)]
pub(crate) enum VppSettlement<'a> {
    Manual {
        #[schemars(extend("format" = "uuid"))]
        record_id: String,
        vpp_id: &'a str,
        malo_id: &'a str,
        lf_mp_id: &'a str,
        total_flexibility_kwh: String,
        total_netto_eur: String,
        total_brutto_eur: String,
        dispatch_count: usize,
        rechnung: InvoiceDocument,
    },
    Auto {
        #[schemars(extend("format" = "uuid"))]
        record_id: String,
        vpp_id: &'a str,
        malo_id: &'a str,
        aggregator_mp_id: &'a str,
        tx_id: &'a str,
        sr_id: &'a str,
        flexibility_kwh: String,
        total_netto_eur: String,
        total_brutto_eur: String,
        rechnung: InvoiceDocument,
    },
}

impl EventPayload for VppSettlement<'_> {
    const TYPE: &'static str = mako_events::vpp::SETTLEMENT_BERECHNET;
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn the_committed_event_schemas_are_current() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("events");
        let schemas = [
            (
                mako_events::billing::CHARGE_RATED,
                serde_json::from_str(include_str!("../events/de.mako.billing.charge.rated.json"))
                    .unwrap(),
            ),
            mako_service::cloudevent::event_schema::<XrechnungReady>(),
            mako_service::cloudevent::event_schema::<MonthlyBillingInfo>(),
            mako_service::cloudevent::event_schema::<InvoiceIssued>(),
            mako_service::cloudevent::event_schema::<VppSettlement>(),
        ];
        mako_service::cloudevent::compare_event_schemas(&dir, &schemas).unwrap();
    }
}
