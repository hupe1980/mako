//! The replies that reach an LF waiting on its Sperr- or Entsperrauftrag.

use super::*;
use crate::orchestrator::market_reference::{
    header_order_reference, supplier_order, suspension_cancellation_key, suspension_status_key,
};
use mako_engine::{
    message_adapter::AdapterRegistry,
    sperrung_lf::{SperrSparte, SperrungLfCommand, SperrungLfWorkflow},
};

impl EdifactIngestDispatcher {
    /// Resume the addressed order: 19116/19117 answer it, 19128/19129 answer
    /// its Stornierung, 21039 reports what happened on site.
    pub(super) async fn resume_supplier_suspension<S: SperrSparte>(
        &self,
        registry: &AdapterRegistry<SperrungLfWorkflow<S>>,
        msg: &AnyMessage,
        pid: u32,
        inbound: Inbound<'_>,
    ) -> Result<IngestOutcome, EngineError> {
        let skipped = |reason| {
            Ok(IngestOutcome::Skipped {
                workflow_name: S::WORKFLOW_NAME,
                reason,
            })
        };
        if !matches!(pid, 19116 | 19117 | 19128 | 19129 | 21039) {
            return skipped("pid_not_in_resume_table");
        }
        let cmd = registry.dispatch(msg, &detect_format_version(msg))?;
        let key = if let SperrungLfCommand::ReceiveIftsta {
            document_at,
            receiver,
            sender,
            location_id,
            order_pid,
            ..
        } = &cmd
        {
            if *document_at > inbound.received_at {
                return Err(EngineError::Deserialization(
                    "IFTSTA document date exceeds receipt".into(),
                ));
            }
            if self.mp_id_registry.as_ref().is_some_and(|registry| {
                registry.ahb_rolle(receiver.as_str()) != Some("LF")
                    || registry.sparte_of(receiver.as_str()) != Some(S::SPARTE.into())
            }) {
                return skipped("unaddressed_recipient");
            }
            suspension_status_key(
                receiver.as_str(),
                sender.as_str(),
                location_id.as_str(),
                order_pid.as_u32(),
            )
        } else {
            supplier_suspension_ordrsp_key(msg, pid, S::SPARTE).unwrap_or_default()
        };
        self.resume_by_key::<SperrungLfWorkflow<S>>(inbound, &key, S::WORKFLOW_NAME, cmd)
            .await
    }
}

fn supplier_suspension_ordrsp_key(
    msg: &AnyMessage,
    pid: u32,
    sparte: mako_engine::types::Sparte,
) -> Option<String> {
    let order_pid = match suspension_reply_operation(msg, pid, sparte)? {
        "Z51" => 17115,
        "Z52" => 17117,
        _ => return None,
    };
    let cancellation = matches!(pid, 19128 | 19129);
    let document = header_order_reference(msg, if cancellation { "ACW" } else { "ON" })?;
    let lf = msg.nad_receiver()?;
    let nb = msg.nad_sender()?;
    let original = supplier_order(lf, nb, document, order_pid);
    original.is_valid().then(|| {
        if cancellation {
            suspension_cancellation_key(lf, nb, document, order_pid)
        } else {
            original.key("")
        }
    })
}
