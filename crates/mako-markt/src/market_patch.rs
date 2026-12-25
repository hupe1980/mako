//! Attributes a GPKE or `GeLi Gas` Stammdatenänderung transfers to marktd.

/// The market-data patch carried by the engine and its resulting registry publication.
#[derive(serde::Deserialize, serde::Serialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct MarketPatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    netzebene: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    bilanzierungsgebiet: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    gasqualitaet: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    energierichtung: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    bilanzierungsmethode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    regelzone: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    fallgruppe: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    abwicklungsmodell: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    nutzung: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    verbrauchsart: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    zugeordneter_msb: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    fernsteuerbar: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    steuerkanal: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ist_fernschaltbar: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    konfigurationsprodukte: Option<Vec<ConfigurationProduct>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    lokationsbuendel: Option<crate::lokationsbuendel::BuendelAenderung>,
}

#[derive(serde::Deserialize, serde::Serialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
struct ConfigurationProduct {
    #[serde(rename = "_typ")]
    kind: ProductKind,
    #[serde(rename = "_version", skip_serializing_if = "Option::is_none")]
    version: Option<String>,
    produktcode: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    marktpartner: Option<ProductPartner>,
    #[serde(skip_serializing_if = "Option::is_none")]
    leistungskurvendefinition: Option<String>,
}

#[derive(serde::Deserialize, serde::Serialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
enum ProductKind {
    #[serde(rename = "KONFIGURATIONSPRODUKT")]
    ConfigurationProduct,
}

#[derive(serde::Deserialize, serde::Serialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
struct ProductPartner {
    #[serde(rename = "_typ")]
    kind: PartnerKind,
    #[serde(rename = "_version", skip_serializing_if = "Option::is_none")]
    version: Option<String>,
    rollencodenummer: String,
}

#[derive(serde::Deserialize, serde::Serialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
enum PartnerKind {
    #[serde(rename = "MARKTTEILNEHMER")]
    MarketPartner,
}
