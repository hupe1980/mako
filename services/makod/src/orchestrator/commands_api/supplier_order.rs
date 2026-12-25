//! The LF's Sperr- and Entsperrauftrag and their Stornierung, both Sparten.
//!
//! | Command | Workflow | Message |
//! |---|---|---|
//! | `gpke.sperrung.beauftragen` · `geli.sperrung.beauftragen` | `gpke-sperrung-lf` · `geli-gas-sperrung-lf` | ORDERS 17115 |
//! | `gpke.entsperrung.beauftragen` · `geli.entsperrung.beauftragen` | as above | ORDERS 17117 |
//! | `gpke.sperrung.stornieren` · `geli.sperrung.stornieren` | as above | ORDCHG 39000 |

use super::*;
use mako_engine::{
    sperrung_lf::{
        SPERRUNG_ANFRAGE_PIDS, SperrSparte, SperrungLfCommand, SperrungLfState, SperrungLfWorkflow,
    },
    types::Sparte,
};
use mako_geli_gas::sperrung_lf::SperrenGas;
use mako_gpke::sperrung_lf::SperrenStrom;

pub(super) fn cmd_gpke_sperrung_beauftragen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_beauftragen::<SperrenStrom>(s, p, 17115))
}

pub(super) fn cmd_gpke_entsperrung_beauftragen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_beauftragen::<SperrenStrom>(s, p, 17117))
}

pub(super) fn cmd_gpke_sperrung_stornieren<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_stornieren::<SperrenStrom>(s, p))
}

pub(super) fn cmd_geli_sperrung_beauftragen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_beauftragen::<SperrenGas>(s, p, 17115))
}

pub(super) fn cmd_geli_entsperrung_beauftragen<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_beauftragen::<SperrenGas>(s, p, 17117))
}

pub(super) fn cmd_geli_sperrung_stornieren<'a>(
    s: &'a CommandsApiState,
    p: &'a serde_json::Value,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<DispatchOutcome, DispatchError>> + Send + 'a>,
