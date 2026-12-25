//! Contract lifecycle and order payloads that subscribers receive.

use uuid::Uuid;

use crate::{dokumente::PreisPosition, domain::Kuendigungsgrund, pg::produkte::Initiator};

#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
pub struct Aktiv {
    #[schemars(extend("format" = "date"))]
    pub lieferbeginn: String,
    #[schemars(with = "String", extend("format" = "uuid"))]
    pub vertrag_id: Uuid,
}

#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
pub struct KuendigungWiderrufen {
    #[schemars(extend("format" = "date"))]
    pub withdrawn_on: String,
    #[schemars(with = "String", extend("format" = "uuid"))]
    pub vertrag_id: Uuid,
}

#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
#[schemars(deny_unknown_fields)]
pub struct Bestaetigung {
    pub erforderlich: bool,
    pub form: &'static str,
    pub rechtsgrundlage: &'static str,
    #[schemars(extend("format" = "date"))]
    pub vertragsende: String,
}

#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
pub struct Gekuendigt {
    #[schemars(with = "String", extend("format" = "uuid"))]
    pub vertrag_id: Uuid,
    pub vertrags_nr: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>", extend("format" = "uuid"))]
    pub rahmenvertrag_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rahmenvertrag_nr: Option<String>,
    #[schemars(extend("format" = "date"))]
    pub lieferende: String,
    pub grund: Kuendigungsgrund,
    pub rechtsgrundlage: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kuendigungsbestaetigung: Option<Bestaetigung>,
}

#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
#[schemars(deny_unknown_fields)]
pub struct Kuendigung {
    #[schemars(with = "String", extend("format" = "uuid"))]
    pub vertrag_id: Uuid,
    pub vertrags_nr: String,
    #[schemars(with = "String", extend("format" = "uuid"))]
    pub customer_id: Uuid,
    #[schemars(extend("format" = "date"))]
    pub lieferende: String,
    #[schemars(extend("format" = "date"))]
    pub eingang: String,
    pub grund: Kuendigungsgrund,
    pub frist: String,
    pub rechtsgrundlage: &'static str,
    pub mako_dispatched: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kuendigungsbestaetigung: Option<Bestaetigung>,
}

#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
#[schemars(deny_unknown_fields)]
pub struct Tarifwechsel {
    #[schemars(with = "String", extend("format" = "uuid"))]
    pub vertrag_id: Uuid,
    #[schemars(with = "String", extend("format" = "uuid"))]
    pub komp_id: Uuid,
    pub malo_id: Option<String>,
    pub old_product_code: Option<String>,
    pub new_product_code: String,
    #[schemars(extend("format" = "date"))]
    pub wirksamkeit: String,
    pub geplant: bool,
    pub initiator: Initiator,
    pub preisanpassungsanzeige_erforderlich: bool,
    pub sonderkuendigungsrecht: Sonderkuendigungsrecht,
}

#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
#[schemars(deny_unknown_fields)]
pub struct PreisgarantieHinterlegt {
    #[schemars(with = "String", extend("format" = "uuid"))]
    pub vertrag_id: Uuid,
    #[schemars(extend("format" = "date"))]
    pub preisgarantie_bis: Option<String>,
}

#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
pub struct PreisaenderungAnkuendigung {
    #[schemars(with = "String", extend("format" = "uuid"))]
    pub vertrag_id: Uuid,
    #[schemars(with = "String", extend("format" = "uuid"))]
    pub customer_id: Uuid,
    #[schemars(with = "String", extend("format" = "uuid"))]
    pub komp_id: Uuid,
    pub malo_id: Option<String>,
    pub sparte: String,
    pub current_product_code: Option<String>,
    pub new_product_code: String,
    #[schemars(extend("format" = "date"))]
    pub wirksamkeit: String,
    pub vorlauf_tage: i64,
    pub erforderliche_frist: String,
    #[schemars(extend("format" = "date"))]
    pub fruehestens_wirksam: String,
    pub frist_gewahrt: bool,
    pub rechtsgrundlage: &'static str,
    #[schemars(with = "Option<String>", extend("format" = "uuid"))]
    pub dokument_id: Option<Uuid>,
    pub anlass: Option<String>,
    pub umfang: Vec<PreisPosition>,
    pub umfang_vollstaendig: bool,
    pub sonderkuendigungsrecht: Sonderkuendigungsrecht,
}

