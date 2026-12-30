//! Native payloads of market-data changes.

#[derive(serde::Serialize, schemars::JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct MaloUpdated {
    pub version: i64,
}

impl mako_service::EventPayload for MaloUpdated {
    const TYPE: &'static str = mako_events::markt::MALO_UPDATED;
}

#[derive(serde::Serialize, schemars::JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct MeloUpdated {
    pub version: i64,
}

impl mako_service::EventPayload for MeloUpdated {
    const TYPE: &'static str = mako_events::markt::MELO_UPDATED;
}

#[derive(serde::Serialize, schemars::JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct PartnerUpdated {
    pub version: i64,
}

impl mako_service::EventPayload for PartnerUpdated {
    const TYPE: &'static str = mako_events::markt::PARTNER_UPDATED;
}

#[derive(serde::Serialize, schemars::JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct GridContractUpdated {
    pub version: i64,
    pub vertragsart: String,
    pub sparte: String,
}

impl mako_service::EventPayload for GridContractUpdated {
    const TYPE: &'static str = mako_events::markt::NB_CONTRACT_UPDATED;
}

#[derive(serde::Serialize, schemars::JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct PriceListPublished {
    pub nb_mp_id: String,
    #[schemars(extend("format" = "uuid"))]
    pub version_id: String,
    #[schemars(extend("format" = "date"))]
    pub valid_from: String,
}

impl mako_service::EventPayload for PriceListPublished {
    const TYPE: &'static str = mako_events::markt::PRICAT_PUBLISHED;
}

#[derive(serde::Serialize, schemars::JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct DeviceConfigurationChanged {
    pub geraet_id: String,
    pub zaehler_id: String,
    pub count: usize,
}

impl mako_service::EventPayload for DeviceConfigurationChanged {
    const TYPE: &'static str = mako_events::markt::GERAET_KONFIGURATION_UPDATED;
}

#[derive(serde::Serialize, schemars::JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct ResourceProductsUpdated {
    pub sr_id: String,
    pub count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deleted_produktcode: Option<String>,
}

impl mako_service::EventPayload for ResourceProductsUpdated {
    const TYPE: &'static str = mako_events::markt::SR_KONFIGURATIONSPRODUKT_UPDATED;
}

#[derive(serde::Serialize, schemars::JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct ConsentGranted {
    #[schemars(extend("format" = "uuid"))]
    pub einwilligung_id: String,
    pub esa_mp_id: String,
    pub anschlussnutzer_ref: String,
    pub location_ids: Vec<String>,
}

impl mako_service::EventPayload for ConsentGranted {
    const TYPE: &'static str = mako_events::markt::EINWILLIGUNG_ERTEILT;
}

#[derive(serde::Serialize, schemars::JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct ConsentWithdrawn {
    #[schemars(extend("format" = "uuid"))]
    pub einwilligung_id: String,
    pub esa_mp_id: String,
    pub anschlussnutzer_ref: String,
    pub location_ids: Vec<String>,
    pub grund: String,
    #[schemars(extend("format" = "date"))]
    pub valid_to: Option<String>,
}

impl mako_service::EventPayload for ConsentWithdrawn {
    const TYPE: &'static str = mako_events::markt::EINWILLIGUNG_WIDERRUFEN;
}

#[derive(serde::Serialize, schemars::JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct GridAccessUpdated {
    #[schemars(extend("format" = "uuid"))]
    pub antrag_id: String,
    pub antrag_typ: mako_markt::repository::NetzzugangAntragTyp,
    pub aktion: mako_markt::repository::NetzzugangAktion,
    pub netzanschluss_id: String,
    pub nb_mp_id: String,
    pub status: mako_markt::repository::NetzzugangStatus,
    pub platform_ref: Option<String>,
    pub version: i64,
}

impl mako_service::EventPayload for GridAccessUpdated {
    const TYPE: &'static str = mako_events::markt::NETZZUGANG_ANTRAG_UPDATED;
}

