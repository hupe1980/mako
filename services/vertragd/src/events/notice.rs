//! Product terms that change while supply retains its lifecycle state.

use super::{
    AblaufAnkuendigung, AutoerneuerungAnkuendigung, EffectiveDate, EnergyLocation,
    PreisaenderungAnkuendigung, ProductExtensions, SupplyProduct, SupplySector,
};
use crate::{
    dokumente::PassThrough,
    events::{self, order::NativeFact},
    pg,
};
use mako_service::{CloudEvent, EventPayload};
use serde::Serialize;
use uuid::Uuid;

pub(crate) trait NoticeFact: EventPayload {
    const NOTICE: &'static str;
    #[must_use = "enqueue the notice in the business transaction"]
    fn envelope(id: Uuid, tenant: &str, notice: Notice<Self>) -> serde_json::Result<CloudEvent>
    where
        Self: Sized,
    {
        events::typed_event(id, tenant, &notice)
    }
}
impl NoticeFact for PreisaenderungAnkuendigung {
    const NOTICE: &'static str = "price-change";
}
impl NoticeFact for AutoerneuerungAnkuendigung {
    const NOTICE: &'static str = "renewed";
}
impl NoticeFact for AblaufAnkuendigung {
    const NOTICE: &'static str = "term-ends";
    fn envelope(id: Uuid, tenant: &str, notice: Notice<Self>) -> serde_json::Result<CloudEvent> {
        Ok(
            events::typed_event(id, tenant, &ExpiryNotice::Term(notice))?
                .with_dataschema("urn:open-utility-stack:product-notice:1"),
        )
    }
}

#[derive(Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(extend("if" = serde_json::json!({"properties":{"notice":{"const":"price-change"}}}),
    "else" = serde_json::json!({"not":{"required":["pass_through"]}})))]
pub(crate) struct Notice<P: NoticeFact> {
    #[schemars(extend("const" = "product-notice@1"))]
    profile: &'static str,
    product: SupplyProduct,
    #[schemars(extend("const" = P::NOTICE))]
    notice: &'static str,
    effective: EffectiveDate,
    sector: SupplySector,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(extend("type" = "array", "minItems" = 1, "uniqueItems" = true))]
    pass_through: Option<Vec<PassThrough>>,
    extensions: ProductExtensions<NativeFact<P>>,
}

impl<P: NoticeFact> EventPayload for Notice<P> {
    const TYPE: &'static str = P::TYPE;
    const DATASCHEMA: Option<&'static str> = Some("urn:open-utility-stack:product-notice:1");
}

#[derive(Serialize, schemars::JsonSchema)]
#[serde(untagged)]
#[schemars(extend("x-dataschemas" = serde_json::json!({"product-notice@1":"urn:open-utility-stack:product-notice:1"})))]
pub(crate) enum ExpiryNotice {
    Term(Notice<AblaufAnkuendigung>),
    Local(AblaufAnkuendigung),
}

impl EventPayload for ExpiryNotice {
    const TYPE: &'static str = AblaufAnkuendigung::TYPE;
}

#[must_use = "enqueue the notice in the business transaction"]
pub(crate) async fn notice_event<P: NoticeFact>(
    tx: &mut sqlx::PgConnection,
    tenant: &str,
    id: Uuid,
    effective: time::Date,
    component: Option<(&str, Option<&str>)>,
    pass_through: Vec<PassThrough>,
    fact: P,
) -> anyhow::Result<CloudEvent> {
    let contract = pg::vertraege::vertragsbezug(&mut *tx, id, tenant).await?;
    let (sector, location) = if let Some((sparte, malo)) = component {
        (
            SupplySector::from_sparten(&[sparte.to_string()]),
            malo.map(str::to_owned),
        )
    } else {
        let points = pg::list_komponenten(&mut *tx, id).await?;
        let location = points
            .first()
            .and_then(|p| p.malo_id.clone())
            .filter(|m| points.iter().all(|p| p.malo_id.as_ref() == Some(m)));
        (
            SupplySector::from_sparten(
                &points.iter().map(|p| p.sparte.clone()).collect::<Vec<_>>(),
            ),
            location,
        )
    };
    let notice = Notice {
        profile: "product-notice@1",
        product: SupplyProduct {
            id,
            number: contract.vertrags_nr,
        },
        notice: P::NOTICE,
        effective: effective.into(),
        sector,
        pass_through: (!pass_through.is_empty()).then_some(pass_through),
        extensions: ProductExtensions {
            detail: NativeFact {
                event_type: P::TYPE,
                fact,
            },
            energy: location.map(|marktlokation| EnergyLocation { marktlokation }),
        },
    };
    Ok(P::envelope(id, tenant, notice)?.with_partition_key(id.to_string()))
}