#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
pub struct AutoerneuerungAnkuendigung {
    #[schemars(with = "String", extend("format" = "uuid"))]
    pub vertrag_id: Uuid,
    pub vertrags_nr: String,
    #[schemars(with = "String", extend("format" = "uuid"))]
    pub customer_id: Uuid,
    #[schemars(extend("format" = "date"))]
    pub vertragsende: String,
    pub verlaengerung: Verlaengerungsart,
    pub kuendigungsfrist_monate: i32,
}

#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SupplyEnded {
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<ProductReason>,
    #[serde(skip_serializing_if = "Option::is_none")]
    client_reference: Option<String>,
    previous_state: PreviousState,
    #[schemars(extend("const" = "product-lifecycle@1"))]
    profile: &'static str,
    #[schemars(extend("const" = "terminated"))]
    state: &'static str,
    contract: ContractReference,
    product: SupplyProduct,
    effective: EffectiveDate,
    sector: SupplySector,
    extensions: ProductExtensions<SupplyEndDetail>,
}

#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
#[schemars(inline)]
pub(crate) struct ContractReference(
    #[schemars(extend("pattern" = r"^mako:vertrag/\S+$", "maxLength" = 160))] String,
);

impl ContractReference {
    pub(crate) fn from_number(number: &str) -> Self {
        Self(format!("mako:vertrag/{number}"))
    }
}

#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct SupplyProduct {
    #[schemars(with = "String", extend("format" = "uuid"))]
    id: Uuid,
    #[schemars(extend("maxLength" = 64, "pattern" = r"\S"))]
    number: String,
}

#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct EffectiveDate {
    #[schemars(extend("format" = "date"))]
    date: String,
    #[schemars(extend("const" = "Europe/Berlin"))]
    zone: &'static str,
}

#[path = "notice.rs"]
mod notice;
#[cfg(test)]
pub(crate) use notice::Notice;
pub(crate) use notice::{ExpiryNotice, notice_event};

impl From<time::Date> for EffectiveDate {
    fn from(date: time::Date) -> Self {
        Self {
            date: date.to_string(),
            zone: "Europe/Berlin",
        }
    }
}

#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct SupplyEndDetail {
    #[serde(rename = "type")]
    #[schemars(extend("const" = mako_events::vertrag::BELIEFERUNG_BEENDET))]
    event_type: &'static str,
    #[schemars(with = "String", extend("format" = "uuid"))]
    vertrag_id: Uuid,
    #[schemars(extend("enum" = ["ABGELAUFEN", "WIDERRUFEN"]))]
    status: &'static str,
}

#[derive(Debug, PartialEq, Eq, serde::Serialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
enum SupplySector {
    Electricity,
    Gas,
    Heat,
    Water,
    Charging,
    Other,
}

impl SupplySector {
    fn from_sparten(sparten: &[String]) -> Self {
        let mut sectors = sparten.iter().map(|s| match s.as_str() {
            "STROM" | "SOLAR" | "EEG" | "EINSPEISUNG" | "WAERMEPUMPE" | "WALLBOX" => {
                Self::Electricity
            }
            "GAS" => Self::Gas,
            "WAERME" => Self::Heat,
            "WASSER" => Self::Water,
            "SHARING" => Self::Electricity,
            "EMOBILITY" => Self::Charging,
            _ => Self::Other,
        });
        let first = sectors.next().unwrap_or(Self::Other);
        if sectors.all(|sector| sector == first) {
            first
        } else {
            Self::Other
        }
    }
}

