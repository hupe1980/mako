//! Order outcomes carry the item and reference supplied at checkout.

use mako_service::{CloudEvent, EventPayload};
use serde::Serialize;
use time::OffsetDateTime;
use uuid::Uuid;

#[derive(Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OrderChange<P> {
    #[schemars(extend("const" = "order@1"))]
    profile: &'static str,
    client_reference: String,
    order: OrderId,
    state: OrderState,
    items: Vec<OrderItem>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<OrderReason>,
    #[schemars(extend("format" = "date-time"))]
    at: String,
    extensions: OrderExtensions<P>,
}

#[derive(Serialize, schemars::JsonSchema)]
#[schemars(deny_unknown_fields)]
struct OrderId {
    #[schemars(with = "String", extend("format" = "uuid"))]
    id: Uuid,
}

#[derive(Clone, Copy, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum OrderState {
    Acknowledged,
    Rejected,
    InProgress,
    Completed,
    Partial,
    Failed,
    Cancelled,
}

#[derive(Serialize, schemars::JsonSchema)]
#[schemars(extend("if" = serde_json::json!({"properties":{"state":{"const":"completed"}}}),
    "then" = serde_json::json!({"required":["effective"]})))]
#[schemars(deny_unknown_fields)]
struct OrderItem {
    id: String,
    #[schemars(extend("const" = "add"))]
    action: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    product: Option<OrderId>,
    state: OrderState,
    #[serde(skip_serializing_if = "Option::is_none")]
    effective: Option<super::lifecycle::EffectiveDate>,
}

#[derive(Serialize, schemars::JsonSchema)]
#[schemars(deny_unknown_fields)]
struct OrderReason {
    code: ReasonCode,
}

#[derive(Serialize, schemars::JsonSchema)]
pub(super) enum ReasonCode {
    #[serde(rename = "order.refused")]
    Refused,
    #[serde(rename = "market.rejected")]
    MarketRejected,
    #[serde(rename = "other")]
    Other,
    #[serde(rename = "withdrawn")]
    Withdrawn,
}

#[derive(Serialize, schemars::JsonSchema)]
#[schemars(extend("propertyNames" = serde_json::json!({"pattern": "^[a-z][a-z0-9-]*(\\.[a-z][a-z0-9-]*)*$"}), "additionalProperties" = serde_json::json!({"type": "object"})))]
struct OrderExtensions<P> {
    #[serde(rename = "de.mako")]
    detail: NativeFact<P>,
    #[serde(skip_serializing_if = "Option::is_none")]
    energy: Option<super::lifecycle::EnergyLocation>,
}

#[derive(Serialize, schemars::JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(super) struct NativeFact<P> {
    #[serde(rename = "type")]
    pub(super) event_type: &'static str,
    #[serde(flatten)]
    pub(super) fact: P,
}

pub trait CheckoutFact: EventPayload {
    const STATE: OrderState;
    fn order(&self) -> (Uuid, &str);
}

impl CheckoutFact for super::BestellungEingegangen {
    const STATE: OrderState = OrderState::Acknowledged;
    fn order(&self) -> (Uuid, &str) {
        (self.bestellung_id, &self.bestellreferenz)
    }
}

impl CheckoutFact for super::BestellungAbgelehnt {
    const STATE: OrderState = OrderState::Rejected;
    fn order(&self) -> (Uuid, &str) {
        (self.bestellung_id, &self.bestellreferenz)
    }
}

impl CheckoutFact for super::BestellungAngenommen {
    const STATE: OrderState = OrderState::InProgress;
    fn order(&self) -> (Uuid, &str) {
        (self.bestellung_id, &self.bestellreferenz)
    }
}

impl<P: EventPayload> EventPayload for OrderChange<P> {
    const TYPE: &'static str = P::TYPE;
    const DATASCHEMA: Option<&'static str> = Some("urn:open-utility-stack:order:1");
}

/// Bind the recorded order fact to its partner's item and original command.
#[must_use = "enqueue the order outcome in the business transaction"]
pub fn checkout_event<P: CheckoutFact>(
    tenant: &str,
    points: &[crate::bestellung::SupplyItem],
    at: OffsetDateTime,
    location: Option<&str>,
    fact: P,
) -> anyhow::Result<CloudEvent> {
    let (id, reference) = fact.order();
    let reference = reference.to_owned();
    let change = change(points, at, location, None, fact)?;
    Ok(classify(
        CloudEvent::typed(mako_service::source("vertragd", tenant), reference, &change)?,
        tenant,
        id,
        id,
    ))
}

