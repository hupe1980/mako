//! What reaches an NB in the Sperrprozess, one handler for both Sparten.

use super::*;
use mako_engine::sperrung_nb::{SperrSparteNb, SperrungNbWorkflow};

impl EdifactIngestDispatcher {
    /// 17115/17117 open the order, 19118/19119 bring the MSB's answer to the
    /// Anfrage Sperrung, 39000 cancels the order.
    ///
    /// The order and its Stornierung each open the NB's own answer window of
    /// `mako_fristen::antwort`. The APERAK window is a separate clock, opened by
    /// `dispatch` for every message.
    pub(super) async fn receive_sperrung_nb<S: SperrSparteNb>(
        &self,
        msg: &AnyMessage,
        pid: u32,
        inbound: Inbound<'_>,
    ) -> Result<IngestOutcome, EngineError> {
        if !matches!(pid, 17115 | 17117 | 19118 | 19119 | 39000) {
            return Ok(IngestOutcome::Skipped {
                workflow_name: S::WORKFLOW_NAME,
                reason: "pid_not_in_dispatch_table",
            });
        }
        let fv = detect_format_version(msg);
        let raw: &(dyn Any + Sync) = msg;
        let cmd = adapters::sperrung_nb_registry::<S>(inbound.received_at).dispatch(raw, &fv)?;
        match pid {
            17115 | 17117 => {
                let key = received_suspension_key(msg, pid).unwrap_or_default();
                let due_at = antwort_due_at(pid, inbound.received_at);
                let malo_id = extract_malo_from_msg(msg);
                let _guard = self.key_locks.acquire(malo_id.as_str()).await;
                self.spawn_or_resume_keyed::<SperrungNbWorkflow<S>>(
                    inbound,
                    &key,
                    S::WORKFLOW_NAME,
                    cmd,
                    &fv,
                    &[(S::ANTWORT_WINDOW_LABEL, due_at)],
                    &[malo_id.as_str()],
                    Some(occupied_by_own_reference),
                )
                .await
            }
            39000 => {
                let key = received_suspension_key(msg, pid).unwrap_or_default();
                let due_at = antwort_due_at(pid, inbound.received_at);
                self.resume_by_key_indexing::<SperrungNbWorkflow<S>>(
                    inbound,
                    &key,
                    S::WORKFLOW_NAME,
                    cmd,
                    &[(S::STORNIERUNG_WINDOW_LABEL, due_at)],
                    &[],
                )
                .await
            }
            _ => {
                let key = blocking_order_reply_key(msg, pid, S::SPARTE);
                self.resume_by_key::<SperrungNbWorkflow<S>>(inbound, &key, S::WORKFLOW_NAME, cmd)
                    .await
            }
        }
    }
}
