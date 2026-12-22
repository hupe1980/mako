//! Adapters for ORDERS whose recipient owes an answer: the GNB's Anfrage
//! Sperrung Gas (17116, `geli-gas-sperrung-msb`) and the GPKE Teil 3
//! Konfiguration ORDERS, the Einrichtung 17134 / 17135 included
//! (`gpke-konfiguration-aenderung`, receiving side).

use super::*;

/// The `NAD+MS` and `NAD+MR` MP-IDs, the first `SG2 LOC` DE 3225 and the
/// `BGM` DE 1004 of an inbound ORDERS.
pub(super) struct OrdersKopf {
    /// `NAD+MS`.
    pub sender: String,
    /// `NAD+MR`.
    pub empfaenger: String,
    /// The first `LOC` DE 3225.
    pub lokation: String,
    /// `BGM` DE 1004.
    pub dokumentennummer: String,
    /// `BGM` DE 1001.
    pub bgm: String,
    /// `IMD` DE 7081 (C272, element 2), when present.
    pub leistung: Option<String>,
}

/// ORDERS AHB 1.1b, pp. 103–104 binds the direct delivery point and its LF in separate NAD groups.
fn assigned_supplier(
    order: &edi_energy::messages::orders::OrdersMessage,
    location: &str,
) -> Option<MarktpartnerCode> {
    let header = order
        .segments()
        .split(|s| matches!(s.tag.as_ref(), "LIN" | "UNS"))
        .next()?;
    if location.is_empty()
        || header
            .iter()
            .any(|s| s.tag == "IMD" && s.component_str(1, 0) == Some("Z66"))
    {
        return None;
    }
    let mut delivery_point = false;
    let mut supplier = None;
    for group in header.chunk_by(|_, next| next.tag != "NAD") {
        let (nad, fields) = group.split_first()?;
        if nad.tag != "NAD" {
            continue;
        }
        match nad.element_str(0) {
            Some("DP") => {
                let mut locations = fields.iter().filter(|s| s.tag == "LOC");
                let loc = locations.next()?;
                if delivery_point
                    || loc.component_str(0, 0) != Some("172")
                    || loc.component_str(1, 0) != Some(location)
                    || locations.next().is_some()
                {
                    return None;
                }
                delivery_point = true;
            }
            Some("SU") => {
                let mut refs = fields.iter().filter(|s| {
                    s.tag == "RFF"
                        && s.component_str(0, 0) == Some("Z18")
                        && s.component_str(0, 1) == Some(location)
                });
                if refs.next().is_some() {
                    if refs.next().is_some() || supplier.is_some() {
                        return None;
                    }
                    supplier = Some(MarktpartnerCode::new(nad.component_str(1, 0)?));
                }
            }
            _ => {}
        }
    }
    delivery_point.then_some(supplier).flatten()
}

pub(super) fn orders_kopf(o: &edi_energy::messages::orders::OrdersMessage) -> OrdersKopf {
    let party = |n: Option<&edi_energy::messages::segments::Nad>| {
        n.and_then(|n| n.party_id.as_deref())
            .unwrap_or("")
            .to_owned()
    };
    let lokation = o
        .segments()
        .iter()
        .find(|s| s.tag == "LOC")
        .and_then(|s| s.component_str(1, 0))
        .unwrap_or("")
        .to_owned();
    let bgm_segment = o.segments().iter().find(|s| s.tag == "BGM");
    let dokumentennummer = bgm_segment
        .and_then(|s| s.component_str(1, 0))
        .unwrap_or("")
        .to_owned();
    let bgm = bgm_segment
        .and_then(|s| s.component_str(0, 0))
        .unwrap_or("")
        .to_owned();
    let leistung = o
        .segments()
        .iter()
        .find(|s| s.tag == "IMD")
        .and_then(|s| s.component_str(1, 0))
        .filter(|v| !v.is_empty())
        .map(str::to_owned);
    OrdersKopf {
        bgm,
        leistung,
        sender: party(o.sender()),
        empfaenger: party(o.receiver()),
        lokation,
        dokumentennummer,
    }
}

/// Hash the EDIFACT business content independently of interchange and delivery references.
pub(super) fn order_content_digest(
    o: &edi_energy::messages::orders::OrdersMessage,
) -> Result<String, EngineError> {
    super::message_content_digest(o.assoc_code(), o.segments())
}

