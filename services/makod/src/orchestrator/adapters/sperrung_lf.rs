//! The LF's ear in the Sperrprozess — one reader for both Sparten.
//!
//! The ORDRSP and the IFTSTA 21039 have the same shape in Strom and Gas (ORDRSP
//! AHB 1.1b Kap. 4.3, IFTSTA AHB 2.1 Kap. 7.2); only the Entscheidungsbaum the
//! 21039 names differs, and [`SperrSparte::SPARTE`] picks it.

use super::*;
use mako_engine::sperrung_lf::{
    ExecutionStatus, SperrSparte, SperrungLfCommand, SperrungLfWorkflow,
};

/// The Strom reader.
#[must_use]
pub fn gpke_sperrung_lf_registry() -> AdapterRegistry<GpkeSperrungLfWorkflow> {
    sperrung_lf_registry()
}

/// The Gas reader.
#[must_use]
pub fn geli_gas_sperrung_lf_registry() -> AdapterRegistry<GeliGasSperrungLfWorkflow> {
    sperrung_lf_registry()
}

/// Adapt the addressed suspension order and cancellation replies at the LF.
fn sperrung_lf_registry<S: SperrSparte>() -> AdapterRegistry<SperrungLfWorkflow<S>> {
    let mut registry = AdapterRegistry::new();
    registry.register(FnAdapter::new(
        is_known_fv,
        |raw: &dyn Any, _fv: &FormatVersion| {
            let msg = raw.downcast_ref::<AnyMessage>().ok_or_else(|| {
                EngineError::Deserialization("expected AnyMessage for Sperrung LF adapter".into())
            })?;

            let pid = msg
                .detect_pruefidentifikator()
                .map_err(|e| {
                    EngineError::Deserialization(format!(
                        "Sperrung LF adapter: PID detection failed: {e}"
                    ))
                })
                .and_then(convert_pid)?;
            let message_ref = MessageRef::new(msg.message_ref());

            match msg {
                AnyMessage::Ordrsp(o) => {
                    let sender = MarktpartnerCode::new(
                        o.sender().and_then(|n| n.party_id.as_deref()).unwrap_or(""),
                    );
                    match pid.as_u32() {
                        // Bestätigung/Ablehnung of the LF's Sperrauftrag (ORDERS 17115).
                        19116 | 19117 => Ok(SperrungLfCommand::ReceiveOrdrsp {
                            pid,
                            is_confirmed: pid.as_u32() == 19116,
                            message_ref,
                            sender,
                            reason: None,
                        }),
                        // Bestätigung/Ablehnung of the LF's Stornierung (ORDCHG 39000).
                        19128 | 19129 => Ok(SperrungLfCommand::ReceiveStornoOrdrsp {
                            pid,
                            is_confirmed: pid.as_u32() == 19128,
                            message_ref,
                            sender,
                        }),
                        other => Err(EngineError::Deserialization(format!(
                            "Sperrung LF adapter: unexpected ORDRSP PID {other} \
                             (expected 19116/19117/19128/19129)"
                        ))),
                    }
                }
                AnyMessage::Iftsta(_) if pid.as_u32() == 21039 => {
                    suspension_status_report(msg, S::SPARTE, pid, message_ref)
                }
                _ => Err(EngineError::Deserialization(
                    "Sperrung LF adapter: expected ORDRSP (19116/19117/19128/19129) or \
                     IFTSTA (21039)"
                        .into(),
                )),
            }
        },
    ));
    registry
}

/// IFTSTA AHB 2.1 ch. 7.2, pp. 45–48. One report addresses one operation at one MaLo.
fn suspension_status_report(
    msg: &AnyMessage,
    sparte: mako_engine::types::Sparte,
    pid: Pruefidentifikator,
    message_ref: MessageRef,
) -> Result<SperrungLfCommand, EngineError> {
    let invalid = || {
        EngineError::Deserialization(
            "IFTSTA 21039 requires one addressed MaLo and a valid Z37/Z38 execution status".into(),
        )
    };
    let segments = msg.segments();
    let mut groups = segments.split(|segment| segment.tag == "CNI");
    let header = groups.next().ok_or_else(invalid)?;
    let transaction = groups.next().ok_or_else(invalid)?;
    if groups.next().is_some() {
        return Err(invalid());
    }
    let party = |role: &str| {
        let mut parties = header
            .iter()
            .filter(|s| s.tag == "NAD" && s.component_str(0, 0) == Some(role));
        let id = parties.next()?.component_str(1, 0)?;
        (parties.next().is_none() && id.len() == 13 && id.bytes().all(|b| b.is_ascii_digit()))
            .then(|| MarktpartnerCode::new(id))
    };
    let mut locations = transaction
        .iter()
        .filter(|s| s.tag == "LOC" && s.component_str(0, 0) == Some("172"));
    let location = locations
        .next()
        .and_then(|s| s.component_str(1, 0))
        .filter(|v| !v.is_empty())
        .ok_or_else(invalid)?;
    let mut reports = transaction.iter().filter(|s| s.tag == "STS");
    let report = reports.next().ok_or_else(invalid)?;
    if locations.next().is_some() || reports.next().is_some() {
        return Err(invalid());
    }
    let (order_pid, outcome) = ExecutionStatus::from_sts(
        sparte,
        report.component_str(0, 0).ok_or_else(invalid)?,
        report.component_str(1, 0).ok_or_else(invalid)?,
        report.component_str(2, 0).ok_or_else(invalid)?,
        report.component_str(2, 1).ok_or_else(invalid)?,
    )
    .ok_or_else(invalid)?;
    if !super::ahb_verdict(msg).0 {
        return Err(invalid());
    }
    let timestamp = |scope: &[edifact::OwnedSegment], qualifier: &str| {
        let mut dates = scope
            .iter()
            .filter(|s| s.tag == "DTM" && s.component_str(0, 0) == Some(qualifier));
        let date = dates.next()?;
        let value = date.component_str(0, 1)?;
        if dates.next().is_some()
            || date.component_str(0, 2) != Some("303")
            || !value.ends_with("+00")
        {
            return None;
        }
        super::parse_dtm_datetime(value, Some("303"))
    };
    let document_at = timestamp(header, "137").ok_or_else(invalid)?;
    let outcome_at = if outcome == ExecutionStatus::Executed {
        // IFTSTA AHB 2.1 ch. 7.2, pp. 46–47: [77]/[80], [495], [931].
        timestamp(transaction, "293")
            .filter(|completed| *completed <= document_at)
            .ok_or_else(invalid)?
    } else {
        document_at
    };
    Ok(SperrungLfCommand::ReceiveIftsta {
        document_at,
        outcome_at,
        sender: party("MS").ok_or_else(invalid)?,
        receiver: party("MR").ok_or_else(invalid)?,
        location_id: MaLo::new(location),
        order_pid: Pruefidentifikator::new(order_pid).map_err(EngineError::Deserialization)?,
        outcome,
        pid,
        message_ref,
    })
}
