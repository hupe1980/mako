//! The market orders a visit is owed on: makod's notices on an Auftrag
//! Änderung der Technik (ORDERS 17011) this deployment's MSB confirmed.
//!
//! The confirmation (ORDRSP 19005) opens the order, not the Auftrag: before
//! it, nothing is owed and nobody may be sent.

use mako_service::market_reference::MarketReference;
use mako_service::{ApiError, ApiResult};
use serde::Deserialize;
use sqlx::PgPool;
use time::Date;
use uuid::Uuid;

use crate::feld::model::{Art, Einsatzort, Feldzeitraum, Rolle, Sparte};
use crate::feld::pg::{self, Markt, Neu, Vermerkt};

/// What a notice says about a visit.
#[derive(Debug)]
pub enum Notiz {
    Auftrag(Box<Neu>),
    Ausgang {
        process_id: Uuid,
        erledigt: bool,
        besuch_am: Option<Date>,
    },
}

/// The keys read off `de.mako.engine.process.answered` / `.completed`.
#[derive(Deserialize)]
struct Daten {
    partner_mp_id: String,
    market_reference: MarketReference,
    melo_id: Option<String>,
    #[serde(default)]
    produkte: Vec<String>,
    fruehestens_am: Option<Date>,
    spaetestens_am: Option<Date>,
    outcome: Option<String>,
    besuch_am: Option<Date>,
}

/// What `event` says about a visit; `None` for every other event.
#[must_use]
pub fn notiz(event: &serde_json::Value) -> Option<Result<Notiz, String>> {
    let data = &event["data"];
    let ce_type = event["type"].as_str()?;
    if data["own_role"] != "MSB"
        || !data["pid"].as_u64().is_some_and(|pid| {
            mako_wim::technik_aenderung::RECEIVE_ORDERS_PIDS
                .iter()
                .any(|p| u64::from(*p) == pid)
        })
        || !matches!(
            ce_type,
            mako_events::mako::PROCESS_ANSWERED | mako_events::mako::PROCESS_COMPLETED
        )
        // A refused Auftrag never became a visit.
        || data["outcome"] == "rejected"
    {
        return None;
    }
    Some((|| {
        let process_id = event["subject"]
            .as_str()
            .and_then(|s| s.parse::<Uuid>().ok())
            .ok_or("the notice requires its process UUID as subject")?;
        let data = Daten::deserialize(data).map_err(|e| format!("{ce_type}: {e}"))?;
        if ce_type == mako_events::mako::PROCESS_COMPLETED {
            let erledigt = match data.outcome.as_deref() {
                Some("executed") => true,
                Some("failed") => false,
                other => return Err(format!("unknown outcome {other:?} of a 17011")),
            };
            return Ok(Notiz::Ausgang {
                process_id,
                erledigt,
                besuch_am: data.besuch_am,
            });
        }
        if data.melo_id.is_none() || data.spaetestens_am.is_none() {
            return Err("a confirmed 17011 names its Messlokation and its period".into());
        }
        Ok(Notiz::Auftrag(Box::new(Neu {
            art: Art::Technikaenderung,
            rolle: Rolle::Msb,
            sparte: Sparte::Strom,
            einsatzort: Einsatzort {
                melo_id: data.melo_id,
                ..Einsatzort::default()
            },
            zeitraum: Feldzeitraum {
                fruehestens_am: data.fruehestens_am,
                spaetestens_am: data.spaetestens_am,
                quelle: Some(format!(
                    "Auftrag {} vom {} (ORDERS 17011), bestätigt",
                    data.market_reference.document, data.market_reference.sender.role
                )),
            },
            beschreibung: None,
            external_ref: None,
            markt: Some(Markt {
                process_id,
                partner_mp_id: data.partner_mp_id,
                auftragsreferenz: data.market_reference.document,
                produkte: data.produkte,
            }),
        })))
    })())
}

