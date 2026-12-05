//! Addressed reading complaints (ORDERS AHB 1.1b ch. 4.8 pp. 70–74).

use std::collections::BTreeSet;

use edi_energy::{AnyMessage, EdiEnergyMessage as _};
use mako_engine::{
    error::EngineError, ids::TenantId, registry::ProcessRegistry as _, store_slatedb::SlateDbStore,
    types::ReadingOrder,
};
use mako_gpke::datenabruf::{ComplaintPosition, ReadingComplaint};
use mako_service::market_reference::Direction;

pub(crate) struct Complaint {
    pub(crate) order: ReadingOrder,
    pub(crate) details: ReadingComplaint,
    product: String,
}

fn single<'a>(
    segments: &'a [edifact::OwnedSegment],
    tag: &str,
    qualifier: Option<&str>,
) -> Option<&'a edifact::OwnedSegment> {
    let mut matching = segments
        .iter()
        .filter(|s| s.tag == tag && qualifier.is_none_or(|q| s.component_str(0, 0) == Some(q)));
    let item = matching.next()?;
    matching.next().is_none().then_some(item)
}

fn instant(segments: &[edifact::OwnedSegment], q: &str) -> Option<time::OffsetDateTime> {
    let s = single(segments, "DTM", Some(q))?;
    (s.component_str(0, 2) == Some("303")).then_some(())?;
    super::adapters::parse_dtm_datetime(s.component_str(0, 1)?, Some("303"))
}

pub(crate) fn parse(msg: &AnyMessage) -> Option<Complaint> {
    let (requester, operator) = super::adapters::message_parties(msg)?;
    let document = super::adapters::document_number(msg)?;
    let segments = msg.segments();
    let first = segments.iter().position(|s| s.tag == "LIN")?;
    let header = &segments[..first];
    if single(header, "BGM", None)?.component_str(0, 0) != Some("Z34")
        || header.iter().any(|s| s.tag == "FTX")
    {
        return None;
    }
    let product = single(header, "IMD", None)?.component_str(1, 0)?;
    let dp = header
        .iter()
        .position(|s| s.tag == "NAD" && s.component_str(0, 0) == Some("DP"))?;
    let site = &header[dp + 1..];
    if site.iter().any(|s| s.tag == "NAD") {
        return None;
    }
    let loc = single(site, "LOC", Some("172"))
        .and_then(|s| s.component_str(1, 0))
        .filter(|v| !v.is_empty());
    let config = single(site, "RFF", Some("AGK"))
        .and_then(|s| s.component_str(0, 1))
        .filter(|v| !v.is_empty());
    if header
        .iter()
        .filter(|s| s.tag == "NAD" && s.component_str(0, 0) == Some("DP"))
        .count()
        != 1
        || site
            .iter()
            .filter(|s| s.tag == "LOC" || s.tag == "RFF" && s.component_str(0, 0) == Some("AGK"))
            .count()
            != 1
    {
        return None;
    }
    let point = match (loc, config) {
        (Some(p), None) => p.to_owned(),
        (None, Some(c)) if product == "Z12" => format!("config:{c}"),
        _ => return None,
    };
    let pid = match product {
        "Z11" if rubo4e::identifiers::MaloId::new(&point).is_ok() => 13025,
        "Z11" if rubo4e::identifiers::MeloId::new(&point).is_ok() => 13018,
        "Z12" => 13017,
        "Z35" => 13019,
        _ => return None,
    };
    let mut positions = Vec::new();
    let end = segments.iter().position(|s| s.tag == "UNS")?;
    for group in segments.get(first..end)?.split(|s| s.tag == "LIN").skip(1) {
        let pia = single(group, "PIA", Some("5"))?;
        if pia.component_str(1, 1) != Some("SRW") {
            return None;
        }
        let obis = pia.component_str(1, 0)?.to_owned();
        let reason = single(group, "FTX", None)?.component_str(0, 0)?;
        if !matches!(reason, "Z04" | "Z05" | "Z06") {
            return None;
        }
        if group.iter().filter(|s| s.tag == "DTM").count()
            != if instant(group, "7").is_some() { 1 } else { 2 }
        {
            return None;
        }
        let (from, until) = match (
            instant(group, "7"),
            instant(group, "163"),
            instant(group, "164"),
        ) {
            (Some(t), None, None) if product == "Z12" => (t, t),
            (None, Some(from), Some(until)) if from < until && product != "Z12" => (from, until),
            _ => return None,
        };
        positions.push(ComplaintPosition {
            obis,
            reason: reason.into(),
            from,
            until,
        });
    }
    let from = positions.iter().map(|p| p.from).min()?;
    let until = positions.iter().map(|p| p.until).max()?;
    let needs = positions.iter().any(|p| p.reason != "Z06");
    let original = super::market_reference::header_order_reference(msg, "ACW");
    let count = segments
        .iter()
        .filter(|s| s.tag == "RFF" && s.component_str(0, 0) == Some("ACW"))
        .count();
    if needs != original.is_some() || count != usize::from(needs) {
        return None;
    }
    Some(Complaint {
        order: ReadingOrder {
            document: document.into(),
            requester: requester.into(),
            operator: operator.into(),
            point,
            reply_pid: pid,
            from,
            until,
        },
        details: ReadingComplaint {
            original: original.map(str::to_owned),
            positions,
            rejection_list: String::new(),
        },
        product: product.into(),
    })
}

