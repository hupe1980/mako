//! Render the CONTRL from the decision recorded at receipt.

use super::*;

/// Render one receipt or rejection with the UNB address and decisions retained at ingest.
pub(super) fn render_contrl(
    p: &serde_json::Value,
    msg: &OutboxMessage,
) -> Result<RenderedInterchange, RenderError> {
    let mt = "CONTRL";

    let sender = require_str(p, mt, "sender")?;
    let interchange_ref = require_str(p, mt, "interchange_ref")?;
    // Stated, never defaulted: a CONTRL says either „syntaktisch fehlerfrei
    // empfangen" or „zurückgewiesen und nicht weiterbearbeitet", and both are
    // binding statements to the counterparty. Defaulting the flag would make the
    // confirming one out of an absent decision.
    let accepted = p
        .get("accepted")
        .and_then(serde_json::Value::as_bool)
        .ok_or_else(|| RenderError::MissingField {
            message_type: mt.into(),
            field: "accepted (UCI DE 0083: true = 7 Übertragung bestätigt, \
                    false = 4 zurückgewiesen)"
                .into(),
        })?;
    let message_ref = match p.get("message_ref") {
        Some(_) => require_str(p, mt, "message_ref")?.to_owned(),
        None => msg_ref_from_uuid(&msg.causation_event_id.to_string()),
    };

    let release = release_for(msg, MessageType::Contrl, ReleaseTrack::Short)?;

    let receiver = require_str(p, mt, "receiver")?;
    if receiver != msg.recipient.as_ref() {
        return Err(RenderError::BuilderError(
            "CONTRL recipient differs from the original sender".into(),
        ));
    }
    let builder = builders::ContrlBuilder::new(release)
        .sender(sender)
        .receiver(receiver)
        .interchange_ref(interchange_ref)
        .message_ref(message_ref)
        .answering(receiver, require_str(p, mt, "original_receiver")?)
        .subject_qualifiers(
            require_str(p, mt, "original_sender_qualifier")?,
            require_str(p, mt, "original_receiver_qualifier")?,
        );
    let fehler: Vec<crate::contrl_ack::NachrichtenFehler> = match p.get("messages") {
        Some(v) if !v.is_null() => {
            serde_json::from_value(v.clone()).map_err(|e| RenderError::MissingField {
                message_type: mt.into(),
                field: format!("messages (SG1 UCM report): {e}").into(),
            })?
        }
        _ => Vec::new(),
    };
    let error = p.get("syntax_error").filter(|value| !value.is_null());
    let serialized = match (accepted, error, fehler.is_empty()) {
        (true, None, true) => builder.accept().serialize(),
        (false, Some(_), true) => builder.reject(require_str(p, mt, "syntax_error")?).serialize(),
        (false, None, false) => {
            let reports = fehler.iter().enumerate()
                .map(|(index, fault)| fault.report(index))
                .collect::<Result<Vec<_>, _>>().map_err(RenderError::BuilderError)?;
            builder.serialize_message_rejection(reports)
        }
        _ => return Err(RenderError::BuilderError(
            "CONTRL requires acceptance without faults, one interchange error, or per-message faults".into()
        )),
    };
    finish_interchange(serialized, sender, receiver, msg)
}
