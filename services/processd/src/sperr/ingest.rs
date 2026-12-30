//! Reading makod's notices on the NB side of a Sperrprozess.
//!
//! makod owns the process: the order, its answer, the Stornierung and the
//! outcome. The queue follows the notices of all four, so an answer or a report
//! given at makod directly reads the same here as one given in this service.

use serde::Deserialize;
use time::OffsetDateTime;

use crate::sperr::model::{Arbeitszeit, OrderType, Sparte};
use crate::sperr::pg::{CreateOrderRequest, Treffpunkt};

/// What a notice says about an order of the queue.
#[derive(Debug)]
pub enum Notiz {
    /// ORDERS 17115 / 17117 arrived.
    Auftrag(Box<CreateOrderRequest>),
    /// ORDRSP 19116 went out.
    Bestaetigt { code: Option<String> },
    /// ORDRSP 19117 went out.
    Abgelehnt { code: Option<String> },
    /// ORDCHG 39000 arrived.
    StornierungEingegangen,
    /// The Stornierung was answered and the order stands.
    StornierungBeantwortet { code: Option<String> },
    /// ORDRSP 19128 went out: the order is withdrawn.
    Storniert { code: Option<String> },
    /// The outcome was reported; `None` when the act was not carried out.
    Gemeldet {
        completed_at: Option<OffsetDateTime>,
    },
}