/// A different delivery point or register cannot supply evidence for a disputed value.
fn evidence(
    direction: &Direction,
    msb: &str,
    recipient: &str,
    document: &str,
    point: &str,
    product: &str,
    obis: &str,
) -> String {
    mako_engine::registry::reference_tag(&serde_json::json!([
        "mscons-complaint",
        direction,
        msb,
        recipient,
        document,
        point,
        product,
        obis
    ]))
}

pub(crate) async fn has_original(
    store: &SlateDbStore,
    tenant: TenantId,
    complaint: &Complaint,
    direction: Direction,
) -> Result<bool, EngineError> {
    let Some(document) = &complaint.details.original else {
        return Ok(true);
    };
    let order = &complaint.order;
    let mut owner = None;
    for position in complaint
        .details
        .positions
        .iter()
        .filter(|p| p.reason != "Z06")
    {
        let key = evidence(
            &direction,
            &order.operator,
            &order.requester,
            document,
            &order.point,
            &complaint.product,
            &position.obis,
        );
        let key = if complaint.product == "Z12" {
            format!("{key}:{}", position.from.unix_timestamp())
        } else {
            key
        };
        let matches = store
            .as_process_registry()
            .lookup_correlated(tenant, &key)
            .await?;
        let [identity] = matches.as_slice() else {
            return Ok(false);
        };
        if owner
            .replace(identity.process_id)
            .is_some_and(|id| id != identity.process_id)
        {
            return Ok(false);
        }
    }
    let Some(owner) = owner else { return Ok(false) };
    if complaint.product == "Z12" {
        return Ok(true);
    }
    use mako_engine::event_store::EventStore as _;
    let events = store
        .load(&mako_engine::ids::StreamId::for_process(tenant, &owner))
        .await?;
    let mut spans = Vec::new();
    for event in events {
        let data = &event.payload["data"];
        let reads = match (event.event_type.as_ref(), &direction) {
            ("DatenabrufMsbWerteGesendet", Direction::Outbound)
            | ("MesswerteLieferungErhalten", Direction::Inbound) => data.get("reads"),
            ("DatenabrufReadingsDelivered", Direction::Inbound)
                if data["document"].as_str() == Some(document.as_str()) =>
            {
                data.pointer("/delivery/reads")
            }
            _ => None,
        };
        if let Some(reads) = reads.and_then(serde_json::Value::as_array) {
            for value in reads {
                let Some(obis) = value["obis_code"].as_str() else {
                    continue;
                };
                if value["melo_id"].as_str().is_some_and(|p| p != order.point) {
                    continue;
                }
                let time = |key: &str| {
                    let text = value[key].as_str()?;
                    time::OffsetDateTime::parse(
                        text,
                        &time::format_description::well_known::Rfc3339,
                    )
                    .ok()
                    .or_else(|| super::adapters::parse_dtm_datetime(text, Some("303")))
                };
                if let Some((from, until)) =
                    time("dtm_from").zip(time("dtm_to")).filter(|(a, b)| a < b)
                {
                    spans.push((obis.to_owned(), from, until));
                }
            }
        }
    }
    spans.sort_unstable();
    Ok(complaint
        .details
        .positions
        .iter()
        .filter(|p| p.reason != "Z06")
        .all(|p| {
            let mut covered = p.from;
            for (_, start, end) in spans.iter().filter(|(obis, _, _)| obis == &p.obis) {
                if *start > covered {
                    break;
                }
                covered = covered.max(*end);
                if covered >= p.until {
                    return true;
                }
            }
            false
        }))
}

