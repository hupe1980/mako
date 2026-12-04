//! Addresses of original EDIFACT transactions.

use mako_service::market_reference::{Direction, MarketParty, MarketReference};

/// UTILMD AHB Strom 2.2, chapter 11, pp. 804–816. The LF receives 55240.
pub(crate) fn modell_2(
    direction: Direction,
    data: &mako_emob::modellwechsel::Modellwechseldaten,
) -> MarketReference {
    modell_2_address(
        direction,
        data.pruefidentifikator.as_u32(),
        data.sender.as_str(),
        data.receiver.as_str(),
        &data.document_number,
        &data.vorgangsnummer,
    )
}

pub(crate) fn modell_2_address(
    direction: Direction,
    pid: u32,
    sender: &str,
    receiver: &str,
    document: &str,
    transaction: &str,
) -> MarketReference {
    MarketReference {
        document: document.into(),
        transaction: Some(transaction.into()),
        sender: MarketParty {
            id: sender.into(),
            role: "NB".into(),
        },
        receiver: MarketParty {
            id: receiver.into(),
            role: if pid == 55240 { "LF" } else { "NB" }.into(),
        },
        direction,
        pruefidentifikator: Some(pid.to_string()),
    }
}

/// A Modell-2 answer echoes the original IDE in TN. It carries its own BGM.
pub(crate) fn modell_2_reply_key(
    pid: u32,
    sender: &str,
    receiver: &str,
    malo: &str,
    transaction: &str,
) -> String {
    format!(
        "emob-reply:{}",
        serde_json::json!([pid, sender, receiver, malo, transaction])
    )
}

/// The MSB's 55042 or 44042 transaction named by the NB in SG6 RFF+TN.
pub(crate) fn msb_order_request(
    pid: u32,
    requester: &str,
    responder: &str,
    transaction: &str,
) -> String {
    format!(
        "msb-order:{}",
        serde_json::json!([pid, requester, responder, transaction])
    )
}

pub(crate) fn announcement(
    direction: Direction,
    gmsb: &str,
    recipient: &str,
    role: &str,
    reference: &mako_wim::geraetewechsel::IftstaReferenz,
) -> MarketReference {
    MarketReference {
        document: reference.dokumentennummer.clone(),
        transaction: Some(reference.vorgangsnummer.clone()),
        sender: MarketParty {
            id: gmsb.into(),
            role: "MSB".into(),
        },
        receiver: MarketParty {
            id: recipient.into(),
            role: role.into(),
        },
        direction,
        pruefidentifikator: Some("21029".into()),
    }
}

