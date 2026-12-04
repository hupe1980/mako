//! DVGW gas-transport ingest.
//!
//! Both families arrive over the same transports and route through the same
//! [`PidRouter`] — DVGW allocates Prüfidentifikatoren from 70000–79999 and BDEW
//! does not — but they need different parsers: a DVGW message rides `ORDERS` or
//! `ORDRSP`, both of which are also real BDEW message types, so the BDEW parser
//! accepts an ALOCAT as a well-formed `ORDRSP`.
//!
//! [`try_ingest`] is the first thing every ingest path calls. It sniffs `BGM`
//! DE 1001 — the only field that separates the families — and either handles the
//! interchange or hands the bytes back untouched.
//!
//! [`PidRouter`]: mako_engine::pid_router::PidRouter

use dvgw_edi::{DvgwDocument, DvgwPlatform};

use crate::api::edifact_api::EdifactApiState;
use crate::ingest_dispatcher::IngestOutcome;
use mako_engine::dead_letter::{AuditContext, DeadLetterReason};

/// What happened to one DVGW message.
#[derive(Debug, Clone)]
pub struct DvgwMessageResult {
    /// `BGM` DE 1001 — the document-name code that identified the message.
    ///
    /// `None` when the message could not be parsed far enough to read it.
    pub document: Option<DvgwDocument>,
    /// `SG1 RFF+Z13` Prüfidentifikator, when the message carried a valid one.
    pub pruefidentifikator: Option<u32>,
    /// The workflow the Prüfidentifikator routed to.
    pub workflow: Option<String>,
    /// The process the message reached, when it reached one.
    pub process_id: Option<String>,
    /// Why the message did not reach a process.
    pub skipped: Option<&'static str>,
    /// A hard failure — a parse error, or a workflow that rejected the command.
    pub error: Option<String>,
}

/// The outcome of a DVGW interchange.
#[derive(Debug, Clone, Default)]
pub struct DvgwIngestReport {
    /// One entry per `UNH`…`UNT` window, in wire order.
    pub messages: Vec<DvgwMessageResult>,
    /// Original interchange for routing, audit and its CONTRL.
    pub header: Option<edi_energy::InterchangeHeader>,
    /// The first dead letter this interchange owed and could not write.
    ///
    /// `Some` means a refused message has no record, so the AS4 door must not
    /// accept its claim: it abandons it and the counterparty retransmits.
    pub unrecorded: Option<String>,
}

impl DvgwIngestReport {
    /// Write a dead letter, keeping the first failure on the report.
    async fn dead_letter(&mut self, state: &EdifactApiState, reason: &DeadLetterReason) {
        if let Err(e) = state.dl_sink.reject(reason).await
            && self.unrecorded.is_none()
        {
            self.unrecorded = Some(e.to_string());
        }
    }

    /// How many messages were accepted.
    ///
    /// Matches the BDEW path's table: a message that parsed and carries a
    /// Prüfidentifikator counts even when no workflow claimed it, because that
    /// case is dead-lettered and auditable. Only a parse failure or a missing
    /// Prüfidentifikator is a rejection — neither leaves anything routable.
    #[must_use]
    pub fn accepted(&self) -> usize {
        self.messages.len() - self.rejected()
    }

    /// How many messages could not be accepted at all.
    #[must_use]
    pub fn rejected(&self) -> usize {
        self.messages
            .iter()
            .filter(|m| m.error.is_some() || m.pruefidentifikator.is_none())
            .count()
    }
}