pub(super) fn change<P: CheckoutFact>(
    points: &[crate::bestellung::SupplyItem],
    at: OffsetDateTime,
    location: Option<&str>,
    product: Option<Uuid>,
    fact: P,
) -> anyhow::Result<OrderChange<P>> {
    let (id, reference) = fact.order();
    let reference = reference.to_owned();
    Ok(OrderChange {
        profile: "order@1",
        client_reference: reference,
        order: OrderId { id },
        state: P::STATE,
        items: points
            .iter()
            .map(|point| OrderItem {
                id: point.id.clone(),
                action: "add",
                product: product.map(|id| OrderId { id }),
                state: P::STATE,
                effective: None,
            })
            .collect(),
        reason: match P::STATE {
            OrderState::Rejected => Some(OrderReason {
                code: ReasonCode::Refused,
            }),
            OrderState::Cancelled => Some(OrderReason {
                code: ReasonCode::Withdrawn,
            }),
            _ => None,
        },
        at: at
            .to_offset(time::UtcOffset::UTC)
            .format(&time::format_description::well_known::Rfc3339)?,
        extensions: OrderExtensions {
            energy: location.map(|m| super::lifecycle::EnergyLocation {
                marktlokation: m.to_owned(),
            }),
            detail: NativeFact {
                event_type: P::TYPE,
                fact,
            },
        },
    })
}

pub(super) fn classify(
    event: CloudEvent,
    tenant: &str,
    partition: Uuid,
    order_id: Uuid,
) -> CloudEvent {
    event
        .extension("tenantid", tenant)
        .with_partition_key(partition.to_string())
        .extension("correlationid", order_id.to_string())
        .extension("causationid", order_id.to_string())
}

#[derive(Serialize, schemars::JsonSchema)]
#[serde(untagged)]
#[schemars(extend("x-dataschemas" = serde_json::json!({
    "order@1": "urn:open-utility-stack:order:1",
    "product-lifecycle@1": "urn:open-utility-stack:product-lifecycle:1"
})))]
pub(super) enum Acceptance {
    Order(OrderChange<super::BestellungAngenommen>),
    Product(super::SupplyCreated<NativeFact<super::BestellungAngenommen>>),
}

impl EventPayload for Acceptance {
    const TYPE: &'static str = mako_events::vertrag::BESTELLUNG_ANGENOMMEN;
}

/// Both outcomes of the Vertragsschluss share the order's correlation and cause.
#[must_use = "enqueue both outcomes in the conclusion transaction"]
pub(crate) fn accepted_events(
    tenant: &str,
    points: &[crate::bestellung::SupplyItem],
    at: OffsetDateTime,
    components: &[crate::pg::vertraege::InsertedKomponente],
    fact: super::BestellungAngenommen,
) -> anyhow::Result<[CloudEvent; 2]> {
    let order_id = fact.bestellung_id;
    let product_id = fact.vertrag_id;
    let reference = fact.bestellreferenz.clone();
    let location = components
        .first()
        .and_then(|k| k.malo_id.as_deref())
        .filter(|m| components.iter().all(|k| k.malo_id.as_deref() == Some(*m)));
    let order = Acceptance::Order(change(
        points,
        at,
        location,
        Some(product_id),
        fact.clone(),
    )?);
    let number = fact.vertrags_nr.clone();
    let product = Acceptance::Product(super::SupplyCreated::from_contract(
        product_id,
        &number,
        at,
        components,
        Some(reference.clone()),
        NativeFact {
            event_type: Acceptance::TYPE,
            fact,
        },
    ));
    let source = mako_service::source("vertragd", tenant);
    Ok([
        classify(
            CloudEvent::typed(&source, reference, &order)?
                .with_dataschema("urn:open-utility-stack:order:1"),
            tenant,
            order_id,
            order_id,
        ),
        classify(
            CloudEvent::typed(&source, product_id.to_string(), &product)?
                .with_dataschema("urn:open-utility-stack:product-lifecycle:1"),
            tenant,
            product_id,
            order_id,
        ),
    ])
}

#[derive(Serialize, schemars::JsonSchema)]
#[serde(untagged)]
#[schemars(extend("x-dataschemas" = serde_json::json!({
    "order@1":"urn:open-utility-stack:order:1",
    "product-lifecycle@1":"urn:open-utility-stack:product-lifecycle:1"
})))]
pub(crate) enum MarketConfirmation {
    Order(OrderChange<super::LieferbeginnBestaetigt>),
    Product(super::ProductTransition<super::LieferbeginnBestaetigt>),
}

impl EventPayload for MarketConfirmation {
    const TYPE: &'static str = super::LieferbeginnBestaetigt::TYPE;
}

#[derive(Serialize, schemars::JsonSchema)]
#[serde(untagged)]
#[schemars(extend("x-dataschemas" = serde_json::json!({"order@1":"urn:open-utility-stack:order:1"})))]
pub(crate) enum MarketRefusal {
    Order(OrderChange<super::LieferbeginnAbgelehnt>),
    /// The component of a contract that was not created from an order.
    Native(super::LieferbeginnAbgelehnt),
}

impl EventPayload for MarketRefusal {
    const TYPE: &'static str = super::LieferbeginnAbgelehnt::TYPE;
}