#[derive(serde::Serialize, schemars::JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct GridConnectionUpdated {
    #[schemars(extend("format" = "uuid"))]
    pub begehren_id: String,
    pub nb_mp_id: String,
    pub referenz: String,
    /// `kleine_anlage`, `solar_bis_100_kw`, `anlage` or `ohne_eeg`.
    pub klasse: String,
    #[schemars(extend("format" = "date"))]
    pub eingang_am: String,
    /// `erfasst`, the event recorded, or the answer sent.
    pub anlass: String,
}

impl mako_service::EventPayload for GridConnectionUpdated {
    const TYPE: &'static str = mako_events::markt::NETZANSCHLUSS_BEGEHREN_UPDATED;
}

#[derive(serde::Serialize, schemars::JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct GridConnectionDue {
    #[schemars(extend("format" = "uuid"))]
    pub begehren_id: String,
    pub nb_mp_id: String,
    pub referenz: String,
    pub pflicht: String,
    pub lfd_nr: i32,
    /// Where the duty is written.
    pub grundlage: String,
    #[schemars(extend("format" = "date"))]
    pub faellig_am: String,
    pub zustand: crate::netzanschluss::Zustand,
    /// What the Anschlussbegehrende may do because the answer is late.
    pub folgen: Vec<String>,
}

impl mako_service::EventPayload for GridConnectionDue {
    const TYPE: &'static str = mako_events::markt::NETZANSCHLUSS_FRIST_FAELLIG;
}

#[derive(serde::Serialize, schemars::JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct MeteringContractUpdated {
    #[schemars(extend("format" = "uuid"))]
    pub id: String,
    pub sparte: String,
    pub nb_mp_id: String,
    pub msb_mp_id: String,
    pub fassung: Option<String>,
    pub status: crate::pg::msb_rahmenvertrag::MsbRvStatus,
    pub version: i64,
    #[schemars(extend("format" = "date"))]
    pub valid_from: String,
    #[schemars(extend("format" = "date"))]
    pub valid_to: Option<String>,
    #[schemars(extend("format" = "date-time"))]
    pub signed_at: Option<String>,
}

impl mako_service::EventPayload for MeteringContractUpdated {
    const TYPE: &'static str = mako_events::markt::MSB_RAHMENVERTRAG_UPDATED;
}

#[derive(serde::Serialize, schemars::JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct SupplyGap {
    pub malo_id: String,
    pub nb_mp_id: String,
    pub pid: u32,
    pub sparte: String,
    #[schemars(extend("format" = "date"))]
    pub gap_from: String,
    #[schemars(extend("format" = "date"))]
    pub gap_until: Option<String>,
}

impl mako_service::EventPayload for SupplyGap {
    const TYPE: &'static str = mako_events::markt::VERSORGUNG_GAP_DETECTED;
}

#[derive(serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct SupplyAssignment {
    pub lf_mp_id: String,
    pub prozent: String,
    pub tranche_id: Option<String>,
    pub status: String,
    #[schemars(extend("format" = "date"))]
    pub zuordnungsbeginn: Option<String>,
    #[schemars(extend("format" = "date"))]
    pub zuordnungsende: Option<String>,
    #[schemars(extend("format" = "uuid"))]
    pub process_id: Option<String>,
}

#[derive(serde::Serialize, schemars::JsonSchema)]
#[serde(untagged, deny_unknown_fields)]
pub(crate) enum SupplyChanged<'a> {
    Manual {
        malo_id: &'a str,
        lieferstatus: &'a str,
        sparte: Option<&'a str>,
        version: i64,
    },
    Unassigned {
        malo_id: &'a str,
        sparte: &'a str,
        pid: u32,
    },
    Assigned {
        malo_id: &'a str,
        sparte: &'a str,
        pid: u32,
        lieferstatus: String,
        version: i64,
        lf_mp_id: Option<String>,
        lf_mp_id_next: Option<String>,
        #[schemars(extend("format" = "date"))]
        lf_next_lieferbeginn: Option<String>,
        #[schemars(extend("format" = "date"))]
        lieferbeginn: Option<String>,
        zuordnungen: Vec<SupplyAssignment>,
        #[schemars(extend("format" = "date"))]
        lieferende: Option<String>,
        #[schemars(extend("format" = "date"))]
        eog_seit: Option<String>,
    },
}

impl mako_service::EventPayload for SupplyChanged<'_> {
    const TYPE: &'static str = mako_events::markt::VERSORGUNG_CHANGED;
}