> {
    Box::pin(dispatch_stornieren::<SperrenGas>(s, p))
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct SupplierOrderBody {
    #[serde(default, deserialize_with = "super::present_selector")]
    order_id: Option<mako_engine::ids::SupplierOrderId>,
    malo_id: rubo4e::identifiers::MaloId,
    #[serde(default, deserialize_with = "super::present_selector")]
    lf_mp_id: Option<rubo4e::identifiers::MarktpartnerId>,
    contact: mako_engine::partner::ContactPerson,
    earliest_start: Option<String>,
    court_appointment: Option<String>,
    restoration_hours: Option<mako_engine::payload::RestorationHours>,
}

/// The configured LF of the order's Sparte. Each Sparte has its own MP-ID
/// (Identifikatoren AWH V1.2 Kap. 2.1, S. 4).
fn issuing_lf(state: &CommandsApiState, sparte: Sparte) -> Result<&str, DispatchError> {
    let role = match sparte {
        Sparte::Strom => "LF",
        Sparte::Gas => "LFG",
    };
    let own = ROLLE
        .try_with(|role| state.parties.mp_id_for_role(role))
        .unwrap_or_else(|_| state.parties.mp_id_for_role(role));
    own.filter(|id| {
        state.parties.sparte_of(id) == Some(sparte.into())
            && state.parties.ahb_rolle(id) == Some("LF")
    })
    .ok_or_else(|| {
        DispatchError::InvalidPayload(format!(
            "the supplier order requires a configured {role} party"
        ))
    })
}

fn supplier_order_key(
    lf: &str,
    id: mako_engine::ids::SupplierOrderId,
) -> Result<String, DispatchError> {
    if id.as_uuid().get_version_num() != 4 {
        return Err(DispatchError::InvalidPayload(
            "order_id must be a UUID v4".into(),
        ));
    }
    Ok(format!("supplier-order:{lf}:{id}"))
}

impl SupplierOrderBody {
    fn timing(&self, pid: u32) -> Result<mako_engine::payload::SupplierOrderTiming, DispatchError> {
        use mako_engine::payload::SupplierOrderTiming;
        let requested = (
            pid,
            self.earliest_start.as_deref(),
            self.court_appointment.as_deref(),
            self.restoration_hours,
        );
        let (stamp, court_fixed) = match requested {
            (17115, Some(start), None, None) => (start, false),
            (17115, None, Some(fixed), None) => (fixed, true),
            (17117, None, None, Some(hours)) => return Ok(SupplierOrderTiming::Restore(hours)),
            _ => {
                return Err(DispatchError::InvalidPayload(
                    "17115 requires exactly one earliest_start or court_appointment; \
                     17117 requires restoration_hours"
                        .into(),
                ));
            }
        };
        let at = time::OffsetDateTime::parse(stamp, &time::format_description::well_known::Rfc3339)
            .map_err(|_| {
                DispatchError::InvalidPayload(
                    "suspension time must be RFC 3339 with an offset".into(),
                )
            })?;
        if at.second() != 0 || at.nanosecond() != 0 {
            return Err(DispatchError::InvalidPayload(
                "suspension time must be an exact minute".into(),
            ));
        }
        Ok(if court_fixed {
            SupplierOrderTiming::CourtAppointment(at)
        } else {
            SupplierOrderTiming::EarliestStart(at)
        })
    }
}

fn check_supplier_lead_time(
    timing: mako_engine::payload::SupplierOrderTiming,
    sent_at: time::OffsetDateTime,
) -> Result<(), DispatchError> {
    use mako_engine::payload::SupplierOrderTiming;
    use mako_fristen::vorlauf::{VorlaufVerdict, vorlauf};
    let (at, rule, field) = match timing {
        SupplierOrderTiming::EarliestStart(at) => {
            (at, vorlauf("gpke.sperrauftrag"), "earliest_start")
        }
        SupplierOrderTiming::CourtAppointment(at) => (
            at,
            vorlauf("gpke.sperrauftrag.termingebunden"),
            "court_appointment",
        ),
        SupplierOrderTiming::Restore(_) => return Ok(()),
    };
    let rule =
        rule.ok_or_else(|| DispatchError::InvalidPayload("no suspension lead-time rule".into()))?;
    match rule.shape.check(
        mako_fristen::berlin_date(sent_at),
        mako_fristen::berlin_date(at),
        mako_fristen::HolidayCalendar::BdewMaKo,
    ) {
        VorlaufVerdict::Ok => Ok(()),
        VorlaufVerdict::TooLate {
            earliest_possible, ..
        } => Err(DispatchError::InsufficientLeadTime {
            field,
            earliest_possible,
            source: rule.source,
        }),
        _ => Err(DispatchError::InvalidPayload(
            "suspension lead-time window cannot be calculated".into(),
        )),
    }
}

/// Spawn an LF-initiated Sperrauftrag (17115) or Entsperrauftrag (17117).
///
/// **Role: LF.** The Lieferant instructs the Netzbetreiber to disconnect or
/// reconnect a delivery point (typically after a dunning escalation reaches
/// Mahnstufe 3 in `accountingd`). The NB answers with ORDRSP 19116/19117 and
/// later reports execution via IFTSTA 21039 — both routed back to this process
/// by `PidRouter`.
///
/// Deadline: the ORDRSP window GPKE Teil 2 Kap. 3.5.1.2 / 3.5.2.2 Prozessschritt 2
/// publishes — „spätester ÜT ist der 1. WT nach dem ÜT" — resolved through
/// [`mako_fristen::antwort::operator_window`]. The AHBs themselves state no
/// deadline for 17115/17117; the Festlegung does, and it is a Werktag, not 24
/// wall-clock hours.
async fn dispatch_beauftragen<S: SperrSparte>(
    state: &CommandsApiState,
    payload: &serde_json::Value,
    pid_code: u32,
) -> Result<DispatchOutcome, DispatchError> {
    if !SPERRUNG_ANFRAGE_PIDS.contains(&pid_code) {
        return Err(DispatchError::InvalidPayload(format!(
            "unsupported Sperrung PID {pid_code}; expected 17115 or 17117"
        )));
    }

    let body: SupplierOrderBody = serde_json::from_value(payload.clone())
        .map_err(|error| DispatchError::InvalidPayload(error.to_string()))?;
    let malo_id = MaLo::new(body.malo_id.as_ref());
    let sent_at = state.store.business_clock().now();
    let order_id = body.order_id.unwrap_or_default();
    let message_ref = MessageRef::new(order_id.as_uuid().simple().to_string());

    use crate::orchestrator::market_reference::{supplier_order, suspension_status_key};
    let lf = issuing_lf(state, S::SPARTE)?;
    if body
        .lf_mp_id
        .as_ref()
        .is_some_and(|expected| expected.as_ref() != lf)
    {
        return Err(DispatchError::InvalidPayload(
            "lf_mp_id does not match the configured LF".into(),
        ));
    }
    let order_key = supplier_order_key(lf, order_id)?;
    let _order_guard = crate::ingest_dispatcher::business_key_locks()
        .acquire(&order_key)
        .await;
    let timing = body.timing(pid_code)?;
    let instruction = mako_engine::payload::SupplierInstruction {
        contact: body.contact,
        timing,
    };
    match state
        .store
        .as_process_registry()
        .lookup_correlated(state.tenant_id, &order_key)
        .await?
        .as_slice()
    {
        [] => {}
        [identity] if identity.workflow_id.name.as_ref() == S::WORKFLOW_NAME => {
            let process = mako_engine::process::Process::<SperrungLfWorkflow<S>, _>::from_identity(
                Arc::clone(&state.store),
                identity.clone(),
            );
            let current = process.state().await?;
            if current.auftrag_data().is_some_and(|o| {
                o.lf_mp_id.as_str() == lf
                    && o.location_id == malo_id
                    && o.pruefidentifikator.as_u32() == pid_code
                    && o.instruction == (&instruction).into()
                    && o.message_ref == message_ref
            }) {
                return Ok(DispatchOutcome::Spawned {
                    process_id: identity.process_id,
                });
            }
            return Err(DispatchError::InvalidPayload(
                "order_id is already registered with different commissioning facts".into(),
            ));
        }
        identities => {
            return Err(DispatchError::AmbiguousProcess {
                business_key: order_key,
                candidates: identities.iter().map(|id| id.process_id).collect(),
            });
        }
    }
    check_supplier_lead_time(timing, sent_at)?;

    // Resolve the NB MP-ID from the MaLo cache — the LF addresses its own grid operator.
    let malo_record = state
        .malo_cache
        .get(malo_id.as_str())
        .await
        .map_err(|e| DispatchError::Engine(mako_engine::error::EngineError::store(e.to_string())))?
        .ok_or_else(|| DispatchError::MaloNotFound(malo_id.to_string()))?;

    let mut operator = None;
    for assignment in &malo_record
        .data_market_location
        .data_market_location_network_operators
    {
        let instant = |value: &str| {
            time::OffsetDateTime::parse(value, &time::format_description::well_known::Rfc3339)
                .map_err(|_| {
                    DispatchError::InvalidPayload(format!(
                        "invalid NB assignment timestamp for MaLo {malo_id}"
                    ))
                })
        };
        let from = instant(&assignment.execution_time_from)?;
        let until = assignment
            .execution_time_until
            .as_deref()
            .map(instant)
            .transpose()?;
        if from <= sent_at && until.is_none_or(|end| sent_at < end) {
            let nb = &assignment.market_partner_id;
            if operator.replace(nb).is_some_and(|previous| previous != nb) {
                return Err(DispatchError::InvalidPayload(format!(
                    "MaLo {malo_id} has overlapping assignments to different NBs"
                )));
            }
        }
    }
    let nb_mp_id = operator
        .map(|nb| MarktpartnerCode::new(nb.to_string()))
        .ok_or_else(|| {
            DispatchError::InvalidPayload(format!("MaLo {malo_id} has no active NB assignment"))
        })?;

    let original = supplier_order(lf, nb_mp_id.as_str(), message_ref.as_str(), pid_code);
    if !original.is_valid() {
        return Err(DispatchError::InvalidPayload(
            "invalid addressed supplier order".into(),
        ));
    }
    let status_key = suspension_status_key(lf, nb_mp_id.as_str(), malo_id.as_str(), pid_code);
    let domain_cmd = SperrungLfCommand::InitiateSperrung {
        issued_at: sent_at
            .replace_second(0)
            .expect("zero seconds")
            .replace_nanosecond(0)
            .expect("zero nanoseconds"),
        lf_mp_id: MarktpartnerCode::new(lf),
        instruction,
        nb_mp_id,
        location_id: malo_id.clone(),
        message_ref: message_ref.clone(),
    };

    let workflow_id = WorkflowId::new(S::WORKFLOW_NAME, latest_format_version());
    let output = <SperrungLfWorkflow<S> as mako_engine::workflow::Workflow>::handle(
        &Default::default(),
        domain_cmd.clone(),
    )
    .map_err(|e| DispatchError::Engine(e.into()))?;
    super::eog_stammdaten::refuse_what_the_gate_refuses(
        state,
        &workflow_id.format_version,
        &output.outbox,
    )?;

    // Duplicate guard — only a Sperrung still awaiting the NB blocks. An
    // executed one (`Ausgefuehrt`) is terminal, so the Entsperrung that follows
    // — which reuses this workflow — goes through. See `find_occupying_process`.
    let occupancy =
        find_occupying_process::<SperrungLfWorkflow<S>>(state, malo_id.as_str(), S::WORKFLOW_NAME)
            .await?;
    if let Some(dup_id) = occupancy.process {
        tracing::warn!(
            malo_id = %malo_id,
            process_id = %dup_id,
            pid = pid_code,
            "supplier order refused: active Sperrung process already exists for this MaLo",
        );
        return Err(DispatchError::DuplicateProcess {
            process_id: dup_id,
            malo_id: malo_id.into(),
        });
    }

    // The NB's ORDRSP window is a Werktag deadline, not 24 wall-clock hours:
    // „Unverzüglich, jedoch spätester ÜT ist der 1. WT nach dem ÜT" (GPKE Teil 2
    // Kap. 3.5.1.2 / 3.5.2.2 Prozessschritt 2). A flat 24 h expires on a Saturday
    // for a Friday Sperrauftrag and leaves a Monday-evening one unflagged until
    // Tuesday night.
    let window = mako_fristen::antwort::operator_window(pid_code, sent_at);
    if !window.is_regulatory {
        tracing::warn!(
            pid = pid_code,
            due_at = %window.deadline,
            "no published Antwortfrist for this Sperrung PID — the ORDRSP window is \
             an operating convention, not a regulatory deadline",
        );
    }
    let process_id = spawn_process::<SperrungLfWorkflow<S>>(
        &state.store,
        state.tenant_id,
        workflow_id,
        domain_cmd,
        &[(S::ANTWORT_WINDOW_LABEL, window.deadline)],
        &[malo_id.as_str(), &original.key(""), &status_key, &order_key],
    )
    .await?;

    Ok(DispatchOutcome::Spawned { process_id })
}

/// Cancel a pending LF-initiated Sperrauftrag via ORDCHG 39000.
///
/// **Role: LF.** Valid while the process is in `AuftragGesendet` or
/// `OrdrsepBestaetigt` — i.e. until the NB has physically executed. The NB
/// answers with ORDRSP 19128 (Bestätigung) or 19129 (Ablehnung).
///
/// Typical trigger: the customer pays before the disconnection is carried out.
async fn dispatch_stornieren<S: SperrSparte>(
    state: &CommandsApiState,
    payload: &serde_json::Value,
) -> Result<DispatchOutcome, DispatchError> {
    let malo_id = extract_malo_id(payload)?;
    let message_ref = MessageRef::new(uuid::Uuid::new_v4().simple().to_string());

    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Cancellation {
        #[serde(default, deserialize_with = "super::present_selector")]
        order_id: Option<mako_engine::ids::SupplierOrderId>,
        malo_id: String,
        #[serde(default, deserialize_with = "super::present_selector")]
        lf_mp_id: Option<rubo4e::identifiers::MarktpartnerId>,
        #[serde(default, deserialize_with = "super::present_selector")]
        process_id: Option<mako_engine::ids::ProcessId>,
        #[serde(default, deserialize_with = "super::present_selector")]
        market_reference: Option<mako_service::market_reference::MarketReference>,
    }
    let body: Cancellation = serde_json::from_value(payload.clone())
        .map_err(|error| DispatchError::InvalidPayload(error.to_string()))?;
    let own = issuing_lf(state, S::SPARTE)?;
    if body.lf_mp_id.as_ref().is_some_and(|id| id.as_ref() != own) {
        return Err(DispatchError::InvalidPayload(
            "lf_mp_id does not match the configured LF".into(),
        ));
    }
    let _guard = crate::ingest_dispatcher::business_key_locks()
        .acquire(malo_id.as_str())
        .await;
    let identity = if let Some(id) = body.order_id {
        let key = supplier_order_key(own, id)?;
        find_correlated_identity(state, &key, S::WORKFLOW_NAME, body.process_id).await?
    } else if let Some(id) = body.process_id {
        use mako_engine::event_store::EventStore as _;
        // The MaLo occupancy index retires finished orders. Its stream remains addressable.
        let stream = mako_engine::ids::StreamId::for_process(state.tenant_id, &id);
        let history = state.store.load(&stream).await?;
        let first = history
            .first()
            .filter(|e| e.workflow_id.name.as_ref() == S::WORKFLOW_NAME)
            .ok_or_else(|| DispatchError::ProcessNotFound {
                business_key: id.to_string(),
                workflow_name: S::WORKFLOW_NAME,
            })?;
        mako_engine::ids::ProcessIdentity::new(id, state.tenant_id, first.workflow_id.clone())
    } else {
        super::msb_antworten::select_addressed_order::<SperrungLfWorkflow<S>>(
            state,
            &body.malo_id,
            S::WORKFLOW_NAME,
            own,
            body.market_reference.as_ref(),
            |current| {
                let (SperrungLfState::AuftragGesendet(order)
                | SperrungLfState::OrdrsepBestaetigt(order)) = current.offen()
                else {
                    return None;
                };
                if order.location_id != malo_id {
                    return None;
                }
                Some(crate::orchestrator::market_reference::supplier_order(
                    order.lf_mp_id.as_str(),
                    order.nb_mp_id.as_str(),
                    order.message_ref.as_str(),
                    order.pruefidentifikator.as_u32(),
                ))
            },
        )
        .await?
    };
    let process = mako_engine::process::Process::<
        SperrungLfWorkflow<S>,
        Arc<mako_engine::store_slatedb::SlateDbStore>,
    >::from_identity(Arc::clone(&state.store), identity.clone());
    let current = process.state().await?;
    let order = current.auftrag_data().ok_or_else(|| {
        DispatchError::InvalidPayload("cannot cancel a process without a supplier order".into())
    })?;
    let reference = crate::orchestrator::market_reference::supplier_order(
        order.lf_mp_id.as_str(),
        order.nb_mp_id.as_str(),
        order.message_ref.as_str(),
        order.pruefidentifikator.as_u32(),
    );
    if reference.sender.id != own
        || order.location_id != malo_id
        || body
            .market_reference
            .as_ref()
            .is_some_and(|expected| *expected != reference)
    {
        return Err(DispatchError::MarketReferenceMismatch {
            ambiguous: false,
            candidates: Vec::new(),
        });
    }
    if order.pruefidentifikator.as_u32() == 17115 {
        let outcome = match current.offen() {
            SperrungLfState::Ausgefuehrt(_) => Some((
                "suspension_executed",
                "The NB reported successful suspension",
            )),
            SperrungLfState::StornoBestaetigt(_)
            | SperrungLfState::OrdrsepAbgelehnt { .. }
            | SperrungLfState::ExecutionRefused(_)
            | SperrungLfState::ExecutionFailed(_) => Some((
                "suspension_not_executed",
                "The NB rejected, cancelled or unsuccessfully completed this suspension order",
            )),
            SperrungLfState::StornierungGesendet(_) | SperrungLfState::StornoAbgelehnt(_) => {
                Some((
                    "suspension_outcome_pending",
                    "The order is awaiting its final outcome",
                ))
            }
            _ => None,
        };
        if let Some((code, detail)) = outcome {
            return Err(DispatchError::SuspensionOutcome { code, detail });
        }
    }
    let key = crate::orchestrator::market_reference::suspension_cancellation_key(
        order.lf_mp_id.as_str(),
        order.nb_mp_id.as_str(),
        message_ref.as_str(),
        order.pruefidentifikator.as_u32(),
    );
    let cmd = SperrungLfCommand::SendStornierung { message_ref };
    let output =
        <SperrungLfWorkflow<S> as mako_engine::workflow::Workflow>::handle(&current, cmd.clone())
            .map_err(|e| DispatchError::Engine(e.into()))?;
    super::eog_stammdaten::refuse_what_the_gate_refuses(
        state,
        &identity.workflow_id.format_version,
        &output.outbox,
    )?;
    dispatch_to_identity::<SperrungLfWorkflow<S>, _>(state, identity, &[&key], move || cmd).await
}
