//! HTTP surface: router, POST handler, and the registry-driven dispatch entry point.
//!
//! Split out of the flat `commands_api` module; shared state, types, and
//! process-dispatch helpers live in `super`.

use super::*;
use mako_service::{ApiError, Json};

/// The header a service names a command's actor in: the JSON of an
/// [`Akteur`].
pub const AKTEUR_HEADER: &str = "mako-akteur";

/// Who a command is attributed to: the authenticated caller as a
/// [`Akteur::Person`]; for a service granted Cedar `ActOnBehalf`,
/// [`Akteur::System`], or the [`Akteur::Freigabe`] it names in
/// [`AKTEUR_HEADER`].
///
/// # Errors
///
/// `403 actor_not_permitted` for a named actor from a caller without the
/// grant, or an assertion that is not an approval; `400` for a repeated
/// header.
fn command_actor(
    state: &CommandsApiState,
    identity: &crate::cedar_authz::CallerIdentity,
    headers: &axum::http::HeaderMap,
    resource: &CommandResource<'_>,
) -> Result<Akteur, ApiError> {
    let named = mako_service::headers::single_str(headers, AKTEUR_HEADER)
        .map_err(|e| ApiError::bad_request(e.to_string()).with_code("duplicate_actor_header"))?;
    // A principal granted `ActOnBehalf` is a service: its own commands are
    // automatic, and only an approval it relays names a person.
    let service = state.cedar.authorize_act_on_behalf(identity, resource);
    let Some(named) = named else {
        return Ok(if service {
            Akteur::System
        } else {
            Akteur::Person {
                principal: identity.name.to_string(),
            }
        });
    };
    if !service {
        return Err(ApiError::forbidden(
            "this caller may not name the actor of a command (Cedar ActOnBehalf)",
        )
        .with_code("actor_not_permitted"));
    }
    // A service relays a person's approval and nothing else: an assertion
    // naming a person, the system or the relaying service itself would let it
    // attribute its own act. The service is the authenticated caller.
    let refused = || {
        ApiError::forbidden(format!(
            "{AKTEUR_HEADER} names an approval (principal, vorschlag, unveraendert) and \
             nothing else"
        ))
        .with_code("actor_not_permitted")
    };
    serde_json::from_str::<mako_engine::envelope::Freigabeauftrag>(named)
        .map_err(|_| refused())?
        .durch(&identity.name)
        .map_err(|_| refused())
}

// ── Router ────────────────────────────────────────────────────────────────────

/// The command doors as a plain router, for the unit tests.
#[cfg(test)]
pub(crate) fn router(state: Arc<CommandsApiState>) -> axum::Router {
    routes(state).into()
}

/// The command door and its rehearsal, each with its document entry.
pub fn routes<S: Clone + Send + Sync + 'static>(
    state: Arc<CommandsApiState>,
) -> utoipa_axum::router::OpenApiRouter<S> {
    let max_body = state.max_body_bytes;
    utoipa_axum::router::OpenApiRouter::new()
        .routes(utoipa_axum::routes!(handle_command))
        .routes(utoipa_axum::routes!(
            super::supplier_execution::get_execution
        ))
        .routes(utoipa_axum::routes!(
            super::lieferbeginn_receipts::get_receipts
        ))
        .routes(utoipa_axum::routes!(super::probe::handle_probe))
        .layer(DefaultBodyLimit::max(max_body))
        .with_state(state)
}

// ── Handler ───────────────────────────────────────────────────────────────────