/// The MeLo correction carries a reason on each quantity (MSCONS AHB 3.2 ch. 12.3, pp. 135–136).
pub(crate) fn register_correction_end(msg: &AnyMessage) -> Option<time::OffsetDateTime> {
    let AnyMessage::Mscons(m) = msg else {
        return None;
    };
    m.bgm()
        .filter(|b| b.document_code == "7" && b.function.as_deref() == Some("9"))?;
    let mut latest = None;
    for q in m
        .delivery_points()
        .iter()
        .flat_map(|dp| &dp.time_series)
        .flat_map(|series| &series.items)
        .flat_map(|item| &item.quantities)
    {
        if !q.status.iter().any(|s| {
            s.category.as_deref() == Some("Z34")
                && s.reason_code.as_deref().is_some_and(|v| !v.is_empty())
        }) {
            return None;
        }
        let date = |qualifier| {
            let mut matching = q.dtm.iter().filter(|dtm| dtm.qualifier == qualifier);
            let d = matching.next()?;
            if matching.next().is_some() {
                return None;
            }
            super::adapters::parse_dtm_datetime(d.value.as_deref()?, d.format.as_deref())
        };
        let start = date("163")?;
        let end = date("164")?;
        if end <= start {
            return None;
        }
        latest = Some(latest.map_or(end, |previous: time::OffsetDateTime| previous.max(end)));
    }
    latest
}

/// A correction quantity at a Messlokation cites the earlier meter-register document in the same direction (MSCONS AHB 3.2 ch. 6.2 pp. 17–18, `[509]`/`[531]` p. 33).
pub(crate) fn register_source(
    msb: &str,
    recipient: &str,
    document: &str,
    point: &str,
    time: time::OffsetDateTime,
) -> String {
    mako_engine::registry::reference_tag(&serde_json::json!([
        "electricity-register",
        msb,
        recipient,
        document,
        point,
        time.unix_timestamp()
    ]))
}