#[derive(serde::Serialize, schemars::JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct EogStarted<'a> {
    pub malo_id: &'a str,
    pub gv_mp_id: &'a str,
    pub nb_mp_id: &'a str,
    pub sparte: &'a str,
    pub eog_art: String,
    #[schemars(extend("format" = "date"))]
    pub eog_seit: Option<String>,
    pub bilanzkreis: Option<String>,
    pub haushaltskunde: Option<bool>,
}

impl mako_service::EventPayload for EogStarted<'_> {
    const TYPE: &'static str = mako_events::markt::VERSORGUNG_EOG_BEGONNEN;
}

#[derive(Clone, Copy, serde::Serialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub(crate) enum ImportCommodity {
    Gas,
    Strom,
}

impl ImportCommodity {
    pub(crate) fn market_sparte(self) -> &'static str {
        match self {
            Self::Gas => "GAS",
            Self::Strom => "STROM",
        }
    }
}

#[derive(serde::Serialize, schemars::JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct ImportFailed<'a> {
    pub commodity: ImportCommodity,
    pub year: i32,
    pub month: u8,
    pub error: &'a str,
}
impl mako_service::EventPayload for ImportFailed<'_> {
    const TYPE: &'static str = mako_events::markt::MMMA_IMPORT_FAILED;
}
#[derive(serde::Serialize, schemars::JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct ImportSucceeded<'a> {
    pub commodity: ImportCommodity,
    pub year: i32,
    pub month: u8,
    pub count: usize,
    pub source: &'a str,
}
impl mako_service::EventPayload for ImportSucceeded<'_> {
    const TYPE: &'static str = mako_events::markt::MMMA_IMPORT_SUCCESS;
}

#[derive(serde::Serialize, schemars::JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct MasterDataChanged<'a> {
    pub object_id: &'a str,
    pub objekt: &'a str,
    pub pid: u32,
    pub patch: mako_markt::market_patch::MarketPatch,
}

impl mako_service::EventPayload for MasterDataChanged<'_> {
    const TYPE: &'static str = mako_events::markt::STAMMDATEN_GEAENDERT;
}

#[derive(serde::Serialize, schemars::JsonSchema)]
#[serde(transparent)]
pub(crate) struct MaloMasterDataChanged<'a>(pub MasterDataChanged<'a>);
impl mako_service::EventPayload for MaloMasterDataChanged<'_> {
    const TYPE: &'static str = mako_events::markt::MALO_STAMMDATEN_GEAENDERT;
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn the_committed_event_schemas_are_current() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("events");
        let schemas = [
            mako_service::cloudevent::event_schema::<MasterDataChanged>(),
            mako_service::cloudevent::event_schema::<MaloMasterDataChanged>(),
            mako_service::cloudevent::event_schema::<ImportSucceeded>(),
            mako_service::cloudevent::event_schema::<ImportFailed>(),
            mako_service::cloudevent::event_schema::<SupplyChanged>(),
            mako_service::cloudevent::event_schema::<EogStarted>(),
            mako_service::cloudevent::event_schema::<GridAccessUpdated>(),
            mako_service::cloudevent::event_schema::<GridConnectionUpdated>(),
            mako_service::cloudevent::event_schema::<GridConnectionDue>(),
            mako_service::cloudevent::event_schema::<MeteringContractUpdated>(),
            mako_service::cloudevent::event_schema::<SupplyGap>(),
            mako_service::cloudevent::event_schema::<MaloUpdated>(),
            mako_service::cloudevent::event_schema::<MeloUpdated>(),
            mako_service::cloudevent::event_schema::<PartnerUpdated>(),
            mako_service::cloudevent::event_schema::<GridContractUpdated>(),
            mako_service::cloudevent::event_schema::<PriceListPublished>(),
            mako_service::cloudevent::event_schema::<DeviceConfigurationChanged>(),
            mako_service::cloudevent::event_schema::<ResourceProductsUpdated>(),
            mako_service::cloudevent::event_schema::<ConsentGranted>(),
            mako_service::cloudevent::event_schema::<ConsentWithdrawn>(),
        ];
        mako_service::cloudevent::compare_event_schemas(&dir, &schemas).unwrap();
    }
}
