//! The NB's ear in the Sperrprozess — one reader for both Sparten.
//!
//! | PID | Message | Sender | Command |
//! |---|---|---|---|
//! | 17115 / 17117 | ORDERS Sperr-/Entsperrauftrag | LF | `ReceiveSperrung` |
//! | 19118 / 19119 | ORDRSP on the Anfrage Sperrung 17116 | MSB | `ReceiveMsbAntwort` |
//! | 39000 | ORDCHG Stornierung | LF | `ReceiveStornierung` |
//!
//! The messages have the same shape in Strom and Gas (ORDERS AHB 1.1b
//! Kap. 4.3, ORDRSP AHB 1.1b Kap. 4.3, ORDCHG AHB 1.1 Kap. 3.1).

use super::*;
use mako_engine::payload::{RestorationHours, SupplierOrderTiming};
use mako_engine::sperrung_nb::{
    SperrSparteNb, SperrungNbCommand, SperrungNbWorkflow, Treffpunkt, Vorgaben,
};

/// The Strom reader.
#[must_use]
pub fn gpke_sperrung_registry(
    received_at: time::OffsetDateTime,
) -> AdapterRegistry<GpkeSperrungWorkflow> {
    sperrung_nb_registry(received_at)
}

/// The Gas reader.
#[must_use]
pub fn geli_gas_sperrung_nb_registry(
    received_at: time::OffsetDateTime,
) -> AdapterRegistry<GeliGasSperrungNbWorkflow> {
    sperrung_nb_registry(received_at)
}

/// The reader of Sparte `S` for a message that arrived at `received_at`.
#[must_use]
pub fn sperrung_nb_registry<S: SperrSparteNb>(
    received_at: time::OffsetDateTime,
) -> AdapterRegistry<SperrungNbWorkflow<S>> {
    let mut registry = AdapterRegistry::new();
    registry.register(FnAdapter::new(
        is_known_fv,
        move |raw: &dyn Any, _fv: &FormatVersion| {
            let msg = raw.downcast_ref::<AnyMessage>().ok_or_else(|| {
                EngineError::Deserialization("expected AnyMessage for Sperrung NB adapter".into())
            })?;
            let pid = msg
                .detect_pruefidentifikator()
                .map_err(|e| {
                    EngineError::Deserialization(format!(
                        "Sperrung NB adapter: PID detection failed: {e}"
                    ))
                })
                .and_then(convert_pid)?;
            let message_ref = MessageRef::new(msg.message_ref());
            let sender = MarktpartnerCode::new(msg.nad_sender().unwrap_or(""));

            match (msg, pid.as_u32()) {
                (AnyMessage::Orders(o), 17115 | 17117) => {
                    let (validation_passed, validation_errors) = super::ahb_verdict(msg);
                    Ok(SperrungNbCommand::ReceiveSperrung {
                        document_number: o
                            .bgm()
                            .and_then(|b| b.document_id.clone())
                            .unwrap_or_default(),
                        content_digest: super::msb_eingang::order_content_digest(o)?,
                        pid,
                        sender,
                        receiver: MarktpartnerCode::new(msg.nad_receiver().unwrap_or("")),
                        location_id: MaLo::new(
                            wert(o.segments(), "LOC", "172", 1, 0).unwrap_or_default(),
                        ),
                        document_date: o
                            .dtm()
                            .iter()
                            .find(|d| d.is_document_date())
                            .and_then(|d| super::parse_dtm_datetime(d.value_str()?, Some("303"))),
                        message_ref,
                        vorgaben: Box::new(vorgaben(o.segments())),
                        validation_passed,
                        validation_errors,
                    })
                }
                (AnyMessage::Ordrsp(_), 19118 | 19119) => {
                    Ok(SperrungNbCommand::ReceiveMsbAntwort {
                        pid,
                        is_confirmed: pid.as_u32() == 19118,
                        message_ref,
                    })
                }
                (AnyMessage::Ordchg(o), 39000) => Ok(SperrungNbCommand::ReceiveStornierung {
                    pid,
                    // The answer echoes it in SG1 RFF+ACW (ORDRSP AHB 1.1b Kap. 4.3.2).
                    document_number: o
                        .bgm()
                        .and_then(|b| b.document_id.clone())
                        .filter(|id| !id.is_empty())
                        .ok_or_else(|| {
                            EngineError::Deserialization(
                                "ORDCHG 39000 without a BGM document number cannot be answered"
                                    .into(),
                            )
                        })?,
                    sender,
                    message_ref,
                    received_at,
                }),
                (_, other) => Err(EngineError::Deserialization(format!(
                    "Sperrung NB adapter: unexpected {other} (expected ORDERS 17115/17117, ORDRSP \
                     19118/19119 or ORDCHG 39000)"
                ))),
            }
        },
    ));
    registry
}