/// A supply contract on its creation date.
#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SupplyCreated<P = CreationDetail> {
    #[serde(skip_serializing_if = "Option::is_none")]
    client_reference: Option<String>,
    #[schemars(extend("const" = "product-lifecycle@1"))]
    profile: &'static str,
    #[schemars(extend("const" = "created"))]
    state: &'static str,
    contract: ContractReference,
    product: SupplyProduct,
    effective: EffectiveDate,
    sector: SupplySector,
    extensions: ProductExtensions<P>,
}

#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
#[schemars(extend("propertyNames" = serde_json::json!({"pattern": "^[a-z][a-z0-9-]*(\\.[a-z][a-z0-9-]*)*$"}), "additionalProperties" = serde_json::json!({"type": "object"})))]
struct ProductExtensions<P> {
    #[serde(rename = "de.mako")]
    detail: P,
    #[serde(skip_serializing_if = "Option::is_none")]
    energy: Option<EnergyLocation>,
}

#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
#[schemars(deny_unknown_fields)]
pub struct CreationDetail {
    #[serde(rename = "type")]
    #[schemars(extend("const" = mako_events::vertrag::ERSTELLT))]
    event_type: &'static str,
    #[schemars(with = "String", extend("format" = "uuid"))]
    vertrag_id: Uuid,
    #[schemars(extend("format" = "date-time"))]
    created_at: String,
}

#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(super) struct EnergyLocation {
    pub(super) marktlokation: String,
}

impl SupplyCreated {
    pub(crate) fn new(
        id: Uuid,
        number: &str,
        created: time::OffsetDateTime,
        components: &[crate::pg::vertraege::InsertedKomponente],
    ) -> anyhow::Result<Self> {
        Ok(Self::from_contract(
            id,
            number,
            created,
            components,
            None,
            CreationDetail {
                event_type: mako_events::vertrag::ERSTELLT,
                vertrag_id: id,
                created_at: created.format(&time::format_description::well_known::Rfc3339)?,
            },
        ))
    }
}

impl<P> SupplyCreated<P> {
    pub(super) fn from_contract(
        id: Uuid,
        number: &str,
        created: time::OffsetDateTime,
        components: &[crate::pg::vertraege::InsertedKomponente],
        client_reference: Option<String>,
        detail: P,
    ) -> Self {
        let sparten = components
            .iter()
            .map(|k| k.sparte.clone())
            .collect::<Vec<_>>();
        let location = components
            .first()
            .and_then(|k| k.malo_id.as_ref())
            .filter(|malo| components.iter().all(|k| k.malo_id.as_ref() == Some(*malo)));
        Self {
            client_reference,
            profile: "product-lifecycle@1",
            state: "created",
            contract: ContractReference::from_number(number),
            product: SupplyProduct {
                id,
                number: number.to_owned(),
            },
            effective: EffectiveDate {
                date: mako_fristen::berlin_date(created).to_string(),
                zone: "Europe/Berlin",
            },
            sector: SupplySector::from_sparten(&sparten),
            extensions: ProductExtensions {
                detail,
                energy: location.map(|malo| EnergyLocation {
                    marktlokation: malo.clone(),
                }),
            },
        }
    }
}

impl mako_service::EventPayload for SupplyCreated {
    const TYPE: &'static str = mako_events::vertrag::ERSTELLT;
    const DATASCHEMA: Option<&'static str> = Some("urn:open-utility-stack:product-lifecycle:1");
}

pub(crate) trait LifecycleFact: mako_service::EventPayload {
    const STATE: &'static str;
    fn reason(&self) -> Option<ProductReason> {
        None
    }
}

impl LifecycleFact for super::LieferbeginnBestaetigt {
    const STATE: &'static str = "pendingActive";
}

impl LifecycleFact for Aktiv {
    const STATE: &'static str = "active";
}

