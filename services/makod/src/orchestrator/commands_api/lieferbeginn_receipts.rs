//! Receipt evidence for one NB Lieferbeginn, keyed by its originating process.

use std::sync::Arc;

use axum::extract::{Path, State};
use mako_engine::{
    envelope::EventEnvelope,
    error::EngineError,
    event_store::EventStore as _,
    ids::{ProcessId, StreamId, TenantId},
    store_slatedb::SlateDbStore,
};
use mako_gpke::wechselprozesse::SupplierChangeEvent;
use mako_service::{ApiError, ApiResult};

use super::CommandsApiState;
use crate::as4_evidence::{As4Evidence, DeliveryKind, DeliveryLeg};

#[derive(serde::Serialize, utoipa::ToSchema)]
pub(super) struct LieferbeginnReceipts {
    /// The applicant's receipt for 55002 or 55078.
    confirmation: Option<DeliveryLeg>,
    /// The incumbent's receipt for 55037.
    supplier_notice: Option<DeliveryLeg>,
}

#[must_use = "use the decoded supplier change event"]
fn event_payload(event: &EventEnvelope) -> Result<SupplierChangeEvent, EngineError> {
    <mako_gpke::wechselprozesse::GpkeSupplierChangeWorkflow as mako_engine::workflow::Workflow>::decode_event(&event.event_type, event.schema_version, event.payload.clone())
}

#[must_use = "inspect the correlated evidence"]
async fn confirmation_leg(
    ledger: &As4Evidence,
    parent: ProcessId,
    history: &[EventEnvelope],
    recipient: &str,
) -> Result<Option<DeliveryLeg>, EngineError> {
    let Some(event) = history
        .iter()
        .find(|e| e.event_type.as_ref() == "SupplierChangeAntwortGesendet")
    else {
        return Ok(None);
    };
    let SupplierChangeEvent::AntwortGesendet {
        accepted: true,
        response_pid: Some(pid),
        ..
    } = event_payload(event)?
    else {
        return Ok(None);
    };
    if !matches!(pid.as_u32(), 55_002 | 55_078) {
        return Ok(None);
    }
    Ok(ledger
        .delivery_leg(parent, pid.as_u32())
        .await?
        .filter(|leg| leg.cause_event_id == event.event_id && leg.recipient == recipient))
}

/// GPKE Teil 2 chapter 2.1.2 step 10, p. 23 uses the partner's step-5 ÜZ.
#[must_use = "inspect the confirmation before releasing the notice"]
pub(crate) async fn has_signed_confirmation(
    store: &SlateDbStore,
    tenant: TenantId,
    parent: ProcessId,
) -> Result<bool, EngineError> {
    let history = store.load(&StreamId::for_process(tenant, &parent)).await?;
    let Some(first) = history
        .first()
        .filter(|e| e.workflow_id.name.as_ref() == mako_gpke::wechselprozesse::WORKFLOW_NAME)
    else {
        return Ok(false);
    };
    let SupplierChangeEvent::Initiated {
        new_supplier,
        pruefidentifikator,
        ..
    } = event_payload(first)?
    else {
        return Ok(false);
    };
    if !matches!(pruefidentifikator.as_u32(), 55_001 | 55_077) {
        return Ok(false);
    }
    let ledger = As4Evidence::new(store.clone(), tenant);
    Ok(
        confirmation_leg(&ledger, parent, &history, new_supplier.as_str())
            .await?
            .is_some_and(|leg| leg.kind == DeliveryKind::SignedAs4),
    )
}

#[utoipa::path(
    get, path = "/api/v1/processes/{process_id}/lieferbeginn-receipts", tag = "commands",
    params(("process_id" = String, Path, description = "Originating NB Lieferbeginn UUID")),
    responses(
        (status = 200, description = "The first durable receipt for each leg, null while pending", body = LieferbeginnReceipts),
        (status = 401, description = "Authentication required"),
        (status = 403, description = "ReadProcess denied for the NB workflow"),
        (status = 404, description = "Unknown Strom Lieferbeginn"),
        (status = 422, description = "Invalid process UUID"),
        (status = 500, description = "Receipt evidence unavailable")
    ), security(("bearer_token" = []))
)]
#[must_use = "return the receipt response to the caller"]
pub(super) async fn get_receipts(
    State(state): State<Arc<CommandsApiState>>,
    headers: axum::http::HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<axum::Json<LieferbeginnReceipts>> {
    let identity = state
        .cedar
        .authenticate(&headers)
        .ok_or(ApiError::Unauthorized)?;
    let workflow = mako_gpke::wechselprozesse::WORKFLOW_NAME;
    if !state.cedar.authorize_process_read(
        &identity,
        &crate::cedar_authz::ProcessResource {
            tenant: &state.tenant,
            workflow,
            rolle: Some("NB"),
        },
    ) {
        return Err(ApiError::forbidden(
            "ReadProcess denied for this Lieferbeginn",
        ));
    }
    let parent = uuid::Uuid::parse_str(&id)
        .map(ProcessId::from)
        .map_err(|_| ApiError::unprocessable("invalid process_id"))?;
    let history = state
        .store
        .load(&StreamId::for_process(state.tenant_id, &parent))
        .await
        .map_err(ApiError::internal)?;
    let unknown = || ApiError::not_found("Strom Lieferbeginn").with_code("process_not_found");
    let first = history
        .first()
        .filter(|e| e.workflow_id.name.as_ref() == workflow)
        .ok_or_else(unknown)?;
    let SupplierChangeEvent::Initiated {
        new_supplier,
        pruefidentifikator,
        ..
    } = event_payload(first).map_err(ApiError::internal)?
    else {
        return Err(unknown());
    };
    if !matches!(pruefidentifikator.as_u32(), 55_001 | 55_077) {
        return Err(unknown());
    }
    let ledger = As4Evidence::new(state.store.as_ref().clone(), state.tenant_id);
    let confirmation = confirmation_leg(&ledger, parent, &history, new_supplier.as_str())
        .await
        .map_err(ApiError::internal)?;
    let supplier_notice = ledger
        .delivery_leg(parent, 55_037)
        .await
        .map_err(ApiError::internal)?;
    Ok(axum::Json(LieferbeginnReceipts {
        confirmation,
        supplier_notice,
    }))
}