/// Handle `body` if it is a DVGW interchange; return `None` if it is not.
///
/// `None` means "not mine" — the caller continues with the BDEW path unchanged.
/// `Some` means the interchange was DVGW and every message in it has an entry in
/// the report, including the ones that failed.
pub async fn try_ingest(
    state: &EdifactApiState,
    body: &[u8],
    received_at: time::OffsetDateTime,
    receipt: Option<&str>,
) -> Option<DvgwIngestReport> {
    // `sniff` reads `BGM` out of the head of the interchange and stops. Nothing
    // above this line may parse the body, or a BDEW interchange pays for a full
    // parse it does not use.
    dvgw_edi::sniff(body)?;

    // The recipient drives the same Sparte-aware workflow resolution the BDEW
    // path applies; the control reference is what a CONTRL acknowledges.
    let mut report = DvgwIngestReport::default();
    let header = match state.platform.parse_interchange_header(body) {
        Ok(header) => header,
        Err(error) => {
            report
                .dead_letter(
                    state,
                    &DeadLetterReason::ProcessingError {
                        message: format!("dvgw_header_error: {error}"),
                        context: AuditContext::now().with_tenant_id(state.tenant_id.to_string()),
                    },
                )
                .await;
            report.messages.push(DvgwMessageResult {
                document: None,
                pruefidentifikator: None,
                workflow: None,
                process_id: None,
                skipped: None,
                error: Some(error.to_string()),
            });
            return Some(report);
        }
    };
    let recipient_mp_id = header.receiver_id.to_string();
    let interchange_ref_for_audit = header.control_ref.to_string();
    let test_indicator = header.test_indicator;
    report.header = Some(header);
    let platform = DvgwPlatform::default();

    // UNB DE 0035 marks test traffic, which must never allocate production quantities.
    if test_indicator {
        let ctx = AuditContext::now()
            .with_message_ref(interchange_ref_for_audit.as_str())
            .with_receiver_eic(recipient_mp_id.as_str())
            .with_tenant_id(state.tenant_id.to_string());
        report
            .dead_letter(state, &DeadLetterReason::TestMessage { context: ctx })
            .await;
        tracing::warn!(
            recipient_mp_id = %recipient_mp_id,
            interchange_ref = %interchange_ref_for_audit,
            "DVGW ingest: test interchange (UNB DE 0035 = 1) rejected — \
             it must not reach production workflows",
        );
        report.messages.push(DvgwMessageResult {
            document: None,
            pruefidentifikator: None,
            workflow: None,
            process_id: None,
            skipped: None,
            error: Some("test interchange rejected: DE0035=1 on production endpoint".to_owned()),
        });
        return Some(report);
    }

    let parsed: Vec<_> = platform.parse_interchange(body).collect();
    // CONTRL AHB 1.0, chapter 1.2 rejects all business transactions in a syntactically broken interchange.
    let broken = parsed.iter().any(Result::is_err);
    for (index, parsed) in parsed.into_iter().enumerate() {
        let msg = match parsed {
            Ok(msg) if broken => {
                let reason = "another message in the interchange failed syntax validation";
                report
                    .dead_letter(
                        state,
                        &DeadLetterReason::ProcessingError {
                            message: reason.into(),
                            context: AuditContext::now()
                                .with_message_ref(msg.message_ref.as_str())
                                .with_receiver_eic(recipient_mp_id.as_str())
                                .with_tenant_id(state.tenant_id.to_string()),
                        },
                    )
                    .await;
                report.messages.push(DvgwMessageResult {
                    document: Some(msg.document),
                    pruefidentifikator: msg
                        .pruefidentifikator
                        .map(dvgw_edi::Pruefidentifikator::as_u32),
                    workflow: None,
                    process_id: None,
                    skipped: None,
                    error: Some(reason.into()),
                });
                continue;
            }
            Ok(msg) => msg,
            Err(e) => {
                tracing::warn!(error = %e, "DVGW ingest: message parse error");
                // The sniff already claimed this interchange, so a failure here
                // is a defect in it rather than a signal to retry as BDEW.
                // Dead-lettered on the same terms as the BDEW path (§ 147 AO /
                // GoBD): the AS4 receipt still goes out, so an unrecorded
                // message is acknowledged and gone.
                report
                    .dead_letter(
                        state,
                        &DeadLetterReason::ProcessingError {
                            message: format!("dvgw_parse_error: {e}"),
                            context: AuditContext::now()
                                .with_message_ref(interchange_ref_for_audit.as_str())
                                .with_receiver_eic(recipient_mp_id.as_str())
                                .with_tenant_id(state.tenant_id.to_string()),
                        },
                    )
                    .await;
                report.messages.push(DvgwMessageResult {
                    document: None,
                    pruefidentifikator: None,
                    workflow: None,
                    process_id: None,
                    skipped: None,
                    error: Some(e.to_string()),
                });
                continue;
            }
        };

        // Conformance findings are recorded, not fatal: a message that violates
        // a `Muss` row still has to be auditable.
        let validation = DvgwPlatform::validate_message(&msg);
        if !validation.is_valid() {
            for issue in validation.errors() {
                tracing::warn!(
                    document = msg.document.code(),
                    pid = msg
                        .pruefidentifikator
                        .map(dvgw_edi::Pruefidentifikator::as_u32),
                    rule = issue.rule_id.unwrap_or("—"),
                    "DVGW ingest: conformance error: {}",
                    issue.message,
                );
            }
        }

        let pid = msg
            .pruefidentifikator
            .map(dvgw_edi::Pruefidentifikator::as_u32);
        let workflow = pid
            .and_then(|p| state.resolve_workflow(p, &recipient_mp_id))
            .map(str::to_owned);

        let mut result = DvgwMessageResult {
            document: Some(msg.document),
            pruefidentifikator: pid,
            workflow: workflow.clone(),
            process_id: None,
            skipped: None,
            error: None,
        };

        // Unroutable messages are dead-lettered on the same path as BDEW ones
        // (§ 147 AO / GoBD): the message is just as lost, and a silent accept is
        // worse than a rejection because nothing signals it.
        let Some((pid, workflow)) = pid.zip(workflow) else {
            let mut ctx = AuditContext::now()
                .with_message_type(msg.document.code())
                .with_message_ref(msg.message_ref.clone())
                .with_tenant_id(state.tenant_id.to_string());
            if let Some(sender) = msg.sender() {
                ctx = ctx.with_sender_eic(sender.id.clone());
            }
            if let Some(receiver) = msg.receiver() {
                ctx = ctx.with_receiver_eic(receiver.id.clone());
            }
            let dead_pid = pid
                .and_then(mako_engine::ids::Pid::from_u32)
                .unwrap_or(mako_engine::ids::Pid::new(1));
            mako_engine::metrics::EngineMetrics::global()
                .inbound_received(dead_pid.as_u32(), "unknown_pid");
            report
                .dead_letter(
                    state,
                    &DeadLetterReason::UnknownPid {
                        pid: dead_pid,
                        context: ctx,
                    },
                )
                .await;
            result.skipped = Some(if pid.is_none() {
                "no_pruefidentifikator"
            } else {
                "unknown_pid"
            });
            report.messages.push(result);
            continue;
        };

        tracing::info!(
            document = msg.document.code(),
            message_type = %msg.message_type,
            pid,
            workflow = %workflow,
            gas_day = ?msg.gas_day(),
            "DVGW message received",
        );

        let Some(dispatcher) = state.dispatcher.as_deref() else {
            // Classification-only deployment (Phase 1) — same as the BDEW path.
            result.skipped = Some("no_dispatcher");
            report.messages.push(result);
            continue;
        };

        let key = receipt.map(|id| format!("{id}:{index}"));
        match dispatcher
            .dispatch_dvgw(&msg, &workflow, pid, received_at, key.as_deref())
            .await
        {
            Ok(outcome) => {
                if let Some((workflow_name, reason)) = outcome.coverage_gap() {
                    // The PID resolved, the AS4 receipt went out, and nothing
                    // consumed the message — an acknowledged inbound message
                    // with no process behind it (§ 147 AO / GoBD).
                    report
                        .dead_letter(
                            state,
                            &DeadLetterReason::NotDispatchable {
                                workflow_name: workflow_name.to_owned(),
                                pid: mako_engine::ids::Pid::from_u32(pid)
                                    .unwrap_or(mako_engine::ids::Pid::new(1)),
                                reason: reason.to_owned(),
                                context: AuditContext::now()
                                    .with_message_type(msg.document.code())
                                    .with_message_ref(msg.message_ref.clone())
                                    .with_receiver_eic(recipient_mp_id.as_str())
                                    .with_tenant_id(state.tenant_id.to_string()),
                            },
                        )
                        .await;
                }
                match outcome {
                    IngestOutcome::Spawned { process_id, .. }
                    | IngestOutcome::Dispatched { process_id, .. } => {
                        result.process_id = Some(process_id.to_string());
                    }
                    IngestOutcome::Skipped { reason, .. } => result.skipped = Some(reason),
                }
            }
            Err(e) => {
                tracing::warn!(pid, workflow = %workflow, error = %e, "DVGW ingest: dispatch failed");
                // A regulated message that did not land; the BDEW path
                // dead-letters the same case.
                report
                    .dead_letter(
                        state,
                        &DeadLetterReason::ProcessingError {
                            message: format!("dvgw_dispatch_failed: {e}"),
                            context: AuditContext::now()
                                .with_message_type(msg.document.code())
                                .with_message_ref(msg.message_ref.clone())
                                .with_receiver_eic(recipient_mp_id.as_str())
                                .with_tenant_id(state.tenant_id.to_string())
                                .with_pid(
                                    mako_engine::ids::Pid::from_u32(pid)
                                        .unwrap_or(mako_engine::ids::Pid::new(1)),
                                ),
                        },
                    )
                    .await;
                result.error = Some(e.to_string());
            }
        }
        report.messages.push(result);
    }

    Some(report)
}