/// The Stornierung that leaves the whole contract `STORNIERT` ends the
/// product before supply began.
impl LifecycleFact for super::LieferbeginnStorniert {
    const STATE: &'static str = "cancelled";
    fn reason(&self) -> Option<ProductReason> {
        Some(ProductReason {
            code: ReasonCode::Withdrawn,
        })
    }
}

impl LifecycleFact for KuendigungWiderrufen {
    const STATE: &'static str = "active";
}

/// Publish the contract's termination together with the recorded notice and market dispatch.
#[must_use = "handle the termination event before committing the transaction"]
pub(crate) async fn record_termination(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    contract: &crate::pg::VersorgungsvertragRow,
    input: &crate::pg::KuendigungInput,
    legal_basis: &'static str,
    framework_number: Option<String>,
) -> anyhow::Result<()> {
    let confirmation = Bestaetigung::for_notice(input);
    let previous = if contract.status == "AKTIV" {
        PreviousState::Active
    } else {
        PreviousState::PendingActive
    };
    let event = transition_event(
        tx,
        &contract.tenant,
        contract.id,
        input.lieferende,
        previous,
        Gekuendigt {
            vertrag_id: contract.id,
            vertrags_nr: contract.vertrags_nr.clone(),
            rahmenvertrag_id: contract.rahmenvertrag_id,
            rahmenvertrag_nr: framework_number,
            lieferende: input.lieferende.to_string(),
            grund: input.grund,
            rechtsgrundlage: legal_basis,
            kuendigungsbestaetigung: confirmation,
        },
    )
    .await?;
    mako_service::outbox::enqueue(tx, &event).await?;
    if input.grund != Kuendigungsgrund::SupplierOrdinary {
        crate::pg::mark_kuendigung_bestaetigt(&mut **tx, contract.id, &contract.tenant).await?;
    }
    Ok(())
}

impl LifecycleFact for Gekuendigt {
    const STATE: &'static str = "pendingTerminate";
    fn reason(&self) -> Option<ProductReason> {
        Some(ProductReason {
            code: if self.grund == Kuendigungsgrund::SupplierOrdinary {
                ReasonCode::TerminatedBySupplier
            } else {
                ReasonCode::TerminatedByCustomer
            },
        })
    }
}

#[derive(serde::Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(extend("if" = serde_json::json!({"properties":{"state":{"const":"pendingTerminate"}}}),
    "then" = serde_json::json!({"required":["reason"]})))]
pub(crate) struct ProductTransition<P: LifecycleFact> {
    #[schemars(extend("const" = "product-lifecycle@1"))]
    profile: &'static str,
    #[schemars(extend("const" = P::STATE))]
    state: &'static str,
    previous_state: PreviousState,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<ProductReason>,
    #[serde(skip_serializing_if = "Option::is_none")]
    client_reference: Option<String>,
    contract: ContractReference,
    product: SupplyProduct,
    effective: EffectiveDate,
    sector: SupplySector,
    extensions: ProductExtensions<super::order::NativeFact<P>>,
}

#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) enum PreviousState {
    Created,
    Active,
    PendingActive,
    PendingTerminate,
}

impl<P: LifecycleFact> ProductTransition<P> {
    pub(crate) fn for_location(mut self, location: Option<&str>) -> Self {
        self.extensions.energy = location.map(|m| EnergyLocation {
            marktlokation: m.into(),
        });
        self
    }
}

impl<P: LifecycleFact> mako_service::EventPayload for ProductTransition<P> {
    const TYPE: &'static str = P::TYPE;
    const DATASCHEMA: Option<&'static str> = Some("urn:open-utility-stack:product-lifecycle:1");
}

#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(crate) struct ProductReason {
    pub(super) code: ReasonCode,
}

#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub(super) enum ReasonCode {
    TerminatedByCustomer,
    TerminatedBySupplier,
    Withdrawn,
}

