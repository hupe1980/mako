//! Native event records emitted by this service.

use mako_service::EventPayload;
use schemars::JsonSchema;
use serde::Serialize;

#[derive(Serialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct SupportExpiring {
    pub tr_id: String,
    pub malo_id: String,
    #[schemars(extend("format" = "date"))]
    pub foerderendedatum: String,
    pub days_remaining: i64,
}

impl EventPayload for SupportExpiring {
    const TYPE: &'static str = mako_events::eeg::ANLAGE_FOERDERUNG_AUSLAUFEND;
}

#[derive(Serialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct BatchDue {
    pub billing_year: i16,
    pub billing_month: i16,
    pub unsettled_plants: usize,
}

impl EventPayload for BatchDue {
    const TYPE: &'static str = mako_events::eeg::SETTLEMENT_BATCH_DUE;
}

#[derive(Serialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct PlantRegistered {
    pub tr_id: String,
    pub mastr_nummer: String,
    #[schemars(extend("format" = "date"))]
    pub mastr_datum: String,
}

impl EventPayload for PlantRegistered {
    const TYPE: &'static str = mako_events::eeg::ANLAGE_MASTR_REGISTRIERT;
}

#[derive(Serialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct SaleModelChanged {
    pub tr_id: String,
    pub new_model: String,
    #[schemars(extend("format" = "date"))]
    pub effective_date: String,
    pub legal_basis: String,
    pub frist: String,
}

impl EventPayload for SaleModelChanged {
    const TYPE: &'static str = mako_events::eeg::VERAEUSSERUNGSFORM_GEWECHSELT;
}

#[derive(Serialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct FeedInSettlement<'a> {
    #[schemars(with = "String", extend("format" = "uuid"))]
    pub receipt_id: uuid::Uuid,
    pub ketten_folge: i64,
    #[schemars(with = "Option<String>", extend("format" = "uuid"))]
    pub korrektur_von: Option<uuid::Uuid>,
    pub tr_id: &'a str,
    pub malo_id: &'a str,
    pub billing_year: i16,
    pub billing_month: i16,
    pub settlement_model: &'a str,
    #[schemars(with = "Option<String>", extend("format" = "decimal"))]
    pub einspeisemenge_kwh: Option<rust_decimal::Decimal>,
    #[schemars(with = "String", extend("format" = "decimal"))]
    pub settlement_eur: rust_decimal::Decimal,
    pub status: &'a str,
    pub gutschrift_nummer: Option<&'a str>,
    #[schemars(with = "Option<String>", extend("format" = "decimal"))]
    pub gutschrift_steuer_eur: Option<rust_decimal::Decimal>,
    #[schemars(with = "Option<String>", extend("format" = "decimal"))]
    pub gutschrift_brutto_eur: Option<rust_decimal::Decimal>,
    pub bank_iban: Option<&'a str>,
    pub bank_bic: Option<&'a str>,
    pub zahlungsempfaenger: Option<&'a str>,
    pub zahlungsempfaenger_anschrift: Option<&'a crate::pg_einspeiser::Anschrift>,
    #[schemars(with = "Option<String>", extend("format" = "decimal"))]
    pub pflichtzahlung_kumuliert_eur: Option<rust_decimal::Decimal>,
    pub sect52: Option<crate::sect52::Sect52Monat>,
}

#[derive(Serialize, JsonSchema)]
#[serde(transparent)]
pub(crate) struct FeedInTariff<'a>(pub FeedInSettlement<'a>);

impl EventPayload for FeedInTariff<'_> {
    const TYPE: &'static str = mako_events::eeg::VERGUETUNG_BERECHNET;
}

#[derive(Serialize, JsonSchema)]
#[serde(transparent)]
pub(crate) struct MarketPremium<'a>(pub FeedInSettlement<'a>);

impl EventPayload for MarketPremium<'_> {
    const TYPE: &'static str = mako_events::eeg::MARKTPRAEMIE_BERECHNET;
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn the_committed_event_schemas_are_current() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("events");
        let schemas = [
            mako_service::cloudevent::event_schema::<FeedInTariff>(),
            mako_service::cloudevent::event_schema::<MarketPremium>(),
            mako_service::cloudevent::event_schema::<SupportExpiring>(),
            mako_service::cloudevent::event_schema::<BatchDue>(),
            mako_service::cloudevent::event_schema::<PlantRegistered>(),
            mako_service::cloudevent::event_schema::<SaleModelChanged>(),
        ];
        mako_service::cloudevent::compare_event_schemas(&dir, &schemas).unwrap();
    }
}
