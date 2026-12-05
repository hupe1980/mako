//! Elected MSB billing offers on a received 17134 (WiM Teil 1, chapter 3.6.3.4.2, p. 71).

use super::*;
use mako_engine::event_store::EventStore as _;
use mako_gpke::KonfigurationAenderungEvent;
use mako_wim::preisanfrage::{BillingOfferElection, PreisanfrageState};

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Elect {
    assignment_id: ProcessId,
    eligibility_reference: String,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Issue {
    assignment_id: ProcessId,
    message: String,
}

enum OfferAction {
    Elect(Elect),
    Issue(Issue),
}

type OfferResult<'a> = std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
>;

pub(super) fn elect<'a>(
    state: &'a CommandsApiState,
    body: &'a serde_json::Value,
) -> OfferResult<'a> {
    Box::pin(async move {
        let request = mako_service::json_from_value(body.clone())
            .map_err(|e| DispatchError::InvalidPayload(e.to_string()))?;
        run(state, OfferAction::Elect(request)).await
    })
}

pub(super) fn issue<'a>(
    state: &'a CommandsApiState,
    body: &'a serde_json::Value,
) -> OfferResult<'a> {
    Box::pin(async move {
        let request = mako_service::json_from_value(body.clone())
            .map_err(|e| DispatchError::InvalidPayload(e.to_string()))?;
        run(state, OfferAction::Issue(request)).await
    })
}

async fn run(
    state: &CommandsApiState,
    action: OfferAction,
) -> Result<DispatchOutcome, DispatchError> {
    let assignment_id = match &action {
        OfferAction::Elect(r) => r.assignment_id,
        OfferAction::Issue(r) => r.assignment_id,
    };
    let stream = mako_engine::ids::StreamId::for_process(state.tenant_id, &assignment_id);
    let history = state.store.load(&stream).await?;
    let invalid = || {
        DispatchError::InvalidPayload(
            "a valid addressed Strom 17134 with its MaLo, assigned LF and receipt is required"
                .into(),
        )
    };
    let first = history.first().ok_or_else(invalid)?;
    if first.workflow_id.name.as_ref() != mako_gpke::konfiguration_aenderung::WORKFLOW_NAME
        || first.receipt_key.is_none()
        || history
            .iter()
            .any(|e| e.event_type.as_ref() == "KonfigAenderungAuftragUngueltig")
    {
        return Err(invalid());
    }
    let KonfigurationAenderungEvent::AuftragEingegangen { pid, auftrag } =
        first.decode().map_err(|_| invalid())?
    else {
        return Err(invalid());
    };
    let own = state.own_mp_id(&["MSB"], "")?;
    if pid.as_u32() != 17134
        || auftrag.bgm != "Z92"
        || auftrag.empfaenger.as_str() != own
        || auftrag.dokumentennummer.is_empty()
    {
        return Err(invalid());
    }
    let supplier = auftrag.assigned_supplier.ok_or_else(invalid)?;
    let location = extract_malo_id(&serde_json::json!({"malo_id":auftrag.lokation}))?;
    // One source event owns one election stream. Concurrent retries contend on its append sequence.
    let process_id = ProcessId::from_uuid(first.event_id.as_uuid());
    let fv = &first.workflow_id.format_version;
    let identity = mako_engine::ids::ProcessIdentity::new(
        process_id,
        state.tenant_id,
        WorkflowId::new(mako_wim::preisanfrage::WORKFLOW_NAME, fv.as_str()),
    )
    .with_rolle(Some("MSB".into()));
    let process = mako_engine::process::Process::<WimPreisanfrageWorkflow, _>::from_identity(
        state.store.clone(),
        identity.clone(),
    );
    let current = process.state().await?;
    let is_new = matches!(current, PreisanfrageState::New);
    let mut keys = Vec::new();
    let cmd = match action {
        OfferAction::Elect(request) => {
            PreisanfrageCommand::ElectBillingOffer(BillingOfferElection {
                assignment_id,
                assignment_reference: auftrag.dokumentennummer,
                received_at: first.received_at.ok_or_else(invalid)?,
                grid_operator: auftrag.absender,
                msb: auftrag.empfaenger,
                supplier,
                location,
                eligibility_reference: request.eligibility_reference,
            })
        }
        OfferAction::Issue(request) => {
            let PreisanfrageState::BillingOfferElected(_) = current.offen() else {
                return Err(DispatchError::InvalidPayload(
                    "this assignment has no outstanding elected offer".into(),
                ));
            };
            let date = fv.date().ok_or_else(invalid)?;
            let profile = edi_energy::ReleaseRegistry::global()
                .profile_for_date_and_track(
                    edi_energy::MessageType::Quotes,
                    date,
                    edi_energy::ReleaseTrack::Short,
                )
                .ok_or_else(|| {
                    DispatchError::InvalidPayload(format!("no QUOTES profile for {date}"))
                })?;
            let offer = edi_energy::builders::QuotationDocument::parse(
                &request.message,
                profile,
                15002,
                (&own, supplier.as_str()),
                location.as_str(),
                None,
                Some("LF"),
            )
            .map_err(|e| DispatchError::InvalidPayload(e.to_string()))?;
            keys.push(mako_engine::event_store::CorrelationEntry {
                tenant_id: state.tenant_id,
                process_id,
                identity,
                tag: crate::orchestrator::market_reference::billing_offer_key(
                    &own,
                    supplier.as_str(),
                    location.as_str(),
                    offer.document_id(),
                ),
            });
            PreisanfrageCommand::IssueBillingOffer(offer)
        }
    };
    if probe::active() {
        return rehearse_resume::<WimPreisanfrageWorkflow>(&current, fv, cmd);
    }
    process
        .run(
            cmd,
            befehls_optionen()?
                .correlations(&keys)
                .snapshot(&state.snapshot_store, state.snapshot_interval),
        )
        .await?;
    Ok(if is_new {
        DispatchOutcome::Spawned { process_id }
    } else {
        DispatchOutcome::Dispatched { process_id }
    })
}