/// Project the changed contract and its supply points in the business transaction.
pub(crate) async fn product_transition<P: LifecycleFact>(
    tx: &mut sqlx::PgConnection,
    tenant: &str,
    id: Uuid,
    effective: time::Date,
    previous_state: PreviousState,
    fact: P,
) -> anyhow::Result<ProductTransition<P>> {
    let contract = crate::pg::vertraege::vertragsbezug(tx, id, tenant).await?;
    let components = crate::pg::list_komponenten(&mut *tx, id).await?;
    let sectors: Vec<_> = components.iter().map(|k| k.sparte.clone()).collect();
    let location = components
        .first()
        .and_then(|k| k.malo_id.as_ref())
        .filter(|m| components.iter().all(|k| k.malo_id.as_ref() == Some(*m)));
    let change = ProductTransition {
        profile: "product-lifecycle@1",
        state: P::STATE,
        reason: fact.reason(),
        previous_state,
        client_reference: contract.bestellreferenz,
        contract: ContractReference::from_number(&contract.vertrags_nr),
        product: SupplyProduct {
            id,
            number: contract.vertrags_nr,
        },
        effective: EffectiveDate {
            date: effective.to_string(),
            zone: "Europe/Berlin",
        },
        sector: SupplySector::from_sparten(&sectors),
        extensions: ProductExtensions {
            detail: super::order::NativeFact {
                event_type: P::TYPE,
                fact,
            },
            energy: location.map(|m| EnergyLocation {
                marktlokation: m.clone(),
            }),
        },
    };
    Ok(change)
}

pub(crate) async fn transition_event<P: LifecycleFact>(
    tx: &mut sqlx::PgConnection,
    tenant: &str,
    id: Uuid,
    effective: time::Date,
    previous_state: PreviousState,
    fact: P,
) -> anyhow::Result<mako_service::CloudEvent> {
    let change = product_transition(tx, tenant, id, effective, previous_state, fact).await?;
    Ok(super::typed_event(id, tenant, &change)?.with_partition_key(id.to_string()))
}

/// Ersatzversorgung starts on the component's Lieferbeginn without a checkout order.
#[derive(serde::Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EmergencySupplyStarted {
    #[schemars(extend("const" = "product-lifecycle@1"))]
    profile: &'static str,
    #[schemars(extend("const" = "active"))]
    state: &'static str,
    #[schemars(extend("const" = "created"))]
    previous_state: &'static str,
    contract: ContractReference,
    product: SupplyProduct,
    effective: EffectiveDate,
    sector: SupplySector,
    reason: EmergencyReason,
    extensions: ProductExtensions<super::order::NativeFact<super::ErsatzversorgungBegonnen>>,
}

#[derive(serde::Serialize, schemars::JsonSchema)]
#[schemars(deny_unknown_fields)]
struct EmergencyReason {
    #[schemars(extend("const" = "ersatzversorgung"))]
    code: &'static str,
}

impl From<super::ErsatzversorgungBegonnen> for EmergencySupplyStarted {
    fn from(fact: super::ErsatzversorgungBegonnen) -> Self {
        Self {
            profile: "product-lifecycle@1",
            state: "active",
            previous_state: "created",
            contract: ContractReference::from_number(&fact.vertrag.vertrags_nr),
            product: SupplyProduct {
                id: fact.vertrag.vertrag_id,
                number: fact.vertrag.vertrags_nr.clone(),
            },
            effective: EffectiveDate {
                date: fact.komponente.lieferbeginn.clone(),
                zone: "Europe/Berlin",
            },
            sector: SupplySector::from_sparten(std::slice::from_ref(&fact.komponente.sparte)),
            reason: EmergencyReason {
                code: "ersatzversorgung",
            },
            extensions: ProductExtensions {
                energy: fact
                    .komponente
                    .malo_id
                    .clone()
                    .map(|marktlokation| EnergyLocation { marktlokation }),
                detail: super::order::NativeFact {
                    event_type: mako_events::vertrag::ERSATZVERSORGUNG_BEGONNEN,
                    fact,
                },
            },
        }
    }
}

