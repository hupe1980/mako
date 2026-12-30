//! The NB's doors in the Sperrprozess, one implementation for both Sparten.
//!
//! | Command | Message |
//! |---|---|
//! | `{gpke,geli}.sperrung.beantworten` | ORDRSP 19116 / 19117 out of `E_0470` / `E_0497` (Strom), `E_1000` / `E_1004` (Gas) |
//! | `{gpke,geli}.sperrung.ausfuehrung.melden` | IFTSTA 21039 to the LF, and to the MSB when the act succeeded |
//! | `{gpke,geli}.sperrung.stornierung.beantworten` | ORDRSP 19128 / 19129 out of `E_0468` (Strom), `E_1006` (Gas) |
//!
//! GPKE Teil 2 Kap. 3.5 (BK6-24-174 Anlage 1b, S. 103–115); BDEW-AWH
//! Sperrprozesse Gas V1.0 Kap. 3.2–3.4. As with the MSB's answers, a message
//! the pre-send gate would refuse is refused here, with the process untouched.

use super::*;
use mako_engine::sperrung_nb::{
    Ausfuehrung, SperrSparteNb, SperrungNbCommand, SperrungNbData, SperrungNbWorkflow, StatusKopie,
};
use mako_geli_gas::sperrung_nb::SperrenGas;
use mako_gpke::sperrung::SperrenStrom;
use mako_markt::commands::{
    SperrungAusfuehrungMelden, SperrungBeantworten, SperrungStornierungBeantworten,
};

type Dispatch<'a> = std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
>;

pub(super) fn cmd_gpke_sperrung_beantworten<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> Dispatch<'a> {
    Box::pin(beantworten::<SperrenStrom>(s, p))
}

pub(super) fn cmd_geli_sperrung_beantworten<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> Dispatch<'a> {
    Box::pin(beantworten::<SperrenGas>(s, p))
}

pub(super) fn cmd_gpke_sperrung_stornierung_beantworten<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> Dispatch<'a> {
    Box::pin(stornierung_beantworten::<SperrenStrom>(s, p))
}

pub(super) fn cmd_geli_sperrung_stornierung_beantworten<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> Dispatch<'a> {
    Box::pin(stornierung_beantworten::<SperrenGas>(s, p))
}

pub(super) fn cmd_gpke_sperrung_ausfuehrung_melden<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> Dispatch<'a> {
    Box::pin(ausfuehrung_melden::<SperrenStrom>(s, p))
}

pub(super) fn cmd_geli_sperrung_ausfuehrung_melden<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> Dispatch<'a> {
    Box::pin(ausfuehrung_melden::<SperrenGas>(s, p))
}

fn body<T: serde::de::DeserializeOwned>(payload: &serde_json::Value) -> Result<T, DispatchError> {
    mako_service::json::from_value(payload.clone())
        .map_err(|e| DispatchError::InvalidPayload(format!("payload: {e}")))
}

fn neue_referenz() -> MessageRef {
    MessageRef::new(uuid::Uuid::new_v4().simple().to_string())
}