/// The first non-empty value at `element`/`component` of a `tag+qualifier` segment.
fn wert<'a>(
    segments: &'a [edifact::OwnedSegment],
    tag: &str,
    qualifier: &str,
    element: usize,
    component: usize,
) -> Option<&'a str> {
    segments
        .iter()
        .find(|s| s.tag == tag && s.component_str(0, 0) == Some(qualifier))
        .and_then(|s| s.component_str(element, component))
        .filter(|v| !v.trim().is_empty())
}

/// The filled components of one element in order. A free text is joined without
/// a separator: the sender cuts it at the component length, not at a word.
fn teile(
    segments: &[edifact::OwnedSegment],
    tag: &str,
    qualifier: &str,
    element: usize,
    trenner: &str,
) -> Option<String> {
    let segment = segments
        .iter()
        .find(|s| s.tag == tag && s.component_str(0, 0) == Some(qualifier))?;
    let teile: Vec<&str> = (0..5)
        .filter_map(|c| segment.component_str(element, c))
        .filter(|v| !v.is_empty())
        .collect();
    let text = teile.join(trenner);
    (!text.trim().is_empty()).then_some(text)
}

/// What the order asks of the field work — ORDERS AHB 1.1b Kap. 4.3.
fn vorgaben(segments: &[edifact::OwnedSegment]) -> Vorgaben {
    let zeitpunkt = |qualifier| {
        let segment = segments
            .iter()
            .find(|s| s.tag == "DTM" && s.component_str(0, 0) == Some(qualifier))?;
        super::parse_dtm_datetime(segment.component_str(0, 1)?, segment.component_str(0, 2))
    };
    let arbeitszeit = || {
        segments
            .iter()
            .filter(|s| s.tag == "IMD")
            .find_map(|s| match s.component_str(1, 0)? {
                "Z53" => Some(RestorationHours::WorkingHours),
                "Z54" => Some(RestorationHours::IncludingOutsideWorkingHours),
                _ => None,
            })
    };
    let treffpunkt = Treffpunkt {
        hinweis: teile(segments, "NAD", "Z24", 2, ""),
        // C059 holds street, supplement and house number in components of
        // their own.
        strasse: teile(segments, "NAD", "Z24", 4, " "),
        plz: wert(segments, "NAD", "Z24", 7, 0).map(str::to_owned),
        ort: wert(segments, "NAD", "Z24", 5, 0).map(str::to_owned),
        land: wert(segments, "NAD", "Z24", 8, 0).map(str::to_owned),
    };
    Vorgaben {
        timing: zeitpunkt("203")
            .map(SupplierOrderTiming::CourtAppointment)
            .or_else(|| zeitpunkt("469").map(SupplierOrderTiming::EarliestStart))
            .or_else(|| arbeitszeit().map(SupplierOrderTiming::Restore)),
        treffpunkt: (treffpunkt != Treffpunkt::default()).then_some(treffpunkt),
        hinweis: teile(segments, "FTX", "ACB", 3, ""),
    }
}