impl mako_service::EventPayload for EmergencySupplyStarted {
    const TYPE: &'static str = mako_events::vertrag::ERSATZVERSORGUNG_BEGONNEN;
    const DATASCHEMA: Option<&'static str> = Some("urn:open-utility-stack:product-lifecycle:1");
}

impl SupplyEnded {
    pub(crate) fn new(supply: crate::pg::vertraege::ClosedSupply) -> anyhow::Result<Self> {
        let previous_state = match supply.previous_status.as_str() {
            "GEKÜNDIGT" | "WIDERRUFEN" => PreviousState::PendingTerminate,
            "AKTIV" => PreviousState::Active,
            "TEILERFUELLUNG" => PreviousState::PendingActive,
            "ANGELEGT" | "IN_BEARBEITUNG" => PreviousState::Created,
            status => anyhow::bail!("cannot close a contract from {status}"),
        };
        Ok(Self {
            previous_state,
            reason: supply.withdrawn.then_some(ProductReason {
                code: ReasonCode::Withdrawn,
            }),
            client_reference: supply.client_reference,
            profile: "product-lifecycle@1",
            state: "terminated",
            contract: ContractReference::from_number(&supply.vertrags_nr),
            product: SupplyProduct {
                id: supply.id,
                number: supply.vertrags_nr,
            },
            effective: EffectiveDate {
                date: supply.lieferende.to_string(),
                zone: "Europe/Berlin",
            },
            sector: SupplySector::from_sparten(&supply.sparten),
            extensions: ProductExtensions {
                energy: supply
                    .malo_id
                    .map(|marktlokation| EnergyLocation { marktlokation }),
                detail: SupplyEndDetail {
                    event_type: mako_events::vertrag::BELIEFERUNG_BEENDET,
                    vertrag_id: supply.id,
                    status: if supply.withdrawn {
                        "WIDERRUFEN"
                    } else {
                        "ABGELAUFEN"
                    },
                },
            },
        })
    }
}

#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
#[schemars(deny_unknown_fields)]
pub struct AblaufAnkuendigung {
    #[schemars(with = "String", extend("format" = "uuid"))]
    pub vertrag_id: Uuid,
    pub vertrags_nr: String,
    #[schemars(with = "String", extend("format" = "uuid"))]
    pub customer_id: Uuid,
    pub vertragsart: String,
    #[schemars(extend("format" = "date"))]
    pub vertragsende: Option<String>,
    #[schemars(extend("format" = "date"))]
    pub preisgarantie_bis: Option<String>,
    #[schemars(extend("format" = "date"))]
    pub faellig_am: String,
    pub auto_renewal: bool,
    pub kundentyp: String,
    pub standort_bezeichnung: Option<String>,
}

#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
#[schemars(deny_unknown_fields)]
pub struct Bestellnachweis {
    #[schemars(with = "String", extend("format" = "uuid"))]
    pub id: Uuid,
    #[schemars(regex(pattern = "^[a-f0-9]{64}$"))]
    pub sha256: String,
}

#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
pub struct BestellungEingegangen {
    #[schemars(with = "String", extend("format" = "uuid"))]
    pub bestellung_id: Uuid,
    pub bestellreferenz: String,
    pub bestellnachweis: Bestellnachweis,
    #[schemars(extend("format" = "date-time"))]
    pub eingegangen_am: String,
}

#[derive(Debug, Clone, serde::Serialize, schemars::JsonSchema)]
pub struct BestellungAngenommen {
    #[schemars(with = "String", extend("format" = "uuid"))]
    pub bestellung_id: Uuid,
    pub bestellreferenz: String,
    #[schemars(with = "String", extend("format" = "uuid"))]
    pub vertrag_id: Uuid,
    #[schemars(with = "String", extend("format" = "uuid"))]
    pub customer_id: Uuid,
    pub vertrags_nr: String,
    #[schemars(extend("format" = "date-time"))]
    pub vertragsschluss_am: String,
    pub widerrufsfrist: Option<Widerrufsfrist>,
}

