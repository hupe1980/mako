//! Addresses of original EDIFACT transactions.

use mako_service::market_reference::{Direction, MarketParty, MarketReference};

/// Business address shared by an original MSCONS and its same-direction Storno (MSCONS AHB 3.2 ch. 12.1, p. 134).
pub(crate) fn reading_document(msg: &edi_energy::AnyMessage, number: &str) -> Option<String> {
    let edi_energy::AnyMessage::Mscons(m) = msg else {
        return None;
    };
    let (sender, recipient) = crate::adapters::message_parties(msg)?;
    Some(mako_engine::registry::reference_tag(&serde_json::json!([
        "meter-document",
        sender,
        recipient,
        m.bgm()?.document_code,
        number
    ])))
}

/// UTILMD Strom AHB 2.2 ch. 9.3.8, p. 578 names the affected confirmation and its transaction.
pub(crate) fn individual_order_key(
    message: &edi_energy::messages::utilmd::UtilmdMessage,
    transaction_key: &str,
) -> Option<String> {
    let [tx] = message.transactions() else {
        return None;
    };
    let reference = |q: &str| {
        let mut refs = tx.references.iter().filter(|r| r.qualifier == q);
        let value = refs.next()?.reference.as_deref()?.trim();
        (refs.next().is_none()
            && !value.is_empty()
            && message
                .segments()
                .iter()
                .filter(|s| s.tag == "RFF" && s.component_str(0, 0) == Some(q))
                .count()
                == 1)
            .then_some(value)
    };
    Some(mako_engine::registry::reference_tag(&serde_json::json!([
        "individual-order",
        transaction_key,
        reference("Z42")?,
        reference("Z43")?
    ])))
}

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

/// SG6 RFF+TN names the Gas request's IDE within the original parties and category.
pub(crate) fn gas_reply_key(
    pid: u32,
    sender: &str,
    receiver: &str,
    category: &str,
    transaction: &str,
) -> String {
    format!(
        "gas-reply:{}",
        serde_json::json!([pid, sender, receiver, category, transaction])
    )
}

/// UTILMD Gas AHB 1.2 ch. 5.4 pp. 37–38: a 44008 confirms the original boundaries.
pub(crate) fn gas_decommission_reply(
    original: &str,
    point: &str,
    end: Option<&str>,
    balancing_end: Option<&str>,
) -> String {
    mako_engine::registry::reference_tag(&serde_json::json!([
        "gas-decommissioning-reply",
        original,
        point,
        end,
        balancing_end
    ]))
}

/// A received Gas transaction stays unique within its market parties and document category.
pub(crate) fn incoming_gas_transaction(
    sender: &str,
    receiver: &str,
    category: &str,
    transaction: &str,
) -> String {
    format!(
        "gas-in:{}",
        serde_json::json!([sender, receiver, category, transaction])
    )
}

/// The operator answers a 44022 on behalf of its addressed recipient.
pub(crate) fn incoming_gas_withdrawal(sender: &str, receiver: &str, transaction: &str) -> String {
    format!(
        "gas-withdrawal:{}",
        serde_json::json!([sender, receiver, transaction])
    )
}