#[utoipa::path(
    post,
    path = "/api/v1/commands",
    tag = "commands",
    request_body(content = ErpCommand, description = "ERP command envelope", content_type = "application/json"),
    extensions(("x-mcp" = json!({"tool":"submit_command","level":"act-with-approval"}))),
    responses(
        (status = 202, description = "Command accepted, or the recorded response for a repeated Idempotency-Key", body = CommandAccepted),
        (status = 400, description = "Malformed request body"),
        (status = 401, description = "Missing or invalid bearer token"),
        (status = 403, description = "Cedar policy denied this command"),
        (status = 404, description = "No active process for the referenced business key"),
        (status = 412, description = "The incumbent notice awaits a verified confirmation receipt"),
        (status = 409, description = "duplicate_process (one live process), ambiguous_process (multiple matches), or invalid_state"),
        (status = 422, description = "Unknown command, invalid command envelope or payload, or ESA consent denied"),
        (status = 501, description = "Command registered but not dispatchable in this release"),
        (status = 503, description = "Required market data or the idempotency record is unavailable, or an ESA withdrawal is pending"),
    ),
    security(
        (),
        ("bearer_token" = [])
    )
)]
pub(crate) async fn handle_command(
    State(state): State<Arc<CommandsApiState>>,
    headers: axum::http::HeaderMap,
    Json(envelope): Json<ErpCommand>,
) -> impl IntoResponse {
    // ── Authentication ────────────────────────────────────────────────────────
    let Some(identity) = state.cedar.authenticate(&headers) else {
        return ApiError::Unauthorized.into_response();
    };

    // ── Resolve and validate Marktrolle ────────────────────────────────────────
    //
    // Single-role commands (e.g. `gpke.lieferbeginn.anmelden` → always `LF`):
    // the role is inferred; any asserted `marktrolle` in the request is ignored.
    //
    // Multi-role commands (e.g. `wim.geraetewechsel.beauftragen` → `NB` or `MSB`):
    // the ERP must supply `marktrolle` so the engine knows which EDIFACT
    // qualifier and workflow variant to use.
    let cmd_lower = envelope.command.to_lowercase();
    let asserted = envelope.marktrolle.as_deref().map(str::to_uppercase);

    let effective_marktrolle = match validate_command(
        &cmd_lower,
        asserted.as_deref(),
        &state.configured_marktrollen,
    ) {
        Ok(role) => role,
        Err(e) => {
            let (reason, detail) = match e {
                CommandError::UnknownCommand => (
                    "unknown_command",
                    format!(
                        "Unknown command {:?}. See module documentation for the command registry.",
                        envelope.command
                    ),
                ),
                CommandError::MarktrolleRequired => (
                    "marktrolle_required",
                    format!(
                        "Command {:?} is permitted for multiple Marktrollen — \
                         supply \"marktrolle\" in the request body to disambiguate.",
                        envelope.command
                    ),
                ),
                CommandError::RoleNotPermitted => (
                    "role_not_permitted",
                    format!(
                        "Marktrolle {:?} is not permitted to issue command {:?}.",
                        envelope.marktrolle, envelope.command
                    ),
                ),
                CommandError::RoleNotConfigured => (
                    "role_not_configured",
                    format!(
                        "This makod instance is not configured for the Marktrolle \
                         required by command {:?}. Set --marktrollen at startup.",
                        envelope.command
                    ),
                ),
            };
            return ApiError::unprocessable_with(
                detail,
                serde_json::json!({ "code": "command_rejected", "reason": reason }),
            )
            .into_response();
        }
    };

    // ── Cedar authorization ───────────────────────────────────────────────────
    let tenant_str = state.tenant_id.to_string();
    let resource = CommandResource {
        name: &cmd_lower,
        marktrolle: &effective_marktrolle,
        pid: command_primary_pid(&cmd_lower).map_or(0, Pruefidentifikator::as_u32),
        tenant: &tenant_str,
    };
    if !state.cedar.authorize_command(&identity, &resource) {
        return ApiError::forbidden("Cedar policy denied this command").into_response();
    }

    // ── Actor ─────────────────────────────────────────────────────────────────
    //
    // The caller acted, unless a service Cedar grants `ActOnBehalf` names the
    // actor in `Mako-Akteur` (processd dispatching a person's approval). A
    // named actor from any other caller is refused before anything runs: it
    // would attribute the events to someone who did not send them.
    let akteur = match command_actor(&state, &identity, &headers, &resource) {
        Ok(akteur) => akteur,
        Err(refusal) => return refusal.into_response(),
    };

    // ── Idempotency key ───────────────────────────────────────────────────────
    //
    // Required for every command. The accepted response is stored under it for
    // 24 hours and replayed verbatim on a retry, so a caller that lost the
    // reply gets the same 202 and the same `process_id` rather than a second
    // process or a 409 — see [`idempotency`].
    //
    // The per-family business guard below stays in place and is the stronger
    // of the two: it refuses a second `anmelden` for the same business key even
    // from a *different* key, which no idempotency scheme can see.
    // A repeated `Idempotency-Key` is refused rather than resolved first-wins:
    // the stored response is keyed on this value, so two of them would let an
    // intermediary decide which request a replay answers.
    let supplied_key = match mako_service::headers::single_str(&headers, "idempotency-key") {
        Ok(key) => key.map(str::to_owned),
        Err(e) => {
            return ApiError::bad_request(e.to_string())
                .with_code("duplicate_idempotency_key_header")
                .into_response();
        }
    };
    let idempotency_key = match supplied_key {
        Some(key) if !key.is_empty() => key,
        _ => {
            return ApiError::unprocessable(
                "The Idempotency-Key header is required for all commands. Use one stable \
                 value per business request (e.g. your ERP order ID): the accepted response \
                 is stored under it for 24 hours and replayed on a retry.",
            )
            .with_code("missing_idempotency_key")
            .into_response();
        }
    };

    // ── Replay a completed request ────────────────────────────────────────────
    //
    // Before dispatch, and fail-closed: a storage error answers 503 rather than
    // re-dispatching, because "I could not tell whether this already ran" is
    // not a licence to run it again.
    let tenant = state.tenant_id.to_string();
    let _guard = idempotency::lock(&tenant, &idempotency_key).await;
    let fingerprint = idempotency::fingerprint(
        &cmd_lower,
        &effective_marktrolle,
        &akteur,
        &envelope.payload,
    );
    match idempotency::lookup(&state.store, &tenant, &idempotency_key, &fingerprint).await {
        Ok(idempotency::Lookup::Replay(body)) => {
            info!(
                idempotency_key = %idempotency_key,
                command         = %cmd_lower,
                "ERP command replayed from the idempotency record",
            );
            return (StatusCode::ACCEPTED, Json(body)).into_response();
        }
        Ok(idempotency::Lookup::Conflict) => {
            tracing::warn!(
                idempotency_key = %idempotency_key,
                command         = %cmd_lower,
                "ERP command rejected — Idempotency-Key reused for a different request",
            );
            return ApiError::unprocessable(
                "This Idempotency-Key was already used for a different command, role, actor or payload. \
                 Use a fresh key per business request; reusing one would make the replayed \
                 response refer to another process.",
            )
            .with_code("idempotency_key_reuse")
            .into_response();
        }
        Ok(idempotency::Lookup::Fresh) => {}
        Err(e) => {
            tracing::error!(error = %e, "idempotency lookup failed");
            return ApiError::unavailable(
                "The idempotency record could not be read, so this request cannot be safely \
                 dispatched. Retry.",
            )
            .with_code("idempotency_unavailable")
            .into_response();
        }
    }

    info!(
        idempotency_key = %idempotency_key,
        command         = %cmd_lower,
        marktrolle      = %effective_marktrolle,
        tenant_id       = %state.tenant_id,
        "ERP command accepted",
    );

    // ── Dispatch to workflow ──────────────────────────────────────────────────
    let resolved_process_id = match super::in_rolle(
        &effective_marktrolle,
        idempotency::in_request(
            &tenant,
            &idempotency_key,
            &fingerprint,
            dispatch_command(&state, akteur, &cmd_lower, &envelope.payload),
        ),
    )
    .await
    {
        Ok(DispatchOutcome::Spawned { process_id }) => {
            info!(
                idempotency_key = %idempotency_key,
                command         = %cmd_lower,
                process_id      = %process_id,
                "ERP command dispatched — process spawned",
            );
            process_id
        }
        Ok(DispatchOutcome::Dispatched { process_id }) => {
            info!(
                idempotency_key = %idempotency_key,
                command         = %cmd_lower,
                process_id      = %process_id,
                "ERP command dispatched — existing process updated",
            );
            process_id
        }
        Err(DispatchError::MaloNotFound(malo_id)) => {
            return ApiError::unprocessable_with(
                format!(
                    "MaLo {malo_id:?} is not in the cache. \
                     Seed it first via PUT /admin/malo/{malo_id}."
                ),
                serde_json::json!({ "code": "malo_not_found", "malo_id": malo_id }),
            )
            .into_response();
        }
        Err(DispatchError::NoticeWindowClosed { latest_send }) => {
            return ApiError::unprocessable(
                "The LF/NB notice window for the approved changeover has closed.",
            )
            .with_code("notice_window_closed")
            .with_fields(serde_json::json!({ "latest_send_date": latest_send.to_string() }))
            .into_response();
        }
        Err(DispatchError::InsufficientLeadTime {
            field,
            earliest_possible,
            source,
        }) => {
            return ApiError::unprocessable("The planned date leaves insufficient lead time.")
                .with_code("insufficient_lead_time")
                .with_fields(serde_json::json!({
                    "field": field,
                    "earliest_possible": earliest_possible.to_string(),
                    "source": source,
                }))
                .into_response();
        }
        Err(DispatchError::SuspensionOutcome { code, detail }) => {
            return ApiError::conflict(detail).with_code(code).into_response();
        }
        Err(DispatchError::JointTrancheInformationUnresolved) => {
            return ApiError::precondition_failed(super::JOINT_TRANCHE_INFORMATION)
                .with_code("tranche_information_unresolved")
                .into_response();
        }
        Err(DispatchError::ConfirmationReceiptPending) => {
            return ApiError::precondition_failed(
                "The originating confirmation awaits its positive AS4 receipt",
            )
            .with_code("confirmation_receipt_pending")
            .into_response();
        }
        Err(DispatchError::InvalidPayload(msg)) => {
            return ApiError::unprocessable(msg)
                .with_code("invalid_payload")
                .into_response();
        }
        Err(DispatchError::OrderReferenceMismatch { open_orders }) => {
            return ApiError::conflict_with(
                "order_reference_mismatch",
                "Select one of the open orders for this document.".to_owned(),
                serde_json::json!({"open_orders":open_orders}),
            )
            .into_response();
        }
        Err(DispatchError::MarketReferenceMismatch {
            ambiguous,
            candidates,
        }) => {
            let error = if ambiguous {
                ApiError::conflict("Select one open market transaction")
            } else {
                ApiError::not_found("No open market transaction matches the supplied reference")
            };
            return error
                .with_fields(serde_json::json!(MarketSelection::new(
                    ambiguous, candidates
                )))
                .into_response();
        }
        Err(DispatchError::ProcessNotFound {
            business_key,
            workflow_name,
        }) => {
            return ApiError::not_found(format!(
                "No active {workflow_name} process found for business key {business_key:?}. \
                 Initiate the Anmeldung first via the corresponding anmelden command."
            ))
            .with_code("process_not_found")
            .with_fields(serde_json::json!({
                "business_key":  business_key,
                "workflow_name": workflow_name,
            }))
            .into_response();
        }
        Err(DispatchError::AmbiguousProcess {
            business_key,
            candidates,
        }) => {
            return ApiError::conflict_with(
                "ambiguous_process",
                format!(
                    "{} open processes match {business_key:?}. Select one with process_id.",
                    candidates.len()
                ),
                serde_json::json!({ "business_key": business_key, "candidates": candidates }),
            )
            .into_response();
        }
        Err(DispatchError::DuplicateProcess {
            process_id,
            malo_id,
        }) => {
            tracing::warn!(
                malo_id    = %malo_id,
                process_id = %process_id,
                "ERP dispatch: duplicate anmelden rejected — active process exists",
            );
            return ApiError::conflict_with(
                "duplicate_process",
                format!(
                    "An active process for MaLo {malo_id:?} already exists. \
                     Route follow-up commands (bestaetigen/ablehnen/aktivieren) \
                     to the existing process, or wait until it reaches a terminal \
                     state before re-initiating."
                ),
                serde_json::json!({ "malo_id": malo_id, "process_id": process_id.to_string() }),
            )
            .into_response();
        }
        Err(DispatchError::Engine(e)) => {
            if let Some(refusal) = workflow_refusal(&e) {
                tracing::warn!(
                    idempotency_key = %idempotency_key,
                    command         = %cmd_lower,
                    error           = %e,
                    "ERP dispatch: command refused by the workflow",
                );
                return refusal.into_response();
            }
            // The engine's own text names stores and keys; it is logged under
            // the `error_id` the body carries and never echoed.
            return ApiError::internal(anyhow::Error::new(e).context(format!(
                "ERP dispatch of {cmd_lower} (Idempotency-Key {idempotency_key}): engine error"
            )))
            .into_response();
        }
        Err(DispatchError::EdiUnzulaessig(msg)) => {
            return ApiError::unprocessable(msg)
                .with_code("edi_unzulaessig")
                .into_response();
        }
        Err(DispatchError::InvoicNichtDarstellbar { message, places }) => {
            return ApiError::unprocessable(message)
                .with_code("invoic_nicht_darstellbar")
                .with_fields(serde_json::json!({ "places": places }))
                .into_response();
        }
        Err(DispatchError::DuplicateInvoice {
            process_id,
            invoice_ref,
        }) => {
            return ApiError::conflict_with(
                "duplicate_invoice",
                format!(
                    "Invoice {invoice_ref:?} was already issued by process {process_id}; a \
                     Rechnungsnummer names one document, so it is not issued twice."
                ),
                serde_json::json!({ "invoice_ref": invoice_ref, "process_id": process_id.to_string() }),
            )
            .into_response();
        }
        Err(DispatchError::EsaStopPending) => {
            return ApiError::unavailable(
                "At least one order still needs a stop. Retry the withdrawal.",
            )
            .with_code("esa_stop_pending")
            .into_response();
        }
        Err(DispatchError::EsaConsentDenied(reason)) => {
            return ApiError::unprocessable(reason)
                .with_code("esa_consent_denied")
                .into_response();
        }
        Err(DispatchError::MarktdUnavailable(e)) => {
            tracing::warn!(error = %e, command = %cmd_lower, "ERP dispatch: marktd unavailable");
            return ApiError::unavailable(
                "Cannot verify the required market data. Check the marktd connection and retry.",
            )
            .with_code("marktd_unavailable")
            .into_response();
        }
        Err(DispatchError::StammdatenUnvollstaendig { malo_id, fehlend }) => {
            return ApiError::unprocessable(format!(
                "marktd does not hold every Stammdatum the message for MaLo {malo_id} carries \
                 — nothing is sent: {}",
                fehlend.join("; ")
            ))
            .with_code("stammdaten_unvollstaendig")
            .with_fields(serde_json::json!({ "malo_id": malo_id, "fehlend": fehlend }))
            .into_response();
        }
        Err(DispatchError::Geprobt) => {
            // Raised only inside a rehearsal scope, which this door never opens.
            return ApiError::internal(anyhow::anyhow!(
                "ERP dispatch of {cmd_lower}: a rehearsal halt outside a rehearsal"
            ))
            .into_response();
        }
        Err(DispatchError::NotImplemented(cmd)) => {
            tracing::warn!(
                command = %cmd,
                "ERP dispatch: command not yet implemented — returning 501",
            );
            return ApiError::not_implemented(format!(
                "command '{cmd}' is not dispatchable in this build — do not retry automatically"
            ))
            .with_code("not_implemented")
            .with_fields(serde_json::json!({
                "hint": "This command is registered but its workflow is not implemented in \
                         this release. Check the makod release notes, or open a support request.",
            }))
            .into_response();
        }
    };

    let accepted = CommandAccepted {
        idempotency_key: idempotency_key.clone(),
        command: envelope.command,
        marktrolle: effective_marktrolle,
        status: "accepted",
        process_id: resolved_process_id.to_string(),
        message_ref: super::mabis::filed_message_ref(&cmd_lower, resolved_process_id),
    };
    // Recorded after the dispatch succeeded, so a failed command leaves the key
    // free for a corrected retry. A write failure is logged and not surfaced:
    // the command *did* run, and turning a successful dispatch into an error
    // would invite exactly the duplicate this record exists to prevent.
    let body = serde_json::to_value(&accepted).unwrap_or_else(|_| serde_json::json!({}));
    if let Err(e) =
        idempotency::record(&state.store, &tenant, &idempotency_key, &fingerprint, &body).await
    {
        tracing::error!(
            error = %e,
            idempotency_key = %idempotency_key,
            "idempotency record could not be written — a retry of this key will \
             re-dispatch instead of replaying",
        );
    }

    (StatusCode::ACCEPTED, Json(accepted)).into_response()
}

