//! Profile events follow the effect recorded for the Widerruf.
use super::{lifecycle::*, order};
use mako_service::{CloudEvent, EventPayload};
use serde::Serialize;

impl order::CheckoutFact for WiderrufEingegangen {
    const STATE: order::OrderState = order::OrderState::Cancelled;
    fn order(&self) -> (uuid::Uuid, &str) {
        (self.bestellung_id, &self.bestellreferenz)
    }
}

/// The order is withdrawn before supply starts.
#[derive(Serialize, schemars::JsonSchema)]
#[serde(transparent)]
pub(super) struct Cancelled(WiderrufEingegangen);

/// Supply has started and continues until the recorded end date.
#[derive(Serialize, schemars::JsonSchema)]
#[serde(transparent)]
pub(super) struct Ending(WiderrufEingegangen);

impl EventPayload for Cancelled {
    const TYPE: &'static str = WiderrufEingegangen::TYPE;
}
impl EventPayload for Ending {
    const TYPE: &'static str = WiderrufEingegangen::TYPE;
}
impl LifecycleFact for Cancelled {
    const STATE: &'static str = "cancelled";
    fn reason(&self) -> Option<ProductReason> {
        Some(ProductReason {
            code: ReasonCode::Withdrawn,
        })
    }
}
impl LifecycleFact for Ending {
    const STATE: &'static str = "pendingTerminate";
    fn reason(&self) -> Option<ProductReason> {
        Some(ProductReason {
            code: ReasonCode::Withdrawn,
        })
    }
}

#[derive(Serialize, schemars::JsonSchema)]
#[serde(untagged)]
#[schemars(extend("x-dataschemas" = serde_json::json!({
    "order@1": "urn:open-utility-stack:order:1",
    "product-lifecycle@1": "urn:open-utility-stack:product-lifecycle:1"
}), "allOf" = serde_json::json!([{"if":{"not":{"required":["profile"]}},
"then":{"properties":{"widerruf":{"properties":{"rechtzeitig":{"const":false},"wirkung":{"type":"null"}}}}}}])))]
pub(super) enum Outcome {
    Late(WiderrufEingegangen),
    Order(order::OrderChange<WiderrufEingegangen>),
    Cancelled(ProductTransition<Cancelled>),
    Ending(ProductTransition<Ending>),
}

impl EventPayload for Outcome {
    const TYPE: &'static str = WiderrufEingegangen::TYPE;
}

impl Outcome {
    fn event(
        self,
        tenant: &str,
        order: &crate::pg::bestellungen::BestellungRow,
        withdrawal: &crate::pg::bestellungen::WiderrufRow,
    ) -> anyhow::Result<CloudEvent> {
        let product = matches!(&self, Self::Cancelled(_) | Self::Ending(_));
        let schema = match &self {
            Self::Late(_) => mako_service::cloudevent::schema_url(Self::TYPE),
            Self::Order(_) => "urn:open-utility-stack:order:1".to_owned(),
            _ => "urn:open-utility-stack:product-lifecycle:1".to_owned(),
        };
        let (subject, partition) = if product {
            let id = withdrawal
                .vertrag_id
                .ok_or_else(|| anyhow::anyhow!("withdrawal has no contract"))?;
            (id.to_string(), id)
        } else {
            (order.bestellreferenz.clone(), order.id)
        };
        let event = CloudEvent::typed(mako_service::source("vertragd", tenant), subject, &self)?
            .with_dataschema(schema);
        Ok(order::classify(event, tenant, partition, order.id)
            .extension("causationid", withdrawal.id.to_string()))
    }
}

pub(crate) async fn withdrawal_events(
    tx: &mut sqlx::PgConnection,
    tenant: &str,
    order: &crate::pg::bestellungen::BestellungRow,
    w: &crate::pg::bestellungen::WiderrufRow,
    previous: Option<PreviousState>,
    fact: WiderrufEingegangen,
) -> anyhow::Result<Vec<CloudEvent>> {
    if !w.rechtzeitig {
        anyhow::ensure!(w.wirkung.is_none(), "late withdrawal has a recorded effect");
        return Ok(vec![Outcome::Late(fact).event(tenant, order, w)?]);
    }
    let mut events = Vec::new();
    let effect = w.wirkung.as_deref();
    if matches!(effect, Some("BESTELLUNG_GESCHLOSSEN" | "STORNIERT")) {
        let points = order.items()?;
        let location = match points.as_slice() {
            [point] => point.malo_id.as_deref(),
            _ => None,
        };
        let change = order::change(
            &points,
            w.eingegangen_am,
            location,
            w.vertrag_id,
            fact.clone(),
        )?;
        events.push(Outcome::Order(change).event(tenant, order, w)?);
    }
    if effect == Some("BESTELLUNG_GESCHLOSSEN") {
        return Ok(events);
    }
    let id = w
        .vertrag_id
        .ok_or_else(|| anyhow::anyhow!("withdrawal has no contract"))?;
    let previous =
        previous.ok_or_else(|| anyhow::anyhow!("withdrawal lacks previous product state"))?;
    let change = match effect {
        Some("STORNIERT") => Outcome::Cancelled(
            product_transition(
                tx,
                tenant,
                id,
                mako_fristen::berlin_date(w.eingegangen_am),
                previous,
                Cancelled(fact),
            )
            .await?,
        ),
        Some("LIEFERENDE") => Outcome::Ending(
            product_transition(
                tx,
                tenant,
                id,
                w.lieferende
                    .ok_or_else(|| anyhow::anyhow!("withdrawal has no Lieferende"))?,
                previous,
                Ending(fact),
            )
            .await?,
        ),
        _ => anyhow::bail!("unsupported withdrawal effect"),
    };
    events.push(change.event(tenant, order, w)?);
    Ok(events)
}