/// Build an [`AdapterRegistry`] for
/// [`mako_geli_gas::sperrung_msb::GeliGasSperrungMsbWorkflow`]: the gMSB's copy
/// of the GNB's Anfrage Sperrung (ORDERS 17116) becomes `ReceiveAnfrage`.
#[must_use]
pub fn geli_gas_sperrung_msb_registry()
-> AdapterRegistry<mako_geli_gas::sperrung_msb::GeliGasSperrungMsbWorkflow> {
    use mako_geli_gas::sperrung_msb::{AnfrageSperrungGas, SperrungMsbGasCommand};
    let mut registry = AdapterRegistry::new();
    registry.register(FnAdapter::new(
        is_known_fv,
        |raw: &dyn Any, _fv: &FormatVersion| {
            let msg = raw.downcast_ref::<AnyMessage>().ok_or_else(|| {
                EngineError::Deserialization(
                    "expected AnyMessage for GeLi Gas Sperrung gMSB adapter".into(),
                )
            })?;
            let AnyMessage::Orders(o) = msg else {
                return Err(EngineError::Deserialization(
                    "GeLi Gas Sperrung gMSB adapter: expected ORDERS 17116".into(),
                ));
            };
            let pid = msg
                .detect_pruefidentifikator()
                .map_err(|e| {
                    EngineError::Deserialization(format!(
                        "GeLi Gas Sperrung gMSB adapter: PID detection failed: {e}"
                    ))
                })
                .and_then(convert_pid)?;
            let (validation_passed, validation_errors) = super::ahb_verdict(msg);
            let kopf = orders_kopf(o);
            Ok(SperrungMsbGasCommand::ReceiveAnfrage {
                pid,
                anfrage: AnfrageSperrungGas {
                    content_digest: order_content_digest(o)?,
                    netzbetreiber: mako_engine::types::MarktpartnerCode::new(kopf.sender),
                    msb: mako_engine::types::MarktpartnerCode::new(kopf.empfaenger),
                    malo: mako_engine::types::MaLo::new(kopf.lokation),
                    dokumentennummer: kopf.dokumentennummer,
                    message_ref: MessageRef::new(msg.message_ref()),
                },
                validation_passed,
                validation_errors,
            })
        },
    ));
    registry
}

/// Build an [`AdapterRegistry`] for the receiving side of
/// [`mako_gpke::GpkeKonfigurationAenderungWorkflow`]: an inbound GPKE Teil 3
/// ORDERS (17118, 17120–17123, 17128–17131, 17133–17135) becomes
/// `ReceiveAuftrag`.
#[must_use]
pub fn gpke_konfiguration_auftrag_registry()
-> AdapterRegistry<mako_gpke::GpkeKonfigurationAenderungWorkflow> {
    use mako_gpke::KonfigurationAenderungCommand;
    use mako_gpke::konfiguration_aenderung::EingangAuftrag;
    let mut registry = AdapterRegistry::new();
    registry.register(FnAdapter::new(
        is_known_fv,
        |raw: &dyn Any, _fv: &FormatVersion| {
            let msg = raw.downcast_ref::<AnyMessage>().ok_or_else(|| {
                EngineError::Deserialization(
                    "expected AnyMessage for GPKE Konfiguration Auftrag adapter".into(),
                )
            })?;
            let AnyMessage::Orders(o) = msg else {
                return Err(EngineError::Deserialization(
                    "GPKE Konfiguration Auftrag adapter: expected ORDERS".into(),
                ));
            };
            let pid = msg
                .detect_pruefidentifikator()
                .map_err(|e| {
                    EngineError::Deserialization(format!(
                        "GPKE Konfiguration Auftrag adapter: PID detection failed: {e}"
                    ))
                })
                .and_then(convert_pid)?;
            let (validation_passed, validation_errors) = super::ahb_verdict(msg);
            let kopf = orders_kopf(o);
            Ok(KonfigurationAenderungCommand::ReceiveAuftrag {
                pid,
                auftrag: EingangAuftrag {
                    backend_values: matches!(pid.as_u32(), 17130 | 17131)
                        && msg
                            .segments()
                            .iter()
                            .any(|s| s.tag == "LIN" && s.component_str(1, 0) == Some("Z67")),
                    assigned_supplier: if pid.as_u32() == 17_134 && kopf.bgm == "Z92" {
                        assigned_supplier(o, &kopf.lokation)
                    } else {
                        None
                    },
                    absender: mako_engine::types::MarktpartnerCode::new(kopf.sender),
                    empfaenger: mako_engine::types::MarktpartnerCode::new(kopf.empfaenger),
                    lokation: Some(kopf.lokation).filter(|l| !l.is_empty()),
                    dokumentennummer: kopf.dokumentennummer,
                    bgm: kopf.bgm,
                    definition: if pid.as_u32() == 17_122 {
                        super::gpke::definition_references(msg).unwrap_or_default()
                    } else {
                        Default::default()
                    },
                    message_ref: MessageRef::new(msg.message_ref()),
                },
                validation_passed,
                validation_errors,
            })
        },
    ));
    registry
}