/// Map an ERP command to a workflow command and dispatch it.
///
/// Looks up the command name in `COMMAND_REGISTRY` and calls the registered
/// `CommandDescriptor::dispatch` function.  If the command is unknown the
/// caller should have already rejected it in [`validate_command`]; this path
/// returns `NotImplemented` as a safety net.
///
/// `makod_process_initiated_total{family}` is counted **here**, not in the
/// callers. There are two doors — `POST /api/v1/commands` and the MCP
/// `submit_command` tool — and counting in either one leaves the processes the
/// other starts invisible, so the initiated-versus-completed dashboard shows
/// completions with no matching initiations. A counter belongs at the single
/// point the thing it counts actually happens.
///
/// `akteur` is who the command's events are attributed to; every process the
/// command runs stamps it on its events.
pub async fn dispatch_command(
    state: &CommandsApiState,
    akteur: Akteur,
    command: &str,
    payload: &serde_json::Value,
) -> Result<DispatchOutcome, DispatchError> {
    als(akteur, dispatch_command_als(state, command, payload)).await
}

pub(super) async fn dispatch_command_als(
    state: &CommandsApiState,
    command: &str,
    payload: &serde_json::Value,
) -> Result<DispatchOutcome, DispatchError> {
    let Some(desc) = COMMAND_REGISTRY.iter().find(|d| d.name == command) else {
        return Err(DispatchError::NotImplemented(command.to_owned()));
    };
    tracing::debug!(
        command,
        workflow = desc.workflow.unwrap_or("-"),
        "dispatching command"
    );
    desc.payload.check(payload)?;
    let outcome = (desc.dispatch)(state, payload).await;
    if matches!(outcome, Ok(DispatchOutcome::Spawned { .. })) {
        EngineMetrics::global()
            .process_initiated(crate::orchestrator::process_family::from_command(command));
    }
    outcome
}

