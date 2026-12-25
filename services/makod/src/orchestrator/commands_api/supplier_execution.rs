//! Read a single LF stream without issuing a cancellation to discover its state.

use super::CommandsApiState;
use axum::extract::{Path, State};
use mako_engine::sperrung_lf::{ExecutionStatus, SperrungLfEvent};
use mako_engine::{
    event_store::EventStore as _,
    ids::{ProcessId, StreamId},
    workflow::Workflow,
};
use mako_gpke::sperrung_lf::GpkeSperrungLfWorkflow;
use mako_service::{ApiError, ApiResult};
use std::sync::Arc;

/// The LF's order workflows. Both store the same events.
const WORKFLOWS: [&str; 2] = [
    mako_gpke::sperrung_lf::WORKFLOW_NAME,
    mako_geli_gas::sperrung_lf::WORKFLOW_NAME,
];

#[derive(serde::Serialize, utoipa::ToSchema)]
pub struct SupplierExecution {
    tenant: String,
    process_id: uuid::Uuid,
    order_id: uuid::Uuid,
    malo_id: String,
    lf_mp_id: String,
    pid: u32,
    issued_at: i64,
    earliest_start: Option<i64>,
    executed_at: Option<i64>,
    unfulfilled: Option<String>,
}

#[utoipa::path(get,path="/api/v1/processes/{process_id}/supplier-execution",tag="commands",
params(("process_id"=String,Path,description="Supplier order process UUID")),
responses((status=200,description="Unix seconds. Only a successful NB report sets executed_at",body=SupplierExecution),
(status=403,description="ReadProcess denied"),(status=404,description="Unknown LF order")),security(("bearer_token"=[])))]
#[must_use = "return the supplier order evidence"]
pub(super) async fn get_execution(
    State(state): State<Arc<CommandsApiState>>,
    headers: axum::http::HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<axum::Json<SupplierExecution>> {
    let identity = state
        .cedar
        .authenticate(&headers)
        .ok_or(ApiError::Unauthorized)?;
    // An order in a Sparte the caller may not read answers like an unknown one.
    let mut readable = WORKFLOWS.to_vec();
    readable.retain(|workflow| {
        state.cedar.authorize_process_read(
            &identity,
            &crate::cedar_authz::ProcessResource {
                tenant: &state.tenant,
                workflow,
                rolle: Some("LF"),
            },
        )
    });
    if readable.is_empty() {
        return Err(ApiError::forbidden(
            "ReadProcess denied for this supplier order",
        ));
    }
    let id =
        uuid::Uuid::parse_str(&id).map_err(|_| ApiError::unprocessable("invalid process_id"))?;
    read_execution(&state, ProcessId::from(id), &readable)
        .await
        .map(axum::Json)
}

#[must_use = "check the addressed execution outcome"]
async fn read_execution(
    state: &CommandsApiState,
    process: ProcessId,
    readable: &[&str],
) -> ApiResult<SupplierExecution> {
    let history = state
        .store
        .load(&StreamId::for_process(state.tenant_id, &process))
        .await
        .map_err(ApiError::internal)?;
    let unknown = || ApiError::not_found("Supplier order").with_code("process_not_found");
    let decode = |e: &mako_engine::envelope::EventEnvelope| {
        GpkeSperrungLfWorkflow::decode_event(&e.event_type, e.schema_version, e.payload.clone())
            .map_err(ApiError::internal)
    };
    let first = history
        .first()
        .filter(|e| readable.contains(&e.workflow_id.name.as_ref()))
        .ok_or_else(unknown)?;
    let SperrungLfEvent::AuftragInitiiert {
        instruction,
        issued_at,
        lf_mp_id,
        location_id,
        nb_mp_id,
        pruefidentifikator,
        message_ref,
    } = decode(first)?
    else {
        return Err(unknown());
    };
    let order_id = uuid::Uuid::parse_str(message_ref.as_str()).map_err(|_| unknown())?;
    let earliest_start = match instruction.timing {
        mako_engine::payload::SupplierOrderTiming::EarliestStart(t) => Some(t.unix_timestamp()),
        _ => None,
    };
    let mut executed_at = None;
    let mut unfulfilled = None;
    for event in history.iter().skip(1) {
        match decode(event)? {
            SperrungLfEvent::IftstaAuftragsstatus {
                outcome,
                outcome_at,
                sender,
                pruefidentifikator: report,
                ..
            } if sender == nb_mp_id && report.as_u32() == 21039 => match outcome {
                ExecutionStatus::Executed => executed_at = Some(outcome_at.unix_timestamp()),
                ExecutionStatus::Failed => unfulfilled = Some("failed".into()),
                ExecutionStatus::Rejected => unfulfilled = Some("rejected".into()),
            },
            SperrungLfEvent::OrdrsepEmpfangen {
                is_confirmed: false,
                sender,
                ..
            } if sender == nb_mp_id => unfulfilled = Some("rejected".into()),
            SperrungLfEvent::StornoOrdrsepEmpfangen {
                is_confirmed: true,
                sender,
                ..
            } if sender == nb_mp_id => unfulfilled = Some("cancelled".into()),
            _ => {}
        }
    }
    Ok(SupplierExecution {
        tenant: state.tenant.to_string(),
        process_id: process.as_uuid(),
        order_id,
        malo_id: location_id.to_string(),
        lf_mp_id: lf_mp_id.as_str().to_owned(),
        pid: pruefidentifikator.as_u32(),
        issued_at: issued_at.unix_timestamp(),
        earliest_start,
        executed_at,
        unfulfilled,
    })
}