async fn beantworten<S: SperrSparteNb>(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<DispatchOutcome, DispatchError> {
    let body: SperrungBeantworten = body(payload)?;
    let cmd = SperrungNbCommand::SendAntwort {
        code: body.antwortcode.trim().to_owned(),
        freitext: body.bemerkung,
        kosten: body.kosten,
        message_ref: neue_referenz(),
    };
    senden::<S>(state, &body.malo_id, body.process_id, cmd, |_| Ok(())).await
}

async fn stornierung_beantworten<S: SperrSparteNb>(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<DispatchOutcome, DispatchError> {
    let body: SperrungStornierungBeantworten = body(payload)?;
    let cmd = SperrungNbCommand::SendStornierungsantwort {
        code: body.antwortcode.trim().to_owned(),
        message_ref: neue_referenz(),
    };
    senden::<S>(state, &body.malo_id, body.process_id, cmd, |_| Ok(())).await
}

async fn ausfuehrung_melden<S: SperrSparteNb>(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<DispatchOutcome, DispatchError> {
    let body: SperrungAusfuehrungMelden = body(payload)?;
    let completed_at = match &body.ergebnis {
        Ausfuehrung::Executed { completed_at, .. } => Some(*completed_at),
        Ausfuehrung::Failed { .. } | Ausfuehrung::Refused { .. } => None,
    };
    if completed_at.is_some_and(|at| at > state.store.business_clock().now()) {
        return Err(DispatchError::InvalidPayload(
            "\"ergebnis.completed_at\" lies in the future".into(),
        ));
    }
    let msb = match completed_at {
        Some(at) => msb_am_tag::<S>(state, &body, at).await?,
        None => None,
    };
    let cmd = SperrungNbCommand::ReportAusfuehrung {
        outcome: body.ergebnis,
        message_ref: neue_referenz(),
        msb,
    };
    senden::<S>(state, &body.malo_id, body.process_id, cmd, move |order| {
        // IFTSTA AHB 2.1 Kap. 7.2: the act follows the order it carries out.
        match (completed_at, order.document_date) {
            (Some(at), Some(issued)) if at < issued => Err(DispatchError::InvalidPayload(
                "\"ergebnis.completed_at\" predates the order".into(),
            )),
            _ => Ok(()),
        }
    })
    .await
}

/// The MSB a success is reported to as well — „Wenn Sperrung erfolgreich"
/// (GPKE Teil 2 Kap. 3.5.1.2 Nr. 6, S. 108; AWH Gas Kap. 3.2.2 Nr. 6, S. 13).
///
/// The LF's report does not wait for a gap in the master data: where `marktd`
/// names no single MSB the copy is left out, the notice names no `msb_mp_id`,
/// and the operator is warned. An unreachable `marktd` refuses the command,
/// which is worth repeating.
async fn msb_am_tag<S: SperrSparteNb>(
    state: &CommandsApiState,
    body: &SperrungAusfuehrungMelden,
    at: time::OffsetDateTime,
) -> Result<Option<StatusKopie>, DispatchError> {
    let kopie = |mp_id: &str| StatusKopie {
        mp_id: MarktpartnerCode::new(mp_id),
        message_ref: neue_referenz(),
    };
    if let Some(msb) = &body.msb_mp_id {
        let msb: rubo4e::identifiers::MarktpartnerId = msb
            .trim()
            .parse()
            .map_err(|e| DispatchError::InvalidPayload(format!("\"msb_mp_id\": {e}")))?;
        return Ok(Some(kopie(msb.as_ref())));
    }
    let tag = mako_fristen::berlin_date(at);
    let stamm = match super::eog_stammdaten::lesen(state, &body.malo_id, tag).await {
        Ok(stamm) => stamm.messlokationen,
        Err(DispatchError::StammdatenUnvollstaendig { .. }) => Vec::new(),
        Err(e) => return Err(e),
    };
    let msbs: std::collections::BTreeSet<&str> = stamm
        .iter()
        .filter_map(|m| m.messstellenbetrieb.as_ref())
        .map(|m| m.msb_mp_id.as_str())
        .collect();
    if let [msb] = msbs.iter().copied().collect::<Vec<_>>()[..] {
        return Ok(Some(kopie(msb)));
    }
    tracing::warn!(
        workflow = S::WORKFLOW_NAME,
        process_id = %body.process_id,
        malo_id = %body.malo_id,
        candidates = msbs.len(),
        "the Auftragsstatus goes to the LF alone: marktd names no single MSB for the \
         Marktlokation on the day of the act — inform the MSB and complete the Zuordnung",
    );
    Ok(None)
}

/// Resume the addressed order with `cmd`, once its messages pass the gate.
async fn senden<S: SperrSparteNb>(
    state: &CommandsApiState,
    malo_id: &str,
    process_id: mako_engine::ids::ProcessId,
    cmd: SperrungNbCommand,
    pruefen: impl FnOnce(&SperrungNbData) -> Result<(), DispatchError>,
) -> Result<DispatchOutcome, DispatchError> {
    let malo_id = malo_id.trim();
    let _guard = crate::ingest_dispatcher::business_key_locks()
        .acquire(malo_id)
        .await;
    let identity =
        find_correlated_identity(state, malo_id, S::WORKFLOW_NAME, Some(process_id)).await?;
    dispatch_to_identity_in_version::<SperrungNbWorkflow<S>, _>(
        state,
        identity,
        &[],
        move |current, fv| {
            use mako_engine::workflow::Workflow as _;
            if let Some(order) = current.sperrung_data() {
                if state.parties.sparte_of(order.receiver.as_str()) != Some(S::SPARTE.into()) {
                    return Err(DispatchError::InvalidPayload(format!(
                        "the order addresses {}, which is no configured party of this Sparte",
                        order.receiver
                    )));
                }
                pruefen(order)?;
            }
            let out = SperrungNbWorkflow::<S>::handle(current, cmd.clone())
                .map_err(|e| DispatchError::Engine(e.into()))?;
            super::eog_stammdaten::refuse_what_the_gate_refuses(state, fv, &out.outbox)?;
            Ok(cmd)
        },
    )
    .await
}