/// The answer to a command the workflow refused: the caller's mistake, never a
/// 500. A step in the wrong state is a conflict (`invalid_state`); a command
/// the state does not admit (`command_rejected`) or whose payload fails the
/// workflow's own validation (`invalid_payload`) is unprocessable; a PID
/// without an implementation is `not_implemented`. `None` leaves the store's
/// and the handler's own failures to the 500 path.
pub(super) fn workflow_refusal(e: &mako_engine::error::EngineError) -> Option<ApiError> {
    use mako_engine::error::WorkflowError as W;
    Some(match e.as_workflow_error()? {
        W::InvalidState { .. } => {
            ApiError::conflict_with("invalid_state", e.to_string(), serde_json::json!({}))
        }
        W::CommandRejected { .. } => {
            ApiError::unprocessable(e.to_string()).with_code("command_rejected")
        }
        W::ValidationFailed { .. } => {
            ApiError::unprocessable(e.to_string()).with_code("invalid_payload")
        }
        W::NotImplemented { .. } => {
            ApiError::not_implemented(e.to_string()).with_code("not_implemented")
        }
        _ => return None,
    })
}

#[cfg(test)]
mod refusal_tests {
    use super::workflow_refusal;
    use axum::{http::StatusCode, response::IntoResponse as _};
    use mako_engine::error::{EngineError, WorkflowError};