#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
pub struct BestellungAbgelehnt {
    #[schemars(with = "String", extend("format" = "uuid"))]
    pub bestellung_id: Uuid,
    pub bestellreferenz: String,
    pub grund: String,
}

#[derive(Debug, Clone, serde::Serialize, schemars::JsonSchema)]
#[schemars(deny_unknown_fields)]
pub struct Widerrufsfrist {
    #[schemars(extend("format" = "date"))]
    pub beginn: Option<String>,
    #[schemars(extend("format" = "date"))]
    pub ende: String,
    #[schemars(extend("format" = "date"))]
    pub erloeschen: String,
}

#[derive(Debug, Clone, serde::Serialize, schemars::JsonSchema)]
// The flattened profile fact adds its event type to this closed record.
#[schemars(inline, deny_unknown_fields)]
pub struct WiderrufEingegangen {
    #[schemars(with = "String", extend("format" = "uuid"))]
    pub bestellung_id: Uuid,
    pub bestellreferenz: String,
    #[schemars(with = "Option<String>", extend("format" = "uuid"))]
    pub vertrag_id: Option<Uuid>,
    pub widerruf: Widerruf,
}

#[derive(Debug, Clone, serde::Serialize, schemars::JsonSchema)]
#[schemars(deny_unknown_fields)]
pub struct Widerruf {
    #[schemars(with = "String", extend("format" = "uuid"))]
    pub widerruf_id: Uuid,
    pub rechtzeitig: bool,
    pub frist: WiderrufTermine,
    pub wirkung: Option<String>,
    #[schemars(extend("format" = "date"))]
    pub lieferende: Option<String>,
    pub wertersatz_geschuldet: Option<bool>,
    #[schemars(extend("format" = "date-time"))]
    pub eingegangen_am: String,
    #[schemars(with = "String", extend("format" = "uuid"))]
    pub eingangsbestaetigung: Uuid,
}

#[derive(Debug, Clone, serde::Serialize, schemars::JsonSchema)]
#[schemars(deny_unknown_fields)]
pub struct WiderrufTermine {
    #[schemars(extend("format" = "date"))]
    pub beginn: Option<String>,
    #[schemars(extend("format" = "date"))]
    pub ende: Option<String>,
    #[schemars(extend("format" = "date"))]
    pub erloeschen: Option<String>,
}

#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
#[serde(transparent)]
pub struct TarifwechselGeplant(pub Tarifwechsel);

#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
#[serde(untagged)]
#[schemars(deny_unknown_fields)]
pub enum Sonderkuendigungsrecht {
    Gewaehrt {
        #[schemars(extend("const" = true))]
        besteht: bool,
        rechtsgrundlage: &'static str,
        #[schemars(extend("format" = "date"))]
        wirksam_zum: String,
        entgeltfrei: bool,
    },
    Keines {
        #[schemars(extend("const" = false))]
        besteht: bool,
    },
}

impl Sonderkuendigungsrecht {
    #[must_use]
    pub fn zum(wirksamkeit: time::Date) -> Self {
        Self::Gewaehrt {
            besteht: true,
            rechtsgrundlage: "§ 41 Abs. 5 Satz 4 EnWG",
            wirksam_zum: wirksamkeit.to_string(),
            entgeltfrei: true,
        }
    }
}

impl Bestaetigung {
    pub(crate) fn for_notice(input: &crate::pg::KuendigungInput) -> Option<Self> {
        (input.grund != Kuendigungsgrund::SupplierOrdinary).then(|| Self::zum(input.lieferende))
    }

    #[must_use]
    pub fn zum(lieferende: time::Date) -> Self {
        Self {
            erforderlich: true,
            form: "Textform",
            rechtsgrundlage: "§ 41 Abs. 8 Nr. 2 EnWG",
            vertragsende: lieferende.to_string(),
        }
    }
}