/// The keys of makod's notices the queue reads (`de.mako.engine.process.*`,
/// `services/makod/events/`).
#[derive(Deserialize)]
struct Daten {
    malo_id: String,
    partner_mp_id: String,
    sparte: Sparte,
    outcome: Option<String>,
    antwortcode: Option<String>,
    #[serde(default, with = "time::serde::rfc3339::option")]
    completed_at: Option<OffsetDateTime>,
    #[serde(default, with = "time::serde::rfc3339::option")]
    document_date: Option<OffsetDateTime>,
    #[serde(default, with = "time::serde::rfc3339::option")]
    ausfuehrung_am: Option<OffsetDateTime>,
    #[serde(default, with = "time::serde::rfc3339::option")]
    fruehestens_am: Option<OffsetDateTime>,
    arbeitszeit: Option<PermittedHours>,
    #[serde(default)]
    treffpunkt: Treffpunkt,
    hinweis: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum PermittedHours {
    WorkingHours,
    IncludingOutsideWorkingHours,
}

/// What `event` says about an order of the queue, with the process it runs in.
///
/// `None` for every other event reaching the webhook. The LF's own side of a
/// Sperrprozess in a combined deployment runs under the same PIDs and names no
/// `own_role` „NB"; 17116 (Anfrage Sperrung, NB → MSB) is a question to the
/// Messstellenbetreiber and no order for this queue.
///
/// # Errors
///
/// The notice is about an order here and cannot be read.
#[must_use]
pub fn notiz(event: &serde_json::Value) -> Option<Result<(uuid::Uuid, Notiz), String>> {
    use mako_events::mako::{PROCESS_ANSWERED, PROCESS_COMPLETED, PROCESS_INITIATED};

    let data = &event["data"];
    if data["own_role"] != "NB" {
        return None;
    }
    let pid = u32::try_from(data["pid"].as_u64()?).ok()?;
    let stornierung = pid == mako_engine::sperrung_nb::STORNIERUNG_PID;
    let order_type = OrderType::from_pid(pid);
    if !stornierung && order_type.is_none() {
        return None;
    }
    let ce_type = event["type"].as_str()?;
    if !matches!(
        ce_type,
        PROCESS_INITIATED | PROCESS_ANSWERED | PROCESS_COMPLETED
    ) {
        return None;
    }

    Some((|| {
        let process_id = event["subject"]
            .as_str()
            .and_then(|s| s.parse::<uuid::Uuid>().ok())
            .ok_or("the notice requires its process UUID as subject")?;
        let data: Daten = Daten::deserialize(data).map_err(|e| format!("{ce_type}: {e}"))?;
        let code = data.antwortcode.clone();
        let notiz = match (ce_type, order_type) {
            (PROCESS_INITIATED, Some(order_type)) => {
                Notiz::Auftrag(Box::new(auftrag(data, order_type, process_id)?))
            }
            (PROCESS_INITIATED, None) => Notiz::StornierungEingegangen,
            (PROCESS_ANSWERED, Some(_)) => Notiz::Bestaetigt { code },
            (PROCESS_ANSWERED, None) => Notiz::StornierungBeantwortet { code },
            (_, _) => match data.outcome.as_deref() {
                Some("rejected") => Notiz::Abgelehnt { code },
                Some("cancelled") => Notiz::Storniert { code },
                Some("executed") => Notiz::Gemeldet {
                    completed_at: Some(
                        data.completed_at
                            .ok_or("an executed order requires completed_at")?,
                    ),
                },
                Some("failed" | "refused") => Notiz::Gemeldet { completed_at: None },
                other => return Err(format!("unknown outcome {other:?} of a market order")),
            },
        };
        Ok((process_id, notiz))
    })())
}

fn auftrag(
    data: Daten,
    order_type: OrderType,
    process_id: uuid::Uuid,
) -> Result<CreateOrderRequest, String> {
    match order_type {
        OrderType::Sperrung
            if data.ausfuehrung_am.is_some() == data.fruehestens_am.is_some()
                || data.arbeitszeit.is_some() =>
        {
            return Err("17115 requires exactly one execution date".into());
        }
        OrderType::Entsperrung
            if data.ausfuehrung_am.is_some()
                || data.fruehestens_am.is_some()
                || data.arbeitszeit.is_none() =>
        {
            return Err("17117 requires restoration hours".into());
        }
        _ => {}
    }
    Ok(CreateOrderRequest {
        malo_id: data.malo_id,
        lf_mp_id: data.partner_mp_id,
        sparte: data.sparte,
        order_type,
        process_id: Some(process_id.to_string()),
        beauftragt_at: data.document_date,
        ausfuehrung_am: data.ausfuehrung_am.map(mako_fristen::berlin_date),
        ausfuehrung_um: data.ausfuehrung_am,
        fruehestens_am: data.fruehestens_am.map(mako_fristen::berlin_date),
        arbeitszeit: data.arbeitszeit.map(|h| match h {
            PermittedHours::WorkingHours => Arbeitszeit::Innerhalb,
            PermittedHours::IncludingOutsideWorkingHours => Arbeitszeit::AuchAusserhalb,
        }),
        treffpunkt: Treffpunkt {
            land: data.treffpunkt.land.map(|c| c.to_uppercase()),
            ..data.treffpunkt
        },
        hinweis: data.hinweis,
        // An order from the market has no executing system yet; whichever takes
        // it attaches its reference afterwards.
        external_ref: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use mako_events::mako::{PROCESS_ANSWERED, PROCESS_COMPLETED, PROCESS_INITIATED};
    use serde_json::json;
    use time::macros::{date, datetime};

    const PROCESS: &str = "0b7c1e2a-0000-4000-8000-000000000001";

    fn ce(ce_type: &str, pid: u32, extra: serde_json::Value) -> serde_json::Value {
        let mut data = json!({
            "pid": pid,
            "sparte": "STROM",
            "own_role": "NB",
            "own_mp_id": "9900357000004",
            "partner_mp_id": "9900012345678",
            "malo_id": "51238696012",
        });
        data.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        json!({ "type": ce_type, "subject": PROCESS, "data": data })
    }

    fn order(pid: u32, extra: serde_json::Value) -> Result<CreateOrderRequest, String> {
        match notiz(&ce(PROCESS_INITIATED, pid, extra)).expect("a notice of the queue")? {
            (_, Notiz::Auftrag(req)) => Ok(*req),
            (_, other) => panic!("expected an order, got {other:?}"),
        }
    }

    #[test]
    fn a_sperrauftrag_becomes_a_work_order_with_its_hour() {
        let req = order(
            17115,
            json!({
                "document_date": "2026-08-10T08:00:00Z",
                "ausfuehrung_am": "2026-08-31T22:30:00Z",
            }),
        )
        .unwrap();
        assert_eq!(req.beauftragt_at, Some(datetime!(2026-08-10 08:00 UTC)));
        assert_eq!(req.order_type, OrderType::Sperrung);
        assert_eq!(req.sparte, Sparte::Strom);
        assert_eq!(req.lf_mp_id, "9900012345678");
        assert_eq!(
            req.ausfuehrung_am,
            Some(date!(2026 - 09 - 01)),
            "a German calendar date, not the UTC one"
        );
        assert_eq!(
            req.ausfuehrung_um,
            Some(datetime!(2026-08-31 22:30 UTC)),
            "a Gerichtsvollzieher waits at an hour"
        );
        assert_eq!(
            req.process_id.as_deref(),
            Some(PROCESS),
            "the outcome is reported into the process the ORDERS opened"
        );
        assert!(req.validate().is_ok());
    }

    #[test]
    fn a_gas_entsperrauftrag_carries_its_sparte_and_hours() {
        let req = order(
            17117,
            json!({ "sparte": "GAS", "arbeitszeit": "including_outside_working_hours" }),
        )
        .unwrap();
        assert_eq!(req.sparte, Sparte::Gas);
        assert_eq!(req.order_type, OrderType::Entsperrung);
        assert_eq!(req.arbeitszeit, Some(Arbeitszeit::AuchAusserhalb));
    }

    #[test]
    fn market_work_requires_the_timing_for_its_operation() {
        let at = "2026-09-01T08:00:00Z";
        for (pid, data) in [
            (17115, json!({})),
            (17115, json!({ "ausfuehrung_am": at, "fruehestens_am": at })),
            (17115, json!({ "ausfuehrung_am": "2026-09-01x" })),
            (17115, json!({ "fruehestens_am": 3 })),
            (17117, json!({})),
            (17117, json!({ "arbeitszeit": "typo" })),
            (
                17117,
                json!({ "arbeitszeit": "working_hours", "ausfuehrung_am": at }),
            ),
        ] {
            assert!(order(pid, data.clone()).is_err(), "{pid} {data}");
        }
    }

    #[test]
    fn a_market_order_requires_its_process_id_to_deduplicate_delivery() {
        for missing in [serde_json::Value::Null, json!("invalid")] {
            let mut event = ce(
                PROCESS_INITIATED,
                17115,
                json!({ "fruehestens_am": "2026-09-01T00:00:00Z" }),
            );
            event["subject"] = missing;
            assert!(notiz(&event).unwrap().is_err());
        }
    }

    /// The Anfrage Sperrung is a question to the MSB, a Lieferbeginn is another
    /// process, and the LF's own side of a Sperrung runs under the same PID.
    #[test]
    fn other_processes_and_the_lfs_side_are_not_the_queues() {
        assert!(notiz(&ce(PROCESS_INITIATED, 17116, json!({}))).is_none());
        assert!(notiz(&ce(PROCESS_INITIATED, 55001, json!({}))).is_none());
        assert!(notiz(&ce(PROCESS_COMPLETED, 17115, json!({ "own_role": "LF" }))).is_none());
        assert!(notiz(&ce(PROCESS_COMPLETED, 17115, json!({ "own_role": null }))).is_none());
        assert!(notiz(&ce("de.mako.engine.process.failed", 17115, json!({}))).is_none());
    }

    #[test]
    fn every_later_notice_is_read_with_its_code() {
        let read = |ce_type, pid, extra| notiz(&ce(ce_type, pid, extra)).unwrap().unwrap().1;
        assert!(matches!(
            read(PROCESS_ANSWERED, 17115, json!({ "antwortcode": "A08" })),
            Notiz::Bestaetigt { code: Some(c) } if c == "A08"
        ));
        assert!(matches!(
            read(PROCESS_COMPLETED, 17115, json!({ "outcome": "rejected", "antwortcode": "A06" })),
            Notiz::Abgelehnt { code: Some(c) } if c == "A06"
        ));
        assert!(matches!(
            read(PROCESS_INITIATED, 39000, json!({})),
            Notiz::StornierungEingegangen
        ));
        assert!(matches!(
            read(PROCESS_ANSWERED, 39000, json!({ "antwortcode": "A05" })),
            Notiz::StornierungBeantwortet { code: Some(c) } if c == "A05"
        ));
        assert!(matches!(
            read(PROCESS_COMPLETED, 17115, json!({ "outcome": "cancelled", "antwortcode": "A03" })),
            Notiz::Storniert { code: Some(c) } if c == "A03"
        ));
        assert!(matches!(
            read(
                PROCESS_COMPLETED,
                17117,
                json!({
                    "outcome": "executed", "completed_at": "2026-09-01T08:00:00Z"
                })
            ),
            Notiz::Gemeldet {
                completed_at: Some(_)
            }
        ));
        assert!(matches!(
            read(PROCESS_COMPLETED, 17115, json!({ "outcome": "refused" })),
            Notiz::Gemeldet { completed_at: None }
        ));
        for bad in [
            json!({ "outcome": "executed" }),
            json!({ "outcome": "new" }),
            json!({}),
        ] {
            assert!(notiz(&ce(PROCESS_COMPLETED, 17115, bad)).unwrap().is_err());
        }
    }

    /// `SG2 NAD+Z24`. Without it the queue names the Marktlokation to disconnect
    /// and not where the technician has to go.
    #[test]
    fn the_treffpunkt_survives_the_hop() {
        let req = order(
            17115,
            json!({
                "fruehestens_am": "2026-09-03T08:00:00Z",
                "treffpunkt": {
                    "strasse": "Musterstraße 12",
                    "plz": "10115",
                    "ort": "Berlin",
                    "land": "de",
                    "hinweis": "Zählerschrank im Hof",
                },
                "hinweis": "Hund im Garten",
            }),
        )
        .unwrap();
        assert_eq!(req.fruehestens_am, Some(date!(2026 - 09 - 03)));
        assert_eq!(req.ausfuehrung_um, None);
        assert_eq!(req.treffpunkt.ort.as_deref(), Some("Berlin"));
        assert_eq!(
            req.treffpunkt.land.as_deref(),
            Some("DE"),
            "NAD 3207 is upper-case, and the CHECK holds it to that"
        );
        assert_eq!(req.hinweis.as_deref(), Some("Hund im Garten"));
        assert!(req.validate().is_ok());
    }
}