/// Index only registers carrying values in an accepted MSCONS original.
pub(crate) fn delivery_evidence(msg: &AnyMessage, direction: Direction) -> Vec<String> {
    let AnyMessage::Mscons(m) = msg else {
        return Vec::new();
    };
    let Some(((msb, recipient), doc)) =
        super::adapters::message_parties(msg).zip(super::adapters::document_number(msg))
    else {
        return Vec::new();
    };
    let Some(bgm) = m.bgm().filter(|b| b.function.as_deref() == Some("9")) else {
        return Vec::new();
    };
    let product = match (
        msg.detect_pruefidentifikator().ok().map(|p| p.as_u32()),
        bgm.document_code.as_str(),
    ) {
        (Some(13016), "Z28") | (Some(13019), "7") => "Z35",
        (Some(13017), "7") => "Z12",
        (Some(13018), "7") | (Some(13025), "Z48") => "Z11",
        _ => return Vec::new(),
    };
    let mut places = m
        .delivery_points()
        .iter()
        .flat_map(|dp| &dp.time_series)
        .filter_map(|s| s.loc.location_id.as_deref());
    let first = places.next();
    let multiple = places.any(|p| Some(p) != first);
    let mut keys = BTreeSet::new();
    for series in m.delivery_points().iter().flat_map(|dp| &dp.time_series) {
        let point = series
            .loc
            .location_id
            .as_deref()
            .filter(|_| series.loc.qualifier == "172");
        let configs: Vec<_> = series
            .references
            .iter()
            .filter(|r| r.qualifier == "AGK")
            .filter_map(|r| r.reference.as_deref())
            .collect();
        let config = match configs.as_slice() {
            [id] => Some(format!("config:{id}")),
            _ => None,
        };
        for item in &series.items {
            if !item
                .quantities
                .iter()
                .any(|q| q.qty.value.as_ref().is_some_and(|s| !s.trim().is_empty()))
            {
                continue;
            }
            let Some(obis) = item.pia.as_ref().and_then(|p| p.item_number.as_deref()) else {
                continue;
            };
            for site in point.into_iter().chain(config.as_deref()) {
                if multiple && product != "Z12" && rubo4e::identifiers::MeloId::new(site).is_err() {
                    continue;
                }
                let base = evidence(&direction, msb, recipient, doc, site, product, obis);
                if product == "Z12" {
                    for q in &item.quantities {
                        if q.qty.value.as_ref().is_none_or(|v| v.trim().is_empty()) {
                            continue;
                        }
                        let mut dates = q.dtm.iter().filter(|d| d.qualifier == "7");
                        if let Some(at) = dates.next().and_then(|d| {
                            super::adapters::parse_dtm_datetime(
                                d.value.as_deref()?,
                                d.format.as_deref(),
                            )
                        }) && dates.next().is_none()
                        {
                            keys.insert(format!("{base}:{}", at.unix_timestamp()));
                            if direction == Direction::Inbound {
                                keys.insert(register_source(msb, recipient, doc, site, at));
                            }
                        }
                    }
                } else {
                    keys.insert(base);
                }
            }
        }
    }
    keys.into_iter().collect()
}

/// ORDRSP AHB 1.1b ch. 4.8 p. 41 assigns one S-list per original requester role.
pub(crate) fn rejection_list(role: &str) -> Option<&'static str> {
    match role {
        "NB" => Some("S_0076"),
        "MSB" => Some("S_0077"),
        "LF" => Some("S_0078"),
        "ÜNB" => Some("S_0079"),
        _ => None,
    }
}

pub(crate) fn rejection(msg: &AnyMessage) -> Option<(String, mako_engine::envelope::Antwortcode)> {
    let segments = msg.segments();
    let parties = segments.iter().position(|s| s.tag == "NAD")?;
    let header = &segments[..parties];
    if single(header, "BGM", None)?.component_str(0, 0) != Some("Z34") {
        return None;
    }
    let product = single(header, "IMD", None)?.component_str(1, 0)?;
    let ajt = single(segments, "AJT", None)?;
    if !header.iter().any(|s| std::ptr::eq(s, ajt)) || !matches!(product, "Z11" | "Z12" | "Z35") {
        return None;
    }
    let sender = &segments[parties..];
    let receiver = sender
        .iter()
        .position(|s| s.tag == "NAD" && s.component_str(0, 0) == Some("MR"))?;
    let contacts = sender.get(1..receiver)?;
    if sender[0].component_str(0, 0) != Some("MS")
        || !contacts.windows(2).any(|p| {
            p[0].tag == "CTA" && p[0].component_str(0, 0) == Some("IC") && p[1].tag == "COM"
        })
    {
        return None;
    }
    let code = ajt.component_str(0, 0)?;
    let list = ajt.component_str(1, 0)?;
    mako_pruefung::codes::lies(list, code)?;
    Some((
        product.into(),
        mako_engine::envelope::Antwortcode::new(code, Some(list)),
    ))
}