#[derive(Serialize, schemars::JsonSchema)]
#[serde(untagged)]
#[schemars(extend("x-dataschemas" = serde_json::json!({
    "order@1":"urn:open-utility-stack:order:1",
    "product-lifecycle@1":"urn:open-utility-stack:product-lifecycle:1"
})))]
pub(crate) enum MarketWithdrawal {
    Order(OrderChange<super::LieferbeginnStorniert>),
    /// The contract is `STORNIERT` as a whole: its product ends `cancelled`.
    Product(super::ProductTransition<super::LieferbeginnStorniert>),
    /// The component of a contract that was not created from an order.
    Native(super::LieferbeginnStorniert),
}

impl EventPayload for MarketWithdrawal {
    const TYPE: &'static str = super::LieferbeginnStorniert::TYPE;
}

pub(crate) trait MarketFact: EventPayload {
    type Envelope: EventPayload;
    fn order(change: OrderChange<Self>) -> Self::Envelope
    where
        Self: Sized;
}
impl MarketFact for super::LieferbeginnBestaetigt {
    type Envelope = MarketConfirmation;
    fn order(change: OrderChange<Self>) -> Self::Envelope {
        MarketConfirmation::Order(change)
    }
}
impl MarketFact for super::LieferbeginnAbgelehnt {
    type Envelope = MarketRefusal;
    fn order(change: OrderChange<Self>) -> Self::Envelope {
        MarketRefusal::Order(change)
    }
}
impl MarketFact for super::LieferbeginnStorniert {
    type Envelope = MarketWithdrawal;
    fn order(change: OrderChange<Self>) -> Self::Envelope {
        MarketWithdrawal::Order(change)
    }
}
pub(crate) fn market_order_event<P: MarketFact>(
    tenant: &str,
    order: &crate::pg::bestellungen::BestellungRow,
    components: &[crate::pg::VertragskomponenteRow],
    location: Option<&str>,
    cause: Option<&str>,
    fact: P,
) -> anyhow::Result<CloudEvent> {
    let points = order.items()?;
    let by_item: std::collections::HashMap<_, _> = components
        .iter()
        .filter_map(|k| k.order_item_id.as_deref().map(|id| (id, k)))
        .collect();
    let mut open = false;
    let mut delivered = 0;
    let mut items = Vec::with_capacity(points.len());
    for point in points {
        let component = by_item
            .get(point.id.as_str())
            .ok_or_else(|| anyhow::anyhow!("ordered item has no contract component"))?;
        let state = match component.status.as_str() {
            "BESTAETIGT" | "AKTIV" | "BEENDET" => {
                delivered += 1;
                OrderState::Completed
            }
            "ABGELEHNT" => OrderState::Failed,
            "STORNIERT" => OrderState::Cancelled,
            "ANGELEGT" | "ANGEMELDET" => {
                open = true;
                OrderState::InProgress
            }
            other => anyhow::bail!("unknown supply component state {other}"),
        };
        items.push(OrderItem {
            id: point.id,
            action: "add",
            product: Some(OrderId {
                id: component.vertrag_id,
            }),
            effective: matches!(state, OrderState::Completed)
                .then(|| super::lifecycle::EffectiveDate::from(component.lieferbeginn)),
            state,
        });
    }
    let state = if open {
        OrderState::InProgress
    } else if delivered == items.len() {
        OrderState::Completed
    } else if items
        .iter()
        .all(|item| matches!(item.state, OrderState::Cancelled))
    {
        OrderState::Cancelled
    } else if delivered == 0 {
        OrderState::Failed
    } else {
        OrderState::Partial
    };
    let reason = if items
        .iter()
        .any(|item| matches!(item.state, OrderState::Failed))
    {
        Some(OrderReason {
            code: ReasonCode::MarketRejected,
        })
    } else if matches!(state, OrderState::Cancelled) {
        Some(OrderReason {
            code: ReasonCode::Withdrawn,
        })
    } else if matches!(state, OrderState::Partial | OrderState::Failed) {
        Some(OrderReason {
            code: ReasonCode::Other,
        })
    } else {
        None
    };
    let change = OrderChange {
        profile: "order@1",
        client_reference: order.bestellreferenz.clone(),
        order: OrderId { id: order.id },
        state,
        items,
        reason,
        at: OffsetDateTime::now_utc().format(&time::format_description::well_known::Rfc3339)?,
        extensions: OrderExtensions {
            detail: NativeFact {
                event_type: P::TYPE,
                fact,
            },
            energy: location.map(|m| super::EnergyLocation {
                marktlokation: m.into(),
            }),
        },
    };
    let event = classify(
        CloudEvent::typed(
            mako_service::source("vertragd", tenant),
            order.bestellreferenz.as_str(),
            &P::order(change),
        )?
        .with_dataschema("urn:open-utility-stack:order:1"),
        tenant,
        order.id,
        order.id,
    );
    // Without an inbound event the order stays the cause `classify` names.
    Ok(match cause {
        Some(cause) => event.extension("causationid", cause),
        None => event,
    })
}
