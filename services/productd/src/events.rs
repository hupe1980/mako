//! Native event records emitted by this service.

use mako_service::EventPayload;
use schemars::JsonSchema;
use serde::Serialize;

#[derive(Serialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct ProductUpdated {
    pub lf_mp_id: String,
    pub product_code: String,
    pub category: String,
    pub product_status: String,
}

impl EventPayload for ProductUpdated {
    const TYPE: &'static str = mako_events::tarif::PRODUCT_UPDATED;
}

#[derive(serde::Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct StoredPosition {
    #[serde(flatten)]
    pub input: crate::pg::AngebotPositionInput,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub product_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub jahreskosten_netto_eur: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub jahreskosten_brutto_eur: Option<String>,
}

#[derive(serde::Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct StoredVariant {
    #[serde(flatten)]
    pub input: crate::pg::AngebotVariante,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub jahreskosten_netto_eur: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub jahreskosten_brutto_eur: Option<String>,
}

pub(crate) fn stored_variants(value: &serde_json::Value) -> serde_json::Result<Vec<StoredVariant>> {
    serde_json::from_value::<Option<Vec<StoredVariant>>>(value.clone())
        .map(Option::unwrap_or_default)
}

#[derive(Serialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct OfferAccepted<'a> {
    #[schemars(extend("format" = "uuid"))]
    pub angebot_id: String,
    pub angebotsnummer: &'a str,
    #[schemars(extend("format" = "uuid"))]
    pub customer_id: Option<String>,
    pub interessent_name: Option<&'a str>,
    pub lf_mp_id: &'a str,
    #[schemars(extend("format" = "date"))]
    pub lieferbeginn: Option<String>,
    pub laufzeit_monate: i16,
    pub gewaehlte_variante: Option<i16>,
    pub bo4e: mako_markt::bo4e::Bo4e<rubo4e::current::Angebot>,
    pub positionen: Vec<StoredPosition>,
    pub varianten: Vec<StoredVariant>,
    #[schemars(with = "Option<String>")]
    pub jahreskosten_netto_eur: Option<rust_decimal::Decimal>,
    #[schemars(with = "Option<String>")]
    pub jahreskosten_brutto_eur: Option<rust_decimal::Decimal>,
}

impl EventPayload for OfferAccepted<'_> {
    const TYPE: &'static str = mako_events::tarif::ANGEBOT_ANGENOMMEN;
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stored_quotation_lines_preserve_the_price_on_acceptance() {
        let line = serde_json::json!({
            "product_code":"HOME", "sparte":"STROM", "jahresverbrauch_kwh":"2000",
            "product_name":"Home", "jahreskosten_netto_eur":"800.00", "jahreskosten_brutto_eur":"952.00"
        });
        let position: StoredPosition = serde_json::from_value(line.clone()).unwrap();
        let data = serde_json::to_value(position).unwrap();
        for field in [
            "product_name",
            "jahreskosten_netto_eur",
            "jahreskosten_brutto_eur",
        ] {
            assert_eq!(data[field], line[field]);
        }
        assert!(
            stored_variants(&serde_json::Value::Null)
                .unwrap()
                .is_empty()
        );
        let mut variant = serde_json::json!({"label":"Fixed", "laufzeit_monate":12, "jahreskosten_netto_eur":"800.00"});
        let decoded: StoredVariant = serde_json::from_value(variant.clone()).unwrap();
        assert_eq!(
            serde_json::to_value(decoded).unwrap()["jahreskosten_netto_eur"],
            "800.00"
        );
        variant["unknown"] = true.into();
        assert!(serde_json::from_value::<StoredVariant>(variant).is_err());
    }

    #[test]
    fn the_committed_event_schemas_are_current() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("events");
        let schemas = [
            mako_service::cloudevent::event_schema::<ProductUpdated>(),
            mako_service::cloudevent::event_schema::<OfferAccepted>(),
        ];
        mako_service::cloudevent::compare_event_schemas(&dir, &schemas).unwrap();
    }
}