#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
#[serde(tag = "art", rename_all = "UPPERCASE")]
#[schemars(deny_unknown_fields)]
pub enum Verlaengerungsart {
    Unbefristet {
        kuendigungsfrist: &'static str,
        rechtsgrundlage: &'static str,
    },
    Befristet {
        #[schemars(extend("format" = "date"))]
        neues_vertragsende: String,
        monate: i32,
    },
}

impl mako_service::EventPayload for Aktiv {
    const TYPE: &'static str = mako_events::vertrag::AKTIV;
}

impl mako_service::EventPayload for KuendigungWiderrufen {
    const TYPE: &'static str = mako_events::vertrag::KUENDIGUNG_WIDERRUFEN;
}

impl mako_service::EventPayload for Gekuendigt {
    const TYPE: &'static str = mako_events::vertrag::GEKUENDIGT;
}

impl mako_service::EventPayload for Kuendigung {
    const TYPE: &'static str = mako_events::vertrag::KUENDIGUNG;
}

impl mako_service::EventPayload for Tarifwechsel {
    const TYPE: &'static str = mako_events::vertrag::TARIFWECHSEL;
}

impl mako_service::EventPayload for PreisgarantieHinterlegt {
    const TYPE: &'static str = mako_events::vertrag::PREISGARANTIE_HINTERLEGT;
}

impl mako_service::EventPayload for PreisaenderungAnkuendigung {
    const TYPE: &'static str = mako_events::vertrag::PREISAENDERUNG_ANKUENDIGUNG;
}

impl mako_service::EventPayload for AutoerneuerungAnkuendigung {
    const TYPE: &'static str = mako_events::vertrag::AUTOERNEUERUNG_ANKUENDIGUNG;
}

impl mako_service::EventPayload for SupplyEnded {
    const TYPE: &'static str = mako_events::vertrag::BELIEFERUNG_BEENDET;
    const DATASCHEMA: Option<&'static str> = Some("urn:open-utility-stack:product-lifecycle:1");
}

impl mako_service::EventPayload for AblaufAnkuendigung {
    const TYPE: &'static str = mako_events::vertrag::ABLAUF_ANKUENDIGUNG;
}

impl mako_service::EventPayload for BestellungEingegangen {
    const TYPE: &'static str = mako_events::vertrag::BESTELLUNG_EINGEGANGEN;
}

impl mako_service::EventPayload for BestellungAngenommen {
    const TYPE: &'static str = mako_events::vertrag::BESTELLUNG_ANGENOMMEN;
}

impl mako_service::EventPayload for BestellungAbgelehnt {
    const TYPE: &'static str = mako_events::vertrag::BESTELLUNG_ABGELEHNT;
}

impl mako_service::EventPayload for WiderrufEingegangen {
    const TYPE: &'static str = mako_events::vertrag::WIDERRUF_EINGEGANGEN;
}

impl mako_service::EventPayload for TarifwechselGeplant {
    const TYPE: &'static str = mako_events::vertrag::TARIFWECHSEL_GEPLANT;
}

#[cfg(test)]
mod supply_sector_tests {
    use super::SupplySector;

    #[test]
    fn supplier_tariffs_and_charging_services_use_their_own_sector() {
        for (sparten, expected) in [
            (
                vec![
                    "SOLAR",
                    "WAERMEPUMPE",
                    "WALLBOX",
                    "EEG",
                    "EINSPEISUNG",
                    "STROM",
                ],
                SupplySector::Electricity,
            ),
            (vec!["GAS"], SupplySector::Gas),
            (vec!["WAERME"], SupplySector::Heat),
            (vec!["EMOBILITY"], SupplySector::Charging),
            (vec!["GAS", "STROM"], SupplySector::Other),
            (vec!["HEMS", "ENERGIEDIENSTLEISTUNG"], SupplySector::Other),
        ] {
            let sparten = sparten.into_iter().map(str::to_owned).collect::<Vec<_>>();
            assert_eq!(SupplySector::from_sparten(&sparten), expected);
        }
    }
}