pub(crate) fn received_order_event(
    event: &mako_engine::envelope::EventEnvelope,
) -> Option<MarketReference> {
    if event.workflow_id.name.as_ref() == mako_gpke::GDA_WORKFLOW_NAME {
        // A received 17132 doesn't identify which of LF and MSB issued it (ORDERS AHB 1.1b, p. 8).
        let mako_gpke::GdaEvent::AnfrageGesendet {
            anfrage,
            rolle,
            pid,
        } = serde_json::from_value(event.payload.clone()).ok()?
        else {
            return None;
        };
        let requester = match rolle {
            mako_gpke::geschaeftsdatenanfrage::Anfragender::Lf => "LF",
            mako_gpke::geschaeftsdatenanfrage::Anfragender::Msb => "MSB",
        };
        let reference = order(
            Direction::Outbound,
            (anfrage.anfragender.as_str(), requester),
            (anfrage.netzbetreiber.as_str(), "NB"),
            anfrage.anfrage_nummer.as_str(),
            pid.as_u32(),
        );
        return reference.is_valid().then_some(reference);
    }
    if event.workflow_id.name.as_ref() == mako_geli_gas::geschaeftsdatenanfrage::WORKFLOW_NAME {
        use mako_geli_gas::geschaeftsdatenanfrage::{Anfragender, GdaGasEvent};
        let (direction, anfrage) = match serde_json::from_value(event.payload.clone()).ok()? {
            GdaGasEvent::AnfrageGesendet { anfrage } => (Direction::Outbound, anfrage),
            GdaGasEvent::AnfrageEingegangen { anfrage, .. } => (Direction::Inbound, anfrage),
            _ => return None,
        };
        let requester = match anfrage.anfragender_rolle {
            Anfragender::Lf => "LF",
            Anfragender::Msb => "MSB",
        };
        let reference = order(
            direction,
            (anfrage.anfragender.as_str(), requester),
            (anfrage.netzbetreiber.as_str(), "NB"),
            anfrage.anfrage_nummer.as_str(),
            anfrage.anfragender_rolle.anfrage_pid(),
        );
        return reference.is_valid().then_some(reference);
    }
    if matches!(
        event.workflow_id.name.as_ref(),
        "emob-anmeldung" | "emob-abmeldung" | "emob-zuordnungsende"
    ) {
        use mako_emob::modellwechsel::ModellwechselEvent;
        let (direction, data) = match serde_json::from_value(event.payload.clone()).ok()? {
            ModellwechselEvent::AnfrageGesendet { data } => (Direction::Outbound, data),
            ModellwechselEvent::AnfrageErhalten { data, .. } => (Direction::Inbound, data),
            _ => return None,
        };
        let reference = modell_2(direction, &data);
        return reference.is_valid().then_some(reference);
    }
    if matches!(
        event.workflow_id.name.as_ref(),
        "gpke-sperrung" | "geli-gas-sperrung-nb"
    ) && event.payload.get("type")?.as_str()? == "AnweisungErhalten"
    {
        let data = &event.payload["data"];
        let reference = order(
            Direction::Inbound,
            (data["sender"].as_str()?, "LF"),
            (data["receiver"].as_str()?, "NB"),
            data["document_number"].as_str()?,
            event.verlauf.as_ref()?.pid?,
        );
        return reference.is_valid().then_some(reference);
    }
    if event.workflow_id.name.as_ref() == mako_gpke::sperrung_lf::WORKFLOW_NAME {
        if let mako_gpke::sperrung_lf::SperrungLfEvent::AuftragInitiiert {
            lf_mp_id,
            nb_mp_id,
            message_ref,
            pruefidentifikator,
            ..
        } = serde_json::from_value(event.payload.clone()).ok()?
        {
            let reference = supplier_order(
                lf_mp_id.as_str(),
                nb_mp_id.as_str(),
                message_ref.as_str(),
                pruefidentifikator.as_u32(),
            );
            return reference.is_valid().then_some(reference);
        }
        return None;
    }
    if event.workflow_id.name.as_ref() == mako_wim::geraeteubernahme_msbn::WORKFLOW_NAME {
        use mako_wim::geraeteubernahme_msbn::MsbnEvent;

        let order = match serde_json::from_value(event.payload.clone()).ok()? {
            MsbnEvent::AuftragGesendet { auftrag } => auftrag,
            MsbnEvent::AntwortErhalten { antwort } => antwort.original,
            MsbnEvent::AnswerRedelivered => return None,
        };
        return Some(msbn_order(&order));
    }
    if event.workflow_id.name.as_ref() == mako_wim::geraeteubernahme::WORKFLOW_NAME {
        let mako_wim::geraeteubernahme::GeraeteubernahmeEvent::OrdersEmpfangen {
            pid,
            msbn,
            msba,
            orders_nummer,
            ..
        } = serde_json::from_value(event.payload.clone()).ok()?
        else {
            return None;
        };
        let reference = order(
            Direction::Inbound,
            (msbn.as_str(), "MSB"),
            (msba.as_str(), "MSB"),
            &orders_nummer,
            pid.as_u32(),
        );
        return reference.is_valid().then_some(reference);
    }
    if !matches!(
        event.workflow_id.name.as_ref(),
        "gpke-sperrung-msb" | "geli-gas-sperrung-msb"
    ) || event.verlauf.as_ref()?.pid != Some(17116)
    {
        return None;
    }
    let order = &event.payload["data"]["anfrage"];
    let reference = blocking_order(
        order["netzbetreiber"].as_str()?,
        order["msb"].as_str()?,
        order["dokumentennummer"].as_str()?,
    );
    reference.is_valid().then_some(reference)
}

/// ORDERS AHB 1.1b ch. 4.3, p. 25. Both supplier orders address the NB.
pub(crate) fn supplier_order(lf: &str, nb: &str, document: &str, pid: u32) -> MarketReference {
    order(Direction::Outbound, (lf, "LF"), (nb, "NB"), document, pid)
}

/// PID overview 4.0, pp. 37, 80: ZO-T11 is LOC+172. IFTSTA AHB 2.1 ch. 7.2,
/// pp. 45–48 supplies the two parties and the operation, without an original order number.
pub(crate) fn suspension_status_key(lf: &str, nb: &str, location: &str, pid: u32) -> String {
    format!(
        "sperrung-status:{}",
        serde_json::json!([lf, nb, location, pid])
    )
}

