//! NZR-EMob / Modell 2 ingest dispatch arms.
//!
//! Split out of the flat `ingest_dispatcher` module. The spawn/resume
//! machinery and the extraction helpers live in `super`.
//!
//! # Only the request PID spawns
//!
//! Each leg registers both its PIDs to one workflow so the router resolves the
//! answer too — but an answer arrives on a process **this side started** and
//! must resume it. Spawning on a 55239 would open a process with nothing to
//! answer and leave the real one's Frist to expire as a false timeout.
//!
//! # The answer window is registered at spawn
//!
//! A `Deadline` whose label no `on_deadline` arm matches fires into `None` and
//! is lost, so the labels come from `mako_emob::modellwechsel` and the windows
//! from `mako_fristen::antwort` — the same table `processd` reads.
//! Only the **inbound** leg gets one: it is our own answer that is owed. When
//! we sent the request, the counterparty owes the answer and `processd` watches it.

use super::*;

use mako_emob::modellwechsel::{ABMELDUNG, ANMELDUNG, LegWire, ZUORDNUNGSENDE};
use mako_emob::{EmobAbmeldungWorkflow, EmobAnmeldungWorkflow, EmobZuordnungsendeWorkflow};

/// The instant our answer to `pid` is due, from the one Antwortfristen table.
fn antwortfrist(
    pid: u32,
    received: time::OffsetDateTime,
) -> Option<(&'static str, time::OffsetDateTime)> {
    let leg = match pid {
        p if p == ANMELDUNG.anfrage_pid => ANMELDUNG,
        p if p == ZUORDNUNGSENDE.anfrage_pid => ZUORDNUNGSENDE,
        p if p == ABMELDUNG.anfrage_pid => ABMELDUNG,
        _ => return None,
    };
    let obligation = mako_fristen::antwort::antwort_obligation(pid)?;
    Some((
        leg.window_label,
        obligation
            .frist
            .due_at(received, mako_fristen::HolidayCalendar::BdewMaKo),
    ))
}

impl EdifactIngestDispatcher {
    /// Phase-2 dispatch arms for the Modell-2 workflow family:
    /// `emob-anmeldung`, `emob-zuordnungsende`, `emob-abmeldung`.
    pub(super) async fn dispatch_emob(
        &self,
        msg: &AnyMessage,
        workflow_name: &str,
        pid: u32,
        inbound: Inbound<'_>,
    ) -> Result<IngestOutcome, EngineError> {
        if let Some(registry) = &self.mp_id_registry {
            let expected = if pid == 55240 { "LF" } else { "NB" };
            if !msg.nad_receiver().is_some_and(|id| {
                registry.ahb_rolle(id) == Some(expected)
                    && registry.sparte_of(id) == Some(crate::party_registry::RoleSparte::Strom)
            }) {
                return Ok(IngestOutcome::Skipped {
                    workflow_name: "emob",
                    reason: "wrong_recipient_role",
                });
            }
        }
        let fv = detect_format_version(msg);
        let raw: &dyn Any = msg;
        macro_rules! leg {
            ($wf:ty, $wire:expr, $anfrage:ident, $antwort:ident) => {{
                let leg: LegWire = $wire;
                if pid == leg.anfrage_pid {
                    let cmd = adapters::$anfrage().dispatch(raw, &fv)?;
                    let mako_emob::modellwechsel::ModellwechselCommand::ReceiveAnfrage {
                        data, ..
                    } = &cmd
                    else {
                        unreachable!("the request adapter produces ReceiveAnfrage")
                    };
                    let reference = crate::orchestrator::market_reference::modell_2(
                        mako_service::market_reference::Direction::Inbound,
                        data,
                    );
                    if !reference.is_valid() || data.malo.as_str().is_empty() {
                        return Ok(IngestOutcome::Skipped {
                            workflow_name: <$wf>::WORKFLOW_NAME,
                            reason: "missing_market_reference",
                        });
                    }
                    let location = data.malo.as_str().to_owned();
                    let key = reference.key(&location);
                    let deadlines: Vec<_> =
                        antwortfrist(pid, inbound.received_at).into_iter().collect();
                    self.spawn_or_resume_keyed::<$wf>(
                        inbound,
                        &key,
                        <$wf>::WORKFLOW_NAME,
                        cmd,
                        &fv,
                        &deadlines,
                        &[&location],
                        Some(occupied_by_own_reference),
                    )
                    .await
                } else {
                    let AnyMessage::Utilmd(u) = msg else {
                        return Err(EngineError::Deserialization(
                            "Modell 2 requires UTILMD".into(),
                        ));
                    };
                    let Some(key) = reply_key(u, leg) else {
                        return Ok(IngestOutcome::Skipped {
                            workflow_name: <$wf>::WORKFLOW_NAME,
                            reason: "missing_market_reference",
                        });
                    };
                    let mut cmd = adapters::$antwort().dispatch(raw, &fv)?;
                    if let mako_emob::modellwechsel::ModellwechselCommand::ReceiveAntwort {
                        antwort,
                        ..
                    } = &mut cmd
                    {
                        antwort.received_at = Some(inbound.received_at);
                    }
                    self.resume_by_key::<$wf>(inbound, &key, <$wf>::WORKFLOW_NAME, cmd)
                        .await
                }
            }};
        }

        match workflow_name {
            n if n == EmobAnmeldungWorkflow::WORKFLOW_NAME => leg!(
                EmobAnmeldungWorkflow,
                ANMELDUNG,
                emob_anmeldung_registry,
                emob_anmeldung_antwort_registry
            ),
            n if n == EmobZuordnungsendeWorkflow::WORKFLOW_NAME => leg!(
                EmobZuordnungsendeWorkflow,
                ZUORDNUNGSENDE,
                emob_zuordnungsende_registry,
                emob_zuordnungsende_antwort_registry
            ),
            n if n == EmobAbmeldungWorkflow::WORKFLOW_NAME => leg!(
                EmobAbmeldungWorkflow,
                ABMELDUNG,
                emob_abmeldung_registry,
                emob_abmeldung_antwort_registry
            ),
            other => Ok(IngestOutcome::Skipped {
                workflow_name: "emob",
                reason: {
                    tracing::warn!(workflow_name = %other, pid, "emob: unknown workflow name");
                    "pid_not_in_dispatch_table"
                },
            }),
        }
    }
}

fn reply_key(msg: &edi_energy::messages::utilmd::UtilmdMessage, leg: LegWire) -> Option<String> {
    let [transaction] = msg.transactions() else {
        return None;
    };
    let mut references = transaction
        .references
        .iter()
        .filter(|r| r.qualifier == "TN");
    let tn = references.next()?.reference.as_deref()?;
    if tn.trim().is_empty() || references.next().is_some() {
        return None;
    }
    Some(crate::orchestrator::market_reference::modell_2_reply_key(
        leg.anfrage_pid,
        msg.receiver()?.party_id.as_deref()?,
        msg.sender()?.party_id.as_deref()?,
        transaction.marktlokation().unwrap_or(""),
        tn,
    ))
}