/// A sender may reuse an IDE in another document or with another recipient.
pub(crate) fn strom_withdrawal_key(
    pid: u32,
    sender: &str,
    receiver: &str,
    document: &str,
    transaction: &str,
) -> String {
    serde_json::json!([
        "strom-withdrawal",
        pid,
        sender,
        receiver,
        document,
        transaction
    ])
    .to_string()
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

pub(crate) fn device_change(
    pid: u32,
    sender: &str,
    receiver: &str,
    document: &str,
    transaction: &str,
) -> Option<MarketReference> {
    let (from, to) = match pid {
        55039 | 44039 => ("MSB", "MSB"),
        55042 | 44042 | 55051 | 44051 => ("MSB", "NB"),
        55168 | 44168 => ("NB", "MSB"),
        _ => return None,
    };
    let mut reference = order(
        Direction::Inbound,
        (sender, from),
        (receiver, to),
        document,
        pid,
    );
    reference.transaction = Some(transaction.to_owned());
    reference.is_valid().then_some(reference)
}

pub(crate) fn received_order_event(
    event: &mako_engine::envelope::EventEnvelope,
) -> Option<MarketReference> {
    if event.workflow_id.name.as_ref() == mako_wim::WORKFLOW_NAME {
        let mako_wim::DeviceChangeEvent::Initiated {
            document_number: Some(document),
            vorgangsnummer: Some(transaction),
            incoming_msb,
            grid_operator,
            pruefidentifikator,
            ..
        } = serde_json::from_value(event.payload.clone()).ok()?
        else {
            return None;
        };
        return device_change(
            pruefidentifikator.as_u32(),
            incoming_msb.as_str(),
            grid_operator.as_str(),
            &document,
            &transaction,
        );
    }
    if event.workflow_id.name.as_ref() == mako_gabi_gas::MMMA_WORKFLOW_NAME {
        let mako_gabi_gas::mmma::MmmaEvent::AnforderungEingegangen { anforderung } =
            serde_json::from_value(event.payload.clone()).ok()?
        else {
            return None;
        };
        let reference = order(
            Direction::Inbound,
            (anforderung.lf.as_str(), "LF"),
            (anforderung.nb.as_str(), "NB"),
            &anforderung.dokumentennummer,
            17110,
        );
        return reference.is_valid().then_some(reference);
    }
    if event.workflow_id.name.as_ref() == mako_gpke::allokationsliste::WORKFLOW_NAME {
        let mako_gpke::allokationsliste::AllokationslisteEvent::AnforderungGesendet {
            subscription: Some(original),
            nb_mp_id,
            orders_pid,
            ..
        } = serde_json::from_value(event.payload.clone()).ok()?
        else {
            return None;
        };
        let reference = order(
            Direction::Outbound,
            (original.supplier.as_str(), "LF"),
            (nb_mp_id.as_str(), "NB"),
            &original.document,
            orders_pid.as_u32(),
        );
        return reference.is_valid().then_some(reference);
    }
    if event.workflow_id.name.as_ref() == mako_wim::technik_aenderung::WORKFLOW_NAME {
        let mako_wim::technik_aenderung::TechnikAenderungEvent::AuftragGesendet {
            orders_pid,
            sender,
            besteller,
            recipient,
            message_ref,
            ..
        } = serde_json::from_value(event.payload.clone()).ok()?
        else {
            return None;
        };
        let role = match besteller {
            mako_pruefung::codes::TechnikBesteller::Netzbetreiber => "NB",
            mako_pruefung::codes::TechnikBesteller::Lieferant => "LF",
        };
        let reference = order(
            Direction::Outbound,
            (sender.as_str(), role),
            (recipient.as_str(), "MSB"),
            message_ref.as_str(),
            orders_pid.as_u32(),
        );
        return reference.is_valid().then_some(reference);
    }
    if event.workflow_id.name.as_ref() == mako_geli_gas::LF_ANMELDUNG_WORKFLOW_NAME {
        use mako_geli_gas::GeliGasLfAnmeldungEvent;
        let (pid, original_pid, sender, receiver, document) =
            match serde_json::from_value(event.payload.clone()).ok()? {
                GeliGasLfAnmeldungEvent::Initiated {
                    pruefidentifikator,
                    sender,
                    receiver,
                    document,
                    ..
                } => (
                    pruefidentifikator.as_u32(),
                    pruefidentifikator,
                    sender,
                    receiver,
                    document,
                ),
                GeliGasLfAnmeldungEvent::CancellationRequested {
                    original_pid,
                    sender,
                    receiver,
                    document,
                    ..
                } => (44_022, original_pid, sender, receiver, document),
                _ => return None,
            };
        let role = match original_pid.as_u32() {
            44_001 | 44_004 => "NB",
            44_016 => "LF",
            _ => return None,
        };
        let mut reference = order(
            Direction::Outbound,
            (sender.as_str(), "LF"),
            (receiver.as_str(), role),
            &document.number,
            pid,
        );
        reference.transaction = Some(document.transaction);
        return reference.is_valid().then_some(reference);
    }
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
    if matches!(
        event.workflow_id.name.as_ref(),
        mako_gpke::sperrung_lf::WORKFLOW_NAME | mako_geli_gas::sperrung_lf::WORKFLOW_NAME
    ) {
        if let mako_engine::sperrung_lf::SperrungLfEvent::AuftragInitiiert {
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
    if event.workflow_id.name.as_ref() == mako_wim::weiterverpflichtung::WORKFLOW_NAME {
        use mako_wim::weiterverpflichtung::WeiterverpflichtungEvent;
        let (nb, msba, document) = match serde_json::from_value(event.payload.clone()).ok()? {
            WeiterverpflichtungEvent::AuftragEmpfangen {
                nb,
                msba,
                dokumentennummer,
                ..
            }
            | WeiterverpflichtungEvent::AntwortGesendet {
                nb,
                msba,
                dokumentennummer,
                ..
            } => (nb, msba, dokumentennummer),
            _ => return None,
        };
        let reference = continuation_order(nb.as_str(), msba.as_str(), &document);
        return reference.is_valid().then_some(reference);
    }
    if event.workflow_id.name.as_ref() == mako_wim::geraeteubernahme_msbn::WORKFLOW_NAME {
        use mako_wim::geraeteubernahme_msbn::MsbnEvent;

        let order = match serde_json::from_value(event.payload.clone()).ok()? {
            MsbnEvent::AuftragGesendet { auftrag, .. } => auftrag,
            MsbnEvent::AntwortErhalten { antwort } => antwort.original,
            MsbnEvent::AnswerRedelivered
            | MsbnEvent::AusbauErfasst { .. }
            | MsbnEvent::AusbauGemeldet { .. }
            | MsbnEvent::ZaehlerstandGemeldet { .. }
            | MsbnEvent::FristVersaeumt { .. } => return None,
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

/// ORDRSP AHB 1.1b ch. 4.11, pp. 49–50. The MSBA echoes the NB's BGM in SG1 RFF+ON.
pub(crate) fn continuation_order(nb: &str, msba: &str, document: &str) -> MarketReference {
    order(
        Direction::Inbound,
        (nb, "NB"),
        (msba, "MSB"),
        document,
        mako_wim::weiterverpflichtung::AUFTRAG_PID,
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

pub(crate) fn answered_order_key(
    msg: &edi_energy::AnyMessage,
    original_pid: u32,
    number: &str,
) -> Option<String> {
    let (respondent, requester) = super::adapters::message_parties(msg)?;
    Some(mako_service::market_reference::document_key(
        original_pid,
        requester,
        respondent,
        number,
    ))
}

/// A unique SG1 RFF in the order or quotation header, before the reason, parties or lines.
pub(crate) fn header_order_reference<'a>(
    msg: &'a edi_energy::AnyMessage,
    qualifier: &str,
) -> Option<&'a str> {
    use edi_energy::EdiEnergyMessage as _;
    let mut segments = msg.segments().iter();
    let requested =
        |s: &&edifact::OwnedSegment| s.tag == "RFF" && s.component_str(0, 0) == Some(qualifier);
    let mut references = segments.clone().filter(requested);
    let reference = references.next()?;
    if references.next().is_some() {
        return None;
    }
    segments.find(|s| s.tag == "BGM")?;
    let commercial_quote = matches!(msg, edi_energy::AnyMessage::Quotes(_)) && qualifier == "AAV";
    let quoted_order = matches!(msg, edi_energy::AnyMessage::Orders(_))
        && qualifier == "AAG"
        && msg.detect_pruefidentifikator().ok()?.as_u32() == 17131;
    let complaint = matches!(
        msg,
        edi_energy::AnyMessage::Orders(_) | edi_energy::AnyMessage::Ordrsp(_)
    ) && matches!(
        (msg.detect_pruefidentifikator().ok()?.as_u32(), qualifier),
        (17113, "ACW") | (19114, "ON")
    );
    let metering_delivery = matches!(msg, edi_energy::AnyMessage::Mscons(_)) && qualifier == "AGI";
    let in_sg1 = if commercial_quote || quoted_order || metering_delivery || complaint {
        // QUOTES MIG 1.3c SG1; ORDERS AHB 1.1b p. 31; MSCONS AHB 3.2 p. 131.
        segments
            .skip_while(|s| {
                s.tag == "DTM"
                    || complaint && s.tag == "IMD"
                    || commercial_quote && matches!(s.tag.as_ref(), "IMD" | "FTX")
            })
            .take_while(|s| s.tag == "RFF")
            .any(|s| requested(&s))
    } else {
        segments
            .take_while(|s| !matches!(s.tag.as_ref(), "AJT" | "NAD" | "LIN" | "UNS" | "UNT"))
            .any(|s| requested(&s))
    };
    in_sg1.then_some(())?;
    reference
        .component_str(0, 1)
        .filter(|v| !v.trim().is_empty())
}

/// Business address of a WiM commercial REQOTE in one direction.
pub(crate) fn price_request_key(
    direction: Direction,
    offer_pid: u32,
    requester: &str,
    supplier: &str,
    document: &str,
) -> String {
    serde_json::json!([
        "wim-reqote",
        direction,
        offer_pid,
        requester,
        supplier,
        document
    ])
    .to_string()
}

/// ORDERS AHB 1.1b ch. 4.4.2 p. 31 names the MSB's 15004 BGM in SG1 RFF+AAG.
pub(crate) fn configuration_offer_key(
    direction: Direction,
    msb: &str,
    customer: &str,
    document: &str,
) -> String {
    serde_json::json!([
        "gpke-configuration-offer",
        direction,
        msb,
        customer,
        document
    ])
    .to_string()
}

/// 17131 names only its offer. Its location and product are the terms of that addressed 15004.
#[must_use = "the quoted order must reference an addressed offer"]
pub(crate) async fn configuration_offer_terms(
    store: &std::sync::Arc<mako_engine::store_slatedb::SlateDbStore>,
    tenant: mako_engine::ids::TenantId,
    msg: &edi_energy::AnyMessage,
    direction: Direction,
) -> Result<Option<(String, bool)>, mako_engine::error::EngineError> {
    use mako_engine::registry::ProcessRegistry as _;
    let Some(((customer, msb), reference)) =
        crate::adapters::message_parties(msg).zip(header_order_reference(msg, "AAG"))
    else {
        return Ok(None);
    };
    let key = configuration_offer_key(direction, msb, customer, reference);
    let owners = store
        .as_process_registry()
        .lookup_correlated(tenant, &key)
        .await?;
    let [owner] = owners.as_slice() else {
        return Ok(None);
    };
    if owner.workflow_id.name.as_ref() != mako_wim::preisanfrage::WORKFLOW_NAME {
        return Ok(None);
    }
    let process =
        mako_engine::process::Process::<mako_wim::WimPreisanfrageWorkflow, _>::from_identity(
            store.clone(),
            owner.clone(),
        );
    Ok(process
        .state()
        .await?
        .request_data()
        .map(|data| (data.original.location.clone(), data.backend_values)))
}

/// Address an ESA quotation to the original request, including its Meldepunkt.
pub(crate) fn esa_request_key(esa: &str, msb: &str, location: &str, document: &str) -> String {
    serde_json::json!(["esa-reqote-35003", esa, msb, location, document]).to_string()
}

/// An MSB keeps the original BGM for the issuing ESA and addressed MSB across redeliveries.
pub(crate) fn received_esa_request_key(esa: &str, msb: &str, document: &str) -> String {
    serde_json::json!(["received-35003", esa, msb, document]).to_string()
}

/// SG3 DOC belongs to the participants and the inspection point of its original column.
pub(crate) fn inspection_key(
    direction: Direction,
    pid: u32,
    sender: &str,
    receiver: &str,
    location: (&str, Option<&str>),
    document: &str,
) -> String {
    use sha2::{Digest as _, Sha256};
    let address =
        serde_json::json!([direction, pid, sender, receiver, location, document]).to_string();
    format!("insrpt:{}", hex::encode(Sha256::digest(address.as_bytes())))
}

/// QUOTES 15002 is addressed to one LF for one Marktlokation.
pub(crate) fn billing_offer_key(msb: &str, lf: &str, location: &str, document: &str) -> String {
    serde_json::json!(["wim-15002", msb, lf, location, document]).to_string()
}

/// Keep the inbound order distinct from the issuing side's ORDRSP lookup.
pub(crate) fn received_billing_end_key(
    issuer: &str,
    respondent: &str,
    location: &str,
    document: &str,
) -> String {
    serde_json::json!(["received-17006", issuer, respondent, location, document]).to_string()
}

/// ORDRSP AHB 1.1b ch. 4.14 pp. 57–59 restates the 17006 document, execution day and respondent’s tree.
pub(crate) fn billing_end_key(
    issuer: &str,
    respondent: &str,
    document: &str,
    day: &str,
    tree: &str,
) -> String {
    serde_json::json!(["wim-17006", issuer, respondent, document, day, tree]).to_string()
}

/// An ESA order, offer or cancellation belongs to its two market parties and document family.
pub(crate) fn esa_document_key(esa: &str, msb: &str, original_pid: u32, document: &str) -> String {
    serde_json::json!(["esa-document", original_pid, esa, msb, document]).to_string()
}

/// SG11 NAD+MS, NAD+MR and the single LOC+172 owned by NAD+DP, before the first line.
pub(crate) fn quotation_parties_location(
    msg: &edi_energy::AnyMessage,
) -> Option<(&str, &str, &str)> {
    use edi_energy::EdiEnergyMessage as _;
    // Only the equipment takeover also serves Gas (QUOTES 1.1a / REQOTE 1.2 ch. 4.1).
    let equipment = matches!(
        msg.detect_pruefidentifikator().ok()?.as_u32(),
        15001 | 35001
    );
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
                        let value = segment.component_str(1, 0)?;
                        edi_energy::AgencyCode::for_mp_id(value)?;
                        match segment.component_str(1, 2)? {
                            "9" | "293" => {}
                            "332" if equipment => {}
                            _ => return None,
                        }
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

/// IFTSTA 21033 identifies the original in its own consignment and status.
pub(crate) fn quotation_refusal(
    msg: &edi_energy::AnyMessage,
) -> Option<edi_energy::messages::iftsta::QuotationRefusal<'_>> {
    let edi_energy::AnyMessage::Iftsta(report) = msg else {
        return None;
    };
    report.quotation_refusal()
}