/// Build an [`AdapterRegistry`] for the MSBN's side of the Geräteübernahme
/// ([`mako_wim::geraeteubernahme_msbn::WimGeraeteubernahmeMsbnWorkflow`]): an
/// inbound ORDRSP 19001 / 19002 / 19015 / 19016 becomes `ReceiveAntwort`, with
/// its `SG2 AJT` code and Codeliste and the `SG3 NAD+VY` Eigentümer.
#[must_use]
pub fn wim_geraeteubernahme_msbn_registry()
-> AdapterRegistry<mako_wim::geraeteubernahme_msbn::WimGeraeteubernahmeMsbnWorkflow> {
    use mako_wim::geraeteubernahme_msbn::{MsbaAntwort, MsbnAuftrag, MsbnCommand, beantwortet};
    let mut registry = AdapterRegistry::new();
    registry.register(FnAdapter::new(
        is_known_fv,
        |raw: &dyn Any, _fv: &FormatVersion| {
            let msg = raw.downcast_ref::<AnyMessage>().ok_or_else(|| {
                EngineError::Deserialization(
                    "expected AnyMessage for WiM Geräteübernahme MSBN adapter".into(),
                )
            })?;
            let AnyMessage::Ordrsp(o) = msg else {
                return Err(EngineError::Deserialization(
                    "WiM Geräteübernahme MSBN adapter: expected ORDRSP".into(),
                ));
            };
            let pid = msg
                .detect_pruefidentifikator()
                .map_err(|e| {
                    EngineError::Deserialization(format!(
                        "WiM Geräteübernahme MSBN adapter: PID detection failed: {e}"
                    ))
                })
                .and_then(convert_pid)?;
            let (order_pid, _) = beantwortet(pid.as_u32()).ok_or_else(|| {
                EngineError::Deserialization(format!("ORDRSP {pid} does not answer an MSBN order"))
            })?;
            let document = crate::orchestrator::market_reference::header_order_reference(msg, "ON")
                .ok_or_else(|| {
                    EngineError::Deserialization(format!("ORDRSP {pid} requires one SG1 RFF+ON"))
                })?;
            let party = |role: &str| {
                let mut parties = o
                    .segments()
                    .iter()
                    .filter(|s| s.tag == "NAD" && s.component_str(0, 0) == Some(role));
                let id = parties
                    .next()
                    .and_then(|s| s.component_str(1, 0))
                    .filter(|id| {
                        id.len() == 13
                            && id.bytes().all(|b| b.is_ascii_digit())
                            && parties.next().is_none()
                    })
                    .ok_or_else(|| {
                        EngineError::Deserialization(format!(
                            "ORDRSP {pid} requires exactly one MP-ID for NAD+{role}"
                        ))
                    })?;
                Ok::<_, EngineError>(MarktpartnerCode::new(id))
            };
            let original = MsbnAuftrag {
                pid: Pruefidentifikator::new(order_pid)
                    .map_err(|e| EngineError::Deserialization(e.to_string()))?,
                msbn: party("MR")?,
                msba: party("MS")?,
                dokumentennummer: document.to_owned(),
            };
            let ajt = o.segments().iter().find(|s| s.tag == "AJT");
            let eigentuemer = o
                .segments()
                .iter()
                .find(|s| s.tag == "NAD" && s.component_str(0, 0) == Some("VY"))
                .and_then(|s| s.component_str(1, 0))
                .filter(|v| !v.is_empty())
                .map(mako_engine::types::MarktpartnerCode::new);
            Ok(MsbnCommand::ReceiveAntwort {
                antwort: MsbaAntwort {
                    content_digest: super::message_content_digest(o.assoc_code(), o.segments())?,
                    original,
                    pid,
                    antwortcode: ajt
                        .and_then(|s| s.component_str(0, 0))
                        .filter(|v| !v.is_empty())
                        .map(str::to_owned),
                    codeliste: ajt
                        .and_then(|s| s.component_str(1, 0))
                        .filter(|v| !v.is_empty())
                        .map(str::to_owned),
                    eigentuemer,
                    document_number: o
                        .bgm()
                        .and_then(|bgm| bgm.document_id.as_deref())
                        .filter(|n| !n.is_empty())
                        .ok_or_else(|| {
                            EngineError::Deserialization(format!(
                                "ORDRSP {pid} requires a BGM document number"
                            ))
                        })?
                        .to_owned(),
                },
            })
        },
    ));
    registry
}
