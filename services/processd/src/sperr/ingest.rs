//! Turning an inbound `de.mako.engine.process.initiated` into a work order.
//!
//! A qualified 17115/17117 announcement supplies the original process UUID,
//! MaLo, ordering LF and execution instructions for the field team.

use crate::sperr::model::{Arbeitszeit, OrderType};
use crate::sperr::pg::{CreateOrderRequest, Treffpunkt};

/// Build a work order from a `de.mako.engine.process.initiated` CloudEvent.
///
/// Returns `None` when the event is not an executable
/// Sperr-/Entsperrauftrag. Most events reaching the webhook are other process
/// kinds, and 17116 (Anfrage Sperrung, NB→MSB) is a question the NB asks the
/// Messstellenbetreiber rather than an order for this queue.
#[must_use]
pub fn order_from_process_initiated(
    event: &serde_json::Value,
) -> Option<Result<CreateOrderRequest, &'static str>> {
    if event.get("type").and_then(serde_json::Value::as_str)?
        != mako_events::mako::PROCESS_INITIATED
    {
        return None;
    }
    let data = &event["data"];
    let pid = u32::try_from(
        event
            .get("makopid")
            .or_else(|| data.get("pid"))
            .and_then(serde_json::Value::as_u64)?,
    )
    .ok()?;
    let order_type = OrderType::from_pid(pid)?;

    Some(parse_order(event, data, order_type))
}

fn parse_order(
    event: &serde_json::Value,
    data: &serde_json::Value,
    order_type: OrderType,
) -> Result<CreateOrderRequest, &'static str> {
    let malo_id = str_at(data, "malo_id").ok_or("missing malo_id on market order")?;
    // The ordering LF. `sender` is what the adapter surfaces for an inbound
    // message; `lf_mp_id` is the explicit spelling.
    let lf_mp_id = str_at(data, "lf_mp_id")
        .or_else(|| str_at(data, "sender"))
        .ok_or("missing LF sender on market order")?;
    // The subject of a process.initiated is the makod process id — the handle
    // the IFTSTA 21039 has to be reported into.
    let process_id = event["subject"]
        .as_str()
        .and_then(|s| uuid::Uuid::parse_str(s).ok())
        .ok_or("the market order requires its process UUID as subject")?;

    let ausfuehrung_am = date_at(data, "ausfuehrung_am")?;
    let fruehestens_am = date_at(data, "fruehestens_am")?;
    let arbeitszeit = match data
        .get("arbeitszeit")
        .filter(|v| !v.is_null())
        .map(serde_json::Value::as_str)
    {
        Some(Some("Z53" | "innerhalb")) => Some(Arbeitszeit::Innerhalb),
        Some(Some("Z54" | "auch_ausserhalb")) => Some(Arbeitszeit::AuchAusserhalb),
        Some(_) => return Err("invalid arbeitszeit on market order"),
        None => None,
    };
    match order_type {
        OrderType::Sperrung
            if (ausfuehrung_am.is_some() == fruehestens_am.is_some()) || arbeitszeit.is_some() =>
        {
            return Err("17115 requires exactly one execution date");
        }
        OrderType::Entsperrung
            if ausfuehrung_am.is_some() || fruehestens_am.is_some() || arbeitszeit.is_none() =>
        {
            return Err("17117 requires restoration hours");
        }
        _ => {}
    }
    let treffpunkt = data.get("treffpunkt");
    Ok(CreateOrderRequest {
        malo_id,
        lf_mp_id,
        order_type,
        process_id: Some(process_id.to_string()),
        ausfuehrung_am,
        fruehestens_am,
        arbeitszeit,
        treffpunkt: treffpunkt.map_or_else(Treffpunkt::default, |t| Treffpunkt {
            hinweis: str_at(t, "hinweis"),
            strasse: str_at(t, "strasse"),
            plz: str_at(t, "plz"),
            ort: str_at(t, "ort"),
            land: str_at(t, "land").map(|c| c.to_uppercase()),
        }),
        hinweis: str_at(data, "hinweis"),
        // An order from the market has no executing system yet; whichever takes
        // it attaches its reference afterwards.
        external_ref: None,
    })
}

