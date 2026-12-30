//! `de.mako.feld.*` CloudEvents. The `data` of every one is the order as it
//! stands after the change, in the shape `GET /api/v1/feldauftraege/{id}`
//! answers with, so a subscriber never has to read the order back.
//!
//! Each is enqueued in the transaction of the change it announces.

use mako_service::{CloudEvent, EventPayload};
use serde::Serialize;

use crate::feld::model::Feldauftrag;

macro_rules! ereignis {
    ($($(#[$meta:meta])* $name:ident => $ty:path),+ $(,)?) => {
        $(
            $(#[$meta])*
            #[derive(Debug, Serialize, schemars::JsonSchema)]
            #[serde(transparent)]
            pub struct $name(Feldauftrag);

            impl EventPayload for $name {
                const TYPE: &'static str = $ty;
            }
        )+

        /// What happened to an order.
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum Anlass { $($name),+ }

        impl Anlass {
            fn event(self, tenant: &str, auftrag: Feldauftrag) -> Result<CloudEvent, serde_json::Error> {
                let source = mako_service::source("processd", tenant);
                let subject = auftrag.id.to_string();
                match self {
                    $(Self::$name => CloudEvent::typed(source, subject, &$name(auftrag))),+
                }
            }
        }

        /// The schema of every `de.mako.feld.*` payload.
        #[must_use]
        pub fn schemas() -> Vec<(&'static str, serde_json::Value)> {
            vec![$(mako_service::cloudevent::event_schema::<$name>()),+]
        }
    };
}

ereignis! {
    /// The `data` of `de.mako.feld.auftrag.angelegt`.
    Angelegt => mako_events::feld::AUFTRAG_ANGELEGT,
    /// The `data` of `de.mako.feld.auftrag.geaendert`.
    Geaendert => mako_events::feld::AUFTRAG_GEAENDERT,
    /// The `data` of `de.mako.feld.auftrag.storniert`.
    Storniert => mako_events::feld::AUFTRAG_STORNIERT,
    /// The `data` of `de.mako.feld.auftrag.erledigt`.
    Erledigt => mako_events::feld::AUFTRAG_ERLEDIGT,
    /// The `data` of `de.mako.feld.auftrag.gescheitert`.
    Gescheitert => mako_events::feld::AUFTRAG_GESCHEITERT,
    /// The `data` of `de.mako.feld.ergebnis.nach-storno`.
    ErgebnisNachStorno => mako_events::feld::ERGEBNIS_NACH_STORNO,
}

/// Announce `anlass` in the transaction that brought it about.
///
/// # Errors
///
/// Propagates database errors; the change is rolled back with it.
pub async fn melden(
    tx: &mut sqlx::PgConnection,
    tenant: &str,
    anlass: Anlass,
    auftrag: Feldauftrag,
) -> anyhow::Result<()> {
    mako_service::outbox::enqueue(tx, &anlass.event(tenant, auftrag)?).await?;
    Ok(())
}