/// ORDRSP AHB 1.1b ch. 4.3.2, p. 21. ACW names the cancellation's BGM.
pub(crate) fn suspension_cancellation_key(lf: &str, nb: &str, document: &str, pid: u32) -> String {
    format!(
        "sperrung-cancellation:{}",
        serde_json::json!([lf, nb, document, pid])
    )
}

/// ORDERS AHB 1.1b chapter 4.3, p. 25, addresses the 17116 from NB to MSB.
pub(crate) fn blocking_order(sender: &str, receiver: &str, document: &str) -> MarketReference {
    order(
        Direction::Inbound,
        (sender, "NB"),
        (receiver, "MSB"),
        document,
        17116,
    )
}

pub(crate) fn msbn_order(
    original: &mako_wim::geraeteubernahme_msbn::MsbnAuftrag,
) -> MarketReference {
    order(
        Direction::Outbound,
        (original.msbn.as_str(), "MSB"),
        (original.msba.as_str(), "MSB"),
        &original.dokumentennummer,
        original.pid.as_u32(),
    )
}

pub(crate) fn order(
    direction: Direction,
    sender: (&str, &str),
    receiver: (&str, &str),
    document: &str,
    pid: u32,
) -> MarketReference {
    MarketReference {
        document: document.into(),
        transaction: None,
        sender: MarketParty {
            id: sender.0.into(),
            role: sender.1.into(),
        },
        receiver: MarketParty {
            id: receiver.0.into(),
            role: receiver.1.into(),
        },
        direction,
        pruefidentifikator: Some(pid.to_string()),
    }
}

/// A unique SG1 RFF in the order or quotation header, before the reason, parties or lines.
pub(crate) fn header_order_reference<'a>(
    msg: &'a edi_energy::AnyMessage,
    qualifier: &str,
) -> Option<&'a str> {
    use edi_energy::EdiEnergyMessage as _;
    let mut refs = msg
        .segments()
        .iter()
        .take_while(|s| !matches!(s.tag.as_ref(), "AJT" | "NAD" | "LIN" | "UNS" | "UNT"))
        .filter(|s| s.tag == "RFF" && s.component_str(0, 0) == Some(qualifier));
    let value = refs.next()?.component_str(0, 1)?;
    (!value.is_empty() && refs.next().is_none()).then_some(value)
}

/// Address an ESA quotation to the original request, including its Meldepunkt.
pub(crate) fn esa_request_key(esa: &str, msb: &str, location: &str, document: &str) -> String {
    serde_json::json!(["esa-reqote-35003", esa, msb, location, document]).to_string()
}

/// SG11 NAD+MS, NAD+MR and the single LOC+172 owned by NAD+DP, before the first line.
pub(crate) fn esa_request_parties_location(
    msg: &edi_energy::AnyMessage,
) -> Option<(&str, &str, &str)> {
    use edi_energy::EdiEnergyMessage as _;
    let mut sender = None;
    let mut receiver = None;
    let mut location = None;
    let mut delivery_party = false;
    let mut delivery_seen = false;
    for segment in msg
        .segments()
        .iter()
        .take_while(|s| !matches!(s.tag.as_ref(), "LIN" | "UNS" | "UNT"))
    {
        match segment.tag.as_ref() {
            "NAD" => {
                let role = segment.component_str(0, 0)?;
                delivery_party = role == "DP";
                if delivery_party && std::mem::replace(&mut delivery_seen, true) {
                    return None;
                }
                match role {
                    "MS" | "MR" => {
                        let value = segment
                            .component_str(1, 0)
                            .filter(|s| !s.trim().is_empty())?;
                        let slot = if role == "MS" {
                            &mut sender
                        } else {
                            &mut receiver
                        };
                        if slot.replace(value).is_some() {
                            return None;
                        }
                    }
                    _ => {}
                }
            }
            "LOC" if segment.component_str(0, 0) == Some("172") => {
                let value = segment
                    .component_str(1, 0)
                    .filter(|s| !s.trim().is_empty())?;
                if !delivery_party || location.replace(value).is_some() {
                    return None;
                }
            }
            _ => {}
        }
    }
    Some((sender?, receiver?, location?))
}