fn str_at(v: &serde_json::Value, key: &str) -> Option<String> {
    v.get(key)
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// Parse a date field, accepting both `CCYYMMDD` (as EDIFACT carries it) and
/// ISO `YYYY-MM-DD` (as an adapter usually normalises it).
fn date_at(v: &serde_json::Value, key: &'static str) -> Result<Option<time::Date>, &'static str> {
    let Some(value) = v.get(key).filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let error = match key {
        "ausfuehrung_am" => "invalid ausfuehrung_am on market order",
        _ => "invalid fruehestens_am on market order",
    };
    let raw = value.as_str().ok_or(error)?;
    let parsed = time::Date::parse(raw, time::macros::format_description!("[year][month][day]"))
        .or_else(|_| {
            time::Date::parse(
                raw,
                time::macros::format_description!("[year]-[month]-[day]"),
            )
        })
        .or_else(|_| {
            time::OffsetDateTime::parse(raw, &time::format_description::well_known::Rfc3339)
                .map(mako_fristen::berlin_date)
        });
    parsed.map(Some).map_err(|_| error)
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::date;

    fn ce(pid: u64, extra: serde_json::Value) -> serde_json::Value {
        let mut data = serde_json::json!({
            "malo_id": "51238696012",
            "lf_mp_id": "9900012345678",
        });
        if let (Some(d), Some(e)) = (data.as_object_mut(), extra.as_object()) {
            for (k, v) in e {
                d.insert(k.clone(), v.clone());
            }
        }
        serde_json::json!({
            "type": mako_events::mako::PROCESS_INITIATED,
            "subject": "0b7c1e2a-0000-4000-8000-000000000001",
            "makopid": pid,
            "data": data,
        })
    }

    #[test]
    fn a_sperrauftrag_becomes_a_work_order() {
        let req = order_from_process_initiated(&ce(
            17115,
            serde_json::json!({ "ausfuehrung_am": "20260901" }),
        ))
        .expect("17115 is a Sperrauftrag")
        .expect("valid order");
        assert_eq!(req.order_type, OrderType::Sperrung);
        assert_eq!(req.malo_id, "51238696012");
        assert_eq!(req.ausfuehrung_am, Some(date!(2026 - 09 - 01)));
        assert_eq!(req.fruehestens_am, None);
        assert_eq!(
            req.process_id.as_deref(),
            Some("0b7c1e2a-0000-4000-8000-000000000001"),
            "the IFTSTA has to be reported into the process the ORDERS spawned"
        );
    }

    #[test]
    fn an_entsperrauftrag_carries_its_arbeitszeit() {
        // IMD+7081 is a Muss on the 17117: it is how the LF asks (and pays) for
        // the out-of-hours reconnection §41f Abs. 7 EnWG can require.
        let req =
            order_from_process_initiated(&ce(17117, serde_json::json!({ "arbeitszeit": "Z54" })))
                .expect("17117 is an Entsperrauftrag")
                .expect("valid order");
        assert_eq!(req.order_type, OrderType::Entsperrung);
        assert_eq!(req.arbeitszeit, Some(Arbeitszeit::AuchAusserhalb));
    }

    #[test]
    fn market_work_requires_the_timing_for_its_operation() {
        for (pid, data) in [
            (17115, serde_json::json!({})),
            (
                17115,
                serde_json::json!({"ausfuehrung_am":"2026-09-01","fruehestens_am":"2026-09-02"}),
            ),
            (17117, serde_json::json!({})),
            (17117, serde_json::json!({"arbeitszeit":"typo"})),
            (
                17117,
                serde_json::json!({"arbeitszeit":"Z53","ausfuehrung_am":"2026-09-01"}),
            ),
        ] {
            assert!(
                order_from_process_initiated(&ce(pid, data))
                    .unwrap()
                    .is_err()
            );
        }
    }

    #[test]
    fn anfrage_sperrung_is_not_queued_for_the_field_team() {
        // 17116 is NB→MSB: "is the meter reachable?". Queuing it would put a
        // question in front of a technician as though it were an order.
        assert!(order_from_process_initiated(&ce(17116, serde_json::json!({}))).is_none());
    }

    #[test]
    fn other_process_kinds_are_ignored() {
        assert!(order_from_process_initiated(&ce(55001, serde_json::json!({}))).is_none());
        let wrong_type = serde_json::json!({
            "type": "de.mako.engine.process.completed",
            "makopid": 17115,
            "data": { "malo_id": "51238696012", "lf_mp_id": "9900012345678" },
        });
        assert!(order_from_process_initiated(&wrong_type).is_none());
    }

    #[test]
    fn an_event_without_a_malo_is_refused() {
        let no_malo = serde_json::json!({
            "type": mako_events::mako::PROCESS_INITIATED,
            "makopid": 17115,
            "data": { "lf_mp_id": "9900012345678" },
        });
        assert!(order_from_process_initiated(&no_malo).unwrap().is_err());
    }

    #[test]
    fn a_market_order_requires_its_process_id_to_deduplicate_delivery() {
        for missing in [serde_json::Value::Null, serde_json::json!("invalid")] {
            let mut event = ce(17115, serde_json::json!({"ausfuehrung_am":"2026-09-01"}));
            event["subject"] = missing;
            assert!(order_from_process_initiated(&event).unwrap().is_err());
        }
    }

    #[test]
    fn a_malformed_date_cannot_turn_a_scheduled_market_order_into_an_undated_order() {
        for key in ["ausfuehrung_am", "fruehestens_am"] {
            for malformed in [
                serde_json::json!("2026-09-01x"),
                serde_json::json!(""),
                serde_json::json!(3),
            ] {
                let req = ce(17115, serde_json::json!({key: malformed}));
                assert!(order_from_process_initiated(&req).unwrap().is_err());
            }
        }
        let req = ce(
            17115,
            serde_json::json!({"ausfuehrung_am":"2026-08-31T22:30:00Z"}),
        );
        assert_eq!(
            order_from_process_initiated(&req)
                .unwrap()
                .unwrap()
                .ausfuehrung_am,
            Some(date!(2026 - 09 - 01))
        );
    }

    #[test]
    fn the_treffpunkt_survives_the_hop() {
        // SG2 NAD+Z24. Without it the queue names the Marktlokation to
        // disconnect and not where the technician has to go.
        let req = order_from_process_initiated(&ce(
            17115,
            serde_json::json!({
                "fruehestens_am": "2026-09-03",
                "treffpunkt": {
                    "strasse": "Musterstraße 12",
                    "plz": "10115",
                    "ort": "Berlin",
                    "land": "de",
                    "hinweis": "Zählerschrank im Hof",
                },
                "hinweis": "Hund im Garten",
            }),
        ))
        .expect("17115")
        .expect("valid order");
        assert_eq!(req.fruehestens_am, Some(date!(2026 - 09 - 03)));
        assert_eq!(req.treffpunkt.ort.as_deref(), Some("Berlin"));
        assert_eq!(
            req.treffpunkt.land.as_deref(),
            Some("DE"),
            "NAD 3207 is upper-case; normalising here keeps the CHECK constraint \
             from rejecting a well-formed message over letter case"
        );
        assert_eq!(req.hinweis.as_deref(), Some("Hund im Garten"));
        assert!(req.validate().is_ok());
    }

    #[test]
    fn a_datetime_dtm_is_truncated_to_its_date() {
        let req = order_from_process_initiated(&ce(
            17115,
            serde_json::json!({ "ausfuehrung_am": "2026-09-01T06:00:00Z" }),
        ))
        .expect("17115")
        .expect("valid order");
        assert_eq!(req.ausfuehrung_am, Some(date!(2026 - 09 - 01)));
    }
}