/// Take a notice; `false` when it is about no visit.
///
/// # Errors
///
/// `422` for a notice that cannot be read; `503` for an outcome that overtook
/// its confirmation, and `5xx` for a store failure, so the fan-out redelivers.
pub async fn ingest(pool: &PgPool, tenant: &str, event: &serde_json::Value) -> ApiResult<bool> {
    let Some(notiz) = notiz(event)
        .transpose()
        .map_err(|e| ApiError::unprocessable(e).with_code("feldauftrag_ungueltig"))?
    else {
        return Ok(false);
    };
    match notiz {
        Notiz::Auftrag(neu) => {
            if let Some(auftrag) = pg::anlegen(pool, tenant, &neu)
                .await
                .map_err(anyhow::Error::from)?
            {
                tracing::info!(auftrag = %auftrag.id, "processd feld: a confirmed 17011 is field work");
            }
        }
        Notiz::Ausgang {
            process_id,
            erledigt,
            besuch_am,
        } => {
            if pg::ausgang_vom_markt(pool, tenant, process_id, erledigt, besuch_am).await?
                == Vermerkt::KeinAuftrag
            {
                return Err(ApiError::unavailable(format!(
                    "no Feldauftrag runs in process {process_id} yet"
                )));
            }
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use mako_events::mako::{PROCESS_ANSWERED, PROCESS_COMPLETED, PROCESS_INITIATED};
    use serde_json::json;

    fn ce(ce_type: &str, extra: serde_json::Value) -> serde_json::Value {
        let mut data = json!({
            "pid": 17011, "sparte": "STROM", "own_role": "MSB",
            "own_mp_id": "9900555000005", "partner_mp_id": "9900357000004",
            "answer_context": "owed", "document_number": "TECH-4711", "melo_id": "DE00056266802AO6G56M11SN51G21M24S",
            "produkte": ["9991000002305"],
            "fruehestens_am": "2027-01-11", "spaetestens_am": "2027-01-15",
            "market_reference": {
                "document": "TECH-4711", "direction": "inbound", "pruefidentifikator": "17011",
                "sender": { "id": "9900357000004", "role": "NB" },
                "receiver": { "id": "9900555000005", "role": "MSB" },
            },
        });
        data.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        json!({ "type": ce_type, "subject": "0b7c1e2a-0000-4000-8000-000000000001", "data": data })
    }

    #[test]
    fn only_the_confirmation_sends_somebody() {
        assert!(notiz(&ce(PROCESS_INITIATED, json!({}))).is_none());
        assert!(notiz(&ce(PROCESS_COMPLETED, json!({ "outcome": "rejected" }))).is_none());
        let Some(Ok(Notiz::Auftrag(neu))) = notiz(&ce(PROCESS_ANSWERED, json!({}))) else {
            panic!("a confirmed 17011 is a visit");
        };
        assert_eq!(neu.markt.unwrap().auftragsreferenz, "TECH-4711");
        assert_eq!(
            neu.zeitraum.quelle.as_deref(),
            Some("Auftrag TECH-4711 vom NB (ORDERS 17011), bestätigt")
        );
    }

    /// The Besteller's own copy of the process names another role.
    #[test]
    fn the_ordering_side_and_other_processes_owe_no_visit() {
        assert!(notiz(&ce(PROCESS_ANSWERED, json!({ "own_role": "NB" }))).is_none());
        assert!(notiz(&ce(PROCESS_ANSWERED, json!({ "pid": 17115 }))).is_none());
    }

    #[test]
    fn an_order_without_a_place_or_a_period_is_refused() {
        for hole in ["melo_id", "spaetestens_am"] {
            assert!(
                notiz(&ce(PROCESS_ANSWERED, json!({ hole: null })))
                    .unwrap()
                    .is_err()
            );
        }
        assert!(notiz(&ce(PROCESS_COMPLETED, json!({}))).unwrap().is_err());
    }
}