    async fn answer(e: WorkflowError) -> (StatusCode, serde_json::Value) {
        let response = workflow_refusal(&EngineError::from(e))
            .expect("a workflow refusal is the caller's")
            .into_response();
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body");
        (status, serde_json::from_slice(&body).expect("json"))
    }

    /// A workflow's refusal is answered as the caller's mistake, each kind
    /// with its own code; only the handler's own failure is left to the 500.
    #[tokio::test]
    async fn a_workflow_refusal_is_never_a_server_error() {
        for (e, status, code) in [
            (
                WorkflowError::invalid_state("Bestaetigt", "Gesendet"),
                StatusCode::CONFLICT,
                "invalid_state",
            ),
            (
                WorkflowError::rejected("no such Belegnummer"),
                StatusCode::UNPROCESSABLE_ENTITY,
                "command_rejected",
            ),
            (
                WorkflowError::validation("ausgebaut_am lies ahead"),
                StatusCode::UNPROCESSABLE_ENTITY,
                "invalid_payload",
            ),
            (
                WorkflowError::not_implemented(99_999),
                StatusCode::NOT_IMPLEMENTED,
                "not_implemented",
            ),
        ] {
            let (got, body) = answer(e).await;
            assert_eq!((got, body["code"].as_str()), (status, Some(code)), "{body}");
        }
        assert!(workflow_refusal(&EngineError::from(WorkflowError::other("bug"))).is_none());
    }
}
